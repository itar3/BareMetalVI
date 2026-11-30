# `BAREMETAL_NATIVE_LOCK_SPLIT`

`BAREMETAL_NATIVE_LOCK_SPLIT=1`: on macOS, a list's recording keeps its calls as plain ops under the list's own mutex (chosen at its first call after `Reset` or creation), so render-target binds, clears, texture copies, unordered-access clears and cold pipeline or heap misses no longer wait for `TITLE`; what D3D12 reads at the call (render-target, depth and UAV-clear descriptors, root constants, vertex buffer views) is captured then. At `ExecuteCommandLists` the ops are copied and `TITLE`'s holder replays them into a fresh list through the same entry points (list-local fast paths included); with `BAREMETAL_NATIVE_HOST_THREAD=1` the host thread replays them and the submitting thread takes no `TITLE`. List destruction, resource creation and release, and fence queries still take `TITLE`. Off by default (`glue_split.rs`).

## Measurement

The fork measured a drop in TITLE wait time from about 1,311 to 161 ms per frame in a busy scene. Standalone performance is unmeasured.

[#457](https://github.com/BareMetalVI/BareMetalVI/pull/457) documents this switch. [#414](https://github.com/BareMetalVI/BareMetalVI/pull/414) includes it in the speed stack.
