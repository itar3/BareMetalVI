# BAREMETAL_SHADER_OPT

`BAREMETAL_SHADER_OPT` is a bitmask of exact translator speed-ups, decimal or `0x` hex. It is an experiment, off by default, and part of the shader cache key: the first run with a new value translates every program again, so warm the cache before you time it.

| Bit | What changes | Source |
|---|---|---|
| 64 | The dwords of one console load (`s_buffer_load_dwordx2` to `x16` from a raw view, `global_load_dwordx2` to `x4`) are read by one `rawBufferLoad` for every four, where the offset is a constant whose bytes lie below 2^32. Elsewhere each dword is one call, as before. Each dword still comes from the next title page where it lies there (`tail_pick`). | 64bitMango `759c4d6b`, carried by the Halfwave fork line (0xjohnnydev/VIctory-macOS-halfwave50, `VICTORY_SHADER_OPT=64` in its launcher). |
| 128 | A constant quad permutation in a pixel or mesh program (DPP `quad_perm`, `ds_swizzle_b32` in its quad mode or in a bit-mask mode that stays in the quad) is one quad operation when it is the identity (no read), a broadcast (one `QuadReadLaneAt`) or a swap across X, Y or the diagonal (one `QuadReadAcross*`). Other patterns keep the four `QuadReadLaneAt`s and selects. | notmytempo's `quad_pick` (credit ryriiiigh), carried by the same fork as `VICTORY_QUAD_SWAP=1`. |

Both bits read the same bytes and the same lanes as the lowering without them. Only the number of operations changes. Code: `crates/baremetal-shader/src/emit/lower/shader_opt.rs`.

## How to judge it

The world frame is CPU-bound, so a GPU saving does not show in FPS. Compare the median of the frame line's `gpu` field (`BAREMETAL_TRACE_FRAME_TIME=1`) between runs with the switch unset and set, each on its own warm cache. `BAREMETAL_PASS_TIMING=1` shows which passes changed.

The fork line measured 19 to 29 ms less GPU time a frame for bit 64 on its Wine and D3DMetal route. No measurement exists for this host yet. The experiment ends on 2026-12-15 with a bench verdict in #627.
