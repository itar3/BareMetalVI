# `BAREMETAL_SHADER_OPT`

`BAREMETAL_SHADER_OPT=64` (a bitmask, decimal or `0x` hex; only bit 64 has a meaning; a translation switch in `TRANSLATION_SWITCHES`, so it is part of the shader cache key): the dwords of one console load (`s_buffer_load_dwordx2` to `x16` from a raw view, `global_load_dwordx2` to `x4`) are read by one `rawBufferLoad` per four instead of one each, where the four's offset is a constant whose bytes lie below 2^32; elsewhere a dword a call as before. `tail_pick` still picks each dword from the next title page where it lies there (`emit/lower/wide.rs`). Off by default.

## Measurement

The fork measured 19–29 ms less GPU time per frame on the Wine path. This switch has no standalone measurement on dev.

[#446](https://github.com/BareMetalVI/BareMetalVI/pull/446) documents this switch. [#414](https://github.com/BareMetalVI/BareMetalVI/pull/414) includes it in the speed stack.
