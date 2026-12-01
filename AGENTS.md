# Working on BareMetalVI (for AI coding agents and humans)

A console title running natively on Apple Silicon, named baremetal (the project grew out of the VIctory emulator). The game's x86-64 code runs in our own process under Rosetta. Its Windows/Xbox system calls are reimplemented in Rust (`crates/baremetal-hle`). Its Direct3D 12 work and GFX10 shaders go to Metal (`crates/baremetal-gpu`, `crates/baremetal-metal`, `crates/baremetal-shader`). Deep notes: `docs/native-host.md` (frozen: no new entries). Open problems are the repository's issues, ranked `P0` to `P2` and planned by milestone in `docs/ROADMAP.md`.

The rules for merging, evidence, switches and docs are in [CONTRIBUTING.md](CONTRIBUTING.md), "Rules", and apply to you in full. This file adds the rules for agents, the GDK reference, and the commands.

## Hard rules

The hard rules are the first section of [CONTRIBUTING.md](CONTRIBUTING.md): nothing from the game is committed, posted or sent to any external service or model; no vendored Apple Metal Shader Converter files; no AI attribution lines. `cargo xtask policy` enforces the file rules. Dumps and traces go to a folder outside the repo. Guesses about undocumented console behaviour are marked in the code with a comment that cites an issue number.

## The GDK reference (GDKX)

A team member who has the GDKX (docs, headers, samples) on their own machine may read it there as a reference to check how the console behaves: D3D12.X/XS function tables and structs, indirect argument types, GameInput, XMem, XGameRuntime. Several guesses were settled this way.

- Handling: it stays on the machine where it is. Never commit, vendor, attach, paste or send its files, headers, samples or passages anywhere: not into the repo, issues, PRs or chats, and not to any external service or model. Don't link its libraries, and don't run its installers or scripts. Treat the confidentiality notices that ship with it as binding on how it is handled.
- What goes in the repo is our own code plus short facts in our own words, cited as "the GDK reference": for example, "indirect argument type 105 is DISPATCH_L2". When a fact replaces a marked guess, remove the guess marker and say in the issue what the reference settled.
- Method slots: count every entry of the interface's whole function table in the header, nested parent tables included (IUnknown 3, ID3D12Object 4, then for a command list GetDevice and GetType), times 8. Do it with a small script over the `(D3DAPI* Name)` lines, not by hand. The 2026.10 headers have a newer list and queue layout than the title was built with. The title's layout lacks `InsertGpuMarker` and `InsertTimingMarker` (list: just before ExecuteIndirect; queue: just after EndEvent), so its slots from there on are 0x10 lower. Example: DispatchX is entry 80 (0x280) in the header's list table, 0x270 in the older layout. Don't use a fixed offset from the header's own struct: it holds only right on one side of that gap.

## Build and check

The toolchain is pinned in `rust-toolchain.toml` (1.98.1). Put its own `bin` first on PATH, or Homebrew's rustc breaks the build with "can't find crate for std":

```bash
export PATH="$(rustup run 1.98.1 rustc --print sysroot)/bin:$PATH"
cargo build --release --target x86_64-apple-darwin -p baremetal
```

No cross tools are needed. CI (`.github/workflows/ci-macos.yml`, GitHub-hosted runners) compiles every test target, lints the macOS target, runs the policy check and the tests that need no GPU. It runs the tests that need no GPU (the metal tests run in a non-required job and skip without the converter). Before opening a PR, run `tools/macos/verify.sh full`, or at least:

```bash
cargo test --workspace --locked --no-run
tools/macos/clippy-macos.sh
cargo xtask policy
```

and the tests of the crates you changed. The `baremetal-gpu` and `baremetal-metal` tests run natively on arm64 (no `--target`; under Rosetta they crash), one at a time (`-- --test-threads=1`, also the default through `RUST_TEST_THREADS` in `.cargo/config.toml`): in parallel, the GPU tests have hung a 16 GB Mac's GPU and panicked it (#20). Don't raise the thread count for them.

## Running the game

