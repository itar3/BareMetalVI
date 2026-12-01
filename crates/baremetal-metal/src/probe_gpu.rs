//! Texture probe hashes on the GPU (`BAREMETAL_GPU_TEXTURE_SYNC`, step 2b): one thread per probe
//! streams its byte ranges through the same four multiply-rotate lanes as the CPU's
//! `baremetal_gpu::native::content_hash`, so the GPU's 128-bit hashes equal the CPU's bit for bit
//! and feed the texture sync's `apply_probes` unchanged. A range marked zero (memory the CPU found
//! unreadable, which `safe_read` reads as zeros) is hashed as zeros and never read.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSString;
use objc2_metal::*;

/// The kernel. `ranges`: 16 bytes each (offset u64, length u32, zero u32); `jobs`: (first range,
/// range count) per probe; `out`: the two hash words per probe.
pub const PROBE_HASH_MSL: &str = r#"
#include <metal_stdlib>
using namespace metal;

constant ulong P1 = 0x9E3779B185EBCA87ul;
constant ulong P2 = 0xC2B2AE3D27D4EB4Ful;
constant ulong P3 = 0x165667B19E3779F9ul;
constant ulong P4 = 0x85EBCA77C2B2AE63ul;

inline ulong rotl(ulong x, uint r) { return (x << r) | (x >> (64u - r)); }
inline ulong round_lane(ulong acc, ulong w) { return rotl(acc + w * P2, 31u) * P1; }
inline ulong word_at(thread const uchar* p, uint at) {
    ulong v = 0;
    for (uint i = 0; i < 8u; ++i) { v |= ulong(p[at + i]) << (8u * i); }
    return v;
}
inline ulong mix(ulong x) {
    x ^= x >> 33; x *= P2; x ^= x >> 29; x *= P3; return x ^ (x >> 32);
}

struct Range { ulong offset; uint len; uint zero; };

kernel void bm_probe_hash(device const uchar* mem [[buffer(0)]],
                          device const Range* ranges [[buffer(1)]],
                          device const uint2* jobs [[buffer(2)]],
                          device ulong2* out [[buffer(3)]],
                          constant uint& count [[buffer(4)]],
                          uint j [[thread_position_in_grid]]) {
    if (j >= count) return;
    ulong l0 = P1 + P2, l1 = P2, l2 = 0ul, l3 = 0ul - P1;
    uchar pending[32];
    uint pending_len = 0u;
    ulong total = 0ul;
    uint2 job = jobs[j];
    for (uint r = job.x; r < job.x + job.y; ++r) {
        Range range = ranges[r];
        total += ulong(range.len);
        for (uint i = 0u; i < range.len; ++i) {
            pending[pending_len++] = range.zero != 0u ? uchar(0) : mem[range.offset + ulong(i)];
            if (pending_len == 32u) {
                l0 = round_lane(l0, word_at(pending, 0u));
                l1 = round_lane(l1, word_at(pending, 8u));
                l2 = round_lane(l2, word_at(pending, 16u));
                l3 = round_lane(l3, word_at(pending, 24u));
                pending_len = 0u;
            }
        }
    }
    for (uint i = pending_len; i < 32u; ++i) { pending[i] = 0; }
    ulong salt = ulong(pending_len) * P3;
    l0 = round_lane(l0, word_at(pending, 0u) ^ salt);
    l1 = round_lane(l1, word_at(pending, 8u) ^ salt);
    l2 = round_lane(l2, word_at(pending, 16u) ^ salt);
    l3 = round_lane(l3, word_at(pending, 24u) ^ salt);
    ulong a = rotl(l0, 1u) ^ rotl(l1, 7u) ^ rotl(l2, 12u) ^ rotl(l3, 18u);
    ulong b = (l0 + l1 * P4) ^ (l2 * P1) ^ rotl(l3, 29u);
    ulong len = total * P4;
    out[j] = ulong2(mix(a ^ len), mix((b + len) ^ P3));
}
"#;

