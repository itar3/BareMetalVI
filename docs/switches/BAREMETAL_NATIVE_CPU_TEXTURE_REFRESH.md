# `BAREMETAL_NATIVE_CPU_TEXTURE_REFRESH`

`BAREMETAL_NATIVE_CPU_TEXTURE_REFRESH=1`: on macOS, every submission also reads whole, in rotation, up to 16 MiB of the sampled textures its tables name (copies that hold only title memory, up to 16 MiB each), so a CPU write the scanner has not reached yet is uploaded before the work that samples it. It wants the descriptor census at every submission (`names_wanted`), which costs lock time of its own; with a census kept for a frame the name set changes less often. Off by default.

## Measurement

Standalone performance is unmeasured.

[#461](https://github.com/BareMetalVI/BareMetalVI/pull/461) documents this switch. [#414](https://github.com/BareMetalVI/BareMetalVI/pull/414) includes it in the speed stack.
