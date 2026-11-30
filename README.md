<h1 align="center">BareMetalVI</h1>

<p align="center">
A console title running <b>natively</b> on Apple Silicon.<br>
No Wine, no CrossOver, no Game Porting Toolkit. The title's own code runs in our process, and its graphics go straight to Metal.
</p>

<p align="center">
<img alt="Apple Silicon M1 or newer" src="https://img.shields.io/badge/Apple%20Silicon-M1%2B-555555">
<img alt="macOS 15 or newer" src="https://img.shields.io/badge/macOS-15%2B-blue">
<img alt="Overall progress about 66 percent" src="https://img.shields.io/badge/progress-~66%25-orange">
<a href="https://discord.gg/GfhqdQ37Gu"><img alt="Join the Discord" src="https://img.shields.io/badge/Discord-join-5865F2?logo=discord&logoColor=white"></a>
</p>

> [!IMPORTANT]
> No files from the title are stored here, ever. Everyone runs against their own legally obtained copy.

## Where we are

**Status on 30 November 2026: the opening scene of the story is on screen on Metal. Outdoors looks close to right; indoors is still faulty. It is not playable yet: about 4 frames per second in the world (29 November, windowed, structure builder off), with picture faults and some crashes.**

The title boots, plays its opening movie, shows its start screen and every setup screen at full speed with sound and controller input, loads the story and runs into the first scene with dialogue playing. The first interior's walls are drawn. Outdoors (sun, sky, water, foliage) looks close to right.

**Indoor lighting.** The title's ray-traced bounced light needs its ray-tracing structure builder (`BAREMETAL_BVH_BUILDER=1`, off by default). #252 gives the probe tracer the structure's address, #255 fills the local-light grid and #213 translates many of the shaders that were refused (switch `BAREMETAL_STALE_JOINS=1`, a marked guess); all three are on `main`. The builder fix (#244) is still a draft: it stops the world-load crash, but the builder still overwrites geometry, and a scene can render almost white with it on (#329). Without the builder rooms are near black; the draft stand-in light (#246) makes them visible for testing. The lead for #252 and #244 came from bulbulogludemir's [VIctory-Metal](https://github.com/bulbulogludemir/VIctory-Metal) fork, with his permission: many thanks to him. Current graphics work is tracked in #250.

### New since 29 November

