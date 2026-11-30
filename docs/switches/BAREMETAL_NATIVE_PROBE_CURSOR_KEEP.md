# `BAREMETAL_NATIVE_PROBE_CURSOR_KEEP`

`BAREMETAL_NATIVE_PROBE_CURSOR_KEEP=1`: on macOS, a hot or blank texture probe result that `apply_probes` rejects as stale (an upload, replacement or GPU write in between) moves that texture to the front of its probe list, so the next round reads it first instead of passing over it until the list comes round again. Off by default.

## Measurement

Standalone performance is unmeasured.

[#460](https://github.com/BareMetalVI/BareMetalVI/pull/460) documents this switch. [#414](https://github.com/BareMetalVI/BareMetalVI/pull/414) includes it in the speed stack.
