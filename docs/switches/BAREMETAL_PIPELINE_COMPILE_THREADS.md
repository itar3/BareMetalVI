# `BAREMETAL_PIPELINE_COMPILE_THREADS`

`BAREMETAL_PIPELINE_COMPILE_THREADS=<n>`: how many threads compile pipelines that were put off (`compile_later` in `baremetal-metal`, #605). Unset or not a positive number: half the performance cores (`hw.perflevel0.physicalcpu`), at least 2; without that figure, a quarter of the cores, at least 2. Never more than the cores.

The old pool had one thread per core, which took the CPU from the title's and the host's threads during the compile bursts of the first world frames.