- **White world after loading a save** fixed for the default setup (#313). With the builder on it can still happen (#329). Where it happens, the exposure histogram stays empty, so the exposure pins at its clamp and the tone map saturates.
- **Characters and materials:** textures read through bindless indices are now kept and re-mirrored (#268, closes the grey and black surfaces issue #230).
- **Shaders:** many more refusals resolved (#213, #279, #299, #315, #322, #336, #338, #342, #344, #377 and others): 1,002 refused on 29 November, 328 on 30 November. The slowest compute program measured, about 14% of world GPU time, fell from 10.9 ms a dispatch to under about 0.4 ms (#336).
- **Speed and memory:** GPU and Metal improvements ported from froziiik's fork, cutting host texture copies by about 0.5 to 0.7 GB (#306).
- **Tools:** an on-screen stats HUD (#311) and startup cache counts in the run summary (#290).

### Progress

The percentages are our own estimates, not measurements. We update them when something lands.

| Area | Progress | | What is left |
| --- | --- | --- | --- |
| Boot, movies, menus, setup screens | `██████████` | 100% | Nothing known |
| System calls (Windows and console APIs) | `█████████░` | 90% | A few gaps: handle duplication, thread exit, module paths |
| Input (keyboard and controllers) | `█████████░` | 90% | Taps get lost at very low frame rates |
| Audio | `████████░░` | 80% | Reverb and convolution effects are silent |
| Shader translation | `██████████` | 99% | In a full sweep on 30 November (after #377) 40,316 of 40,644 shader containers translated and 328 were refused; 84 of those are used in world runs, all "a descriptor read only as data" (#11). Translating does not prove a shader is correct |
| Loading into the story | `███████░░░` | 70% | The world takes about 4 minutes to appear; after a translator change, about 70 s of shader preparation (with a progress bar) before the title starts |
| Picture correctness in the world | `██████░░░░` | 65% | Smears and flat polygons (#14), white patches and speckle, missing hair (#308), some draws dropped (#13) |
| Lighting | `███████░░░` | 70% | Bounced light indoors needs the builder (draft #244), which still corrupts geometry; blocky light squares and warm spots remain |
| Stability in the world | `██████░░░░` | 55% | Crashes 7 to 24 minutes into the world (#366) and during the world load (#227); GPU time-outs |
| Frame rate in the world | `█░░░░░░░░░` | 10% | About 4 fps against a 30 fps target; costs under the title lock are being measured and cut (#341, #345, #357) |
| Running without Rosetta (arm64 recompile) | `█████░░░░░` | 50% | Runs natively from statically recompiled code and performs on par with the Rosetta build, but crashes more often; open crashes and memory limits are recorded in #196 |
| **Overall, toward a playable first hour** | `███████░░░` | **~66%** | |

### What works

- The title's x86-64 code runs in our own process under Rosetta. There is no Windows layer underneath.
- About 1,000 Windows and console system calls are reimplemented in Rust for macOS.
- The console's Direct3D 12 command stream is executed on Metal by our own GPU host.
- The console's shaders are translated to DXIL and then to Metal by Apple's Metal Shader Converter.
- Keyboard, Xbox, DualShock 4 and DualSense controllers. Sound through Core Audio.
- The first story scene: outdoors lit by the sun, walls and furniture drawn; bounced light indoors only with the draft builder fix.

### What is broken

The full list is the [issue tracker](../../issues), ranked P0 to P2. The top of it:

1. **Smears and huge flat polygons** while walking through the prison (#14).
2. **Frame rate.** About 4 fps in the world.
3. **Indoor light.** Near black without the structure builder, corrupted geometry or white scenes with it (#54, #329). White patches and speckle on walls.
4. **Crashes, freezes and GPU time-outs** in the world (#366, #227, #7, #9).
5. **Dropped work.** About 1.4% of world draws have no pipeline (#13); refused compute shaders cost, among other things, character hair (#308).
6. **Slow loading.** About 4 minutes to the first world frame (#19).

## How it is built

| Layer | What we do | Code |
| --- | --- | --- |
| Title code (x86-64) | Loaded and run in our own process under Rosetta | `crates/baremetal-loader` |
| System calls | Reimplemented in Rust for macOS | `crates/baremetal-hle` |
| Graphics commands (D3D12-style) | Decoded and executed on Metal | `crates/baremetal-gpu`, `crates/baremetal-metal` |
| Shaders (GFX10 machine code) | Translated to DXIL, then converted to Metal | `crates/baremetal-shader` |
| App, window, input | The `baremetal` binary | `apps/baremetal` |

The project is BareMetalVI; in the code, the crates and binary are `baremetal*` and the switches `BAREMETAL_*`. Older `VICTORY_*` switch names still work.

Deep notes live in [`docs/native-host.md`](docs/native-host.md) and [`docs/native-host-2.md`](docs/native-host-2.md). The design of the pieces is in [`docs/architecture.md`](docs/architecture.md) and [`docs/metal-backend.md`](docs/metal-backend.md).

## Get it running

You need:

- an Apple Silicon Mac (M1 or newer) with macOS 15 or newer and about 20 GB free;
- [rustup](https://rustup.rs) (not Homebrew's `rust` package);
- Apple's free [Metal Shader Converter](https://developer.apple.com/metal/shader-converter/) 3.0 or newer;
- your own copy of the title's console files.

**1. Build.**

```bash
tools/macos/native-setup.sh
```

The script checks Rosetta, the Xcode command line tools, rustup and the Metal Shader Converter, tells you what is missing, then builds the `baremetal` binary.

**2. Run.** Point it at the folder that holds the title's main executable.

```bash
tools/macos/run-native.sh /path/to/your/title/folder
```

A window opens. The script presses Enter for you to get past the start screen. The log is saved under `runs/`.

**3. Run into the lit world.** These are the switches today's best picture was taken with:

```bash
BAREMETAL_CONSOLE_PIPELINES=0 BAREMETAL_METAL_RESIDENCY_SETS=1 BAREMETAL_TEXTURE_DROP_TOP_MIP=1 BAREMETAL_OUTPUT=1280x720 BAREMETAL_UPSCALER=6 BAREMETAL_STEP_OVER=pool BAREMETAL_PIPELINE_TIMEOUT_S=15 tools/macos/run-native.sh --console series-s --seconds 480 /path/to/your/title/folder
```

Expect a black or slow window for the first minutes while shaders compile. The world appears after about 4 minutes.

**4. Read the run.**

```bash
tools/macos/run-summary.sh
```

It summarises the newest log: frame rate over time, refused shaders, dropped work, GPU errors and how the run ended. `run-summary.sh --compare before.log after.log` prints a before and after table for a pull request.

### Controls

| Keys | Pad |
| --- | --- |
| Enter, Space | A |
| Escape, Backspace | B |
| X, Y | X, Y |
| Arrow keys | D-pad |
| W A S D | Left stick |
| Tab | Menu |
| Q, E | Shoulders |
| Z, C | Triggers |

A connected Xbox, DualShock 4 or DualSense controller works while the window is in front.

## How we work

- **Tasks are issues.** Every task is one issue in this repository, labelled by area and by priority (P0, P1, P2).
- **One owner per task.** The assignee owns the issue. You are either handed one, or you assign an open, unassigned issue to yourself.
- **The board.** [BareMetalVI board](https://github.com/orgs/BareMetalVI/projects/1) shows every task by status, priority and owner.
- **Branch from `main`, pull request against `main`.** Open a draft pull request that says `Refs #<issue>` at your first commit, so others can see the work.
- **Labels show state.** `in progress` means someone owns it. `needs owner` means it waits on a review or an answer from the maintainer.
- **Stale tasks are freed.** A task with nothing from its owner for two days gets a nudge. After four days it goes back to the pool.

CI ([CONTRIBUTING.md](CONTRIBUTING.md#ci)) runs the policy check, the Windows clippy gate and the tests that need no GPU on every pull request. It does not run the GPU and converter tests, so before you mark a pull request ready, run:

```bash
cargo test -p baremetal-hle -p baremetal -p baremetal-gpu -p xtask
```

```bash
cargo clippy --workspace --all-targets --target x86_64-pc-windows-gnullvm -- -D warnings
```

```bash
cargo xtask policy
```

A change to the shader translator also needs a corpus sweep with no regression. [`AGENTS.md`](AGENTS.md) explains how, and holds the working rules for people and coding agents alike.

## Rules

- **Nothing from the title goes in the repository:** no executables, data, shaders, disassembly, dumps, screenshots or audio. `cargo xtask policy` enforces this.
- **Nothing from the title goes to any outside service or model.**
- **Do not vendor** Apple's Metal Shader Converter.
- **Guesses about undocumented console behaviour** are marked in the code and explained in the docs.
- **New diagnostics are off by default,** behind a `BAREMETAL_*` switch, and documented.
- **Keep the Mac safe.** One run at a time. Never force-kill a run, and never attach a debugger or sampler to it: a stopped run can strand GPU memory until a reboot.

## Licence and credits

Licensed under the [GPL-3.0](LICENSE). If you give anyone a build, you must give them the source too.

This project grew out of [VIctory](https://github.com/Marvisak/VIctory) by Marvisak and contributors and [VIctory for macOS](https://github.com/pragyaangaur/VIctory-macOS) by Pragyaan Gaur and contributors; their history is kept in this repository, as the licence requires. The native macOS host, the GPU host, the Metal backend and the shader translator's split-wave work were built here, by the maintainer and by everyone who sent pull requests, sweeps, traces and test runs while the project was public.
