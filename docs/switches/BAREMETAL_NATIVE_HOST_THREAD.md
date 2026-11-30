# `BAREMETAL_NATIVE_HOST_THREAD`

`BAREMETAL_NATIVE_HOST_THREAD=1`: on macOS, `ExecuteCommandLists` copies its lists' segments under `TITLE` and posts the rest of the submission (barrier ownership, census, texture probes and sync, re-mirroring, encoding, commit) to one host thread ("baremetal native submit"); queue signals and waits are posted in the same order. `PresentX`, a queue's release and `CopyPageMappingsBatchX` first wait until every posted job ran. Off by default.

## Measurement

Standalone performance is unmeasured.

[#455](https://github.com/BareMetalVI/BareMetalVI/pull/455) documents this switch. [#414](https://github.com/BareMetalVI/BareMetalVI/pull/414) includes it in the speed stack.
