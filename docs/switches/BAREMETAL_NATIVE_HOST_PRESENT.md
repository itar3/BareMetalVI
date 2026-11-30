# `BAREMETAL_NATIVE_HOST_PRESENT`

`BAREMETAL_NATIVE_HOST_PRESENT=1` (with `BAREMETAL_NATIVE_HOST_THREAD=1`): on macOS, `PresentX` is posted to the host thread in order with the submissions instead of waiting for them, so the title starts its next frame while the host finishes this one; at most one posted present waits (one frame in flight). Off by default.

## Measurement

Removing this switch from the full set in the fork dropped performance from 2.95 to 1.9 FPS. Standalone performance is unmeasured.

[#456](https://github.com/BareMetalVI/BareMetalVI/pull/456) documents this switch. [#414](https://github.com/BareMetalVI/BareMetalVI/pull/414) includes it in the speed stack.
