# `BAREMETAL_TRACE_MEMORY`

Logs what the host's memory holds, by kind, every few seconds.

## Default

Unset: off.

## Values

`<seconds>` between samples. `0` or a value that is not a number means 10.

## What it logs

Each sample writes a group of `memory by kind:` lines:

- `textures`: texture copies (count, host MiB as Metal counts them, title MiB) by what they are, by format and by size; how many cover the same title memory (the same range, the same start, any overlap) or hold identical bytes (the same hash of their last upload) (`Title::trace_memory`).
- `buffers`: Metal's whole count; buffers over the title's pools, span buffers and wraps of title pages (no memory of their own); the host's own buffers; released pools held for work in flight; depth textures and twins (`NativeHost::buffer_breakdown`).

On macOS it also writes:

- `pools`: the title's pools, how much of them the title shows the host now (each byte once) and how much of them is in memory now (`mincore`).
- `blank textures`: the texture copies whose last upload was blank.
- `views`: the descriptor view table: entries by kind and free ones; for views of memory, the distinct addresses and the distinct descriptions without the address, and which words of the descriptions take more than one value.
- `shader containers held`: vertex, mesh, pixel (graphics) and compute shader containers still in memory (count, MiB), and how many times a container was read again since the start of the run, from the kept-containers folder, from title memory, or not at all (failed).
- `dense pages`: the pages (and MiB) the dense descriptor heaps have made.
- `shader activity`: title-shader library loads and compute, vertex render and mesh pipeline states obtained since the previous sample, prewarm included in the first. Archive hits count when they return a state. These are counts of activity, not live objects or bytes. `system_wired_mib` is wired memory across macOS at the sample, or `None` if unavailable.
- `process`: the process's footprint and what the compressor or swap holds of it (`TASK_VM_INFO`), malloc's own counters across its zones (`mstats`), the title's C runtime heap (live `malloc`, `_aligned_malloc` and kin blocks of `host_posix/ucrt`, counted only while the trace is on; `baremetal_core::trace_counters::TITLE_CRT_HEAP`), and the 8 VM tags with the most bytes in memory or swapped out (`mach_vm_region_recurse`; tags are `VM_MEMORY_*`: 1-11 malloc, 21 IOKit, which is Metal's, 0 untagged, which is the title's own memory and pools).

The `pools`, `blank textures`, `views` and `shader containers held` lines are in `crates/baremetal-gpu/src/native/textures/memory_trace.rs`; `shader activity`, `dense pages` and `process` in `crates/baremetal-metal/src/memory_trace.rs`.

The Metal initialization log gives the residency mode for the run. For a warm comparison use the same save, console profile, cache seed, residency mode and route.

## Measured

An M3 Pro, 18 GB (Series S, headless, 1 December, world from about 120 s): the title's pools were 7.7 GB, 97% of it shown, so they hold no slack to give back; the title's C runtime heap stayed near 0; the view table grew by about 10,000 entries a second (1.8 million after 4 minutes, 1.33 million of them views of memory with only 66,000 distinct descriptions once the address is left out), which is #668.

The trace itself adds the cost of its walks once per sample; not measured.

## Origin

#8 (texture, buffer and shader activity lines); #670 (pools, blank textures, views, process); #683 (shader containers held, dense pages).
