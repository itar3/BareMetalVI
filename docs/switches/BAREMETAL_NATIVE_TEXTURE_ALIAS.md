# `BAREMETAL_NATIVE_TEXTURE_ALIAS`

`BAREMETAL_NATIVE_TEXTURE_ALIAS=1`: on macOS, a placed, linear, single-level, single-sample 2D sampled texture whose bytes Metal reads as they are (not B4G4R4A4, not a target, depth or UAV, alone at its address, one pool's contiguous pages, Metal-aligned offset and pitch) is a Metal texture over a remap of its pool pages (`wrap_title_span` + `create_texture_over_memory`): no host copy, no scanner, probe or upload, no budget bytes. When its range is remapped to other pages it gets a copy again, filled at that sync. Off by default; speed not measured.

## Measurement

Standalone performance is unmeasured.

[#459](https://github.com/BareMetalVI/BareMetalVI/pull/459) documents this switch. [#414](https://github.com/BareMetalVI/BareMetalVI/pull/414) includes it in the speed stack.