/// One probe's byte ranges in a memory block: (offset, length, read as zeros).
pub type ProbeRanges = Vec<(u64, u32, bool)>;

impl crate::metal::Metal {
    /// The compute pipeline of [`PROBE_HASH_MSL`].
    pub fn probe_hash_pipeline(&self) -> Result<Retained<ProtocolObject<dyn MTLComputePipelineState>>, String> {
        let lib = self
            .dev
            .newLibraryWithSource_options_error(&NSString::from_str(PROBE_HASH_MSL), None)
            .map_err(|e| e.localizedDescription().to_string())?;
        let f = lib.newFunctionWithName(&NSString::from_str("bm_probe_hash")).ok_or("no bm_probe_hash")?;
        self.dev.newComputePipelineStateWithFunction_error(&f).map_err(|e| e.localizedDescription().to_string())
    }

    /// Hashes each probe's ranges of `mem` on the GPU and waits (bring-up and tests).
    pub fn probe_hashes_on_gpu(&self, mem: &[u8], probes: &[ProbeRanges]) -> Result<Vec<[u64; 2]>, String> {
        let pso = self.probe_hash_pipeline()?;
        let shared = MTLResourceOptions::StorageModeShared;
        let buffer = |bytes: &[u8]| -> Result<Retained<ProtocolObject<dyn MTLBuffer>>, String> {
            let b = self.dev.newBufferWithLength_options(bytes.len().max(16), shared).ok_or("no buffer")?;
            // SAFETY: a fresh shared buffer of at least `bytes.len()` bytes; the GPU does not use it yet.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), b.contents().as_ptr().cast::<u8>(), bytes.len()) };
            Ok(b)
        };
        let (mut ranges, mut jobs) = (Vec::new(), Vec::new());
        for p in probes {
            jobs.extend_from_slice(&((ranges.len() / 16) as u32).to_le_bytes());
            jobs.extend_from_slice(&(p.len() as u32).to_le_bytes());
            for &(offset, len, zero) in p {
                ranges.extend_from_slice(&offset.to_le_bytes());
                ranges.extend_from_slice(&len.to_le_bytes());
                ranges.extend_from_slice(&u32::from(zero).to_le_bytes());
            }
        }
        let count = probes.len() as u32;
        let (mem_b, ranges_b, jobs_b) = (buffer(mem)?, buffer(&ranges)?, buffer(&jobs)?);
        let out_b = buffer(&vec![0u8; probes.len() * 16])?;
        let count_b = buffer(&count.to_le_bytes())?;
        let queue = self.dev.newCommandQueue().ok_or("no queue")?;
        let cb = queue.commandBuffer().ok_or("no command buffer")?;
        let e = cb.computeCommandEncoder().ok_or("no encoder")?;
        e.setComputePipelineState(&pso);
        for (i, b) in [&mem_b, &ranges_b, &jobs_b, &out_b, &count_b].into_iter().enumerate() {
            // SAFETY: each buffer outlives the command buffer, which is waited for below.
            unsafe { e.setBuffer_offset_atIndex(Some(b), 0, i) };
        }
        let n = probes.len().max(1);
        e.dispatchThreads_threadsPerThreadgroup(
            MTLSize { width: n, height: 1, depth: 1 },
            MTLSize { width: 64.min(n), height: 1, depth: 1 },
        );
        e.endEncoding();
        cb.commit();
        cb.waitUntilCompleted();
        if let Some(err) = cb.error() {
            return Err(err.localizedDescription().to_string());
        }
        let mut out = vec![[0u64; 2]; probes.len()];
        // SAFETY: the command buffer completed; `out_b` holds two u64 per probe.
        unsafe {
            std::ptr::copy_nonoverlapping(out_b.contents().as_ptr().cast::<u64>(), out.as_mut_ptr().cast::<u64>(), probes.len() * 2)
        };
        Ok(out)
    }
}
