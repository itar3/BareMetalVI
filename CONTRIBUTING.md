# Contributing to BareMetalVI

The goal: the title running natively on an Apple Silicon Mac, from a copy the player owns. People and coding agents follow the same rules. Agents also read [AGENTS.md](AGENTS.md).

## The one rule

**Nothing from the game is ever committed or posted.** That covers executables, DLLs, shaders, textures, audio, keys, dumps, decrypted files, disassembly listings and screenshots of game content. The same goes for Microsoft's GDK and Apple's SDK files (the Metal Shader Converter is installed by each user, never vendored). `cargo xtask policy` checks this. Pull requests that break it are closed. Findings such as "the boot waits on the record at this address" are fine and welcome; copied code or bytes are not. How the GDK reference may be used is in AGENTS.md, "The GDK reference".

Also: no AI attribution lines (`Co-Authored-By`, "Generated with ...") in commits or pull requests, and keep the Mac safe: one game run at a time, never force-kill a run, and never attach a debugger or sampler to one (a stopped run can strand GPU memory until a reboot).

## Set up

Follow [Get it running](README.md#get-it-running) in the README. Put the toolchain pinned in `rust-toolchain.toml` first on `PATH` to avoid mixing it with Homebrew's compiler. The runtime ships for native macOS. Cross tools are still needed for the PE test fixtures and the legacy Windows checks in `tools/macos/verify.sh`.

```bash
export PATH="$(rustup run 1.98.1 rustc --print sysroot)/bin:$PATH"
cargo build --release --target x86_64-apple-darwin -p baremetal
```

## Check before you open a pull request

`tools/macos/verify.sh full` runs the tests, the policy check and clippy; also run `cargo test --workspace --locked --no-run`. At the least:

```bash
cargo test --workspace --locked --no-run
tools/macos/clippy-macos.sh
cargo xtask policy
```

- Run the unit tests of the crates you changed. The `baremetal-gpu` and `baremetal-metal` tests run on the native arm64 host (no `--target`), one at a time (`-- --test-threads=1`): in parallel they have hung a 16 GB Mac's GPU (#20). `baremetal-hle` and the `baremetal` app run as x86_64 under Rosetta.
- `tools/macos/clippy-macos.sh` lints the macOS target. Its allow list, `tools/macos/clippy-allow.txt`, may only shrink: fix a lint everywhere, then delete its line; never add one.
- `BAREMETAL_REQUIRE_GPU=1` makes a GPU test that would skip fail instead (`verify.sh full` sets it). A skipped test is not a pass.

## Rules

### Merging

1. The gate is local: on top of current `main` the change builds, its tests pass (GPU suite no worse than `main`), and `cargo xtask policy` and `cargo xtask switches` are clean; default-on behaviour also needs an in-game check. Put the commands and results in the PR. GitHub CI is advisory: if it is red, cancelled or slow, comment `CI bypass request` on the PR and tag the maintainer (@bulbulogludemir); a maintainer then merges after checking the local results.
2. Never merge over CHANGES_REQUESTED; read every review comment.
3. One issue per pull request, and at most 400 changed non-test lines. Larger work is a stack, landed bottom-up.
4. Until `glue.rs`, `textures.rs`, `gfx.rs` and `native/host.rs` are split, a pull request may add at most 50 net non-test lines to any of them. New code goes in a new module.
5. No recreated pull requests and no history rewrites. A draft idle for 7 days is closed; the branch stays.

### Evidence

Put it in the pull request body (the template has the block). Without it the pull request stays a draft.

1. **Picture change:** `tools/macos/bench.sh` on the named scene, 3 runs before and 3 after. Until the M0 picture score exists, give the bench rows and say in words what changed in the picture. Pictures stay on your machine. A scene profile is your own save of the title in a folder `<scene>/data.clean` under `BENCH_PROFILES`; today only the house scene has been used.
2. **Speed change:** median fps of 3 runs before and after; the gain must exceed the run-to-run spread printed in [docs/status.md](docs/status.md).
3. **Stability change:** the number of runs and minutes without the failure signature, against the baseline rate.
4. **Translator change:** a corpus sweep compare (AGENTS.md, "Checking a translator change") with no regression, and every changed output explained.
5. **Bug found by reading code:** a unit test that fails without the fix.
6. Tests-only and docs-only pull requests are exempt. "Looks better" is not evidence.

### Switches

Every switch is a row in the switch registry in `crates/baremetal-core`; [docs/switches.md](docs/switches.md) is generated from it.

1. No registry row, no merge. The row (or its text) names the kind, the default, the owner issue and, for a kill switch or experiment, the expiry date. The registry's check is not on yet (M0, #513), so reviewers check for the row until it is.
2. Lifetimes: a **kill switch** for a new path expires 7 days after merge (delete the switch or revert the path); an **experiment** is off by default and expires in 14 days with a bench verdict in its issue, or it is deleted. Other switches are permanent; diagnostics are off by default and their code lives in a trace module.
3. Names are `BAREMETAL_<AREA>_<THING>`, positive only (no `NO_`), with a `TRACE_` or `DUMP_` prefix for diagnostics and no bare words.
4. One parser: read switches through the registry, not `std::env::var`.
5. The launcher's default command is the product. Any switch the best picture needs is a milestone M1 issue to flip or remove.
6. The number of switches must not rise; the target is 150 or fewer by the end of M2.

### Docs

1. One fact, one file. Pull requests do not append to diaries; investigation notes live in the issue. The [native host diaries](docs/native-host.md) are frozen topic notes with indexes for the original links.
2. Status numbers (fps, crash rate, percentages) appear only in `docs/status.md`, written by `bench.sh`. The README links to it. One exception: the README's progress table and badge, labelled as the maintainers' estimate, not a measurement.
3. Code comments cite an issue number or a stable anchor, never a heading.
4. Skills and the README may name only switches that are in the registry.

## Find something to work on

- The [issues](../../issues) are the task list, ranked `P0` to `P2` and labelled by area. [docs/ROADMAP.md](docs/ROADMAP.md) puts them in order by milestone (M0 to M5).
- The [board](https://github.com/orgs/BareMetalVI/projects/1) shows every task by status, priority and owner.
- Issues labelled `good first issue` are small and self-contained.
- A bug report needs a repro command on a bench scene or a failing test. Until M0 ships the three scenes, a `tools/macos/run-native.sh` command plus the `tools/macos/run-summary.sh` output of its log is accepted. Use the issue forms.

## Claim it before you start

Tasks are the issues of this repository, and each has one assignee.

1. **Take one.** Work on the issue you are assigned, or assign an open, unassigned issue to yourself (or comment on it that you want it). Never start work on an issue assigned to someone else. No issue for it yet? Open one, with what is wrong and what you plan to do.
2. **Open a draft pull request early**, from a branch off `main` named `<your login>/<short-slug>` and against `main`, with `Refs #<issue>` in its description, at your first commit. CI runs on every push to it, drafts included. Collaborators push branches here; everyone else uses a fork. Never push to `main` directly, and never push to someone else's branch.
3. **Labels show the state:** `in progress` while you work on it, `needs owner` when it waits on the owner.

One issue is one task. If an issue covers several pieces of work (a tracker), say which piece you are taking, or open a smaller issue for it.

## CI

`.github/workflows/ci-macos.yml` runs on GitHub-hosted runners for pull requests, pushes to
`main`, nightly and by hand. A new push to a pull request cancels its older run. Pushes to
`main`, nightly and manual runs check the full workspace. On a pull request, documentation
and Swift launcher changes skip the Rust suite and native packaging checks. Crate changes check those crates and their dependents. Shared tools, fixtures and workspace changes run the full suite.

| Job | What it checks |
| --- | --- |
| Format, policy and scripts | Runs rustfmt on new `.rs` files, the policy and advisory switch checks, and portable script tests on Ubuntu. |
| Clippy (Windows target) | Lints the Windows target on Ubuntu. |
| Run GPU-free unit tests | Runs portable tests on Ubuntu, including core and recomp unit tests. |
| macOS compilation, Clippy and tests | One Mac runs native packaging tests under Bash 3.2, lints both macOS targets, compiles selected test targets, and runs the selected platform, loader, HLE, app and runtime suites. Hosted runners compile the Metal tests and skip execution (#667). |
| Unit tests (no GPU, no converter) | Reports Ubuntu tests and the required macOS results to the ruleset. HLE, app and runtime results remain advisory. |

Only `main` writes the shared Rust and Homebrew caches. Pull requests can read them.

CI does not cover:

- the `baremetal-gpu` tests and anything else that needs a GPU or the Metal Shader Converter: run `tools/macos/verify.sh full` on your Mac. A team Mac also runs the GPU suites nightly against `main` (`tools/macos/nightly-gpu.sh`); pull request code never runs on it;
- the Rosetta differential tests of `baremetal-recomp` (`tests/`): they take many minutes. Its unit tests run;
- rustfmt on files that already exist: most of the tree predates rustfmt, so only new files are checked;
- anything that needs the title. CI never has it.

Other workflows: `triage.yml` labels each new issue `needs-triage`, `labeler.yml` adds area labels to a pull request from the paths it changes (`.github/labeler.yml`), and `stale.yml` labels issues and pull requests with no activity for 21 days `stale` once a week. Nothing closes them, and `P0` and `blocked` are exempt.

## How the code is laid out

| Crate | What it does |
| --- | --- |
| `crates/baremetal-loader` | Maps the game's PE files, TLS, exceptions, the Windows to macOS calling-convention bridge (`native/`) |
| `crates/baremetal-hle` | The Windows and Xbox system calls, reimplemented (`host_posix/` for macOS, `modules/` for Xbox APIs) |
| `crates/baremetal-gpu` | Console Direct3D 12.X on the native Metal path (`native/`) |
| `crates/baremetal-shader` | GFX10 (RDNA2) shader decoding and translation to DXIL |
| `crates/baremetal-metal` | Metal and Metal Shader Converter glue |
| `crates/baremetal-platform` | Memory, threads and sync on macOS |
| `apps/baremetal` | The command-line front end (`baremetal run`) |

## Debugging a run

Every diagnostic is an environment variable. [docs/switches.md](docs/switches.md) lists all of them, generated from the switch registry; [Bring-up diagnostics](docs/native-host-diagnostics.md#bring-up-diagnostics-native-path) explains many of them. A few common ones:

| Variable | What it does |
| --- | --- |
| `BAREMETAL_GUESS_GRAPHICS=1` | Build graphics pipelines from the console descriptions (on by default in `run-native.sh`) |
| `BAREMETAL_DUMP_TARGETS=<dir>,<s>,<every>` | Save render targets as PPM files |
| `BAREMETAL_TRACE_FAILS=1` | Log every failing system call |
| `BAREMETAL_DUMP_THREADS=<s>` | Dump every thread's stack after `<s>` seconds |

## Be kind

Be patient with newcomers, assume good faith, and keep discussion about the code. Harassment of any kind isn't tolerated. By contributing, you agree to license your work under the GPL-3.0.
