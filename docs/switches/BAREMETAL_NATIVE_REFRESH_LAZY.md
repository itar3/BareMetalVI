# `BAREMETAL_NATIVE_REFRESH_LAZY`

`BAREMETAL_NATIVE_REFRESH_LAZY=1`: with `BAREMETAL_NATIVE_CPU_TEXTURE_REFRESH=1`, the rotation runs over the named textures sorted once per change of the name set (an order-free fingerprint of the names) and checks each only when it is reached, instead of filtering and sorting every name at every submission; the same textures in the same order. Off by default.

## Measurement

Standalone performance is unmeasured.

[#461](https://github.com/BareMetalVI/BareMetalVI/pull/461) documents this switch. [#414](https://github.com/BareMetalVI/BareMetalVI/pull/414) includes it in the speed stack.
