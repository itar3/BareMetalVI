# `BAREMETAL_NATIVE_COLD_SPLIT`

`BAREMETAL_NATIVE_COLD_SPLIT=<passes>`: Limit passes per Metal command buffer when a submission uses a pipeline for the first time. 0 or unset disables it. `BAREMETAL_PASSES_PER_BUFFER` takes priority.

## Implementation details

`BAREMETAL_NATIVE_COLD_SPLIT=<passes>` (0 or unset: off): on macOS, a submission that runs a pipeline no earlier submission ran goes in command buffers of at most that many passes (the same pieces as `BAREMETAL_PASSES_PER_BUFFER`, with `BAREMETAL_NATIVE_DEPENDENCY_SYNC` kept); later submissions stay whole. First world submissions of 64 to 128 passes ran past the GPU watchdog in one command buffer; split in pieces of 4 they did not. `BAREMETAL_PASSES_PER_BUFFER` wins when both are set. Test: `gfx::dependency_sync_tests::a_cold_submission_splits_and_keeps_its_copy_chain_in_order`.

## Measurement

In the fork, cold submissions of 64 to 128 passes exceeded the GPU watchdog in one command buffer. They completed when split into pieces of four. Standalone performance is unmeasured.

[#451](https://github.com/BareMetalVI/BareMetalVI/pull/451) documents this switch. [#414](https://github.com/BareMetalVI/BareMetalVI/pull/414) includes it in the speed stack.
