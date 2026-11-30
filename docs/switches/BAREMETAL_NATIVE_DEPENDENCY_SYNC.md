# `BAREMETAL_NATIVE_DEPENDENCY_SYNC`

`BAREMETAL_NATIVE_DEPENDENCY_SYNC=1`: With Metal residency sets, wait for conflicting submissions and passes. Draws, compute, fills, and title fence operations stay ordered. Off by default.

## Implementation details

`BAREMETAL_NATIVE_DEPENDENCY_SYNC=1`: on macOS with residency sets, a command buffer waits only for the queue's earlier submissions whose resources it may conflict with (one shared event per submission) and each encoder only for the earlier passes of its command buffer it may conflict with (a fence per pass), instead of the queue's one chain. Compute passes, render passes with draws, fills and title fence waits or signals stay ordered against everything (their accesses are not known), so blits, clears and disjoint command buffers gain. Off with `BAREMETAL_PASSES_PER_BUFFER`. Tests: `baremetal-metal` `dependencies::tests` (CPU) and `gfx::dependency_sync_tests` (Metal).

## Measurement

Standalone performance is unmeasured.

[#450](https://github.com/BareMetalVI/BareMetalVI/pull/450) documents this switch. [#414](https://github.com/BareMetalVI/BareMetalVI/pull/414) includes it in the speed stack.
