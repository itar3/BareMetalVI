# `BAREMETAL_NATIVE_DIRECT_MATH`

`BAREMETAL_NATIVE_DIRECT_MATH=1`: on macOS x86-64, the pure float math imports (`sin` to `sqrt`, `pow`, `atan2`, `fmod` and their `f` forms) are bound with no bridge stub, so each call skips the bridge's two GS-base switches (machdep calls Rosetta emulates); `errno` on a NaN or infinity is set with the host's GS for that call only (`with_host_gs`). Results and `errno` match the bridged functions. Off by default; read once.

## Measurement

In the fork, sampled Rosetta time under math calls fell from about 87 ms to 2–3 ms per frame. This switch has no standalone measurement on dev.

[#445](https://github.com/BareMetalVI/BareMetalVI/pull/445) documents this switch. [#414](https://github.com/BareMetalVI/BareMetalVI/pull/414) includes it in the speed stack.
