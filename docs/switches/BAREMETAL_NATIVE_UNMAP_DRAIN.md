# `BAREMETAL_NATIVE_UNMAP_DRAIN`

`BAREMETAL_NATIVE_UNMAP_DRAIN=1`: on macOS, before an unmap, a pool release or a decommit of title memory returns, it waits (at most 2 s, polling every 200 us) until the command buffers committed before it are reported on (`native::drain`, `gfx::drain_committed`), since queued work can still write pages that leave a mapping (#227). Waits over 50 ms and each limit reached are logged, a summary every 200 waits, and totals at a signal exit (`unmap drain at exit`).

Off by default. Set `1` to enable it.

## Measurement

Standalone performance is unmeasured.

[#453](https://github.com/BareMetalVI/BareMetalVI/pull/453) documents this switch. [#414](https://github.com/BareMetalVI/BareMetalVI/pull/414) includes it in the speed stack.
