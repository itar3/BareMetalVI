//! Detiling on the GPU (`BAREMETAL_GPU_TEXTURE_SYNC`, step 1): one thread per element computes the
//! element's tiled address with the same words and tables as the CPU's `Layout::offset`
//! (`baremetal_formats::texture::Layout::gpu_addressing`) and copies it into linear rows. The title's
//! pools are already Metal buffers over unified memory, so this kernel can read a texture's tiled
//! bytes where the title wrote them, instead of the CPU detiling and uploading them under the lock.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSString;
use objc2_metal::*;

/// Word slots (as `baremetal_formats::texture::gpu_words`; kept in step by the GPU test).
const WORDS: usize = 24;

/// The kernel. `w` holds the words, `t` the tables; slot numbers as in `gpu_words`.
pub const DETILE_MSL: &str = r#"
#include <metal_stdlib>
using namespace metal;

kernel void bm_detile(device const uchar* tiled [[buffer(0)]],
                      device uchar* linear [[buffer(1)]],
                      constant uint* w [[buffer(2)]],
                      device const uint* t [[buffer(3)]],
                      uint3 g [[thread_position_in_grid]]) {
    uint x = g.x, y = g.y, zl = g.z;
    if (x >= w[7] || y >= w[8] || zl >= w[9]) return;
    uint z = w[21] + zl;
    uint bw = w[1], bh = w[2], bd = w[3], lg = w[4];
    ulong slice_size = ulong(w[14]) | (ulong(w[15]) << 32);
    ulong mip_offset = ulong(w[16]) | (ulong(w[17]) << 32);
    uint slice = w[5] != 0u ? z / bd : z;
    uint inner = w[5] != 0u ? z % bd : 0u;
    ulong base = ulong(slice) * slice_size + mip_offset;
    uint xs = x + w[10], ys = y + w[11];
    ulong src;
    if (w[0] == 1u) {
        ulong blocks = ulong(ys / bh) * ulong(w[6] / bw) + ulong(xs / bw);
        uint in_block = t[w[18] + (xs & 4095u)] ^ t[w[19] + (ys & 4095u)] ^ t[w[20] + (z & 511u)] ^ w[13];
        src = base + (blocks << lg) + ulong(in_block);
    } else if (w[0] == 0u) {
        src = base + (ulong(y) * ulong(w[6]) + ulong(x)) * ulong(w[12]);
    } else {
        ulong row = ((ulong(ys / bh) * ulong(w[6] / bw)) << lg) + ulong(t[w[19] + ys % bh] | t[w[20] + inner]);
        ulong column = (ulong(xs / bw) << lg) + ulong(t[w[18] + xs % bw]);
        src = base + row + column;
    }
    ulong dst = ulong(zl) * ulong(w[23]) + ulong(y) * ulong(w[22]) + ulong(x) * ulong(w[12]);
    for (uint i = 0u; i < w[12]; ++i) {
        linear[dst + i] = tiled[src + i];
    }
}
"#;

impl crate::metal::Metal {
    /// The compute pipeline of [`DETILE_MSL`].
    pub fn detile_pipeline(&self) -> Result<Retained<ProtocolObject<dyn MTLComputePipelineState>>, String> {
        let lib = self
            .dev
            .newLibraryWithSource_options_error(&NSString::from_str(DETILE_MSL), None)
            .map_err(|e| e.localizedDescription().to_string())?;
        let f = lib.newFunctionWithName(&NSString::from_str("bm_detile")).ok_or("no bm_detile")?;
        self.dev.newComputePipelineStateWithFunction_error(&f).map_err(|e| e.localizedDescription().to_string())
    }

    /// Detiles one subresource on the GPU and waits (bring-up and tests): `tiled` is the whole
    /// texture's tiled bytes, `words`/`tables` its `gpu_addressing` with the row and depth pitches
    /// filled in, `out_len` the linear bytes. Returns the linear bytes.
    pub fn detile_on_gpu(&self, tiled: &[u8], words: &[u32], tables: &[u32], out_len: usize) -> Result<Vec<u8>, String> {
        if words.len() < WORDS {
            return Err(format!("{} words, {WORDS} wanted", words.len()));
        }
        let pso = self.detile_pipeline()?;
        let shared = MTLResourceOptions::StorageModeShared;
        let buffer = |bytes: &[u8]| -> Result<Retained<ProtocolObject<dyn MTLBuffer>>, String> {
            let len = bytes.len().max(4);
            let b = self.dev.newBufferWithLength_options(len, shared).ok_or("no buffer")?;
            // SAFETY: a fresh shared buffer of at least `bytes.len()` bytes; the GPU does not use it yet.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), b.contents().as_ptr().cast::<u8>(), bytes.len()) };
            Ok(b)
        };
        let table_bytes: Vec<u8> = tables.iter().flat_map(|v| v.to_le_bytes()).collect();
        let word_bytes: Vec<u8> = words[..WORDS].iter().flat_map(|v| v.to_le_bytes()).collect();
        let (tiled_b, words_b, tables_b) = (buffer(tiled)?, buffer(&word_bytes)?, buffer(&table_bytes)?);
        let out_b = buffer(&vec![0u8; out_len])?;
        let queue = self.dev.newCommandQueue().ok_or("no queue")?;
        let cb = queue.commandBuffer().ok_or("no command buffer")?;
        let e = cb.computeCommandEncoder().ok_or("no encoder")?;
        e.setComputePipelineState(&pso);
        for (i, b) in [&tiled_b, &out_b, &words_b, &tables_b].into_iter().enumerate() {
            // SAFETY: each buffer outlives the command buffer, which is waited for below.
            unsafe { e.setBuffer_offset_atIndex(Some(b), 0, i) };
        }
        let grid = MTLSize { width: words[7] as usize, height: words[8] as usize, depth: words[9] as usize };
        let group = MTLSize { width: 8.min(grid.width.max(1)), height: 8.min(grid.height.max(1)), depth: 1 };
        e.dispatchThreads_threadsPerThreadgroup(grid, group);
        e.endEncoding();
        cb.commit();
        cb.waitUntilCompleted();
        if let Some(err) = cb.error() {
            return Err(err.localizedDescription().to_string());
        }
        let mut out = vec![0u8; out_len];
        // SAFETY: the command buffer completed; `out_b` holds at least `out_len` bytes.
        unsafe { std::ptr::copy_nonoverlapping(out_b.contents().as_ptr().cast::<u8>(), out.as_mut_ptr(), out_len) };
        Ok(out)
    }
}
