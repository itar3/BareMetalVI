> Frozen: no new entries. Investigation notes go in the issue; reference text goes to topic docs. Code comments still cite these files, so nothing is removed. Files of the old Windows host cited below are at the tag `last-windows-host`.

# Native host notes, continued

Sections moved out of [native-host.md](native-host.md) to keep it under the size limit.

## `MiniDumpWriteDump` (dbghelp.dll)

`host.rs` and `minidump.rs` write a small minidump to the caller's file and returns TRUE. It does not write the full dump Windows does: no thread list, module list or memory. The dump has:

- the header (`dump_type` as its flags);
- a system-information stream (AMD64, Windows 10.0 build 26100, the host's CPU count);
- the exception stream, with the faulting thread's `CONTEXT`, when `MINIDUMP_EXCEPTION_INFORMATION` is given;
- the caller's `MINIDUMP_USER_STREAM_INFORMATION` streams as given (Breakpad passes its own there).

Everything the caller points at is read fault-free (`safe_read`). Unreadable exception information leaves the stream out, and an unreadable context leaves the context out. At most 256 caller streams of at most 64 MiB each are copied; those limits are ours. `process`, `pid` and `callback` are not used: the dump is always of this process.

Why (#10): after the title's watchdog stops it (`image+0x23cf683`), its Breakpad reporter faults again at `image+0x55e56f8`, in the report path. Those runs logged `GetProcAddress: not implemented dll="dbghelp.dll" symbol=MiniDumpWriteDump`. Later builds resolved it to a stub that failed with `ERROR_NOT_SUPPORTED`. Not verified: whether a dump that succeeds lets the reporter finish without the second fault. That needs a windowed crash run on this build.

Guesses: the console's system reports itself as Windows 10.0, and the build is the GDK's (26100). Tests:

- `minidump::tests` (header, system information, exception stream and context, unreadable pointers, the caller's streams)
- `kernel::tests::native_module_paths_main_exports_dbghelp_and_callers`, step 3, which writes a dump through the bridge into a real file

## The recompiled (arm64) path: CPU features and diagnostics (#166)

**CPU features.** `IsProcessorFeaturePresent` (`host_posix/system.rs`) reports SSE through SSE4.2, RDTSC, NX, CX16, XSAVE and RDRAND on every host, and AVX and AVX2 only on the arm64 path, whose recompiled code lifts them; the Rosetta path keeps the answer it had before that port. The runtime's CPUID (`rt_host.c`, `rt_cpuid`) answers as a retail Zen 2 with the console's core count ([recompiler.md](recompiler.md), "Runtime"). The GDK reference settles the instruction sets: the Series X|S CPU supports AVX2, BMI and FMA, and not AVX-512 (#40). Guesses, marked in the code: the console's own `IsProcessorFeaturePresent` answers yes for AVX and AVX2 (the reference gives the instruction sets, not that function's answers), and the CPUID family, model and brand string match a retail part rather than values read from a console (the title's feature checks are the only consumer).

**Diagnostics** (off unless set):

- `BAREMETAL_TRACE_IMPORTS=1`: the switch the Rosetta path's bridge reads (native-host.md, "Bring-up diagnostics"); on the arm64 path the runtime prints one `imp` line per import call, with the thread, the first four integer arguments and the result.
- `BAREMETAL_TRAP_TLS=1`: when lifted code traps (`rt_trap`), also logs the thread's TLS array (its first two slots and the first one's epoch).
- `BAREMETAL_TRACE_RESUME=1`: logs each resume at an unwound context (`resume rip .. ret .. rsp ..`), the landing pads an exception reaches.


## Shader and pipeline cache on disk (native path)

The startup log's `shaders translated before the title` line includes `cached_refused`, the number of cached refusals within `cached`. Subtract it from `cached` to get reused successful translations. `translated` and `refused` count results made during this startup. The next line has `archive_hit` for reused compute pipelines and `total_secs` for the full preparation time.

On by default; `BAREMETAL_NO_SHADER_CACHE=1` turns it off (an empty value or `0` leaves it on). Everything lives under the cache folder (`cache_subdir("native-shaders")`, for example `~/.cache/baremetal/native-shaders/`), never in the repo, and is never sent anywhere. Translations live per translator build under `<translator>/translated/`, while `metal/`, `first-binds.txt` and `containers/` sit beside the build folders and are shared across translator changes (#19). Three layers, each written to a temporary name and renamed:

- **Translations** (`<translator>/translated/`, `baremetal_gpu::shader_cache::native_shader`): the `HostShader` of a console container, including `table_entries` and `splits`, keyed by the container's bytes, the translation `Options` (rectangle lists, extra and copied parameters), and the build key (`baremetal_shader::SOURCE_HASH`: the translator's sources, manifest and build script, the compiler's version and the `Cargo.lock` entries of the packages the translator depends on, not the whole lock file, which made every dependency change anywhere in the workspace a cold cache, #334; the text of `shader_cache.rs` which defines the encoding, the loop limit, and the translator's environment switches that are set, `baremetal_shader::emit::TRANSLATION_SWITCHES`: `BAREMETAL_DEBUG_*` and `BAREMETAL_NO_LOCKSTEP`). Before the switches were in the key, a debug switch did nothing on a warm cache, and a translation made with one was served to later runs without it. The folder is named by the start of the build key, so a changed translator reads nothing old and old folders can be deleted whole. It is the same store and encoding as the Wine path's (`use_shader_cache`), in its own folder; the encoding now carries `table_entries` and `splits` too. A refusal is stored with its reason.
- **Libraries** (`metal/`, `baremetal_metal::disk`): the converter's metallib and shader stage, keyed by the DXIL, the root layout, the entry name, the format and the converter itself (its path, size and modification time). Because `metal/` is shared across translator builds and keyed by the translated DXIL and layout, every shader whose translation output is byte-identical after a translator change hits its cached metallib instead of converting again (#19). When `<native-shaders>/metal/` does not exist yet, `disk::use_dir` seeds it once by hard-linking (falling back to copying) the libraries, pipeline archive and crash markers from the newest non-empty `<translator>/metal/` build folder so upgrading from a per-build cache does not reconvert or recompile once (`disk::use_dir` and `disk::prune` sweep any leftover `metal.seed-*.tmp` staging folder from an interrupted seed; to clear the library cache completely while pre-#72 build folders still survive, delete `<translator>/metal/` too or the whole `native-shaders/`). Each file has a magic and a checksum; a damaged file is a miss and is converted again. `disk::read` refreshes an entry's modified time at most once an hour, and `disk::prune` keeps the 65,536 library files used last (about 58 KB a library, so ~1.4 GB for a full two-set warm-up's 25,246 distinct libraries from 40,644 kept containers, #86, and at most ~3.7 GB full; a single world run caches ~2,730 libraries; anything modified within the hour is also kept) while leaving the pipeline archive and crash markers alone. Test: `disk::tests::shared_metal_folder_seeds_once_from_the_newest_nonempty_build_folder`.
- **Which converter.** At start-up the log names the converter it loaded (`metal: shader converter <path> <size> <mtime> (from BAREMETAL_MSC_DYLIB | the installed default)`, `msc::load_note`) and warns when it is not `/usr/local/lib/libmetalirconverter.dylib`. A tester's run with the copy bundled with Unreal Engine 5.6 (strings say `D3DRendererMetal-30.2`) drew the loading screen's panels but no logo or art, with no refusal or GPU error; Apple's 4.0 beta 3 package drew it (#295). The cause is the converter's generation, not who packaged it. Before 3.0, Apple's converter takes every 1D and 2D texture as an array type (its manual, "Texture arrays"), and 3.0 made plain types the default (its changelog: "Default support for non-array texture types"). The host binds a 2D texture as a plain 2D view, which is what 3.0 and later expect. Through Apple's 1.1 and 2.1, a compute shader's writes to such a texture are dropped and the texture stays zero, with no error: `a_texture_compute_writes_is_copied_back_into_title_memory` fails on 1.1 and 2.1 and passes on 3.0 and 4.0 beta 3 (the rest of the baremetal-gpu suite, 346 tests, passes on all four). With the views made as 2D arrays it passes on 2.1 and fails on 3.0. Unreal's copy is `D3DRendererMetal-30.2`, older than Apple's 2.1 (`31.2`; 1.1 is `20`, 3.0 is `32.47`), so it is of the generation before 3.0. `Msc::open` now refuses a converter older than 3.0, told by an export that 3.0 added (`IRCompilerSetFunctionConstantResourceSpace`, present in 3.0 and 4.0 beta 3, missing from 1.0, 1.1 and 2.1). The log says why (`metal: no shader converter: ... older than 3.0`), and `native-setup.sh` warns about one. Making array views for an older converter instead is possible but not done: every 2D view and directly bound texture would need the other type, for a converter Apple has replaced. No version is logged because the library gives none: its Mach-O current version is 0.0.0, and the C API (`metal_irconverter.h`) has no version call. Because the library cache's keys hold the converter's path, size and modification time, two converters never share cached metallibs. Tests: `msc::tests`.

Missing the converter is now a fast, loud failure instead of three cryptic texture-test panics: `test-native.sh` and `verify.sh` stop before cargo runs with the download instructions (#379). Pointing `BAREMETAL_MSC_DYLIB` at a converter bundled with another tool is not a substitute either: GPTK 4.0 beta 3's D3DMetal ships a `libmetalirconverter.dylib` whose load turns the baremetal-gpu suite from 3 cryptic failures into 129 (`shader_tests` included) - its generation differs from Apple's standalone package, and the standalone download (free with an Apple ID, https://developer.apple.com/metal/shader-converter/) is the real prerequisite (#379).
- **Pipeline states** (`metal/pipelines-<gpu>-<secs>-<pid>-<n>.metalarchive`, then `..-<n>-1`, `..-<n>-2` for the run's later writes, `baremetal_metal::archive`): `MTLBinaryArchive`s of the compiled compute, render and mesh pipelines. At start-up a run loads every archive file of its GPU, written most recently first (a tie by name, which starts with the seconds), up to 2 GiB (`MAX_ARCHIVE_BYTES`; a full offline warm's archive is about 800 MiB, a world run adds 30 to 80 MiB) and 64 small files (`MAX_ARCHIVE_FILES`; every lookup searches them all), and deletes the rest. The files of one run are kept or dropped together (`keep_files`, `keep_runs`), and a run is as new as its newest file. Small runs are kept newest first while their files come to 64 at most (the newest run stays whatever its number) and their bytes fit (`the_count_cap_counts_files`). A run with **one file** of 256 MiB or more (`BIG_ARCHIVE_BYTES`, a guess well above a world run's 30 to 80 MiB) is a warm: warms take the byte budget first and don't count toward the 64. The sum of a run's files does not make it one: a cold run's parts can add up to more than that, and three such runs would push out an 800 MiB warm (the review of #275, `cold_runs_in_parts_do_not_push_out_a_warm`). On a Mac nothing writes a warm now (`translate --cache` makes no pipelines there), and older builds' are single files. A build from before this change that shares `metal/` takes each part for a run of its own, so its caps can delete some parts of a run and keep others; the pipelines lost are compiled and added again. Since loading doesn't stamp a file, write age is all the caps see, and until #207 a warm every run hit was the oldest file and went first, after 64 later runs with a miss or about 1.2 GiB of newer files (`archive::tests::a_warm_archive_outlives_newer_small_run_files`) and any Metal refuses (another GPU or OS version). Loading a file does not touch it: until the review of #178 it did, so every file loaded tied on the same time and the cap deleted an arbitrary set, not the oldest (`archive::tests::the_cap_keeps_the_newest_archives`). A pipeline is looked up in all of them with `FailOnBinaryArchiveMiss`; on a miss it is compiled as before and queued for an archive of the run's own. A `pipeline-archive` thread adds what is queued every 5 s and, once the archive holds 128 pipelines (`MAX_WRITE`) or the first one added has waited 60 s (`WRITE_EVERY`; the wait doubles after every 8 such timed writes of a run, to 32 min at most, so a long run that misses a little all the time makes about 40 files in its first four hours rather than 240: `a_long_run_writes_less_often`), begins another archive to add to and writes this one to a file of its own (a write takes from half a second to several seconds, and a cold world frame's thread once waited for 21 of them, 10 s). The exit paths below, and the backend when it drops, add and write what is left. **An archive is written once, and only looked in from then on.** Adding to one that was written and writing it again loses pipelines (macOS 26.5, with and without Rosetta). Of 16 converted pipelines saved two at a time, 2 were kept, and half of the writes failed (`expecting 'fragment' stage in pipeline no. ..`), which nothing logged; of 600 small ones saved eight at a time, 280 were kept and no write failed. **A write must also be small.** Metal's compiler service can crash on a big one, and the write then fails with `XPC_ERROR_CONNECTION_INTERRUPTED`. On an M5 with macOS 26.5.1, under Rosetta, 1,123 kept compute pipelines (about 475 MB as files) failed together, and each half was written. The limit for those was about 415 MB however many pipelines that was: smallest first, 1,102 were written (413 MB) and 1,103 failed; largest first, 391 (415 MB) and 392; by name, 993 (414 MB) and 994, with the same results twice more. **Size is not all of it.** Later, 1,942 kept compute pipelines were written **in one file of 821 MB**, with no crash. Making those first took 1 s (they were already in macOS's cache) and adding and writing them 18 min; making the 1,123 took 3 min, and adding them under a second. Whether that is why one failed and not the other is not known, nor what else the failure needs, so small writes and the split are precautions. At 128 a write, the 1,942 made 16 files, the largest 66 MB, in 18 min too, and a later run found all of them both ways. Of made-up pipelines, 3,000 small ones (38 MB) and 400 larger ones (98 MB) were written. Render and mesh pipelines, other Macs and other macOS versions were not measured. With one write 60 s after the first add (a step in this change, never on `dev`), all eight game runs failed their first write (1,050 to 1,680 pipelines). `dev` does not log failed writes, so whether it loses these the same way is not known. Metal does not give an archive's size before it is written, so the limit is a count. Guess: 128 is well below what failed (those 1,123 made 9 files, the largest 63 MB). A write that still crashes the service is split (`Archive::write_out`): each half is added to a new archive and written to a file of its own, down to one pipeline, and only one that fails by itself is lost. With the limit off, the real 1,123 failed once, were split, and all were found by a later run (before the review of #275; its changes to the split were tested with made-up failures only). `BAREMETAL_TRACE_ARCHIVE=1` logs the split. A split goes on for 1 s in each of the writer's rounds (`SPLIT_FOR`), so that an exit does not wait for all of it, and for the exit's 5 s at an exit. The first part is always begun; after that time no other is (`a_split_goes_on_in_the_next_round_and_an_exit_begins_no_part_late`), and no more pipelines are added again, as each can take Metal half a second or more. An add or a write under way can pass the time. What is left goes first in the next round, a part not whole in the archive it has, so that slow adds do not make small files. At an exit what that part holds is written, and the rest is lost, with a line in the log (`a_part_added_slowly_keeps_its_time_and_goes_on_in_its_archive`). Other failures (a full disk) are not split. A failed write is logged as `metal: N pipelines could not be written to ..`; its pipelines are in no file, and a later run adds them again. Checked in game (24 GB M5, Series S, 1280x720, two 300 s runs of one build, 29 November): the first wrote its 1,116 pipelines in 10 writes of 0.1 to 0.8 s, none lost; its lookups began with 748 found and 1,113 not, the second's with 1,859 and 1, and the second ended with 3,012 found and 3 not. Making the 1,859 compute pipelines before the title took 5 s and 6 s, as before (5 s), and no gain in frame rate was shown: macOS's own cache probably did much of that work already. Tests: `a_full_archive_is_written_at_once_and_another_begun`, `a_write_that_crashes_the_service_is_split_and_all_are_kept`, `only_a_pipeline_that_crashes_the_service_alone_is_lost`, `an_exit_keeps_its_time_through_several_writes_and_failed_ones`, `converted_pipelines_saved_one_at_a_time_are_all_kept` (2 of 16 before), `pipelines_added_are_written_later_or_at_the_exit_each_in_one_file`, `the_files_of_one_run_are_kept_or_dropped_together`. No lookup or compile waits for a write or an add. Until 29 November the write held `Archive::changing` for reading across `serializeToURL`, and a compile's add, taking it for writing, waited for the whole write; std's `RwLock` on macOS then makes every new reader wait behind the waiting writer, so lookups stopped too (a run before #178 logged one write at `archive written 4545 ms` and `lock_max_hold=4586.8`). Now a compile only queues its pipeline. The writer adds the queue under the lock for writing, then writes without it. Each round adds for at most about 5 s, the writes of full archives included (`round`); what is left stays queued, so a burst of new pipelines cannot put the write off without bound. A lookup takes the lock with `try_read`; while the writer holds it, the lookup searches every archive but the one being added to (`Archive::settled`: the run's own archives no longer added to, written or being written, newest first, then the loaded files). `settled` is swapped in `Archive::write` when another archive is begun, under a mutex never held across a Metal call. A cold add, which can take as long as a compile (`b538852f` about 51 s; #108 logged adds of median 405 ms, p90 2.4 s, at most 44.6 s), holds up only the writer. Until #108 such a lookup searched the loaded files alone, so it also missed everything the run had already written. Shortcut: a pipeline in the archive being added to (added since the last write: up to 128 pipelines, over 60 s, or up to 32 min late in a long run once the timed write has doubled) that the run asks for again during an add is compiled again (Metal's own cache usually makes that quick) and queued twice. Tests: `archive::tests::a_lookup_during_an_add_finds_what_this_run_wrote` (fails on the code before #108: the pipeline the run wrote is missed and compiled again). Tests: `archive::tests::a_compile_does_not_wait_for_a_write` and `a_lookup_does_not_wait_for_an_add` (both fail on the code before), `a_write_adds_for_its_budget_and_keeps_the_rest_queued`. A run with no misses writes no file. Before this (29 November), all runs and builds shared one `pipelines-<gpu>.metalarchive` and each wrote back what it had loaded plus its own additions. An offline warm (`baremetal translate --cache`) that ran for over an hour beside the game runs rewrote the file every few seconds from its own copy, replacing what the runs had added, while the runs replaced the warm's. The file swung between 16 and 807 MiB within ten minutes, and past the old 512 MiB cap the next run deleted it and compiled cold. So one tree's x86 runs compiled 1,646 and then 1,584 compute pipelines before the title, from the same binary, while another tree's run beside them made its 1,906 in 4 s. The old file is still loaded (and never written) by this build. Metal also leaves a `gpuarchiver-XXXXXX` folder (hundreds of MB for a world's archive) in `<user cache folder>/<bundle id>/com.apple.gpuarchiver` for each archive it writes and never deletes it; at one write every 5 s, runs left over 200 GB in a day there and filled the disk. A write now deletes the folder it made (writes by our processes take a lock file beside that folder, so only that write's folder is new), and start-up deletes any older than an hour. Guess, marked in the code: the folder is scratch for the write, since an archive whose folder is deleted is written again and loaded with every pipeline. Tests: `archive::tests::archives_open_side_by_side_keep_each_others_pipelines`, `writing_the_archive_leaves_no_metal_folders`, `a_later_run_keeps_what_earlier_runs_put_in_the_archive`, `an_archive_over_the_size_cap_starts_fresh`. Limit: a pipeline reaches the file only once the writer has added it and written the archive. A round adds for at most 5 s, and when it leaves pipelines queued the next round starts after 50 ms instead of 5 s (`BACKLOG_PAUSE`): before #217 a cold run queued pipelines faster than it added them, one round per 10 s, and the queue grew. At exit, what is still queued is added and written, full archives within the 5 s of adds and the last one after them (a failed write is split only within that time), waiting at most 8 s in all (`save_pipelines_before_exit` in `apps/baremetal`, once per process; `baremetal_metal::save_pipeline_archives`), since the title's archive is in a static that is never dropped. An `atexit` hook covers the title's `ExitProcess`, `TerminateProcess` and CRT `exit`, and `main` returning. The signal stop calls it before `exit`, and the fatal-fault stop calls it in its hook, since a fault ends in `abort()`, which runs no `atexit` handler. While a backlog lasts, the writer holds `changing` for writing nearly all the time (5 s of adds, a 50 ms pause), so lookups leave out the archive being added to: a pipeline this run queued and not yet written and asks for again (another pipeline-state object) is compiled again until it is written. That is a miss, not a wrong hit, and no worse than before #217. Before #108 the lookups searched only the loaded files then, and missed what the run had written too. A run killed outright (SIGKILL, a reset of the Mac) loses its queue and what was added since the last write: up to about 60 s of it (up to 32 min late in a long run, for archives that are not full), a round's adds and write, and parts of a split not yet written (about 5 s before, when every write rewrote the whole archive); until a pipeline is written the run itself finds it in its own caches, not in the archive. With no files loaded, nothing written yet and the writer adding, a lookup is a miss without asking Metal (Apple doesn't say what `FailOnBinaryArchiveMiss` does with an empty list). `BAREMETAL_TRACE_ARCHIVE=1` prints `metal: pipeline archive round: added N in M ms, K still queued` for every round that adds (M includes the writes of full archives), and `metal: pipeline archive write: N pipelines in M ms, write K` for every write that worked (failed ones take a number too). It also prints `metal: pipeline archive lookups so far: F found, M not, L files loaded; while the writer added: f found, m not` after a round (f and m are the lookups among those that found the writer holding `changing`, so they searched without the archive being added to) (every 5 s, sooner with a backlog) when they changed; only lookups in our archives count, not what macOS's own cache saves (`lookups_are_counted_once_as_found_or_not`). Tests: `a_write_adds_for_its_budget_and_keeps_the_rest_queued` (the count left, and the exit save), `a_lookup_with_nothing_to_search_is_a_miss_without_metal`. Guess, marked in the code: Apple does not say an archive may be added to while another thread reads it, so the writer adds under a lock (`Archive::changing`) that a lookup of the run's own archive also takes, and a compile after a miss does not name the archive. `compute pipelines made before the title; starting it` also logs `conversions_hit`, `conversions_miss`, `archive_hit` and `archive_miss` (`baremetal_metal::disk::counts`, `baremetal_metal::archive_counts`), and `tools/macos/run-summary.sh` summarises the startup phases and `--compare` warm-up times (#19). Reading the frame log: `metal: compute pipeline from the archive` is written only for lookups of 20 ms or more, which a hit never takes, so a warm run shows about none there.
- **Pipelines off the frame** (`Metal::create_compute_pipeline_within`, `create_render_pipeline_within`, `metal::within`, `Title::compile_wait`): a cold first world frame made about 210 compute pipelines one after another on the render thread, 97 s of Metal compiles and 10 s of library conversions in a 122 s pause; with only those moved off it, the same frame still ran into the title's 30 s watchdog on the library conversions and compiles of some 800 render and mesh pipelines. Every compute, render and mesh pipeline is now converted and compiled on a `pipeline-compile` thread (as many as cores, taking the pipeline asked for last first: that is the one a frame may be waiting for), and the device has `shouldMaximizeConcurrentCompilation` on. The frame that first asks for a pipeline waits for it only while it has budget left (`prewarm::FrameBudget`, the 10 s of the translations above); past it, it waits 20 ms a pipeline, which is enough for one the disk cache and the archive hold, so a warm frame that outlasts its budget still puts none off, until one is not made in that time; then not at all (`glue::compile_wait`; 20 ms each for 800 would be 16 s, and a fixed 2 s of them made each later cold frame 12 s instead of 10). A guessed pipeline is logged (`guessed pipeline`) once it is made, not at each draw that asks for it meanwhile. Past that the draw or dispatch is dropped that time, nothing is cached (`ShaderStats::put_off`), and a later one picks the pipeline up once it is made, without waiting (a first version waited again inside each later frame's budget, and the frames after the first stalled 10 s each in turn); the ones put off compile side by side meanwhile. The log says `pipelines put off for their compiles so far put_off=<n>` at each power of two. As with translations this is a host policy, not console behaviour: a pass the title runs once in such a frame stays undone. The 10 s compile deadline and crash memory of render pipelines cover compute and mesh pipelines too (#243); the deadline is 60 s now that compiles run side by side off the frame (a cold world frame's took up to 15 s each), and the slow-compile and at-submission archive writes of #243 are the `pipeline-archive` thread's. Tests: `metal::tests::a_pipeline_still_compiling_is_picked_up_later`, `shader_tests::a_compute_pipeline_put_off_is_made_by_a_later_use`, `shader_tests::render_pipelines_come_from_the_translated_shaders_and_the_streams_state`.
- **Old builds** are deleted: each run stamps its build folder (`last-used`), and a background thread at start-up deletes all but the three used last, its own always kept, and never one stamped within the hour (both `game-run.sh` slots share one cache folder, so another run may still be using it) (`shader_cache::prune`). The stamp holds the source tree the binary was built from (`CARGO_MANIFEST_DIR`), and each tree's newest build folder used within 24 hours is kept too. A warm-up ahead of a run (`baremetal translate --cache`) opens the cache the same way, so it counts as a use. Before this, with five or six trees sharing one run queue, a tree's folder was deleted by other trees' runs an hour after its last use (29 November: six build folders between 06:59 and 08:47, lighting's 92 minutes after its last run). A folder warmed for a queued run could go before that run started, and the run then translated cold. Test: `each_trees_newest_build_outlives_other_trees_runs`. Only folders named by 16 hex digits are touched, so shared `metal/`, `containers/`, `linked/` (which prunes its own `<build>` subfolders the same way, `linked_cache`) and `first-binds.txt` stay; the same background thread prunes unused converted library files in `metal/` (`baremetal_metal::disk::prune`). The Wine path's folders are not pruned, since asking Wine for file times has hung its workers (#50). Tests: `shader_cache::tests::old_build_folders_are_pruned`, `shader_cache::tests::native_cache_separates_translations_by_build_and_shares_metal_folder`, `linked_cache::tests::old_linked_build_folders_are_pruned_keeping_recent_and_current`, `disk::tests::old_unused_libraries_are_pruned_while_recent_and_non_library_files_stay`.
- **Reading the log.** The `native shader translation ms=.. hit=..` and `metal: library conversion .. ms (.. from the disk cache: ..)` lines are written only for work of 20 ms or more, which a hit never takes, so every such line says `hit=false`, even when nearly everything hits. That is what made a tester's warm runs look as if they missed everything. `BAREMETAL_TRACE_SHADER_CACHE=1` adds a `native shader cache so far` line to each frame log (every 64 frames), with `shaders_cached` and `shaders_translated` (translations from the cache and made, `shader_cache::counts`) and `libraries_cached` and `libraries_converted` (Metal library lookups that found or missed their entry, `baremetal_metal::disk::counts`). We checked the keys on our own logs (27 November, about 20 groups of runs that share a slot and a build folder). Each group's first run had 3,600 to 4,600 slow translations, and the later runs of the same build had 0 or 1. The exceptions (52 to 790) were shaders the first run never reached: the cold run was killed by the watchdog before prewarming finished, or the warm run went further. Most of those containers had never missed before. No key part changes between runs: the container's bytes, the `Options` text, the build key (the translator's sources, `Cargo.lock`, the compiler, this encoding, the loop limit), and, for libraries, the DXIL, the root layout text, the entry and the converter's path, size and mtime. Translations are cold again after any change to `baremetal-shader` (except its `*_tests.rs` modules, which `build.rs` leaves out of the hash; `tests::test_modules_are_test_only` checks each is declared under a `cfg(test)`), `Cargo.lock` or `shader_cache.rs` (a new `<translator>/translated` folder), while `metal/` (converted libraries, `pipelines-<gpu>.metalarchive`, and `crash-<key>` markers) stays warm for every shader whose translated DXIL and root layout are unchanged (#19). Each `game-run.sh` slot has its own cache folder. Warm runs that still hit the title's watchdog (+0x23cf683, then +0x55e56f8) had no slow translations or conversions. Their world frames' first binds ended 23 to 27 s before the fault, and nothing was presented after that, so the stall there is not shader work. Tests: `shader_cache::tests::a_second_run_reads_the_first_runs_translations`, `shader_tests::byte_identical_dxil_across_translator_builds_reuses_metal_library_and_crash_cache`.
- **Compiler crashes** (`metal/crash-<key>`, `baremetal_metal::disk::remember_crash`): Metal's compiler service crashes on some pipelines (`XPC_ERROR_CONNECTION_INTERRUPTED`, or `Compiler encountered an internal error` on macOS 15; see [#181](https://github.com/LakshanSivakumar/Native-Baremetal-macOS/issues/181)), and Metal retries before it reports the crash: about 0.7 s a pipeline on macOS 27, about 30 s on macOS 15, on the frame. The same seven G-buffer pipelines crashed it in every run of the world (`vertex a1785729710c22b3 pixel 80b896aafd2ec5f4` and six others), so the crash is the pipeline's, not the load's. Render, mesh and compute pipelines each compile on a thread of their own (`archive::compile_render`, `compile_mesh`, `compile_compute`); one that takes over 60 s is refused for the run (10 s while the frame's thread waited for it; see "Pipelines off the frame"). A crash, reported in time or after the deadline, is remembered by the stage DXIL and the OS build (`kern.osversion`), so later runs refuse the pipeline at once ("Metal's compiler crashed on it on an earlier run"). An OS update, or deleting the files, tries them again. A pipeline that compiles correctly but takes over 60 s is refused for that run, and when its compile ends without an error it is queued for the archive then (`Archive::keep_late`, on the compile's own thread), so the next run finds it there. Before, it was dropped, so a pipeline that compiles cold in nearly a minute was refused in every run: compute `b538852f58c99307` takes about 51 s cold on an M5 Pro outside a run (52 s after #43 changed its bytes), and over 60 s in the world beside other compiles. All three runs of #43 refused it, dev passed only from a warm Metal cache, and the interior entry lost about 450 frames to the pipelines put off around it. Tests: `archive::tests::a_compile_that_succeeds_past_its_deadline_is_kept`, `a_pipeline_kept_late_is_in_the_archive_for_the_next_run`. A compile that ends in a crash also spends the rest of that frame's pipeline budget (`glue::compile_failed`, `prewarm::FrameBudget::spend`): in a run on 27 November (commit 38786fd) nine `XPC_ERROR_CONNECTION_INTERRUPTED` refusals, all in `frame~2259` between 05:19:27.027 and 05:19:34.304, spent 7.3 s of one frame waiting for compiles that died, about 0.85 s each. With the budget spent the frame's other new pipelines are put off as they are past its budget, and made in later frames, where the crash memory refuses the bad ones at once. A frame a crash spent is handed no new pipeline at all: `glue::compile_wait` gives it not even the 20 ms window a pipeline the archive holds takes (`FrameBudget::spent_by_crash`), because the compiler service is down for the rest of that frame. In the run after the fix (commit d52860e7) the first crash of `frame~2347` (`vertex a1785729710c22b3 pixel 80b896aafd2ec5f4`, after a 677 ms mesh compile) spent the budget, and the same frame's next pipelines were put off within 22 ms (`put_off` 1, 2, 4); 15 frames logged the warning and none paid a second crash. Earlier, with only the budget spent (d52860e7's first form), 12 pipelines of one frame were still tried in 0.22 s and each failed at once, refused and remembered as a crash of its own although the service being down was not the pipeline's fault. It is a host policy, as above: the crashing pipeline's own compile still costs the frame what Metal spent on it (677 ms in that run; up to the frame's remaining budget, about 10 s on macOS 15). One warning a frame says so: `a compile crashed Metal's compiler; no new pipelines this frame`. Tests: `prewarm::tests::a_spent_frame_starts_the_next_one_whole`, `native::glue::a_compiler_crash_spends_the_frame_budget`.

  A pipeline is looked up by the keys its compiles record (#18). Each pass of a split mesh program records a crash under its own key (its mesh, amplification or empty, and pixel DXIL), and a mesh found in the vertex slot under that mesh key; before, only the first pass was looked up, and such a mesh under the vertex pipeline's key (`[vs, ps]`), so a pipeline that crashed the compiler on these paths was compiled, and crashed it, again on every run. `select_render_stages` now looks up every pass before the first is prepared, and a mesh in the vertex slot once the converter has reported its stage; the vertex lookup still comes before the conversion. The keys are unchanged, so markers already written still apply, and there is one per pass: one key for the whole program would refuse more variants. Tests: `gfx::compile_tests::a_split_mesh_with_a_marked_later_pass_is_refused_before_compilation`, `unmarked_split_mesh_passes_are_not_refused`, `a_guessed_mesh_is_refused_by_its_mesh_marker_after_stage_identification`, `ordinary_vertex_and_single_mesh_use_their_existing_markers`.

- **Prewarming** (`BAREMETAL_NO_SHADER_PREWARM=1` turns it off): each distinct shader the title registers is handed to the `shader-prewarm` threads (the performance cores but two, at least two, at the lowest priority of the default QoS class so the title's threads go first; `BAREMETAL_PREWARM_WORKERS=<n>` sets the number; a title thread that waits on a translation one of them holds lends it its priority) that call `Shader::native()` and drop the result, so translation happens during the title's load, off its threads. Without it the first world frame binds about 1,300 pipelines for the first time and translates each inline on the render thread; large compute shaders take 190-600 ms each (mostly structurisation), 60-70 of them add up to 25-29 s, and the title's own 30 s watchdog kills the game. `native()` is a `OnceLock`, so a bind that beats the pool waits for or does the translation itself, as before. The log says `shaders prewarmed n=<n> pending=<queued> dxil_mb=<held>` at each power of two; `dxil_mb` is the DXIL the prewarmed translations keep. Measured cold on an M5 Pro (series-s, 2026-11-27): the title registers about 21,600 shaders, the pool spends about 640 CPU-seconds on them (two thirds in the ~700 compute shaders of 64 KB or more; there are no larger pixel or vertex shaders), and the translations keep about 40 MB of DXIL while their containers are let go, so the prewarm adds no measurable peak memory (peak RSS 9.1 and 13.9 GB with it, 16.0 and 16.4 GB without; the spread between runs is larger than any effect). The world frame came 3-87 s later with it in those runs, within the spread of runs without it (158-202 s). On a cold cache, a pool of all cores but two took the cores the title's own threads needed: on an M5 Max (6 performance cores of 18; series-s, 27 November, a fresh cache folder per run) 16 workers dropped about 216 frames of the boot movie and menus in their first 50 s (39 seconds had a gap over 50 ms, the longest 1.9 s), and 4 workers about 50 (7 seconds, the longest 0.85 s), against about 70 for a warm cache with 16. With 4 the world still loaded (frame 2538 at 170 s, 1024 pipelines put off, no watchdog). Twelve of the 16 in the utility class was worse (freezes of up to 7 s): a title thread waiting on a translation a starved utility worker holds waits on its `OnceLock`, and the utility class keeps a thread on the slower cores. The pool takes first the shaders an earlier run bound (`baremetal_gpu::prewarm`). Each first bind adds the shader's short hash to `first-binds.txt` in the cache folder, beside the build folders. It names containers, not translations, so it outlives a translator change. The list is rewritten every 64 new entries through a temporary name, so a run the watchdog ends loses at most 63, and it holds at most 16,384. The next run reads it and queues those shaders ahead of the others, in the title's order within each queue. The log says `shader prewarm pool started threads=<n> first_binds=<listed>`. Tests: `prewarm::tests::shaders_bound_before_come_first`, `the_pool_is_the_performance_cores_but_two`, `the_list_keeps_earlier_runs_and_adds_this_ones`. For a run with no list (a tester's very first run), each frame has a budget of 10 s of wall time from its first new host pipeline (`glue::pipe`, `prewarm::FrameBudget`). Wall time, because the frame's thread also translates inline elsewhere (rectangle lists, extra parameters, thread counts): a first version that counted only the time spent making pipelines began putting them off 23 s into the frame. Once the budget is spent, a pipeline whose shaders are not translated yet is put off: its draw or dispatch is dropped that time, the result is not cached (a later draw makes it), and its shaders go to the front of the pool. The log says `pipelines put off for their translations so far put_off=<n>` at each power of two. This is a host policy, not console behaviour. It drops work only in a frame that would otherwise be held past the title's 30 s watchdog. A pass the title runs only once in such a frame stays undone. Guessed graphics pipelines' rectangle-list and extra-parameter translations (`glue::guess`), linked mesh+pixel translations (`glue::make_host_pipe`, `Shader::linked_ready`, cached on disk in `linked/<build>`), and thread-count compute translations (`glue::thread_pipe`) are budgeted the same way. Once the budget is spent, one that is not made yet (`Shader::rect_ready`, `Shader::linked_ready`, `Shader::threads_ready`, or not on disk, `shader_cache::native_present`) runs on a `shader-put-off` thread, one per variant at a time, and the draw or dispatch is dropped until it is done. In a warm run on 27 November, one such extra-parameter translation took 114 s inline in the world frame. Test: `prewarm::tests::each_frame_has_its_own_budget`.
- **Translation time of the largest compute programs** (#64): the full indirect-light path (console compute descriptions answered) registers about forty compute programs of 160 to 250 KB. Three walks in `emit/lower.rs` went through the whole program for one value (`spill_of_missing` for each SGPR with no host value spilled to a VGPR lane, `width_bits_or_null_test`, and `def_inst` through its block), so one such program took 48 s offline to be refused and minutes on a prewarm worker; five of them held the four workers for a whole run, and a title thread that bound one waited for it inside `glue::pipe`, under the title's lock, with every other render worker behind it (the world froze at its third frame, GPU idle). They now read two indexes made once per program (`Lower::users`: the phis and instructions that read a value; `defs`: where it is written): 1.7 to 2.3 s for the same six programs (M5 Pro, six at once), same refusals at the same addresses. A sweep of the world corpus gives the same output for every shader.
- **Warm-up ahead of a run** (`baremetal translate --cache`, no paths, on a Mac; `apps/baremetal/src/warm.rs`): translates the containers earlier runs kept, on every core (`--jobs`), with no title running. It is meant for the first run after the translator changed: that run's cache is cold, and its prewarm otherwise translates everything while the title loads (about 21,600 shaders, 100 s on 12 cores of an M5 Pro, measured 27 November). Each container a run translates is kept as the title passed it, once, under its short hash in `<cache>/native-shaders/containers` (`prewarm::keep`, from `Shader::native`): beside the list of first binds, so it outlives the build folders. A file whose bytes are not its name's is skipped. The warm-up does not read the game's files, as the Windows one does: the title hands the native host pieces (code, metadata, `graphics_containers` and `compute_container`) and the container is put together here, so the containers in the game's shader archive are other bytes with other cache keys. Measured on a full cache (27 November): of 25,985 distinct containers found in the files, 58 were the run's. Not covered: the translations a run asks for by how a shader is drawn (rectangle lists, extra parameters, thread counts), and the Metal libraries and pipelines, which need a pipeline's root layout and state; the run still makes those, and `--pipelines` stays Windows-only. No switch of its own: `BAREMETAL_NO_SHADER_CACHE` turns the keeping off with the cache. Measured on an M5 Pro, 24 GB (27 November): a run to the world keeps 21,596 containers, 322 MB. With four open pull requests merged that change the translator (a new build folder, empty), the warm-up went through all of them in 67.9 s on every core: 17,469 translated, 4,127 refused, none damaged. The cold run's prewarm took about 100 s for the same work, with the title loading beside it. The caches earlier runs filled hold as many entries with 6,141 and 5,429 refusals, on older translators. The run after it found them: `shaders_cached=21564 shaders_translated=2` at frame 1920 (`BAREMETAL_TRACE_SHADER_CACHE=1`), and its prewarm was done 19 s in, as on a warm cache. Tests: `warm::tests::the_warm_up_translates_what_a_run_kept`, `prewarm::tests::kept_containers_read_back_and_damaged_ones_do_not`.
- **Linked mesh pairs in the warm-up** (`#13`, `#112`): a mesh draw links its mesh program to its pixel program (`Shader::native_linked`), a translation of its own with its own cache (`<cache>/native-shaders/linked/<build>`). The warm-up above made only single translations, so the first run after a translator change still put off the world's first mesh draws until their pairs were linked (`put_off` and `mesh_refused` at world load, gone on the next run). Now each pair a run links is noted as an empty file `<mesh>-<pixel>` (short hashes of the kept containers; `<mesh>-none` with no pixel program) in `<cache>/native-shaders/linked-pairs`, dated by its last use (`prewarm::keep_pair`), and `translate --cache` links every noted pair into the linked cache after the single translations, printing a `mesh pairs` line. A pair whose container is gone or damaged is counted and skipped. Vertex and pixel programs are not linked on the native host (each is translated alone), so there are no vertex pairs to warm. Not done: the prewarm before the title (`warm::before_title`) does not link pairs. Measured on an M5 Pro (29 November), two first runs after a translator change, each after `translate --cache`, 200 to 240 s: with no pairs noted, the world load put off 322 pipelines (134 draws waiting on their translation) and refused 132 mesh draws for want of a pipeline (`mesh_refused_no_pipeline`). With 544 noted pairs (538 linked, 6 refused by the translator), it put off 0 and refused 0 mesh draws to frame 2048. Tests: `warm::tests::the_warm_up_translates_what_a_run_kept`, `prewarm::tests::linked_pairs_are_noted_once_and_read_back`.
- **Prewarm before the title** (`BAREMETAL_PREWARM_FIRST=0` turns it off; `apps/baremetal/src/warm.rs`, `before_title`): before a run starts the title, it translates on every core the containers the last runs used, then makes the compute pipelines of those a run bound into the host's own library (`glue::prepare_compute`, `Title::prepare_compute_round`), and only then starts the title. Meanwhile the window shows "Preparing shaders: N / M, R refused, about 8 min 50 s left" over a bar (Core Animation sublayers of the `CAMetalLayer`, removed when the title starts) and in its title bar; a headless run logs a line every 10 s. The shader ETA samples cache hits within each size class across the queue. Up to four representative misses per class run first and count as ordinary work. The estimate uses measured times from representative translations and cache hits in the current process, divided by the worker count. The cache sample estimates how many translations are needed in each group. Completed translations reduce that count, and completed cache hits only reduce the number of jobs left. A cache entry repaired on use counts as a translation. If a representative shader is still running, two ordinary translations in the same size class can supply a provisional timing. The window shows “estimating time” while any remaining class still lacks timings. A slow or unusual first batch can delay the estimate, and it is updated as more work finishes. The bar and label resolve system colors under the window content view’s effective appearance on each update. Both phases show minutes and seconds for estimates of at least one minute. The last group shows “finishing last shaders” because individual translation times vary. Compute pipeline estimates still use the rate of the last 30 s (`SAMPLE`, `WINDOW`). A run measured on 29 November with the window in front, minimized and behind another app kept 16 to 17 cores busy in each state (`progress_counts_shows_refusals_and_a_time_left`). It cannot wait inside the title instead: the title starts its own timers, and 30 s without a frame trips its watchdog (`image+0x55e56f8`). Which containers: a run dates each container it uses (`prewarm::keep` sets the file's time when it is kept already), and the prewarm takes those dated within 6 h of the newest. After the estimator’s samples, the list of first binds comes first. Each change to how the host puts containers together leaves a set of about 20,000 that no run asks for again (50,662 kept on 28 November, in sets dated 27 November 17-18 h, 28 November 0 h and 4 h). Shortcut: a fixed span, so containers only an older session used are left to the run's own prewarm; and the first run after this change, whose containers are not dated yet, prepares only what was kept in the last 6 h. Only the compute shaders in the list of first binds get a pipeline: a run registers about 2,750 and makes pipelines for about 1,040, and making all of them took 158 s on a warm cache, about 1 s of Metal's compiler for each one no run uses. The compiles run on the `pipeline-compile` threads, and the title lock is taken one round at a time (`metal::within` picks up a finished compile). Pipelines made there are not counted or logged as the title's work, and a shader the host refuses is left for the title's own use to refuse and count. Render and mesh pipelines need a run's state (targets, blend, vertex layout), so the run still compiles those, and a cold run still puts some off. Measured on an M5 Pro, 48 GB, Series S, with the README's lit-world switches, windowed, 300 s, frame dump at 270 s (28 November). Cold means a fresh cache folder holding only the kept containers and the list of first binds (no translations, Metal libraries or pipeline archive), as after a translator change. Before means the same build with `BAREMETAL_PREWARM_FIRST=0`.

  | | warm, before | warm, after | cold, before | cold, after |
  |---|---|---|---|---|
  | prewarm before the title | none | 2.2 s (19,133 cached; 1,029 compute pipelines from the archive) | none | 71 s (19,122 translated in 47 s, 11 refused; 1,029 compute pipelines in 24 s) |
  | world frame starts (1,800+ first binds) | +57.9 s | +73.6 s | +63.3 s | +141.6 s |
  | world frame takes | 10.8 s | 8.9 s | 18.3 s | 13.4 s |
  | frames presented at 270 s | 2,054 | 2,185 | 1,944 | 1,986 |
  | pipelines put off by 270 s | 653 | 0 | 3,466 | 1,294 |
  | draws with no pipeline, last count before 270 s | 1,105 (frame 2048) | 367 (frame 2176) | 2,868 (frame 1920) | 818 (frame 1984) |
  | frame at 270 s | the world | the world | black (mean 1.1 of 255) | the world (mean 57) |

  When the title starts is not the same from run to run (the warm runs' world frames started 16 s apart with a prewarm of 2 s). Tests: `warm::tests::the_last_runs_containers_go_first_binds_first`, `progress_counts_shows_refusals_and_a_time_left`, `the_warm_up_translates_what_a_run_kept`, `window::tests::the_prewarm_bar_draws_over_a_layer_and_comes_off`, `shader_tests::compute_pipelines_made_before_the_title_serve_its_first_dispatch`, `prewarm::tests::kept_containers_read_back_and_damaged_ones_do_not`.

A program with register-relative moves (`v_movrel*`, `v_swaprel`) is structured once fewer (`range::build`): its form with unbounded moves was structured first even when the bounded form was used. On synthetic programs of about 18,000 words with one such move, `range::build` went from 195-204 to 160-165 ms (nested branches) and 78-85 to 65-68 ms (shallow ones), release build, M5 Pro. Programs without such moves were structured once already. A program whose unbounded form does not structure is now tried bounded too.

For #100, native direct and indirect compute dispatches prepare cold shader
translations with neither the title lock nor the command-list lock held.
They recheck the list after translation and record the original dispatch through
the existing pipeline path. The frame-budget policy still defers cold
translations when the budget is spent, with the existing exception for the BVH
builder. A preparation taking at least a second logs the shader hash and elapsed
time as `compute shader prepared outside the title lock`.

Slow work shows in the log: a translation or a conversion of 20 ms or more logs `native shader translation` / `library conversion` with whether the disk had it.

Translations of 20 to 40 s (27 November; 44 to 48 KB pixel shaders) were lowering done over: `lower_graphics` lowered the whole program again for each join with an incoming value that has no DXIL form (574 times for one shader), and `fill_phis` now reports all the joins a pass finds, so two passes do. The shaders were refused in 30 ms until descriptor tracing followed dwords swapped by XORs, and then reached this. `descriptor_data` also searched every descriptor's sources for each load read as data: one table (`load_use`), worth about a tenth of the heaviest translations. The walk in `live_edges` is bounded separately (see "Liveness of phi edges"). A program with several such joins may now be refused for another of them than before, so tallies of refusals by reason shift without any shader changing between translated and refused. Test: `joins_without_a_value_are_found_in_one_pass` (`gfx_refusal_tests`) bounds the passes, not the time.

## Metal shader activity in the memory trace (#8)

On macOS, `BAREMETAL_TRACE_MEMORY=<seconds>` also logs `memory by kind: shader activity`
alongside the texture and buffer samples. Counts are successful title-shader library loads
and compute, vertex render and mesh pipeline states obtained since the previous sample,
including prewarm in the first sample. Archive hits count when they return a state.
Split mesh programs may obtain several states. The counts describe activity, not live
allocations, pipeline byte sizes or disk archive size.

`system_wired_mib` is wired memory across macOS at the sample, or `None` if unavailable.
The Metal initialization log gives the residency mode for the run. For a warm comparison
use the same save, console profile, cache seed, residency mode and route.

## Naming refused mesh draws and slow translations (#184)

Three gaps made log-only investigations harder. All three are closed without new switches.

- **Refused mesh draws by pipeline.** With `BAREMETAL_TRACE_TARGETS=1`, a refused mesh dispatch is counted in the same per-present `draws dropped (no host pipeline, or an indirect execution) n=.. what=..` lines as draws and dispatches. Its `what` is `[mesh <hash>, pixel <hash>] mesh refused <why> into <target formats>`, where `<why>` is `NoPipeline`, `OverLimit` or `ConversionFailed` (the three `mesh_refused_*` counters), or `NoPipeline (DispatchMeshX payload|amplification|flags)` for a `DispatchMeshX` refused before its pipeline is looked up. An `ExecuteIndirect` of n records counts n. A `DispatchMeshX` refused before pipeline lookup counts one API call, including with an indirect argument address. The fast recording path is off under that switch, so every refusal passes through `dispatch_mesh_from` or `native_mesh_x`. Before, only `BAREMETAL_TRACE_PASSES` named these pipelines. Test: `glue::refused_mesh_dispatches_are_counted_by_pipeline_and_reason`.
- **Slow translations by hash.** `native shader translation ms=.. hit=.. size=..` now ends with `hash=<16 digits> stage=<Vs|Ps|Ms|Cs|..>`, or `stage=refused` when the translation failed. The hash is the one the pipeline lines print (`Shader::hash`). `shader_cache.rs` is part of the translation cache's key, so the first run after this change translates cold once; Metal libraries stay warm. Tests: `shader_cache::tests::slow_translations_name_their_hash_and_stage`, `pipeline::tests::slow_translations_are_named_by_the_shader_hash`.
- **Profile keys by interface.** Each method table (`object::Table`) carries its interface's name (`device`, `list`, `queue`, `allocator`, `resource`, `heap`, `fence`, `pipeline`, `descriptor_heap`, `root_signature`, `command_signature`, `query_heap`, the DXGI objects, `blob`, `deserializer`). `object::expose` passes it to the bridge in place of `d3d12`, so `BAREMETAL_PROFILE`, `BAREMETAL_TRACE_FAILS` and the past-the-end slot warning say `list!0x230` instead of `d3d12!0x230`. Tests: `object::tests::tables_name_their_interface`, `list::tests::list_tables_are_named_list`, `queue::tests::queue_tables_are_named_queue`.

`tools/macos/run-summary.sh` reads them: the shader section lists the 10 slowest translations by hash and stage (cache misses only), and a `mesh refused` section gives the last `native draws so far` line's `mesh_refused_*` counts and, with the trace, the 10 pipelines with the most refused mesh dispatches over the run. `--compare` adds rows for slow translations (count and seconds) and `mesh refused (no pipeline)`.

## Host CPU busy warning (#19)

On by default when `baremetal run --execute` starts (`baremetal_gpu::native::cpu_watch::start`, `BAREMETAL_NO_CPU_WARN=1` turns it off; an empty value or `0` leaves it on). Runs slow down sharply when another build, test suite, corpus sweep or game slot contends for CPU cores, and nothing in the log used to say so.

- **During prewarm and gameplay:** a background `cpu-load-watch` thread samples after 3 s and then every 10 s (skipping a start-up `getloadavg`-only check so a `cargo build` that just finished does not false-warn). Checking total host CPU alone would misfire whenever `baremetal` itself saturates cores in `warm::before_title`, `shader-prewarm`, title threads or out-of-process `MTLCompilerService` XPC compiles. Each window subtracts our own `getrusage(RUSAGE_SELF)` user+system time (`baremetal_platform::cpu::process_cpu_time`) and our in-flight Metal XPC compile wall time (`baremetal_metal::compile_cpu_time`) from Mach `HOST_CPU_LOAD_INFO` busy cores (`baremetal_platform::cpu::host_ticks`, wrapping 32-bit kernel tick counters per state). When total host busy is at least 50 % of logical cores and `other_cores` is at least 25 % of logical cores (minimum 2.0), it logs `host CPU is busy with other work; loading and frame rate will be slower` with `frame`, `other_cores`, `self_cores`, `metal_compile_cores`, `host_busy_pct`, `logical_cores` and `load_1m`, rate-limited to once per 60 s.
- **Conservative compile accounting:** `CompileSpan` integrates the compile thread's wall time, so while many pipelines compile at once other load is not reported; in-process CPU inside a Metal compile call is also in `getrusage(RUSAGE_SELF)` (subtracted twice), and a compile that never returns past the 60 s deadline keeps counting as one busy core for the rest of the run (all erring toward silence rather than false warnings).
- Tests: `baremetal_platform::cpu::tests`, `baremetal_metal::archive::tests::compile_clock_integrates_overlapping_and_in_flight_compiles`, `baremetal_gpu::native::cpu_watch::tests`.

## Game Mode bundle, HUD commit and opt-in title QoS (#29)

- **Game Mode bundle (`tools/macos/native-binary.sh`, `run-native.sh`, `native-setup.sh`, `apps/baremetal/src/window.rs`):** stages the built `baremetal` executable inside `baremetal.app` (`LSApplicationCategoryType = public.app-category.games`, `LSSupportsGameMode = true`, `NSHighResolutionCapable = true`), tracking the source binary via `baremetal.app.sha256` beside the bundle (kept outside `Contents/` so strict bundle signing stays clean across rebuilds, and written only once `codesign --force --sign -` succeeds so unchanged Mach-O builds are not re-copied or re-signed and failed signings retry), and sets `NSWindowCollectionBehaviorFullScreenPrimary` (`1 << 7`) on the window. `run-native.sh` execs `Contents/MacOS/baremetal` directly to preserve `baremetal.log` redirection and signal handling; full-screen Game Mode engagement can be checked via the menu bar icon or `log stream --predicate 'subsystem == "com.apple.gamepolicy"'`. On the first launch from a newly staged bundle identity, Metal may recompile pipelines once despite a warm `pipelines-<gpu>.metalarchive` before subsequent launches hit the archive again.
- **Opt-in title QoS (`BAREMETAL_TITLE_QOS`):** off by default (`0`, `off`, or unset), leaving title threads at default QoS (promoting `title-main` slowed or stalled world loading on an M5 Pro); `=frame` promotes `title-main` (`run_entry_with`) and `queue::present` to `QOS_CLASS_USER_INTERACTIVE` via `pthread_set_qos_class_self_np` (logging a non-zero return once to stderr/`baremetal.log`), and `=all` (`=1`) promotes `CreateThread` workers too.
- **HUD commit (`apps/baremetal/build.rs`, `build_git.rs`, `window.rs`):** watches the worktree `HEAD`, `logs/HEAD`, and shared `commondir` branch ref / `packed-refs` so `BAREMETAL_GIT_COMMIT` in `baremetal  |  <Series S|Series X> (<commit>)  |  <fps>  |  <avg>  |  <worst>` updates across commits.
- Tests: `tools/macos/tests/target-directory.sh` (`game_mode_bundle`), `window::tests::staged_bundle_exposes_game_mode_info_dictionary_to_nsbundle`, `window::tests::title_shows_console_commit_fps_and_frame_times`, `build_git_tests`, `conformance::title_qos_modes_parse_and_scope_promotion`, `run::tests::run_entry_and_spawn_title_thread_apply_each_qos_mode`.

## Concurrent compute encoders and barrier-wave indirect gating (#129, #23)

Under `BAREMETAL_PASS_TIMING=1`, the large multi-dispatch world compute passes (`6a04b371a8e26853` + `7de0f9db96ddd295` at 335–821 dispatches, `0e45e59e93b736e4` + `d3d595d35a4ee7bb` at 106–742 dispatches, and `660814153af43185` + `caf96a3229145fa6` at 446–570 indirect dispatches) cost 12–34 ms a pass (~20–45 µs per dispatch, twenty times the 1.0–1.25 µs hardware floor). Splitting them with `BAREMETAL_PASS_TIMING_BY_PROGRAM=1` and `BAREMETAL_TRACE_INDIRECT_GPU=1` showed two backend causes:

1. `MTLCommandBuffer::computeCommandEncoder` and `MTLComputePassDescriptor::computePassDescriptor` both default to `MTLDispatchType::Serial`, which drains all GPU cores and flushes caches after every `dispatchThreadgroups` call — serializing hundreds of 1-threadgroup dispatches (and 71.5 %-empty indirect dispatches) that run concurrently on D3D12/Xbox until a barrier.
2. Because macOS command lists dropped `ResourceBarrier` (`0xd0`), enhanced `Barrier` (`0x490`) ordering, and console pipeline `sync`s (`0x418`/`0x420`), `encode_compute` gated every indirect compute record one by one (`encode_gate`: ~1,267 extra `[1, 1, 1]` dispatches and ~2,534 buffer barriers a world frame).

Command lists on macOS now record `Cmd::Barrier` through `with_plain_list` (without taking `TITLE`, and checking `l.fast` so barriers between warm `list_local` dispatches are never dropped by back-to-back deduplication) on `barrier` (`0xd0`, skipping `BEGIN_ONLY` split-barrier starts), `barrier_groups` (`0x490` global/buffer groups and texture barriers with `sync_before != 0`), and `sync` (`0x418`/`0x420` — **guess**: console pipeline sync slots order prior GPU work before subsequent dispatches). `NativeHost::execute` sets a barrier at each command-list boundary in a multi-list submission and propagates `barrier_before` onto `Dispatch` and `RenderPass` (carrying barriers across dropped commands while keeping multi-record `ExecuteIndirect` expansions `1..n` unsplit). `encode_compute` and `pass_timing::Samples::compute` open compute encoders with `MTLDispatchType::Concurrent` (`BAREMETAL_CONCURRENT_COMPUTE=0` restores `Serial`), partition active dispatches into barrier-free waves separated by `memoryBarrierWithScope(Buffers | Textures)`, batch all indirect records in each wave into one `[64, 1, 1]` `encode_gates_into` dispatch (`BAREMETAL_COMPUTE_BATCH_GATES=0` restores per-record gating; inline `setBytes` up to 4 KiB), and skip redundant pipeline, heap, and static-sampler binds.

Measured on an M5 Pro 48 GB, Series S, `1280x720` lit-world switches (`3926a6a4`, 220 s headless):

- `BAREMETAL_TRACE_FRAME_TIME=1` settled world `gpu`: **72.90 ms to 51.10 ms median** (**-21.80 ms/frame, -29.9 %**; mean 75.30 to 52.36 ms, p90 92.10 to 66.00 ms) on the matched 245-frame window, and **72.40 ms to 52.00 ms median** (-20.40 ms/frame, mean 74.88 to 52.95 ms) across all 468 settled world frames (`last frame` 1515 to 1770, `dispatches` 4,152 to 2,893/frame, `enc_gate` 1.00 to 0.40 ms, 0 GPU errors).
- `BAREMETAL_PASS_TIMING=1`: `6a04b371a8e26853` (>=500 dispatches) **12.78 to 2.60 ms/pass** (4.9x) and (368 dispatches) **3.53 to 0.56 ms/pass** (1.52 µs/dispatch); `0e45e59e93b736e4` (100–399 dispatches) **4.68 to 1.20 ms/pass** (3.9x); `660814153af43185` (525–570 indirect dispatches) **14.09 to <0.9 ms/pass** (>15x); `a1bf269d5b19f025` (36 dispatches) **3.57 to 1.91 ms/pass**. (`b0095eb50222e808`, 1 dispatch/frame inside the 11-dispatch `5e436c09d90ed218` pass, accounts for ~9.8 ms/frame via `synchronized.rs` `comm_waves` lowering and is a translator follow-up.)
- Inter-pass `BAREMETAL_FENCE_ON_BARRIER=1` experiment: two-wave fence lists raised pass-timing coverage to 100–107 % of command-buffer GPU time (1–7 % inter-pass overlap), but per-pass `newFence` + multi-fence `waitForFence` fan-out raised matched `gpu` from 51.10 to 53.10 ms because consecutive dispatches already merge into one `Pass::Compute`; single-fence encoder chaining remains the default.
- `BAREMETAL_TRACE_PASSES` (`skip=40, presents=2`): 0 `PASSFAIL` across 7,647 commands, matching non-zero coverage and channel means across `1280x720`, `853x480`, `426x240`, and `427x240` targets.
- Tests: `list::tests::barriers_and_syncs_mark_the_native_list_while_discard_and_split_begin_do_not`, `native::list_local::tests::warm_fast_path_dispatches_preserve_intervening_barriers`, `native::vertex_tests::barriers_propagate_to_dispatches_and_render_passes_without_splitting_multi_record_indirect`, `resources::barrier_free_indirect_compute_dispatches_batch_into_one_gate_and_barriers_split_producers`.

## Off-lock device descriptor creations, copies, and timer refresh (#182, #23)

Device descriptor writes (`CreatePlacedShaderResourceView` 0x230, `CreateConstantBufferView` 0x88, `CreateSampler*` 0x1e8, `CreatePlacedUnorderedAccessView` 0x238, and `CopyDescriptorsSimple` 0xc0) accounted for ~20,000 calls a world frame and 84% of title threads' `Mutex::lock` wait on `TITLE` (with another ~9% in `glue::start_timer`). #93's opt-in `BAREMETAL_MIRROR_DEFER` could not queue creations because re-reading a CPU staging slot at drain loses a placed texture once the title reuses that slot.

`descriptor::record` now captures both the 12-byte `[VIEW_TAG, i, generation]` record and `CreatedRealize` (`Nothing`, `Placed(address, res)`, or `Object(r)`) by value and passes them to `glue::mirror_created`, with `BAREMETAL_MIRROR_DEFER` on by default (`=0` restores eager locking):

- Non-heap creations with `CreatedRealize::Nothing` (~74% of world device descriptor calls: CBVs, samplers, and buffer views staged in CPU heaps outside `HEAPS`), non-heap sampler copies, and RTV/DSV copies (`kind` 2 or 3) return immediately without touching `DEFERRED` or `TITLE`.
- Remaining creations and copies push `DeferredOp` entries to `DEFERRED` (`HEAPS` is now an `RwLock`, `DEFERRED_ANY` is updated strictly inside `DEFERRED`'s lock, and `mirror_copied_ranges` reads freshly copied destination bytes via `read_unaligned` instead of `safe_read`). Every `TITLE` acquisition (`lock()` / `try_lock_kind()`, including `submit`, `with_list`, `resource_released`, `heap_released`, `fence_poll`, and `start_timer`) drains `DEFERRED` first in write order under a fresh `prep_scope`, realizing every captured `CreatedRealize` even if its staging slot was reused and skipping any heap-slot mirror or overwritten copy whose slot bytes no longer match `record` (`NativeHost::mirror_expected`, `slot_matches`).
- `start_timer` uses `try_lock_kind(Metric::HoldTimer)` unless `BAREMETAL_TIMER_NONBLOCK=0`; when `TITLE` is held while `TIMER_PENDING` is set, it sets `REFRESH_DUE` and `TitleGuard::drop` runs `refresh` right before unlocking `TITLE`.

Measured on `dev` (`d23b1864`, M5 Pro 48 GB, Series S, warm-cache A-B-A 180 s headless runs, settled world frames `draws >= 1500`, `wall < 600 ms`): median `device_mirror` drops from `658.45` to `4.20 ms`/frame (`-99.4%`), `lock_takes` from `18,716` to `361` (`-98.1%`), `hold_mirror` from `31.15` to `0.00 ms`, summed `lock_wait` from `750.20` to `376.15 ms` (`-49.9%`; `712.95` to `323.35 ms` in the last 64 frames), settled `wall` from `215.70 ms` (`4.64 fps`) to `177.60 ms` (`5.63 fps`), last-64 `wall` from `205.30 ms` (`4.87 fps`) to `153.15 ms` (`6.53 fps`), and `run-summary.sh --compare` `fps last` rises from `2.9` to `6.3 fps` (`+194` frames in 180 s), with `0` `Mutex::lock` samples under `descriptor::record`, `copy_simple`, and `start_timer` in a 20 s untraced world `sample`. Tests: `glue::creations_and_copies_while_the_title_is_held_queue_without_waiting_and_survive_staging_reuse`, `glue::overwriting_a_deferred_copy_with_a_placed_creation_skips_the_stale_copy_at_drain`, `glue::a_contended_timer_refresh_runs_when_the_current_holder_unlocks`.

## Bindless G-buffer and material textures at submission sync (#230)

In the prison-cell scene, objects drawn by G-buffer and character material passes (`111c1918f26146c4`, `a30d2697f0a0f0b7`, `bdf0551e0727b5fb`, `c724e24cf665192f`) were textured in one run or earlier in a run and `(0, 0, 0)` black in G-buffer albedo in another. Tracing post-`execute` bindless heap indices with `BAREMETAL_TRACE_HEAP_DRAWS` across 555 sampled world frames (521,524 bindless texture references) isolated three causes (`bad = 6,803`):

1. **Covered placed copies cleared outside bound tables (`covered = 4,770`):** world G-buffer materials pass bindless resource-heap indices in bound-table constant buffers (`t1.11`, `t1.5`, `t2.0`) and small fragment parameter SRV buffers (`sbuf1.1` = 68 B, `sbuf1.3` = 288 B, e.g. `sbuf1.3+0x11c -> idx=67270`, a 1024x1024 BC7 sRGB blanket/frame texture), outside any `Root::Table` range. Once streaming placed an overlapping view, default-on `BAREMETAL_COVERED_CLEAR` (`Title::give_up_covered`) cleared `ResourceDescriptorHeap[67270]` to null (`cov=true, sh=false`). `BAREMETAL_BAKE_SOURCES` was off by default, ran at draw-recording time (forcing `list_local` fast recording to miss and missing textures covered between recording and `ExecuteCommandLists`), skipped mesh dispatches and draws where `b.ps` was filtered to `None` (`b.ps_heap_access.unbounded == true`), and only scanned root constants and root views.
2. **Stale bindless mirrors (`mir_stale = 1,404`):** `BAREMETAL_REMIRROR` was off by default, `NativeHost::register_texture` drained `NativeHeap::take_gone(key)` before `Title::realize` called `remirror_shown(key)` (so cleared bindless entries were never rewritten when a texture was made again), and creating a depth texture's first writable twin (`NativeHost::twin_plane`, e.g. `sbuf1.1+0x14 -> idx=2441`) bumped `resource_version` without re-mirroring bindless colour SRVs outside bound tables.
3. **Unmirrored CPU-copied heap records (`unmirrored = 310`):** descriptors byte-copied by the title into `ResourceDescriptorHeap` outside bound table spans stayed `mir=none` until visited.

**Fix (`textures/bake.rs`, `textures.rs`, `host.rs`, `glue.rs`, `title.rs`, `list.rs`, `list_local.rs`):**
- `BAREMETAL_BAKE_SOURCES` and `BAREMETAL_REMIRROR` are now on by default (`=0` disables either).
- `Title::keep_heap_draw_sources` runs at submission sync (`HoldSync` in `glue::submit` and `Title::submit`, right beside `keep_named` before `probe_jobs` / `sync_dirty`) over incoming and held segments, leaving `list_local` recording lock-free. It checks `b.heap || b.ps.is_some_and(|p| p.heap) || b.ps_heap_access.is_some_and(|a| a.unbounded)` and scans root constants, `View::Cbv` root views (`<= 4096` B), bound-table `View::Constant` CBVs (`<= 4096` B), and read-only `ps_heap_access.bounded` `StageHeapElem::Table` SRV buffers (`<= 512` B), deduplicating table spans and buffer ranges per submission. Missing, unmirrored, or stale (`mir != "mir=ok"`) mapped texture entries are realized, mirrored, stamped in `Title::heap_read` for 64 submissions, and queued in `Title::unloaded` so their texels upload before the draw encodes. Guess (marked): 32-bit words below `heap.count` in those buffers are treated as candidate indices.
- `NativeHost::register_texture` preserves `gone` via `NativeHeap::gone_of` until `remirror_shown` runs after depth/mip setup, and `NativeHost::execute` flushes `twin_remirror` so bindless depth SRVs follow newly created writable twins.
- **Diagnostics (off unless set):** `BAREMETAL_TRACE_HEAP_DRAWS=<hash>[,<hash>...][,+all]` logs post-`execute` bindless texture state for matching shader hashes and/or a 15-frame summary (`heap draw scan summary (#230)`).
- **Measured (420 s headless Series S runs to the prison cell, M5 Pro):** `covered` fell from `4,770` to `0`, `mir_stale` from `1,404` to `4`, and `111c1918f26146c4` / `a30d2697f0a0f0b7` draw traces went from `830 / 3,833` lines with a covered or stale source to `0 / 3,055` (`15.2 s` total scan time across `1,048,779` heap draws, `0` GPU errors).
- **Tests:** `texture_tests::submission_sync_revives_and_uploads_bindless_textures_from_table_cbvs_and_sbufs`, `mirror_tests::register_texture_keeps_gone_entries_until_remirror_shown_rewrites_them`, `mirror_tests::execute_remirrors_bindless_depth_srv_after_first_twin`.
- **Cost, and the names path (#268 follow-up):** the bake stamps the covered copies it revives heap-read, and `Title::covered` stayed non-empty, so `names_wanted()` sent every submission down the names path (materialized segments and `keep_named`), although `give_up_covered` skips a heap-read copy whatever the lists name. `Title::covered_needs_names` now counts only covered copies that are not heap-read lately (`BAREMETAL_NAMES_SKIP_PROTECTED=0` restores the old test), and the scan's seen sets use an Fx-style hasher in place of SipHash. Measured on an M5 Max, Series S, arm64 lifted build, prison cell, in one session with the switch flipped every 20 s (three 80 s ABBA/BAAB units): 18.6 ± 15.2 ms a frame faster (-12 %), -15.1 ± 4.8 ms over frames of matched draw count; the names path went from about 17 submissions and 24 to 45 ms a frame to about 2 and 3 ms.
- **Cost, the shader-view check (#345):** for each candidate index, `NativeHost::entry_texture` asked `texture_info_of` whether a `View::Shader` record's resource is a texture the host describes, which builds the resource's whole console layout (`resource::texture_layout`) only to test `is_some`. Under Rosetta that is about 80 us a view; a world frame names about 330 such views, so 26.7 of the scan's 28.5 ms `ensure_heap_draw_sources` step (dev `1bdb9cf2`, headless Series S, M4 Pro, counters around each step). The answer depends on the resource description alone, which never changes, so `resource::is_texture_described` keeps it per description (a map cleared at 65,536 descriptions) and `entry_texture` asks that, after the same `is_resource` check. Nothing else changes: the same indices are checked and every heap-read and budget stamp is made as before. Placed views (`View::Placed`) never built a layout here. Test: `texture_tests::entry_texture_of_a_shader_view_builds_its_layout_once` (8 layouts built on dev for 8 questions, 0 with the change) and `resource::tests::is_texture_described_agrees_with_texture_info`.
- **Cost, the table records (#345):** with the shader-view check fixed, most of the scan is its loop over the records of the bound tables the heap-indexed draws use: about 133k records in 7.2k tables a world frame, 11 ms at 82 ns a record (local diagnostic build on #351, headless Series S, M4 Pro, counters around the loop and timed side passes over one table in eight). Each record took and released the view table's lock and copied its view out (`descriptor::view_record`, 28 ns against 9 ns for the same records under one lock), looked up its mirror stamp only to drop it (`entry_mirror_status`), and for a non-constant-buffer view searched the fragment stage's bounded accesses for its offset (10 ns); a parameter buffer's record was then read and decoded again, under another lock (`entry_buffer`, about 110 ns, 12k a frame). Now `HeapDrawScan::visit_draw` reads a span's records (`NativeHost::entry_record`, no stamp lookup), decodes them under one `descriptor::view_records` lock as `NativeHost::classify` does, copies out only a parameter buffer's view, and decodes that after the lock is dropped (`NativeHost::view_buffer`, from the record already read); the offset test is a bit of the span's mask (`ps_sbuf_mask_for_slot`, kept for the dedup key) below 64. Buffers are read after the lock, in the records' order. The same records are read, the same buffers scanned and the same indices checked, so every heap-read and budget stamp is made as before. Tests: `texture_tests::the_bake_scan_decodes_a_tables_records_under_one_lock` (the buffers found equal the record-by-record reading's; 10 view-table locks for a 16-entry table before, 1 after) and `bake::tests::the_sbuf_mask_answers_as_the_bounded_accesses_do`.

## Ray-tracing structure builder defaults off

The native host suppresses the title's BVH builder unless `BAREMETAL_BVH_BUILDER=1`.
Any non-zero number turns it on; unset, empty and `0` leave it off, and any other value leaves it off with one warning on stderr (see "On/off switches").
The policy is read once per process, shared by dispatch recording and translation.
It logs once: `ray-tracing structure builder off (BAREMETAL_BVH_BUILDER=1 runs it)`.

The detector ports the 7900XTX fork's `spill::is_spilled` rule: a compute program
has at least two hardware user SGPRs, and the first nonempty root parameter past
those registers starts at user-data index 16. This is a title-specific identification
of the structure builder, not a general test for ray-tracing shaders. The GDK reference
fits it (#40): the console's own ray-tracing root signatures (an internal flag set) force a
second spill area for compute programs, so the title's root parameters are kept. That is
the arrangement the detector finds. The reference does not give the index 16. Both DXIL/XDAT
containers and native ACCC/FSPX pieces go through the existing native-program parser.
The shader is classified on registration, before prewarm workers can translate it
and release its container; each single-compute-stage pipeline retains the flag.

`Dispatch`, `DispatchX`, and single-command indirect compute dispatches (types 2 and
105, with or without a count buffer) return before host pipeline creation or native
command recording when their builder pipeline is off. The periodic `native draws
so far` line adds `bvh_builder_skipped`: one per direct request, or the maximum
record count for an indirect request. This is a count of suppressed requests, not
GPU-executed work; the CPU does not read the indirect count buffer.

While off, native translation sets `Options::bvh_no_hit`. Both BVH node-test
instructions emit the console miss encoding without forming or reading a node
address: `(+infinity, 1.0, 0, 0)` for triangle types and four `0xffffffff` children
for other types. The option is included in the existing shader-cache settings key,
so opting in cannot reuse a no-hit translation and opting out cannot reuse node
reads. Generic/D3D12 translation keeps its existing full-intersection default.

This mitigates the reported empty-AABB overwrite of title memory by preventing
builder stores; the suspected relationship to the native pointer crash remains
unverified without a game run. `BAREMETAL_BVH_BUILDER=1` restores the existing native
builder/intersection path and its per-pipeline translation/conversion refusals.
It does not port the Wine fork's separate whole-builder readiness/rest scheduler
or establish that all builder stages can run safely on Metal.

CPU regressions cover the detector's boundary cases, native pipeline tagging after
prewarm releases the source, exact opt-in parsing, and both node-test instructions
for all eight node types with and without no-hit lowering. The switch/translation
agreement test runs in separate processes with the environment unset and set to `1`.
No GPU or game was run for this change.


### With the builder on: its pipelines are never put off (#54)

The detector above finds exactly the builder: on a dump of the shaders a run to the world
registers (2,763 compute programs), the 52 programs it tags are the 52 compute containers in
the builder DLL's image, matched by their containers' digests, and no other program.

With `BAREMETAL_BVH_BUILDER=1` the builder's pipelines used to be put off like any other once a
frame had spent its budget for new pipelines (`glue::pipe`, `glue::thread_pipe`, and a compile
still running past `compile_wait`), and a put-off pipeline's dispatch is dropped. The builder's
stages run one after another on what the previous ones wrote, and many run only while a level
streams in: what they build then is not built again. On an earlier branch (M4 Pro, Series S,
27 November) about 7,700 of its dispatches across 28 of its 52 programs were dropped during the
world load (the largest counts were `3b90165a77d95cdf` 2,653 and `5e68767498c57eb6` 1,018), the
node writers among them logged "a dispatch of thread counts without a host compute pipeline",
and the structures stayed half built for the run: probe rays walking them found nothing useful.

Now (`glue::builder_made`) a builder pipeline is translated and compiled at its first dispatch
however long that takes (`BUILDER_WAIT`, 120 s), for group counts and for thread counts, never
put off. If one of them is not made (its translation or conversion refused, or its compile
still running after the wait), every dispatch of the builder is dropped from then on, counted
in `bvh_builder_skipped`, so that no stage runs on what a missing one never wrote; the
structures keep what they held. Logged: `BVH builder pipelines made at their first dispatch
(never put off)` at the 1st, 2nd, 4th, ... made, and once `a BVH builder pipeline was not made:
every dispatch of the builder is dropped from now on` with the pipeline's hashes. Cost: the
frames that make them wait for them. On that branch at least 32 were made at once during the world
load, with no refusal and none held back.

On the empty-AABB overwrite the switch was meant to keep off: the public repository's story-load
issue put one cause of builder writes landing past their range on `DispatchX` dispatches of
thread counts run as group counts, fixed by 0ae6cfcd (in `dev`). Whether the builder is safe to
run by default is left to a game run; until then it stays off.

Tests (Metal; `bvh_tests`): `the_bvh_builders_pipelines_are_made_past_the_frames_budget_or_held_back_together`
(with the frame's budget spent an ordinary pipeline is put off; the builder's are made, by
thread counts too; one whose translation is refused holds all of them back; it fails without
the fix), `node_tests_find_the_hits_of_a_structure_in_title_memory_on_the_gpu` (the probe
tracers' node-test form: a descriptor of base 0 made in code, 64-bit node pointers whose high
dword is 2, a box32 root over two triangle nodes and a box16 node in title memory; six rays
with known hits, misses, an extent before the boxes and a slanted ray, walked two levels) and
`with_no_hit_the_probe_rays_find_nothing_on_the_gpu` (the same with `Options::bvh_no_hit`).

### `BAREMETAL_TRACE_IC`: what the irradiance cache's verify pass checks (#54)

Indoors, indirect light comes from a world-space irradiance cache. Its shading
(`CS_IrradianceCache_Shade` `a53a7977`) and integration (`IntegrateIrradianceSH` `0a5d4f90`)
take their group counts from counters 18 and 20 of a typed counter buffer, and only
`CS_IrradianceCache_ShadeVerify` (`5a51983c`) raises counter 18. Read from its machine code:
one lane per scheduled probe (lane < counter 19); the item `(x, y)` (entry 0 of the table in
user SGPR 5) names record A (entry 22 of the table in s4, element x) and record B (entry 2,
element y), which must both not be `0xffffffff` and have bit 29 clear, and the dword at +0x54 of
the constant buffer in entry 18 of s5 must be non-negative. It then shades one of the probe's 64
ray records again (entry 7 of s5, 6 elements a ray, at `((B & 0x1ffff) << 6 | ray) * 6`; a
record of all zeros is dropped) and compares the change in luminance, times the exposure (entry
59 of s4, a 1x1 image), with the threshold at +0x21c. A lane that passes adds to counter 18,
writes its item to the shade list (entry 14 of s5) and `0xffffffff` to entry 13 of s5 at its
lane. Which of these fails in a run is not known.

`BAREMETAL_TRACE_IC[=<every>]` (default 16; unset or `0`: off, one `OnceLock` load per compute
dispatch; `native::ic_trace`): in one frame of every `<every>` that runs ShadeVerify, right
after its dispatch and after `CS_IrradianceCache_GatherCopy` (`c519f7a7`, which copies the ray
records ShadeVerify reads), the first 64 KiB of the views those conditions read are copied on
the GPU, in queue order, into a texture of the host's own (counters 13-20, the scheduled list,
the shade list and the marks, the constant buffers, GatherCopy's source rays), and the exposure
image into another. Two presents later they are read back with the probes' records and ray
records in title memory, and one line is written to stderr a snapshot: `BAREMETAL_TRACE_IC verify
... c19 c18 c18_before ... A_ff B_ff bit29 valid rays_by_B[zero,bit0,other] cb54 cb21c exposure
marked shade_head` and `BAREMETAL_TRACE_IC gathercopy ... src_zero dst_zero src_eq_dst`, with
every view's address, size, element and format. `not_landed` names copies whose rows still hold
the fill (`0xA5A5A5A5`: the copy did not run). At most 400 lines; `BAREMETAL_TRACE_IC: no tables
in user SGPRs 4 and 5` (once) if the binding differs. The hashes and entries are this title's.
Test: `heap_tests::the_irradiance_cache_trace_copies_a_view_after_the_dispatch_that_writes_it`.

`BAREMETAL_TRACE_INDIRECT_GPU=<hash>[,<hash>...]` (or `1` for every pipeline; off unless set;
`baremetal_metal::gfx::IndirectTally`): the group count `x` of each indirect dispatch as the GPU
left it, read from its record in title memory when its command buffer completes, counted by
pipeline name (runs, runs with `x` 0, groups). With hashes (8 to 16 hex digits, matched in the
name `compute <hash>`) only those pipelines are followed, and every 64 of their runs one line
`BAREMETAL_TRACE_INDIRECT_GPU: followed indirect dispatches at <s>: <name> runs zero groups (last:
runs zero groups max)` gives the totals and the window since the line before; with `1`, a line
of every pipeline every 4,096 runs. For the irradiance cache:
`BAREMETAL_TRACE_INDIRECT_GPU=a53a7977,0a5d4f90,5a51983c,29cb081b,b58eb3ca,3a3c2b3f`. Compute
pipeline names are kept for it as for `BAREMETAL_TRACE_FAILS`. Test:
`gfx::indirect_tally_tests::a_followed_indirect_trace_counts_the_programs_it_names`.

Caution: the record is read once the whole command buffer is done, so a record that a later pass
in the same buffer writes again shows that later value for every dispatch that used it. This
title does that for the irradiance cache: `e127e346` writes counter 18 into a record and Shade
(`a53a7977`) runs from it, then `ca7946cd` writes counter 20 into the same record and Shade and
IntegrateSH run again. So "Shade ran 0 groups" in this trace only said that counter 20 was 0; the
first Shade run had counter 18's groups.

#### November 26 story-load corruption investigation (offline)

The n2/n3/n4 crashes are reads through corrupted pointer fields, with several
workers failing together. The n4 fault obtains its pointer from an object field
before attempting a vector byte read; the pointer contains plausible float
words. This identifies the damaged field, not its writer. The logs do not map
shader UAVs or DirectStorage page destinations to that field. No game or GPU
execution was available for this investigation; crash resolution remains unverified.

Two independently reproducible native memory bugs were fixed. Descriptor mirror
receipts now include mapping and resource generations, and only successful mirrors
are cached. Otherwise a UAV whose title record did not change could keep writing
its previous physical pool slice after a remap. Page-table memory now belongs to
the backend buffer, rather than a host allocation freed after eight replacements.
Metal command buffers explicitly name these host buffers even when pool residency
sets are enabled, retaining their allocations through completion. The CPU-only
`native::host::mirror_tests` cover remap/retry and more than eight table replacements.
Title pool mappings still use shared, no-copy Metal storage; no speculative flush
or extra CPU/GPU memory copy was added.

The reported constant-mask increase predates the console-flow changes: n3 already
contains these refusals after mesh dispatch began reaching pipeline translation.
The sampled programs have mesh allocation, barriers and LDS, while the native
piece path guesses their stage as VS. Arbitrary mesh lane partitions remain
refused until stage/register and mesh-output information is decoded. Enabling
those masks in an ordinary vertex shader would hide the missing stage contract.

Shader resource tracking now folds both words of constant `s_bfm_b64` sampler
construction and cancels identical SSA terms in XOR-encoded descriptor spills.
Real descriptor edits and runtime-built samplers remain refused. Graphics lowering
can read any lane of a proven whole-wave reduction after EXEC restoration because
the result is uniform; partial reductions remain refused. Synthetic GFX10 tests
cover each boundary. The reference translator was compared, but its existing wave
simulator does not itself solve the post-restore readlane case.

`cargo run --release -p baremetal --example native_pack -- /outside/repo/shaders.rpf`
reconstructs the native guessed graphics containers, with optional comma-separated
container hashes as the second argument. It only translates on the CPU and prints
identities/outcomes. The November 26 corpus went from 3,873 to 4,273 translated
pieces out of 18,837; all previous successes still translated. Of the 475 n4
graphics refusal records, 127 pairs now translate both stages independently.
This is not proof that Metal accepts the linked pipeline or that its rendering is
correct. The separate 25,889 archived-container scan was unchanged at 25,619
successes. Runtime compute-piece containers have different hashes and root blobs;
those archive counts must not be used to claim their runtime refusals disappeared.

Next live evidence needs the writer of the corrupt object field: correlate GPU
UAV/page-table pool offsets and DirectStorage destination pages at completion.
The n4 tail also contains a 2.2-second held queue wait and a Metal texture row-pitch
assertion. Neither is proof of which writer damaged the field. Detailed log times,
reason counts and limitations are recorded in the external investigation report.
Most pixel programs refused with these reasons (and with "a descriptor read only as data") read no
descriptor word at all (27 November, offline corpus). The console compiler reuses a register that
last held a descriptor dword (often a sampler's, loaded from the sampler heap) for a constant it
loads in an `if`; at the join after it, the skip edge brings the stale dword together with a flag
mask set to 0 (`s_mov_b64 s, 0`), and the code that reads the register sits behind
`s_and_b64 vcc, cond, flag; s_and_b64 s, vcc, exec; s_cbranch_scc0`, which those lanes never
enter. `Lower::dead_on_edge` could not show that: a branch on a joined mask (`Atom::Phi`) known 0
or every lane on the path now goes one way (`Lower::joined_mask`), `konst` knows `s_mov_b64` of
an integer inline constant and `s_and` with a zero dword (and its SCC), a `v_cmp_*` into SGPRs
passes the stale value on as scalar arithmetic does, and a result the path fixes (an AND with 0)
holds nothing of it. Corpus: 651 programs gained (493 pixel, 158 vertex), 0 lost, 0 changed; of
the world run's 14,508 pixel draws dropped for these two reasons, 12,156 were of pipelines whose
every stage now translates. Tests (`baremetal-gpu`, Metal): `stale_tests`. Still refused, rightly
for now (null tests of dword 1 were fixed later, "Null tests of image dword 1"): buffer dwords 2-3 and image dwords 5-7, which no host table holds.

**Null tests of image dword 1.** Before it sizes an image from its descriptor the console
compiler tests dword 1 against 0 (`s_cmp_eq_i32 d1, 0; s_cselect_b32 size, 0, size`): a null
descriptor is all zeros, and a view's dword 1 is never 0, since its format field (bits 20-28) is
nonzero for every image format (RDNA2 `IMG_FORMAT` 0 is invalid). The rebuilt dword 1 of
`Lower::descriptor_data` held only the width bits (30-31, width - 1), so a view of width 4k + 1
read as null and was sized 0, and a null view (host size 0) read as one of width 65,536. When the
code tests the dword against 0 and otherwise reads only its width bits (`s_bfe_u32` or
`s_lshr_b32` from bit 30) or passes it to an image instruction as the descriptor, and no join
takes it (`Lower::width_bits_or_null_test`), dword 1 is now 0 for a view of size 0 and has
format bit 20 set otherwise: exact for such code, which sees no other bit. Anything else that
reads it keeps the old dword. The view-address table path (`view_addresses`, a whole image
loaded only to read its size fields) does the same from the table's four dwords: dword 1 is 0
when the entry's dword 3 is 0 and has bit 20 set otherwise. The host writes dword 3 of every
texture entry with the identity swizzle (`descriptor::image_words`, 0xFAC), and a null, never
written or buffer entry as 0. Test (`baremetal-gpu`, Metal):
`heap_tests::a_null_test_of_view_addresses_tells_a_view_from_an_empty_entry` (a 5x8 placed view
read as null before; corpus: 0 outputs changed, no program reaches it today). Test (`baremetal-gpu`,
Metal): `heap_tests::an_image_whose_width_bits_in_dword_1_are_0_is_no_null_descriptor` (a 5x8 image
read as null before). Corpus (tmi-agent, 21,600): 0 newly translated, 0 regressed, 2,739 outputs
changed (94 compute, 589 pixel, 2,056 vertex), each a program whose rebuilt dword 1 is tested
against 0.

**A size-only waterfall loop over a shifted heap index.** Many world compute programs (light and
volume passes) size a 1D image in one waterfall loop and read it in a second: each loop reads the
first lane's heap index (`v_readfirstlane_b32`), shifts it left by 5 to the byte offset of whole
descriptors (`s_lshl_b32 s, s, 5`) and loads the descriptor at that offset, the sizing loop only
its first four dwords. A load read only as data takes its view kind from another load of the
same descriptor; the two were the same only when the offset was the first-lane read itself, so
the sizing load fell to the view-address table, which holds no dword 2 or 3 for a four-dword
load, and the program was refused ("a descriptor read only as data", 705 compute programs). Two
offsets are now the same also when each is the first-lane read of one VGPR value shifted left by
one constant: every lane of both loops then names the same heap entry. Test:
`lower::tests::a_waterfall_loop_that_sizes_by_a_shifted_index_takes_the_kind_of_the_sampled_one`.
Corpus against the null-test commit: 358 newly translated (355 compute, 3 pixel), 0 regressed, 6
compute outputs changed (sizes now from the view itself, not the view-address table), 350 refused
for another reason (153 "a lane-mask join of an untracked mask: data, at a join of several
edges", 93 "a lane mask holding lanes elsewhere read as data: a program input", 74 "an image's
dwords N to N", 28 "a value the translation could not make", 2 others). Of the windowed world
run's 677 dropped compute dispatches a frame (20261127-235056), the 85 programs now translated
made 181.

**What the host reports as a null image's size.** A texture entry of a resource heap that no
view was written to is the zeroed entry the backend made the heap with (`create_heap`), as is
one whose texture was released or evicted (`clear_entry`); a size query of it reads 0 by 0 on
Metal, which is what the null test above takes for a null view. A view of no resource
(`create_srv` with a null resource, D3D12's null descriptor) used to leave the entry as it was,
so a size query read the size of the texture shown there before; `NativeHost::mirror` now clears
the entry for it. Test (Metal): `heap_tests::a_texture_entry_never_written_or_null_has_size_0`
(0 by 0 never written, 5 by 8 for a view, 0 by 0 again after a null view; the last refused to
mirror before). Still not 0: a record the title zeroes with plain stores keeps its old entry
(as for buffers, see the stride table), so a size query there reads the old view's size.

**Descriptors spilled on several paths.** The console compiler spills descriptor dwords to lanes
of a VGPR (`v_writelane_b32`) and reads them back (`v_readlane_b32`) after joins where the arms
spilled different descriptors to the same lanes (a register allocator's spill slots: one VGPR
holds hundreds). `restored` takes a read-back only when every edge brings one SGPR value, so
these were "a descriptor neither loaded nor built" (305 compute programs, 111 of the world's,
210 dispatches a frame). `Tracer::phi` now takes a read-back whose VGPR, past writes to other
lanes, is a phi (`spill_phi`) as a phi of that block too: on each edge the dword is the SGPR
written to that lane on the edge's path (`slot`; a further join must agree on it, else "a
spilled descriptor joined twice"), and the descriptor is classified per edge as for SGPR phis,
which lowering then joins as a heap index at the join. Not a guess: `v_writelane_b32` writes the
lane whatever EXEC is and `v_readlane_b32` reads it, so the dword read back is the SGPR the path
taken spilled there, as for SGPR joins. Tests:
`lower::tests::a_descriptor_spilled_on_two_paths_is_the_one_of_the_path_taken` (refused without
the rule) and `a_descriptor_spilled_on_only_one_path_stays_refused`. Corpus against the
shifted-index commit: 4 vertex programs newly translated, 0 regressed, 0 outputs changed, and
the 305 compute programs now stop later: 123 "an image's dwords N to N", 114 "a lane mask
holding lanes elsewhere read as data: a program input", 65 "a buffer's dword 1", 3 "a register
joining a lane mask and data".

**Spilled dwords the host has no value for.** World compute programs that size an image from its
descriptor (so `Lower::descriptor_data` rebuilds dwords 1-4) also spill the whole descriptor to
VGPR lanes and reload it before the image instruction. Dwords 5-7 (and a buffer's address) have
no host value, so the `v_writelane_b32` of them failed and took the whole spill VGPR, read for
its other lanes, with it: refused as "an image's dwords 5 to 7". The lane now keeps its old value
when nothing reads it but `v_readlane_b32` that the structure pass restores to the spilled SGPR
(`Lower::spill_of_missing`: through joins and writes of other lanes; any other read of the VGPR,
a per-lane copy say, keeps the refusal), and such a reload is that SGPR, still with no value, so
reading it as data stays refused and only the image instruction (whose descriptor the host binds)
uses it. Tests: `lower::tests::a_descriptor_dword_with_no_host_value_spilled_and_restored_is_no_data_read`
(refused without the rule) and `a_descriptor_dword_with_no_host_value_spilled_and_read_per_lane_stays_refused`.

**Null tests of image dword 1.** Before it sizes an image from its descriptor the console
compiler tests dword 1 against 0 (`s_cmp_eq_i32 d1, 0; s_cselect_b32 size, 0, size`): a null
descriptor is all zeros, and a view's dword 1 is never 0, since its format field (bits 20-28) is
nonzero for every image format (RDNA2 `IMG_FORMAT` 0 is invalid). The rebuilt dword 1 of
`Lower::descriptor_data` held only the width bits (30-31, width - 1), so a view of width 4k + 1
read as null and was sized 0, and a null view (host size 0) read as one of width 65,536. When the
code tests the dword against 0 and otherwise reads only its width bits (`s_bfe_u32` or
`s_lshr_b32` from bit 30) or passes it to an image instruction as the descriptor, and no join
takes it (`Lower::width_bits_or_null_test`), dword 1 is now 0 for a view of size 0 and has
format bit 20 set otherwise: exact for such code, which sees no other bit. Anything else that
reads it keeps the old dword. The view-address table path (`view_addresses`, a size read with no
use of the view) is unchanged. Test (`baremetal-gpu`, Metal):
`heap_tests::an_image_whose_width_bits_in_dword_1_are_0_is_no_null_descriptor` (a 5x8 image
read as null before). Corpus (tmi-agent, 21,600): 0 newly translated, 0 regressed, 2,739 outputs
changed (94 compute, 589 pixel, 2,056 vertex), each a program whose rebuilt dword 1 is tested
against 0.

**A size-only waterfall loop over a shifted heap index.** Many world compute programs (light and
volume passes) size a 1D image in one waterfall loop and read it in a second: each loop reads the
first lane's heap index (`v_readfirstlane_b32`), shifts it left by 5 to the byte offset of whole
descriptors (`s_lshl_b32 s, s, 5`) and loads the descriptor at that offset, the sizing loop only
its first four dwords. A load read only as data takes its view kind from another load of the
same descriptor; the two were the same only when the offset was the first-lane read itself, so
the sizing load fell to the view-address table, which holds no dword 2 or 3 for a four-dword
load, and the program was refused ("a descriptor read only as data", 705 compute programs). Two
offsets are now the same also when each is the first-lane read of one VGPR value shifted left by
one constant: every lane of both loops then names the same heap entry. Test:
`lower::tests::a_waterfall_loop_that_sizes_by_a_shifted_index_takes_the_kind_of_the_sampled_one`.
Corpus against the null-test commit: 358 newly translated (355 compute, 3 pixel), 0 regressed, 6
compute outputs changed (sizes now from the view itself, not the view-address table), 350 refused
for another reason (153 "a lane-mask join of an untracked mask: data, at a join of several
edges", 93 "a lane mask holding lanes elsewhere read as data: a program input", 74 "an image's
dwords N to N", 28 "a value the translation could not make", 2 others). Of the windowed world
run's 677 dropped compute dispatches a frame (20261127-235056), the 85 programs now translated
made 181.

## The title's wall meshes over Metal's 32 KiB limit (#3)

The interior walls of the first story scene (issue #3) are mesh programs whose outputs, as
linked, are over Metal's 32 KiB limit (fitted as native-host.md's mesh section says). On a tree that
checked each mesh program's size before linking it (`lit-world/base-3`) they were refused,
and the walls had holes. Linked and fitted (our dump of 6,685 mesh programs and the 341 pairs
our run logs name: 330 fit as linked, 9 reordered, 2 split, none over the limit), they are:
`1c451759513efb4c` with pixel program `43fba4644854c38e` (38,400 bytes as linked) and with
`64d9a8c65c927eaf` (36,864), each split into four passes of 124 vertices (32,736 and 32,240
bytes a pass: 264 and 260 bytes a vertex, four clip distances kept); `a9184e594aae6932` and
`b68376181e9c8b2f` (33,792 each) are reordered to 29,696 and 28,160. A split pass is 32 bytes
under the limit, so the measure must be exact on the title's programs as well as ours:
`baremetal-gpu` `mesh_tests::title_pairs::the_titles_mesh_programs_over_metals_limit_are_built_once_fitted`
links and fits these pairs, checks that every pass is within the limit and keeps its clip
distances, and has Metal build each pipeline with all its passes. It runs on your own dump of
the title's containers (`BAREMETAL_TITLE_SHADERS=<folder>` of `<stage>_<hash>.bin`; other pairs
with `BAREMETAL_TITLE_MESH_PAIRS=<file>`, one `mesh pixel` pair of hashes a line). It is skipped
without the folder or the converter, and fails if the folder holds none of the pairs.

## A split submission still pays its fence signals

Issue #10 asked to confirm that a refused submission still commits and signals. On the default path (one command buffer a submission) it does:

- A pass `submit_passes` cannot encode is dropped.
- The command buffer still commits, and its fence signals and order event are encoded after the passes that ran. Test: `tests/render.rs` `a_refused_pass_keeps_its_fence_signal_and_the_passes_after_it`.
- Title fences are safe in any case. `ID3D12CommandQueue::Signal` goes alone in a submission with no passes, and `Title::pump` keeps it for retry on any error.
- Empty draws, and draws with no render targets, are skipped, not refused. The host drops a draw with no colour or depth target unless its pipeline can run without attachments, and the backend drops a draw with zero counts (`empty_draw`).

Two holes were left on the split path (an old per-buffer pass switch; off by default, and `run-native.sh` does not set it):

- **The next piece cannot start.** If `next_piece` gets no command buffer, the passes from there on are lost. Their fills were paid after the last committed piece, but the fence signals and the queue's order event were not: those are encoded only by the last piece, which never existed. Every later command buffer of the queue then waits for the order value until `recover_lost` pays it 30 s later, and a fence's waiters wait until the title's watchdog. Now they are attached to the last committed piece's `Owed` with the fills, and paid from its completion handler after them (`Owed::attach_refund`, `pay_refund`): fills first, a release fence, then the events raised, never lowered. That is the console's order. Fills and events share one lock, so a payer never raises an event before the fills attached with it are written. A last committed piece that the GPU never reports on, or that was left at a stop, has no completion handler. Its recovery (`Owed::recover`, from `recover_lost` or the stop) now pays the refund too, and counts the piece as done, so a later attach pays at once. Before, refunded fills were not paid on that path either.
- **No piece event.** The piece event was made after the queue's order value was raised. If it could not be made, the submission returned as never committed with that value lost (the same 30 s wait). It is now made before anything else, so the failure touches no queue or fence state.

`Fence::encode_signal` failing on the committed path is retry-safe as it was: only a rewound or repeated fence needs a new event, its epoch is pushed only once the event exists, and the title queues its lone Signal again. Host policy, like the recoveries above: the console has no refused submissions. Tests (`victory-metal` `owed_tests`; both fail without the change):

- `a_piece_that_cannot_start_still_raises_the_fence_and_order_event`
- `a_split_submission_without_its_piece_event_leaves_the_queue_order_untouched`
- `recovery_pays_the_refund_of_pieces_that_never_started`

## The native loader

### Mapping (`native::image`, any macOS host)

`NativeImage::map` parses the PE (`baremetal-pe`), reserves `SizeOfImage` at the preferred base (`0x1_4000_0000` for the probe, as for a console title) or anywhere if that is taken, copies the headers and sections, and applies base relocations (`DIR64`, `HIGHLOW`). `finalize` sets page protections from section flags once imports are bound, taking the union where a host page holds two sections. The preferred base only works if it is free; the host binary sits at `0x1_0000_0000` and must stay below about 1 GiB. Nothing here runs title code or depends on the CPU, so the recompiler's arm64 host maps images the same way.

For ordinary and delay-loaded imports, the PE parser follows the RVA of each DLL name, lookup table and hint/name entry independently. A linker can place them in different sections from the import descriptor.

### TEB and GS under Rosetta (`native::teb`)

Title code reads the TEB through `gs:`: `gs:[0x30]` (self), `gs:[0x58]` (static TLS array), `gs:[0x60]` (PEB), `gs:[0x10]` (stack limit), `gs:[0x68]` (last error), `gs:[0x1480+]` (TLS slots). What was found out, by experiment (`M5 Pro`, macOS 27, x86-64 process under Rosetta):

1. Rosetta gives an x86-64 process the macOS ABI: `gs:` is the pthread's thread-specific data (TSD) array, with `pthread_self()` in slot 0. Slots 6, 11 and 12 (the offsets `0x30`, `0x58`, `0x60`) read as zero in a bare process, but 10 and up are libSystem's own pthread keys, 8 bytes each. A dynamic key starts at 258. Writing title data into those slots would collide with libc as soon as it uses them. Slot 1 (`0x08`, stack base) is `errno` and slot 2 (`0x10`, stack limit) is the Mach reply port, which are in use.
2. Rosetta implements the machdep call `thread_fast_set_cthread_self` (syscall `0x3000003`, `rdi` = the new GS base) for x86-64 guests, from which Wine's macOS port gets its own TEB. It works from inline assembly, with no entitlement. A pair of calls costs about 370 ns (190 ns each), measured in a loop.
3. The base to restore is not `pthread_self()`: it is the address of the TSD array inside the pthread structure, `pthread_self() + 0xE0` here on the main and secondary threads alike. Restoring `pthread_self()` itself as the base breaks `pthread_setspecific` and the process dies later in unrelated code. The offset is not an API: the structure also holds a stray word equal to `pthread_self()` at `+0xB0`, which a first version of the search took, and which crashed the process at thread exit. `host_tsd_base` therefore takes the address whose first 12 words equal what `gs:[0..96]` reads.
4. `rdgsbase` was not tried; the base is found by the search above.

Decision: each thread has two GS bases, the host's (pthread TSD) while host code runs and its own TEB while title code runs, swapped at each crossing by the bridge. The alternatives and why they lose:

| Option | Cost | Why not |
|--------|------|---------|
| Write TEB fields into free TSD slots, no swap | none | `0x08`, `0x10` and `0x58`/`0x60` collide with `errno`, the reply port and libSystem keys; `0x1480` (TLS slots) lands among dynamic pthread keys |
| Patch every `gs:` access in the title (as `tls.rs` and `masked.rs` patch) | patch time; the game has about 53,000 `gs:[0x58]` loads alone | Fragile, and the recompiler will make it moot: it lowers `gs:` to a register-relative access |
| Swap per crossing (chosen) | 370 ns per host call and per callback | Simple and exact; every `gs:` offset works. The cost is the first thing the recompiler removes |

At 370 ns a crossing, 100,000 host calls per frame cost about 37 ms. The Wine path pays far more per call (see the profile in the task), and a title calls the host mostly for `Sleep`, events, memory and the console API, not per draw. Cheaper paths for hot calls (a TEB-only function such as `GetLastError` or `TlsGetValue` can be inlined into the stub with no swap) are a next step.

`ThreadTeb` (in `teb.rs`) is a `0x2000`-byte block with the fields above, `StackBase` and `StackLimit` from `pthread_get_stackaddr_np`, `ClientId`, a pointer to the thread's TLS array, a shared fake PEB (`ImageBaseAddress` at `0x10`), and, at `0x1F00` (unused by Windows), the thread's host GS base for the bridge to swap back to. Every host thread that calls into title code gets one on first use (`teb::current`).

### Static TLS

`register_tls` gives each image with a TLS directory the next index, writes it to the image's `_tls_index` (the TLS directory's `AddressOfIndex`), and records the template. Each thread's TEB gets an array `[block_for_image_0, block_for_image_1, ...]`, each block a copy of the template plus zero fill, so `mov rax, gs:[0x58]; mov rax, [rax + _tls_index*8]; add rax, SECREL(var)` works for an exe as for a DLL (the Wine path needs `tls.rs` to redirect exe loads because Windows gives an exe index 0 by rule; here there is no such rule). Images must be registered before threads that use them start; a thread made earlier has no block for a later image. The probe checks that a thread gets a fresh copy (`100`, not the main thread's `101`), through `CreateThread`.

### The calling-convention bridge (`native::bridge`)

Title to host (`baremetal_bridge_to_host`, reached through a 32-byte stub per import: `mov r10, target; mov r11, context; mov rax, bridge; jmp rax`):

- the stub keeps the Windows return address and shadow space; the bridge saves `rbx`, `rdi`, `rsi`, `r12`-`r14` and `xmm6`-`xmm15` (the Windows ABI makes these the callee's to keep, the System V ABI does not), spills `rcx`, `rdx`, `r8`, `r9`;
- it switches GS to the host base held at `TEB+0x1F00`, loads `rdi, rsi, rdx, rcx, r8, r9` from the four spilled registers and the first two stack arguments, copies stack arguments 7 to 12, and calls the target with `al = 0`;
- it switches GS back to the TEB, restores the saved registers and returns. `rax` and `xmm0` pass through unchanged, since both ABIs return there.

The bridge covers up to 12 integer or pointer arguments. A function with `float` or `double` arguments cannot be remapped without its signature, because the two ABIs number the float registers differently once an integer comes first. Those are written `extern "win64"` and registered with `declare_win64(address)`; they go through `baremetal_bridge_win64`, which swaps GS and nothing else (up to 8 arguments; floats stay in `xmm0..3`). The probe does this with `ProbeScale(double, int)`. A float return needs nothing.

An unresolved import gets a stub whose context word is its `ImportSite`; the bridge hands the site to the handler in place of the first argument, which logs (`ReturnZero`) or aborts (`Trap`), the same policies as the Wine path. The probe checks the names reach the report and that `ReturnZero` returns 0. Once per bound image (late-loaded DLLs included), `native imports bound` names them at warn level as `dll!symbol` (`dll!#n` for an ordinal) in its `unresolved` field, so a log shows what a DLL lacks before any of it is called; with nothing missing the line stays at info.

Host to title (`call_win64(fn, &[u64])`): four register arguments, the rest on the stack above 32 bytes of shadow space, 16-byte alignment, GS to the thread's TEB, call, GS back. Used for TLS callbacks, entry points, thread start routines and every callback title code hands the host. It nests: title, host, title again, with an explicit base each time rather than a toggle. A test (`the_bridge_preserves_windows_callee_saved_registers`) runs hand-assembled Windows-ABI code that sets `rdi`, `rsi` and `xmm6`, calls a host function that clobbers all three, and checks they survive.

### Imports and the HLE

`native::bind_imports` takes an `ImportResolver` (the same trait the Wine path uses, so `baremetal_hle::HleResolver` works unchanged), writes a stub address into each IAT slot (title exports are bound directly), and reports counts. `HostPolicy` on macOS resolves allowed DLLs (`kernel32`, `kernelbase`, `api-ms-win-core-*`) to `baremetal-hle::host_posix`, which is the first slice of "the host's own Win32, reimplemented on POSIX": `GetLastError`, `SetLastError`, ids, time (`QueryPerformanceCounter`, `GetTickCount(64)`, `Sleep`), `VirtualAlloc/Free/Protect`, `TlsAlloc/Free/GetValue/SetValue`, events, semaphores, `WaitForSingleObject`, `CloseHandle` and `CreateThread` (title threads), over a handle table. Everything else lands in the unimplemented-import stub, named. This module is x86-64 only for now because it reads the TEB; once the recompiler defines its thread context it moves behind a `current_teb()` that both hosts provide.

The HLE functions are `extern "system"`, which is System V on macOS (x86-64 and arm64 alike), so no change to the 100+ existing HLE modules is needed to bridge them. The ones that compile on macOS today (the portable modules: `kernel`, `xgameruntime`, `gameinput`, `d3d12x`, `audio`, `dsp`, `xg`, `rpcrt4`) are in the registry; `files`, `xmem`, `lifecycle`, `net`, `media`, `dstorage`, `apu`, `xsystem` and `fidelityfx` are `cfg(windows)` and are the porting backlog.

### Load-time patching of Rosetta cache-line loops (#110)

On by default (`BAREMETAL_PATCH_ROSETTA_LOOPS=0` opts out so `seh::signal` handles every loop trap as before, skipping a whole `clwb`/`clflushopt` flush loop in one signal and zeroing the whole `clzero` clearing loop; `dump.rs` logs both `EMULATED` and `CACHE_HINTS_SKIPPED`). While an image is still `READ_WRITE` at the start of `NativeImage::finalize` (`baremetal_loader::rosetta_loops`), whole executable sections (`IMAGE_SCN_MEM_EXECUTE`, covering leaf helpers with no `.pdata` entry) are scanned:

- **13–14-byte `clwb [p]` / `clflushopt [p]; add p, 0x40; cmp p, limit; jbe/jb` flush loops** (8 sites in the main image) have their 4- or 5-byte hint instruction replaced in place with a multi-byte `nop`, leaving the loop's own `add`, `cmp` and `jb`/`jbe` intact.
- **12-byte `clzero; add rax, 0x40; cmp rax, <limit>; jb` clearing loops** (6 sites in the main image) have only their leading 7 bytes (`clzero; add rax, 0x40`) replaced with `jmp rel32; 66 90` to per-site stubs mapped within ±2 GiB of the image (protected `READ_EXECUTE` before any jump is written into the image, and released in `NativeImage::unmap`), leaving `cmp rax, <limit>; jb` at `site + 7..12` intact for rotated `while` loops entering at `cmp`. Assumptions: no caller branches into `site + 3..7`, and the stub pool has no `.pdata` unwind entries, so a fault inside a stub stops `walk_frames` there (never reaching an enclosing `__try`) and the unaligned stub path temporarily pushes one scratch register.
- Tests: `rosetta_loops::tests`, `native::image::tests::finalize_patches_clzero_and_cache_hint_loops_and_runs_without_sigill`.

## Lockstep: refused one-wave compute on a 32-lane host

The fast translation runs a program as one lane does (`structure`, decision 0003): a branch on EXEC is a branch on the lane's own bit. On a 32-lane host a console wave of 64 lanes is two host waves, and a cross-lane operation reaching across them (`lower/halves.rs`) needs both at a group barrier, which lanes that went separate ways never reach together; each such shape needed its own proof, and the rest were refused ("a cross-lane operation between host waves in divergent code", "LDS shared in a wave the host splits, in divergent code" and others).

In compute, `ds_bpermute_b32` reads within each 32-lane half. Address bits 6 through 2 select the source after the instruction offset is added (RDNA2 ISA §10.4.4). An EXEC-disabled source supplies zero. A split wave needs no group-shared exchange or barrier for this instruction.

A wave64 compute program refused that way whose group is one console wave (64 threads or fewer) is translated again in lockstep (`emit/lockstep.rs`): every host thread follows the console wave's one program counter. Each `s_cbranch_execz`/`execnz`/`vccz`/`vccnz` becomes `s_cmp_{eq,lg}_u64 mask, 0` and an SCC branch (`lockstep::branches`), and the structuriser (`structure::lockstep`) takes SCC of a mask operation as a test of the whole mask. A mask read as a number is the console's ballot (`wide_ballot`), the same in every thread, and so is every lane-to-scalar value: `v_readlane_b32` (`wide_read_lane`), and `v_readfirstlane_b32`, which in lockstep reads the lowest lane of the wide EXEC (`lockstep_first_lane`), not each host wave's own first lane. Every branch is then uniform across the group, every thread reaches every block and barrier the same number of times (loops too), and the exchanges are allowed everywhere. EXEC is only a predicate: what reaching a block no longer proves stays each vector instruction's guard (a register write keeps its old value where EXEC is off; a store is skipped). LDS takes a group barrier before and after each write (`lockstep::lds_barriers`), outside its guard: the other half's next read sees the write, and no half overwrites what the other has yet to read. Whole-wave code runs literally, not through the section simulation (`wave.rs`): every thread is there, DPP, `v_permlane16`/`x16` and `ds_swizzle` stay within the host's 32 lanes, and `v_readlane_b32` crosses the halves through the exchange. A program is refused by lockstep (its message is then the refusal) when a branch it cannot make uniform remains ("a branch not uniform across a console wave run in lockstep"). Groups of several console waves run this way only in the paired form, with `BAREMETAL_PAIRED_WAVES=1` (below). Before lowering, a static check (`lockstep::split_branch`) follows what each branch's SCC is made from: scalar inputs, lane masks (their number is the ballot), `v_readlane_b32` of a uniform lane, `v_readfirstlane_b32` and scalar work on those are the same in every thread; a VGPR input, a waterfall loop's first-lane read (each lane keeps its own descriptor dword) or any other scalar a vector instruction writes is not, and a branch on one is refused ("a branch in lockstep on a waterfall loop's first-lane read, each lane's own", "... on a scalar a vector instruction writes per lane", "... on a vector input") rather than left to hang at a barrier. Lockstep reuses the fast path's resource tracking: its program has the same values and sites, and a waterfall loop is proved on the program's own `s_cbranch_execnz`, which lockstep rewrites. None of the dumps measured below trips the check.

`BAREMETAL_NO_LOCKSTEP=1` turns the fallback off (refusals as before), to compare. Tests (`baremetal-gpu`, Metal): `split_wave_tests::a_lane_read_behind_an_exec_branch_runs_in_lockstep`, `a_first_lane_read_in_lockstep_is_the_console_waves_first_lane`, `a_per_lane_loop_shares_lds_across_the_halves_in_lockstep`, `a_whole_wave_prefix_sum_behind_an_exec_branch_runs_in_lockstep`, `whole_wave_code_that_is_no_reduction_runs_literally_in_lockstep`; no GPU: `gfx_refusal_tests::a_lane_read_behind_an_exec_branch_translates_in_lockstep`, `lockstep::tests::a_branch_on_a_waterfall_read_would_split_the_halves_and_is_refused`.

Measured offline (27 November) on the 1,765 compute containers the HDR and prologue runs dumped as refused (Series S, `wave32_host` and `zero_copy_memory` as the game translates): main translates 189 of them today; with lockstep 285 (96 more, all wave64 groups of 64 threads or fewer; none of the 189 changes, since lockstep runs only after a refusal). Of the 96, 35 were refused for a cross-lane operation or LDS after the split, 34 for lane-mask joins "on the host's lanes" or "at a join of several edges" (every join is uniform in lockstep) and 27 for whole-wave code the section simulation did not follow (run literally in lockstep). What lockstep still refuses in that class (188): lane masks as data it cannot express, "a lane-mask join of an untracked mask: a value the translation could not make" (53) and "a lane mask holding lanes elsewhere read as data: a scalar operation not modelled" (51), both from masks still being per-lane booleans in the structuriser; then "a hardware SGPR input" (15), others under 8 each. Not run this way: 74 refused programs whose group is several console waves (64 not for a descriptor), and 93 wave32 programs (one host wave each, no split; their refusals are lane-mask joins and descriptors; run in lockstep since #57, below).

### Lockstep for 32-lane programs (#57)

A wave32 compute program the fast path refuses is retried in lockstep too, in a group of any size. A 32-lane console wave is one host wave, so its ballots and lane reads are the host's own wave operations: no exchange, no barrier of lockstep's making, and each wave of a group follows its own program counter as on the console. Branches on a mask compare its one dword (`s_cmp_{eq,lg}_u32`, `lockstep::branches`), and `lockstep_first_lane` reads one dword of EXEC. In a group of several waves a title `s_barrier` is taken only where every thread reaches it once (`once_blocks`), as in the paired form, or where every live wave reaches it alike (`group_blocks`, "Barriers behind branches the whole group takes alike" below); anywhere else the refusal is "an s_barrier the console waves of a lockstep group may reach unevenly".

The class this opens is "a lane mask holding lanes elsewhere read as data: a program input": spill-heavy programs where the mask read as data is a join of masks (a phi, so no defining instruction) and its reader a spill to a VGPR lane. A per-lane reading of such a spill is not the console's: the wave runs every block some lane runs, so a mask spilled in an if's body is what the lanes that skipped the body read back too (`gfx_refusal_tests::SPILLED_JOIN_32`: the console stores 3 in lanes 2 to 31, where a lane on its own would drop lanes 2 to 4). In lockstep:

* a join of masks read as a number (or of a mask and data, or of EXEC no mask tracks) is a phi of the numbers its edges bring (`Lower::mask_join_number`, `exec_join_dword`): every thread enters along the wave's edge;
* a lane mask spilled to a VGPR lane is its number, read back without making the VGPR's other lanes (`Lower::spill_slot`); a way that never wrote the lane brings 0, where the console's lane is undefined;
* in a 32-lane program a bitwise `_b64` operation on two mask registers is that operation on each dword.

Tests: `gfx_refusal_tests::a_32_lane_wave_translates_in_lockstep_where_the_fast_path_refuses`, `a_32_lane_program_runs_in_lockstep_with_a_barrier_every_wave_reaches_once`, `a_join_of_copies_of_two_values_is_refused_on_the_fast_path_and_runs_in_lockstep`; Metal (`split_wave_tests`): `a_joined_mask_spilled_to_a_lane_is_the_waves_number_in_a_32_lane_lockstep`, `each_32_lane_wave_of_a_group_follows_its_own_way_in_lockstep`, `a_register_two_ways_leave_differently_holds_what_the_wave_ran_last_in_a_32_lane_lockstep`.


A scalar written on one arm of a lane-divergent branch is the wave's, not only the lanes' that took the arm: the console runs the arm when any lane is on, so the lanes that skipped it read the arm's value after the join. The fast path is per lane, so those lanes kept the value of the edge they took. The irradiance cache's counter add (`3a3c2b3f2364d207`, #54) shows it: the one lane the program elects (`s_ff1` of EXEC, `v_cmpx`) turns every lane on, sums the lane count over the wave and reads it with `v_readlane_b32 s7`; every lane then stores s7, but on the fast path only the elected lane had 27 and the others 0. So in a wave32 compute program (`lockstep::fits`) the fast path now refuses an SGPR phi at a join that is not uniform (`Lower::uniform_join`) whose edges bring different values ("a scalar register joined where lanes part"), and lockstep, exact for wave32, translates it. Where lockstep refuses such a program, `emit_kept` translates it on the fast path again with the old per-lane reading (`lower::PER_LANE_SCALAR_JOINS`), so nothing translated before is refused now; those programs keep the per-lane reading until lockstep takes them. Wave64 and graphics programs are unchanged. Test (Metal): `split_wave_tests::a_wave32_sum_of_one_lanes_count_over_the_whole_wave_reads_it_at_lane_0` (lane 5 had 27 and lanes 6 to 31 had 0 before).
Corpus counts (dev against #61 on the three corpora): pending the fast sweep tool (#62).

### Lockstep's paired form for groups of several console waves (#376; on by default since #2, `BAREMETAL_PAIRED_WAVES=0` turns it off)

On by default since 29 November (`Options::paired_waves`, set by the native host unless `BAREMETAL_PAIRED_WAVES=0`, `native::shaders::paired_waves`; part of the options, so of the shader cache key; it was opt-in with `=1` before, see "The paired form as the default retry" below). With it, a wave64 compute program the fast path refuses, whose group is several console waves and a multiple of 64 threads, is retried in lockstep in the paired form (`emit/lower/paired.rs`; the design is TaynanGT/Vice-Tay 5e588e8's "paired lanes", after ByFxbian's work on fxceless/baremetal-fork, lowered our own way).

* **One host wave per console wave.** Each host thread holds two console lanes: `n`, the lower, and `n + 32`, the upper, of host lane `n`. The host group is half the console's (`Shader::host_threads`, the `[numthreads]` the host dispatches by); a host wave's first flat id, rounded down to 32, is its console wave's, so the lower lane is `64 w + n` and the upper `64 w + n + 32` (`paired_console_flat`), and thread ids, lane indices and `v_mbcnt` follow from them.
* **Nothing crosses host waves.** Lockstep's reading keeps every branch uniform over a console wave, which is now one host wave. A lane mask's number is the host ballot of the lower lanes' bits (0-31) and of the upper lanes' (32-63) (`paired_ballot`); `v_readlane_b32` and lockstep's `v_readfirstlane_b32` read host lane `k & 31`'s lower or upper value (`paired_cross`). DPP rows, `v_permlane16`/`x16` and `ds_bpermute_b32` stay within 32 console lanes, so each lane's own lowering of them is the console's. No exchange through `xchg`, no group barrier of lockstep's own: the title's `s_barrier` is the group barrier, which every console wave reaches as on the console (only where every thread arrives once, as `once_blocks` finds, or every live wave alike, as `group_blocks` does; anywhere else lockstep refuses: "an s_barrier the console waves of a lockstep group may reach unevenly").
* **Two lanes, one lowering.** The lowering keeps a second copy of its per-lane state (`Twin`: values, guards, lane bits, phis, handles, the console lane id), exchanged by `swap_lanes`. A vector instruction is lowered once for each lane, the lower first, which keeps the wave's order of instructions; a scalar one once, its results copied to the other lane (`mirror`); block phis, inputs and the phis' filling run for each lane (`each_lane`). LDS: all of a console wave's lanes are one host wave, which runs them in order, so an access after a write gets a group-shared fence (no barrier) instead of lockstep's group barriers around writes.
* **Cost.** Each thread does both lanes' vector work; there is half the threads. Measured on an M1 Pro (`split_wave_tests::paired_lanes_at_the_scale_of_a_world_dispatch`, a loop of lane reads): 4,096 groups of four console waves in 5.5 ms against 5.1 ms for the same threads in one-wave groups; `paired_lanes_by_group_count` (ignored, a measurement) is right at every count from 1 to 1,024 groups.
* **Not taken:** groups that are not a multiple of 64 threads (a console wave would be half a host wave), and the shapes lockstep refuses anyway.

This replaces the barrier of two host waves waited for by spinning that #438 tried: right in small tests, it hung the GPU once more groups than run at once were dispatched (128 groups of four waves on an M1 Pro) and timed out in a game run. Tests (`baremetal-gpu`, Metal, `split_wave_tests`): lane reads in groups of two and four console waves with a different EXEC in each, a per-wave loop sharing LDS with different trip counts, whole-wave prefix sums behind a branch each wave takes differently and behind a branch on a mask ANDed with EXEC (the shape of `eee76bf6`, #258), the refusal of a title barrier in such a loop, the two whole-wave votes used as branches that #527 found in the screen-lighting computes, each under an EXEC skip (`s_bcnt1_i32_b64 s6, vcc` then `s_cbranch_scc0`; `s_and_b64 vcc, exec, s[4:5]` then `s_cbranch_vccz`; both refused on the fast path with "a cross-lane operation between host waves in divergent code"), and the world-scale run above; `several_waves_branching_differently_are_refused_today` (the switch off) and a ballot shape the fast path takes, unchanged. Measured (28 November, by alexballvideos-netizen on #541, an M3 Max, Series X): over a corpus of 21,579 shaders, the switch off changes nothing against `main`; on, it gains 10 compute programs (`eee76bf6` among them), loses none and changes no other output, and no shader is still refused for "a cross-lane operation between host waves in divergent code". In game (two headless 330 s runs), that refusal went from 12 to 0, `eee76bf6`, `08b62ac5` and `ab95b63f` ran, and neither run had a GPU time-out or page fault. Not yet established: whether the four ray-traced passes then dispatch real work, and the picture. `--example sweep` reads `BAREMETAL_PAIRED_WAVES` as the native host does.

#### The paired form as the default retry (#2, #5, 29 November)

The paired form was opt-in until 29 November. It is now the native host's retry for a wave64
compute program in a group of several console waves that the fast path and the other forms
refuse (`native::shaders::options`, `paired_waves`); `BAREMETAL_PAIRED_WAVES=0` turns it off. Only
`lockstep::fits` reads the option, so a program that translates today is translated the same way.
What changes is which programs translate, and the reason given for those that still don't: when
the retry is refused too, the refusal is the retry's, as for one-wave lockstep.

Measured on a 40,617-container world corpus (`dev` f6d9cf21, the same tree with and without the
retry):
- 1 in 40 of every container (1,037): 0 changed outputs, 0 regressions.
- The 1,004 containers `dev` refuses:
  - 16 translate. 9 were "a register joining a lane mask and data, read as data", 4 "a title
    barrier not proved exactly once on every group path" (the tiled lighting's `898d9c1a`,
    `7675b795`, and #52's `4e2edbd6`, `f44473eb`), 2 "a cross-lane operation between host waves
    in divergent code" (`60d3de29`, the tiled lighting's `6b9a7a8c`) and 1 "an opaque lane mask".
  - 17 now give the retry's reason, "an s_barrier the console waves of a lockstep group may reach
    unevenly": 14 of the title-barrier refusals (`607fa9c7` and `95d5d072` among them, a barrier in
    a loop whose trip count the program reads from memory) and 3 of the cross-lane ones.
  - 0 regressions, no timeouts.
- The extra attempt: 0.2 s in all over the 33 programs whose result changed, at most 0.1 s for
  one (translated one at a time, no cache, both ways).
- All 16 newly translated programs convert and make their compute pipeline on Metal
  (`baremetal-metal`, native arm64).

Test on Metal: `split_wave_tests::waves_that_end_before_a_barrier_leave_the_others_at_it_in_the_paired_form_at_world_scale`.
In groups of four console waves, two end before a title barrier, and the threads of the other two
meet there, read each other's LDS and a lane of their own. It runs at 1 and 4,096 groups.
`group_blocks`' guess, that Metal's group barrier does not wait for a simdgroup that ended, is
tested here at the scale of a world dispatch; the earlier test of it (`a_32_lane_wave_that_ends_early_leaves_the_others_at_their_barrier_in_lockstep`)
ran one group. The `split_wave_tests` that check a refusal of the paths before the retry now
ask without it (`fast_path`).

### If-conversion for groups of several console waves (#376)

`emit/lower/predicate.rs` implements the acyclic part of this design for wave64 compute
on a 32-lane host: 65–256 threads, no LDS communication or atomics,
waterfalls, indirect branches, conditional execution-mode changes or loops. It is tried
only after the fast path reports a divergent cross-half exchange. The existing
`keep_lanes_to_end` retry has priority; programs it already handles keep their output.
A failed proof preserves the original refusal. `BAREMETAL_NO_CONSOLE_FLOW=1` disables this
fallback too; the existing, off-by-default `BAREMETAL_TRACE_CONSOLE_FLOW` diagnostic reports
`console if-conversion: translated` or the candidate's refusal.

All threads visit the original blocks in topological order. Each original edge carries
a console-wave predicate, computed with `console_branch` and full 64-bit ballots. A block's
predicate is the OR of its incoming edges. Data, SCC, mask, descriptor and spill joins select
on those edges instead of using CFG phis for the removed branches. Vector writes retain
EXEC as well as the wave predicate; instructions that ignore EXEC still do so. Resource
accesses stay inside the wave predicate, including scalar loads, so an untaken arm does not
speculatively access a descriptor or address. Guarded results join before later uses.
Whole-wave code runs literally, and first-lane reads use the full EXEC through the existing
console-flow helpers.

Exchanges stay outside resource and EXEC guards. Each console wave uses its own pair of
slots in the existing `xchg` array; different console waves do **not** exchange their values.
A cross-half exchange still takes two group barriers, independent of the number of console
waves. The final emitted CFG is checked to be acyclic, with every exchange barrier on every
entry-to-return path and every value dominating its uses (including values produced by
instruction-level guards). A candidate that fails either check stays refused.

The cyclic extension below uses a group-wide active condition: a console-uniform loop
condition is not necessarily group-uniform. LDS also requires the phase/order proof
described below. Neither a half-local first-lane approximation nor a barrier under a
divergent condition is allowed.
The 256-thread limit is a conservative cost bound, not a measured hardware limit: all waves
execute both arms' arithmetic. Measure execution cost before raising it.

The 27 November 19,104-container audit has 54 total refusals, 38 for divergent cross-half
exchange; this bounded path translates seven shadow variants, leaving 47 total refusals and
31 in that class. GPU execution and shadow rendering are pending coordinator validation.
See [the site inventory, exact changed filenames, tests and reproduction commands](shadow-if-conversion.md).

### Synchronized multi-wave loops

`emit/lower/synchronized.rs` extends that fallback for cyclic programs and for
acyclic LDS/atomic programs, with 65–1024 threads. Pure acyclic if-conversion
retains its 256-thread bound. It uses the existing full-console scalar/EXEC lowering and
resource predicates. `emit/bitcode/synchronized.rs` carries a console PC, previous
block and numeric SSA state per wave. All threads repeatedly visit every console
block and its instruction guards in a fixed order. A matching PC commits the
original block's values and edge; inactive waves retain state and skip resource
effects while still participating in every exchange. Phis select their original
predecessor's saved values before any updates, including nested-loop backedges.

Every instruction guard must reconverge before wave operations/barriers and the
region tail. The final emitted CFG must have no cycle except the generated group
back edge, all barriers must be mandatory on that traversal, and SSA dominance
is checked to a fixed point. Nonuniform branch sources keep their exact lockstep
refusal. The PC/SSA rewrite is bounded to 65,536 added instructions and 16,384
numeric carried values, plus the group votes and LDS fences described below;
there are no per-iteration body copies.
The original per-console-loop limit counters remain in place.

At the traversal's end all launched threads publish their active flags in disjoint
existing exchange slots, take a TGSM group barrier, read/OR the same host-wave
representatives and take a second barrier before slot reuse. Only this group-wide
OR chooses the back edge. Finished waves therefore remain at all exchanges while
another wave continues. This avoids relying on an unvalidated per-pair atomic
counter/poll barrier and its visibility, reuse and residency/progress assumptions.

Round 3 adds mandatory title phases and guarded LDS accesses. Before scheduling,
every title barrier must be outside cycles and on every original exit path
(`once_blocks`); the existing empty-EXEC exit retry retains priority. Each title
barrier splits its console block into regions. All waves park at that barrier PC
until a group vote proves every wave has arrived, then cross the phase together.
Repeated polling fences do not replay source effects. LDS accesses have collective
fences before/after, with loads, stores and atomics under wave reach plus EXEC.
Inactive lanes preserve old results and never dereference their LDS addresses.
The phase fences include UAV memory for scheduled buffer/image/global effects.

D's four 1024-thread classify helpers pass after the existing empty-wave retry;
E and F pass the static phase proof directly. Two G worklist programs pass;
six G programs and I retain exclusions for waterfalls or cyclic title barriers.
J's acyclic 1024-thread buffer atomics also translate. Source elections use full
64-bit EXEC, so elected LDS atomics execute once per console wave, and first-lane
returns reach both halves even when one half has no active EXEC lanes. Per-lane
buffer/global add, unsigned-min and compare-exchange use the existing thread
atomics. Unlisted atomics/DS operations, GDS, waterfalls, unresolved indirect
control, scalar memory effects and conditional mode changes stay excluded.

A safety-limit escape in a schedule with title barriers cancels the whole group
at the latch; conditional loops cannot use their ordinary exit to release an
incomplete phase. Earlier schedules without title barriers retain their limit
behavior. The full-console exchanges, LDS fences and title polling all execute on
every traversal. F has 67 exchanges, 38 LDS sites and five title barriers: **229
group barriers per traversal**, including continuation/cancellation. At 1024
threads a group vote reads 32 representatives per thread (32,768 loads), and
exchange scratch uses 4096 bytes in addition to title LDS. Hardware cost remains
unmeasured; this implementation favors a checked ordering over dispatch speed.

**Group-shared memory over Metal's 32 KiB (#183).** Metal takes at most 32 KiB of
thread-group memory for a compute pipeline. Its converter counts the title's LDS (`lds`)
and the exchange slots (`xchg`) together. The communicating schedule keeps 8 slots for each
host wave: 1 KiB for a group of 1024 lanes. World compute `aa1673493f23f77b` (1024 lanes,
wave64) asks for exactly 32 KiB of LDS, so it came to 33,792 bytes and the converter refused
the pipeline. The title uses all of its LDS: an interval bound of the program's 112 LDS
accesses ends at exactly 32,768 bytes for 11 of them. Fewer slots do not fit either, because
any scratch on top of 32 KiB is too much. So a compute lowering whose `lds` and `xchg`
together are over 32 KiB is now refused ("group-shared memory over Metal's 32 KiB"), and a
sweep counts it, where before the converter refused it later. Since #336 the paired form
(`BAREMETAL_PAIRED_WAVES`, on by default), which runs a console wave as one host wave and
needs no slots, takes both programs of the Series X corpus with this shape,
`aa1673493f23f77b` and `a4a518b99084f20b`, before the schedule (a sweep of the 21,579
containers against `dev` 457fcdce changes no line). With
`BAREMETAL_PAIRED_WAVES=0` they reach the schedule and are refused, and their dispatches are
dropped. #346 tracks a fix for such programs: put the slots in the title's top LDS words,
saved and restored around each exchange. Tests:
`communicating_tests::title_lds_and_exchange_slots_together_fit_metals_32_kib` (31 KiB of
LDS lowers; 31.5 and 32 KiB are refused) and, on Metal,
`communicating_multi_wave::title_lds_and_exchange_slots_fill_metals_32_kib` (with 31 KiB of
LDS and 1 KiB of slots the converter takes exactly 32 KiB; with 32 KiB of LDS the paired
form runs; the values are right in both; with the paired form off, the translation refuses
32 KiB of LDS).

`BAREMETAL_NO_CONSOLE_FLOW=1` disables this extension too. The existing off-by-default
`BAREMETAL_TRACE_CONSOLE_FLOW` reports region/live-instruction counts, title-barrier
and prologue/scheduled LDS-site counts, prologue/per-traversal barrier counts, and
`console schedule: translated` or the precise failed proof. The round 3 sweep of
19,104 containers has **19,081 translated, 23 refused**: twelve new successes,
zero changed fingerprints among the prior 19,069 successes. Seven of the old
divergent-exchange set remain: two retain that literal message, five now report
`a title barrier not proved exactly once on every group path`.

**A barrier in a loop of a constant trip count (`emit/unroll.rs`).** A compute program refused with that reason (or lockstep's "an s_barrier the console waves of a lockstep group may reach unevenly") is translated once more with such loops unrolled in the console code. The loop must end in a back `s_cbranch_scc0`/`scc1` whose fall-through is the only way out, hold an `s_barrier`, branch only forward inside itself, and exit on a compare of scalars made from constants alone (32-bit moves, adds, subtracts, multiplies and logical and arithmetic shifts of the loop's counters), worked out trip by trip, at most 16 trips. Then every console wave of the group makes the same trips and reaches the barrier on each, as on the console; the copies, one a trip with each back branch an `s_nop`, put each trip's barrier outside any cycle, where the scheduled form takes it. Programs with `s_getpc_b64`, `s_setpc_b64`, `s_swappc_b64` or `s_call_b64` are left alone (their addresses would move). A refusal of the unrolled program reports the original refusal; nothing that translated before is unrolled. The world-bound case is `b0d5ffa0801b7450` (16x16, four console waves, a counter from 0 to 2 around an elected LDS add and a barrier; writes a 256x256 target and a 1x1 count), dispatched and dropped in the first interior room before. Tests: `unroll_tests` (the copies word for word; a counter from a user SGPR or with 64 trips is kept; the program refused without unrolling), and on Metal `split_wave_tests::a_barrier_loop_of_two_trips_unrolled_sums_its_vote_twice_on_the_gpu` (two console waves, a vote in divergent code summed in LDS over two trips: 2,720 in every lane).

**Loops that halve their counter (#288).** Group reductions halve a stride each trip. The unroller
missed three of their forms, and now takes them:
- `s_ashr_i32` (a counter from 192 while not below 6: 6 trips): `eval` didn't know the arithmetic
  shift.
- More than 8 trips (from 512 by `s_lshr_b32` until 0: 10). The limit is now 16; the 16K-word cap
  on unrolled code still bounds the result.
- A program with an IR block copy anywhere (the IR gives a multi-entry loop one entry, and the
  copies share an offset) had none of its loops unrolled. Now only a loop that holds such a copy
  is skipped; the copies are made of the code words, not the IR.

On a 40,617-container world corpus (`dev` bac8f6d9), this took the four programs that translated
before #52 and stayed refused after #215: `67e181d3a101bd72`, `fb9c7f430da14c4c`,
`b33d65393cc79e79`, `eeed82b877b44b5f`. Nothing else changed: 0 regressions on `dev`'s 1,004
refused containers, 0 changed outputs on a 1-in-40 sample. Metal makes the pipelines of the first
two. The other two ask for 33,792 bytes of threadgroup memory, over Metal's 32 KiB, as #183's
program does. Tests: `unroll_tests::a_loop_halving_its_counter_is_copied_once_a_trip` (10 trips by
`s_lshr`, 4 by `s_ashr`, a negative counter keeping its sign), and on Metal
`split_wave_tests::barrier_loops_that_halve_their_counter_are_unrolled_and_sum_their_vote_each_trip_on_the_gpu`.

The [round 2 report](shadow-synchronized-loops.md) records the earlier loop proof.
The [round 3 report](shadow-lds-atomics.md) gives the phase/atomic proof, per-class
ordering findings, precise remaining refusals, cost accounting, synthetic value
tests and exact coordinator GPU commands. GPU values, pipeline acceptance,
resource limits, dispatch cost and rendered shadows remain unverified.

Each of the three fallbacks has its own switch, read by the native host (`native::shaders::options`, part of the options and so of the shader cache key): `BAREMETAL_NO_IF_CONVERT=1` (acyclic if-conversion), `BAREMETAL_NO_SYNC_LOOPS=1` (synchronized loops) and `BAREMETAL_NO_COMM_WAVES=1` (the communicating schedule, round 3). The `sweep` example takes `--no-if-convert`, `--no-sync-loops` and `--no-comm-waves`.

**Checked on the GPU and in game (28 November, M5 Pro 48 GB, `dev` d6584fa1, #1).** The 21 Metal value tests of these paths pass on the device, none skipped (`split_wave_tests::communicating_multi_wave` 9, `synchronized_multi_wave` 8, `predicated_multi_wave` 4). The light-list programs of the prologue's first shot translate through them: `0c028454b58543f0` (16x16, four console waves), `eae3498e6553afa8` and `b8f3f7979d6bbc50` (1024 threads, sixteen waves) through the communicating schedule (refused at 0x6e8, 0xf8c and 0xf9c with `--no-comm-waves`), and `191ecaed66eea3b1` (16x16) through if-conversion (refused at 0x3f8c with `--no-if-convert`); `BAREMETAL_PAIRED_WAVES=1` gives the same outputs. In a windowed 300 s run with the README's lit-world switches and `BAREMETAL_TRACE_PASSES` over two world frames of that shot, Metal accepted their pipelines and all four ran (no pass dropped in the window: 18,082 ran). `0c028454b58543f0`'s two targets hold data: the R32F 853x480 target is 91.9 % non-zero and the R16U 426x240 one 94.0 % (both 0 % on `lit-world/base-3`, where the four were refused). The light-list buffer's five writers ran and its 29 readers a frame too (18 of them were refused there). The tile masks at 27x15, 54x30 and 7x4 are non-zero, apart from three textures whose writers ran (not followed). The deferred light target (R16G16B16A16F 853x480, written by the draws that read the light lists) lights the room: outside the window its mean (as dumped) is 23.3 with 0.1 % black texels, against 10.9 and 24.8 % on `lit-world/base-3`, and the character is lit by the window instead of black (99.2 % black there). That comparison is between two branches, not these programs alone. With `BAREMETAL_NO_COMM_WAVES=1` on `dev` (two runs) the presented frame at 285 s of the same shot loses the window's light on the character's hair and shoulders; the brightness of the rest of the room varies between runs of the same switches as much as between the switches (interior mean 20.7 with the schedule, 22.3 and 22.4 without), so no difference there is claimed. Dispatch cost was not measured.

## Shared loop bounds in lockstep compute (#288)

The last lockstep retry can prove that every wave reads the same loop bound from group-shared
memory (LDS) even when the loop overwrites that word on a later trip. For a read in barrier
phase N, each block has a minimum number of barriers from entry. A store beyond N cannot race
the read. At a scalar join, only incoming edges reachable by N contribute to the address range.
This distinction matters on the first trip, where the induction variable still has its initial value.

A guarded vector address is usable only for lanes that executed its definition on the same visit.
The proof checks both offsets of a strided two-word store and gives up if a byte address could
wrap. A synthetic two-wave group reads its bound, changes the store address after a barrier,
and reports the final value and trip count. A first-trip store that overlaps the bound is refused.

The loop barriers in `0f6e2b2e2dd4b4f8` and `15a505084f355e59` pass this check. Both programs
then reach the separate refusal “a descriptor outside the heaps”. The four locally checked
programs whose loop bound comes from a buffer still fail the barrier check.

## Lane masks joined with data

A lane mask joined at a block entry with a register that holds data on one edge (the BVH walks
pop masks from memory) is, in a lane, that lane's bit of the number the edge brings: bit `i` of a
mask is lane `i` (RDNA2 ISA, EXEC and VCC). It is taken only where the wave takes one edge (a
uniform join) and with the console's lanes. Wave64 programs now take it too, the low dword for
lanes below 32 and the high dword above, from the high register's join on the same edge; they
were refused as "a lane-mask join of an untracked mask". What stays refused says why, after that
text and a colon: "data, on the host's lanes", "data, at a join of several edges", "data whose
high dword is not known", "a value the translation could not make", "an SCC or lane bit" or "no
value on that edge". `addr_tests::a_wave64_mask_joined_with_data_takes_each_lanes_bit_on_the_gpu`
(`baremetal-gpu`) runs such a loop on Metal with the host's options (a console wave as two host
waves): lanes 32 to 35 take their bit from the high dword. The story-load log of issue #110
(Series S) has three compute programs refused with the old message; whether they are this wave64
form is not known.
One kind of data is a lane bit on the host's lanes too: a constant of every lane or none
(`s_mov_b64 s, -1` or `0`, both dwords in wave64), whose bit is the same in every lane
(`Lower::all_or_none`). The G-buffer's pixel programs carry such a mask round a loop. It is
SCC's all-or-nothing (`s_cselect_b64 s, -1, 0`) on entry and -1 on the way round, which the
structure cannot join because it is no function of fixed lane bits. Of the 9,995 dumped pixel
programs, 338 more translate (7,172 to 7,510), and none regress. Test:
`emit::gfx_refusal_tests::a_pixel_program_joins_a_loop_mask_of_all_lanes_or_none_on_the_hosts_lanes`.
Data an edge brings is not needed at all where no lane of that edge reads its bit
(`Lower::unneeded_edges`). That now covers the else part of an if that reuses a data register as
a mask: the then part writes the mask, the lanes that skipped it bring the data to the join, and
the else part, a block further down, first clears its own lanes' bits (`s_andn2` by EXEC, where
every lane of the edge is in EXEC). A read in another block counts only where neither block is on
a cycle. Of the 9,995 dumped pixel programs, 273 more translate (7,606 to 7,879), none regress and
24 lane-mask joins stay refused (285 before); the vertex corpus is unchanged. Test:
`emit::gfx_refusal_tests::a_pixel_program_joins_data_an_else_part_clears_with_its_exec`.

**An EXEC skip through an else part (#11, 30 November).** The edge an `s_cbranch_execz` takes
brings an empty EXEC, so a joined mask read only ANDed with that EXEC needs nothing from it
(`execz_empties` in `Lower::unneeded_edges`). That held only when the skip jumped straight to the
join. When the if has an else part, the skip lands on the else block, which (with no EXEC write of
its own) falls into the join, and the edge into the join comes from that block. Now the check
walks back through such relay blocks: each has the one way in, jumps to the next, and the EXEC the
reader sees is the same SSA value the skip tested, so it is still empty. No relay block may write
either half of EXEC: the readers' EXEC is the low dword's value, and in a wave64 program a block
that sets only `exec_hi` would leave it the same while giving the upper lanes back. This is not a guess: an
AND with an empty EXEC is 0 whatever the other operand holds. A block that writes EXEC makes it
another value, and the edge stays needed. It is the shape of most of the world compute programs
refused as "a descriptor read only as data": a sampler loaded from the sampler heap in one if
leaves its dwords in a register a later if uses as a mask, and the skips of the later ifs bring
those dwords to the joins (`BAREMETAL_STALE_JOINS` guessed 0 there). Sweep of the 40,644-container
corpus against `dev` a84366f5: 115 more compute programs translate (506 to 391 refused), 34 of them refused in recent world runs, 0 regressions. 361 outputs change: lane-mask joins whose skip edge got a number's lane bit or a restored spill now get 0 there, which the AND with the empty EXEC hides. Tests:
`gfx_refusal_tests::a_join_read_only_with_exec_needs_nothing_from_an_exec_skip_through_an_else_part`,
`an_else_part_that_rewrites_exec_still_needs_the_data`,
`an_else_part_that_rewrites_only_exec_hi_still_needs_the_data`.

A join of SGPR data whose every edge brings copies of one value is that value, whatever edges
the lanes took (`Lower::copy_leaf`, `copied_number`): the copies followed are `s_mov`, a swap's
last XOR (`structure::xored_back`) and a spill read back that the structure proved is the same
value on every path (`restored`). This follows from the instructions alone: a copy keeps every
bit, so the register holds the one number on each path. With console lanes (compute) a lane mask
leaf gives its ballot. The 32-lane programs that rotate a value through a mask's register by two
XOR swaps hit it: the second swap's last XOR gives back the first one's, which the structure
counts as a mask (it XORed the mask's register), so the copy had no number and the join was
refused as "a lane mask read as data". Joins of two different values stay refused. On the
tmi-agent corpus (21,600, `local/pr-stack` 4cd9e726 with the tile-class commits): 9 more
translate (compute `28a2afab9c479d55`, `825365a94651e7ea`, `9171e6576a99ef14`,
`b797dd042ea5b43c`, three pixel and two vertex programs), none regress, 3 outputs change (joins
now numbers: copies of an EXEC mask in `0ef1184e45342d20`, of a constant-buffer dword in two
vertex programs), and 137 compute programs move on to "a descriptor read only as data". Tests: `gfx_refusal_tests::a_join_of_swapped_copies_of_one_value_is_that_value`,
`a_join_of_copies_of_two_values_is_refused_on_the_fast_path_and_runs_in_lockstep` (two values stay refused where each lane takes its own edge; a 32-lane program now runs them in lockstep, below).

Three more forms of a per-lane join, ported from VIctory-macOS 6f8fe556 (the ray-traced shadow
traces' BVH walks, `CS_RTShadowTrace32*`):
- An edge that brings a join of masks (a loop's back edge carrying what an inner region left in
  the register: that region's compare for the lanes that ran it, the header's mask for the
  others), or a mask spilled to VGPR lanes and read back, is that join (`Lower::restored_mask`).
- An edge whose lanes are in none of the masks the other edges bring, those masks being joins of
  masks a region made, reads 0 (`no_mask_lane_through_joins`): `no_mask_lane_on_edge` through
  joins, with the same reasoning (the compiler merges no value for those lanes, so where the
  whole wave skips the region the data there is a reused register).
- In compute, wave32, data written along the edge only (a region the other lanes skip reused
  the register for a constant-buffer or descriptor-table dword) is no mask for that edge's lanes:
  with the console's lanes, the lane's bit of the number, as at a uniform join, else 0. Only data
  made from no mask counts (`made_without_masks`: loads, inputs, and scalar work on them); data
  from before the region (it dominates the join, `dominates_join`) stays refused, and so does a
  mask XORed with data (`split_wave_tests::a_mask_swapped_into_a_pair_by_64_bit_xors_in_a_32_lane_wave_is_that_mask_at_a_join`).
Guesses: in the second form, where the whole wave skips the region, the data the skipping lanes
bring is never read as a mask; in the third, the mask was dead where the compiler reused its
register, so what the other edges' lanes read from it (their mask here; on the console, where the
region's write is the whole wave's, the data's bits) changes no result. Neither was checked on the
GPU against the console.
On the r81 corpus (19,127 containers, Series S, the native host's options), 22 more compute
programs translate (19,011 to 19,033): 19 by the first form (`0a5ecfee6b79e13b`,
`17af15c4015cb4b6`, `a53a7977fe762268`, ...) and 3 of the 7 traces, which need all three
(`534b3645dd344ab2`, `d50c03da6d935d87`, `ffd9788ba9fec033`); none regress and no output
changes. Two other traces now stop at a later join. Tests (`emit::lower::tests`):
`a_loops_mask_its_back_edge_brings_as_a_join_of_masks_lowers`,
`a_join_of_masks_a_region_made_is_no_mask_for_the_lanes_that_skipped_it`,
`a_mask_register_reused_for_data_a_region_loads_is_no_mask_for_its_lanes` (each fails without its
arm), and `a_mask_joined_with_a_reused_registers_data_lowers` (data from before the region stays
refused).

The resource tracer follows a descriptor spilled to VGPR lanes the same way (`Tracer::restored`,
`spilled`). When the VGPR is a phi, its edges agree when the values they spilled have one origin
in the copy propagation, not only when they are one value. The title's compiler restores a
spilled descriptor inside a loop and spills it again, so the loop's edge spills the restored copy:
another value with the same dwords. Comparing values refused all of these as "a descriptor
neither loaded nor built" (#400): 309 shaders of a 21,556-shader corpus (305 compute, 4 vertex).
With origins, 8 vertex programs translate (4 of these and 4 that were "a descriptor outside the
heaps"), none regress and no output changes. The 305 compute programs move on to "a view address
field the table gives as 0: a buffer's stride or swizzle" (290), "a descriptor's address or
format read as data" (14) and "a register joining a lane mask and data, read as data" (1). Test:
`resource::tests::a_descriptor_spilled_again_in_a_loop_is_still_the_load`.

In a mesh shader, a uniform branch can skip a block that replaces a scalar mask with a
vector compare result. At the join each mesh thread uses its group index modulo the console
wave size to read its bit. Wave64 takes lanes 32–63 from the high dword on the same edge.
A branch or operand that depends on a first-lane read can differ between the host waves and
stays refused.

## Caps on direct draws and dispatches (#20)

A count past what any of the title's calls asks for is a garbage value: a record or argument the title left unfinished, or read at the wrong place. Metal runs whatever it is given, and a command buffer of billions of vertices or groups never ends. Every command behind it on the queue then times out. On a 16 GB Mac, the WindowServer waits on the GPU until its watchdog panics the kernel, and a process stopped in that state can keep about 14 to 20 GB wired.

Indirect records were already capped on the GPU by the gate (baremetal-metal `GATE`, "The most groups a record may ask for" in native-host.md's ExecuteIndirect section):

- a dispatch or mesh dispatch runs nothing past 2^22 groups in all;
- a draw draws nothing past 2^20 instances or 2^26 vertices (or indices) in all.

Direct calls had no cap. `NativeList` now applies the same limits when the call is recorded (`list::MAX_GROUPS`, `MAX_INSTANCES`, `MAX_VERTICES`) to:

- `Dispatch`, `DispatchX` with thread counts (the groups it rounds up to), and `DispatchMesh`;
- `DrawInstanced` and `DrawIndexedInstanced`.

A call past a cap records nothing, but still needs its pipeline set, as an empty call does. The first call of each kind is logged as "a direct call asks for more work than any of the title's should", with the counts it asked for. The stats line ("native draws so far") counts them all as `capped_dispatch`, `capped_draw` and `capped_mesh`. The products are taken in 128 bits, so three garbage words cannot overflow back under the cap.

Guess: no direct call of the title's comes near the caps. Its indirect records ask for 9,192 groups at most here, and a 3840 x 2160 compute pass of 8 x 8 groups is 129,600. If a run logs the line for a real call, raise the cap for that kind rather than removing it.

Tests (CPU only, the `Recording` backend: no GPU runs): `native::list::cap_tests`.

Not done here, still open in #20:

- **A translated loop with no iteration counter.** Every loop header gets one today (`LOOP_LIMIT`, 2^14 passes, `BAREMETAL_SHADER_LOOP_LIMIT`), so there is nothing to refuse yet.
- **The GPU tests in parallel.** `cargo test -p baremetal-gpu` with the default thread count hung a 16 GB M1 Pro's GPU in about a second (80 command queues), then the kernel panicked. Run them one at a time (`--test-threads=1`) on such a Mac until the tests share a device and queue or take a lock.

### The two wave votes used as branches on the default path (#2, 28 November)

The screen-lighting computes' two vote shapes (`s_bcnt1_i32_b64 sN, vcc` then `s_cbranch_scc0`; `s_and_b64 vcc, exec, sM` then `s_cbranch_vccz`) are refused on the fast path with "a cross-lane operation between host waves in divergent code". With the host's default forms (`BAREMETAL_PAIRED_WAVES` off), if-conversion above takes both. Value tests on Metal (`baremetal-gpu`, `split_wave_tests`, M5 Max), with the forms set explicitly so the environment cannot change them (`default_forms`):

* `the_vote_shapes_are_refused_on_the_fast_path_and_translated_by_default`: both shapes and the two variants below, in groups of 128 and 256 threads: refused with the forms off, translated with them on.
* Each shape in groups of two and four console waves, where the waves vote differently: a whole wave in the vote, one with lanes 0..35 (its halves count 32 and 4; both see 36), and waves with no lane, which skip.
* `the_vote_shapes_with_an_empty_lower_half_take_the_whole_waves_branch_on_the_default_path`: one wave's lanes all in its upper host half, voting 4 lanes, so its lower half alone counts 0. Inside the branch it reads lane 3 (lower half, EXEC off). A per-half vote would skip the read in the lower half. The upper half stores the whole wave's count plus lane 3's value.
* `the_vote_shapes_on_the_default_path_run_at_world_scale`: all four programs at 1 to 4,096 groups of 128 and 256 threads. Every count is right and finishes in about 8 ms a dispatch. The spinning barrier of #438 hung at 128 groups.

The paired-form tests of the same shapes are unchanged (they now share the bodies).

**Corpus** (a prologue run to the first world frame, 3,243 shaders, `--example sweep -j 4`, Series X).

| Forms | Translated | Refused | Timeouts |
|---|---|---|---|
| If-conversion, synchronized loops and communicating waves off | 3,072 | 165 | 6 |
| Default | 3,080 | 155 | 8 |
| Default, with the `ds_append` change | 3,081 | 155 | 7 |
| `BAREMETAL_PAIRED_WAVES=1` | 3,085 | 150 | 8 |

The timeouts are at 120 s. Two shaders (`216c04a7`, `eac03f28`) are a timeout in one sweep and a refusal in another: with `--timeout 900`, both refuse for a lane-mask join after about 108 s, so this is timing.

* With the forms off, 19 programs are refused with that message. By instruction count: 4 have 7,000 to 8,500, 6 have 2,600 to 3,700, 9 have under 900. Only those 4 are in the size range of the issue's 16 large programs (4,000 to 29,000 instructions), which came from other runs; this corpus does not hold all 16.
* With the forms on:
  * 8 translate (9 with the `ds_append` change, below): `00fc302d`, `08b62ac5`, `46130467`, `67a13ba4`, `ab95b63f`, `e265a835`, `e2a55bc9`, `facae4e1`. Two of the four largest are among them.
  * 4 reach "a title barrier not proved exactly once on every group path" (`607fa9c7`, `7675b795`, `898d9c1a`, `95d5d072`). These are cyclic title barriers, as in the round 3 report. The paired form refuses them too ("an s_barrier the console waves of a lockstep group may reach unevenly").
  * 5 move to refusals that belong to other open issues:
    * "a register joining a lane mask and data, read as data": `eee76bf6`, `22bac47e`;
    * descriptor fields read as numbers: `cea489b7`, `fa229615`, `7a9921fa`.

    The paired form translates all 5. Two of them are the other two of the four largest.
  * 2 kept the message, at a divergent `ds_append`: `3eb987c4`, `785aac59`. With the schedule taking it (below), `3eb987c4` translates, and `785aac59` is now tried by the schedule and refused there at 0x0 with "a register joining a lane mask and data, read as data". The paired form refuses it at the append.
* Default against paired (before the `ds_append` change): 5 more translated and no changed outputs. The paired form also translates `3eb987c4`.
* Neither switch makes a shader that translated with the forms off refuse or change its output.

**Why if-conversion was not tried.** `BAREMETAL_TRACE_CONSOLE_FLOW` now also says why (`predicate::ineligible`, `console if-conversion: not tried: <why>`). The reason is the first rule that fails: group size, a waterfall, the keep-lanes retry going first, an indirect branch, or the first instruction outside the proof and its offset.

**A divergent `ds_append` in the schedule.** Both programs above first go to the keep-lanes retry, which keeps the refusal. In the communicating schedule they stopped at a `ds_append` that some console waves skip. The schedule now takes `ds_append` and `ds_consume` (`predicate.rs`), also inside a loop (`785aac59` has its append in one, `3eb987c4` has no loop). The 64-lane form (`wide_append`) already takes a guard: the ballot counts only guarded lanes, the console wave's first guarded lane does the atomic once, and lanes outside it keep their register. It also meets both halves at exchanges, so it cannot run inside a guarded block (the generic LDS path there refused it as "a synchronized loop exchange inside an instruction guard"). It runs outside one, with the guard being wave reach and EXEC. Its order against the other LDS accesses is the LDS phase fences' (`lds_phase_barriers` fences before it as an atomic, and the next access fences itself). Its exchanges add barriers but never remove one.

* Values on Metal: `a_ds_append_some_console_waves_skip_counts_each_wave_once_on_the_default_path`. Append and consume, wave 0 skipping, wave 1 with lanes only in its upper half and later waves whole, in groups of 112 (a last wave of 48 lanes), 128, 256, 512 and 1,024 threads. Each wave gets one old value in all its lanes, and the waves' counts step the counter from its start without a gap, in whatever order they added. Lanes outside keep their value. It runs at 1 to 4,096 groups, about 5 ms a dispatch. Without the change the default path refuses it.
* In a loop: `a_ds_append_in_a_loop_of_different_trips_per_wave_counts_each_pass_once_on_the_default_path`. Each console wave loops as many times as its index (wave 0 not at all), by EXEC, and appends with its whole wave each pass. Each pass's old value marks one bit, `1 << (old / 64)`. In groups of 128, 256 and 384 threads, wave w holds w bits, no two waves share one, and together they are every pass. Lanes of one wave that loop different numbers of times are not tested. Limited to programs without a loop, the default path refuses it with this issue's message.
* Corpus: one more translated (`3eb987c4`), no regression and no changed output. `785aac59` has a new reason (above). Limited to programs without a loop, `785aac59` goes back to this issue's message, so its append is in a loop. `216c04a7` and `eac03f28` swap timeout and refusal again (timing, above). No shader in the corpus is refused with this issue's message on the default path now.

**In game** (three headless runs on `dev` code, Series X).

* The world loads at about 125 to 155 s. Enter is pressed every 3 s up to 300 s, or in the third run only up to 139 s.
* 5 of the 8 programs if-conversion translates bind at the first world frame in every run: `08b62ac5`, `46130467`, `ab95b63f`, `e2a55bc9`, `facae4e1`. The other 3 are not bound in these runs.
* `785aac59` is refused in game with this message. It is in the vote family: its refusal is at 0x288, and the `ds_append` that keeps it out of the fallback is at 0x8b4.
* There were no GPU errors.
* By that frame or a few after it, at least 32,768 pipelines had been put off in each run (the count is logged at powers of two) once its compile budget was spent (`pipe`, "pipelines put off for their translations"). Under `BAREMETAL_TRACE_TARGETS`, each of the bound programs has one "draws dropped" line across the frames that follow.
* The title stops presenting within about 20 frames of the first world frame in every run. That includes the run whose presses ended before the world loaded, so the presses are not the cause.
* A pass trace from the first world present (`BAREMETAL_TRACE_PASSES=<dir>,0,24`) recorded 26 submissions, all draws and clears, before presents stopped.

A fourth run with the `ds_append` change (Enter every 3 s up to 300 s, 360 s) bound the same 5 programs, refused `785aac59` for the lane-mask join rather than this message, refused nothing with this message, and had no GPU errors. `3eb987c4` is not used in that stretch of the game.

Not established: whether those programs run on any later dispatch, and whether the light targets become non-zero. That waits for a world that keeps presenting.

**After merging `dev` (28 November, the same 3,243 shaders, `--no-cache`).** `dev` 3,097 translated and 146 refused; this branch 3,098 and 145, with no timeouts in either. The only differences are `3eb987c4` (now translated) and `785aac59` (a new reason): no regression and no changed output. With the three forms off, the same 19 programs are refused with this issue's message. With the default forms:

* 12 translate: the 8 above, `3eb987c4`, and `cea489b7`, `fa229615`, `7a9921fa` (which `dev`'s descriptor work now takes).
* 3 are refused with "a register joining a lane mask and data, read as data": `22bac47e`, `eee76bf6`, `785aac59`. `eee76bf6` and `785aac59` are refused in game.
* 4 are refused with "a title barrier not proved exactly once on every group path": `607fa9c7`, `7675b795`, `898d9c1a`, `95d5d072`. `898d9c1a` is refused in game. The barrier-loop unrolling (`emit/unroll.rs`) takes none of them. In `607fa9c7` and `95d5d072`, the barrier loop's trip count is not a constant (or is over 8). `7675b795` and `898d9c1a` have no loop that ends in a back `s_cbranch_scc0`/`scc1`, which is the only loop the unrolling looks at.

No shader of this corpus is refused with this issue's message on the default path. The corpus does not hold all of the issue's 16 large programs, nor #1's four light-list programs (`0c028454`, `eae3498e`, `b8f3f797`, `191ecaed`). No open issue names either remaining message.

Two headless runs of the merged branch with the README's lit-world switches (`--console series-x`, 480 s and 600 s, `BAREMETAL_TRACE_PASSES`) never reached the world. Frames stalled behind Metal compiles after dev's prewarm (16,384 shaders before the title). After the second run, the machine's load average was 25 to 32 from other builds. Both the switches and the prewarm differ from the earlier runs, so the cause is not established. None of the 19 programs was registered, and neither run had a GPU error. The light-target check is still not done. A run on an idle machine (or windowed, as #1's check was) is the next step.

**VCC_HI of a 32-lane program, read before any write (29 November).** A 32-lane program's VCC is VCC_LO alone, and the console compiler allocates VCC_HI (s107) as one more general SGPR (spilled with `v_writelane_b32`, used as a scalar operand). The hardware does not initialize it at launch. `Lower::inputs` already read the general SGPRs above a compute program's initialized ones (s0 to s105) as zero when the paths only seem to reach a read before a write, but it kept s106 and s107 aside as VCC. So two lighting programs were refused as "a hardware SGPR input": `64cdd17cf0656202` reaches `s_bitcmp0_b32 vcc_hi, 8` from a path that skips the `s_buffer_load_dword vcc_hi`, and that path sets `s44 = 0` so that `s_and_b32 s44, s44, exec_lo; s_cbranch_scc0` always branches past the read. In `111db6cab0a908bf` the stale VCC_HI joins a written one through exec-masked if/else arms down to `s_nand_b32 s83, vcc_hi, exec_lo`. Now s107 of a 32-lane program reads zero like the other general SGPRs (not a guess: no correct program depends on a register the hardware leaves as the last wave left it). VCC_LO (a lane mask) and the VCC_HI of a 64-lane program are still refused. Sweep (`BAREMETAL_PAIRED_WAVES=1 BAREMETAL_STALE_JOINS=1`, against `d0619db5`): of the 333 lighting programs, 7 more translate (299 to 306), with no output changed and no regression. Of the 35 programs the lit world binds and refuses, both translate; nothing else comes up refused next. On `dev` (`BAREMETAL_CONSOLE_COMPUTE=1 BAREMETAL_PAIRED_WAVES=1`, no stale joins), the 333 lighting programs keep 147 translated: the 5 refused as "a hardware SGPR input" (`1d0e07258604cab6`, `3b49a7b89d9ee933`, `60c458117eb08b9f`, `b7b388ca6f225294`, `eb12fcb1ed428833`) are now refused next as "a descriptor read only as data", and the two programs above are refused earlier for their descriptors there; no output changed, no regression, and the 55 refused-world programs do not change. Test: `mask_tests::a_wave32_program_reads_vcc_hi_before_writing_it_as_zero`, which also checks that storing s107 read before any write lowers to the same DXIL as storing 0.

**Selects and carry-ins on constant lane sets (29 November).** Three of the world's refused compute programs were refused as "a carry-in from an untracked mask" (5fd877ee998f6c60, d1ebbffa7c533040) and "a lane-mask join of an untracked mask: data whose high dword is not known" (5f8b2e3b4d8e5faa) before the lane-mask swap fix (#157, "A swap of a lane mask and data by three `s_xor_b64`" below). With that fix all three translate, but not correctly. The first two rank equal keys inside the wave. For each candidate lane they do a `v_cmp_eq` of the keys, an `s_and_b32` with a constant (`-2`, ...) feeding a `v_cndmask_b32`, and a `v_add_co_ci_u32` whose carry-in is a constant SGPR or pair (`s_mov_b32 s10, -4`, `s_brev_b32`, `s_bfm_b32`: the lanes above it). There were two faults. First, the carry-in looked its mask up only among the masks made from EXEC and compares (`Structured::masks`), not among the constants (`Structured::other`) as `v_cndmask_b32` does. Second, such a mask is no branch guard, so console lanes came only on a second pass, once "a constant lane mask" reached an effect. In these programs the result reaches the store only through an else section's guarded write (`s_andn2_b32 exec_lo, -1, exec_lo; v_mov_b32 v14, 0`). `Lower::write_placed` keeps a value with no DXIL form as 0 for the lanes outside the guard, so nothing was refused and the lanes that ran the ranking stored with 0 instead of their rank. Now the carry-in also reads `other`, and a select or carry-in whose mask holds a constant or opaque atom asks for console lanes on the first pass (`selects_by_lane_set`, next to `reads_mask_as_data`). Sweeps (`BAREMETAL_PAIRED_WAVES=1 BAREMETAL_STALE_JOINS=1`): the 333 lighting containers are identical, with no output changed. Of the world's 55 dumped refused-world containers, 0 regressions and 2 outputs changed: 5fd877ee998f6c60 and d1ebbffa7c533040, now computed per console lane (with the carry-in change alone their output is the old one). Test: `gfx_refusal_tests::a_select_and_a_carry_in_on_constant_lane_sets_take_each_lanes_bit`. **Not fixed:** 5f8b2e3b4d8e5faa (64 lanes, paired waves) has the same silent 0 for another value. Inside a branch, `s_and_b64 s[12:13], s[12:13], exec` and then `s_cselect_b32` are "a cross-lane operation between host waves in divergent code"; the value they feed reaches an else section's guarded write and is kept as 0. Its output did not change and is not to be trusted. The general fault is that a guarded write keeps a missing value as 0, so a later read by those lanes is not refused. It is left in `write_placed`: making it refuse would also refuse programs whose kept lanes never read the value, and how many there are has not been measured.

**Two wave64 masks sharing a low dword (29 November).** `Structured::masks` and `Structured::other`, which the lowering reads at a select or carry-in, are keyed by the mask's low dword alone. In a 64-lane program two pairs can share it: `s_mov_b32 s11, ..` between two reads of `s[10:11]` gives a second mask with the same low dword and another high dword, and both uses took whichever mask was entered last, so lanes 32 to 63 of one of them were wrong without a refusal. Now a low dword whose pairs hold different masks is left out of both tables when `Structured` is built (`paired_masks` keeps the exact pairs), and its uses are refused as "an untracked mask". Sweeps (`BAREMETAL_CONSOLE_COMPUTE=1 BAREMETAL_PAIRED_WAVES=1`, against `30b3789f`, with the change above): the 333 lighting containers are identical (147 translated, no output changed); of the 55 refused-world containers, 0 regressions, 0 newly translated, and 2 outputs changed, 5fd877ee998f6c60 and d1ebbffa7c533040, both from the change above (they already translated on `dev`, with 0 for the ranking lanes). No container of either corpus that translates reads such a low dword, so the removal changes nothing there yet. Test: `gfx_refusal_tests::two_wave64_masks_sharing_a_low_dword_are_not_taken_for_each_other` (fails without the fix). It also caught a test program of ours: `split_wave_tests::a_wave64_prefix_sum_whose_rows_s_bitreplicate_and_s_bfm_select_runs` read lane 31 into `s9`, the high dword of the EXEC it had saved in `s[8:9]`, then restored EXEC from `s[8:9]`. The console then keeps lanes 32 to 63 only where the sum read (528) has a bit, but the lookup by low dword gave the saved mask and every lane stored. With the fix that restore is refused ("a lane mask read as data"); the test now reads into `s10`, with the same output as on `dev`, and checks that the `s9` form is refused.

**An opaque wave64 mask read with another high dword (#236).** The check above compares the masks of a low dword's pairs. An opaque mask (one the pass can't see into: loaded, or built from scalars) is an `Atom::Opaque` of its low dword alone, and it lowers with that low dword's own high dword (`structure::pair_high`: the next register of the instruction, input or phi that gives it; the `s_addc_u32`/`s_subb_u32` of a 64-bit add or sub; else the high dword every 2-dword operand reading it reads with it). So after `s_load_dwordx2 s[10:11]` and `s_mov_b32 s11, 0`, a select of `s[10:11]` gave console lanes 32 to 63 the loaded bits where the console gives 0. The same went for that pair as EXEC (`s_and_saveexec_b64`) or in a mask built from it, which the tables don't key. Now a wave64 pair whose high dword isn't the one `pair_high` finds (or for which it finds none) is an `Atom::Split`, which lowers as a refusal wherever the mask is used ("an opaque lane mask read with another high dword than its own"). `lower` calls the same `pair_high`, so the two can't drift apart. A low dword written alone (`s_bitset1_b32 s2` on a copied pair) and read with one high dword still lowers as before. Test: `mask_tests::an_opaque_mask_with_a_high_dword_written_apart_is_refused` (a select of a loaded pair, a select of a 64-bit add, EXEC from a loaded pair, a mask built from a loaded pair, a low dword written alone and read with two highs; all ten cases translate on `dev` and are refused here; the programs without the `s_mov_b32` still translate). Swept on the kept corpus (21,598 containers, against `dev` 61034a05): 0 regressions, 0 newly translated, 0 changed outputs, and 2 already refused programs (`0044833ae66f6413`, `3086c38965b5005e`) now give this reason instead of "a lane mask read as data". So two programs of the title read such a pair; both were refused before.

## Per-lane reads of the resource heap's own bytes

Some world compute programs size a heap-indexed buffer by reading its descriptor as memory: `v_lshlrev_b32 v, 5, index`, `v_add_nc_u32 v, s<heap>, v` with the address high 0, then `global_load_dword ..., off offset:8` (the record count, dword 2), masked and tested before a waterfall loop loads the same entry as a descriptor. Resource tracking gives the load the `ResourceHeap` parameter as its address, so lowering took it for a root view and refused it as "a root UAV or typed root view". Lowering now reads such a load from the view addresses (`t1`, 32 bytes a heap index, the heap's own layout, so the same byte offset) when its offset is proved to be whole descriptors (`Lower::low_zeros`: constant shifts, masks, products, sums) and it reads only dwords 0, 2 or 3, as a scalar load of fewer than eight dwords already does (`Lower::heap_words_held`). Dword 1 (a texture's width bits in the table, #407), dwords 4-7, other offsets and stores to the heap stay refused. The dwords are checked byte by byte modulo 2^32, as the address adds, so a read that crosses 2^32 (a negative instruction offset, `offset:-4` for dwords 7 and 0) is checked as well; a constant address before the heap is refused ("a per-lane read before the resource heap"). `low_zeros` only trusts a definition that writes every lane the load runs in (`Lower::lanes_of`, the structure's guards, or EXEC in the console-flow form): a shift under a narrower EXEC leaves the other lanes their old value, so a load after EXEC is restored is refused as not in whole descriptors. The same holds for the address registers themselves (`Lower::lanes_written`): the `v_add_nc_u32` adding the heap base, the `v_mov_b32` copies resource tracking follows (`Tracer::vorigin`, `Tracer::vadd`) down to the dynamic term, and the address high in the VGPR-pair form must each write every lane the load runs in, through VALU source operands and phi arguments, 8 definitions deep. Otherwise the lanes a narrower EXEC skipped keep an older address that the traced offset does not give, and the load is refused ("an address written in fewer lanes than the load"). A `global_load_dword*` at an offset that is not a multiple of 4 (`offset:10`) is refused as well: the view addresses' `rawBufferLoad` reads 4-byte-aligned dwords, so it would read the dword at 8. Byte and short loads already pick their bytes out of the aligned dword. Swept with `BAREMETAL_PAIRED_WAVES=1 BAREMETAL_STALE_JOINS=1`, it translates 4 of a 333-program corpus of world compute programs and 2 of the refused world programs (2bffc47bf9036ce6, 121f3539604bca56), every one refused this way before, with no regression and no other output changed. On `dev` at `f6d9cf21` with the two review fixes (`BAREMETAL_CONSOLE_COMPUTE=1 BAREMETAL_PAIRED_WAVES=1`), the same 4 lighting programs translate (147 to 151 of 333: `121f3539604bca56`, `2bffc47bf9036ce6`, `4af599f17ac7104a`, `654b8fae9cc91a9f`) and 2 of the 55 refused-world programs (23 to 25), with no regression and no output changed. In each, the shift, the base addition and the address high sit under the load's own EXEC. Tests: `gfx_refusal_tests::a_per_lane_read_of_the_resource_heaps_bytes_takes_the_view_addresses` (an address register, a copy of it or its high half written under a narrower EXEC, and `offset:10`).

## Joins of data with a stale descriptor dword (`BAREMETAL_STALE_JOINS=1`, an experiment)

**What is refused.** The world's tiled lighting is one command (an indirect dispatch that names many pipelines) with 108 compute programs of 91 to 172 KB, all writing the same two 427x240 targets. With console compute descriptions answered (#1), 10 of them ran and 98 were refused (28 November, `dev` 61a3004b, series-s): 32 as "a buffer's dword 3 (format and type)", 28 "a descriptor read only as data", 21 "a constant buffer's descriptor read as data", 9 "an image dimension (cube or MSAA)", 8 "a lane mask read as data". Traced one shader at a time, the five messages are one shape. These programs run out of SGPRs, so the console compiler (a) reuses a register for a descriptor dword on one path and for data or a lane mask on another, and (b) spills SGPRs, descriptor dwords among them, to the lanes of one VGPR and reuses those lanes the same way. The paths join, and the join is read: by a compare that feeds a branch, by an AND into EXEC, by a reload of the lane. A descriptor's address, format or metadata dword has no host value, so the join has none either and the program is refused at that read. `Lower::dead_on_edge` proves such an edge dead when a constant flag guards the read; here the guard is the same run-time condition tested twice (`if (c) { x = load } ... if (c) use(x)`), which no constant shows.

**The switch.** `BAREMETAL_STALE_JOINS=1` (off by default; a translation switch, so it is part of the shader cache key) takes such a join as two variables sharing a register: the edge that brings the descriptor dword brings nothing the join's readers look at, and it brings 0. It applies in four places of `emit/lower.rs`, each only for a value missing with a descriptor reason (`no_host_value`): a data join (`fill_phis`), a join of mask numbers (`fill_number`), a lockstep mask join (the lane's bit is clear along that edge), and a spill lane a path filled with such a dword (`spill_slot`, decided at the lane's join by `Lower::stale_spills`). In each, some path into the join must bring a value (data, a mask or a number) from outside the joins' cycle (`Lower::join_brings`): the join is followed back through phis, copies (`Lower::copy_of`) and lane writes of other lanes, and only a value at the end of that walk counts, not another phi of the same loop nest nor a register nothing set (`Lower::undefined`, a lane the program found as it was). For a spill lane (`Lower::spill_brings`) the walk follows the lane, so a write of another lane passes it on and only a constant, data or a lane mask written to that lane counts; in a data join a lane write with a DXIL form passes its register on as well, the lane being the spill arm's to judge. Otherwise there are not two variables: two spills of dwords of two descriptors into one lane, a lane that carries one such dword around a loop or two nested loops, or such a dword joined with the lane as the program found it, and the join stays refused (`gfx_refusal_tests::a_spill_join_of_two_stale_descriptor_dwords_stays_refused_with_stale_joins`, `gfx_refusal_tests::a_stale_descriptor_dword_round_nested_loops_or_with_an_undefined_lane_stays_refused`). An SGPR a lane write reads that is not made yet when the spill join is filled (written round a back edge) counts as a value there; where that SGPR's own joins bring only such dwords, their filling refuses the program (the same test, its third case, review of #213). The first version of the switch checked this in `fill_phis` alone; the second, an edge other than the join itself, so the inner and outer phis of nested loops each took the other's edge for a value. `no_host_value` names the refusals of a descriptor dword read as data (a descriptor read only as data, its address or format, a constant buffer's descriptor, a scalar-loaded buffer, an MSAA image dimension). A descriptor resource tracking could not follow ("a descriptor chosen by control flow", "a descriptor load", "a descriptor outside the heaps", a cube image instruction) is not such a dword.

**This is a guess**, about the code the console compiler emits, not about the console: nothing proves the reader is under the condition that guarded the write. Where it is wrong the program computes with 0 where the console would compute with a descriptor's address or format bits, instead of being refused. That is why it is a switch and off by default. What speaks for it: a program that meant to read a descriptor field as a number reads it straight from the load (`Lower::descriptor_data` serves the size fields, and refuses the others there, by name), not through a join with unrelated data.

**Measured.** Of the 98 refused programs, 60 translate with the switch (sweep of the 98 containers with the host's options and `BAREMETAL_PAIRED_WAVES=1`); none without it. The 38 left are 31 "a lane mask read as data" (most of them a joined mask swapped with another register by three XORs and joined again as a number: `mask_number` applies the XOR to its operands' numbers, and the other register holds what has none) and 7 branch conditions that read such a dword through a longer chain. In the game (windowed, 195 s, lit-world switches + `BAREMETAL_CONSOLE_COMPUTE=1 BAREMETAL_PAIRED_WAVES=1`), with the switch and a local change for those swapped masks that is not in the tree yet (82 of the 98 translate with both), a run binds about 41 refused compute programs against about 235 without, with no GPU error. Test: `gfx_refusal_tests::a_join_of_data_with_a_stale_descriptor_dword_translates_with_stale_joins` (refused by default naming the dword, translated with the switch; the test helpers do not run the program, so the 0 the stale edge brings is not checked). Since `dev` gives a buffer's dword 3 read as data the host's nominal word, the test's dword is dword 7 of an eight-dword load of a buffer's descriptor ("a dword outside the descriptor").

**Measured again on `dev` 3aa20288 (29 November, with the check that another edge brings a value).** Sweeps with `BAREMETAL_CONSOLE_COMPUTE=1 BAREMETAL_PAIRED_WAVES=1`, with and without the switch, of two corpora: `black-screen/gh12` (333 shaders, all compute) and `perf/refused-world` (55: 47 compute, 4 mesh, 4 pixel).

| Corpus | `dev` | switch off | `BAREMETAL_STALE_JOINS=1` | the first version, switch on |
|---|---|---|---|---|
| gh12 | 151 translated, 182 refused | the same, every fingerprint the same | 310 translated, 23 refused | 321 translated, 12 refused |
| refused-world | 25 translated, 30 refused | the same, every fingerprint the same | 44 translated, 11 refused | 46 translated, 9 refused |

With the switch, no shader that translates on `dev` is refused. In gh12, 159 more translate. 2 move from "a constant buffer's descriptor read as data" to "a lane mask read as data" (`30d555b6`, `cb9a5be2`, in both corpora), and `c9fa5492` from "a scalar-loaded buffer of unknown kind read as data" to "a constant buffer's descriptor read as data". In refused-world, 19 more translate, with the same 2 moved.

The first version translated 11 more of gh12 (2 of them in refused-world). The check refuses all 11, every time in the spill arm (traced with a local build, not in the tree). In 8 (`5ae3f4b6`, `610a281f`, `988db86c`, `acdc4c1b`, `c9fa5492`, `e0a417a4`, `eb022d1c`, `fbf14007`), both edges of a lane's join bring a descriptor dword with no host value. In 3 (`427988ef`, `7a6e36ee`, `8d077e5f`), the lane's join is a loop header whose back edge brings the join itself. The first version gave each of them 0. Apart from those 11, both corpora give the same outcome, refusal and output fingerprint as with the first version. That includes the 18 outputs below. So narrowing `no_host_value` changes nothing visible here. It was not measured on its own.

**Measured again on `dev` 9f3aa36f (29 November, with the cycle check).** Same sweeps and switches. Switch off, both corpora are byte for byte `dev`'s (name, outcome and fingerprint). With the switch, gh12 gives 308 translated and 25 refused, refused-world 44 and 11; the previous version (an edge other than the join itself), on the same `dev`, gave 310 and 23, 44 and 11. No shader that translates on `dev` is refused. The 2 the check refuses (`97cd114a`, `a1aac059`, "a constant buffer's descriptor read as data") are refused in the spill arm, at lane 3 of a VGPR whose joins only pass descriptor dwords round a cycle of phis (traced with a local build, not in the tree; still refused with the undefined-register rule turned off). In 2 more that stay refused (`acdc4c1b`, `c9fa5492`) the refusal moves a few instructions. Outputs: 54 shaders of gh12 that translate with both versions translate to another output, and so do 10 of refused-world. All come from the data join in `fill_phis` (with its previous check and the other three arms as they are, the 54 give the previous version's outputs): the join's other edge was a phi of the same cycle, so it now goes to `dev`'s retry instead of taking that edge. 14 of the 17 gh12 outputs the switch changed (and `91c3a450` in refused-world) are now `dev`'s again; 3 still differ from `dev` (`15e5a72f`, `216c04a7`, `e966d4fd`). The other 40 (9 in refused-world) translate on this branch only.

**Outputs the switch changes.** 17 shaders of gh12 and 1 of refused-world (`91c3a450`, also in gh12) translate with and without the switch, to different outputs. Turning the four places on one at a time (a local build, not in the tree) gives each of the 18 its switch-off output with the other three, and its switch-on output with the data join in `fill_phis` alone. Without the switch, that join goes to a retry, which leaves it with no value; the second pass translates without a value there (nothing it lowers reads one, or a reader takes one of `dev`'s guesses, such as a kept value's 0; which, per shader, was not traced). With the switch, the join gets the other edge's data instead. The two outputs were not compared instruction by instruction, so they are not shown to compute the same. One more reason the switch stays off by default.

**Data swapped through a lane mask's register, in lockstep (29 November).** Three lighting programs (`3ef6b26d16dbda70`, `47782258ed06caf5`, `ed243aef3f382fa4`) stayed refused as "a descriptor read only as data". Traced in `ed243aef3f382fa4`: short of SGPRs, the console compiler moves values round by chains of swaps of three `s_xor_b32` (`s_xor_b64` for pairs), and a constant-buffer float reaches its reader (a `v_mul_f32` after a join) through the registers of two lane masks, beside a sampler's dwords moved the same way. A swap's last XOR gives back exactly what was swapped out (`copy_key`; `(a ^ b) ^ a = b`), but `Lanes::sop` takes any XOR with a mask for a mask, so the float came back a lane mask whose number the lowering worked out through the XORs, a sampler dword among them, and the join reading it had no value. In lockstep (`structure::lockstep`) the last XOR of a swap is now a mask only if what it gives back is one (`Lanes::swap_copy`: `Lanes::mask` takes it first, `Lanes::step` does not record such a copy of data). Not a guess. The per-lane form keeps counting such copies masks, on purpose: there a join of SGPR data takes each lane's own edge, not the one the wave ran last, and that count is what keeps a join of two different swapped values off the fast path (`a_join_of_copies_of_two_values_is_refused_on_the_fast_path_and_runs_in_lockstep`; on Metal `a_register_two_ways_leave_differently_holds_what_the_wave_ran_last_in_a_32_lane_lockstep`, which the change applied to both forms would break). A plain `s_mov_b32` in that place is not refused on the fast path: its standing premise, not changed here.

*A copy of a loop's join.* The copy takes its source's judgement, and `join` judges a join from its forward edges alone: a register that is data before a loop (`s_mov_b32 s10, 0`) and a mask round the back edge is taken for data at the loop header, so its copy would be too. Guarded: once a pass has seen a back edge bring a mask to a join it took for data (`Lanes::new_loop_masks`), the structure is run again with those joins in `Lanes::loop_masks`, and a swap copy whose source is judged through one of them (`Lanes::loop_judged`: phis' arguments, spill restores, the operands of lane-width scalar operations; past 64 values, taken as so) is left to `sop`, a mask as before. Measured, the guard costs nothing: every program the change lets through still translates. It is conservative, not a fix of a wrong value found: in the one shape tried, lockstep gives such a join the number its edge brought, so the value is the same either way (`a_swap_copy_of_a_loop_join_is_the_mask_the_back_edge_brings_in_paired_lockstep` passes without the guard).

*A copy of a mask whose operands are data.* Short of a fix, the change refused `c2d8053b05ea9ff9` (`gh12`, bound in the lit world: a first bind near frame 2,000 in three runs of 29 November) as "a descriptor read only as data" at 0x16b10, which the first sweeps below reported as a stand-in made right. Traced again, that was wrong: the join refused there is `s105`, and on the edge from 0x16a08 it brings a `v_cmp_nlt_f32` result, moved by a pair swap (`s_xor_b64`) and five swaps of three `s_xor_b32` through registers holding a descriptor's dwords (reloaded from `v125` lanes 11 to 14, with no host value) and other data. The copy at 0x16b0c has exactly the compare's lane mask before and after the change (the same `Bools` node), and before it the copy was `active` (within EXEC, which is the compare's EXEC there), so its number was a ballot of the compare: the console's number, not a stand-in. The change made the swaps' other copies data, as they are, so no operand of that last XOR was a mask `Lanes::step` had recorded, and `step` skipped it; `Lanes::mask` still took it for the compare's mask, but not `active`, so the lowering worked its number out through the XORs (`mask_number`), which reach the descriptor dword (`(d ^ m) ^ d`) and stop. Now in lockstep `step` marks such a copy `active` when its source's mask is within EXEC there, as it marks a mask `sop` gives (`structure::tests::a_swap_copy_of_a_mask_through_data_is_that_mask_in_lockstep` fails without it). Recording the copy in `masks` from `step` as well was tried: it refuses two programs that translate on #213 (`2a87fe37ec7fc5ff`, and `489b148fc3def752` with stale joins) as "a lane mask read as data", so `step` only marks it, and `mask` keeps recording it when asked.

*Sweeps*, against `olima34/stale-joins-2` (#213, at `e68ecdb4`), the 333 lighting programs (`gh12`) and the 55 of `refused-world`. With `BAREMETAL_CONSOLE_COMPUTE=1 BAREMETAL_PAIRED_WAVES=1 BAREMETAL_STALE_JOINS=1`: 308 to 315 and 44 to 51 translated (7 new in each: the three, four refused for a constant buffer's descriptor), 0 regressions; 267 and 27 outputs change. With `BAREMETAL_CONSOLE_COMPUTE=1 BAREMETAL_PAIRED_WAVES=1` alone: 151 to 154 and 25 to 28 (in each, `247d803c68248403` and `56b2c3345240a988`, refused for a constant buffer's descriptor, and `6df5d7df5e67a8ba`), 0 regressions; 113 and 8 outputs change; 5 and 4 programs move from "a constant buffer's descriptor read as data" to "a descriptor read only as data" (refused a step later). Against the change without the `active` mark (both on #213 before `c9d8d87e`), that mark translates `c2d8053b05ea9ff9` and `6df5d7df5e67a8ba` by default and changes 45 and 9 outputs (135 and 34 with stale joins), with no regression: there a mask copy's number is a ballot at the copy instead of XORs that cancel, the same value where both are worked out; the outputs were not compared instruction by instruction.

*What changes in the outputs.* The suspicion that skipping `sop`'s side effects (atoms and cached masks it makes for the copy's operands), not the copy's meaning, changes the fingerprints was tested with a variant that still calls `sop` and drops its result: of the 280 that changed on #213 before `c9d8d87e`, 188 give the variant's output exactly, 91 a third one, and 1 (`f263c7d7700a01ea`) the old one; so 279 change through the copy's meaning, 91 of them with fingerprints that also move with the side effects, and one only through the side effects. Twelve were diffed instruction by instruction (the lowering's own module, value and block numbers dropped): `f263c7d7700a01ea` gains a redundant `(v ^ c) ^ c`, the same value; in the eleven others XOR chains that cancel (`(a ^ b) ^ b`) go, with what fed only them: phis of a 0 stand-in (four programs), a descriptor's dimension read through `getDimensions` (`af738bb8770f646e`, the "descriptor dword among them" above), and in two programs chains of a few hundred `select`s of 0 stand-ins; five gain one `waveActiveBallot`, a mask's number read from its lane bits where the XORs worked it out. The cancelling chains computed the same value; whether the removed `select` chains did is not established (settled below for the default switches). Tests: `gfx_refusal_tests::data_swapped_through_a_mask_register_comes_back_as_data` (refused without the change, naming the load's dword 7, and refused without the 32-lane host option, so lockstep is what translates it), `gfx_refusal_tests::data_swapped_through_mask_registers_holds_the_data_in_paired_lockstep` (the test executor runs it: each lane stores the data, 1005 and 1069 by console wave; refused without the change), `structure::tests::a_swap_copy_of_a_loop_join_stays_a_mask_in_lockstep` (fails without the guard).

*The 113 outputs the default switches change in `gh12`, classified* (29 November, against #213 at `e68ecdb4`; 76 of them have a first bind in the lit world in nine run logs). Each program's lowering was dumped in both trees (a local text printer of the module as `Module::write_with_plan` writes it, so only what is emitted) and compared by what it computes where it has effects: every value hashed from its operation and its operands' hashes, XOR chains flattened to a set of terms in which equal terms cancel, `select c, x, x` and a phi of one value taken for that value, phis refined round by round until stable; then stores, other void calls, atomics and branch conditions compared, block by block. **100 of the 113 (64 of the 76 bound) compute the same values at every effect and branch**: what changes is only code whose value cancels or feeds nothing, mostly XOR chains `(a ^ b) ^ b` with the phis, `extract`s and `getDimensions` reads that fed only them, chains of `select`s of 0 stand-ins (`14523e6c5e9c296e`: 149), and ballots whose result is not read. Eighteen bound ones were also diffed instruction by instruction (counts of what goes and comes), three of them read hunk by hunk. **13 differ at effects** (12 bound), and were traced in the GFX10 code at the blocks where the two lowerings part:
- *A stand-in replaced by the value the register holds* (more correct): `9ac5c549348bd20c` (bound). The uniform branch at 0x1c6c0 tests `s24`, which is `s64`, which on the edge from 0x1a7ac is `s13`; `s13` was written by the middle XOR of a swap at 0x17c7c and holds a reloaded SCC flag (data). The old lowering took that copy for a mask and gave the join 0 on that edge, the new one the flag. Also `c3a1bbd2e69f34e8` (two joins at 0x140c8 and 0x14368 get a swap block's value where all edges were 0) and `a13a2417f299bb5d` (a 0 edge at 0x97cc goes).
- *A different value only where the console masks it out*: `3a59c2ede3cc41ff` (not bound): on the edge from 0x15438, `s79` (a copy of `s44`, which holds an SCC flag after the swaps at 0x12e2c) was the flag's lane bits and is now 0; the only read of that `s79` is `s_and_b32 s79, s79, exec_lo` at 0x16188, reached from the `s_cbranch_execz` at 0x16068 with EXEC 0, so it is 0 on the console either way. `c2d8053b05ea9ff9` (0xbf48) and `91c3a450b2bf40e2` (0x1b1a0) change the same way: a register's value on an `s_cbranch_execz` edge into a join that starts with `s_and_b32 sX, sX, exec_lo`.
- *Not traced to a register*: in `1855d65ba40fa7dc`, `298d1554f2d4bf85`, `298437e4b4d2c42b`, `424cd8ae96f3d6e5`, `a2fa801e59965f31`, `a1763a5b36a708fe` and `c35588098871ee59` the first differences are phis at joins of `s_cbranch_execz` edges (0x6898, 0x66b8, 0x69f4, 0x84fc, 0x9880, 0x98c0, 0x191d8, 0x14370 ...). The hashing does not settle in some of them, so part of their count may come from the method and not from the lowering.
No changed output was found to give a value the console would not, but seven were not traced.

*Narrowed (30 November, after review).* Since a wrong accept is worse than a refusal, the swap judgement is now a last try: `emit_kept` runs everything else first (`emit_plain`: the fast path, the plain `structure::lockstep`, the per-lane scalar-join fallback, the unroller and #273's loop rule, all with `swaps` off), and `structure::lockstep_swaps` (the only form where `Lanes::swap_copy` and the loop guard act) only when all of them refuse. A program it refuses too keeps the earlier reason. Everything that translated without it keeps its output byte for byte, the three stand-ins above made right included (they keep their 0 again). Against `dev` at `1bdb9cf2` (with #213 and #322), default switches: `gh12` 151 to 154, `refused-world` 25 to 28, `corpus-world` 20,693 to 20,699 translated, 0 outputs changed, 0 regressions, no refusal reason changed. With `BAREMETAL_STALE_JOINS=1` (and `CONSOLE_COMPUTE=1 PAIRED_WAVES=1`): 308 to 315, 44 to 51, 21,114 to 21,124, again 0 changed and 0 regressions. `structure::tests::a_swap_copy_of_a_mask_through_data_is_that_mask_in_lockstep` also checks that the plain form keeps the old judgement. The cost: a program every other way refuses is structured once more.

**Cost.** The programs it lets through are the largest the title has: each is about 1 MB of DXIL, 3 s in the Metal Shader Converter and 5 to 17 s in Metal's pipeline compiler (M5 Pro), about 300 of them in a world's first frames, so the first runs after turning it on spend their frames compiling.

## Demanded lanes of a stale descriptor dword, and the wave's facts in lockstep (#11)

**What is refused.** After #377, 62 compute programs this Mac's world runs bind (of 89 seen refused since 29 November) stay refused as "a descriptor read only as data". In each, a join brings a descriptor dword with no host value along one edge (a sampler or buffer dword left in a register the console compiler reuses on the other path), and the refusing pass is always lockstep: the fast path refuses first for other reasons, and in lockstep every lane follows the wave's edge, so the per-lane proofs of #377 say nothing.

**The proof.** `Lower::dead_on_edge_with` with `bits` follows the dword forward from the edge: through copies, swaps of three XORs, spills to VGPR lanes and their restores, and lane-mask work, keeping for each register (and spill slot) the lanes its stale bits can be in, as facts on lane masks. A bitwise operation with a mask narrows those lanes; EXEC written from it is clean when no lane is left, and so is a `v_cndmask_b32` reading it as its mask when no lane with a stale bit runs it. In lockstep the facts come from the wave (`Lower::wave_edge`): `lockstep::branches` makes every branch on a mask a test of the whole mask for 0, so along the edge where it is 0 no lane's bit is set. That holds in every lane, so it is pushed into every stale register's facts at the start and on every forward edge the walk takes (`Bits::wave`). A whole-dword read (a scalar operation, a descriptor not traced) in lockstep sees every lane's bits: it is dead only when its facts are all the wave's and no lane runs it. Facts are met per block and register set, so the walk keeps one state per place. Three more things make it go far enough:

- a descriptor operand (image, buffer or `s_buffer_load` resource, sampler) whose site resource tracking traced to loads is no read: the lowering takes the descriptor from those loads, and the register holds their dwords on every path. In `1ba55c88bcc0e76f` the "stale" sampler at 0x5f98 is the same sampler on both edges (the other one restores it from `v142` lanes 11 to 14 through swaps), sampled at 0x6b78;
- a branch on an SCC the path's values fix (`s_and_b32 sX, <0 on this edge>, exec_lo; s_cbranch_scc0`, the console compiler's flag for an if it may skip) goes one way only. In `4713685d1d2a9251` the edge from 0x25c4 sets `vcc_lo` to 0 and 0x25cc/0x25d0 jump past the `v_cmp_neq_f32 vcc_lo, s99, 1.0` at 0x2930 that reads the dword: not a data read after all;
- the guard of a vector instruction under an EXEC the walk found free of stale bits does not count as touching the dword, even when the structure's condition for that EXEC names the join it was cleared from.

The walk is asked at the four joins that refuse such a dword: a data join (`fill_phis`), a lockstep mask join (the lane's bit), a join of mask numbers (`fill_number`) and a spill lane's join (`Lower::dead_slot_on_edge`, the walk started from the slot). Each takes 0 (or a clear bit) there when it holds.

**Only as a last try.** All of it is on only in a second translation of a program every other way refused for such a dword (`lower::DEAD_LANES`, set by `emit_retried`); what translated before keeps its output byte for byte. The first sweep with it always on changed 19 outputs (joins that had translated through a retry took 0 instead): that is why.

**Not a guess.** Every step is a fact about the code: which lanes run, which bits an AND keeps, which edge a constant SCC takes, which loads a traced descriptor comes from.

**Results.** Against `dev` 640362c2 on `corpus-world` (21,600): 24 more compute programs translate (21,292 to 21,316 by default, the same with `BAREMETAL_CONSOLE_COMPUTE=1 BAREMETAL_PAIRED_WAVES=1`), all of them refused before as "a descriptor read only as data" (207 to 183); 0 outputs changed, 0 regressions, no other refusal reason. The retry translates a refused program a second time: the default sweep took 1,154 s instead of 857. Of the 62: 14 translate. What stops the rest (the walk's first blocker per join): EXEC written from a stale mask whose facts were lost at a loop's back edge or where two paths' facts met (most), branches on an EXEC built from a mask join whose data join the walk could not clear, VGPR joins of whole spill registers (`v125`, `v142`: the walk starts from SGPRs and slots, not from a VGPR join), and arithmetic reads (`v_fma_f32` and the like) far from the join, after back edges, which look like lost precision rather than real reads. None of the 62 was shown to read the dword as data on the stale path. Tests: `lower::tests::a_stale_dword_anded_with_the_skipped_ifs_mask_into_exec_lowers_in_lockstep`, `lower::tests::a_stale_dword_behind_an_and_with_a_zero_flag_lowers_in_lockstep` (each with a negative that stays refused, and refused without `DEAD_LANES`).

## Sweeping a shader corpus

A translator change can be checked against every shader a title registers without running the title again: dump the containers once, translate them all with the tree before the change and with the tree after it, and compare what came out. Counts alone hide a wrong accept (a shader that still translates, to something else), so a sweep keeps a fingerprint of each translation's output beside its outcome.

**The corpus is game data.** The dumped containers are the title's shaders: the folder lives outside the repo and is never committed, attached to an issue or pull request, or sent to any service. Sweep files and `--show` output describe those shaders and stay outside the repo too. What goes in an issue or pull request is counts, shader hashes and refusal messages.

1. **Dump your own corpus** (needs the game; once per title build). Run with `BAREMETAL_DUMP_ALL_SHADERS=1 BAREMETAL_DUMP_REFUSED=<folder>`, the folder made beforehand: each shader the host translates is written there as `<stage>_<hash>.bin` (`Shader::native`, `baremetal-gpu`'s `pipeline.rs`). The prewarm threads translate every shader as the title creates it, so a run leaves all the shaders registered up to where it got, bound or not.
2. **Sweep each build**, in that build's tree (a `git worktree` for the base and one for the change):

   ```bash
   cargo run --release -p baremetal-shader --example sweep -- <folder> -j 4 > <outside the repo>/base.tsv
   ```

   The example (`crates/baremetal-shader/examples/sweep.rs`) is built with the translator of the tree it sits in and translates each container with the native host's options (`native::shaders::options`: `wave32_host`, `zero_copy_memory`). It prints one line a shader, sorted by name: `<file> \t ok|refused|panic|timeout|missing \t <fingerprint or reason> \t <ms>`, and the counts on stderr. `--list FILE` sweeps only the files named in `FILE`, one a line (the shaders of one refusal take seconds; `compare.sh --names` makes such a list). `--timeout SECONDS` (default 120) is how long one shader may take: past it its line says `timeout` and the sweep goes on without it. `--show` prints the host-side description (the `HostShader` but its DXIL) in place of the fingerprint.

   **What makes a sweep fast.** Most of a sweep's time is a few shaders, but none is near the timeout: on the 4,921 of one corpus (dev a3a53ad6), the slowest 500 take 91 % of the CPU time and the slowest one 9 s, and at `-j 8` a sweep already keeps its threads busy (132 s of wall time for 1,047 s of CPU). What saves time is not translating what was translated before, and three things do that without changing a line of the output:
   - *A cache of results*, outside the repo in `~/.cache/baremetal-sweep-cache` (`--cache DIR` for another folder, `--no-cache` for none). A result is kept under its container's content hash in a file named after a key: the translator's `SOURCE_HASH` (its sources, the dependencies in the lock file and the compiler), this example's own source (the fingerprint and the line), the options and loop limit, and every `BAREMETAL_*` variable set. So the base side of a comparison is translated once per base commit and served from the cache to every later change on that commit, a sweep run again on an unchanged tree translates nothing, and a corpus swept after another translates only the containers the first did not have (the three local corpora hold 30,650 files and 25,341 distinct containers). Timeouts and missing files are swept again every time; `--show` neither reads nor writes the cache. A cache hit replays the time the result took when it was made. Only the 32 result files written last are kept; `rm -rf ~/.cache/baremetal-sweep-cache` empties it.
   - *Each distinct container once*: files of one content in a folder are translated once and each gets its own line.
   - *The slowest first*: the cache's `times.tsv` keeps the last time each container took (under any key), and a sweep starts with the containers never timed, then the slowest, so the end is not one long shader on one core.

   The second stderr line says how many containers were distinct, how many came from the cache and how many were translated. For a quick signal while iterating, `--sample N` sweeps a fixed one in N of the folder's files (chosen by name, the same in every tree), alone or added to `--list` (for example the names `compare.sh --names` gives for the refusal being worked on); sweep both trees with the same flags. The full sweep stays the rule before a change is merged.
3. **Compare.** `tools/corpus/compare.sh base.tsv` tallies one sweep: outcomes per stage, and the refusal reasons by count (code offsets and the numbers of a range taken out, so one reason is one line). `tools/corpus/compare.sh base.tsv new.tsv` says what changed, in four groups: **newly translated**; **REGRESSIONS** (translated before; refused, panicking or timing out now); **output changed** (translated before and after, with another fingerprint); **other reason now**. `--world FILE` takes the names of the shaders a reference run bound (`<stage>_<hash>.bin`, one a line) and adds how many of each count are among them: a change that helps those shows in the game at once. `--names TEXT` lists the files whose reason contains `TEXT`, `--show N` sets how many names a group lists, and `--self-test` runs the script on made-up sweeps (CI runs it).

Reading a comparison: no regression is the bar, and every "output changed" shader needs an explanation. It is either the point of the change or a side effect to understand before the change is kept.

The fingerprint is a hash (std's `DefaultHasher`) of the DXIL and of the `Debug` text of the rest of the `HostShader`. Two sweeps of one build are identical but for the times. Fingerprints compare only between builds of one toolchain with the same `HostShader` fields: a change that adds a field changes every fingerprint, and the comparison then reports every translated shader as "output changed". Give each tree its own target directory (cargo's default does that; one `CARGO_TARGET_DIR` for both does not): cargo decides what to rebuild from file times, and with one directory for two trees the second sweep can run the first tree's translator without saying so.

Not swept: the host's other translations of a container (`thread_counts` dispatches, rectangle lists, vertex shaders widened with `extra_params`), and everything after translation (the Metal Shader Converter and pipeline creation; `baremetal-metal --corpus` in docs/metal-backend.md covers those for a shader cache).

#### `BAREMETAL_CONSOLE_COMPUTE=1`: console compute pipelines with stream graphics (#54, #1)

`BAREMETAL_CONSOLE_PIPELINES=0` (the lit-world switches) also makes device method 0x218, a
compute pipeline from a console description, answer `E_NOTIMPL`. The title then takes a lighting
path without screen-probe tracing: `2dc364df` and `34fb51b8` run, and the six screen-probe tracers
(`418d9eee`, `57360fb0`, `67f67eda`, `4ed2a910`, `52a7a2d2`, `2b93182d`) and the tiled lighting
(one indirect dispatch naming 108 programs) are never bound (Olima34, issue #1, 28 November).
`BAREMETAL_CONSOLE_COMPUTE=1` answers 0x218 anyway (`pipeline::console_compute`), while graphics
pipelines stay on stream pipelines (0x2b0). A compute description carries all its pieces, so
nothing is guessed. Off by default: in that mode about 100 of the tiled-lighting programs are
still refused (the translator's spilled-descriptor joins), and the first world frames are slow on
a cold cache.

## Cube, cube-array, 3D and 1D texture views, UAV mip words and heap samplers (#16)

* **View dimensions (`ViewDim`).** `native::descriptors::decode` routes `TEXTURE_1D`..`TEXTURE_CUBE_ARRAY` (`2..=10` for SRVs, `2..=8` for UAVs) through `texture_view` with explicit `ViewDim` (`D2`, `D2Array`, `D3`, `Cube`, `CubeArray`), mip ranges (`MostDetailedMip`, `MipLevels` / `MipSlice`), and slice/face ranges (`(0, 6)` for `TEXTURE_CUBE`, `(First2DArrayFace, 6 * NumCubes)` for `TEXTURE_CUBE_ARRAY`). Metal Shader Converter lowers DXIL `Texture1D` / `Texture1DArray` to height-1 `texture2d` / `texture2d_array` so mipmapped 1D views and `SampleLevel` work; binding `MTLTextureType::Type1D` reads 0 through MSC's `texture2d` descriptor, so 1D views bind as `Type2D` / `Type2DArray` over height-1 backing textures. `Metal::create_texture_view` reinterprets 2D/array backing textures to `TypeCube`, `TypeCubeArray`, `Type2D` or `Type2DArray` (and `Type3D` mip ranges) while checking square dimensions and slice counts before `newTextureView`. Views with `Format = 0` (`DXGI_FORMAT_UNKNOWN`) inherit the resource's format without losing their dimension, mip range, slice range or swizzle.
* **UAV `MipSlice` in `descriptor::image_words`.** In `D3D12_UNORDERED_ACCESS_VIEW_DESC`, `MipSlice` is at word 2 (`d[4]` holds `ArraySize` / `WSize` / 0). `image_words` now encodes `d[2]` so descriptor-word size queries on `RWTexture2D` (`mip > 0`), `RWTexture2DArray` and `RWTexture3D` read the view's mip level.
* **Heap comparison samplers, LOD clamps and `D3D12_SAMPLER_DESC`.** `SamplerDesc` and `dynamic_sampler_descriptor` carry `compare` (`MTLSamplerDescriptor` defaults to `Never`), `lod_min`, `lod_max` (clamping `lod_max = lod_min` when `mip == 0`), and `Address::MirrorOnce` (`MirrorClampToEdge`), and `descriptors::decode` decodes 13-dword `View::Sampler` (`sampler::d3d12_fields`) alongside 27-word `View::ConsoleSampler`.
* **Checked on the GPU and in game (28 November, M5 Pro 48 GB, #16).** `native::tests::cube_tests` runs end-to-end GFX10 -> MSC -> Metal shaders sampling all six faces of a `TextureCube` with a `D3D12_SAMPLER_DESC`, sampling a mip-1 `Texture3D` view and a mip-1 `Texture1D` view, and evaluating `image_sample_c_lz` shadow comparisons with both `ConsoleSampler` and `D3D12_SAMPLER_DESC`. `gfx::heap_usage_tests::texture_views_reinterpret_cube_and_array_dimensions_and_refuse_invalid_shapes` and `descriptor::tests::image_words_encode_uav_mip_slice_from_word_two` cover view validation and UAV mip words. In game (Series S, headless), a 70 s world-entry run (`BAREMETAL_CONSOLE_PIPELINES=0`, 1,434 frames, 1,865 first binds) had 0 refused shaders and 0 GPU errors, and fresh-profile runs (`BAREMETAL_DATA_DIR`) on both `BAREMETAL_CONSOLE_PIPELINES=1` and `BAREMETAL_CONSOLE_PIPELINES=0` draw the full Brightness calibration box and publisher logo (`vertex f272259e344bd8d9` / `pixel 87141c47c3443436`) with bit-for-bit identical 1920x1080 targets covering all four quadrants and both diagonal triangles.

## Atomics on a texture need Metal's `ShaderAtomic` usage (#54)

The lighting's light-volume draw (no render target, see "Draws with no render target were
dropped" in native-host.md) ORs each light's bit into a 27x15x192 R32_UINT 3D texture with
`image_atomic_or` (dim 3D) and keeps tile bounds in two 27x15 2D textures. In the prison cell, on
`dev`, the 3D grid held only its reset slice (`PASSTEX ... depth=192 slices_nonzero=1`, nonzero
0.0052) after draws of 7 light volumes with a good index buffer and current views, and the room
stayed dark. The host made UAV textures with `ShaderRead | ShaderWrite` only. Metal enables
atomic operations on a texture through `MTLTextureUsageShaderAtomic`. Without it, an atomic on a
3D R32_UINT texture took effect at depth slice 0 whatever slice it named, while an `image_store`
through the same view reached the slice. `Metal::create_texture` (`ResourceBackend`) now adds `ShaderAtomic`
to unordered-access R32_UINT textures. Other formats are left as they were: 64-bit atomics on
R32G32_UINT (the alpha prepasses' `InterlockedMax`) go through their own path, and this was not
checked for them. Test: `heap_tests::a_targetless_draw_ors_into_a_3d_unordered_view` (the bit
landed at texel 28, (1, 1, 0), instead of 2053, (1, 1, 5), without the usage).

## GPU tests run one at a time (#20)

With libtest's default thread count (one per core), `cargo test -p baremetal-gpu` on a 16 GB M1 Pro hung the GPU within about a second: the kernel log showed the test binary at "a high water mark of 80 gpu command queues" after 0.5 s, WindowServer then blocked in the GPU driver for 120 s, and the kernel panicked. Run one test per process, serially, the whole crate passed (659 tests on 28 November) with the GPU healthy, so the hang needs tests in parallel.

- `.cargo/config.toml` sets `RUST_TEST_THREADS=1` as a default (`force = false`): a plain `cargo test` runs each test binary's tests one after another. `RUST_TEST_THREADS` in the environment, or `-- --test-threads=N`, still overrides it. CI runs `tools/macos/verify.sh full` on the self-hosted Mac (#165), so it gets the same default: `suite-shader` (`baremetal-shader` and `baremetal-hle`) is serial too, since `baremetal-hle`'s tests have segfaulted in parallel (#148). For other non-GPU crates on a Mac a higher count is fine; for `baremetal-gpu` and `baremetal-metal`, keep 1.
- `baremetal_metal::metal::queues_made()` counts the command queues the process made (`create_queue` and the texture read-back's one-off queue). From 64 on, each power of two logs a warning `Metal command queues made in this process`: a game run makes a handful, so the warning means something is making queues per call or tests run in parallel. Test: `metal::tests::command_queues_are_counted`.

Not done: sharing one device and queue across the GPU tests (the other option #20 names). Serial runs already pass, and many tests make their own `Metal` (`Metal::new()` in about ten places), so it would be a larger change for no current failure.

**A cube's descriptor read as data (29 November).** A program that loads a cube's image
descriptor and reads dwords of it as numbers (the size fields, before it samples the cube) was
refused as "an image dimension (cube or MSAA)": `Lower::descriptor_data` rebuilt those dwords only
for 1D, 2D, 3D and array views. A cube (image dimension 3) is now rebuilt as the image
instructions take it, DXIL's `TextureCube` (kind 5): its width and height from `getDimensions`, as
a 2D view's, its depth field 0, and type 11 (`SQ_RSRC_IMG_CUBE`) in dword 3 beside the identity
swizzle and the levels. Guess, marked in the code: a single cube's dword 4 depth field is 0 (the
faces are not counted). MSAA images stay refused ("an image dimension (MSAA)"); none of the
programs measured below asks for one. Measured offline on 133ee878, wave32 host, zero-copy memory:
- the 576 tiled-lighting compute programs refused for the five reasons of issue #1 (93 of them for
  this one): 31 more translate, 0 regressions, 62 now stop at another refusal (29 "a descriptor read
  only as data", 25 "a buffer's dword 3", others);
- the quick sample (`data/sweeps/quick`): 4 more compute programs translate, 0 regressions (one
  timeout under load translates alone in 28 s, the same output), 207 outputs changed;
- the 782 world compute programs: 0 newly translated, 0 regressions, 211 outputs changed.
Every changed output (418) is a program with a cube instruction: `descriptor_data` builds the
dwords of each descriptor load also read as data when the load is lowered, so a cube's dwords that
no instruction reads (they had no value before, which was harmless) now hold the rebuilt size.
Tests: `gfx_refusal_tests::a_cube_descriptor_read_as_data_translates` (refused without the change)
and, on Metal, `cube_tests::a_cube_descriptor_read_as_data_gives_its_size_and_type_on_metal` (a
4x4 cube's dword 2 is `3 << 14`, dword 3 `0xB000_0FAC`).

**Barriers behind branches the whole group takes alike (issue #1).** Lockstep refused a title `s_barrier` in a group of several console waves unless every thread reaches it once (`once_blocks`). The tiled lighting's two most dispatched refused programs (`898d9c1a5605ad81`, 754,883 groups in a 330 s run, and `6b9a7a8c152de2d7`, 35,412: the lighting session's dispatch counts) put their barriers behind branches: on a constant buffer's flag bits, on a group OR that every lane puts in LDS word 0 and reads back after a barrier, and, in the second, behind `s_cbranch_execz` to `s_endpgm` for a wave with no lane on screen. `lockstep::group_blocks` now also takes a barrier in a block outside any cycle whose reach condition tests only SCCs that are the same in every wave of the group (`group_split` has none of them), or that are early exits: every branch on it has one way that runs to the end with no barrier, LDS write or memory write (#145). The same in every wave: user SGPRs and group ids on entry, constants, scalar ALU and scalar loads (`s_load_*`, `s_buffer_load_*`; #145 allowlists these in both `group_split` and `split_branch` so per-wave queries, scratch loads, timers and scalar atomics stay split) on them, and `v_readfirstlane_b32` of an LDS word all threads read alike after a barrier (`barrier_reads`); different: what a vector instruction gives an SGPR, EXEC, the group info SGPR, non-load SMEM, timers and hardware registers, and a join after a branch that differs. Guesses, marked in the code: a scalar load of one address reads the same value in every wave of the group (none writes it meanwhile), and Metal's group barrier does not wait for a simdgroup that ended without reaching it, as the console's barrier does not wait for an ended wave (and because the early-exit side writes neither LDS nor memory, nothing it does races with waves released from the barrier; #145). `barrier_reads`, which also feeds `barrier_blocks` on the fast `halves` path, proves a word untouched by a write whose address has an upper bound (`most` and `span`): an initialized compute thread id (`v0`..`v2` up to `ComputeIo::thread_id_vgprs()`, bounded by `threads[k] - 1`, without VOP3 float modifiers; #145), constants, and products, shifts and sums of them, with its offset (`span` uses an explicit pair-opcode list so `src2` and `ds_condxchg32_rtn_b64` are not misread as `write2`/`read2`; `898d9c1a` writes each thread's dwords at `12 * thread id + 4` in the phase where it reads word 0). After #52 (`split_first_lane`), a divergent `v_readfirstlane_b32` in `898d9c1a` (`0xe70`), `6b9a7a8c` (`0x974`) and `7675b795` (`0xf40`) stops the fast `halves` path with `DIVERGENT_EXCHANGE` and `lower_synchronized` refuses the barrier at `once_blocks` (`0x694` / `0x764`), so when `BAREMETAL_PAIRED_WAVES` is unset (`lockstep::fits` false for wave64 groups over 64 lanes) they stay refused there; with `BAREMETAL_PAIRED_WAVES=1` (the lit-world switches), `emit_kept` retries in `lockstep::retry` through `group_blocks` and all three translate (#145). Swept against `dev` 45507202 (paired waves on; the first two sets off as well, before #52): a set of ten programs refused for a barrier (2 more translate: `898d9c1a` and `7675b795738af176`; `6b9a7a8c` is not in it and translates when swept alone), the 782 world compute programs, the global-illumination set (576) and the quick sample: 0 regressions, 0 changed outputs; on the world corpus (40,645 containers, `dev` `191efdf6` against the #145 follow-ups, paired waves on): 0 newly translated (`39,657` ok), 0 regressions, 0 changed outputs, 0 changed refusal reasons. Tests: `gfx_refusal_tests::a_barrier_behind_a_branch_the_whole_group_takes_alike_runs_in_lockstep`, `a_flag_word_past_a_per_thread_array_is_read_alike_by_the_group` (exact `UNEVEN_BARRIER`), `a_32_lane_program_runs_in_lockstep_with_a_barrier_every_wave_reaches_once` (a barrier behind a write-free early exit taken; with another barrier or an LDS/memory write on the exit side, refused with `UNEVEN_BARRIER`), `lockstep::tests::smem_non_loads_are_split_across_group_and_refused_in_lockstep_branches`, `lower::tests::barrier_reads_checks_initialized_thread_ids_vop3_modifiers_and_pair_opcodes`, and on Metal `split_wave_tests::a_32_lane_wave_that_ends_early_leaves_the_others_at_their_barrier_in_lockstep` (the second wave ends before the barrier; the first's lanes read their neighbours' LDS words).

**Barriers in loops the whole group runs alike (#273).** `group_blocks` took a title barrier only in a block outside any cycle, so a barrier in a loop of a group of several console waves was refused ("an s_barrier the console waves of a lockstep group may reach unevenly") unless `emit/unroll.rs` could unroll the loop, which needs a trip count made of constants. Since #256 sends six kept-corpus programs to the retry, they were refused there. AnastasisKon worked out their shape on #273: a barrier on every pass of a loop whose trip count comes from an `s_buffer_load`, so every wave takes the latch alike, with per-wave branches on EXEC inside a pass that join again before the barrier. debug30157 prototyped the rule for it there. Two changes in `emit/lockstep.rs`:
* **A block in a cycle** is taken when its strongly connected component (`lockstep::cycles`: the loop, with any loops nested in it) is run alike by every live wave: each block with an edge that enters the component, leaves it or goes back to its top (an edge to a block no later in reverse postorder) is reached alike and, for a branch, branches on SCCs `group_split` proves alike. Inside the component no early exit counts as alike: a wave that left at its own pass would miss trips on which the others wait. Every wave then makes the same passes and reaches the barrier once on each, as on the console. A branch inside a pass may still differ between waves where it joins again before the barrier: the barrier's own reach condition is checked as before.
* **Reached alike beyond a block every wave runs once** (`OnceAbove`, also used by `group_split` for the edges into a join). `reach` keeps the exit of a loop each wave leaves at its own pass (a waterfall loop, a loop on EXEC) in the condition of every later block, though every wave has left it by the next block it runs once. A block whose `reach` is its nearest such dominator's `reach` and a condition over SCCs the waves share (`Bools::given_and_only`) is reached alike: the dominator's condition holds in every wave. Before, such a block counted as reached apart, and a loop counter joined there as split. `30bfa2f7a5230ba7` and `796553737295a06c` need it: a waterfall loop comes before their barrier loop.

The six: a counter to a bound from a constant buffer (`53151b561fe42869`, `bbd74f9dd5a0efb1`, `c1191cb2c560ac5d`, `d9f4a3bf1489bbf1`: `s_cmp_ge_u32 s19, s10`) and a countdown from `s_ff1` of a constant-buffer dword (`30bfa2f7`, `796553737`). The guesses are `group_blocks`' own: a scalar load of one address reads the same in every wave, and Metal's group barrier does not wait for a simdgroup that ended. **Constant-trip loops and `unroll.rs`.** Both changes are taken only in a last attempt, after the unroller gives up (`lockstep::GROUP_LOOPS`, set by `emit_kept` around one more `lockstep::retry` when the refusal was "unevenly" and `unrolled` returned none). The first retry takes what it took before. So a loop `unroll.rs` unrolls (a trip count made of constants, #291's halving loops included) stays unrolled, and every program that translated before translates the same. Keeping such loops as loops instead would be a separate change. On Metal, `split_wave_tests::a_barrier_loop_counted_to_a_user_sgpr_runs_as_a_loop_and_sums_its_vote_on_the_gpu` runs the unroller's two-trip vote loop with its bound in a user SGPR, which cannot be unrolled. Kept as a loop, it gives the unrolled form's 2,720 (4,080 for three trips). Tests: `gfx_refusal_tests::a_barrier_in_a_scalar_loop_to_a_uniform_bound_runs_in_lockstep` (taken in groups of 2 and 8 waves; refused with a per-wave bound, also when the loop's exit runs straight to the end, or with the barrier behind a branch on EXEC inside the loop) and `a_barrier_after_a_join_in_a_halving_scalar_loop_runs_in_lockstep` (a counter from a user SGPR halved each pass, also after a loop on EXEC and a barrier: taken; refused with the back branch on EXEC); both fail without the change. `a_barrier_after_a_scalar_loop_to_a_uniform_bound_runs_in_lockstep` now takes its per-wave bound (both barriers come after the block after the loop, which every wave runs once) and refuses a branch over the first barrier on the first lane read instead. Swept on compute containers only: `group_blocks` is reached only from `lockstep::retry`, which takes compute programs. The base is `dev` c519a2fd, with #256 and #291. Kept corpus (2,761 compute containers): 6 newly translated, exactly the six; 0 changed outputs, 0 regressions, 0 other reasons. A newer dump (2,763): 6 newly translated, six more #256 refusals of the same shape (`433e7b2c5496ceea`, `44679bc29abcf17a`, `6831220e1ed5878f`, `8bb272e763f76148`, `91caf91cfd11d512`, `f8425d3c03df62a0`); 0 changed outputs, 0 regressions. Translation time is unchanged: the diagram work runs only in the last attempt, for barrier blocks and for the joins that need it.

**Lane masks made by `s_bitreplicate_b64_b32` or packed constants (issue #1).** Two tiled-lighting programs the game dispatches (`0c565c326d2764ae`, `20db23d0b37f4e9e`) were refused as "a lane mask holding lanes elsewhere read as data: written by a scalar instruction of the other width": a wave64 EXEC written by `s_bitreplicate_b64_b32` (each bit of a 32-bit word doubled into two neighbouring bits) and read as data on a paired-wave host. `mask_number` now builds both 32-lane host halves from the replicated word (`Lower::bit_replicate`, the same expansion the plain instruction already used), for console mask data only. And `structure::const32` now knows `s_pack_{ll,lh,hl,hh}_b32_b16` of two constants as a constant, so a mask packed that way (`s_pack_ll_b32_b16 s, 1, 1`: lanes 0 and 16) gets its lanes as other constant masks do. Swept against `dev` 45507202, paired waves on: the four lighting programs (the two translate; the other two are the barrier change above), the quick sample (4 more translate, all of this refusal), the barrier set, the 782 world compute programs and the global-illumination set: 0 regressions, one changed output (`6eb2cad0734f0844`, a wave32 `s_and_saveexec_b32` of a packed constant, now read as the constant it is). Test on Metal: `split_wave_tests::a_mask_of_replicated_or_packed_constants_takes_the_lanes_in_both_halves` (refused with that refusal without the change). On the world corpus (21,598 containers, `e176667f` against the merge `1c39395f`, issue #146): 21 newly translated (every one of that refusal), 0 regressions, 4 changed outputs, `HostShader` the same for all four. Besides `6eb2cad0` they are `2441ceded5fb9b3b`, `416b624ea7910875` and `900a8f3344d6ce71`: the DXIL diff of each is only two packs of constants (`and`, `shl`, `or`) folded into the literals they computed (`0x140000` and `0x280000`, or `0x10001` twice), read as `v_cndmask` data, so the values are unchanged. GFX10 has no `s_pack_hl_b32_b16`; `const32` names it for completeness only. Test: `structure::tests::packs_of_two_constants_fold_to_their_halves` (`ll`, `lh` and `hh` of a literal and an inline constant).

**A loop counter is the same in every wave (issue #1).** `group_split` took a join of different values as split whenever any branch of the program split the waves, so a scalar loop counted to a uniform bound (the tiled lighting's light loop, `7675b795738af176`, to a constant buffer's count) made every block after it apart, and the barriers behind it were refused once a later branch on a first lane read of a VGPR split the waves. A join is now split only where the waves can enter its block by different edges: something deciding a predecessor's reach or its branch is split (or the predecessor jumps indirectly). The fixpoint starts with nothing split, so a counter and its compare with a uniform bound stay alike round the loop; in `7675b795`, where that bound comes from a constant-buffer `s_buffer_load_dword`, barrier reach rests on `group_split`'s uniform-SMEM-load guess above (#145). Swept against `dev` 1c39395f (paired waves on; the barrier set off as well): `7675b795` translates; the four lighting programs, the 782 world compute programs, the global-illumination set and the quick sample: 0 regressions, 0 changed outputs. Test: `gfx_refusal_tests::a_barrier_after_a_scalar_loop_to_a_uniform_bound_runs_in_lockstep` (user SGPR and root-CBV `s_buffer_load_dword` bounds translate; with the bound a first lane read of a VGPR, still refused).

**A stale SGPR a guarded compare replaces (issue #1).** `Lower::dead_on_edge` proves that a join's argument on an edge is never read (the console compiler's `if (c) { x = load; f = 1 } if (f) use(x)`, where `x`'s register holds a stale value, often a lane mask or a descriptor dword with no value, on the other path). It took any write under a guard (EXEC narrowed with no branch around it) as leaving the stale value in place, so a compare such as `v_cmp_gt_i32 s18, ...` after a `v_cmpx`, which overwrites the whole SGPR (a lane outside EXEC gets 0), did not end it, and a later read of `s18` counted as a read of the stale value: the program was refused as "a descriptor read only as data" or "a join of mismatched values". A guarded write now ends the stale value where its guard is on: a lane under that guard does not find it later, and for an SGPR in the same block no read does (the wave runs the write whichever lanes are on). Guards are remembered per register (up to eight) and forgotten round a back edge. Swept against `dev` 1c39395f, paired waves on: the 86 programs that write the room's lighting targets 5 more translate (2 others now stop at "a lane mask read as data"), the 576 tiled-lighting programs 16 more (7 at that refusal), the four dispatched lighting programs and the 782 world compute programs none more, the quick sample none more (3 pixel programs stop at another refusal), 0 regressions. 6 compute outputs changed (`064fdbe47a08a167`, `e17e4da18a87461b`, `7b956e1f6d56609f`, `842de0c32bc8dcc5`, `8d607e7f078ce3e4`, `a3b580d7ccbf5e27`); each was traced: only edges newly proved dead differ, never fewer, and each such edge either gives its join 0 where no value existed (all six) or no longer counts as a second value of a scalar join (`7b956e1f`, `842de0c3`), so these programs now translate on the fast path rather than through a retry form (4 more DXIL phis in `7b956e1f`). On the world corpus (40,645 containers, `4fa7a389` against the merge `2f20884d`, paired waves on, issue #150): 19 newly translated (`38,095` to `38,114`, 17 compute and 2 pixel: 17 from "a descriptor read only as data", 2 from "a lane mask read as data"; all 19 were refused before #52 too), 0 regressions, 12 refused for a later reason (7 "a descriptor read only as data" to "a lane mask read as data", 4 to "the first half of an interpolation", 1 "a lane mask read as data" to "not written by a scalar ALU instruction"; the last 5 are on #135's regressed list: `30bae580ac0b0f7e`, `3418a9fa11a75630`, `54806eeb598debb7`, `db9c00fbdd4c1a1d`, `7fa6db1134ecb6ca`), and 43 changed outputs, all compute (0 pixel, vertex or mesh) with `HostShader` identical for all 43: 20 now translate directly on pass 1 instead of `Stop::Retry` rounds on "a lane mask read as data" or `SCALAR_LANE_JOIN`, and 23 take the same `SCALAR_LANE_JOIN` lockstep/retry path with newly dead incoming phi edges given 0 rather than triggering "a descriptor read only as data" retries. Test: `lower::tests::an_sgpr_a_guarded_compare_replaced_is_not_read_from_before` (same-block and later-block reads under the guard translate; read with EXEC restored in a later block and read across a loop back edge that clears `offs` stay refused).

**A constant buffer view's words, from the GDK reference (#40).** The reference's inline `CreateConstantBufferView` writes a CBV's descriptor itself, with no driver call: dword 0 and dword 1 bits 0-15 the address, a stride of 16 (dword 1 bits 16-29), `NUM_RECORDS` the size in 16-byte units rounded up (dword 2), and dword 3 `0x0002403C` (type bits 28-31 are 0, so the translator still takes it as a buffer). `descriptors::buffer_words`, which fills the view addresses, wrote a CBV as a raw view before: stride 0, the size in bytes, the nominal raw dword 3. A program that reads a CBV's descriptor as data now sees the console's words; the raw-view rebuild below (the record count times the stride) gave it a size of 0 before. Settles a CBV's words only. A shader resource or unordered access view's words are still the guess below: the device makes those in the driver, which the reference doesn't show. Test: `descriptors::tests::buffer_views_give_the_console_descriptor_words`.

**A constant buffer's descriptor read as data (#11).** DXIL has no size query for a CBV, so `Lower::descriptor_words` refused a program that read a CBV's descriptor dwords as numbers. Since #40 the view address table holds a CBV's four console words, so on a retry asked for by that refusal (`table_words`, as the barycentrics retry is) `descriptor_words` reads all four from the table at the entry's heap index, as `view_addresses` does, and returns before any handle is made. Programs that never read those dwords keep their code: on the first try the dwords stay `Missing`. A scalar-loaded buffer of unknown kind is read the same way: the table holds the entry's words whatever its kind. A CBV in a root descriptor has no heap index and stays refused ("a descriptor outside the heaps"). The words are as current as the table: an entry copied outside a bound table is stale until it is mirrored. On the 22 compute programs the prison runs refused on dev, this takes 7 (9 with #213's `BAREMETAL_STALE_JOINS=1`); most of the others move on to "a descriptor read only as data". Tests: `lower::tests::srv_size_field_beside_cbv_in_one_load_lowers`, `lower::tests::image_size_field_beside_cbv_in_one_load_lowers`.

**A buffer's dword 3 read as data (issue #1).** A buffer descriptor loaded with a scalar load and
also read as a number had no value for its dword 3 in `Lower::descriptor_data`, and a program that
used it was refused as "a buffer's dword 3 (format and type)". It now gets the host's nominal word,
the one the view address table holds (`descriptors::buffer_dword3`): the identity channel selects,
a 32-bit float format, RESOURCE_LEVEL 1, and OOB_SELECT 3 for a raw view (0 for a structured or
typed one), `0x3101_6FAC` raw. The console compiler reads it to rebuild a raw twin of a structured
view (`and 0xcfffffff`, `or 0x30000000`), not for its format; programs that build a raw descriptor
themselves write the same `0x3101_6FAC`. Guess, marked in the code: the console's driver writes
this word for a view made through D3D12. The constant is only made when the dword is read by a
scalar or vector instruction or reaches a join, since every buffer descriptor load reaches this
code. Measured offline on 50d42976 plus the cube change above, wave32 host, zero-copy memory:
- the 576 tiled-lighting programs: 108 more translate (139 with the cube change), 0 regressions;
- the lighting session's 86 programs that write the room's lighting targets: 18 translate (4 with
  the cube change alone);
- the quick sample: 11 more translate, 0 regressions, 1605 outputs changed;
- the 782 world compute programs: 0 more, 0 regressions, 18 outputs changed.
The changed outputs read dword 3 only to copy or rebuild the descriptor and then load through it:
in the quick sample 1586 rebuild the raw twin and 12 of the other 19 move it whole; in the world
set 5 of the 18 move it, and the 3 others traced spill it to a VGPR lane or carry it through a join
(17 were not looked at one by one). The resource analysis already follows these back to the bound
view (`Tracer::made_raw` for the twin), so the load is the same; the copied dword 3 now has a value
and is computed, unused. Tests: `gfx_refusal_tests::descriptor_dwords_read_as_data_are_served` (dword 3
was refused without the change).

## Shapes the translator accepted and computed wrongly (#5)

Four shapes translated without a refusal but gave wrong values on Metal. A wrong result is worse
than a refusal: it hides the cause, and the culling and light programs that use these shapes can
give wrong counts. Each is now either exact or refused, with a synthetic GPU test per shape. Each
test fails on `dev` from before the change, except where a test name says it guards what stays.

### First lane reads of a split console wave

A wave64 compute program runs as two 32-lane host waves. Outside console flow and lockstep, which
take groups of one console wave, `v_readfirstlane_b32` lowered to DXIL's `waveReadLaneFirst`. That
reads the first lane of each host wave: its own half, whatever EXEC holds. The console reads the
first lane on in its 64-lane EXEC, and every lane sees that value. In a group of two console waves
(128 threads) on Metal, before the change:

* with every lane on, lanes 32-63 read lane 32's value instead of lane 0's;
* with EXEC set to lanes 8 and 9, every lane read lane 0's or lane 32's value, not lane 8's.

The tails of the culling compute programs end in such a read.

`waveReadLaneFirst` also ignores EXEC where a scalar move or `v_cmpx` narrowed it with no branch
around: every thread still runs, and the first host thread can be outside EXEC. That holds in a
32-lane program too (one host wave a console wave): with EXEC set to lanes 8 and 9 and a user
SGPR written to a VGPR there, every lane read thread 0's old value, 0, where the console gives
the SGPR.

`Lower::split_first_lane` (`lower/halves.rs`) is a port to `dev` of marcus-4's fix on the public
repository (`fix/readfirstlane-split-wave`), extended to the narrowed EXEC of one host wave. It
takes one of five routes:

* **A value the same in every host thread of the console wave** (`Lower::wave_uniform`) keeps
  the plain read, which is then exact: each host wave's first thread holds it, whichever lanes
  EXEC holds. Uniform here means:
  * constants, and SGPR inputs (user data);
  * scalar instructions and scalar loads of uniform values. A lane mask a scalar instruction
    reads as a number counts too, but only with the halves on: then it is the console's 64 bits
    in both.
  * first lane reads, except a waterfall loop's;
  * values an earlier whole-wave section left the same in every lane;
  * scalar joins of uniform values where every lane enters by the wave's edge
    (`uniform_join`). At a join some lanes reach by a per-lane branch, a lane holds what its own
    edge brought, so every edge must bring the same value. This condition was added in the port:
    `dev` lowers per lane.
  * VALU instructions of uniform values with no DPP and no lane mask operand, written with no
    guard (`Lower::whole_writes`): every thread that ran them holds the new value. A write
    under a narrowed EXEC with no branch around it leaves the old value in the threads outside,
    so it is not uniform. The destination's old value counts as a source only for
    instructions that use it (`reads_own_dst`: accumulators such as `v_fmac_f32`, swaps, lane
    writes, 16-bit and packed results, SDWA and `op_sel` destinations).
  * nothing made in a loop the lanes leave at different passes (`lane_loops`), read after it:
    each lane holds what its own last pass made, a scalar too.
* **In a console wave of one host wave, under a narrowed EXEC** (the structure's guard, which
  a scalar result does not take), the lane is the lowest bit of EXEC, read in the host wave
  (`wide_read_lane`).
* **Otherwise, with the halves off,** the read is refused with `FIRST_LANE_ACROSS_HALVES`.
  `lower_program` then lowers the program again with the console's lanes, which turn the halves
  on, as it does for masks it cannot see into. A program none of whose reads needs the exchange
  is lowered as before. A first version turned the halves on for every first lane read of a VGPR;
  that changed the output of 167 programs of the corpus below and refused two for an unrelated
  mask reason.
* **Otherwise, where both halves arrive together** (`exchange_site`), the lane is the lowest bit
  of EXEC as the instruction reads it, and the value is read across the halves (`wide_read_lane`).
  An EXEC that a scalar move narrows leaves every thread running, so the repro takes this route.
  Cost: 4 bytes of group-shared memory per thread, plus two barriers per exchanged read and two
  per ballot of its EXEC.
* **Otherwise it is refused** as any exchange in divergent code ("a cross-lane operation between
  host waves in divergent code"). An acyclic group of several console waves is then retried with
  predication, and a group of one with console flow; both read it exactly.

Notes:

* **An empty EXEC** reads lane 0, as the RDNA 2 ISA gives (`v_readfirstlane_b32`). The lane
  selector `lockstep_first_lane` already did not wrap to lane 31 on `dev`. evan-kolberg found that
  wrap in review: `FirstbitLo(0)` is all ones, which plus 32 gives 31. There was no test for it
  until this change.
* **Not changed:** `split_scc` still counts an SCC made from a first lane read as split, which the
  per-half reads of mesh programs need. So in a group of several console waves, nothing behind a
  branch on one exchanges. For compute that is now conservative, not wrong.
* **Wave64 groups of one console wave** with a first lane read take console flow
  (`console::preferred`), which already read it exactly:
  `wave32_tests::a_branch_on_a_first_lane_read_stays_one_wave_wide_through_console_flow`.
  Wave32 programs are not eligible and take the routes above.
* **Tested** (`split_wave_tests`, Metal, two console waves per group):

  | Test | `dev` | Now |
  | --- | --- | --- |
  | `a_first_lane_read_with_every_lane_on_reads_lane_0_in_both_halves` | 32 in lanes 32-63 | 0 (64 in the second wave) |
  | `a_first_lane_read_under_a_narrowed_exec_reads_the_first_lane_on` (the repro) | 0 and 32 | 8 (72) |
  | `a_first_lane_read_with_exec_empty_reads_lane_0` | 0 and 32 | 0 (64) |
  | `a_first_lane_read_in_a_branch_some_lanes_skip_is_the_console_waves` | lanes 32-39 read 32 | 0, through predication |
  | `a_first_lane_read_of_a_wave_uniform_value_stays_in_its_half` (guards the per-half read) | right | still per half, not exchanged |
  | `a_first_lane_read_of_an_accumulator_reads_lane_0_in_both_halves` (`v_fmac_f32`) | 32.0 in lanes 32-63 | 0.0 (64.0) |
  | `a_first_lane_read_of_a_uniform_value_written_under_a_narrowed_exec_is_the_first_lane_ons` | 0 and 32 | the SGPR |
  | `a_first_lane_read_under_a_narrowed_exec_in_a_32_lane_wave_is_the_first_lane_ons` (one 32-lane wave) | 0 | the SGPR |

  The last three were found in review of the first version, which took the first two as
  uniform (made under the read's own EXEC; the accumulator's own read not counted) and did not
  cover one host wave.
* **Helper lanes (#147).** A pixel program under a narrowed EXEC takes the EXEC route too. A
  helper lane inside the read's guard now takes its own value there, as on the plain path
  (`helper_reads_own`): the host's ballot leaves helper lanes out, so with only helpers left in
  EXEC no lane matched and a waterfall loop ran to its limit. A helper outside the guard keeps
  the first lane's value, as the console's wave-wide SGPR has it. The guard is lowered only on
  this route, and one with no per-lane form (a constant or opaque mask) leaves every lane the
  first lane's value, as before. Test:
  `emit::tests::a_helper_lane_reads_its_own_value_under_a_narrowed_first_lane_read`. No program
  in the 21,579-shader world corpus reaches this path today.
* **Mesh programs (#147).** A wave64 mesh program's read in a block every thread runs once
  (`mesh_first_lane`, see "The G-buffer's shards" in `native-host.md`) took the lanes on as
  every thread. A scalar result takes no guard in `Lower::valu`, so the exchange got none, and
  under a narrowed EXEC each host wave read its first thread. It now takes the instruction's
  guard (`Lower::guard`). On Metal, a group whose EXEC is lane 2 read lane 0's index:
  `mesh_tests::a_mesh_first_lane_read_under_a_narrowed_exec_reads_the_first_lane_on` (nothing
  drawn before, the whole target now). Neither this nor the lane reads of "A lane mask read after
  a loop its lanes leave apart" (#147) is in the 19,104-shader corpus of 29 November: against
  `dev` a84366f5, no output changed and nothing was newly refused or translated.

### A guarded write that keeps a value with no DXIL form

`Lower::write_placed` lowers a VGPR write under a guard (EXEC narrower than the lanes that reach
the instruction) as `select(guard, new, old)`. Since a7fc47af, keeping a phi as `old` did not make
it read. So `fill_phis` put 0 on an edge that brings a value with no DXIL form (a timestamp, a
mask it cannot express). A kept value that itself had no form (a phi already marked bad) also
became 0. Lanes outside the guard then read 0 where they should read what they held.

The result of a guarded write now remembers what it kept and the writer's EXEC (`Lower::kept`).
Reading it reads the kept value in the lanes outside every guard on the chain
(`Lower::read_kept`): their phis become read. `live_edges` also follows a result that reaches a
phi. The rule applies only where some lane outside the guards reads:

* an instruction that reads a VGPR only in EXEC's lanes (`exec_reader`: VALU without DPP, lane
  reads, first lane reads or permutes; memory accesses; exports) reads past a write only in its
  lanes outside each guard up to there. A first lane read is not one: outside lockstep it can
  take a thread outside EXEC.
* this is asked of the structuriser's lane masks (`Bools::meet`). So a read under the write's own
  EXEC, or under one inside it, keeps nothing. Two writes under complementary guards, an if/else
  made straight, keep nothing for a read under their join's EXEC, nor for a join after them
  (`kept_chain`; the first version refused that join).
* a DPP write's guard is EXEC and its row and bank masks, so it is recorded as unknown: no read
  is taken to see only lanes it wrote.

Guess (`Lower::write_placed`, `Lower::fill_phis`): a kept value that itself has no DXIL form (a
timestamp, a mask the translation cannot express, the first half of an interpolation) reads 0 in
the lanes outside the guard, as every kept value did before. So does an edge of a join that only
a kept value makes read (one `live_edges` reaches only through `kept_chain`; `fill_phis` walks
the edges again from the phis code reads itself, `Lower::direct_phis`) and whose value has no
form. A join code reads itself still refuses such an edge. The first version of this refused the
program instead. On a 40,644-container cache of the title, against `dev` 2f20884d, going back to
0 translates 1,474 programs it refused: 1,234 pixel programs keeping "the first half of an
interpolation", 201 keeping a lane mask not written by a scalar ALU instruction, 22 a descriptor
read only as data, 7 a mask from a program input, 4 a lane mask read as data, 2 a VGPR of
spilled SGPRs, and 4 compute programs, 3 of which the lighting runs dispatch
(`d1ebbffa7c533040` 892 times in one run). In the pixel programs the lanes reading such a value are helper lanes
(`s_wqm_b64 exec`) keeping a `v_interp_p1*` partial, which only a `v_interp_p2*` means to read.
No case was seen where the kept value matters. 419 programs that translated already change
output: each went through the refusal's machinery (235 gave up on a join and lowered it again
with no value in any lane; in 184 an instruction that read the kept value was left with none).
Against `dev` c24d095a, before the refusal, 4 programs are still refused. They are compute
programs in graphics containers whose first lane reads cross the two host waves of a console
wave, which the same change made exact (see "First lane reads of a split console wave"). The
scheduled exchange then meets an `s_barrier` it cannot place.

On top of #135's per-lane kept reads (`dev` 7bd46dcc), the same rule needed a port. #135's tests
assert where a kept value with no form is read, which refused there. They now count those reads
(`KEPT_ZEROS`, test builds only). The quick sample (2,687 shaders) and the 1,930 shaders the
first version or this rule touch (its newly translated and changed sets, and those `dev` refuses
for an interpolation half) were swept against `dev`. In the sample, 42 more translate, 0 regress,
40 change output and 3 are refused for another reason. In the larger set, 401 more translate
(`dev` had already taken 1,073 of the first version's, by other paths), 0 regress, 362 change
output and 11 are refused for another reason. Nothing the first version translated is refused.
Of the 362, 338 are among the 419 above. The other 24 were refused before the first version, and
`dev` now translates them through the refusal's retry, which this rule skips.

Tests: `lower::tests::a_guarded_writes_kept_value_with_no_form_reads_0_outside_the_guard`
(translated outside the guard, under the same EXEC and under complementary guards, read directly
or stored through a join), and on Metal
`split_wave_tests::a_guarded_write_keeping_a_value_with_no_form_reads_0_outside_it` (0 in the
lanes keeping a timestamp, 7 in the others) and
`a_guarded_write_keeps_a_join_in_the_lanes_outside_it` (7 and 5 kept through a join, not 0);
`export_tests::a_join_read_only_through_a_kept_value_brings_0_for_an_interpolation_half` (the
join is not given up on).

The port skipped the second walk (`direct`, the edges live from the phis code reads itself) when
`read_phis` and `kept_reads` showed no kept read. But a guarded write read only as a later join's
argument reaches its kept phi through `kept_chain` inside the first walk, which neither shows: the
kept phi's edge with no form then counted as direct, the join was given up in every lane, and the
lanes that kept a real value stored 0 with no refusal (#153's review: `P1 -> W -> P2 -> store`
stored `[2, 0 x15, 0 x16]` for `[2, 7 x15, 0 x16]`). The second walk now always runs. Swept
against `dev` 177ffd8a with the lighting runs' switches, on the quick sample and the 1,930 kept
shaders above: no output changes, so none of the 362 changed outputs was this case. Test: `split_wave_tests::a_guarded_write_kept_through_a_second_join_keeps_its_lanes_values`.

#### Which lanes read a kept value (#135)

On the 21,574-shader world corpus, #52 refused 1,421 programs that translated before it (1,194 "the
first half of an interpolation"; the rest lane masks, descriptors and others, each the reason a
kept value had no form). Switching the guarded-write rule off locally gave back 1,416 of them (1,410
with the same output as before #52); the other 5 are #52's own first-lane decisions (two title
barriers, two lane-mask/data joins, one opaque lane mask). The rule was right that lanes outside a
guard read what they hold, but it asked about too many lanes in three places:

* **The guard.** A link of the chain stood for the lanes outside the writer's EXEC. EXEC's lane
  mask also holds how a lane got there (a loop's mask of lanes still waiting, a branch's
  condition), so lanes that never reached the write looked as if they kept the old value. In
  the lowering a guarded write is `select(guard, new, old)` with the structuriser's condition
  beyond reaching the instruction (`Structured::guards`, `Lower::guard`). A lane that reads the
  result reached the write, so it keeps the old value only where that condition fails. Each link
  now records it too (`Kept::guard`, when the write's guard is the one `Lower::guard` made last;
  unknown otherwise, as for DPP), beside EXEC.
* **The reader's block.** A lane that runs an instruction reading only its own lanes
  (`exec_reader`) has reached the instruction's block, so what holds in every lane entering it
  (`Structured::reach`) holds in the reader. After a waterfall loop (`v_readfirstlane_b32`,
  `v_cmpx_eq`, `s_andn2_wrexec`, back) that says a lane left on a pass whose compare held, the
  pass that wrote the register. Not under console flow, where every lane goes the wave's way, and
  not for a reader of other lanes (DPP, lane reads), which may read a lane that never got there.
* **The kept phi's edges.** `read_kept` marked a kept phi read in every lane, and `live_edges`
  followed a kept phi with only the facts of the edge it came in on. An edge no keeping lane
  takes then looked read: typically the `s_cbranch_execz` edge past an if's then arm, which only
  lanes outside the then arm take, while the else arm's write keeps the join in the then arm's
  lanes only. The first half of an interpolation left on that edge then refused the join. Both now
  carry what holds in the keeping lanes into the walk (`Lower::kept_reads`, `kept_chain`).

Measured on the world corpus (dev 3926a6a4 against this change, all 21,574 containers): 1,031
newly translated, no regressions. 1,005 of them give the same output as before #52. Of the other
26, 18 are #52's intended reading of kept values (a kept join now gives its lanes their value, not
0; with the kept phis not followed they give the pre-#52 output), 2 changed through #52's other
parts (the same output as `dev` with the guarded-write rule off), and 6 are a later retry of the
same shader translating where the first form still refuses ("barycentrics read directly"). 77
programs that translated on `dev` give the pre-#52 output again: #52 made a kept phi's edge live
that no keeping lane takes. The 2,352-shader setup corpus: 1 newly translated
(`pixel_fe42de34222ba196`, one of #52's 7), nothing else changed.

Still refused: 390 of the 1,421. 5 are #52's first-lane decisions above. The other 385 are kept
values with no form that this change does not show unread:

* **Read by other lanes (101).** A DPP read (`quad_perm`, the derivatives' differences) reads a
  neighbour that may not have taken the write. Per-lane facts say nothing about that lane, so the
  read stays as #52 made it. A first version applied them anyway and translated these.
* **Helper lanes reading a first half.** A pixel program samples or loads under the exact mask
  (`s_and_saveexec` with the mask saved before `s_wqm`, or `s_mov exec, sN`) in whole-quad code,
  even in a waterfall loop, so helper lanes keep the register's old value, a first interpolation
  half, and a later whole-quad instruction reads it there (seen in `04d356e8535c3513` and
  `044f6f39140cf310`; before the DPP change above, 155 of 284 left failed at a sample or load). On
  the console they read the partial interpolation; before #52 we gave them 0. Only derivatives
  see helper lanes, but the read is real: translating it needs the first half as a value, not a
  looser check.
* The rest have not been taken apart one by one.

Tests: `lower::tests::a_kept_join_is_read_only_along_the_edges_its_lanes_take`,
`a_narrower_reader_reads_a_kept_join_only_in_its_lanes`, `a_waterfall_loops_lanes_leave_it_written`
(each translates here and is refused on `dev`; each has a variant that keeps a value with no form
in a lane that reads it, or reads other lanes, and stays refused).

### A lane mask read after a loop its lanes leave apart

Per-lane control flow lets each lane leave a loop at its own pass, with every value as its own
last pass left it. A lane mask the loop writes, read after it, is then wrong in two ways:

* **Read as data,** its ballot is taken in the loop, over the lanes still looping at that pass,
  not the console's final register.
* **Read as a lane's own bit,** it is right only if later passes leave a departed lane's bit
  alone. The compiler's masks do: gathered exits (`s_or s, s, vcc`) and masks merged under EXEC.
  A mask recomputed from EXEC (`s_not s, exec`) or a fresh compare does not: on Metal, lane 0
  read 0 where the console gives 1.

`Lower::left_loop_mask` refuses those reads outside console flow with "a lane mask read after a
loop its lanes leave at different passes". These are the loops with a per-lane exit
(`lane_loops`), read from outside, as data, by `v_cndmask` or a carry-in, as EXEC (an
instruction's guard) or as a per-lane branch's condition:

* a ballot taken in such a loop;
* any read of a mask whose bit can change in a lane that has left (`left_bit`). A loop header's
  join keeps the bit when its back edges bring it back unchanged, taking the join's own as kept
  on the way round (`s_or s, s, exec` gathers).

Whether the mask comes from the loop is asked of its atoms and of the register's own making,
through scalar instructions and joins of lane masks after the loop (`made_in_loop`). The atoms
alone miss `~EXEC` made EXEC after the loop: per lane its bit from the lane's last pass is 0, so
the structuriser folds it to no lane, and on Metal no lane wrote where the console's early
leavers do. Two limits keep this to the loop's lane masks; without them, 28 more programs of
the corpus below were refused for no lane mask of the loop's:

* scalar data and SCC are not followed (2 of them: a mask `s_cselect` makes from a compare of a
  counter the loop counts);
* a join on the loop's exits is read through the edges out of the loop, each lane leaving along
  one, and joins further on are taken as kept (26 of them: a register the loop wrote, joined
  far down the program with its other uses before its use as a mask).

A ballot of a mask made after the loop (a copy) is taken where every lane is, of each lane's own
bit, so it stands when those bits are kept. Console flow and lockstep leave loops wave-wide, so a
wave64 group of one console wave is retried with console flow (`console::retry_reason`), and a
wave32 compute program with lockstep (`lockstep::fits`), and both read the console's value.

* **guess:** in a lane outside EXEC, a VALU instruction's mask result (a compare's bit, a carry) is
  0. This is the RDNA 2 ISA's reading for compares (VOPC), taken here for carries too.
* A lane read (`v_readlane_b32`, `v_readfirstlane_b32`) writes the same value in every lane,
  outside EXEC too, so it is no such result (#147). A spill read back (`restored`) has the bit of
  the SGPR spilled; any other lane read is not known. Before, both were taken as 0. So `~EXEC`
  spilled, read back and gathered (`s_or s8, s8, s10`) in the loop was taken as kept, and on
  Metal every lane read 0 where the console gives 1 to the lanes that left before the last pass.
  The gathered exits spilled and read back were refused, though a lane that has left keeps its
  bit; they now translate on the fast path.

Tests: `lower::tests::a_mask_read_after_a_loop_its_lanes_leave_apart_is_refused` (refused as
data; translated with EXEC put back from the gathered mask, for a copy after the loop, and for a
uniform exit; refused for `~EXEC` made EXEC, and for `~EXEC` joined at a loop of two exits,
which the first version translated). On Metal, `split_wave_tests`:

* `a_mask_a_loop_lanes_leave_apart_writes_read_after_it_is_the_waves`: a 32-lane wave, retried
  with lockstep. The ballot reads every lane (on `dev` 133ee878 each lane read the lanes still
  looping at its own last pass) and `~EXEC`'s bit is 0 only in the last pass's lanes. The
  gathered mask's own bit stays on the fast path and reads 1 in every lane.
* `a_mask_a_loop_lanes_leave_apart_writes_is_the_waves_after_it_in_console_flow`: wave64, 64
  threads. Each lane's bit of `~EXEC` read 0 on `dev`.
* `a_mask_a_loop_lanes_leave_apart_writes_made_exec_after_it_is_the_waves`: `~EXEC` made EXEC
  after the loop, 32 lanes, retried with lockstep: the lanes that left early write. No lane
  wrote before (found in review of the first version, which checked only data, `v_cndmask` and
  carry-in reads).
* `a_mask_read_back_from_a_spill_in_a_loop_lanes_leave_apart_is_the_waves` (#147): `~EXEC`
  read back and gathered, retried with lockstep, reads 1 in the lanes that left before the last
  pass (0 in every lane before); the gathered exits read back stay on the fast path and read 1.
  Translator test: `lower::tests::a_mask_restored_from_a_spill_in_a_loop_its_lanes_leave_apart_is_the_spilled_ones`.

### 16-bit accesses at a dword's last byte

6be6ab39 made `global_load_ushort`/`sshort` and `buffer_load_ushort`/`sshort` through a raw view
read the next dword for a half at byte address `& 3 == 3`: before, they read only the dword
holding the field's first byte, so the half lost its high byte (it read 0, or the sign of 0).
Both loads read the next dword at `+ 4` in the same view (so through the same page lookup for
title memory) and join `(w0 >> 24) | (w1 << 8)` before extending from 16 bits; byte loads and
halves at bytes 0 to 2 take the same value as before. `half_load_tests` checks them on the GPU (a
global and a buffer case, offsets 0 to 3, unsigned and signed). The other 16-bit accesses took the
field from one dword: the high byte read 0, a signed load got the wrong sign, a store dropped it.
Now:

* `ds_read_u16`/`i16` and their `_d16` and `_d16_hi` forms join the next LDS dword's low byte, or
  0 past the end of LDS (`lds_next_byte`).
* `ds_write_b16` and `_d16_hi` put the high byte in the next dword by a second pair of atomics.
  These are no-ops where the half does not straddle (`lds_next_dword`).
* Typed 16-bit formats (`format_load`, `buffer_load_format_*`/`tbuffer_load_format_*` of `16`,
  `8_8` and kin) join the next dword.
* `buffer_store_short` writes the next dword by a second pair of atomics.
* **A half at a 64 KiB title page's last byte** read (or wrote) its high byte in the pool after
  the page, which the title maps elsewhere. Global and buffer half loads, 16-bit typed loads and
  `buffer_store_short` now look up the next page for the next dword (`memory_tail` of the dword
  pair, `tail_pick`). A store's second dword goes through one view and out of bounds of the
  other, as `tail_store` does.

Cost: one more page-table lookup per 16-bit load or store through title memory, and two more
atomics per 16-bit store.

* **guess:** LDS accesses are unaligned, as `SH_MEM_CONFIG.alignment_mode = UNALIGNED` gives. The
  buffer halves already make the same guess.

Tests (Metal):

* `half_load_tests`:
  * `a_half_at_a_dwords_last_byte_reads_the_next_dword_in_an_lds_read_on_the_gpu`: offsets 0 to
    3, signed.
  * `a_half_at_a_dwords_last_byte_writes_the_next_dword_in_an_lds_store_on_the_gpu`: byte 3 and
    `_d16_hi`, bytes 0 to 2 staying in their dword, and `_d16`/`_d16_hi` reads.
* `addr_tests`, two title pages apart in the pool:
  * `a_{global,buffer,typed}_half_load_straddling_title_pages_apart_in_the_pool_*`;
  * `a_buffer_half_store_straddling_title_pages_apart_in_the_pool_*`;
  * `a_buffer_half_store_at_each_byte_of_a_dword_writes_its_two_bytes` (offsets 0 to 3, one page;
    at 3 the high byte was dropped).

### Over a shader corpus

The corpus is one headless run of 180 seconds (28 November 2026): 2,352 shaders,
setup screens and the story load. It is much smaller than the 21,579-shader world corpus of #517,
so the world's culling and light programs may not be in it. Swept with `dev` (5e9cd324, again at
b92032f5, 133ee878 and 797c35af, and last at f43f4889 after merging each) and with this change.
At f43f4889: 2,233 then 2,226 translated (#115 translates two more on both sides), nothing newly
translated, the same 56 outputs changed and the same 7 newly refused as at 133ee878. By fix, each checked by switching that fix off (at 133ee878):

| Change | Output changed | Newly refused |
| --- | --- | --- |
| First lane read | 28 compute (27 with the read exchanged or console flow retried, 1 reading EXEC's first lane in one host wave), 7 vertex (EXEC's first lane in one host wave) | 4 compute |
| Guarded write | 6 pixel (a kept join now carries its value), 1 compute (lockstep) | 1 compute, 1 pixel, 1 vertex |
| Loop mask | 3 compute (retried with console flow) | none |
| 16-bit at byte 3 | 9 compute, 2 vertex | none |

After review of the first version (51 outputs changed): the one-host-wave route changed 8 more
(`cc41e8be7814d10f` and seven vertex programs), and 3 compute programs
(`39321a95223001ed`, `77360df21e12ea43`, `9fc111d3be79364f`) translate as on `dev` again: their
first lane read's value is written with no guard before it, now uniform, where the first version
asked for the read's own EXEC or the entry EXEC and exchanged it.

The compute program the guarded write sends to lockstep, `b5938a0a42c7ede0`, changed only at
133ee878: the kept value its lanes outside the guard now read is built from a scalar joined where
lanes part, which `dev`'s fast path refuses (fe551edf) for the exact lockstep form. On `dev` those
lanes read 0 and the join was never read.

The seven newly refused programs translated to a value the change shows can be wrong:

* **First lane read, four compute programs.** A first lane read not proven uniform needs the
  console's lanes, and they then stop at another limit.
  * `4e2edbd69fe414f1` and `f44473ebe75e0047`: "a title barrier not proved exactly once on every
    group path". This is the predication retry of the read in divergent code.
  * `d44aa4cdbfb7d229` and `d6a9a11ff71e32fc`: "a register joining a lane mask and data, read as
    data", with the console's lanes.
  * Before, each host half read its own first lane. That is exact only if the value is the same
    in both halves, which the translator cannot show.
* **Guarded write, three programs.** An EXEC-respecting read outside every guard on the chain
  reaches a kept value with no form. Before, those lanes read 0.
  * `compute_5fd877ee998f6c60`: "a carry-in from an untracked mask" ("a constant lane mask"
    before 133ee878).
  * `pixel_fe42de34222ba196`: "the first half of an interpolation".
  * `vertex_880dde2fefcb14b9`: "a lane mask read as data".

A first version of the loop-mask check refused ten more programs. Six read the gathered exit mask's
own bit, and four ballot a mask made after the loop. Both are right per lane, and all ten now
translate as on `dev`, with the same output.

## A half left from a first interpolation half

Guess (`emit/lower.rs`, the export of a half): a pixel program interpolates an f16 attribute (`v_interp_p1ll_f16` into a register, `v_interp_p2_f16` reading it), then writes one half of that register with `v_fma_mixlo_f16` or `v_fma_mixhi_f16`, and a compressed colour export (`exp ... compr`) sends both halves. The other half still holds part of the first half's partial f32 result, which the host never forms (it interpolates in one step), so these programs were refused as "the first half of an interpolation". That half is exported as 0: it is the low or high bits of a partial interpolation, no colour a program means, so the channel is one the target ignores or the title does not read. On the corpus of `dev` 61a3004b this translates 63 of the 85 pixel programs refused so; the other 22 carry such a register through a join, which still refuses.

## Indexed rectangle lists of one rectangle (#13)

The host drew no indexed rectangle list (topology 17). Indexed expansion needs the three indices
of each rectangle, and a strip's vertex program only has a vertex ID. `BAREMETAL_TRACE_RECTS=1`
named the ones a world run still dropped (369 in a 480 s run, 128 of them in world frames):
one vertex and pixel program pair. Every draw was an `ExecuteIndirect` of one record: 4 indices,
0 to 1,620 instances, first index 0, base vertex 0. The bound index buffer held 8 bytes, the
16-bit indices `[0, 1, 2, 3]`. The vertex program reads its stage-in corner attribute and picks
its tile from a buffer by its instance ID. It never reads its vertex ID.

Such a draw is instances of the index buffer's one rectangle. When the bound index buffer holds 3
to 5 indices counting up from 0 (`glue::one_rect_indices`), the host makes the strip pipeline's
one-rectangle variant (`Graphics::one_rect`). Its vertex streams use Metal's constant step
function, so every instance reads the same three corners, and the instance ID is the console's.
A direct draw becomes `(4, instances, 0, first instance)`. An indirect record goes to the gate as
`DrawCall::InstancedRect` (kind 5), which writes the same words from the record on the GPU.

* A record of more than one rectangle (over 5 indices), or one that does not start at vertex 0
  (first index plus base vertex), draws nothing. The host cannot index such a draw, and the
  record is only known on the GPU. A direct draw like that is still dropped.
* Guess: an index buffer that holds anything else stays dropped. Drawing it would need the
  vertex program to read its indices.
* Shortcut: the one-rectangle variant's console vertex IDs are still the strip's,
  `3 * instance + corner`. The title's program of these draws does not read them.
* Guessed pipelines too (#14): a program that fetches its corners from the vertex buffer itself
  (no input layout) gets a guessed state whose streams are the bound strides times three, one
  rectangle an instance. Until #14 the one-rectangle variant made only a described strip's
  streams constant, so a guessed one still read instance `i`'s corners 60 bytes further along,
  past the buffer's one rectangle: parallelograms and triangles of junk corners, drawn tile by
  tile. In the prison walk this was the tiled draw (vertex `7cfab2bc54b2fc59`, records
  `[4, N, 0, 0, 0]`) that blends a half-resolution texture into HDR: the "blocks" of old content.

## Gates of a pass together (#23)

Every `ExecuteIndirect` record goes through a gate before it runs (docs/native-host.md, "ExecuteIndirect").
A pass's gates write into one buffer, a record every 40 bytes (`Metal::gate_buffer`), and a render pass's
records are all gated by one dispatch of a thread a record (`Metal::encode_gates`, kernel `gates`): it reads a
table of the count words' and the records' GPU addresses, so the pass names their buffers and binds none. A
compute pass's records are still gated one by one, each just before its dispatch: an earlier dispatch of the
pass may write a later one's record. A world frame gates about 4,700 records, nearly all of them mesh draws;
while each had a buffer and a dispatch of its own, the gates were 13.3 ms of a frame's 25.2 ms of encoding
under the host lock (2.8 us a record, most of it the buffer); they are 1.0 ms of 12.0 ms now.

## GPU time by program, and a named program's compute root (#23, #54)

Two diagnostics of the native host, off by default.

`BAREMETAL_PASS_TIMING_BY_PROGRAM=1`, with `BAREMETAL_PASS_TIMING=1` (docs/native-host.md): a compute pass
ends where the program changes (`NativeHost::execute`), so each compute key of the `pass timing` line is one
program's consecutive dispatches and the line ranks programs. A world frame's twelve longest passes were all
compute passes of up to 1,241 dispatches of two dozen programs, which a pass's time does not tell apart. It
makes more passes, each ordered after the one before by the queue's fence: read the ranking and not the frame
rate of such a run (GPU busy went from 89 to 107 ms a frame with it).

`BAREMETAL_TRACE_ROOT_MEMORY=<hash>,...` (docs/native-host.md) also logs the compute root of the first 400
direct dispatches of those programs (`compute root`, a line a parameter): constants, a table's first entry,
and for a root view its title address, whether a pool maps it and its first eight dwords as title memory
holds them when the dispatch is recorded (the GPU reads them later). The ray-tracing structure builder's
programs take title addresses in root views and name no table view, so the pass trace lists nothing for them.

What they found on an M5 Pro (Series S, 28 November). In the base mode no program stands out: about 1,500
program runs a frame, the longest 6.5 ms, the first three 16 ms of 90. With `BAREMETAL_BVH_BUILDER=1` a frame
goes from 248 to 614 ms and GPU time from 107 to 530 ms, 81 % of it in the 12 to 16 `dispatch[128,1,1]` a frame
of one 61-instruction program, compute `c42a31951201f9a0`: a strided copy of `(dword at source + 4) * 64 + 64`
bytes from root view 0 to root view 1, each lane looping. With a count it copies exactly and costs microseconds;
where that dword is huge every lane runs to the loop limit (`LOOP_LIMIT`, 2^14 passes): 22 ms a dispatch in a
test of the real container, 39 ms in the game. In the game source and destination are the same buffer, and in
the steady state half of the dispatches find a huge dword there (a value like a finished node's child pointer
where a count is expected). What gives the console a count there is not known; skipping the program
(`BAREMETAL_SKIP_PIPELINES`) brings GPU time back to 114 ms a frame.

## A lookup that never ends: a job holds a freed object (#9)

About 2 to 4 minutes into the world, or at world entry when a save loads, a title job thread spins
for good in the title's object lookup (image+0x50eb80f..0x50eb9d8), the job that empties the table
waits for it, and the main thread waits behind that job. The lookup probes an open-addressing
table in groups and has no exit for a handle that is in no group. It rebuilds the handle from the
object pointer: pool slot, pool id (bits 17 to 21) and the generation the pool's array holds now
(bits 22 up). The objects the spinners hold are pool-4 objects freed after they went into the table,
so the rebuilt handle (generation + 1) is never found. Since the hang watchdog is patched off
(`hang_watchdog`), the run no longer ends with the watchdog's fault: the picture stops.

- **`BAREMETAL_TRACE_SPIN=<ms>`** (off by default; on macOS): samples every title thread's `rip`
  at that interval (a bad number: 1000). A thread inside a known endless loop on 5 samples in a row
  is logged once, `spin: thread <id> in <site> (title image+<start>..<end>) for 5 samples of <ms> ms,
  <s> s into the run (<n> so far): <its dump line>`, and at the first one every thread's line
  follows as `spin dump: ...` (as `BAREMETAL_DUMP_THREADS` writes them). The sites are per build,
  `KnownBuild::spin_sites` in `baremetal-game` (only the object lookup so far); for an unknown build
  the switch logs that it has nothing to watch. Each sample stops each thread only for one
  `thread_get_state`. `run-summary.sh` names the first spinner under "how it ended", and
  `--compare` has a "spinning threads" row. Tests: `native::dump::tests::a_spinner_is_reported_once_per_stay_in_its_site`,
  `a_thread_spinning_in_a_site_is_found_and_a_waiting_one_is_not`.
- **The pool probe** (with `BAREMETAL_TRACE_SPIN`): for a spinner, its registers and top 256
  stack words are searched for a handle and a pool descriptor that agree, read from runs (#9) and
  not documented anywhere: the handle's slot in bits 0 to 16, pool id in 17 to 21, generation from
  22; the descriptor's slots at +0, slot stride at +8, and a pointer to 32-bit generation words at
  +0x28, one a slot, whose generation is from bit 17 and whose low 17 bits are all set for a live
  slot and a free-list link for a freed one. The probe logs `spin: thread <id> pool probe: handle
  ... the slot's generation word ... descriptor ... object ...`, and the image offsets of qwords that
  hold the descriptor's address or the generation words' address (what `BAREMETAL_WATCH_POOL`
  takes). When no register or stack word leads to a descriptor, it logs `rcx` as a handle and the
  registers, then looks for descriptors in the image or named by an image qword, then in every
  resident writable region below the end of user space (read-only mappings such as the shared
  cache are skipped), for one whose slot holds a pointer the spinner has. Numbers and addresses only. Test: `native::dump::tests::the_probe_pairs_a_handle_with_the_descriptor_whose_generation_word_agrees`.
- **`BAREMETAL_WATCH_POOL=<d|p|g><hex rva>[,<hex bytes>]`** (off by default; on macOS): an exact
  write watch on a pool's generation words (`native::pool_watch`). `d<rva>`: a descriptor at
  image+rva; `p<rva>`: an image qword pointing at a descriptor; `g<rva>`: an image qword pointing at
  the generation words; bytes default 0x20000. Every half second the address is read again and the
  watch moved if it changed (`BAREMETAL_WATCH_POOL: watching <start>..<end>`). The pages are kept
  read-only. A write to them faults; the signal handler (`seh::signal::on_signal`, before
  anything else) records the writer's registers, up to 448 words from its stack pointer (only when
  the stack pointer is inside the thread's stack, between the TEB's limit and base) and the 32-bit
  word before the store, opens the page and sets the trap flag; after the store the single-step trap
  reads the new value, closes the page and puts the trap flag back as it was. So every store into the
  range is seen, but for those another thread makes in the one instruction the page is open. Rosetta
  delivers trap-flag traps (checked on an M5 Max, macOS 26.5), but sometimes before the faulting
  store has run again; such a trap is told by `rip` still being at the store and waited past
  (counted as early traps). A reader thread unwinds each write over its copied stack and keeps the
  last six writes of each word. With `BAREMETAL_TRACE_SPIN` on, a spinner's probed generation word
  gets its history logged: `pool watch:   <s> s before: thread port <port> wrote <old> -> <new>
  (generation a -> b, live | free, link ...) from image+ [...]`. Cost: a fault and a trap per store
  to those pages (other data on them too); a masked store into them would hang Rosetta
  (`docs/macos.md`, EmulateForward), so a new kind of hang in a watched run is the watch's. Tests:
  `native::pool_watch::tests` (stores from two threads on a page of the test's, before and after
  values, the page closed after each, the spec's three forms).
- **`BAREMETAL_LOOKUP_EXIT`** (on by default for the known build; `=0` leaves the title's code as
  it is): the lookup gets the "not there" exit it lacks. Ported from maaalrey's lookup-exit patch
  in the Native-Victory-macOS fork, with the build's three offsets in `KnownBuild::lookup_exit` and the
  `int3` written through the byte-checked `resolution::write` (only where the miss path is the
  `inc eax` and the jump back to the loop head). The startup lines say `lookup exit    on at
  +0x50eb9d1 (#9)` or why not. The handler (`native::lookup_exit`, first in the exception dispatch)
  does what the miss path did, or, when the group just probed has an empty control byte (0x80),
  returns through the function's epilogue, as the function does for an object with nothing to
  draw; exits are logged (`lookup exit: a lookup met an empty entry before its handle; it returns
  (#9)`, the first eight, then at powers of two, with the handle). **Guesses**: that a group with an
  empty byte ends a probe (the insert takes the first byte with bit 7 set on the same probe
  sequence, and the job that empties the table sets every byte to 0x80; nothing was seen removing
  single entries); the register roles at the miss path (`eax` the group, `rdx` the table, `rcx` the
  handle) and that the epilogue sets no value the caller reads are #565's reading of the function,
  not traced here. Not checked: what else the early return leaves out for that object in that
  frame. This is a host policy, not console behaviour. Tests: `native::lookup_exit::tests`.
- **Seen on an M5 Max (64 GB, macOS 26.5, Series X, warm cache), 28 November.** Without changes, a
  new game and two save loads that reached the world ran to their limits (900 and 840 s, 1,000 to
  2,500 world frames at 0.8 to 3.8 fps) with no spinner. With `BAREMETAL_SKIP_PIPELINES=6a04b371a8e26853,7de0f9db96ddd295`
  (derz92's lead on #456: two compute programs that run as long chains in the world), 2 of 4 new
  games froze, at 276 and 300 s, frames ~3,116 and ~4,056, with the chain of #456 (spinner image+
  [50eb82c, 31962, 317fd, 25d801b, 221c29c, 2215eca]; the job that empties the table at 55bfc39;
  the main thread at 509898d). One spinner's `rcx` was a pool-4 handle, slot 0x5cf, generation 6;
  neither its registers and stack nor the image led to the pool descriptor (it is further away; the
  memory search was added after). So the order of a free and a job is what differs, and dropping
  GPU work makes it worse here too. **Not known**: which host behaviour lets the free run ahead
  (suspects in #456: priority and affinity calls the host ignores, the XAsync and thread-pool
  order, early GPU completion such as `GetFrameStatistics` answering "flipped now"). No import of
  the title is unimplemented (`--list-imports`: 0 stubbed), so a stub returning 0 is ruled out.

## How full a pool is: the "Building" pool (#28)

The title's pool allocator reaches an `int3` (`image+0x5149aec`) when a pool's free list is empty.
#28 has the "Building" pool (224-byte slots, 22,500 of them) run out after a few hundred world
frames. Which of slow frames, a leak, or slots that come back only after GPU work has finished
explains it needs the pool's use over time; the trap's address alone does not name the pool.
All of it is in `native::pool_trace` and logs numbers and addresses only.

- **`BAREMETAL_FIND_POOL=<slot bytes>,<slots>`** (off by default; with `BAREMETAL_STEP_OVER=pool`,
  which steps over the trap): at the first pool trap, the trapping thread's registers and top 256
  stack words are copied and another thread looks for the pool by those two numbers (decimal or
  `0x` hex; `224,22500` for Building): a 128-byte window holding both as 32-bit words, at an address a
  register or stack word holds, one pointer further, in the image itself, or at an address an image
  qword holds (seconds, once). Each window: `pool find: <at> (<how it was reached>): slot size at
  +<off>, slot count at +<off>; words [<32 hex words>]; image qwords holding its address at image+
  [...]`, at most 24, after a line with the count and the time taken. The image offsets are what
  `BAREMETAL_TRACE_POOL_FIELDS` takes as `p<rva>`. The same trap also logs descriptors of #9's shape
  (slots at +0, stride at +8, generation words through +0x28) among the registers and stack, with
  their live slots (`pool trace: descriptor ...`). On 1.0.2.1 the Building pool is not among those
  (one run: the only match had a 52-byte stride).
- **`BAREMETAL_TRACE_POOL_FIELDS=<d|p><hex rva>[,<seconds>]`** (off by default): every `seconds`
  (default 5, at least 0.1) the first 32 words of the structure at image+rva (`d`) or at the address the
  image qword there holds (`p`), logged when they changed: `pool fields: <at>: [<hex words>], <t> s into
  the run`. The pool's layout is not known; a word that climbs as the world streams in is its count
  of slots in use.
- **`BAREMETAL_TRACE_POOL=<d|p|g><hex rva>,<slots>[,<seconds>]`** (off by default): every
  `seconds` (default 5, at least 0.1) the generation words are found as `BAREMETAL_WATCH_POOL` finds
  them (same `d|p|g` forms) and `slots` of them (1 to 131,072; 22500 for Building) are counted: `pool
  trace: <live> of <slots> live (<share>%), <free> free, highest live slot <n>, peak <live>, <t> s into
  the run`, logged when the count or the address changed. Reading 22,500 words is about 90 KB through
  `mach_vm_read_overwrite`: no stop of title threads, no page protection.
- The threads of both traces never stop (as `BAREMETAL_WATCH_POOL`'s): once started, they read until the
  process ends.
- **Found on 1.0.2.1 (M1 Max, Series S, four prologue runs):** `BAREMETAL_FIND_POOL=224,22500` finds one
  structure, the allocator's `rcx` at the trap, pointed at by `image+0xa9ec938` and `image+0xabbe7c8`. Its
  32-bit words: +0x8 slot size (`0xe0`), +0xc capacity (`0x57e4`), +0x10 the slots in use (guess: 0 when the
  pool is made, 22,500 at every trap seen). With `BAREMETAL_TRACE_POOL_FIELDS=pa9ec938,2`, one run's +0x10:
  about 8,400 at world entry, in bursts to 12,700 at about 4 minutes, 19,962 at about 6 minutes, then about
  15,000 given back within 4 s (an area unloaded) and refilled to about 8,000. No trap in that run; three others
  trapped at frames 1,767 to 1,799, before that release. So the pool is not leaking: the next area streams in
  before the previous one is released, and at a few frames a second the release can come too late. It did not
  rise when Metal began ignoring the title's work (flat for 40 s after it).
- **Two runs stayed under half full (M1 Max, Series S), one each:** guest clock at half speed after world entry
  (`BAREMETAL_CLOCK_SLOW=0.5 BAREMETAL_CLOCK_SLOW_AFTER=55`): 9,621 (43%). `BAREMETAL_ATOMIC_LOCKS=0`, about 1.7 fps:
  10,235 (45%), with 18 programs' draws dropped as well. The five runs before them trapped (0.69-0.82 fps) or peaked at
  89-99% (1.04-1.08 fps). This fits an overlap that grows with title time per frame; it is not proven.
- **Guess** (from #9's runs): a live slot's generation word has its low 17 bits all set; a free one
  holds a free-list link there. A pool whose words are all live has an empty free list.
- Tests: `native::pool_trace::tests` (counting, the switches' forms and refusals, the two-number
  window, the search one pointer further, the image search at its end, over chunk seams and around a
  page it can not read, counting over chunks, descriptors found once through the values that point at
  them).

## A held wait is broken after `BAREMETAL_HOLD_LIMIT`

Issue #10: windowed runs (M1 Max 64 GB and M3 Max 36 GB, Series X) die entering the intro
mission, at frames 799 and 807 on the M1 Max. The GPU stops reporting on a command buffer
(`never reported on by the GPU`). Queues stay held behind fences 4 to 5 signals behind, and audio
drops to 0. About 25 to 30 s later the title stops itself: it writes to address 0 at
`image+0x23cf683`. Its crash reporter then faults at `image+0x55e56f8`. Windowed runs on an M5 Max
(2026-11-28, `dev`) show the same holds without the crash: a barrier word read `now Some(0)` for
7 s with 15 segments queued behind it, and fences one to four signals behind. Nothing on the macOS
path broke a held wait: the Windows path's 10 s valve (`queue.rs`) was never ported, and
`recover_lost` pays a lost command buffer only 30 s after it was committed, by when the title's
watchdog may have fired.

Now: `Held` notes when a queue head is first found held (`hold.rs`; before, only when an item was
pushed, which counts the time it waited behind other held work). `Title::pump` breaks every head
held for `BAREMETAL_HOLD_LIMIT` seconds before testing the queues (off unless set):

- A segment's waits are dropped, so it runs at once.
- A fence wait is popped.
- A Signal or present is never broken: it is retried, and dropping it would lose a signal.

Each break is logged as an error, with what held the head and its value now. `Stats::broken`
counts the breaks. A title fence left behind by a command buffer the GPU never reports on is not
a queue head, so no break raises it. Raising it is still left to `recover_lost`, 30 s after the
commit; only the queues held behind it go on. So whether the break keeps a run past the title's
watchdog is not shown. `stuck()` (the `pending queue work or incomplete fence` warning) times heads
the same way and names fence-wait heads (`fence <key> wait for <value>, GPU at <reached>`), where
they used to show `waits []`.

The switches:

- `BAREMETAL_TRACE_HOLD=1`: on macOS, logs each queue head the moment it is first found held and the moment it goes on, at info level: `hold: queue <q> held on value wait ["<address> cmp <D3D12 comparison> ref <reference> mask <mask> now <current value>"]` (only the waits that do not hold), `hold: queue <q> held on fence <title fence> wait for <value>, GPU at <reached>`, then `hold: queue <q> released after <time> (...)`. A signal or present not queued yet (a present waiting for a drawable, which happens most frames, or a signal the backend refused) is logged only at its release, and only when it was held for 1 s or more (`... released after <time> (a signal or present not queued yet)`). Tells apart the two ways a run stalls (#10): a queue held on a value wait or a fence wait that never comes (a `held` line with no `released`), against a stall where nothing is held. Each head is reported once however many pumps find it held, so a steady run logs a pair of lines per held head.
- `BAREMETAL_HOLD_LIMIT=<seconds>`: on macOS, a queue head held this long has its wait broken, as a last resort for a run that is stuck. Off by default (unset, `0` or not a number: nothing is broken); why it is not on is below. Read when the title's device is made. Each break is an error line, `a held wait was broken after <time> (last resort, BAREMETAL_HOLD_LIMIT): queue <q>, <n> held, <what held it>`.

Host policy, not console behaviour: a console wait is never broken. A broken wait lets work run
before what it waited for, so its results may be wrong for a frame.

Why it is off by default: two 600 s headless runs into a world load on the same build (M5 Max
64 GB, Series X, 2026-11-28) went differently.

- With the break off, waits that went on by themselves were held for up to 29.6 s, while the
  GPU fell several signals behind during the load. Frames kept coming, slowly (4,345 to 4,719).
- With `BAREMETAL_HOLD_LIMIT=20`, the break fired on such a wait. It waited for a barrier word to
  reach 4347 while the word read 4346, written by work the GPU had been behind on for 24 s. The
  GPU caught up 2 s later, then the title submitted nothing more and drew no frame for the last
  five minutes.

That is one run each, but slow waits are as long as the title's own watchdog (25 to 30 s, from
the #404 reports, not from reading the title), so no limit under the watchdog is safe for every
run. Set it by hand for a run that stalls for good. Tests:

- `hold::tests::a_head_queued_behind_others_is_timed_from_when_it_is_held`
- `hold::tests::the_break_releases_an_old_value_wait_and_an_old_fence_wait`
- `hold::tests::pumped_reports_each_hold_and_release_once`
- `hold::tests::a_head_that_runs_at_once_reports_no_hold`
- `title::timer_cpu_tests::a_wait_nothing_satisfies_is_broken_after_the_limit`
- `title::timer_cpu_tests::the_hold_limit_is_off_unless_set`

Which command buffer the GPU never finishes is still open (#10).

#### `BAREMETAL_TRACE_RECORDS`: indirect work as the GPU has it at the dispatch

`BAREMETAL_TRACE_RECORDS=<hash>[,<hash>...]` (or `1` for every compute program; off unless set;
`native::rec_trace`): for each indirect compute dispatch, including those the host drops for
want of a host pipeline, the host copies the first record (3 dwords) and the count dword, if
there is one, on the GPU in queue order right before the dispatch. It reads them back two
presents later and counts by program and state (`ran` or `dropped`): runs, runs with no groups,
groups (a count of 0 makes none). Every 64 presents one line `BAREMETAL_TRACE_RECORDS at present
<n>: <hash> <state> runs N zero N groups N | ...`, largest first (160 at most). Records read when
the frame is done (`BAREMETAL_TRACE_INDIRECT_GPU`, the flow trace) miss what the title writes
again or clears later in the frame. This title clears its tiled-lighting records within the
frame, so only this trace gives their group counts. Shortcut: only the first record of a
dispatch is counted. The copies' texture starts filled with `0xFFFF_FFFF`, and a frame is read only
once none of its rows still holds that: the GPU can run seconds behind presents (a world load), and
a row read before its copy ran used to count as no groups. A frame still unwritten 120 presents
later counts those rows as `unread`; dispatches past 2,048 in a frame are counted as `over_cap`.
The line goes to the run log (`tracing`). Test: `rec_trace::tests::a_record_makes_its_groups_unless_its_count_is_zero`.

What it showed, before rows were checked for being written (so a 0 there may be a row read too
early; to measure again) on the path with console compute pipelines (`BAREMETAL_CONSOLE_COMPUTE=1`, 330 s,
2026-11-29): of about 235 dropped compute programs, four had work. `898d9c1a5605ad81` had
754,883 groups in 888 runs; `0c565c326d2764ae` and `20db23d0b37f4e9e` had 92,810 and 63,675;
`6b9a7a8c152de2d7` had 35,412. 85 of the 86 refused tiled-lighting variants that write the
427x240 lighting targets had 0 groups in that scene.

## Mesh pipeline preparation outside the recording locks (#202)

Direct and indirect mesh recording queue the first Metal mesh pipeline compile during pipeline
lookup. The caller waits for the worker's completion signal with neither the title lock nor
the list lock held, using the original compile budget. It then reacquires both locks, checks
the current list state and picks up the result through the ordinary cache path. A lookup for
the same pipeline and targets can collect the request even if the frame's admission budget has
since expired. If the result is still pending, the existing policy defers the dispatch.
Repeated lookups of an already queued compile still poll without waiting. Cold mesh/pixel
linking for a described pipeline also runs after both locks are released when the frame has
budget left. The in-memory result, including a refusal, is keyed by the immutable digests of
the two shader containers. Recording resumes against the current pipeline and targets.

## Method tables checked against the GDK reference (#40)

Every command list, queue and device slot we bind was compared, by a script over the 2026.10
reference's function tables (each interface's whole table, nested parent tables included), with
the method the reference has there. All match:

* **List and queue layouts.** The reference's tables are the title's *newer* layouts. The two
  methods the newer layouts have in front of the rest are InsertGpuMarker and InsertTimingMarker:
  after EndEvent, so just before ExecuteIndirect in a list and just before Signal in a queue. That
  is the "every slot from 0x1d8 (list) / 0x70 (queue) on is two later" rule (`list::newer_slot`).
  Every list and queue slot of the older layout names the right method once those two are
  taken out. For example, 0x408/0x410 are SyncTopOfPipeX/SyncBottomOfPipeX, 0x448 is ResetX, 0xe8 is
  CopyPageMappingsBatchX and 0x108 is ExecuteCommandLists2X.
* **Newer-only list slots.** 0x470, `(u64)` from the state flush, is OMSetSampleMaskX (a quad
  sample mask, ignored). The title calls the enhanced barrier at 0x490 and the upload allocator at
  0x4a0. The reference has Barrier at 0x488 and AllocateFromCommandAllocatorX at 0x498, so the
  title's layout has one method more somewhere between 0x478 and 0x488. Guess: its
  OMSetFrontAndBackStencilRef is then 0x498, which is not bound (a call logs as a missing method).
* **Device.** Every bound slot matches. 0x1b8 is CreateDerivedGraphicsPipelineStateX, 0x428 is
  CreatePlacedResourceX1, and the two console pipeline methods are DeserializeGraphicsPipelineStateX
  (0x1c8) and DeserializeComputePipelineStateX (0x218).
* **The deserialized pipeline descriptions** (`pipeline::create_unread_1c8`, `create_compute_pieces`).
  Both start with the root signature, then (pointer, size) pairs: the packet (the register image),
  its metadata, then code and metadata per hardware stage.
  * Compute has CS only (0x48 bytes in all).
  * Graphics has seven stages in this order: PS (pairs 2/3), VS (4/5), GS (6/7), ES (8/9), HS (10/11),
    LS (12/13), FS (14/15), 0x108 bytes in all. The guessed path's "vertex shader is pair 4/5, or 6/7
    when that is empty" is VS or GS: GFX10 runs vertex work in the GS stage as an NGG primitive
    shader.
  * Not read yet: ES, HS, LS and FS. A pipeline with HS or LS pieces is tessellated and is drawn
    without its hull and domain work. `BAREMETAL_TRACE_KIT=1` names them (`graphics stages not
    read:`), so a run counts such pipelines before we decide to refuse them.
* **Derived pipelines (device 0x1b8).** The records are the reference's derived state descriptions:
  tags 0 depth-stencil, 1 rasterizer, 2 blend, 3 sample mask, 4 pixel shader options, 5
  depth-stencil options, 6 shader limits, 7 tessellation parameters. Only 0 to 2 are applied; the
  title's tag 5 (seen with depth records) is ignored (shortcut), so back-face stencil masks and the
  pipeline's stencil reference values are not used. What a call leaves out stays the base
  pipeline's state, which is what `variant::create_variant` does.
* **Shader metadata.** The GDK's precompiled sample shaders come with the compiler's listing of
  their metadata. Its used-resource entries have the fields our 0x41 records are read as, in the
  same order (resource type, root type, table offset, descriptor dwords, lower bound, user-data
  dword, root slot), then a stride and a dynamic-index flag. In it, a 16-dword root constant
  starts at user-data dword 8 and the vertex program reads it from s8 to s23: a constant's dwords
  are consecutive user SGPRs from its record's dword (until now a guess, "Compute root
  constants"). The pixel program there has 25 user SGPRs (`SPI_SHADER_PGM_RSRC2_PS` 50, the
  field in bits 1-5) and moves s25 into M0: the primitive mask is the SGPR after the user SGPRs,
  as the guessed path assumes ("Pixel user SGPRs"). Its descriptor table is one user SGPR (s24)
  that the code pairs with a zero high half. Where these sit in the title's register image is
  still from observed values, not the reference.

## Why table entries are mirrored again (#15)

`BAREMETAL_TRACE_DESCRIPTORS=1` has always counted as changed the entries `NativeHost::remirror_tables` mirrors again, and those are not only records the title rewrote. An entry is current when its 12 bytes are its stamp's (what it last mirrored) and the stamp still holds (`stamp_current`): the title memory's mappings are the ones it was made under, and the resource its view names has not changed. Any pool or mapping change (`PoolTable::generation`) makes every stamp stale at its next check, and a resource change anywhere (`resources_epoch`) makes stale the stamps of views that name no single resource (address-only views, UAVs with a counter, samplers); a view of one texture or buffer is checked against that resource's version alone. So the same bytes can be mirrored again many times, and "all 16 records of a table changed" between two draws of one submission does not show a rewrite by itself.

The trace now says why (`descriptor_trace::Why`), one cause an entry, the first that holds: `unreadable` (the record could not be read: the check saw zeros), `after unreadable` (the next attempt after an unreadable one, when it finds the entry as that attempt left it: compared with the zeros that check saw, as its attempt put off or as its stamp, so whether the title wrote meanwhile is not known; without it, such an entry counted as `bytes` once its page was readable again, written or not; what the unreadable attempt left is kept by the heap, one an entry, until that next attempt or until the heap goes), `bytes` (they differ from the last attempt put off or, with none pending, from the stamp), `first` (no stamp and no attempt pending at this check: never mirrored, or the stamp was dropped), `retry` (the same bytes as an attempt put off), `mapping`, `resource`, `epoch` (a view that names no single resource, after a resource change elsewhere) and `unknown` (the stamp looks current; not seen on the paths here). The `descriptor remirror` line gives the causes of all the entries mirrored again (`why: ..`), how the attempts ended (`mirrors: .. made, .. put off, .. failed`), the records that could not be read (`reads failed`, mirrored again or not: an unreadable record of an entry never mirrored reads as zeros and is passed over), and, among the tables a submission checked again, those it skipped as clean (no record read) and the causes and outcomes of their entries. Each attempt has one cause and one outcome, and the causes add up to the changed count. They count attempts, not title writes: the general mirror drops the stamp before it works, so an entry whose mirror fails is attempted again at later checks as `first`, or as `retry` when an unmapped buffer left an attempt pending; the failed count says how many attempts failed. A summary taken while a submission is being prepared keeps that submission's tables, so a table it checks again after the summary is still a repeat. Off, nothing more is done: the causes are worked out only with the switch on, for the entries found changed, before they are mirrored. Tests: `descriptor_trace::tests::why_names_the_first_cause_that_holds`, `every_entry_mirrored_again_has_one_cause_and_the_causes_add_up`, `a_summary_taken_during_a_submission_keeps_its_tables`, `a_capture_counts_the_hooks_of_its_own_thread` (the counts a test captures on its thread, on every target), `what_an_unreadable_attempt_left_is_known_at_the_next_attempt`, `host::mirror_tests::an_entry_mirrored_again_is_counted_by_what_moved`, `the_trace_counts_each_attempt_once_with_its_cause_and_its_outcome` (through `remirror_tables`: first, mapping, a failed attempt and its retry, a repeat skipped as clean and one after a remap), `record_loads_follow_the_heaps_memory` (an unreadable record), and `the_check_after_an_unreadable_record_is_not_taken_for_new_bytes` (a page taken away and given back, its record not written: `unreadable`, then `after unreadable`, not `bytes`).

**Past the shaders' bound (#15).** A check covers `max(16, n)` entries of each bound table (`table_span`), `n` the translator's `table_entries` for its root slot; the 16 is a floor older than that metadata. To measure what checking only as far as the shaders can read would save, the same line also gives `past the shaders' bound: .. tables, .. entries checked, .. mirror attempts, .. needed by nothing else in their submission, .. undetermined (.. of them only for descriptors read as data)`. Only resource tables whose shader stages are all known count (`descriptor_trace::known_reach`): each stage's resource-heap reads statically bounded (`StageHeapAccess::unbounded` false for `Binding::heap_access` and the pixel stage's; `Binding::heap` is not the test, since a view taken from the heap at a fixed index sets it too), none reading descriptors as data (the view addresses, whose entries the metadata doesn't place), and not a mesh program split into passes the binding doesn't describe (`Binding::split_mesh`). Their bound is one past the furthest entry of the table a stage takes a view from or the translator counted, 0 for a table no stage reads. After the clean skip, the line counts those tables, their entries checked past the bound and the mirror attempts among them (made, put off or failed). At the end of each submission (`NativeHost::execute`), each such attempt is needed if a table bound in that submission needs its entry (up to its bound when its stages are known, even past what its check covers, else all it checks; skipped as clean or not) or a stage takes a view at that fixed heap index. Otherwise, on a heap bound at a draw or dispatch whose stages are not all known, or that has no binding, it is undetermined: such a shader may read any entry, even one past its own table's checked range at an index it computes, which another table's check may be what keeps current. Otherwise it is needed by nothing else in its submission. The figure in brackets counts the undetermined attempts on heaps whose only stages not known read descriptors as data, their reads otherwise bounded: what placing the view-address reads in the shaders' metadata would settle. A summary taken during a preparation keeps the submission's needs. Needs of later submissions are not seen: an entry mirrored past a bound stays current, so part of `needed by nothing else` can be work a narrower check would only move to a later submission. A low count says there is little to save (with few undetermined); a high one has to be checked against the mirrors made with and without a narrower check over the same work. The other users of the same span (typed views, depth twins, the pass trace's notes) are not measured either. Nothing changes what is checked or mirrored. Off, nothing is kept: one more read of the switch per draw or dispatch. Tests: `descriptor_trace::tests::the_reach_of_a_table_is_known_only_when_every_stage_is`, `an_attempt_past_a_bound_is_unneeded_unless_its_submission_needs_it`, `a_summary_taken_during_a_submission_keeps_what_it_needs`, `the_hooks_keep_nothing_with_the_trace_off`, `host::mirror_tests::entries_past_the_shaders_bound_are_counted_with_what_else_needs_them` (through `remirror_tables`: a table alone, 14 entries past a bound of 2, all unneeded; a table that needs its last four, 10, before or after it; a table whose shader reads further than its check, 7 of 12; a draw whose shader computes its indices, the 6 it doesn't cover undetermined; a covering table and a draw reading descriptors as data, 10 undetermined, all for that; another heap's table, no cover), `a_table_skipped_as_clean_still_needs_its_entries`, `prepared_dispatches_and_draws_feed_the_trace_their_tables_and_heap_reads` (through `prep`, with the dispatch or the draw as the unknown one), `the_trace_off_keeps_nothing_of_what_a_submission_needs`, the split-mesh pipelines of `mesh_tests` (`Binding::split_mesh` as built), and `native::tests::heap_tests::a_view_taken_from_the_heap_at_a_fixed_index_is_needed_and_leaves_its_reads_bounded` (the metadata of a translated program that takes a view from the heap at index 1).

## Wave index in bits 20-24 of the thread-group info SGPR (#67)

Guess (`emit/lower.rs`, `Input::GroupInfo`): the compute system SGPR `COMPUTE_PGM_RSRC2` bit 10 enables (`TG_SIZE`; see [native-host.md](native-host.md), "Thread-group info SGPR") placed the group's console wave count in bits 0-5 and the wave's index in bits 6-11 (RADV's pre-GFX10 reading), leaving bits 12-31 zero. Across the 48 translated compute programs in the 40,645-shader corpus that read `TG_SIZE`, the 47 Wave64 programs mask bits 6-11 (`s_and_b32 s, tg_size, 0xfc0`, giving `wave_id * 64` directly for `v_mbcnt_lo_u32_b32` / `v_mbcnt_hi_u32_b32`), whereas the Wave32 program `77e145c1726c0912` extracts the wave's 5-bit index in the group from GFX10's `TG_SIZE` field in bits 20-24 (`s_bfe_u32 s, tg_size, 0x00050014`) and combines `(wave_id << 5) | lane_id` (`v_mbcnt_lo_u32_b32`) to address per-thread LDS slots across `s_barrier`. `Input::GroupInfo` now writes the wave's index in bits 20-24 (`w << 20`) as well as bits 6-11 (`w << 6`), with the wave count in bits 0-5.

In the opening interior room, `77e145c1726c0912` (`8x8x1` threads, Wave32, two waves per group, `160x90` groups) is the Performance-mode TAA resolve: it stages a `10x10` neighbourhood tile (`100` texels) into LDS before `s_barrier`, with wave 0 writing slots `0..31` and `64..95` and wave 1 (`wave_id = 1`) writing slots `32..63` and `96..99`. With bits 20-24 zero, wave 1 read `wave_id = 0`, overwrote wave 0's LDS slots, and left `LDS[32..63]` and `LDS[96..99]` zero. Threads `26..33` (`8` of `64` pixels in every lit `8x8` tile) wrote `0.0` every frame (`zero_t26..33 = 1.000` across `6,021` lit tiles, against `0.002` for the other `56` threads), bleeding a fixed tile pattern and ~33 % luma loss (`0.0247 -> 0.0162`) into the TAA history (`TAA_WR:1.17` / `1.20`).

* **Metal value test:** `tile_wave_tests::wave32_group_info_bits_20_to_24_keep_two_waves_apart_in_lds` runs an `8x8x1` Wave32 compute group reading `TG_SIZE` bits 20-24, 6-10 and 0-5 plus `v_mbcnt_lo_u32_b32` across `s_barrier` in LDS (`[1000 + g*64 + tid, 1000 + g*64 + (63 - tid), (2 << 16) | (wave << 8) | wave]` for all `64` threads; fails without bits 20-24).
* **Corpus sweep (`64e8e366` -> `HEAD`, 40,645 distinct containers):** `38,084` translated, `2,561` refused, `0` regressions, `0` newly translated, `0` changed refusal reasons, and `48` changed outputs (every translated compute program reading `Input::GroupInfo`, including `77e145c1726c0912`).
* **In-game check** (28 November, M5 Pro 48 GB, Series S, `1280x720`, `BAREMETAL_RENDER_SCALE=1.0`, opening interior room): together with #43's unaligned typed-buffer views (`0x84c1dd2` `R16Uint` spatiotemporal noise read by `034d47fe13b9b33e` GTAO and `b47f609d97a8c806` GI/contact shadows, where GTAO wall shift-`(0, 0)` high-pass correlation fell from `+0.455..+0.570` to `-0.039..-0.007`), `77e145c1726c0912`'s `zero_t26..33` across lit `8x8` tiles fell from `1.000` (`6,021` tiles) to `0.000` (`9,427` tiles), TAA output luma matched its `RGBA16F` input (`0.0287 -> 0.0286`), and adjacent-frame high-pass correlation at shift `(0, 0)` fell from `+0.594..+0.936` (`rms` `0.0008..0.0233`) to `-0.007..+0.061` (`rms` `0.0001..0.0066`; presented swapchain `Hair` `rms` `0.0530 -> 0.0029`, `corr(0, 0)` `+0.892 -> +0.083`). The Fidelity-mode `df11dcd012cd7382` / `1702071f810bed34` path in #67 does not read `TG_SIZE` and remains open under #67.

## Switches

- `BAREMETAL_TRACE_SILENT=1`: on macOS, counts the places the host hands the GPU zeros instead of what the title asked, without dropping the command; see "Silent zeros" below. Off by default.
- `BAREMETAL_TRACE_WARM_FAILS=1`: on macOS, logs the name and Metal's error of each compute pipeline that fails in the warm-up before the title; see "Naming warm-up failures" below. Off by default.
- `BAREMETAL_MIRROR_DEFER=0`: on macOS, restore eager `TITLE` acquisition on every device descriptor creation and copy instead of queuing off-lock into `DEFERRED` (on by default, #93, #182; see [Host-lock second pass](host-lock-second-pass.md)).
- `BAREMETAL_TIMER_NONBLOCK=0`: on macOS, restore blocking `TITLE` acquisition on every 1 ms `start_timer` tick instead of `try_lock_kind` + `REFRESH_DUE` on `TitleGuard::drop` (on by default, #182).
- `BAREMETAL_CONCURRENT_COMPUTE=0`: open Metal compute encoders with `MTLDispatchType::Serial` instead of `MTLDispatchType::Concurrent` (both untimed and under `BAREMETAL_PASS_TIMING=1`). Concurrent compute is on by default (#129).
- `BAREMETAL_COMPUTE_BUFFER_BARRIERS` adds a compute wave boundary when two statically known buffer ranges overlap and either dispatch writes the range. Raw and typed views can share backing memory, so the check uses GPU byte ranges. This setting applies to concurrent compute and is on by default. Set `BAREMETAL_COMPUTE_BUFFER_BARRIERS=0` to turn it off. It fixes the white picture in #329 at no measured FPS cost.
- `BAREMETAL_COMPUTE_BATCH_GATES=0`: gate indirect compute dispatches one by one (`encode_gate`) instead of batching each barrier-free wave's records into a single `[64, 1, 1]` `encode_gates_into` dispatch. Batched wave gating is on by default (#129).
- `BAREMETAL_FENCE_ON_BARRIER=1`: replace the single per-command-buffer `MTLFence` chain in `submit_passes` with two-wave fence lists so consecutive `Compute` and `Render` passes with no title barrier between them can overlap on the GPU (`Blit` and `ClearColorRects` still fence on both sides, and consecutive `Render` passes still fence to preserve D3D12 render-target draw order). Off by default (#129).
- `BAREMETAL_STALE_JOINS=1`: a translation switch: a join of data, a mask or a spill lane with a descriptor dword that has no host value is two variables sharing a register, and the dword's edge brings 0 (a guess; see "Joins of data with a stale descriptor dword" above). Off by default (#23, #54).

## A command list's upload memory is graphics memory (#54, #23)

Command list method 0x4a0 (`list::allocate_upload`) hands the title memory the CPU writes and the GPU reads at
the same address. The title's ray-tracing structure builder puts its geometry descriptions there (32 bytes a
geometry: vertex and index buffer addresses, stride, format), and its update pass, compute `5062bc7a48e842f8`,
reads them through a root view. On macOS that memory was a `Vec` of the host heap: at `0x7f…`, above 2^40 and in
no pool, where the native host's GPU reads zeros (a root view's view pair falls back to the null view, with no
count or log). So every update pass computed from zeros: it left each structure's primitive count at 3 and its
box empty, nothing rebuilt it (0 rebuilds in a run where 32 structures were followed pass by pass), and the
builder's later programs (3df629ff, 5552dac6, f6e47efa, b0fc38d3) wrote over neighbouring structures from those
counts. The copy program `c42a31951201f9a0` then read a node's child pointer as its count and ran every lane to
the loop limit: 81 % of the GPU's time with `BAREMETAL_BVH_BUILDER=1`, and the title's access violations on
pointers overwritten with floats came only in that mode (3 of 25 runs, none of 48 without it).

Upload memory now comes from small graphics blocks (`hle::modules::xmem_blocks`, registered with
`resource::use_graphics_blocks`): size classes over 64 MiB chunks of `xmem::graphics_alloc`, below 2^40 and
pool-backed; blocks over 1 MiB get graphics memory of their own; free lists are kept outside the blocks. A list's
reset or release gives its blocks to the command allocator it recorded with, and that allocator's reset or
release frees them, as D3D12 frees a list's memory (the title resets an allocator only once the GPU has run what
was recorded with it). Freed at the list's own reset, a block was reused while held work still read it, and a
late write into it broke the free list (a host segmentation fault in the first world frame). Without graphics
blocks (no runtime registered them, or graphics memory ran out) upload memory is a host-heap `Vec` as before.

Measured on an M5 Pro, Series S, builder on, nothing skipped: world frame 614 ms to 266 ms, GPU 530 ms to 119 ms a
frame, `c42a31951201f9a0` out of the twelve longest passes, no GPU error. Tests:
`list::tests::upload_memory_is_a_graphics_block_and_is_zeroed`, `xmem_blocks::tests`.

## Host pages are never unmapped or mapped over

The title and the host share one address space, and macOS's malloc puts large blocks wherever the kernel finds room, among the title's reservations and pool bases. A run once crashed in a translator hash table on a shader-prewarm thread: its malloc block at `0x1d3f71ee0` sat in a 4 MiB hole that belonged to no region, so something had deallocated those pages. The audit found no path that plainly does this, because every release looks up its own bookkeeping first (`REGIONS`, `RESERVATIONS`, the view table). So `baremetal-platform`'s `release`, `decommit` (and through it `unmap_over`) and `PagePool::map` at a fixed address now check the range first with `mach_vm_region_recurse`. They refuse it if any region in it carries a VM tag or is a submap. Malloc, thread stacks, Metal, Rosetta and libraries tag their memory. What this module maps with `mach_vm_allocate` and `mach_vm_map` has tag 0. A refusal fails the call and prints `mem: refused <call> of <range>: <region> (VM tag N) ...` on stderr, with the `baremetal` frames of the caller for the first eight. That line names the path if it happens again. Tested in `host_heap_pages_are_never_unmapped_or_mapped_over`. Cost: one region lookup per region in the range. That is one or a few per view map, more for a release of a reservation covered by many views.

## A swap of a lane mask and data by three `s_xor_b64` (#23, #54)

32-lane world lighting programs swap two SGPR pairs by three `s_xor_b64` where one dword of a pair is a lane mask
and the other data. The swap's last XOR was taken as a copy (`Lower::xor_copies`) only when no dword was a mask;
with the mask in the low dword the instruction was lowered as a mask write and the data dword came out with no
number, refused as "a lane mask read as data" where it was read. Now each dword of that XOR is what it gives back:
the data's dword its number (exact: `(a ^ b) ^ a = b`, `crate::structure::xored_back` requires the same SSA value),
the mask's dword the structure's mask, which already follows the swap. SCC is the console's, the whole 64-bit
result's: some lane of the mask, or the data dword non-zero. With the mask in the high dword nothing changes.

In the lit world (28 November, `BAREMETAL_CONSOLE_COMPUTE=1 BAREMETAL_PAIRED_WAVES=1 BAREMETAL_STALE_JOINS=1`), the
world bound 35 refused compute programs, 21 of them for this; all 21 translate with the change. On a 333-program
corpus of world compute programs (sweep with those switches): on `dev`, 102 to 143 translated, no regression, 21 more
now refused further on for a descriptor or constant buffer descriptor read as data (the stale-join shape of #91); on
the stale-joins branch #91, 204 to 299. 27 programs that translated before (on `dev`) translate to other bytes. Programs that translated before change DXIL bytes where they had the data dword without a number,
tolerated only where nothing live reads it: a non-effect instruction that read it gave no code and now does, a phi
edge proven dead or unread got `i32 0` and now gets the true value, a read edge went through `copied_number`, the
same value built elsewhere. A review traced each path: no live read changes value. Test:
`gfx_refusal_tests::a_pair_swap_of_a_mask_and_data_gives_the_data_back_as_a_number`.

**The data's read is a read (29 November).** That case read the value the swap gives back straight from
`Lower::vals`, round `Lower::get`, so a join read only there was never put in `read_phis`. `fill_phis` fills an
unread join's edges with what they hold, and an edge with no DXIL form with 0: a join of data and a descriptor dword
with no host value, swapped through a mask's register (the first XOR is a mask to the structure, so it does not read
the data), came out as 0 on that path, silently. It now reads through `Lower::i32_of`: the join is read and refused,
naming the dword ("a dword outside the descriptor"), as any read join with such an edge is. Test:
`gfx_refusal_tests::a_swap_giving_back_a_join_reads_the_join` (translated on the fast path without the fix; now
refused on the fast path and in lockstep; with a number written over the dword first, the join of two numbers
translates and, run in lockstep's paired form, every lane stores the path's 7). Sweeps against `dev`, `gh12` (333)
and `refused-world` (55), with `BAREMETAL_CONSOLE_COMPUTE=1 BAREMETAL_PAIRED_WAVES=1`: nothing changes (151 and 17
compute programs translated, no regression, no output changed), so no program of either corpus reached that path
with an unread join.

## One scalar load of two descriptors read as data (#1)

The console compiler loads two adjacent image descriptors of a table with one `s_load_dwordx16`, then reads the second one's size bits as data (its dword 1, the load's dword 9). `Lower::load_use` mapped a load to the first descriptor that used it, so only dwords 0 to 7 got host values. Dword 9 was refused as "a descriptor's address or format read as data: a dword outside the descriptor". The table now holds, for each first dword of a load, the first descriptor the program uses there. `descriptor_data` rebuilds the fields of each (`Lower::descriptor_words`) at that descriptor's own dwords. A dword no descriptor covers is still refused as before.

Compute `7b38de48`, refused every frame in the dark room (273 dropped dispatches a run), writes 64^3 RGBA16F volumes that the room's full-screen material draws read. It now translates. Test: `lower::tests::a_load_of_two_image_descriptors_gives_each_its_own_size_fields`, which fails without the change.

Measured on 40,644 shaders (`cache40k`, the run's switches: paired waves, console compute, BVH builder), against `dev` 527d5961:
* 3 newly translated (compute: `317fb0e0`, `7b38de48`, `8561b131`), 0 regressions, 0 refused for another reason.
* 2,031 outputs changed (511 compute, 1,520 graphics). Each changed shader has a load that holds several descriptors: a probe found one in all 150 changed shaders tried, and in none of 200 unchanged ones. Before, the later descriptors' dwords had no value. These shaders translated anyway, so their output never read those dwords. The change builds those descriptors' size fields too (size queries, read-none), and nothing reads them. The host-side layout is the same in 147 of the 150. The other 3 now bind the view-address table, because their dword-0 descriptor's address words are built wherever the program reads that SGPR at all (`548dc5d4`: when a sibling at `first > 0` appeared earlier in `res.descriptors`, `load_use` previously visited only `first > 0` and skipped `first == 0`). That check predates this change and is coarse. The native host serves that table.
* Follow-up (#164): `descriptor_data` now scopes any `descriptor_words` error to that descriptor's own dwords (`first..first + 8` for an image, `first..first + 4` otherwise) instead of failing the whole load, so an unsupported sibling (such as a CBV used only by `s_buffer_load_dword`) no longer refuses a sibling SRV/UAV's size fields while reads of the failed descriptor's own dwords still report its refusal; `use_at` also filters `u32::from(first) < count` so a narrower load borrowing uses from a wider load at the same base does not build handles or size queries for descriptors past its count. Swept on 40,645 containers (`BAREMETAL_PAIRED_WAVES=1 BAREMETAL_CONSOLE_COMPUTE=1 BAREMETAL_BVH_BUILDER=1`): 0 regressions, 0 changed outputs, 0 changed refusal reasons. Tests: `lower::tests::srv_size_field_beside_cbv_in_one_load_lowers`, `lower::tests::narrower_data_load_borrowing_wider_uses_skips_descriptors_past_its_count`.
* An image and a constant buffer in one `s_load_dwordx16` (29 November). The resource pass records a CBV read by `s_buffer_load_dword` as a resource used at that scalar load, so `load_use` lists it beside the image. Its `descriptor_words` failed ("a constant buffer's descriptor read as data"; since #11 it reads the CBV's words from the view address table) and, as above, only its own dwords took that refusal: the image's size fields still lower, and the scalar load's descriptor operand is never a read as data (only a `Lower::get` of the dword is). An earlier version of this fix on another branch (`725b8f2d`) built a later descriptor only when an instruction other than an image or buffer instruction read one of its dwords, and returned the first error. A `s_buffer_load` counted as such a reader, so that version would refuse this whole program; it was not ported, `dev`'s per-descriptor scoping already covers its program (`7b38de48`). Test: `lower::tests::image_size_field_beside_cbv_in_one_load_lowers`, which fails when the error is returned for the whole load.

## `ds_append` in lockstep's paired form (#1)

In lockstep's paired form (`BAREMETAL_PAIRED_WAVES=1`), one host wave of 32 threads holds a console wave of 64 lanes: lanes n and n + 32 in thread n. `ds_append` and `ds_consume` there were refused as "ds_append or ds_consume in a console wave the host splits". The paired form now lowers them as the console does (`Lower::paired_append`). It takes the ballots of both lanes' EXEC guards and counts the valid lanes. The first host thread with a valid lane, in either half, does one atomic add (or subtract) of that count at M0 plus the offset. Every valid lane gets the old value, read from that thread. Lanes outside the guard keep their register. The console wave is the host wave, so there is no exchange and no barrier.

Compute `785aac59`, refused every frame in the dark room (223 dropped dispatches a run), writes a 768x768 BGRA8 target that the room's G-buffer and shading draws read. It now translates. Test on Metal: `split_wave_tests::ds_append_in_a_block_each_wave_enters_differently_gives_each_lane_its_own_slot`. It uses a group of two console waves where wave 0 is whole and wave 1 keeps its lanes 0 to 35. Each lane stores the old value plus its `v_mbcnt` rank, so the 100 lanes take slots 0 to 99 once each, in lane order within a wave, in either wave order. Without the change it is refused.

Measured on 40,644 shaders (`cache40k`, the run's switches), against `dev` 527d5961: 5 newly translated (compute: `3884b262`, `785aac59`, `b550dc5b`, `bda8690d`, `db6479b6`), 0 outputs changed, 0 regressions.

Follow-up (from an earlier take of the same lowering, `olima34/refuse-ds-append`): the result now goes through the guarded write, each lane under its own guard, so the lanes outside it keep their register with the usual record of what they keep (`kept`, `kept_missing`), where it was a hand-made select written to every lane (which marked the register as written everywhere). GDS is refused, as in `ds_by_m0`. `here` and `mask_ok` are set as `inst` sets them, since the paired path does not go through it. Test without the GPU: `console_tests::a_paired_append_is_one_atomic_per_console_wave` runs the paired form in the test executor (now two lanes a thread, `run_paired`): a divergent append on lanes 0-39 of each wave, and a `ds_consume` at offset 4 on lanes 40-63, where no lower lane is valid and host thread 8 leads. Each case gives one atomic per console wave, its base in every valid lane and 7 kept in the others, in both wave orders. Sweeps (`BAREMETAL_CONSOLE_COMPUTE=1 BAREMETAL_PAIRED_WAVES=1`, against `dev` d23b1864): `gh12` (333) and the lit world's refused set (55) show 0 newly translated, 0 outputs changed and 0 regressions. `docs/native-host.md`, "LDS instructions addressed by M0", has no stale refusal on `dev` and is left as it is.

## ExecuteIndirect on the native host

The prologue world load (frame ~2112) is the first place the title uses `ExecuteIndirect`. It creates five command signatures, each with one argument and no count buffer, and passes `max` 1 every time:

| Stride | Argument type | Record | Native host |
|---|---|---|---|
| 12 | 2, `DISPATCH` | `D3D12_DISPATCH_ARGUMENTS`: three group counts | `dispatchThreadgroupsWithIndirectBuffer` |
| 12 | 105, console `DISPATCH_L2` (`DISPATCH_SINGLE`) | three group counts (GDK reference, below) | as `DISPATCH`, unless its flags make them thread counts |
| 16 | 0, `DRAW` | `D3D12_DRAW_ARGUMENTS` | `drawPrimitives:indirectBuffer:` |
| 20 | 1, `DRAW_INDEXED` | `D3D12_DRAW_INDEXED_ARGUMENTS` | `drawIndexedPrimitives:...indirectBuffer:` |
| 12 | 10, `DISPATCH_MESH` | `D3D12_DISPATCH_MESH_ARGUMENTS`: three group counts | `drawMeshThreadgroupsWithIndirectBuffer` when its mesh pipeline is available (a described mesh stage of a stream pipeline, or a guessed mesh pipeline) |

The words the log prints after a plain dispatch's type (`[2, 1, 0, 0]`) are not part of its argument description; only root-constant, view and vertex-buffer arguments use them, and `DISPATCH_L2`, whose first word is its dispatch flags (0 in `[105, 0, 60000, 0]`; the 60000 is past its description).

How it runs (`signature::command`, `native::glue::execute_indirect`): each of the `max` records becomes one draw or dispatch command whose counts are the title address `arguments + offset + i * stride`. At submission that address is resolved to its pool buffer like any other (`NativeHost::resolve`), and Metal reads the record on the GPU when the command runs, so records a culling pass writes earlier in the same submission are honoured, and nothing is copied on the CPU. D3D12's draw, indexed-draw and dispatch records are word for word Metal's `MTLDrawPrimitivesIndirectArguments`, `MTLDrawIndexedPrimitivesIndirectArguments` and `MTLDispatchThreadgroupsIndirectArguments`, and Metal's base vertex and base instance semantics are D3D12's (Metal adds the base instance to `instance_id` and D3D12 does not add it to `SV_InstanceID`; the converted shader corrects for that from the draw arguments it reads, below). The converted vertex shader reads the draw's own arguments from buffer 4 (`IRRuntimeDrawParams`), so an indirect draw binds the record itself there, which is what the converter runtime's indirect `IRRuntimeDrawPrimitives` does; direct draws keep writing their counts with `setVertexBytes`. An indexed record's start index counts from the bound index buffer's address. GPU tests: `baremetal-metal` `indirect_draws_read_their_records_from_title_memory` and `indirect_dispatch_reads_its_group_counts_from_title_memory`, and `baremetal-gpu` `an_indirect_dispatch_reads_a_record_written_earlier_on_the_gpu`.

Recorded as one command (2026-11-28). The title lock trace counted ~387 executions a second in a world, ~0.3 ms each, all under the `TITLE` lock. Recording each record as its own command copied the whole list state (root arguments, targets, vertex buffers) per record, and the submission then prepared each one again (root tables mirrored, arguments translated). Now an execution is one command (`NativeList::indirect_records`) holding the first record's address, the stride and `max`. At submission the host prepares it once and expands it into `max` draws or dispatches (`NativeHost::more_records`): the same preparation, each record's own address resolved, and the count index `i` for record `i`. The GPU work is the same: one draw or dispatch per record, in order, each gated by the count as before. If record 0's address cannot be resolved the whole execution is dropped (before, only that record was); a later record that cannot be resolved is dropped alone. Tests compare the batched path with the per-record one for several record shapes: `baremetal-gpu` `batched_indirect_dispatches_write_what_one_by_one_ones_do` (strides 12 and 16, no count and counts 0 to 4), `batched_indirect_mesh_dispatches_draw_what_one_by_one_ones_do` and `batched_indirect_rectangle_lists_draw_what_one_by_one_ones_do`.

A count buffer runs too. D3D12 runs `min(count, max)` records, the count read on the GPU when the work runs. Each record still becomes one command, which also names the count's title address and its own index `i` (`NativeList::dispatch_indirect_counted`, `draw_indirect_counted`). Before it runs, `baremetal-metal` encodes a one-thread kernel (`gfx.rs`, `GATE`) that copies the record into a small buffer of its own (Metal-tracked, so what reads it waits for the write), or writes zeros there when `i` is not below the count; the indirect command then reads that buffer. A zeroed record dispatches no groups and draws no vertices. Dispatches are gated in their own compute encoder, between memory barriers, each just before it runs (an earlier dispatch of the pass may write a later one's record); draws in a compute pass encoded just before their render pass, ordered with the rest by the same fence. A pass's gates share one buffer, and a render pass's records one dispatch ("Gates of a pass together", in this file). So a count written earlier in the same submission (a culling pass) is honoured, and the CPU never reads it. Tests: `baremetal-metal` `a_count_buffer_limits_the_indirect_draws_that_run` and `a_count_buffer_limits_the_indirect_dispatches_that_run`, `baremetal-gpu` `a_count_written_earlier_on_the_gpu_limits_the_indirect_dispatches`. An indirect command buffer was the other choice; the converted shaders' argument-buffer bindings make encoding them there larger than a gate per record.

The most groups a record may ask for. Metal runs whatever counts an indirect buffer holds. In a world run (Series S, 2026-11-27) the record of one plain dispatch (type 2, compute `0af6bb55602abf70`, 8 x 4 lanes a group) held `[510, 1182027346, 1314076063]` when the GPU read it: the first word written on the GPU earlier in the submission, the other two left over (float bits; the record is in memory the title reuses). That command buffer never ended, Metal never reported on it, and every command buffer behind it on its queue failed: this was the stop that ended world runs after two to four minutes (#7). So every indirect dispatch goes through the gate, counted or not, and so does every indirect mesh dispatch; a record that asks for more than 2^22 groups in all (4,194,304) runs nothing. That limit is a guard of ours, not a console rule: it is D3D12's most for `DispatchMesh`, and far above what the title's records ask for (9,192 groups at most in these runs). It is not D3D12's 65,535 groups a dimension for a plain dispatch: other ports of this title report records of 67,440 to 115,200 x 1 x 1 on 2560x1440 targets (eight groups a tile; not measured here), and the D3D12 runtime neither drops nor clamps an oversized dispatch. Guess: on the console the record never holds such counts when the dispatch runs. Here it does because its writer is refused: compute `eee76bf6265f33bb` (16 x 16 lanes a group, 64-lane waves) begins by storing `[0, 1, 1]` (`buffer_store_dwordx3`) in 25 dispatch records 32 bytes apart, the ones the ray-traced passes run from (`0af6bb55602abf70`, `52f01bcb9deb1536`, `67662685792cf604`, `caa50df725bcb2cb`, 8 x 4 lanes a group), and is dropped ("a cross-lane operation between host waves in divergent code"). So those records keep what their memory held: zeros most frames (`[n, 0, 0]`: the pass does not run at all), leftovers when the title reuses the memory. `BAREMETAL_TRACE_RECORD_WRITERS=<those four hashes>` lists 88 compute programs that hold the records' buffer for unordered access, 13 of them dropped (nine for that reason). Indirect draws are gated too, counted or not: a record of more than 2^20 instances, or of more than 2^26 vertices (or indices) in all, draws nothing. In a world run on the 2026-11-28 preview (M5 Pro, Series S, `BAREMETAL_PASSES_PER_BUFFER=1`, `BAREMETAL_TRACE_COMMITS=1`) the one pass committed and never done was a render pass of one indirect draw (vertex `6adfc332b21374b3`, pixel `5d62a6c8f962e840`) whose record the GPU read as `[3, 864026624, 0, 0]`: three vertices, 864,026,624 instances (0x33800000, the float bits another record of that run held in its y and z). The GPU stayed at 100 % for it; the waits behind it timed out 5 s apart; the stop on SIGTERM waited its 23 s and left with 9 command buffers still in flight (`in_flight=15 left=9`), the kernel restarted the GPU 13 s later, and the driver kept 18.75 GB until a reboot. So a stop cannot give the memory back while the GPU still runs work that does not end; only not starting that work does. Guess: the limits are ours, no draw of the title's comes near them (D3D12 has none). Which program should have written the instance count is not known. Tests: `baremetal-metal` `an_indirect_dispatch_past_the_most_groups_runs_nothing` and `an_indirect_draw_past_the_most_instances_draws_nothing`, `baremetal-gpu` `an_indirect_mesh_dispatch_past_the_most_groups_draws_nothing`.

The type-105 records are not the ones that held leftovers: the first three of each pipeline held `[0, 0, 0]`, then `[0, 1, 1]` in title memory (`BAREMETAL_TRACE_DISPATCH_FLAGS=1`), three words, as the record of `DISPATCH_L2` is (below).

Still dropped, logged once per signature ("indirect execution dropped"), except rectangle lists, logged once as "native host drops work: an indirect rectangle-list draw":

- Signatures with more than one argument: root constants, root views, vertex or index buffers changed per record. Their values are per record in GPU memory, so they cannot be read on the CPU at submission time. None seen yet.
- Mesh dispatches whose pipeline is undecoded, fails translation/conversion, or exceeds the output-storage limit (native-host.md, "Mesh programs over Metal's output limit").
- Mesh dispatches (type 10) under a pipeline that is not a mesh pipeline, and draws of a mesh pipeline ("a mesh dispatch of a vertex pipeline", "a draw of a mesh pipeline"). A guessed pipeline whose vertex program exports primitives is a mesh pipeline (native-host.md, "Guessed graphics pipelines"); its type-10 records run as `drawMeshThreadgroupsWithIndirectBuffer`, counted ones gated like the rest. Test: `baremetal-gpu` `a_counted_indirect_mesh_dispatch_runs_only_the_records_below_the_count`.
- Indirect draws of guessed rectangle strips and indexed rectangle lists (topology 17) remain dropped. Described non-indexed rectangles now expand GPU records and shader outputs (native-host.md, "Described pipeline rectangle-list draws complete their outputs"). The older guessed path draws instances of four vertices and still needs its own count mapping. The title's indexed signature (stride 20) is one (run 1 dropped it on this path, the only one an indexed record without a count buffer drops on); so are direct indexed rectangle lists, which the host also drops. First windowed run with this change (2026-11-27, Series S): the draw, dispatch and type-105 signatures ran, and only the mesh signature and the indexed rectangle-list draw dropped.

Direct draws and dispatches have the same caps, applied when they are recorded: see [Caps on direct draws and dispatches](#caps-on-direct-draws-and-dispatches-20).

Type 105 is the console's `DISPATCH_L2` (the GDK reference also names it `DISPATCH_SINGLE`; #40, this was a guess until checked there). Its record is `DISPATCH`'s three group counts, and its argument description carries one more word, the dispatch flags (`D3D12XBOX_DISPATCH_FLAGS`, as `DispatchX` takes). The title passes 0; its stride, 12, fits the record. With the flag `USE_THREAD_DIMENSIONS` (0x20) the counts would be threads: the host does not decode such a signature (`signature::command`), so its executions are dropped and logged once per signature ("indirect execution dropped") instead of run as up to 64 times as many lanes. The other flags (wave32, cache and ordering hints) leave the record as it is.

## HDR coverage in the pass trace (#67)

With `BAREMETAL_TRACE_PASSES`, `PASSTEX` reports two RGB coverage counts for DXGI formats 2, 10,
24 and 26. `finite_nonzero_texels` counts texels with all RGB channels finite and at least one
nonzero. `nonfinite_texels` counts texels with any NaN or infinity in RGB. Both counts cover the
whole readback, including every dumped slice. This separates useful RGB coverage from invalid
values when comparing lighting inputs. The existing `nonzero` ratio counts any nonzero raw byte,
including alpha, and `notfinite` counts individual RGB channels.

## Movie planes made over old bytes

A write to a sampled texture is seen at the next submission, within the probes' time budget, only
if its last upload was blank (`blank_keys`) or it is hot (`hot_keys`), which takes a second upload.
One made over old bytes (memory the title uses again) was neither after its first upload: its first
write waited for the texture scanner, which reads at most 300 MiB a second
(`BAREMETAL_TEXTURE_SCAN_MBPS`), and until then the host showed the old bytes. Now such a texture is
hot until its first write if it has one mip of one or two bytes a texel and no unordered-access flag
(`textures::awaits_first_write`). Guess: that tells a movie's planes from the textures a world
streams. The scanner's limit stays. shortcuts: one that is never written is probed for as long as it
lives; and over 2 KiB a probe reads only samples (whole reads start at the second upload), so a
small first write that misses them, as a glyph cache's can, still waits for the scanner.

Checked in game (24 GB M5, Series S, 1280x720, windowed, 29 November; one run of each, seen in the
window). Some of the opening's title cards were coloured noise, in places with the text showing
through. A pass trace found it in the interface plane, drawn from a 2560x1440 target made from three
R8 textures (2560x1440 and twice 1280x720).

| `textures.rs` | scan limit | title cards |
| --- | --- | --- |
| `dev` 01ac164f | 300 (default) | noise |
| with this change | 300 (default) | all clean |

Those two builds differ only in `textures.rs`. Before, with another build without this change, the
cards were all clean with `BAREMETAL_TEXTURE_SCAN_MBPS=0` and noise again with the limit back. Not
traced: that these planes' first uploads held old bytes, and when their first write was seen.

Cost, with `BAREMETAL_TRACE_TEXTURE_SYNC=1`, over the 64 frames (1216 to 1280) where the opening
starts: hot textures 280 with the change and 159 without (medians of one line a second; all of them,
not only these), their off-lock probes 1.5 and 1.0 ms a submission, the 64 frames 16.5 and 15.8 s.
One run of each, so neither a cost in frame time nor its absence is shown. A lit world was not
measured.

Tests: `texture_tests::planes_made_over_old_bytes_are_probed_until_each_is_written` and
`texture_tests::other_textures_made_over_old_bytes_are_left_to_the_scanner`.

## Opening the pass trace on a key, and whether a table entry's mirror is current

`BAREMETAL_TRACE_PASSES_KEY=1` (with `BAREMETAL_TRACE_PASSES=<dir>,<skip>,<presents>`, off unless set)
opens the pass trace's window when F9 is pressed in the game window, instead of after `<skip>`
world presents: the next present starts a window of `<presents>` presents (`PASSWINDOW start
present=<n> t=<s> key`), and each press while no window is open starts another (a held key's repeats do not). F9 then does
not reach the title. It is for frames a script cannot reach: a person plays to the moment (an
on-screen prompt, say) and presses F9. Keep `<presents>` small (3): the window's last present
dumps every texture its work named, the interface layer and the textures the interface draws
read included. Test: `glue::a_key_opens_a_pass_window_only_when_none_is_open`.

Each table entry the trace lists that is a view (shader-resource, unordered or placed) now ends
in `:mir=none` when the host has never mirrored that entry and `:mir=stale` when it mirrored a
different record from the one title memory holds now, and in nothing when the records agree. Only
the 12-byte record is compared: a mirror the host also renews when the view's pool memory moves
(its stamp, `mirror_current`) is not checked for that, so no note means the record matches, not
that the mirror is current in every respect. The
GPU reads the host's mirror, and the title copies descriptor records with plain stores that no
call reports, so a stale mirror means the GPU draws with a view the title has replaced. On a
`PASS` line (when the work is recorded) a mismatch is expected: entries are mirrored when the
work is submitted. A `PASSSUB` line is written after submission mirrors the tables. It lists
an entry whose view changed since recording, and every entry still marked `:mir=`: a mirror that
is not current when the GPU runs the work (an entry only mirrored in between is not listed). Test: `host::a_mirror_note_names_entries_never_mirrored_or_mirrored_from_another_record`.
Null views get no note: they read zeros whatever the mirror holds (in the first hand-driven run they were three quarters of the notes at submission). Nor do entries past those a submission mirrors (`table_span`: as far as the shader's table ranges reach, at least 16): the shader does not read them, so before this they showed as never mirrored on every `PASSSUB` line. Test: `host::a_mirror_note_covers_only_the_entries_a_submission_mirrors`. Work that fetches views by heap index, not through a table, is not covered.

**Every table entry of a dispatch (#54).** A dispatch's `PASS` line used to list the first 24 entries of each table, whatever its shader declared. A writer whose table names a view past entry 23 never showed. In #54's cell, a 179-entry table named the irradiance cache's values buffer at entry 81, and the trace never showed it. A dispatch now lists every entry its shader declares (`Binding::table_entries`), at most 4,096 a table (`PASS_TABLE_CAP`). Past entry 23 (`PASS_READS_LISTED`), only views the shader can write (unordered or placed unordered) are listed. Without that limit, one window over a few thousand dispatches stalled the frame until the run ended, and wrote no `PASS` line (run `leo54b-off2`, `dev` 94acb3bf). A dispatch without a binding still lists 24 entries of each table, and draws are unchanged. Test: `host::a_dispatch_lists_every_table_entry_its_shader_declares_and_only_writes_past_24`.

## Opening traces on a file or a timer, and NaN counts in flow snapshots (#133)

The dark prison cell of #133 comes after minutes of play, at no fixed frame. These switches start the
traces at a moment of play. All are off unless set.

- `BAREMETAL_TRACE_PASSES_WHEN=<file>` (with `BAREMETAL_TRACE_PASSES`): a window opens at the first
  world present past `<skip>` at which that file exists. The window removes the file, so touching it
  again after the window closes opens another. An agent can `touch` the file while a person plays,
  with no key press in the game window.
- `BAREMETAL_TRACE_PASSES_EVERY=<seconds>`: windows open on a timer, the first after `<skip>`, then
  one each time that many seconds have passed since the last opened. With `_WHEN` too, the file
  still opens one at once. One window of two world frames in the prison cell wrote about 850 MB
  (456 images and 454 MB of `PASS` lines) and froze the picture while it dumped, so keep the
  interval long.
- With either of these set, `BAREMETAL_TRACE_PASSES_KEY` still opens a window on F9, and no window
  opens on `<skip>` alone.
- `BAREMETAL_TRACE_FLOW_WHEN=<file>` (with `BAREMETAL_TRACE_FLOW`): the flow capture waits for that
  file, starts at the first present past `<seconds>` at which it exists, and removes it. One capture
  a run, as before.
- Flow snapshot lines ("flow: target as the GPU had it", "flow: late draw texture") give
  `not_finite` for DXGI 10 and 26: how many channels are NaN or infinite (half floats counted by
  their bits). With `BAREMETAL_TRACE_FLOW_SNAP=<hash>` around a pass, equal counts before and after
  mean it neither makes nor overwrites those texels.

Tests: `glue::pass_trace_waits_for_its_file_when_given_one`,
`glue::flow_capture_waits_for_its_file_when_given_one`.

What it showed in the cell (Series S, M5 Pro, `dev` 7bd46dcc): a 853x480 R11G11B10 target of the
tiled lighting kept 5,097 non-finite channels at 2.5 minutes and 2,074 at 28 minutes, the same
before and after both tile writers (`2dc364df5d3278b8`, `940c2635dc1312f4`). In a dark frame both of
their targets were zero; in a normal one, 36 % and 9 % non-zero. #133 has the cause: the tile
classifier is refused on the default path, so the tile lists are stale bytes.

`v_max_f32`, `v_min_f32`, `v_med3_f32`, `v_max3_f32` and the output clamp drop NaN operands through
the Metal Shader Converter as on the console (`nan_tests`, 118 operand pairs, 7 operations, on the
GPU), so the title's own NaN scrubbing works on the host.

## Silent zeros: `BAREMETAL_TRACE_SILENT` (#23, #54)

A translated shader reads zeros, without an error, from memory no pool maps. Two places hand it such memory and drop
nothing, so no `dropped_*` counter sees them: an SRV or UAV root view outside every pool gets the null view pair
(`addr::mapped_root_view`), and the root dwords a shader computes addresses from look up a null page of the page
table. List upload memory on the host heap went unseen that way until #138, while the ray-tracing structure
builder's update read zeros from it. `BAREMETAL_TRACE_SILENT=1` counts each such use, keyed by kind, pipeline
(`Binding.name`, the shaders' hashes), root parameter and the address's class, and logs the most frequent sixteen
keys every two seconds, and once more when the process stops on a signal (the `--seconds` stop) or a fatal fault
(`silent::flush`, with `try_lock`, so a fault taken while a thread holds the counts skips it):

`silent: <kind> <program> slot=<n> class=<class> n=<count> uses=<all> first=<address>`

Kinds: `root-view` (null view pair), `root-address` (root dwords outside every pool), `upload` (list upload memory
on the host heap, when no graphics block was given), `table-view` (a descriptor table entry `remirror_tables`
failed to mirror at a submission: it keeps its old view for that submission and is tried again at the next).
Classes: `host-heap` (above 2^40, never title memory), `host-buffer` (a buffer the host owns, outside the pool
table), `unmapped`, `entry` (`table-view` only: `first` is the entry's handle, not an address read), `null`
(address 0). `uses` counts every use of the same kind, program and root parameter in the same two seconds,
silent or not (for `table-view`, the entries remirrored), so `n/uses` is the share that read zeros; `upload` has
none. A title sets address 0 on purpose for a parameter its shader does not read (r3: the two keys seen, both
behind a flag in the root constants), so `null` keys are not ranked: one `silent: null n=<count> keys=<k>` line
sums them. A key with a real address and a large count is a candidate for the next fix; check whether its shader
reads that parameter before chasing it. `tools/macos/run-summary.sh` sums the lines over a run (older logs'
ranked `class=null` keys go to the null count). Tests: `native::silent::tests`.

## Naming warm-up failures: `BAREMETAL_TRACE_WARM_FAILS`

The compute pipelines made before the title (`prepare_compute_round`) are summed in one line, `compute pipelines
made before the title ... failed=N`, which named none of the failures (r3: `failed=1`, where an older tree had
`failed=0`). `BAREMETAL_TRACE_WARM_FAILS=1` logs each one: `warm: compute pipeline <name> failed before the title:
<error>`, the name being the program's hashes and the error Metal's. Off by default; the variable is read at each
failure only.

## Pass timing by program and unsampled command buffers

`BAREMETAL_PASS_TIMING=1` (docs/native-host.md) named its twelve longest pass keys only, and in a world run they
held 25 to 30% of the GPU time (r3, 01:11:37: 695 of 2,313 ms): a key is a pass's pipelines and counts, so one program's time was spread
over many keys. Each line is now followed by `pass timing by program: <P> programs; the top <n> hold <x>% of <t>
ms; <y>% is from passes of several programs, shared by count: [<ms> ms x<count>: <program>] ...`: every timed
pass's time goes to its programs (a pass of no pipeline, a blit or a render pass that only clears, goes to
`<kind> (no pipeline)`), the forty longest are named. A pass of several programs is shared among them by their
dispatch or draw counts, an estimate (dispatches of one pass do not take equal time); `y` says how much of the
total that is. With `BAREMETAL_PASS_TIMING_BY_PROGRAM=1` each compute pass is one program and the split is exact,
at the cost described above. The `pass timing` line also counts the command buffers `not sampled`: a submission
split into pieces (`BAREMETAL_PASSES_PER_BUFFER`, counted once however many pieces), one whose sample buffer
could not be made, and one the GPU failed. Their time is in neither the passes nor the `covered` share. Tests:
`pass_timing::tests`.

## `run-summary.sh`: silent zeros and a busy host

`tools/macos/run-summary.sh` has two more sections: `silent zeros` (the `BAREMETAL_TRACE_SILENT` lines summed by
key over the run, the twelve largest, each with its share of the uses in the windows where it was reported, and
the null count), and `host CPU (cpu_watch)`, the `host CPU is busy` lines with time, frame, `other_cores` and
`host_busy_pct`. A run measured for speed should have none after its start. `--compare` gets the rows `host CPU
busy lines` and, when the switch was on, `silent zeros (not null)` and `silent zeros null`. `--self-test` covers
them.

- **Motion vectors in target dumps** (`#14`): `BAREMETAL_DUMP_TARGETS` writes two-channel half-float targets (DXGI 34, R16G16_FLOAT, such as the G-buffer pass's motion vectors) raw as `t<n>_<second>_<address>_rg34.bin` (width x height pairs of little-endian halves, x then y), and logs each channel's mean and largest magnitude (`two-channel target dumped`). Measured on a still shot (29 November, x86, the switches of the lit picture): the motion target was 0 on 60% of the screen and about 0.8 px a frame, mostly sideways, on objects that turn slightly. That matches the current and previous world matrices the title passes those draws, and each previous matrix equals the frame before's current one. So the horizontal smears of #14 are not wrong motion vectors, and the G-buffer shows no horizontal bias; the bias first appears in the temporal upscale.


## Encoder state is sent only when it changes (#23)

A Metal encoder keeps what it is given (pipeline, cull, winding, fill, depth clip, depth bias, depth and
stencil state, stencil reference, blend colour, viewport, scissor, the buffer at each slot) across draws and
pipeline changes, until it ends. `encode_render` sent about eleven of those messages and two or three heap
bindings a stage for every draw, and within a pass they nearly always repeat the draw before: in the world
runs `enc_render` is 7 to 10 ms a frame (2 to 2.8 us a draw) and `enc_compute` 5 to 7 ms (1.6 to 2.1 us a
dispatch). Each value is now kept in `SentRender` beside the encoder and sent only when it differs
(`set_if_changed`); a new encoder starts empty, so nothing carries over from another pass. The heaps'
residency sets (`use_heap_cb`, timed as `heap_sets`) are attached only when a draw's or dispatch's heaps
differ from the one before: the command buffer already holds the set, and the heap is not written while
the pass is encoded. `bind_root_render` binds a heap at its slot only when the buffer, or the stages it
goes to (vertex, mesh, mesh and object), changed; the compute side already did this for pipelines and heap
bindings. A split mesh program's further pipelines (`MeshDispatch::more`) forget the pipeline sent, and the
gates run in an encoder of their own, before the render encoder. Root arguments, draw arguments and
`useResource` calls are still sent every draw. Expected: about 1 us a draw and 0.5 us a dispatch, 3 to 6 ms
of a world frame under the host lock; not yet measured in the game.
`render_target_tests::each_draw_keeps_its_own_state_when_repeated_state_is_not_resent` draws four times in
one pass (another viewport, scissor and depth state, then the same again) and checks each draw got its own.



## The textures a dispatch may write, read with plain loads (#23)

`NativeHost::note_written` reads the records of every resource table a prepared dispatch binds, to note the
textures it holds unordered access views of. It read them with `table_records`: one `safe_read`, a
`mach_vm_read_overwrite` system call, a table and dispatch, under Rosetta, under the `TITLE` lock, and outside
the frame-time counters (`safe_reads` stayed at 0 for it). It now reads them with plain volatile loads when
`records_readable` holds for the heap, the guarantee `remirror_tables` already loads under (memory the heap
object owns, or title memory the kernel reported readable over the heap's whole range in this preparation
scope). Otherwise it keeps `table_records`, now counted in `safe_reads`/`safe_read`. In the world runs
`record_loads` equals `table_scan`, so the plain loads serve nearly every table. Expected: 2 to 5 ms a world
frame (a dispatch's preparation costs about 1.7 µs more than a draw's, about 3,800 dispatches a world frame;
the system call is most of that). `BAREMETAL_RECORD_LOADS=0` puts these reads back in the kernel with the
others. Test: `host::mirror_tests::written_views_are_the_same_with_plain_loads_and_kernel_reads` (an unordered
view, a placed unordered view of several mips and a read-only view: the same keys with plain loads, with loads
off, and on a released heap).

## Mesh programs: a waterfall over descriptors at an address passed in root constants (open, #11)

Two G-buffer mesh programs (`6727d4b9c8c84c2f` with pixel `c1e97a61dd4cb575`, 37 draws a frame, and `7ac1c2d16849a749` with `df4fb703db09ab4a`, 26 a frame, in the prison-cell start) are refused as "a descriptor outside the heaps". They load per-instance records (80 bytes) through a waterfall loop: the first lane's byte offset (`(v & 0xfffff) << 5`) is added to s22, with the address's high dword the carry (`s_add_u32 lo, s22, off`, `s_add_u32 hi, 0, src_scc`). The loop loads four dwords there and makes them a raw view (clears the stride, scales the record count by it). s22 is user data 14, which no metadata record names (b500's root constants are one SGPR at 13), so the tracer takes the load as one from title memory (`MEMORY`) and lowering refuses it (`Lower::heap_index`). Two readings were tried and both are wrong, so the programs stay refused:

- *s22 is the resource heap* (inferring it from that carry the way `resource::infer_roots` infers heaps from a high dword of 0): the programs translated and their draws ran, but left no pixel in the G-buffer in a `BAREMETAL_DEBUG_PS=id` run, even with `BAREMETAL_DEBUG_DEPTH_ALWAYS` on them. The mesh programs with the same parameters that index the heap (`35d5616385a0a8f8`, `8bb976169533cb2f`, `6eedbc0771df10ab`) have it at user data 15.
- *s22 is b500's second dword, an address of an entry of the bound resource heap* (heap index = address less the heap's first entry, over 32, the host passing that first entry): the values the title sets say no. Logged at the draws (2026-11-29, Series X): the bound resource heap starts at title address `0x493a0000` with 1,245,184 entries (to `0x4b9a0000`). The title's b500 holds two dwords, e.g. `[0x38a50b87, 0x0331c870]` or `[0x38a500ae, 0x03d24d50]`, and at some draws only one (`[0x38a9568a]`). `0x0331c870` and `0x03d24d50` lie far below the heap and are 16-byte, not 32-byte, aligned.

So s22 most likely addresses descriptors (buffer V#s) the title keeps in memory of its own, outside any shader-visible heap. Translating that needs to know what is in title memory there (the host writes the title's descriptor memory on `Create*View`) and to read the descriptor's address and size from it (as `Source::BuiltMemory` does for descriptors built around a computed address, which mesh programs do not take: `resource::track_graphics`). Note also that most of the frame's mesh records are 0 when executions are recorded (`BAREMETAL_TRACE_RECORD_WRITERS=1`: 3,568 of 3,702), and three compute programs holding the record buffers are dropped as "a title barrier not proved exactly once on every group path" (`4e2edbd69fe414f1`, `898d9c1a5605ad81`, `f44473ebe75e0047`; #73), so these draws may have no groups in this scene until #73 lands either way.

## Following the title's pages through an address index (#23)

`NativeHost::follow_title_pages` mirrors again the heap buffer views over title memory whose pages changed. Since `BAREMETAL_FOLLOW_CHANGED` it tested only the views over the ranges the pool table changed since the last look, but it still walked every followed view to find them: 570,000 to 800,000 views, 5 to 6 looks a world frame. In two world runs the `follow` field of `frame time:` was 19.2 and 30.2 ms a world frame at the median (43 and 62 at the 90th percentile), and it did not follow the number of executes.

`NativeHeap::title_views` is now a `TitleViews` (`native/list.rs`): the same entries, read through `Entries`, plus an index by address. Views shorter than 1 MiB are indexed by the MiB their address is in. The others, and views without a range (null address or length), are in a short list visited at every look (a few dozen in a world run: the 54 copies of the 174 MiB view). For each changed range `(a, b)` a look visits the short views whose address lies in `[a - 1 MiB - 16 KiB, b + 16 KiB)` (a wrap is rounded out to 16 KiB host pages) and all the long ones, each once and in entry order, then applies the same exact test and signature comparison as before. Which views are mirrored again, and when, does not change: only how they are found. When the change log no longer reaches back to the last look, or with `BAREMETAL_FOLLOW_CHANGED=0`, every view is walked as before.

The index is brought up to date by the looks, not by the writes. The mirror path writes `title_views` for nearly every remirror, and the first version of this index (ordered sets kept by every `insert` and `remove`) made remirrors slower: in 8 alternating lit-world runs `follow` fell from 9.5-20.8 to 2.7-6.0 ms a frame, but a remirror went from 4.6-6.6 to 6.3-9.9 us, 8 to 19 ms more a frame, so no gain. Now `insert` only notes the entry when its range changed (a new signature over the same range, most writes, notes nothing) and `remove` touches only the entries. The next look indexes the noted entries under their current view, and drops the indices it meets whose entry was removed or moved since. Indices it does not meet stay until the index holds more than twice the entries plus 4,096, when the look rebuilds it from the entries; so does a look after more noted writes than entries plus 4,096 (writes with no look between). `title_view_cost` (an ignored timing test: `cargo test --release -p baremetal-gpu title_view_cost -- --ignored --nocapture`, arm64) writes 4 million times into a heap of 1 Mi entries holding ~900,000 views, nearly every write at another address or a remove: 12 ns a write for a bare `Entries`, 416 ns with the ordered index kept by every write, 18 ns now. With a look every 1,000 writes it is 404 ns a write with the old index and 130 ns now (a look then indexes the ~900 entries noted since the last).

`follow_visited` in `frame time:` (`BAREMETAL_TRACE_FRAME_TIME=1`) counts the views the looks tested; before this change that was the followed views times the looks. Measured with the first version of the index (above): `follow` 9.5-20.8 ms a world frame before, 2.7-6.0 after. The lazy index is not measured in a run yet; expected: the same `follow`, and remirrors back to their cost before the index.

Tests: `title_view_tests::the_address_index_finds_only_live_views_near_a_change`, `title_view_tests::writes_between_looks_are_indexed_by_the_next_look` (a removed view written again, more writes than are noted, the index's size bounded) and `mirror_tests::following_through_the_address_index_mirrors_the_views_a_full_walk_does`: ~2,000 views, some of 16 MiB or more, 300 looks over random one-page mappings and unmappings, with up to 40 views written again at random addresses before each look (they reach the index only at that look). The entries mirrored again are exactly those whose signature differs (the full walk's rule), and the index tests under a quarter of the views a full walk would. Every mapping there is one page: cutting a longer mapping also changes the signature of views over its untouched part, which only the full walk sees (as since `BAREMETAL_FOLLOW_CHANGED`, by design).

## 64-bit image atomics under locks on Apple7 GPUs (#117)

The alpha prepasses' `InterlockedMax` on R32G32_UINT views becomes a 64-bit image atomic in the DXIL. Apple7 GPUs (M1) don't have those, so the Metal Shader Converter's pipelines failed at creation with "Unsupported i64 atomic operation" (9 mesh+pixel pairs). On such a GPU the native host now translates with `Options::atomic_locks`, the lock form the D3D12 path uses under Wine (`docs/macos.md`, the module notes' "Atomic locks"):
- **When:** `baremetal_metal::metal::image_atomics_64()` is false, that is, the GPU is not in the Apple8 family. shortcut: the family stands in for the feature, as Apple's feature tables give it; Metal has no query for the atomics themselves. `BAREMETAL_ATOMIC_LOCKS=0` or `1` overrides it. The option is part of the shader cache key.
- **Binding:** such a shader's `view_marks` is its lock words, because the native host translates without write marks. `Binding::atomic_locks` adds `u1` of the memory space (`VIEW_WRITES`) as the last root parameter, after the view addresses. The host binds one zeroed buffer of `VIEW_WRITES_BYTES` (`NativeHost::lock_words`), shared by every such shader. Each lock is freed before its shader ends, so the words are 0 again between uses.
- **Refusal:** "needs write marks" now applies only when the locks are off.
- **Ordered views instead, for a pixel's own texel (#7):** a pixel program's 64-bit image atomic at the pixel's own position is a load and a store through a rasterizer-ordered view (Metal's raster order groups), with no lock word to spin on (`emit/ordered.rs`; the module notes' "Ordered atomics"). All others keep the locks, compute programs among them. The order holds within one render pass. `BAREMETAL_NO_ORDERED_ATOMICS=1` gives every atomic its lock back; it is in the shader cache key.

## Ray-tracing structure views read as data (#54)

Lead from bulbulogludemir's VIctory-Metal notes (https://github.com/bulbulogludemir/VIctory-Metal): the native decoder did not give an address for the acceleration-structure SRVs, so the tracers found none.

The screen-probe tracer that bins its hits by material (with `BAREMETAL_CONSOLE_COMPUTE=1`, the console piece of `CS_ScreenProbes_TraceRays_RayBinning_BVH_Mixed_ShaderBinning_WithFar`) does not use the SRV as a view. It loads the descriptor's words as data (`s_load_dwordx2` from table entry 1) and takes the structure's address from them. The translator serves such loads from the view-address table (`NativeHost::address_words`, `descriptors::buffer_words`). An SRV with `ViewDimension` 11 (`RAYTRACING_ACCELERATION_STRUCTURE`) has no resource: its address is the description's `Location` (dwords 4-5). `buffer_words` returned nothing for it, so the table held 0 and every ray missed, with or without the BVH builder. The hit counts went only into the miss bin, the bin-offset pass wrote zero groups for every per-material resolve, and those resolves ran with no work.

- **Change:** `buffer_words` maps a dimension-11 SRV with a non-zero `Location` to a raw view at that address (length `u32::MAX`, as the title's own descriptor gives no size). A null `Location` still gives nothing.
- **Runs** (all headless, `BAREMETAL_CONSOLE_COMPUTE=1 BAREMETAL_PAIRED_WAVES=1`, the builder on and coherent): before, the probe tracer's 8,193-word count buffer had only its last word (the miss bin, ~35,000) non-zero at every sample. After, 41 of 42 samples (the first came before any hit) had 60 to 315 material bins counted, the bin-offset pass wrote non-zero group counts, and the programs whose indirect dispatches all ran with no groups fell from 254 to 149 of about 360 in the last `BAREMETAL_TRACE_INDIRECT_GPU` tally.
- **Not checked:** the picture. Hits still depend on the builder (`BAREMETAL_BVH_BUILDER=1`, off by default), and the fork notes refit and bottom-level problems that may still drop some.
- **Tests:** `descriptors::tests::an_acceleration_structure_view_gives_its_location_as_the_address` (null or real resource, null `Location`, a `Location` above 48 bits loses its top 16 bits) and `mirror_tests::an_acceleration_structure_view_has_its_location_in_the_view_addresses` (through `address_words` into the table).
- **Not handled:** a placed view of dimension 11. shortcut: `texture_words` takes a placed view first, so it needs a check in `address_words`; added if a title places one.

## Intra-wave LDS in multi-wave wave64 compute groups and paired-form block fences (#232)

`split_wave_tests::a_per_lane_loop_sharing_lds_in_each_wave_of_a_group_runs_each_waves_trips` intermittently failed under GPU load on M5 Max (upper halves `32..63` and `96..127` keeping starting values, `64..95` reading `160, 259, 164, 265 ...`). Disassembling the converted Metal AIR showed that the test never reached `lower/paired.rs`: in `emit/lower.rs`, both `split_wave_barriers` and the `SPLIT_LDS` refusal were gated on `one_wave` (`lanes <= 64`). For a 128-lane wave64 group (`!one_wave`) with no other cross-half wave op, `emit_fast` accepted the program with `[128, 1, 1]` threads (four independent 32-lane SIMD-groups) and zero barriers (`refusal_of(&w, 128)` in the test passed `rsrc2 = 0`, so it had only checked `"LDS the program does not allocate"`). When SIMD-groups 1 and 3 ran to completion before SIMD-groups 0 and 2 started, `32..63` and `96..127` read `0` from unwritten partner slots while `64..95` read `96..127`'s initial values on both loop trips (`65 + 97 + 97 = 259`, `67 + 99 + 99 = 265`).

What changed:

- **Multi-wave intra-wave LDS check (`emit/lower.rs`, `emit/lower/predicate.rs`):** on `host32` (`wave32_host && native.wave64`) outside `paired`, `split_wave_barriers_in` and `SPLIT_LDS` now run for multi-wave groups (`lanes > 64`) as well, using `once_blocks | barrier_blocks` as the group-uniform barrier sites (`wave_blocks` remains for `one_wave`). Non-returning LDS atomics of the same commutative family (`ds_add_u32`/`ds_sub_u32`, `ds_and_b32`, `ds_or_b32`, `ds_xor_b32`, `ds_min_{i,u}32`, `ds_max_{i,u}32`) commute across host waves between `s_barrier`s without extra barriers (`e4a6014f583d79c2`). When `SPLIT_LDS` is refused on a multi-wave group, `lower_graphics_pruned` also routes it through `predicate` (`synchronized.rs`, with `buffer_atomic_umax` and `global_atomic_umax` added alongside `umin`) before `lockstep::retry` (`paired.rs`).
- **Paired-form block-entry LDS fence (`emit/lower.rs`, `emit/lower/paired.rs`):** `Lower::lds_last` was carried linearly across RPO blocks, so a loop body or join block starting with `ds_read` could omit its `@air.simdgroup.barrier` (`dx.op.barrier` mode `8`) when the preceding RPO block ended in a `ds_read` (`Some(false)`) even though a CFG predecessor or loop back-edge wrote LDS. Blocks with predecessors now start with `lds_last = Some(true)`, and `s_barrier` clears `lds_last` to `None` since its group barrier (`1 | 8`) already fences group-shared memory. Because `lockstep::retry` proves every IR block exit uniform across each console wave's 32-thread host SIMD-group (`structure::lockstep`, `divergent`, `split_branch`) and `lds_fence` is emitted in `paired_inst` outside `self.inst`'s per-lane `EXEC` guard, all 32 threads of the host SIMD-group always reach `@air.simdgroup.barrier` together even in console-divergent blocks.

Swept across all 40,645 kept containers (`BAREMETAL_PAIRED_WAVES=1`, against `dev` `61034a05`): 39,653 translated, 992 refused, **0 regressions**, 0 newly translated, 0 changed refusal reasons, and 97 changed compute outputs (0 graphics, all placement/path changes among already-translated shaders): 14 in `paired.rs`, 14 routed to `synchronized.rs`, and 69 with updated `split_wave_barriers_in` barrier placement (`61` multi-wave groups gaining `once_blocks | barrier_blocks` barriers and `8` one-wave groups eliding redundant barriers between commuting non-returning LDS atomics). Tests: `split_wave_tests::paired_lanes_of_one_thread_read_each_others_lds_after_one_lane_loops` (fails deterministically on Metal without the fix: `got[32..64] == [0; 32]`), `console_tests::multi_wave_divergent_lds_is_refused_on_the_fast_path_and_runs_in_paired_lockstep`, `console_tests::paired_lds_fences_a_join_read_after_an_else_read_and_clears_after_s_barrier`, `console_tests::commutative_non_returning_lds_atomics_between_barriers_keep_the_fast_path`, and `communicating_tests::acyclic_buffer_add_min_max_and_compare_exchange_are_per_lane_with_console_wide_results`.

### Memory scope of inserted split-wave barriers (#250)

The multi-wave split analysis added in #253 can reject the fast lowering when an LDS dependency needs a barrier in divergent code. The shader then retries through the synchronized schedule. That retry inserted LDS barriers with a UAV fence whenever the shader could write UAVs. In the house scene, the affected compute shader (`92298455bb30ed0e`) writes a 5×1 float texture read by tone mapping. An A/B changing only that shader's generated barrier scope restored the scene on the same save.

In the Metal Shader Converter's AIR for that shader, both variants have 130 thread-group barriers. Each barrier block lies on every entry-to-exit path and none lies on a cycle. In 109 sites, the combined DXIL fence becomes an execution-only rendezvous with a separate atomic fence. The LDS-only variant instead emits a thread-group-memory rendezvous at those sites. An independent Metal compiler check with synthetic `threadgroup_barrier` calls confirmed the AIR flag values 0 for execution-only, 2 for thread-group memory and 3 for combined thread-group and device memory. This shows a difference in how the converter lowers the memory fence. The exact visibility behavior of the separate atomic fence on the GPU is still unverified.

Only the synchronized schedule reached through the split-LDS refusal omits the UAV fence from its synthesized LDS barriers. Explicit console barriers, fast-path barriers, lockstep and schedules reached for other reasons retain their original scope. `only_the_split_lds_retry_uses_lds_only_schedule_fences` verifies both schedule modes and the explicit title barrier. The fast-path and lockstep fixtures check that their barriers still fence UAV memory.

### How the converter lowers combined barriers, and `BAREMETAL_BARRIER_FENCE` (#323)

A group barrier in a program that writes UAVs is emitted as `dx.op.barrier` mode `1|2|8` (group sync, a UAV fence at device scope, an LDS fence): the title's own `s_barrier`, lockstep's LDS barriers, the fast path's split-wave barriers, the console-flow halves barrier and the console schedule's barriers all go through `Lower::group_barrier`. Every other barrier the translator writes is LDS-only (`1|8`, the halves' exchanges) or a fence with no group sync (`8` in the paired form, `2|8` around the atomic locks).

**What the converter makes of it** (metal-irconverter 4.0.3, macOS 26.5.1; read with Homebrew `llvm-dis` 22 on the AIR bitcode inside the converted metallib; counts only, nothing from the corpus kept). `1|2|8` becomes `air.atomic.fence(7, 4, 3)` followed by `air.wg.barrier(0, 1)`, an execution-only rendezvous, at every site. Over every compute program of a local corpus (21,571 containers, 2,306 compute programs translated with the native host's options, the paired retry on), all 7,077 such sites, in 392 of the 679 programs with a group barrier, lower that way, each to one fence and one execution-only rendezvous. The other 50,941 rendezvous are `air.wg.barrier(2, 1)`, the thread-group memory flag: what `1|8` becomes (6,008 of 6,008 in a 1-in-9 sample, where the 548 `1|2|8` sites became 548 fences and execution-only rendezvous). Calibrated against Metal's own compiler (`xcrun metal` on synthetic kernels): the `wg.barrier` flags are 0 none, 2 thread-group and 3 thread-group and device memory; the fence's first argument is a mask of device (1), thread-group (2) and texture (4) memory, its second the order (0 relaxed, 5 seq_cst; 4 is presumably acq_rel), its third the scope (1 thread-group, 2 device, 4 SIMD-group; 3 not placed). So the thread-group memory fence is not dropped: it moves from the rendezvous into a fence just before it. In AIR the barrier call has unknown memory effects, so LLVM moves no access across it; what the GPU compiler does with flag 0 is what the tests below look at.

**On the GPU (M5 Max) no lost LDS ordering is reproduced.** `baremetal-gpu`'s `barrier_fence_tests` run a wave32 program of ours, groups of eight waves that arrive in turn (each spins in proportion to its index): each thread writes an LDS word and a UAV word, meets the group at an `s_barrier` and reads the next wave's words (`glc dlc` for the UAV), counting misses with UAV atomics. `a_title_barrier_orders_lds_and_uav_writes_across_the_waves_of_a_group` does it once (128 dispatches of 128 groups), `title_barriers_between_phases_order_lds_reads_and_the_next_writes` in 16 phases of write, barrier, read, barrier (the console schedule's shape; 64 dispatches). Both pass with every form, with 0 misses (the UAV check is not asserted for the LDS-only form, which has no UAV fence). The tests can fail: measured with an uncommitted local switch on the barrier's mode, with no rendezvous (mode `8`) both miss words, and with fences and no rendezvous (`2|8`, a fence and a SIMD-group barrier in AIR) the phase test misses about 9.7 million words; the `s_barrier` made an `s_nop` misses LDS and UAV words (`without_the_barrier_the_exchange_misses_words`, ignored: a race). With every form, the split-wave, synchronized, communicating, predicated and tile-wave GPU tests pass too (131 tests). Only 14 of them reach a barrier that fences UAVs (most store through `global_store`, a UAV write only in the console schedule), 5 of those through the split-LDS retry's schedule: those 5 pass with `combined` too, the form #313 replaced. Not shown: that UAV writes need the UAV fence here (the LDS-only form passes the UAV check too), or anything about the exposure shader's own barriers.

So #313's stated cause (the combined barrier loses LDS ordering) is not reproduced. Its fix changed two things at once: the rendezvous got the thread-group flag back, and the device fence went away. Which one restored the house scene is open.

**`BAREMETAL_BARRIER_FENCE`** (off by default; `Options::barrier_fence`, read by `native::shaders::options`, so part of the shader cache key; `--example sweep` reads it the same way) picks the form of those barriers for an A/B:

| Value | Barriers that fence LDS and UAVs | AIR |
|---|---|---|
| unset | `1\|2\|8`; `1\|8` in the schedule reached by the split-LDS retry (#313) | fence(7) + `wg.barrier(0)` |
| `combined` | `1\|2\|8` everywhere, the retry's too (as before #313) | fence(7) + `wg.barrier(0)` |
| `lds` | `1\|8` everywhere: no UAV fence | `wg.barrier(2)` |
| `split` | a UAV fence alone (`2`), then `1\|8` | fence(5) + `simdgroup.barrier(0)` + `wg.barrier(2)` |

Over the same corpus `split` converts the same 2,306 programs, with no execution-only rendezvous left and 58,018 rendezvous with the thread-group flag (50,941 + 7,077). It has 10,477 device fences, not 7,077: where the order-fence elision (`elide_order_fences`) drops a split-wave barrier it judges redundant, which the other forms lose whole, `split` keeps that barrier's lone `2`, a fence more but no rendezvous. `split` keeps the device fence before a rendezvous that keeps the thread-group flag, with no second rendezvous: run on the exposure shader `92298455bb30ed0e` at the house scene against `combined`, it tells the flag from the fence. Another value warns once and is ignored. Test: `emit::lower::tests::barrier_forms_change_only_the_barriers_that_fence_lds_and_uavs` (in the ordinary schedule and the retry's, each form replaces only the `1|2|8` barriers).

## Split-wave LDS: write after read and write after write (#254)

`split_wave_barriers_in` (the fast path's check for a console wave the host runs as two halves) added a group barrier only before a read of LDS that an earlier write had touched. The halves run one after the other between barriers, so a write that follows a read of the other half's address is a hazard too (the other half may read after the write lands), and so is a write after a write. The check now keeps a `Read` state between `Clean` and `Dirty`: a read after reads needs no barrier, any write after a read or a write does. As before, a conflict in group-uniform code gets a barrier, and one in divergent code refuses with `SPLIT_LDS`, which sends the program to a retry form. Test: `console_tests::split_wave_lds_writes_after_reads_and_writes_get_a_barrier` (write after read 1, write after write 1, read after read 0; the write-after-read case gives 0 on `dev`).

Swept on the kept corpus (21,598 containers, against `dev` 84d5eba0): 0 newly translated, 16 regressions and 156 changed outputs.

- **Regressions:** 16 programs translated before without the barrier they need, and their retry form now refuses: 10 with "a join of mismatched values" (#272) and 6 with "an s_barrier the console waves of a lockstep group may reach unevenly" (#273). A refusal was taken over a possibly wrong value (#5).
- **94 changed outputs keep their form**, and differ only in the number of split-wave barriers (the change in `dx.op.barrier` calls equals the change in split barriers, shader by shader). 39 fast-path programs and 32 console-flow programs gain barriers. 23 console-flow programs lose all their split barriers: their check now meets a conflict in divergent code and returns none, which the console flow allows, since it already places a group barrier before every LDS instruction when it runs as halves (`if self.console_cf && self.halves && !self.synchronized`). The barriers they lose were duplicates.
- **62 changed outputs take another form:** the fast path now refuses them with `SPLIT_LDS`, and they translate in a retry form that orders their LDS: 34 in the keep-lanes retry (`ir::keep_lanes_to_end`), 18 in the console schedule and 10 in the console flow. 59 have more barriers than before. 3 have fewer (the console schedule replaces scratch release barriers with its existing rendezvous).

The counts come from a local, uncommitted print of `written_calls("dx.op.barrier")` and the split-barrier set in both trees, with `BAREMETAL_TRACE_CONSOLE_FLOW=1` for the form.

## Delayed guest clock scaling: `BAREMETAL_CLOCK_SLOW_AFTER` (#13)

`BAREMETAL_CLOCK_SLOW=<rate>` (`docs/native-host.md`) scales the guest QPC and projected UTC clock from launch, which also stretches boot and menu waits. `BAREMETAL_CLOCK_SLOW_AFTER=<seconds>` (off by default) keeps real guest time for that many wall seconds first and applies `BAREMETAL_CLOCK_SLOW` afterwards (`crates/baremetal-gpu/src/clock.rs`), so a run can reach the world at normal speed before slowing guest time to separate low-frame-rate temporal effects from rendering bugs. Test: `clock::the_slow_clock_starts_after_its_delay`.

## 16 GB texture budget, pool-alias deduplication, and unmapped mip trimming (#305)

Extending "A byte budget on host texture copies" (`docs/native-host.md`):

- **Host-byte accounting (`host_bytes`):** copies are counted by actual Metal allocation size (`backend.texture_bytes`, falling back to `host_texture_bytes`) rather than raw title layout size, so dropped and trimmed mips are reflected accurately.
- **Physical pool-alias deduplication (`at_pool`):** `Title::identical_copy` also matches live copies at the same contiguous physical `(pool_id, pool_offset)` via `PoolTable::pool_ranges`, sharing one host texture across virtual aliases. `Title::refresh_pool_aliases` re-checks on `PoolTable::generation` changes and splits any alias whose VA was remapped onto different pages. It re-checks only the textures over title ranges whose mappings changed since its last look (`PoolTable::changed_since`, as `NativeHost::follow_title_pages`), plus the shares whose owner it checked; all of them when the change log no longer reaches back to the last look (#357). A texture's pool origin depends only on the mappings over its own range, so nothing else can have moved. Before this change, every generation change (nearly every submission in the world) asked `pool_ranges` again for every live texture with a pool origin and for every share: 11.1 ms of the 82.5 ms `hold_sync` median a world frame (dev `079c41ed` + #351, headless Series S, M4 Pro, sub-timers inside `hold_sync`). Test: `pool_alias_refresh_checks_only_textures_over_changed_ranges` (`textures.rs`). On dev a remap that no texture is over asks 6 questions; with the change it asks none, and a share whose owner, not the share itself, was remapped is still split.
- **Unmapped leading mip trimming (`unmapped_leading_mips` / `upgrade_trimmed_textures`):** sampled-only 2D/2DArray textures whose leading fine mips have no mapped pool pages (`PoolTable::any_mapped`) omit those levels on creation and recreate/re-mirror automatically once `PoolTable::generation` advances and those pages are mapped (checked in batches of `TRIMMED_CHECKS = 64` per sync).
- **Cold-heap eviction (`BAREMETAL_COLD_HEAP_EVICT=1`, off by default, guess):** when enabled and unshown evictions do not bring `budget.live` down to the 90% low-water mark (`limit * 9 / 10`), `Title::keep_to_budget` also evicts memory-only textures still referenced by descriptor heap entries once their `last_named_epoch` (stamped at piece execution in `Title::pump`) has retired on all per-queue GPU epoch fences (`Title::retire_gpu_epochs`), `!heap_read_lately`, and at least `COLD_HEAP_IDLE` (128) submissions have elapsed since last use. Off by default because compute dispatches or missed bindless reads can sample an unchanged heap entry after it is cleared.
- **Tests:** `pool_ranges_and_any_mapped_handle_coalescing_and_gaps` (`memory.rs`), `unmapped_leading_mips_trims_and_upgrades_when_mapped`, `identical_copy_deduplicates_across_virtual_aliases_of_same_pool_chunk`, `keep_to_budget_evicts_cold_heap_textures_after_retired_epoch`, `names_wanted_fires_on_the_same_submission_as_keep_to_budget_recheck`, `pending_epochs_retires_under_budget_without_unbounded_growth`, `held_piece_stamps_last_named_epoch_at_execution_not_submission`, `pool_alias_share_splits_when_remapped_to_different_pages` and `pool_alias_refresh_checks_only_textures_over_changed_ranges` (`textures.rs`).
## macOS stats overlay

`BAREMETAL_STATS_HUD=1` shows the optional Ocean Drive statistics panel at the top left of the macOS game window. Click its coral corner to switch between details and FPS, CPU and used RAM. Only the corner receives clicks. The window title and HUD share a half-second sample of the game’s present calls. Metal can return zero presentation timestamps while the picture is moving (#348). About once per second it samples process CPU time as a fraction of active logical CPU capacity and reads the process memory footprint in decimal GB. The HUD shows a dash until the first measured game present and zero when the game issues no further presents over a sample. CPU and the footprint share of physical RAM change colour at 75% and 90%. FPS changes colour below 30 and 15. These colours indicate utilization and frame rate, not macOS memory pressure. The host checks the running process for Rosetta translation independently of its native launch path.
## A root constant first read at a join (#272)

A root parameter's SGPR has no value until something reads it: the first read loads it, in the entry block (`user_at`). A join could be that first read and didn't load it. The title copies such a register away, clears it for a 64-bit address (`s_mov_b32 s11, s9`, `s_mov_b32 s9, 0`, a load through `s[8:9]`) and copies it back. Both edges of the join after that branch bring the input itself, and nothing reads it before. Lockstep's paired form found no value on those edges and refused the program with "a join of mismatched values". `fill_phis` now loads such an argument as any first read does. The load sits in the entry block, so it holds on every edge. Test: `console_tests::a_root_constant_first_read_past_a_join_is_loaded_there` (paired form, both arrival orders; refused with that reason without the change).

Swept on the kept corpus (21,598 containers, against #256's branch f2a7e225): 16 newly translated, 0 regressions, 0 changed outputs. The 16 are every program refused with this reason: the 10 that #256 sent to the paired form, and 6 that were already refused on `dev`.

## UI glyph atlases: once-per-frame whole probes (#229)

In a 420 s Series S world trace (`BAREMETAL_BVH_BUILDER=0`, `BAREMETAL_TRACE_CONTENT`), the UI text atlas (single-mip 2D `A8_UNORM`, DXGI 65, `2048x2048`, 4 MiB, `0` copies recorded into it) held 284,437 non-zero texels in title memory while its host texture held 279,058: 5,379 newly rasterised glyph pixels (`x=815..1033, y=241..287`) were missing from the host texture, while one background scanner round took 22 to 25 s (`~23,500` watched textures, `~5.9 GiB`). Keeping partial-rewrite caches in `hot_keys` under `sampled_sees_writes` (#233) still left those glyphs missing for four reasons:

- `stay_hot` set `sampled_sees_writes = true`, backing whole checks off to `WHOLE_EVERY << WHOLE_BACKOFF_MAX` (256 visits) across `1,500..3,500` hot keys and gating them on `*spare < WHOLE_SPARE` (1 MiB, spent by the first few streamed textures in a round).
- An `A8_UNORM` atlas with fewer than two missed-sample rewrites (its earlier glyphs hit one of the 8 sampled pages, or were already present at its first upload) never reached `GLYPH_CACHE_REWRITES`.
- `probe_nonzero` checked only one 256-byte window in the middle of a blank single-mip texture, missing a first glyph shelf packed near the top (`y = 0..47`).
- At boot, 26 small static single-mip `A8_UNORM` UI masks (`< 0.6 MiB` total across all 64 non-atlas boot textures) upload non-blank; under #258 (`awaits_first_write`) they stay sampled in `hot_keys` until a first write, so treating every single-mip `A8_UNORM` as a whole-probed glyph cache filled a small glyph-probe cap ahead of the `2048x2048` atlas.

`TextureInfo::is_alpha_atlas` matches single-mip 2D non-target non-UAV `A8_UNORM` textures of `MIN_ALPHA_ATLAS..=PROBE_WHOLE` (`256 KiB..=4 MiB`, a guess: `512x512` up to `2048x2048`; first-upload non-blank atlases enter `hot_keys` via #258's `awaits_first_write`), and `Tracked::is_glyph_cache` restricts `GLYPH_CACHE_REWRITES` (2, a guess) and uploaded alpha atlases to single-mip 2D non-target non-UAV textures of at most `PROBE_WHOLE` so mip-streamed world textures never pin `hot_keys`. Live glyph and blank-alpha atlases sit in their own `Title::glyph_keys` list with a rotating `glyph_cursor` (avoiding any scan of `hot_keys`/`blank_keys` under `TITLE`) and are probed whole at most once per frame (`glyph_probe_frame`, bounded by `MAX_GLYPH_PROBES = 16` and `GLYPH_PROBE_BUDGET = 16 MiB`, guesses) before `hot_keys` and `blank_keys` start their own `PROBE_BUDGET` timers (`probe_nonzero_whole` while blank), while accounting their elapsed time and `WHOLE_PROBES` bytes in `BAREMETAL_TRACE_TEXTURE_SYNC`.

Measured on an M5 Pro (48 GB, Series S, 420 s warm runs, `BAREMETAL_TRACE_TEXTURE_SYNC=1`, `BAREMETAL_TRACE_CONTENT` at 230 s): probing every submission read 508.6 MiB/s whole in the steady world (`off-lock hot` 122.3 ms/s, boot `blank` 62.1 ms/s); probing `glyph_keys` once per frame on top of #258 brought steady-world whole reads down to 112.0 MiB/s (`off-lock hot` 94.2 ms/s, boot `blank` 30.5 ms/s, `0` ms under the lock; pre-#258 `dev` was 60.5 MiB/s and 65.5 ms/s), and when title memory added 2,270 glyph pixels mid-world (`279,058 -> 281,328`), `<key>_host.ppm` held all 281,328 non-zero pixels (0 missing, 0 lost), reaching frame 3034 with 0 GPU errors. Tests: `native::tests::texture_tests::a_glyph_written_into_a_4_mib_atlas_long_after_its_last_change_uploads_next_submission`, `native::textures::offlock_probe_tests::a_glyph_cache_stays_hot_after_its_window`, `native::textures::offlock_probe_tests::glyph_probes_run_once_per_frame_rotate_cursor_and_leave_round_budgets_intact`.

## Compressed colour exports to integer targets (#13)

World pixel programs `cba42e6f40917fe3` (`integer_targets = 0b100`, `exp mrt2 ... compr`) and `134f45123d4ef042` (`integer_targets = 0b1`, `exp mrt0 ... compr`) pack 16-bit integer outputs with `v_cvt_pk_u16_u32` and export them with `compr`. `Lower::export` refused every compressed colour export whose target output element had `comp != 9` (`"a compressed export to an integer target"`), because the half unpack unconditionally called `legacyF16ToF32`.

`Lower::export` and `Lower::inst_reads_only_half` now accept compressed colour exports for DXIL integer output `ComponentType`s (`comp == 5` U32 unsigned, `comp == 4` I32 signed; today `Format::is_integer` and `Options::integer_targets` only produce `comp == 5`) alongside float (`comp == 9` F32): unsigned 16-bit halves are zero-extended (`And 0xFFFF` / `LShr 16`) and signed 16-bit halves are sign-extended (`Shl 16` + `AShr 16` / `AShr 16`), storing `.i32` without `legacyF16ToF32`.

Verified:
- Both `cba42e6f40917fe3` (`integer_targets = 0b100`) and `134f45123d4ef042` (`integer_targets = 0b1`) now translate and convert through Apple's Metal Shader Converter (11,888-byte and 14,104-byte metallibs).
- Full corpus sweep (40,648 containers, `BAREMETAL_PAIRED_WAVES=1`, default `integer_targets = 0`, against `dev` `a6949218`): 39,629 ok, 1,019 refused; **0 regressions, 0 changed outputs** (confirms the float path is unchanged; the integer path is exercised by the two world shaders above and the unit/Metal tests below).
- Tests: `baremetal-shader` `emit::export_tests::compressed_export_to_integer_targets_unpacks_16bit_integer_halves`, and real Metal GPU execution `baremetal-gpu` `native::tests::mesh_tests::a_pixel_program_writes_compressed_16bit_halves_to_integer_targets` (`Rgba16Float`, `Rgba16Uint`, and `R16Uint` targets rendered in one pass with bit-15 values `0x8123`/`0x8055` preserved).

## Pixel discard `s_cselect` / `s_cmov` using the discard lane mask (#13)

Many pixel programs follow a discard (`s_andn2_b64 s_live, s_live, s_killed`, matched by `Lanes::kills`) with `s_cselect_b64 exec, exec, 0` before `s_cbranch_scc0 .kill_exit`. `Lanes::masks_in_order` already rewrites the `s_andn2_b64` into a host `discard(s_killed)` while keeping `s_live` as the surviving+helper mask (`self.scc_lane[scc] = m`), so the closing `s_cbranch_scc0` takes `m` and keeps helper lanes in lockstep. `s_cselect`, `s_cmov`, and split 32-bit `SplitPair::Select` (`crates/baremetal-shader/src/structure.rs`) ignored `self.scc_lane` and created `Atom::Uniform(scc)` instead, which contradicted the branch, left a spurious guard on the fallthrough path, and forced lowering to read the live-lane mask `s_live` as data (refusing whenever `s_live` held lanes outside the narrowed branch's `EXEC`).

`Lanes::select_scc` now reuses `self.scc_lane[scc]` whenever `!self.lockstep` and `scc` was written by an instruction in `self.kills` (leaving non-discard `s_andn2_b64` selects on `Atom::Uniform(scc)` so wave-wide semantics are preserved).

Verified:
- Full corpus sweep (40,648 containers, against `dev` `5094c66b`): **+35 newly translated** (`39,649 -> 39,684` ok, `999 -> 964` refused: 26 `a lane mask holding lanes elsewhere read as data: not written by a scalar ALU instruction`, 6 `shifted on the host's lanes`, 3 `a program input`; all 35 are `Ps` programs with `s_cselect_b64 exec, exec, 0` after a discard), **0 regressions**, **0 refusal changes**, **110 changed outputs** (all 110 are `Ps` programs with the same post-discard `s_cselect_b64 exec, exec, 0` pattern where `dev` previously emitted a spurious ballot guard; **0 unexplained**). All **35/35** newly translated and **110/110** changed outputs convert cleanly through Apple's Metal Shader Converter (`145/145`).
- Tests: `structure::tests::discard_cselect_and_cmov_use_discard_lane_mask_instead_of_uniform_scc` (positive `s_cselect_b64` and `s_cmov_b64` plus negative non-discard `s_andn2_b64`), and `emit::export_tests::pixel_discard_cselect_exec_translates_without_reading_live_mask_as_data` (refused as `"a lane mask holding lanes elsewhere read as data: a program input"` without the fix).

## Constant-`EXEC` branches and wave-1 LDS count broadcasts in mesh programs (#13, #12)

Two-wave 128-lane mesh programs save a constant lane-0 mask (`s_mov_b64 exec, 1; s_mov_b64 s[8:9], exec`) and in wave 1's epilogue (after an `s_barrier` publishing wave 0's vertex and primitive counts to LDS) run `s_mov_b64 exec, s[8:9]; s_cbranch_execz`, then `v_mov_b32` of a constant address, `ds_read_b32`, and `v_readfirstlane_b32`. Two bugs compounded there on 32-lane hosts:

1. `Lanes::branch` (`crates/baremetal-shader/src/structure.rs`) lowered `s_cbranch_execz` as per-lane `not(exec)` even when `EXEC` held a directly-moved non-zero constant bitmask (not masked with entry `EXEC`). Lanes 1..63 branched around the wave-wide `v_readfirstlane_b32` writes — refusing 35 mesh programs (including live world programs `f89a0ef85ac9fbda` and `5b54d21b22f3c507`) as `"a lane mask read as data"` when `v_readfirstlane_b32` overwrote the saved mask register, and leaving lanes 1..63 with stale counts in thousands of already-translated mesh programs. `Lanes::nonzero_const_exec` now resolves `s_cbranch_execz` to `Bool::FALSE` and `s_cbranch_execnz` to `Bool::TRUE` for directly-moved non-zero constant bitmasks (leaving `s_and_saveexec_*` per-lane for partial waves), while per-instruction guards keep vector operations restricted to the mask's lanes.
2. In wave 1's branch (`once_blocks` is false, so `mesh_first_lane`'s group barrier cannot run), `v_readfirstlane_b32` fell back to host `waveReadLaneFirst`. On 32-lane Apple Silicon hosts, wave 1's upper half (lanes 96..127) read lane 96's unwritten VGPR instead of lane 64's `ds_read_b32` result (reproduced on Metal in `mesh_tests::a_two_wave_meshlet_reads_wave0_counts_behind_const_execz`: 328 lit pixels instead of 344, dropping primitives 96..99). `Lower` (`crates/baremetal-shader/src/emit/lower.rs`) now tracks constant `v_mov_b32` addresses (`guarded_const`) and guarded post-barrier `ds_read_b32` reads in LDS-write-free barrier phases (`lds_read_phase_clean`, `guarded_uniform`): using the constant address avoids out-of-bounds inactive-lane LDS loads and lets a matching `v_readfirstlane_b32` under the same guard take the uniform loaded word directly across both 32-lane halves without a wave op or group barrier.

Verified:
- Full corpus sweep (40,648 containers, against `dev` `5094c66b`): **35 newly translated** (39,649 -> 39,684 ok; 999 -> 964 refused; all 35 are wave64 128-lane mesh programs and all 35 convert cleanly via Apple MSC), **0 regressions**, **0 refusal changes**, **7,208 changed outputs** (all 7,208 accounted for: 6,911 mesh programs with both constant-`EXEC` branch and guarded post-barrier `ds_read_b32 -> v_readfirstlane_b32`, including 6 newly translated on `dev` by #279; 203 mesh programs with guarded post-barrier `ds_read_b32 -> v_readfirstlane_b32`; 34 mesh programs with guarded constant-address `ds_read_b32`; 49 compute programs with constant-`EXEC` branches; 11 compute programs with predicated/guarded constant-address `ds_read_b32`; all 60 changed compute + 40 sampled changed mesh programs verified 100/100 via Apple MSC).
- Tests: `structure::tests::nonzero_constant_exec_branch_is_not_per_lane`, `emit::graphics::tests::a_mesh_program_reading_first_lane_behind_a_constant_execz_branch_translates`, `emit::export_tests::guarded_post_barrier_lds_first_lane_read_in_wave_divergent_mesh_block_needs_no_wave_op` (including negative same-phase check), and real Metal GPU test `baremetal-gpu` `native::tests::mesh_tests::a_two_wave_meshlet_reads_wave0_counts_behind_const_execz` (344/344 lit pixels across 8 runs).

## 64-bit scalar ops on two 32-bit registers, and masks swapped in half by half (#12)

The title's programs sometimes work on two SGPRs at once with a 64-bit scalar op, where each dword is its own register. These rules follow the ISA's per-dword meaning of those ops, so they guess nothing about the console:

1. **A 32-lane program's `s_mov_b64`** (`structure::Lanes::pair_dword`). An example is `s_mov_b64 s[24:25], s[58:59]` moving a compare's mask beside a float, or two masks.
   - Each destination dword is a copy of the source's same dword, so a copied mask is that mask, as an `s_mov_b32` copy already was.
   - Before, `Lanes::sop` took only `_b32` ops in a 32-lane program, so such a dword was `Atom::Opaque`. A pixel program then refused it ("an opaque lane mask"), and a compute program rebuilt the mask's number by ballots and tested its own bit of it.
   - Only the move is taken. The bitwise 64-bit ops set SCC from both dwords, which a mask of one dword does not give (a-sheff's review, #339), and only the move was found in use across the 307 world-corpus programs the first form of the rule touched.
2. **Moving a mask and data by one `s_mov_b64`** (`Lower::sop`) in pixel, vertex and mesh programs.
   - The data dword is moved as data.
   - The mask dword is given no value, so it is read as a mask, as any other is, and never as a host ballot's number.
   - Before, with the mask in the low dword, the whole move was refused as a mask op, and the float became "a lane mask read as data".
3. **In compute, a 32-lane 64-bit scalar op that writes no EXEC** (`Lower::sop`, `console_move`).
   - Both dwords are worked out as numbers, and SCC is of both. With the console's lanes, a mask's number is the console's (a ballot on its lanes).
   - Before, such an op was refused whole once its low dword was a mask. Its dwords lost their numbers, and its SCC was the low dword's mask alone.
   - Without this, rule 1 regressed one world program (`1f55cd2d`). There, a pair of masks moved by `s_mov_b64` is swapped with VCC by three `s_xor_b64`, and the swapped high dword, a copy of a mask, is read only as a number.
4. **A wave64 mask moved into VCC half by half** (`Lanes::unwrap_half_step`): the low dword is moved by `s_mov_b32` and the high one swapped in by three `s_xor_b32`. The swap's last XOR gives back the dword swapped out (`structure::xored_back`), so it is followed as the move is.
5. **`Lower::left_bit`** evaluated a 64-bit op's high destination dword from the operands' low dword. It now reads the same dword: inline constants are sign-extended, and a literal's high dword is not known.

Swept on the 40,617-container world corpus against `dev` ecf0c5fe (paired waves on).

**50 newly translated, 0 regressions.** Refusals go from 503 to 453.
- 32 pixel programs refused as "an opaque lane mask": 21 through rule 1, 4 through rules 1 and 2, and 7 through rule 4.
- 15 pixel programs refused as "a lane-mask join of an untracked mask: a value the translation could not make": 13 through rule 1, 2 through rule 4.
- 2 compute programs refused as "a lane mask read as data", through rules 1 and 3 together: an `s_mov_b64` of a mask beside data that a swap of masks by `s_xor_b64` follows.
- 1 compute program refused as "a descriptor read only as data", through rule 1.

**2 now stop at another reason**, both pixel, through rule 4: from "a lane-mask join of an untracked mask: data, on the host's lanes" to "a lane mask read after a loop its lanes leave at different passes".

**350 outputs changed.** Each was attributed by sweeping with one change switched off; none comes from rule 5.

| programs | stage | rules | what changed |
|---:|---|---|---|
| 329 | compute | 1 and/or 3 (6 from rule 3 alone) | see below |
| 18 | pixel | 1 | a dword of an `s_mov_b64` read as a mask is now the source's mask, where it was an opaque number refused or tested per lane |
| 3 | pixel, vertex | 4 | the same, for a mask moved and swapped into VCC half by half |

In the 329 compute programs, a mask dword moved by `s_mov_b64` is read as the source's mask rather than as its own bit of a rebuilt ballot number, and a 64-bit op whose low dword is a mask now also gets each dword's number and SCC of both. The 6 compute programs changed by rule 3 alone hold `s_xor_b64` swaps of mask pairs only. Their dwords had no number before and were read only as masks, so they now get numbers as well.

Metal value tests check that these new forms give the console's results. That each changed output is the same computation as before is reasoned here, not tested: a ballot on the console's lanes is that mask's register value bit for bit, and a compare's mask holds 0 outside the EXEC it was made under, as the console's register does.

**Apple's converter:** the DXIL of all 400 programs newly translated or changed converts with `metal-shaderconverter`, with 0 failures.

**How the new programs translate.** Join fills were logged on both trees, and each arm the new programs use that base never reached was recorded.
- Most reach the edge whose value was missing through a now-tracked mask, or through the proof-based arms: unneeded edges, a lane function the structure knows, a uniform join's number.
- 12 of the 50 also reach the existing `no_mask_lane_on_edge` rule ([native-host.md](native-host.md), "Three more forms of a per-lane join", partly a guess), now that the other edges' masks are tracked. No new guess is made.
- `9fa6bb5d` (compute, "a descriptor read only as data" on base) translates because a now-tracked mask makes the edge that brought the descriptor dword unneeded.

**Loop check.** A mask dword given a number by rule 3 is read as that number before `Lower::left_loop_mask` runs. Probed over the 400 programs: 20 hold such a read where that check would refuse the mask, and all 20 did so on base too, so that is not this change (#12, reported there). The two programs newly translated through rule 3 have none.

Tests:
- `emit::gfx_refusal_tests::a_32_lane_pixel_program_moving_a_mask_and_data_at_once_translates` (fails without rule 1 or rule 2).
- `emit::gfx_refusal_tests::a_pixel_mask_moved_and_swapped_half_by_half_into_vcc_translates` (fails without rule 4).
- `structure::tests::a_32_lane_move_of_two_registers_copies_each_dword_and_bitwise_ops_stay_opaque`.
- On Metal, in `baremetal-gpu`:
  - `addr_tests::a_32_lane_pixel_program_moving_a_mask_and_data_at_once_is_drawn`, where each colour channel checks one dword;
  - `addr_tests::a_pixel_mask_moved_and_swapped_half_by_half_into_vcc_is_drawn` (pixel programs run as 32-lane host waves, so it checks that VCC is the compare's mask);
  - `split_wave_tests::a_32_lane_pair_of_masks_swapped_with_vcc_keeps_each_dword` (the shape of `1f55cd2d`, refused without rule 3);
  - `split_wave_tests::a_32_lane_scc_of_a_64_bit_op_on_a_mask_and_data_is_of_both_dwords` (in compute, `s_and_b64` and `s_not_b64` with a low dword of 0 and a high one that is not: SCC 1, as rule 3 works them out). It passes without this change too. Rule 1 takes only the move, so it never makes a bitwise op's low dword a mask, and in pixel programs such a dword read as a mask is refused today, so no test can read it there.
- Rule 5 has no test of its own and changes no output in the corpus.

## On/off switches (#276)

An on/off `BAREMETAL_*` switch is read by `baremetal_core::env_on!` (once per call site) or `baremetal_core::env_on(name)`. A non-zero number is on (`1`, `2`, `12`; whitespace ignored). Unset, empty and `0` are off. Any other value (`yes`, `true`, `12x`) leaves the switch at its default and prints one warning per variable on stderr: `baremetal: NAME="yes" is not a switch value (use 1 for on, 0 or unset for off); keeping it off`. Before, 24 sites compared the value with `"1"`, so `BAREMETAL_PASS_TIMING=12` and a typo looked the same as a switch that found nothing. `baremetal_core::env_flag(name, default)` is the same for a switch that is on by default (the texture switches `BAREMETAL_PLACED_SHARE` and the like): unset leaves the default, `0` or empty turn it off. One change there: an empty value used to leave a default-on texture switch on, and now turns it off, like `0`. Switches whose value means more than on/off keep their own reading: `BAREMETAL_TRACE_RECORDS` (`1` means every pipeline, otherwise a list of hashes), the `1` token in the bake list (`textures/bake.rs`), and `BAREMETAL_TITLE_QOS` (`frame`, `all` or `1`). Tests: `switch::tests` in `baremetal-core`.

## Unit tests never bridge our objects (#148)

`baremetal-hle`'s unit tests call our methods straight through an object's table. `title::expose` gives an object a bridged table only once an image is mapped (`seh::unwind::any_image`), and one test maps one: `kernel::tests::native_module_paths_main_exports_dbghelp_and_callers`. While it was mapped, the readings and devices that `gameinput` tests made beside it got bridged tables. Those stubs expect to be called from title code, so the tests' direct calls jumped to garbage. That was the x86_64 lib binary's SIGSEGV in parallel runs: all six saved crash reports faulted in `gameinput::tests::pad` or `release`, none in environment code. Now `title::expose` does nothing in unit-test builds. The integration tests (`native_probe`) build the library without `cfg(test)`, so they still bridge. Test: `title::tests::objects_keep_their_table_while_a_test_maps_an_image`.

The dsp tests set `BAREMETAL_DUMP_DSP` and `BAREMETAL_GUESS_DSP` in the process environment, so streams of other tests running at the same time were dumped and numbered too. `dump_captures_the_titles_ir_blocks_and_output` then read another stream's `stream0_ir.f32`. Both switches now have a per-thread override for tests (`dsp::tests::DUMP_DIR`, `GUESS`), and the dump test reads its own stream's number. On an M5 Pro, the x86_64 lib tests with `--test-threads=8` went from 9 failed runs of 10 (dsp) and 5 crashed runs of 20 (`gameinput` with the kernel test) to 0 of 10 and 0 of 40.

## Paired form before the communicating schedule (#334)

A wave64 compute group of several console waves that the fast path refuses for LDS or a cross-half exchange in divergent code (`DIVERGENT_EXCHANGE`, `SPLIT_LDS`) can be taken two ways: round 3's communicating schedule, inside `emit_fast` (`lower/predicate.rs`, `lower/synchronized.rs`), or lockstep's paired form, tried only after `emit_fast` fails (`lockstep::retry`). So the schedule always won. It runs one console lane per host thread and makes each exchange between the two host halves of a console wave a group rendezvous (two barriers and a slot store and load per thread; `crates/baremetal-shader/docs/multi-wave-cost.md`). The paired form holds both halves in one host thread, so ballots and lane reads are its own host wave's operations, and only the title's `s_barrier`s are group barriers.

`emit_kept` now tries the paired form first for these programs (`paired_first`: compute, wave64, more than 64 threads, `paired_waves` on, round 3 not switched off, `lower::communicates` (round 3's own test), and **no atomic**: `lower::atomic` is a buffer, global or image atomic, or any LDS instruction other than a plain read, write, swizzle or permute, which covers LDS atomics such as `ds_add_u32` or `ds_max_u32` as well as `ds_append`/`ds_consume`, GWS and ordered count). That attempt runs `emit_fast` with `no_comm_waves` set and, when it is refused, `lockstep::retry` (the paired form) with the same options, and it takes nothing else: none of the rest of `emit_retried`'s chain (the per-lane scalar join shortcut, unrolled barrier loops, lockstep with barriers in group loops, #273). If both are refused, the program is translated by `emit_retried` with the options as given, exactly as before, so the schedule stays the fallback. Programs with atomics keep the schedule for now: no Metal test covers the paired form's atomics in a group of several console waves, and none of them was measured slow. `BAREMETAL_PAIRED_WAVES=0` and `BAREMETAL_NO_COMM_WAVES=1` keep their meaning, and both are part of the cache key as before.

Why the paired form is exact where it accepts a program (these are the checks it already makes for every program the schedule refuses, where it is the default retry, `shaders::paired_waves`):
- One console wave is one host SIMD group (`lower/paired.rs`): host lane `n` holds console lanes `n` and `n + 32`. Ballots, lane reads and first-lane reads are that SIMD group's own operations, so nothing crosses host waves.
- `structure::lockstep` makes every branch on a lane mask a test of the whole console-wave mask (the wide ballot), so the SIMD group follows one console program counter. EXEC stays a guard on each vector instruction. A branch it cannot make uniform is refused (`NOT_UNIFORM`).
- In the paired attempt a title `s_barrier` is accepted only in a block every thread reaches once (`once_blocks`): `GROUP_LOOPS` (#273) is off there. Otherwise the paired form refuses it (`UNEVEN_BARRIER`) and the program goes through `emit_retried` as before.
- LDS between console waves is ordered only by the title's own barriers, as on the console. Between the two lanes of one thread it is program order.
- Covered by: `split_wave_tests` (lane reads with a different EXEC per wave in groups of two and four waves, a ballot in a block one wave skips, per-lane loops sharing LDS with different trip counts per wave, the two lanes of a thread reading each other's LDS after one loops, `ds_append` per wave), the `console_tests` value emulators (`run_paired` against the schedule and the expected values), and the #273 loop tests.

- Measured before (dev 33606891, M4 Pro 48 GB, Series S, 1280x720, upscaler 6, 600 s on the newgame2 route, `BAREMETAL_PASS_TIMING=1 BAREMETAL_PASS_TIMING_BY_PROGRAM=1`, last 20 timing windows): compute `b0095eb50222e808`, a 16x16 LDS reduction with 9 title barriers and 22 first-lane reads, mostly behind `s_cbranch_execz`, ran once a frame at **10.86 ms a dispatch: 14.3% of all GPU time**. The next program was at 2.6%.
- Compute corpora, swept against `dev` 1bdb9cf2 (with #291 and #322), compute programs only, since the change gates on compute: r81 (2,763 programs) has **31** changed outputs and r57 (2,761) has **20** (1 in both). Neither has a regression or a newly refused program. Every changed output equals the one the same `dev` tree gives with `--no-comm-waves`. By construction it is `lockstep::retry`'s paired output, because the paired attempt returns nothing else that could differ from `dev`: an `emit_fast` success there is the fast path `dev` takes too. The changed programs use only plain LDS reads and writes (`ds_read*`, `ds_write*`, `ds_swizzle_b32`) and no atomics. In r81, 21 are acyclic and 10 have loops, with groups of 128 to 1,024 threads. The 4 programs the paired form refuses for an uneven `s_barrier` are unchanged, and so are the programs with atomics, LDS atomics included. The house scene's exposure program `92298455bb30ed0e` is not among them; its output is unchanged.
- After, headless, on the same route and switches with fresh copies, build a9b23fe8. Its output for `b0095eb50222e808` is the same as this rule's (fingerprint `261e96f09b8c17d8`). `b0095eb50222e808` drops out of the top 40 (each of its windows is under the 40th program's 9 ms), so it costs under ~0.4 ms a dispatch, against 10.86 ms. Total GPU time is 34.7 s against 36.6 s in the last 20 windows, last frame 2,298 against 2,179, 0 GPU errors, and the same refusals as `dev`. An earlier windowed A/B (build ea36d228, all 89 programs) showed the same picture as `dev` in matched scenes. Both runs translated cold, so the fps figures are approximate.
- Test (Metal): `split_wave_tests::a_group_sharing_lds_takes_the_paired_form_before_the_communicating_schedule`. In a group of four console waves sharing LDS across a title barrier and then reading a first lane behind an EXEC branch, the host's translation is the paired one, and both forms give the console's values. `split_wave_tests::a_group_sharing_lds_with_an_atomic_keeps_the_communicating_schedule`: the same program with a `ds_append`, and with a `ds_add_u32` (an LDS atomic that the earlier name test missed), keeps the schedule.

## Span refresh: null views and span entries only where something changed

`NativeHost::refresh_spans` runs at the start of every submission and does its work once per change of the pool table, which the world makes before nearly every submission. Two of its steps did the same work at every such change, whatever had changed:

- **Null views.** Every heap entry left with the null view because its buffer view's memory was not mapped (`NativeHeap::unmapped`, at most 4,096 a heap) was mirrored again, and almost all of them failed again. `NativeHeap::unmapped` now keeps each entry's view range, and an entry is tried again only when the pool table's change log (`PoolTable::changed_since`, as `follow_title_pages` and the pool-alias refresh use it) has a change over that range, rounded out to the title's 64 KiB pages (what `span` and `title_alias` look at). All of them are still tried when the log does not reach back to the last look, at the first look, and after the host registered a buffer in its own memory (`register_own_buffer`), which `own_buffer` may now resolve such a range through. A null-view entry resolves through the mappings over its own range and the host's own buffers only, so an entry with neither changed fails again as it did.
- **Span entries.** Finding the entries that show an old span buffer went through every entry in `NativeHeap::spanned` (dense pages over the whole heap). An entry names the span buffer it was given, so it can name an old one only after a span was made again (`span`, counted by `spans_made`) or after a span's layout went stale in this look. The last look already wrote again every entry that named an older buffer. With neither, the entries are not gone through (`spans_looked`, which is taken before the mirrors of a look because those can make spans again).

Measured before, on a diagnostic build of `dev` (M4 Pro 48 GB, Series S, 1280x720, upscaler 6, headless on the newgame2 route, `BAREMETAL_TRACE_FRAME_TIME=1 BAREMETAL_PROBE_PER_FRAME=1`, 889 world frames of 2,500 draws or more): `refresh_spans` took 7.4 ms median and 10.5 ms mean a world frame, in about 2 looks a frame. Of that, the null-view retries took 2.0 ms median and 5.4 ms mean (411 entries a frame on average; 98% failed again, and about 1% were over a range the log had changed), and going through about 8,600 span entries took 3.4 ms median and 3.2 ms mean, with about 6 entries a frame written again. The rest is the mirror cache check (0.9 ms) and span layouts (0.7 ms).

Test: `mirror_tests::null_view_entries_are_tried_again_only_where_their_memory_changed`. A remap elsewhere tries no null view and goes through no span entry. A page mapped under three of four null views tries those three, and they resolve. A buffer registered in the host's own memory tries the one left, and it resolves. A page remapped under a span writes its entry again.

## Page-straddling root-view loads into pool chunk offset 0 (#14, #5)

`Lower::title_load_tail` (`crates/baremetal-shader/src/emit/lower.rs`) handles multi-dword raw buffer loads (`buffer_load_dwordx2`/`x3`/`x4`) through root views that cross a 64 KiB title page boundary. It looked up the last dword's page and pool-chunk offset `o2`, subtracted `last = 4 * (count - 1)` to form `base = o2 - last`, and issued a single multi-channel `rawBufferLoad.f32(h2, base, ...)` with mask `(1 << count) - 1`. Whenever the second 64 KiB page sat at offset 0 of its 2 GiB pool chunk (`pool_at % 0x8000_0000 == 0`), `o2 < last`, so `base` wrapped in 32-bit unsigned arithmetic to `0xFFFF_FFF4..0xFFFF_FFFC`. Apple's Metal Shader Converter lowers `rawBufferLoad` with 64-bit unsigned address bounds checking (`uint64_t(base) + 4 * k >= buf_size`), so every channel on the second page was rejected as out of bounds and silently read `0.0` (the other straddling helpers, `tail_pick` and `tail_store`, already add `4 * k` in 32-bit before scalar single-dword accesses, so their addresses wrap back to `0` safely).

In live headless Series S runs, multi-page mesh root views hit this boundary on pool 19's 2 GiB chunk starts: 17 hits in one run (`0xc3b510000 -> 0xc3b520000` at `pool_at=0x100000000`, 4 GiB chunk 2; `0x863f48000 -> 0x863fa0000` at `pool_at=0x180000000`, 6 GiB chunk 3) and 19 hits across 6 mesh roots in a second run (`0xdbcd60000` at `pool_at=0x80000000`, 2 GiB chunk 1).

`Lower::title_load_tail` now emits one scalar single-dword `rawBufferLoad.f32(h2, off2, ...)` per channel `k in 1..count`, with `off2 = o2 - 4 * (count - 1 - k)` (or `o2` for the last channel `k == count - 1`), and keeps channel 0 directly from the first-page load. For every channel that lies on the second page, `o2 >= 4 * (count - 1 - k)` so `off2` never underflows; channels still on the first page wrap out of range and are discarded by the select.

Verified:
- Full corpus sweep (40,649 distinct containers, `BAREMETAL_PAIRED_WAVES=1 BAREMETAL_CONSOLE_COMPUTE=1`, against `dev` `33606891`): `39,720 ok`, `929 refused`; **0 newly translated**, **0 regressions**, **0 refusal changes**, **14,751 changed outputs** (all 14,751 are shaders emitting `title_load_tail`: `7,581` guessed `FSPG` vertex/mesh programs, `6,606` `FSSM` mesh programs, `527` `FSSM` vertex programs, and `37` `FSSM` compute programs; `0` pixel programs; `0` unexplained). Sampled `97/97` changed outputs across all stages (`37 Cs`, `39 Ms`, `21 Vs`, including `3ca7b326a71d3c52`, `6eedbc0771df10ab`, `494c5beee0ff082b`, `882797cbb4999358`) convert cleanly through Apple's Metal Shader Converter.
- Tests (real Apple Silicon Metal GPU execution in `crates/baremetal-gpu/src/native/addr_tests.rs`, both failed before the fix reading `0` from page 2 and pass after): `a_vertex_fetch_straddling_into_pool_offset_zero_reads_each_dword_where_the_title_has_it` (`buffer_load_dwordx2`) and `a_root_buffer_load_dwordx4_straddling_into_pool_offset_zero_reads_each_dword` (`buffer_load_dwordx4` across all three straddle alignments `on_first = 1, 2, 3`).

## Dead-edge precision for interpolation, descriptor, and mask joins (`Lower::dead_on_edge`, #13)

Pixel and compute programs often reuse a VGPR or SGPR across mutually exclusive branches: e.g. writing `v_interp_p1_f32` (the first half of an interpolation) on one arm, selecting away from that register on the arm's lanes with `v_cndmask_b32`, and overwriting the whole 32-bit VGPR with `v_mov_b32`, `v_cvt_f32_f16`, or a load before any lane on that arm reads it. `Lower::dead_on_edge` (`crates/baremetal-shader/src/emit/lower.rs`) previously failed to prove those incoming phi edges dead for five reasons:

1. **No forward lane-path conditions (VGPRs only):** it did not carry the incoming edge's `st.reach[pred]` / `st.exits[pred]` conditions, forward `LaneExit::Branch` conditions, or mask phis decided along forward edges (`Bools::atom_bool`), clearing path facts on back edges (`rpo[t] <= rpo[b]`). Lane-divergent path facts are restricted strictly to per-lane VGPRs (and cleared if a pure op taints an SGPR/SCC): wave-wide SGPRs/SCCs run both arms of a divergent branch on the console and keep an empty lane path so wave-level checks such as `SCALAR_LANE_JOIN` cannot prune the opposite arm.
2. **`v_cndmask_b32` treated both data operands as unconditionally read:** it now checks `src0` only where the select mask is false and `src1` only where it is true (after checking that the mask register itself is untainted).
3. **Synthetic kept-destination VGPR reads (`ir.rs`):** `ir.rs` adds every written VGPR to `inst.reads` for inactive lanes, so full 32-bit overwrites looked like reads of the stale VGPR. `Lower::writes_without_reading_dst` skips those synthetic destination entries for pure full-width overwrites (excluding SDWA, DPP, single-half 16-bit writes, `v_cvt_pk_u8_f32`, `v_fma_mix*`, `v_fmac*`/`v_mac*`/`v_dot*`/`v_pk_fmac*`, `v_swap*`, `v_writelane*`/`v_permlane*`/`v_movrel*`, `v_interp_p2*`, `_d16`, and partial/LDS/TFE/LWE loads, while allowing full 32-bit `v_cvt_f32_f16`). For guarded overwrites covering all lanes on `path`, the register is removed immediately when no cross-lane VGPR instruction (`DPP`, `v_readlane`, `ds_swizzle`, etc., cached in `cross_lane_vgprs`) reads it in the program, and otherwise kept with a `Bool::TRUE` sentinel so per-lane readers see it dead while cross-lane readers stay conservatively refused (#135).
4. **`src_scc` after uniform `s_cbranch_scc0`/`s_cbranch_scc1`:** `Lower::branch_known_scc` folds `Operand::Const(253)` (`src_scc`) to `0` or `1` when read in a single-predecessor block whose predecessor closed with `s_cbranch_scc0`/`s_cbranch_scc1` on that exact single-atom `Atom::Uniform(scc)` condition (leaving per-lane `scc_lane` branches untouched), and `Lower::konst` now also requires `st.guards[b][i].is_none()` and no VOP3 float modifiers on `v_mov_b32`.
5. **RPO worklist and BDD/guard fast paths:** switching `dead_on_edge` from DFS to an RPO-ordered `BTreeMap` worklist merges diamond joins before visiting them (preventing `visits`-cap blowups on diamond chains); `Bools::meet_in` (`crates/baremetal-shader/src/structure.rs`) resolves same-node contradictions and single non-constant OBDD nodes in 0 splits with bounded `meet_bounded` calls inside `dead_on_edge`, and `dead_on_edge` skips `touches` when `tainted` holds no scalar/mask values or the block's guard is unchanged.

Verified:
- Full corpus sweep (40,648 containers, `--no-cache`, `-j 4`, against `dev` `1bdb9cf2`): **+60 newly translated** (`39,731 -> 39,791` ok, `917 -> 857` refused; total CPU time **-15.5%**, 424.2 s vs 514.4 s on `dev`), **0 regressions**, **4 refusal changes** (all 4 moved past `"a lane mask read as data"` to `"a descriptor read only as data"`), **58 changed outputs**. Newly translated breakdown: **22/22** `"the first half of an interpolation"` (100%, 0 remaining in the corpus, including live world `1e359a620e5eee2e`), **2/2** `"a lane mask holding lanes elsewhere read as data: shifted on the host's lanes"` (100%, 0 remaining), **12** `"a descriptor read only as data"`, **12** `"a lane mask read after a loop its lanes leave at different passes"`, and **12** `"a lane mask read as data"`.
- All **58/58 changed outputs accounted for** (`HostShader` metadata identical on 58/58, **0 unexplained**): 33 `Ps` avoid 7–8 `Stop::Retry` passes (`bad_len=0` on pass 1 instead of poisoning dead lane-mask phis); 10 `Ps` prove interpolation edges dead directly (`bad_len=0`, `kept_zero=0`) instead of retrying or using `#5`'s kept-zero fallback; 1 `Ps` (`5067d502a1b4ffb4`) translates on pass 1 without enabling `barycentrics`; 1 `Ms` (`9aae2e2d80abafe1`) drops from 5 to 3 `Stop::Retry` passes (`bad_len` 108 -> 97, `kept_zero` 36 -> 15, emitting real values instead of 21 silent zeros); and 13 `Cs` (8 `mask_dword`, 5 `copied_number`) prove SGPR phi edges unread purely via `branch_known_scc` on single-predecessor uniform `s_cbranch_scc0`/`s_cbranch_scc1` edges (empty lane path) followed by unguarded overwrites.
- Apple Metal Shader Converter: **60/60** newly translated and **58/58** changed outputs convert cleanly (**118/118**, `msc_fail=0`).
- Tests: `structure::tests::atom_bool_and_meet_bounded_shortcuts`, `emit::lower::tests::dead_on_edge_tracks_path_cndmask_full_overwrites_and_branch_scc`, `emit::lower::tests::scalar_written_in_divergent_then_and_read_in_else_triggers_scalar_lane_join`, `emit::export_tests::first_half_of_interpolation_skipped_by_cndmask_and_overwritten_translates`, and real Metal GPU value tests in `baremetal-gpu` `native::tests::stale_tests` (`dead_edge_cndmask_and_guarded_full_overwrite_produce_exact_values_on_metal`, `dead_edge_branch_known_scc_selects_clean_arm_on_metal`, `scalar_written_in_divergent_then_reaches_else_lanes_on_metal`).

## Wave-uniform VGPR compares in mesh programs (#13, #12)

GFX10 has no scalar floating-point unit or scalar image gather, so uniform float calculations (from CBV/SGPR loads and explicit-LOD read-only `image_gather4_lz` lookups on uniform coordinates) run in VGPRs before `v_cmp_*` + `s_and_b64 ..., exec` recovers a scalar boolean in `SCC` (for example `s_mul_i32 sN, 1.0, src_scc` or `s_cselect_b32`). `Lower::uniform_atom` rejected every VGPR operand (`Reg::V(_) => false`), leaving `SCC` unmodelled and refusing 54 wave64 vertex-as-mesh programs (`0417ed059965af63`, `013027be4fe0c149`, `535a4b6ec5a322f2`, `71fc1bdd14720e1a`, `cb6a7370f1e15445`, ...) as `"a lane mask read as data"`.

- **`Lower::uniform_atom_on`, `uniform_vgpr`, `uniform_scalar`, `uniform_operand`** (`crates/baremetal-shader/src/emit/lower.rs`): used by `uniform_and_exec` and `uniform_with_exec` (leaving `uniform_atom` unchanged for DPP). Accepts a `v_cmp_*`/`v_cmpx_*` compare (no DPP, no carry) whose VGPR operands are non-phi chains of allowlisted pure full-width 32-bit VALU ops (allowing full-dword SDWA `dst_sel == 6` and checking `v_fmac_f32`'s accumulator) and explicit-LOD read-only image gathers/samples (`image_gather4_lz`, `image_gather4_l`, `image_sample_lz`, `image_sample_l` with `!d16 && !tfe && !lwe && !cache.glc`) whose `EXEC`, block reach, and instruction guard all cover every lane reaching the compare's block (`st.reach[use_b]`, without narrowing to `EXEC`, so lanes outside a narrowed unbranched `EXEC` cannot read a stale per-lane VGPR value). Scalar operands unwrap `s_mov`, three-XOR swaps, and SGPR spill restores via `copy_of` and exclude lane masks as well as `v_readfirstlane_b32`/`v_readlane_b32`.

Verified:
- Full corpus sweep (40,648 containers, `--no-cache -j 4`, against `dev` `1bdb9cf2`): **+54 newly translated** (`39,731 -> 39,785` ok, `917 -> 863` refused; all 54 are `FSPG` stage 0 vertex-as-mesh programs formerly refused as `"a lane mask read as data"`, disjoint from `#342`), **0 regressions**, **0 changed outputs**, **0 refusal changes**. All **54/54** newly translated outputs convert cleanly through Apple's Metal Shader Converter (`msc_fail=0`).
- Tests: `emit::graphics::tests::a_mesh_program_tests_a_compare_of_a_wave_uniform_vgpr_chain` (positive branched and unbranched full-EXEC chains plus negative per-lane VGPR, narrower-EXEC write, unbranched narrowed-EXEC write, and `v_readfirstlane_b32` counterexamples), and real Metal GPU execution `baremetal-gpu` `native::tests::mesh_tests::a_mesh_uniform_vgpr_compare_scales_output_via_src_scc_on_metal`.

## Uniform masks under disjunctive `EXEC` in mesh programs (#13, #12)

194 wave64 vertex-as-mesh programs (`015d08bce0d3db43`, `03586e84c9f68bf4`, `0d9b154f333fc74c`, ...) test a uniform compare's mask with `s_andn2_b64 s[..], exec, vcc; s_mov_b32 sN, src_scc; s_cmp_lg_i32 sN, 0; s_cbranch_scc0` inside a narrowed disjunctive `EXEC` of the form `exec = a & (!b | !u)` (where `a` and `b` are per-lane compares and `u` is a uniform scalar test) with `vcc = exec & uniform_cmp`. `Lower::uniform_with_exec` previously required `Bools::decides(&[(exec, true)], atom)` for every non-uniform atom in `support(m)`. Because `b` can be either false or true when `exec` holds (via `!u`), `decides` returned `None`, leaving SCC unmodelled and refusing the program as `"a lane mask read as data"`, even though `b` cancels out on every active lane of `EXEC`.

- **`Bools::agrees_on`** (`crates/baremetal-shader/src/structure.rs`): memoized OBDD check proving `exec => (m == m[fixed])` across every assignment to all atoms (bounded by `MAX_MEET`, returning `false` conservatively on budget exhaustion).
- **`Lower::uniform_with_exec`** (`crates/baremetal-shader/src/emit/lower.rs`): keeps the `decides` fast path when every non-uniform atom in `support(m)` is decided by `exec`; when `1..=4` non-uniform atoms remain undecided and `exec != Bool::FALSE`, checks assignments to those atoms and returns the first `fixed` proved exact by `Bools::agrees_on(exec, m, &fixed)` (still gated by the existing `uniform_with_exec` guess that `EXEC` is non-empty when reached).

Verified:
- Full corpus sweep (40,648 containers, `--no-cache -j 4`, against `dev` `1bdb9cf2`): **+194 newly translated** (`39,731 -> 39,925` ok, `917 -> 723` refused; all 194 are `FSPG` stage 0 vertex-as-mesh programs formerly refused as `"a lane mask read as data"`), **0 regressions**, **0 changed outputs**, **0 refusal changes**. All **194/194** newly translated outputs convert cleanly through Apple's Metal Shader Converter (`msc_fail=0`).
- Tests: `structure::tests::agrees_on_proves_uniform_equivalence_under_disjunctive_exec`, `emit::graphics::tests::a_mesh_program_tests_a_uniform_mask_under_a_disjunctive_exec` (fails on `dev` with `"a lane mask read as data"`), and real Metal GPU execution `baremetal-gpu` `native::tests::mesh_tests::a_mesh_uniform_mask_under_disjunctive_exec_branches_cleanly_on_metal` (checks all four `(sign(s8), bit0(s8))` combinations).

## Output stores follow their values (#181)

The export lowering (`Lower::export`) makes every channel's value first and then emits the
`storeOutput`, `storeVertexOutput` or `storePrimitiveOutput` calls of the export back to back. It
used to store each channel as soon as its value was made, so a float cast or a 16-bit conversion
of the next channel sat between two stores of one output. Apple's Metal Shader Converter gathers
the component stores of one output into a vector at the first of them, and the library it wrote
then used that later value before its definition: `metal-as` refuses such a module ("Instruction
does not dominate all uses"), and Metal's compiler failed on mesh programs whose outputs a pixel
stage reads. Only the order of instructions inside the export's block changes, so the DXIL of
most programs with exports differs byte for byte from before while what they compute does not.
Tests: `emit::export_tests` (the order, for pixel, vertex and mesh programs) and
`native::mesh_tests::a_converted_mesh_program_with_run_time_parameters_is_valid_ir` (a converted
mesh program listed with `metal-objdump` and assembled again with `metal-as`; skipped without the
converter or the Metal toolchain).

## Vertex-ID rectangle lists (#360)

When `Options::rect_list` translates a guessed vertex program whose `Reg::V(0)` (`SV_VertexID`)
input is read outside the ignored vertex-index operand of a `VERTEX_TABLE` stage-in fetch
(`Lower::rect_vertex_id`, `emit/lower/rect.rs`), the program has no fetched position from which
`Lower::vertex_fetch` alone can extrapolate the fourth corner, and strip instances past the first
would otherwise see `SV_VertexID = 0..3` again. `Lower::run_rect_by_id` lowers the program body
three times in one invocation - with `v0 = 3 * SV_InstanceID + 0..2` and `v3` (`SV_InstanceID`)
fixed at `0` as on the console's non-instanced rectangle list - finds the right-angle corner
opposite the longest `SV_Position.xy` side, extrapolates the missing fourth corner `p + q - r`
across every exported float channel (keeping bitwise-equal shared corner values exact), and emits
the `storeOutput` calls back to back after all values are computed. Programs with unordered-access
writes are refused rather than replaying side effects.

Tests: `baremetal-shader` `emit::export_tests::a_vertex_id_rect_list_export_makes_every_value_before_its_first_store`,
`baremetal-gpu` `native::tests::mesh_tests::a_rectangle_of_a_vertex_id_program_covers_half_its_rectangle`
(64 of 64 texels) and `vertex_id_rectangle_lists_draw_half_tiles_multiple_rects_and_interpolated_params`
(32 of 64 half-tile, multi-rectangle direct and indirect draws, and interpolated `TEXCOORD` across
the fourth corner).


## Mip-aware texture probes and pool-coalesced partial reads (#179)

In GFX10 `Addr2` layouts (`Layout::tiled` and `Layout::linear`), mips are packed smallest-first:
`[0..64 KiB)` holds the mip tail (with bytes `0..1024` left as zero padding for 2D surfaces),
followed by coarse-to-fine standard mips, with mip 0 occupying the top ~75% of the range. When
world streaming maps physical pages for coarse mips while fine mips stay unmapped (`NO_ACCESS`):

* `probe_nonzero` previously checked only `(size / 2) & !4095` (inside mip 0), missing coarse-mip
  writes into blank textures until the scanner's round; `probe_read` sampled `0..256` (zero tail
  padding) and seven offsets mostly inside mip 1 and mip 0, so coarse-mip updates left
  `sampled_sees_writes = false` and forced immediate whole-texture re-reads (`every = 1`, up to
  `WHOLE_BUDGET = 8 MiB` per submission). `probe_nonzero` now also checks the coarsest and
  first-tail mip centers on multi-mip layouts, and `probe_read` adds one `256`-byte center sample
  per mip level (`Layout::offset` with XOR and pipe-bank XOR applied), while resetting `skipped`
  whenever a whole read runs.
* `PoolTable::read_mapped_with` coalesces adjacent mapped title-address pages across pools and
  out-of-order 64 KiB physical pages into one `safe_read` per contiguous resident span and zeroes
  unmapped fine-mip gaps without `mach_vm_region` traps (`read_texture_chunk` also coalesces
  adjacent readable VM regions for non-pool ranges).
* `detile_changed` (`Tracked::uploaded_mips`) skips staging allocations, CPU detiling, and
  `replaceRegion` uploads for never-uploaded blank textures and all-zero non-tail mips (guess:
  fresh `MTLStorageMode::Shared` textures start zeroed; Metal does not document it), and sampled textures enter `WATCH` once their
  first submission read populates `seen` rather than being hashed twice at realization.

Tests (`baremetal-gpu`): `native::memory::tests::read_mapped_with_coalesces_adjacent_pages_across_pools_and_zeroes_gaps`,
`native::textures::tests::mip_aware_probes_catch_tail_and_coarse_mips_in_reverse_mip_layout`,
`native::textures::tests::read_texture_chunk_coalesces_adjacent_readable_regions`, and
`native::tests::texture_tests::streamed_mips_across_scattered_pool_pages_upload_each_step_without_whole_rereads`.

## Exact Wave64 pair lookups for selects and carry-ins (#13, #12)

Six Wave64 programs (five vertex-as-mesh `FSPG` stage 0: `0f2e7d548372d843`, `45e38a97f9068af1`, `a2372791cc7478bc`, `d329c7d2330782db`, `e529840c88de7d46`; one compute: `2e847f25346f9f21`) write a compare mask into a Wave64 SGPR pair (e.g. `v_cmp_* s[10:11]`), read it in `v_cndmask_b32` (and `v_add_co_ci_u32` in `2e847f25346f9f21`), and later overwrite the high dword and re-pair the low dword. `Lanes::finish` dropped every ambiguous low dword from `Structured::masks` and `Structured::other`, and `v_cndmask_b32`, `*_co_ci_u32`, and `selects_by_lane_set` looked up masks only by low dword, refusing all six as `"a select on an untracked mask"` (or `"a carry-in from an untracked mask"`).

- **`Structured::paired_other` & `Structured::mask_or_other`** (`crates/baremetal-shader/src/structure.rs`): keeps exact Wave64 `(lo, hi)` entries in `paired_masks` and `paired_other`; `mask_or_other` rejects any paired entry whose support references `Atom::Opaque(x) | Atom::Split(x) | Atom::Phi(x)` of an ambiguous low dword `x` (so lowering never calls `pair_high(x)` on an ambiguous low dword).
- **`selects_by_lane_set`, `v_cndmask_b32`, and `*_co_ci_u32`** (`crates/baremetal-shader/src/emit/lower.rs`): look up `(lo, hi)` via `st.mask_or_other(lo, hi)` using both halves of the Wave64 scalar pair.

Verified:
- Full corpus sweep (40,648 containers, `--no-cache -j 4`, against `dev` `079c41ed`): **+6 newly translated** (`39,731 -> 39,737` ok, `917 -> 911` refused; clears all 6/6 `"a select on an untracked mask"` refusals to 0), **0 regressions**, **0 changed outputs**, **0 refusal changes**. All **6/6** newly translated outputs convert cleanly through Apple's Metal Shader Converter (`msc_fail=0`).
- Tests: `emit::gfx_refusal_tests::two_wave64_masks_sharing_a_low_dword_are_not_taken_for_each_other` (two constant pairs sharing `s10`, `v_cmp` pair in select + carry-in with later `s11` overwrite, and negative refusal for selecting on the re-paired `Atom::Split`), and real Metal GPU execution `baremetal-gpu` `native::tests::split_wave_tests::wave64_paired_masks_sharing_a_low_dword_select_and_carry_accurately_on_metal` (all 64 lanes verified on both programs).

## Trace readbacks of textures made without their top levels

With `BAREMETAL_TEXTURE_DROP_TOP_MIP`, a large sampled texture's host texture has no title level 0
(or levels 0 and 1, or more where the title has not mapped its top levels). Its level 0 holds
title level `dropped` at that level's size (`NativeHost::dropped_count`). The trace readbacks read
host textures by the title's level numbers and sizes, so on such a texture:

- `PASSTEX ... mips_nonzero=[..]` read host level `n` for title level `n`. Each level came back
  about a quarter filled (`0.250`: the next smaller level, read into a buffer of the title level's
  size), and the last title level was past the host texture's levels. Metal logged "Specified
  mipmap level OOB" once for each such texture (14 times in one window of a world run on `dev`
  079c41ed).
- The `PASSTEX` image, "flow: late texture" and "flow: late draw texture" and the content trace's
  host image read host level 0 at the title's level 0 size: the image filled a quarter of the
  buffer, and the statistics counted the rest as zero.

Now each readback maps title level `n` to host level `n - dropped` and reads it at its own size.
Two functions do this mapping, and no readback does it by itself: `NativeHost::host_level` (title
level to host level) and `NativeHost::top_level` (host level 0's title level and size). Callers pass
the title's size (`Title::title_desc` gives it). The first version of this fix passed the flow
trace a host size (from `TextureInfo::host_desc`, now removed) and `top_level` halved it again, so a
1024x1024 texture's 512x512 level 0 was read as 256x256. `host_desc` also counted only the
setting's dropped levels, not top levels the title had not mapped.

`mips_nonzero` shows a level the host texture lacks as `-`. A `PASSTEX` line of a texture with an
image gets ` dropped=<n> image=<W>x<H>`: the image is title level `n`, the host texture's level 0.
The flow lines get `dropped`, and "flow: late texture levels" names title levels.

Tests (`baremetal-gpu`): `native::tests::texture_tests::the_pass_trace_reads_each_title_level_where_the_host_texture_has_it`,
`native::tests::texture_tests::the_pass_trace_image_of_a_texture_without_its_top_level_is_its_level_1`
and `native::tests::texture_tests::the_flow_trace_reads_a_texture_without_its_top_level_at_its_host_size`.

## Spilling `src_scc` to a VGPR lane (`v_writelane_b32`, #13)

Three Wave64 mesh programs (`678ca6e4dc2733d9`, `54e78d3a40bf3c11`, `e2761c91f974a6b0`) spill `src_scc` (`Operand::Const(253)`) to a VGPR lane via `v_writelane_b32 vN, src_scc, lane` and restore it later with `v_readlane_b32`. Both `Lanes::spilled` (`crates/baremetal-shader/src/structure.rs`) and `Lower::spill_slot` (`crates/baremetal-shader/src/emit/lower.rs`) looked up `Operand::Const(c)` only in `resource::inline(c)` (which returns `None` for `253`), leaving the restore untracked so `v_readlane_b32` fell through to reading the spill VGPR per-lane (`"a VGPR of spilled SGPRs read per lane"`) or cross-lane (`"a cross-lane operation in a mesh shader"`).

- **`Lanes::spilled`** (`crates/baremetal-shader/src/structure.rs`): maps `Operand::Const(253)` to `Spilled::Value(inst.read(Reg::Scc)?)`, so single-path restores enter `st.restored` and zero-extend `Val::Bit` to `i32` via `i32_of`.
- **`Lower::spill_slot`** (`crates/baremetal-shader/src/emit/lower.rs`): maps `Operand::Const(253)` to `inst.read(Reg::Scc)`, zero-extending `Val::Bit` at the defining block's tail (or `self.cur` while still inside it) when `make` is set for multi-path spill joins.

Verified:
- Full corpus sweep (40,648 containers, `--no-cache -j 4`, against `dev` `94acb3bf` / `a84366f5`): **+3 newly translated** (`40,145 -> 40,148` ok, `503 -> 500` refused: `678ca6e4dc2733d9` clearing **1/1** `"a VGPR of spilled SGPRs read per lane"` to 0, and `54e78d3a40bf3c11`, `e2761c91f974a6b0` clearing **2/2** `"a cross-lane operation in a mesh shader"` to 0), **0 regressions**, **0 refusal changes**, **23 changed outputs** (all **23/23** are Wave32 compute programs with `scc_writelane=2, scc_restored=2` that previously lowered the two `src_scc` spills via cross-lane `WaveReadLaneAt` and now resolve them directly through `st.restored`; `HostShader` metadata identical on 23/23, **0 unexplained**). All **26/26** (3 newly translated + 23 changed) convert cleanly through Apple's Metal Shader Converter (`msc_fail=0`).
- Tests: `emit::graphics::tests::a_mesh_program_reads_back_spilled_src_scc_from_single_and_joined_paths`, and real Metal GPU execution `baremetal-gpu` `native::tests::mesh_tests::a_mesh_program_restores_spilled_src_scc_on_metal`.


## Single-half `s_not_b32` on Wave64 lane masks (#13, #12)

Two Wave64 compute programs (`0044833ae66f6413`, `3086c38965b5005e`) implement cross-half `ds_bpermute_b32` by computing `v_cmp_ge_u32 vcc, 31, vN`, inverting only the upper 32 lanes with `s_not_b32 vcc_hi, vcc_hi`, and masking `EXEC` with `s_andn2_b64 exec, s[8:9], vcc`. Because only one half was written by `s_not_b32`, `Lanes::split_wave64` returned `None` and emitted `Atom::Split(vcc_lo)`, refusing both programs as `"an opaque lane mask read with another high dword than its own"`.

- **`Lanes::not_half`, `Lanes::split_wave64`, and `Lanes::derives_mask`** (`crates/baremetal-shader/src/structure.rs`): when `split_pair(k)` does not match both halves, unwraps a single-half `s_not_b32` on `k.1` (or `k.0`) when `(k.0, src)` (or `(src, k.1)`) resolves via `try_known` to `(m, d)`, returning `m ^ Atom::Constant(0xFFFF_FFFF_0000_0000)` (or `m ^ Atom::Constant(0x0000_0000_FFFF_FFFF)`). On host-lane pixel shaders, non-quad-periodic `Atom::Constant` masks continue to be refused by `Lower::atom`.

Verified:
- Full corpus sweep (40,648 containers, `--no-cache -j 4`, against `dev` `94acb3bf`): **+2 newly translated** (`40,145 -> 40,147` ok, `503 -> 501` refused: `0044833ae66f6413`, `3086c38965b5005e`, clearing all 2/2 `"an opaque lane mask read with another high dword than its own"` refusals to 0), **0 regressions**, **0 changed outputs**, **0 refusal changes**. Both (**2/2**) newly translated outputs convert cleanly through Apple's Metal Shader Converter (`msc_fail=0`).
- Tests: `structure::tests::single_half_not_resolves_wave64_mask`, and real 64-lane Metal GPU execution `baremetal-gpu` `native::tests::split_wave_tests::wave64_single_half_not_flips_only_that_half_on_metal`.


## Wave-uniform mask phis in mesh programs (#13, #12)

Six wave64 vertex-as-mesh programs (`07d71b5447491335`, `0cee05dd9aed1ef6`, `7498fea7b6159359`, `ab4f3b4377059500`, `cd42456d7b5f22b4`, `f14342bf45633406`) compute a wave-uniform lane mask along both arms of an acyclic uniform diamond (`s_cselect_b64 vcc, -1, 0` on one arm and `s_mov_b64 vcc, -1` on the other) and test the joined `Atom::Phi` mask with `s_and_b64 ..., vcc, exec` + `s_mul_i32 ..., 1.0, src_scc`. `Lower::uniform_atom` rejected every `Atom::Phi`, refusing all six as `"a lane mask read as data"`.

- **`Bools::share_uniform`** (`crates/baremetal-shader/src/structure.rs`): read-only memoized OBDD proof checking whether any wave-wide assignment to atoms matching `is_uniform` allows one lane to satisfy `a` and another lane (with possibly different non-uniform atoms) to satisfy `b` (conservatively returns `true` on `MAX_MEET` budget exhaustion).
- **`Lower::uniform_mask_atom` & `Lower::uniform_phi_join`** (`crates/baremetal-shader/src/emit/lower.rs`): used by `uniform_with_exec` alongside `uniform_atom_on(a, cur_ir)` at the top level (leaving `uniform_atom` unchanged for DPP and inside incoming phi recursion). Accepts an `Atom::Phi(v)` at an acyclic forward join (`!on_cycle(b)`, every reachable predecessor `q` has `rpo[q] < rpo[b] && !on_cycle(q)` with a `Jump(b)` or `Branch` into `b`) where no two predecessor edges can be taken simultaneously in one console wave (`!share_uniform` over non-`split_scc`, non-loop-defined `Atom::Uniform` atoms on Wave64), every Wave64 incoming high-dword phi argument equals `pair_high(lo)` and no instruction pairs `v` with a different high dword, and every incoming mask's support atoms are recursively non-loop-defined wave-uniform atoms (cycle-safe memoized recursion capped at 32 phis).

Verified:
- Full corpus sweep (40,648 containers, `--no-cache -j 4`, against `dev` `94acb3bf` / `ecf0c5fe`): **+6 newly translated** (`40,145 -> 40,151` ok, `503 -> 497` refused: `07d71b5447491335`, `0cee05dd9aed1ef6`, `7498fea7b6159359`, `ab4f3b4377059500`, `cd42456d7b5f22b4`, `f14342bf45633406`, all `FSPG` stage 0 vertex-as-mesh programs formerly refused as `"a lane mask read as data"`), **0 regressions**, **0 changed outputs**, **0 refusal changes**. All **6/6** newly translated outputs convert cleanly through Apple's Metal Shader Converter (`msc_fail=0`).
- Tests: `structure::tests::share_uniform_distinguishes_uniform_and_per_lane_joins`, `emit::graphics::tests::a_mesh_program_tests_a_uniform_mask_phi_at_a_uniform_join` (positive uniform diamond plus negative per-lane join, per-lane arm, split-wave `v_readfirstlane_b32` join, loop-enclosed `on_cycle` join, acyclic join fed by loop exits on a loop-defined SCC, and Wave64 rewritten `vcc_hi` before/after join counterexamples), and real Metal GPU execution `baremetal-gpu` `native::tests::mesh_tests::a_mesh_uniform_mask_phi_scales_output_on_metal`.


## Common dominating phi in `Lower::copy_leaf` (#13)

Four Wave64 mesh programs (`6f85a72819335f92`, `92543fca3c04c44c`, `cdd24d6936e160f5`, `fd85d9f076cf1f55`) join an earlier scalar phi `P` (with two distinct incoming edges) with a copy of `P` that a divergent arm spilled (`v_writelane_b32` / `v_readlane_b32`) and rotated through two chained three-XOR swaps (`s_xor_b64`) with lane masks. Because per-lane `Lanes` keeps the swapped copies in `st.masks` (protecting divergent scalar joins from per-lane phis), the swapped arm enters the join as `Val::Missing(LANE_MASK)` and relies on `Lower::copied_number` / `Lower::copy_leaf` to prove every incoming edge carries the same value. Previously, `copy_leaf` unconditionally expanded every phi it encountered, splitting the common earlier phi `P` into its own distinct inputs and returning `None` (refused as `"a lane mask read as data"`).

- **`Lower::copy_leaf`** (`crates/baremetal-shader/src/emit/lower.rs`): maintains the frontier of stripped (`copy_of*`) values and expands the latest-in-RPO phi first, stopping as soon as every path collapses to one surviving common root `root` whose defining block strictly precedes `phi` in RPO (`rpo[root_block] < rpo[phi_b]`).
- **`Lower::live_edges_from`** (`crates/baremetal-shader/src/emit/lower.rs`): when an incoming edge of a live phi holds `Val::Missing(_)` and `copy_leaf` resolves to an earlier phi `leaf`, pushes `(leaf, k)` onto the liveness worklist so `fill_phis` validates and populates `leaf`'s edges instead of defaulting an otherwise-unread `leaf` to `0`.

Verified:
- Full corpus sweep (40,648 containers, `--no-cache -j 4`, against `dev` `94acb3bf` / `d44716a8`): **+4 newly translated** (`40,145 -> 40,149` ok, `503 -> 499` refused: `6f85a72819335f92`, `92543fca3c04c44c`, `cdd24d6936e160f5`, `fd85d9f076cf1f55`), **0 regressions**, **101 changed outputs** (`90 Cs`, `6 Ps`, `4 Ms`, `1 Vs`; `101/101` have byte-for-byte identical `HostShader` metadata under `sweep --show`, and resolve a `Val::Missing` join edge via `copied_number` to its real common earlier phi instead of falling through to a `0` placeholder or retrying), and **1 refusal-offset shift** (`6980d8d74cd62c61`, still `#11` `"a descriptor read only as data"`, `0x8d84 -> 0x9cd0`). Apple `metal-shaderconverter`: **105/105 ok, 0 failures** across all 4 newly translated and 101 changed shaders.
- Tests: `emit::graphics::tests::a_mesh_join_of_swapped_copies_of_an_earlier_phi_resolves_to_that_phi` (positive single-arm join to earlier phi, negative genuine two-value join, and positive/negative both-arms-missing `live_edges_from` validation), and real Metal GPU execution `baremetal-gpu` `native::tests::mesh_tests::a_mesh_join_of_swapped_copies_of_an_earlier_phi_preserves_value_on_metal`.


## Zero-allocation BDD implications and lazy SCC resolution in `Reg::Scc` phis (#13)

Four Wave32 compute programs (`288d43370f94f9e2`, `7ec122fc9eedf367`, `f7d86c9b85172fc5`, `fb515ca95d694c18`) were refused as `"lane conditions too large"` (`MAX_NODES = 1 << 21`), even though their diagrams after `Lanes::wrong_joins` fit below the limit (e.g. `574,972` nodes for `7ec122fc9eedf367` and `1,971,042` for `288d43370f94f9e2`). `Bools::implies` previously materialized `and(a, not(b))` into the shared node table, and `Bools::given` called `mk`, `not`, and `implies` twice per variable of `b`, allocating over 1.5M throwaway nodes in `Lanes::finish`. Once past structurization, all four reached a `Reg::Scc` phi joining an `s_and_saveexec_b32` mask-op SCC (recorded lazily in `Lower::mask_scc`) with an `s_cmp_eq_u32` SCC before `s_cbranch_scc1`; `Lower::get` materialized lazy SCC entries on demand, while `Lower::fill_phis` only checked `self.vals`, refusing the edge as `"a lane mask read as data"`.

- **Zero-allocation BDD queries (`crates/baremetal-shader/src/structure.rs`):** `Bools::implies` and `Bools::implies_not` walk both diagrams read-only with a `Seen<(Bool, Bool)>` cache without allocating any nodes; `Bools::decided_in` finds every variable of `b` forced by `known` in a single read-only DFS over `known` (using a difference array for skipped variables along satisfiable edges) before `Bools::given` restricts `b`; `Bools::and_not` / `Bools::or_not` fold `andn2`/`orn2`/`andn1`/`orn1` and `Lanes::edge` into a single `ite` without temporary `not` diagrams.
- **Lazy SCC resolution in `Lower::fill_phis` (`crates/baremetal-shader/src/emit/lower.rs`):** extracts `Lower::resolve_lazy_scc` (shared by `Lower::get` and `Lower::fill_phis`, emitting any `ZExt` at the defining block `at` rather than `self.cur`). Before filling data phis, `fill_phis` materializes pending `mask_scc`, `uniform_scc`, and `uniform_bits` entries on live, non-dead incoming edges of `Reg::Scc` phis at wave-uniform joins (`st.lockstep`, `console_cf`, or `uniform_join` with uniform-only predecessor reachability), refreshing `live_edges` if doing so reads an earlier phi. Divergent per-lane joins stay refused on the fast path so they retry in lockstep instead of letting inactive lanes observe the wrong edge's SCC.

Verified:
- Full corpus sweep (40,648 containers, `--no-cache -j 4`, against `dev` `9a546075`): **+2 newly translated** (`40,151 -> 40,153` ok, `497 -> 495` refused: `7ec122fc9eedf367`, `f7d86c9b85172fc5`), **4/4 `"lane conditions too large"` -> 0** (`288d43370f94f9e2` and `fb515ca95d694c18` move past structurization and `0x3b4` to `0x458: "a hardware SGPR input"`), **0 regressions**, **10 changed outputs** (`0b6e985768705551`, `221925bf9ed4e06e`, `22f3f0f74693bff9`, `3792ca13ed1fe712`, `693d1d787d4a22eb`, `a41f0b553a07e79d`, `b285a996cdee2d3f`, `bd576bc12d105609`, `e02a4cbc06718eec`, `ffd9788ba9fec033` — all 10 Wave32 compute programs in the same family whose `lockstep::retry` previously failed on `PHI Scc` and fell back to `PER_LANE_SCALAR_JOINS`, now translating in exact console lockstep with identical `HostShader` metadata), and **-14.2%** sweep wall time (`467.2 s -> 400.7 s`). All **12/12** newly translated and changed outputs convert cleanly through Apple's Metal Shader Converter (`msc_fail=0`).
- Tests: `baremetal-shader` `structure::tests::implies_and_implies_not_match_truth_tables_without_allocating_nodes`, `structure::tests::given_and_decided_in_do_not_allocate_query_nodes`, `structure::tests::and_not_and_or_not_match_negated_ops_truth_tables`, `emit::gfx_refusal_tests::scc_phi_resolves_lazy_mask_scc_only_at_uniform_joins` (fails without the fix as `"a lane mask read as data"`), and real Metal GPU execution `baremetal-gpu` `native::tests::split_wave_tests::wave32_scc_phi_joining_saveexec_and_compare_runs_in_lockstep_on_metal` (fails without the fix; verifies all 32 lanes across all three runtime control-flow paths).


## Pool-release, `title_alias`, and `wrap_title_span` Metal lifetime holes (#7)

Four pool- and alias-lifetime gaps allowed Metal to observe freed or unmapped buffers across pool releases and alias evictions:

1. **Transient `title_alias` and `wrap_title_span` buffers joined `Metal::pool_set`:** both `Metal::wrap_title_memory` (called by `NativeHost::title_alias`) and `Metal::wrap_title_span` set `Buffer::pool = true`. When `BAREMETAL_METAL_RESIDENCY_SETS=1`, `make_resident` placed these short-lived wraps in `Metal::pool_set` (which does not retain allocations) and encoders skipped `useResource`; synchronous drops in `prune_aliases`, `forget_released`, and `title_alias` then mutated `pool_set` and freed the `MTLBuffer` while in-flight command buffers still relied on the previous residency-set snapshot. `ComputeBackend::wrap_title_alias` and `Metal::wrap_title_span` now construct `Buffer` with `pool: false` so every command buffer retains them directly, and `forget_released` moves invalidated `title_alias` buffers into `held_pools` rather than dropping them immediately.
2. **Stale `mirror_cache` entries and reserved `heap.pairs` on pool release:** `forget_released` did not purge `mirror_cache` (only `refresh_spans` inside `execute` did) and `Pairs::release` left released pool `MTLBuffer`s in existing heaps' reserved pair slots until `write_pairs` ran again. `forget_released` now purges `!c.current_memory(generation)` entries from `mirror_cache` and immediately overwrites the released 1-based pair indices (returned by `Pairs::release`) with `null_view` across every heap that already wrote pairs.
3. **Zeroed/overwritten `title_views` records stranded released pool buffers:** in `follow_title_pages`, when `mirror(handle)` returned `Ok(false)` (e.g. the title zeroed or overwrote a descriptor slot after pool release), the entry was removed from `title_views` without clearing the backend descriptor slot, permanently leaving the released pool or alias `MTLBuffer` in `heap.dense` and `heap.set`. `follow_title_pages` now calls `clear_entry` on that slot before removing it from `title_views`.
4. **`let_go_of_pools` unmapped released pools before heap follow/flush/reclaim:** `execute` ran `let_go_of_pools` before `follow_title_pages`, and `forget_released` called `let_go_of_pools` from `resolve`/`mirror` before `follow_title_pages` ran at all, calling `memory::let_go_of_pool` (`vm_deallocate`) while `heap.dense`, `heap.retired`, and `Metal::kept_until_done` still held the pool's `MTLBuffer`. `execute` now runs `follow_title_pages` before `let_go_of_pools`, and `let_go_of_pools` waits until `followed >= release_gen`, flushes dirty heaps (`ResourceBackend::flush_heap`), waits for the post-flush work mark, and drains `ComputeBackend::reclaim_completed` before dropping buffers and calling `memory::let_go_of_pool`.

Tests:
- `baremetal-metal`: `gfx::heap_set_tests::title_aliases_and_stitched_spans_stay_off_pool_set`.
- `baremetal-gpu`: `native::host::mirror_tests::pool_release_clears_pairs_mirror_cache_and_zeroed_title_views_before_unmap`, `invalidated_title_aliases_stay_held_in_held_pools_until_gpu_work_completes`, and real Metal hardware `native::tests::addr_tests::released_pool_leaves_metal_heap_residency_set_before_unmap`.

## Deferred `own_buffer` backing-memory teardown and `Res::Buffer` heap clearing (#7)

Host-owned committed and placed buffers outside the physical-page pool table (`NativeHost::own_buffer`) are wrapped with Metal's `newBufferWithBytesNoCopy`. Two lifetime gaps allowed the host to free backing pages out from under active Metal GPU work:

1. **Untracked heap entries and `mirror_cache` retention for `Res::Buffer`:** `NativeHost::release_resource_inner` removed the resource from `self.own` and returned early when `!texture`, leaving descriptor-heap slots, `MTLResidencySet` entries, and `mirror_cache` snapshots retaining the no-copy `MTLBuffer` (and any promoted `MTLTexture` buffer view).
2. **Synchronous `Memory::drop` while Metal still holds the wrap:** `resource_release` and `heap_release` dropped `Backing::Committed(Memory)` and `Heap.memory` synchronously immediately after `glue::resource_released`, freeing backing pages (`XMemFree`, `graphics_free`, or `dealloc`) while in-flight `MTLCommandBuffer`s, `heap.retired`, or `Metal::kept_until_done` still referenced the `MTLBuffer`. Furthermore, `wrap_title_memory` marked `Buffer::pool = true`, letting short-lived `own_buffer` wraps enter `Metal::pool_set` where `Buffer::drop` mutated the queue residency set synchronously.

Fix:
- **Wait-free Metal deallocator & encoder-named wraps (`crates/baremetal-backend`, `crates/baremetal-metal`):** `ComputeBackend::wrap_title_memory_tracked` wraps short-lived `own_buffer` ranges with `pool: false` (never entering `pool_set`, so every command buffer retains the allocation directly) and installs a `block2::RcBlock` deallocator that stores `true` into an `Arc<AtomicBool>` (`Ordering::Release`) with no locks or title calls on Metal GCD threads. `ComputeBackend::reclaim_completed` drains `Metal::kept_until_done`, and `ResourceBackend::flush_heap` reconciles dirty heap residency sets without waiting for another submission on that heap.
- **`Res::Buffer` heap tracking & clearing (`crates/baremetal-gpu/src/native/list.rs`, `host.rs`):** `NativeHeap::own_buffers` (`OwnShown`) tracks entries showing `own_buffer` keys separately from `images`; `mirror_record` and `promote_typed_buffer` bypass `mirror_cache` for `own_buffer` entries; `release_resource_inner` clears every heap slot showing the released buffer, flushes affected heaps into `kept_until_done`, and retires the wrap into `NativeHost::pending_own`.
- **Deferred host-thread `Memory::drop` (`crates/baremetal-gpu/src/resource.rs`, `native/host.rs`, `native/glue.rs`):** splits `Memory` into `RawMemory` + `Memory(Option<RawMemory>)`. On macOS, `Memory::drop` checks an atomic live-wrap counter (`OWN_WRAPS_LIVE`) fast path and, when any wrap is live or pending, calls `glue::release_memory(raw)` -> `NativeHost::defer_or_return_memory(raw)`, parking allocations whose `[address, address + len)` overlaps a live or pending `own_buffer` wrap in `NativeHost::held_memory` (the last field of `NativeHost` so caches, `own`, and heaps drop first) until both every overlapping wrap's `released` flag is `true` and its work mark has completed. `TitleGuard::drop` drains `take_ready_memory()` and drops `RawMemory` strictly *after* unlocking `TITLE` and only on title D3D12 threads (never on the background timer thread or Cocoa UI thread), keeping `XMemFree` title hooks deadlock- and TEB-safe.

Tests:
- `baremetal-metal`: `gfx::heap_set_tests::tracked_title_wrap_stays_off_pool_set_and_signals_deallocator_after_heap_and_gpu_finish`.
- `baremetal-gpu`: `native::host::mirror_tests::releasing_an_own_buffer_clears_its_heap_entries_and_bypasses_mirror_cache`, `own_buffer_backing_memory_waits_for_in_flight_work_and_idle_heap_flush`, `heap_memory_backing_multiple_placed_own_buffers_waits_for_every_wrap`, real Metal GPU execution `native::tests::heap_tests::own_buffer_released_while_metal_cb_is_in_flight_stays_mapped_and_clears_heap`, and lock-ordering `native::glue::deferred_memory_reclaim_runs_outside_title_lock_on_title_thread`.
## High-dword lane masks in 32-lane `s_xor_b64` swaps (#13, #12)

Two 32-lane pixel programs (`ca94f147b0888b0d`, `d7a584ee8d34eb69`) swap a pair `(data_lo, mask_hi)` with another pair using three `s_xor_b64` instructions before moving the data dword through a follow-up `s_xor_b32` swap and float arithmetic. In `Lower::sop`, the `xor_copies` path previously handled mixed `(mask, data)` swaps only when the low dword was the mask (`self.is_mask(lo)`), falling through on `(data_lo, mask_hi)` swaps to XOR the high-dword mask as data; in pixel shaders (`MaskData::Host`), that refused the low-dword data as `"a lane mask read as data"`.
- **`Lower::sop`** (`crates/baremetal-shader/src/emit/lower.rs`): allows `xor_copies` to handle both `(mask_lo, data_hi)` and `(data_lo, mask_hi)` swaps in 32-lane programs (`!self.x.native.wave64`), assigning `Val::I32` to the data dword, `Val::Missing(LANE_MASK)` to the mask dword, and recording `self.mask_scc` with whichever dword holds the mask alongside the data dword (`(mask | data) != 0`).

Verified:
- Full corpus sweep (40,648 containers, `--no-cache -j 4`, against `dev` `640362c2`): **+2 newly translated** (`40,330 -> 40,332` ok, `318 -> 316` refused: `ca94f147b0888b0d`, `d7a584ee8d34eb69`, clearing the entire `"a lane mask read as data"` refusal bucket `2 -> 0`), **0 regressions**, **0 refusal changes**, and **178 changed outputs** (all 178 are 32-lane compute shaders whose `(data_lo, mask_hi)` `s_xor_b64` swaps previously emitted a ballot and double-XOR on the data dword and now copy the data dword directly via `xor_copies`; `HostShader` metadata is byte-for-byte identical on 178/178). All **180/180** newly translated and changed outputs convert cleanly through Apple's Metal Shader Converter (`msc_fail=0`).
- Tests: `emit::gfx_refusal_tests::a_wave32_pair_swap_with_mask_in_high_dword_gives_low_dword_data_back` (fails without the fix as `"a lane mask read as data"`), and real Metal GPU execution `baremetal-gpu` `native::tests::split_wave_tests::wave32_xor_swap_with_mask_in_high_dword_preserves_data_mask_and_scc_on_metal` (all 32 lanes verified across all four `(data == 0 / != 0) x (mask == 0 / != 0)` cases).
## Three-XOR mask swaps inside divergent-exit loops (`Lower::left_bit`) (#13, #12)

Two 32-lane pixel programs (`251feb56620919c3`, `96de7bdfcdbc5a60`) carry a lane mask across a loop whose lanes leave at different passes and swap it in-place with an unknown scalar SGPR inside the loop via three `s_xor_b32` instructions (`a ^= b; b ^= a; a ^= b`). `Lower::left_bit` previously evaluated `"s_xor"` strictly as `a.xor(c)` (`Unknown ^ Unknown = Unknown`), losing `LeftBit::Kept` on the recovered mask and refusing both programs as `"a lane mask read after a loop its lanes leave at different passes"`.

- **`Lower::left_bit`** (`crates/baremetal-shader/src/emit/lower.rs`): in the `"s_xor"` arm, checks `crate::structure::xored_back(inst, h, |x| self.def_inst(x))` first; when the second XOR of a three-XOR swap recovers an earlier SSA value `orig` (exact bitwise identity `(orig ^ u) ^ u == orig` on identical SSA value `u` in reducible SSA), recurses on `self.left_bit(orig, body, assumed, depth + 1)`. Non-`Kept` masks swapped the same way (e.g. `~EXEC`, `LeftBit::One`) keep their own `LeftBit` and stay refused.

Verified:
- Full corpus sweep (40,648 containers, `--no-cache -j 4`, against `dev` `640362c2`): **+2 newly translated** (`40,330 -> 40,332` ok, `318 -> 316` refused: `251feb56620919c3`, `96de7bdfcdbc5a60`, clearing the entire `"a lane mask read after a loop its lanes leave at different passes"` bucket `2 -> 0`), **0 regressions**, **0 changed outputs**, **0 refusal changes**. Both (**2/2**) newly translated outputs convert cleanly through Apple's Metal Shader Converter (`msc_fail=0`).
- Tests: `emit::lower::tests::a_mask_swapped_by_three_xors_in_a_loop_its_lanes_leave_apart_keeps_its_left_bit` (positive `Kept` swap and negative `~EXEC` `One` counterexample) and real Metal GPU execution `baremetal-gpu` `native::tests::split_wave_tests::wave64_xor_swapped_loop_mask_read_after_exit_runs_on_metal` (128 lanes / 2 Wave64 waves on the fast path across 3 dynamic scalar `flag` values).
## `=heap` residency-set lifetime fixes for typed buffer views and dropped heaps (#7)

Two use-after-free paths existed under per-heap residency sets (`BAREMETAL_METAL_RESIDENCY_SETS=heap`, the default on Macs with >= 32 GiB RAM), where encoders do not call `useResource` on heap-referenced objects and `MTLResidencySet` does not retain allocations:

1. **Replaced/cleared `MTLTextureTypeTextureBuffer` views while the parent pool buffer stays in the heap:** `Metal::write_typed_buffer` shares the parent pool `MTLBuffer` across thousands of buffer-backed texture views and clears `buffer.views` once it reaches `BUFFER_VIEWS` (8192), leaving the heap slot as the view's sole strong owner. Because `Dense::set` (`crates/baremetal-metal/src/dense.rs`) and non-dense `Metal::heap_entry` (`crates/baremetal-metal/src/gfx.rs`) deferred `old_view` only when `change.retired` was true (the parent pool buffer lost its last entry in the heap), overwriting or clearing a typed-buffer slot while another slot still named the same pool buffer dropped the `MTLTexture` immediately on the CPU while queued command buffers could still read or write its `gpuResourceID`. Both paths (and `Metal::write_buffer`) now queue every overwritten or cleared view in `retired_views` and track them via a separate `heap.views_dirty` flag (leaving `heap.dirty` strictly for allocation membership changes). When only views retired (`!heap.dirty && heap.views_dirty`), `use_heap_cb` and the `RETIRED_OBJECTS` bound take a views-only fast path (`Heap::flush_retired_views` / `Dense::take_retired_views`) that moves the views straight to `Metal::keep_until_done` without running `Dense::reconcile`, `MTLResidencySet::commit()`, `requestResidency()`, or `allocatedSize()`.
2. **Synchronous `Heap::drop` teardown while command buffers referencing the set are in flight:** `Heap::drop` (`crates/baremetal-metal/src/gfx.rs`) previously called `endResidency()`, `removeAllAllocations()`, `commit()`, and dropped `heap.buf` alongside live allocations and typed views as soon as the last host reference to `Heap` dropped after submission, before queued command buffers using `heap.set` had completed. `Heap` now holds a `Weak` handle to `Metal::kept_until_done`; when `Heap` drops in `=heap` mode while `!work_done(work_mark())` and residency changes are active, its `MTLResidencySet`, descriptor buffer, and live allocations/views move into a `RetiredHeap` queued until `work_done` (popped by `Metal::let_go_of_done`). When `Metal` itself is dropped at exit, dropping its `KeptQueue` `Rc` tears down any remaining `RetiredHeap` entries immediately without waiting for the GPU (`stop_gpu` independently empties all tracked sets via `SETS`). `RetiredHeap::drop` commits the empty set directly without incrementing per-heap `set_commits` (intended, as teardown is not a live residency publication).

Tests:
- `baremetal-metal`: `dense::tests::overwritten_or_cleared_view_waits_for_commit_even_when_allocation_stays_live`, `gfx::heap_set_tests::overwritten_typed_view_outlives_in_flight_cb_while_pool_stays_in_heap` (dense and reference-map paths), `gfx::heap_set_tests::dropped_heap_keeps_residency_set_and_allocations_until_in_flight_cb_finishes`, and `gfx::heap_set_tests::dropping_metal_drains_kept_heaps_and_empties_residency_sets`.

## Lockstep `WaveIsFirstLane` non-zero `EXEC` branch proof (#13)

Two 32-lane compute programs (`288d43370f94f9e2`, `fb515ca95d694c18`, both `[8, 4, 1]` = 32 threads; unblocked from `"lane conditions too large"` by #390) begin in `B0` with the compiler's `WaveIsFirstLane()` prologue: `s74 = exec_lo; exec_lo = s_wqm_b32(exec_lo); v6 = v_mbcnt_lo_u32_b32(-1, 0); s0 = s_and_b32(s74, exec_lo); s1 = s_ff1_i32_b32(s0); v_cmpx_eq_i32 exec_lo, s1, v6; s_cbranch_execz B2`, then initialize `s3` (an undeclared hardware SGPR below `user_data 4`) only in `B1` and join `PHI S(3) = [INPUT S(3), B1's s3]` at `B2`. Because `lockstep::branches` lowers `s_cbranch_execz` into `s_cmp_eq_u32 exec_lo, 0; s_cbranch_scc1 B2`, `structure::lockstep` kept the skip edge `B0 -> B2` live, causing both programs to refuse at `0x458` as `"a hardware SGPR input"`.

- **`Lanes::nonzero_first_lane_cmp_scc` & `Lanes::nonzero_first_lane_mask`** (`crates/baremetal-shader/src/structure.rs`): in `Lanes::branch` under `self.lockstep`, when `s_cbranch_scc{0,1}` tests an `s_cmp_{eq,lg}_u{32,64}` (or `_i32`) against constant `0` of a mask written by `v_cmpx_eq_{i,u}32` / `v_cmp_eq_{i,u}32` comparing `s_ff1_i32_b{32,64}(M)` against the hardware lane index (`v_mbcnt_lo_u32_b32(-1, 0)` on Wave32; `v_mbcnt_hi_u32_b32(-1, v_mbcnt_lo_u32_b32(-1, 0))` on Wave64), folds the compare to `false` (`== 0`) / `true` (`!= 0`) whenever `!p.thread_counts` (so every launched wave has `entry_exec != 0`), `entry_exec ⊆ M` (`mask_covers_entry` via `s_mov`/`s_wqm`/`s_and`/`s_or`), `M ⊆ e_prev` (`mask_subset`), and `e_prev ⊆ lane_exec`. Under those conditions `k = ctz(M)` is an active lane of `e_prev` with `lane_id[k] == k`, so bit `k` is guaranteed set and the mask is never zero. Disabled under `p.thread_counts = true`, where a multi-wave dispatch can launch a wave with `entry_exec == 0`.

Verified:
- Full corpus sweep (40,648 containers, `--no-cache -j 4`, against `dev` `c7d4bdda` (after #390)): **+2 newly translated** on top of #390 (`288d43370f94f9e2`, `fb515ca95d694c18`, moving from `0x458: "a hardware SGPR input"` to `ok`, clearing all 4/4 former `"lane conditions too large"` programs to `ok`), **0 regressions**, **0 refusal changes**, and **7 changed outputs** beyond #390 (`6` Wave32 `[8, 4, 1]` compute programs `1250dc0656b3c091`, `188b5d8dc29f2a14`, `534b3645dd344ab2`, `6a38c37009898c65`, `813783478ebb80e6`, `c0fb3abb461b27ed` with the same `B0` `WaveIsFirstLane` prologue, plus `1` Wave64 `[64, 1, 1]` compute program `caf96a3229145fa6` with `B322` `WaveIsFirstLane`; `7/7` have byte-for-byte identical `HostShader` metadata). All **9/9** newly translated and changed shaders convert cleanly through Apple's Metal Shader Converter (`msc_fail=0`).
- Tests: `emit::lockstep::tests::lockstep_proves_first_active_lane_branch_nonzero` (Wave32 `execz`/`execnz`, Wave64 `v_mbcnt_lo`+`v_mbcnt_hi`, plus negative `thread_counts = true`, non-entry compare mask `M`, narrowed `e_prev`, and narrowed `v_mbcnt` `EXEC` counterexamples), and real Metal GPU execution `baremetal-gpu` `native::tests::split_wave_tests::wave32_first_lane_branch_eliminates_uninitialized_sgpr_edge_on_metal` (32 lanes across 3 dynamic `flag` values; fails without the fix as `"a hardware SGPR input"`).

## The 267 programs still refused after #632, by reason (#11, #12, #13, #2)

Corpus of 21,589 containers, `main` f0657bb4 plus the carried-heap inference (`native-host.md`, "Compute programs that index the heap themselves"): 21,322 translate, 267 are refused. What each reason needs, from instrumented local builds (not in the tree):

- **"a descriptor read only as data" (179: 175 wave32 compute, 4 pixel).** Every one is a join where one edge brings a sampler or view dword left in a register the console compiler reuses, mostly as a lane-mask variable it updates with `(m & ~exec) | (c & exec)`. With `BAREMETAL_STALE_JOINS=1` (the guess) 173 translate, so nothing else stops them. The exact walk (`Lower::dead_on_edge_with`, last retry) stops first, over all failing joins of the 179, at a non-mask read of the dword (`v_fma_f32` 195, `v_cndmask_b32` 173, `v_mov_b32` 133, `v_subrev_f32` 113, `v_mul_f32` 101), at stale bits reaching EXEC (`s_and_b32` 137, `s_and_saveexec_b32` 96), at its visit cap (75) and at branches (65). A trial that follows the dword through VALU arithmetic into VGPRs, as it follows scalar work, translates none of them: the taint reaches EXEC through `s_and_saveexec_b32`, the address of a load (`buffer_load_format_xyz ... idxen`, `image_sample_lz` coordinates) or the visit cap. Example: `00f20444a03e513f`, join 0x7518, `s99` is dword 3 of the sampler loaded at 0x737c on one edge; it is carried as a mask through nested regions and read at 0xa35c (`v_cndmask_b32 v58, 0, 1.0, s99`), whose result 0xa37c selects by `s57`. A proof needs lane facts that survive loop back edges and the merges of those regions. The host cannot give the dword's value instead: a title descriptor slot holds the host's view record, not the console's words, and a sampler's console words were never made (`CreateSamplerX` gives the description, not the hardware encoding).
- **"a lane mask holding lanes elsewhere read as data: not written by a scalar ALU instruction" (26 pixel).** 24 translate with `BAREMETAL_STALE_JOINS=1`: the same joins as above, reached on a retry.
- **"a lane-mask join of an untracked mask: data, on the host's lanes" (47: 30 mesh, 17 pixel, all wave64).** Data meets a mask at a join and is read as a mask after it: a constant-buffer dword at a uniform join in the pixel programs (`s_buffer_load_*`), a table address on the edge that skips a region with no lane in it in the mesh programs (`98dca9b3ce58b9e3`: `s10` from 0x68, edge 0x18c to 0xfdc, read as a mask at 0x10c8). The lane's bit of the data needs the console lane a host thread is, which a pixel thread does not know, or a proof that no lane reads it.
- **"a lane-mask join of an untracked mask: a value the translation could not make" (6 mesh, wave64).** An EXEC mask spilled to `v127` lanes and read back per lane (`a2217fcc62753463` at 0x3188, `3bd616200f156efe` at 0x2f88): "a VGPR of spilled SGPRs read per lane" without console lanes.
- **"a descriptor outside the heaps" (4 mesh).** The G-buffer record loads at user data 14 (see "Mesh programs: a waterfall over descriptors at an address passed in root constants").
- **"an s_barrier the console waves of a lockstep group may reach unevenly" (5 compute, wave64).** The loop around the second barrier runs `(n + 1023) >> 10` times, `n` a `v_readfirstlane_b32` of a `buffer_load_dword` with no `offen` or `idxen` (one address for every lane and wave) after the first barrier. `group_split` takes only scalar loads as alike. The same program writes that address (thread 0, after the loop), and with `n` 0 it gets there with no barrier after its read, so another wave could read the new value: alike holds only through what the value is (0 again), not through an order of barriers.
