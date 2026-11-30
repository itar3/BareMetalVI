# `BAREMETAL_HOST_QOS`

`BAREMETAL_HOST_QOS=1`: on macOS, the host's own frame threads (native submit, native host, probes, texture scan, drawables) put themselves in the user-interactive QoS class when they start (`baremetal_core::promote_host_thread`, #609). The title's threads are left to `BAREMETAL_TITLE_QOS`.

Off by default. Set `1` to enable it.

## Measurement

Unmeasured on its own. For contrast, on an M4 Pro (24 GB, Series S, warm, headless) `BAREMETAL_TITLE_QOS=all` took the world from 224.8 ms (4.4 fps) to 10,302 ms (0.1 fps) a frame: with every title worker at the top class, these host threads were starved.