You need your own copy of the game. Windowed, for a person: `tools/macos/run-native.sh <game folder>`. Headless, for agents and scripts: `--headless --seconds N`. Logs go to `runs/<date>/baremetal.log`. `tools/macos/run-summary.sh [log]` summarises a run log (fps per 64 frames, shader stalls and refusals, dropped work, audio, GPU errors, how it ended). `run-summary.sh --compare <before.log> <after.log>` prints a before/after table of two runs for an issue. `BENCH_PROFILES=<dir> tools/macos/bench.sh <scene> <game folder> [--runs N] [--seconds S]` runs a scene headless three times and prints one row per run: use it for any number that goes in a PR. A scene profile is your own save in a folder `<scene>/data.clean` under `BENCH_PROFILES` (today only the house scene has been used). Details and diagnostics are in the `run-game` and `debug-graphics` skills (`.claude/skills/`) and `docs/switches.md`.

- Run one game at a time. If several agents share a machine, serialise runs with a lock: `/usr/bin/lockf -k /tmp/baremetal-game.lock nice tools/macos/run-native.sh --headless --seconds 150 <game folder>` (`--seconds` ends the run cleanly).
- Keep builds polite: `-j6` or fewer, under `nice`.
- The game saves its setup choices in `~/.cache/baremetal/data/7952987A/storage`. Once setup has been completed, runs skip the setup screens; delete that folder to see them again.

## Checking a translator change on a shader corpus

A change under `crates/baremetal-shader` can be checked against every shader the game registers, without running it. In the tree before the change and in the tree after it: `cargo run --release -p baremetal-shader --example sweep -- <corpus folder> -j 4 > <outside the repo>/<name>.tsv`. Then `tools/corpus/compare.sh <before>.tsv <after>.tsv` lists the shaders newly translated, the regressions, those whose output changed and those refused for another reason (`--self-test` checks the script). No regression is the bar; explain every changed output.

- The corpus is your own dump (`BAREMETAL_DUMP_ALL_SHADERS=1 BAREMETAL_DUMP_REFUSED=<folder>` on a run): game data. It and the sweep files stay outside the repo and are never committed, attached or sent anywhere; quote counts, shader hashes and refusal messages.
- One target directory per tree, and `-j 4` or fewer for a whole corpus on a shared machine. Details: [Sweeping a shader corpus](docs/native-host-shaders.md#sweeping-a-shader-corpus-1).

## Where things are

| Area | Code |
|---|---|
| Loader, threads, SEH, TEB | `crates/baremetal-loader/src/native/` |
| System calls (HLE) | `crates/baremetal-hle/src/modules/` (Xbox/GDK APIs), `src/host_posix/` (Win32, UCRT, WASAPI, XAudio2 on macOS) |
| Input | `crates/baremetal-hle/src/modules/gameinput.rs`, `apps/baremetal/src/window.rs` |
| GPU host, pipelines, textures | `crates/baremetal-gpu/src/native/` |
| Shader translation (GFX10 to DXIL) | `crates/baremetal-shader/src/emit/` |
| Metal backend | `crates/baremetal-metal/src/` |
| Setup and run scripts | `tools/macos/` |

## Rules for agents

1. Each human answers for their agents' pull requests and reads the diff before asking for review.
2. An agent opens an issue only with a repro command on a bench scene or a failing test. Code-review sweeps go into one checklist issue (#528), not many issues.
3. Agents do not merge, do not add diagnostics to `glue.rs`, `textures.rs`, `gfx.rs` or `native/host.rs`, and do not refactor a file outside their issue.
4. An agent pull request lists the commands it ran and pastes the tail of each output (the template has the place).
5. One game run at a time under the lock; claim the issue (assignee, draft PR with `Refs #<issue>`) before work starts, and never start on an issue assigned to someone else. See [docs/multi-agent.md](docs/multi-agent.md) for branch names and the run lock.
6. Never force-kill a run and never attach a debugger or sampler to one.

## How to work

1. Reproduce with a headless run and the trace variables. Read the log and the image dumps.
2. Hold one hypothesis at a time and prove it with a trace or dump before changing code.
3. Fix it in the shared code, with a unit test that fails without the fix.
4. Put what you learned in the issue, not in `docs/native-host*.md`. Evidence for the PR is in CONTRIBUTING.md, "Evidence".
5. Branch from `main` and open the pull request against `main`. CI must pass and a human reviews and merges.
