//! Texture probe hashes on the GPU (`BAREMETAL_GPU_TEXTURE_SYNC`): one thread per probe streams
//! its byte ranges through the same four multiply-rotate lanes as the CPU's
//! `baremetal_gpu::native::content_hash`, so the GPU's 128-bit hashes equal the CPU's bit for bit
//! and feed the texture sync's `apply_probes` unchanged. Each range is a GPU address in a title
//! pool's buffer; a range marked zero (memory the CPU would find unreadable, which `safe_read`
//! reads as zeros) is hashed as zeros and never read. A round runs on a queue of its own, is
//! listed in flight like any submission (`gfx::commit_tracked`), and is never waited for.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSString;
use objc2_metal::*;
use std::ptr::NonNull;

/// The kernel. `ranges`: 16 bytes each (GPU address u64, length u32, zero u32: the backend's
/// `ProbeRange`); `jobs`: (first range, range count) per probe; `out`: the two hash words per probe.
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

struct Range { device const uchar* at; uint len; uint zero; };

kernel void bm_probe_hash(device const Range* ranges [[buffer(1)]],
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
            pending[pending_len++] = range.zero != 0u ? uchar(0) : range.at[i];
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

/// The probe queue and pipeline, made at the first round.
pub(crate) struct ProbeGpu {
    queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
    pso: Retained<ProtocolObject<dyn MTLComputePipelineState>>,
}

/// A round in flight: its results buffer and how it went (0 running, 1 done, 2 failed).
struct Round {
    out: Retained<ProtocolObject<dyn MTLBuffer>>,
    count: usize,
    state: std::sync::Arc<std::sync::atomic::AtomicU8>,
}

impl crate::backend::ProbeRound for Round {
    fn finished(&self) -> Option<Result<Vec<[u64; 2]>, String>> {
        match self.state.load(std::sync::atomic::Ordering::Acquire) {
            0 => None,
            1 => {
                let mut out = vec![[0u64; 2]; self.count];
                // SAFETY: the command buffer completed (Acquire above pairs with its handler's
                // Release); `out` holds two u64 per probe.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        self.out.contents().as_ptr().cast::<u64>(),
                        out.as_mut_ptr().cast::<u64>(),
                        self.count * 2,
                    )
                };
                Some(Ok(out))
            }
            _ => Some(Err("the GPU failed the probe round".into())),
        }
    }
}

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

    fn probe_gpu(&self) -> Result<&ProbeGpu, String> {
        self.probe
            .get_or_init(|| {
                let pso = self.probe_hash_pipeline()?;
                let queue = self.dev.newCommandQueue().ok_or("no probe queue")?;
                Ok(ProbeGpu { queue, pso })
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    /// [`crate::backend::ComputeBackend::probe_hashes`]: one dispatch, one thread per probe.
    pub(crate) fn encode_probe_hashes(
        &self,
        buffers: &[&Retained<ProtocolObject<dyn MTLBuffer>>],
        ranges: &[crate::backend::ProbeRange],
        jobs: &[[u32; 2]],
    ) -> Result<Box<dyn crate::backend::ProbeRound>, String> {
        let gpu = self.probe_gpu()?;
        let shared = MTLResourceOptions::StorageModeShared;
        let with = |bytes: &[u8]| -> Result<Retained<ProtocolObject<dyn MTLBuffer>>, String> {
            let b = self.dev.newBufferWithLength_options(bytes.len().max(16), shared).ok_or("no buffer")?;
            // SAFETY: a fresh shared buffer of at least `bytes.len()` bytes; the GPU does not use it yet.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), b.contents().as_ptr().cast::<u8>(), bytes.len()) };
            Ok(b)
        };
        // SAFETY: `ProbeRange` is 16 plain bytes (repr C) and `[u32; 2]` 8: viewed as bytes only.
        let (range_bytes, job_bytes) = unsafe {
            (
                std::slice::from_raw_parts(ranges.as_ptr().cast::<u8>(), std::mem::size_of_val(ranges)),
                std::slice::from_raw_parts(jobs.as_ptr().cast::<u8>(), std::mem::size_of_val(jobs)),
            )
        };
        let (ranges_b, jobs_b) = (with(range_bytes)?, with(job_bytes)?);
        let out = self.dev.newBufferWithLength_options((jobs.len() * 16).max(16), shared).ok_or("no buffer")?;
        let cb = gpu.queue.commandBuffer().ok_or("no command buffer")?;
        let e = cb.computeCommandEncoder().ok_or("no encoder")?;
        e.setComputePipelineState(&gpu.pso);
        // SAFETY: the command buffer retains the buffers bound here until it completes.
        unsafe {
            e.setBuffer_offset_atIndex(Some(&ranges_b), 0, 1);
            e.setBuffer_offset_atIndex(Some(&jobs_b), 0, 2);
            e.setBuffer_offset_atIndex(Some(&out), 0, 3);
        }
        let mut count = jobs.len() as u32;
        // SAFETY: `count` is 4 bytes; setBytes copies them.
        unsafe { e.setBytes_length_atIndex(NonNull::from(&mut count).cast(), 4, 4) };
        // The pools are read by address: named here, they are resident whether or not the queue
        // holds the pool residency set. Their memory outlives the round (`commit_tracked`).
        for b in buffers {
            e.useResource_usage(ProtocolObject::from_ref(&***b), MTLResourceUsage::Read);
        }
        let n = jobs.len().max(1);
        e.dispatchThreads_threadsPerThreadgroup(
            MTLSize { width: n, height: 1, depth: 1 },
            MTLSize { width: 64.min(n), height: 1, depth: 1 },
        );
        e.endEncoding();
        let state = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(0));
        let flag = state.clone();
        crate::gfx::commit_tracked(&cb, &gpu.queue, move |failed| {
            flag.store(if failed { 2 } else { 1 }, std::sync::atomic::Ordering::Release);
        });
        Ok(Box::new(Round { out, count: jobs.len(), state }))
    }

    /// Hashes each probe's ranges of `mem` on the GPU and waits (bring-up and tests): the same
    /// path as the texture sync's rounds, over a copy of `mem`.
    pub fn probe_hashes_on_gpu(&self, mem: &[u8], probes: &[ProbeRanges]) -> Result<Vec<[u64; 2]>, String> {
        let b = self.dev.newBufferWithLength_options(mem.len().max(16), MTLResourceOptions::StorageModeShared).ok_or("no buffer")?;
        // SAFETY: a fresh shared buffer of at least `mem.len()` bytes; the GPU does not use it yet.
        unsafe { std::ptr::copy_nonoverlapping(mem.as_ptr(), b.contents().as_ptr().cast::<u8>(), mem.len()) };
        let base = b.gpuAddress();
        let (mut ranges, mut jobs) = (Vec::new(), Vec::new());
        for p in probes {
            jobs.push([ranges.len() as u32, p.len() as u32]);
            ranges.extend(p.iter().map(|&(offset, len, zero)| crate::backend::ProbeRange {
                gpu: base + offset,
                len,
                zero: u32::from(zero),
            }));
        }
        let round = self.encode_probe_hashes(&[&b], &ranges, &jobs)?;
        let started = std::time::Instant::now();
        loop {
            if let Some(r) = round.finished() {
                return r;
            }
            if started.elapsed() > std::time::Duration::from_secs(20) {
                return Err("the probe round did not finish in 20 s".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}
