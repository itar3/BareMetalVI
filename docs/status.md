# Status (numbers only)

Rows come from `tools/macos/bench.sh --rows`, which reads `tools/macos/run-summary.sh` output for each run log. Scene: the house scene, a saved profile copied fresh for every run and driven by a fixed key script (Enter at 35 s and 100 s). Each run is headless with the host's default switches, 280 seconds, 3 runs, console model series-s (the launcher fixes it). Machine: Mac17,8 (MacBook Pro, Apple M5 Pro), 48 GB. The runs went through the shared queue one at a time; the queue's launcher normally sets six non-default switches, so each was set back to its built-in default (empty or the equivalent value; the output size and upscaler switches log a harmless "expected" line when empty). Peak memory is the largest process footprint on the draw-count lines, sampled every 64 frames. The fps columns count only from the start of the world: the first draw-count report (one per 64 frames) whose draw count grew by at least 1000 since the previous report. Menus and loading draw 64 to 704 per report in these logs; the world draws tens of thousands. Median and p10 fps are taken from the run summary's frame-rate rows from that report on, and seconds to world is the time of that report since the first log line. A run that never gets there shows `no world`. The 1000 threshold was read off these three runs only. Date of the runs: 2026-11-30.

| commit | scene | mode | median fps | p10 fps | seconds to world | refused programs | draws without a pipeline | GPU errors | ended | peak memory |
|---|---|---|---|---|---|---|---|---|---|---|
| 76c23fa63 | house | headless | no world | no world | no world | 27 | 0 (0.0%) | 0 | time limit | 12298 MB |
| 76c23fa63 | house | headless | 2.5 | 1.8 | 224.6 | 90 | 27912 (2.0%) | 0 | time limit | 15676 MB |
| 76c23fa63 | house | headless | 4.7 | 3.5 | 168.8 | 88 | 23790 (1.8%) | 0 | watchdog/kill line | 15790 MB |

spread: median fps 2.5-4.7

Run 3 ended on a watchdog/kill line: it is a failed run, not only a column value. Run 1 took a different path: it never reached the world (its draw count stayed at menu level, 64 to 704 per report, to the end), so its fps columns are `no world`. With three runs that disagree this much (one without a world, two with 2.5 and 4.7 median fps, one of them failed), this baseline is a first reading, not yet a stable reference to compare pull requests against.
