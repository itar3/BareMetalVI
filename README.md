<h1 align="center">BareMetalVI</h1>

<p align="center">
A console title running <b>natively</b> on Apple Silicon.<br>
No Wine, no CrossOver, no Game Porting Toolkit. The title's own code runs in our process, and its graphics go straight to Metal.
</p>

<p align="center">
<img alt="Apple Silicon M1 or newer" src="https://img.shields.io/badge/Apple%20Silicon-M1%2B-555555">
<img alt="macOS 15 or newer" src="https://img.shields.io/badge/macOS-15%2B-blue">
<img alt="Overall progress about 65 percent" src="https://img.shields.io/badge/progress-~65%25-orange">
<a href="https://discord.gg/GfhqdQ37Gu"><img alt="Join the Discord" src="https://img.shields.io/badge/Discord-join-5865F2?logo=discord&logoColor=white"></a>
</p>

> [!IMPORTANT]
> No files from the title are stored here, ever. Everyone runs against their own legally obtained copy.

## Where we are

The title boots, plays its opening movie, shows its start screen and every setup screen with sound and controller input, loads the story and reaches the open world: you can walk and drive, and long runs in the world work on Macs with plenty of memory. Outdoors looks close to right; indoors is still dark. It is not playable yet: the world runs far below playable speed, with picture faults, some crashes, no mouse, and 16 GB Macs run out of memory.

Measured numbers (frame rate, crash rate, refused shaders, load time) are in [docs/status.md](docs/status.md), written by `tools/macos/bench.sh`. The progress table below is our own estimate, not a measurement. Work is planned by milestone in [docs/ROADMAP.md](docs/ROADMAP.md).

Credit: the lead for the probe tracer and the structure builder came from bulbulogludemir's [VIctory-Metal](https://github.com/bulbulogludemir/VIctory-Metal) fork, with his permission: many thanks to him.

### Progress

The percentages are our own estimates, not measurements. We update them when something lands. Last update: 1 December 2026.

| Area | Progress | | What is left |
| --- | --- | --- | --- |
| Boot, movies, menus, setup screens | `██████████` | 100% | Nothing known |
| System calls (Windows and console APIs) | `█████████░` | 90% | A few gaps: handle duplication, thread exit, module paths |
| Input (keyboard, mouse and controllers) | `████████░░` | 85% | Controller prompts remain (#611); keyboard taps can get lost at very low frame rates |
| Audio | `████████░░` | 80% | Reverb and convolution effects are silent (#26) |
| Shader translation | `██████████` | 99% | A few hundred shaders still refused, most of them "a descriptor read only as data" (#11). Translating does not prove a shader is correct |
| Loading into the world | `███████░░░` | 70% | Minutes to the first world frame (#19); pipeline builds can starve the frame (#605) |
| Picture correctness in the world | `██████░░░░` | 65% | Exploded geometry (#533), objects black in some runs (#230), missing bodies and hair (#308), some draws dropped (#13) |
| Lighting | `██████░░░░` | 60% | Indoors is dark: direct light is partly dropped by refused shaders (#11), and bounced light needs the structure builder, which crashes during loading (#54, #227) |
| Stability in the world | `██████░░░░` | 60% | Long runs in the world work on larger Macs, but crashes remain (#366, #227, #9) and 16 GB Macs run out of GPU memory (#8) |
| Frame rate in the world | `██░░░░░░░░` | 20% | Still far below playable speed, but the opening scenes can now be played on arm64 with the CPU cuts in #681. One host thread holding the title lock is the limit (#23): finding the textures each submission reads, texture sync (#128) and re-copying unchanged descriptors (#536, #537) are being cut |
| Running without Rosetta (arm64 recompile) | `██████░░░░` | 65% | Runs the prologue and the world, and is clearly faster than Rosetta in our A/B runs (#681, #196). Needs the title recompiled with `tools/macos/lift-all.sh` first; crashes and memory limits are being hunted down (#196) |
| **Overall, toward a playable first hour** | `███████░░░` | **~65%** | |

### What works

- The title's x86-64 code runs in our own process under Rosetta. There is no Windows layer underneath.
- About 1,000 Windows and console system calls are reimplemented in Rust for macOS.
- The console's Direct3D 12 command stream is executed on Metal by our own GPU host.
- The console's shaders are translated to DXIL and then to Metal by Apple's Metal Shader Converter.
- Keyboard, Xbox, DualShock 4 and DualSense controllers. Sound through Core Audio.
- The open world outdoors: roads, buildings, foliage, shadows, vehicles, the HUD and the minimap.
- An arm64 build that runs the title's code without Rosetta (recompiled ahead of time). It runs the prologue and the world and is clearly faster than Rosetta in our A/B runs (#681); making it the default is tracked in #196.

### What is broken

The full list is the [issue tracker](../../issues), ranked P0 to P2 and planned in [docs/ROADMAP.md](docs/ROADMAP.md). The top of it:

1. **Picture faults:** exploded geometry, huge flat polygons and stray triangles (#533, #534, #535); character hair and missing bodies (#308); objects textured in one run and black in the next (#230).
2. **Frame rate** in the world (#23).
3. **Indoor light:** direct light is partly dropped because its shaders are still refused (#11); bounced light needs the ray-tracing structure builder, which crashes during loading when on (#54, #227).
4. **Crashes, freezes and GPU time-outs** in the world (#366, #227, #9, #529, #530).
5. **Dropped work:** some world draws have no pipeline (#13).
6. **Slow loading:** minutes to the first world frame (#19).
7. **16 GB Macs** run out of GPU memory in the world (#8).
8. **Input prompts:** the on-screen controls still show controller buttons (#611).

## How it is built

| Layer | What we do | Code |
| --- | --- | --- |
| Title code (x86-64) | Loaded and run in our own process under Rosetta | `crates/baremetal-loader` |
| System calls | Reimplemented in Rust for macOS | `crates/baremetal-hle` |
| Graphics commands (D3D12-style) | Decoded and executed on Metal | `crates/baremetal-gpu`, `crates/baremetal-metal` |
| Shaders (GFX10 machine code) | Translated to DXIL, then converted to Metal | `crates/baremetal-shader` |
| App, window, input | The `baremetal` binary | `apps/baremetal` |

The project is BareMetalVI; in the code, the crates and binary are `baremetal*` and the switches `BAREMETAL_*`.

The [native host index](docs/native-host.md) links to the frozen notes by topic. Every switch is listed in [`docs/switches.md`](docs/switches.md). The design of the pieces is in [`docs/architecture.md`](docs/architecture.md) and [`docs/metal-backend.md`](docs/metal-backend.md).

## Get it running

You need:

- an Apple Silicon Mac (M1 or newer) with macOS 15 or newer and about 20 GB free;
- [rustup](https://rustup.rs) (not Homebrew's `rust` package);
- Apple's free [Metal Shader Converter](https://developer.apple.com/metal/shader-converter/) 3.0 or newer;
- your own copy of the title's console files.

On Macs with less than 24 GB of unified memory, the launcher and runtime use Series S. Macs with 24 GB or more can use either profile.
Automatic selects Series X on Macs with at least 32 GB of unified memory and at least 14 Apple GPU cores (Pro, Max or Ultra class).
Automatic selects Series S on other Macs, including base chips and Macs whose GPU core count cannot be read.
Testers can set `BAREMETAL_ALLOW_SERIES_X_LOW_MEMORY=1` to allow an explicit Series X request below 24 GB. See [#8](https://github.com/BareMetalVI/BareMetalVI/issues/8).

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

**3. Run into the lit world.** Today's best picture needs these switches. The default command should be the best picture, so removing each one is milestone M1 work (see [docs/ROADMAP.md](docs/ROADMAP.md)):

```bash
BAREMETAL_CONSOLE_PIPELINES=0 BAREMETAL_METAL_RESIDENCY_SETS=1 BAREMETAL_TEXTURE_DROP_TOP_MIP=1 BAREMETAL_OUTPUT=1280x720 BAREMETAL_UPSCALER=6 BAREMETAL_STEP_OVER=pool tools/macos/run-native.sh --console series-s --seconds 480 /path/to/your/title/folder
```

Expect a black or slow window for the first minutes while shaders compile.

**4. Read the run.**

```bash
tools/macos/run-summary.sh
```

It summarises the newest log: frame rate over time, refused shaders, dropped work, GPU errors and how the run ended. `run-summary.sh --compare before.log after.log` prints a before and after table for a pull request.

### The launcher app

**Easiest: download it.** Get `BareMetalVI-Launcher.zip` from the newest `launcher-*` release on the [Releases page](https://github.com/BareMetalVI/BareMetalVI/releases), unzip it and move **BareMetalVI Launcher.app** to Applications. The app is not notarized, so the first time right-click it and choose **Open** (or run `xattr -dr com.apple.quarantine "/Applications/BareMetalVI Launcher.app"`). Apple Silicon and macOS 14 or newer.

**Or build it** from the repository root. This needs full Xcode, not only the Command Line Tools (SwiftUI's macros ship with Xcode; with the Command Line Tools alone the build stops with `plugin for module 'SwiftUIMacros' not found`). The script uses Xcode automatically when it is installed:

```bash
apps/macos-launcher/build-app.sh
open "apps/macos-launcher/build/BareMetalVI Launcher.app"
```

The launcher builds and runs the runtime from a checkout of this repository: in **Settings → Builds** point it at your clone (or let it make one).

On first launch, open **Settings → General** and choose the folder that contains the main executable. If macOS asks for access to Downloads, Desktop, or Documents, allow the launcher to read the folder.

Select an existing build or use **Settings → Builds** to build one. **Play** uses the selected build's defaults. **Best picture** applies the workarounds from step 3 at full render scale. **Max FPS** sets 720p at full render scale. See the [launcher guide](apps/macos-launcher/README.md) for the other presets and tester reports.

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

Click inside the focused game window to capture the mouse. Press Escape or switch apps to release it.
Mouse motion drives the stand-in pad's right stick. Left and right click drive the left and right triggers. Scroll up or down for the left or right shoulder.
A physical controller takes priority when you use it. Set `BAREMETAL_MOUSE_LOOK=0` to turn off mouse look or change `BAREMETAL_MOUSE_LOOK_SENSITIVITY` to tune it.

For testing the separate mouse device (#611), set `BAREMETAL_MOUSE=1`. In this mode, F12 toggles capture. Use `BAREMETAL_MOUSE=only` to disable the stand-in pad.

## How we work

Tasks are issues; branch from `main` and open a pull request against `main`. The rules for merging, evidence, switches, docs and agents, and the commands to run before a pull request, are in [CONTRIBUTING.md](CONTRIBUTING.md). Agents read [AGENTS.md](AGENTS.md) first. Nothing from the title goes in this repository or to any outside service; `cargo xtask policy` enforces the file rules.

## Licence and credits

Licensed under the [GPL-3.0](LICENSE). If you give anyone a build, you must give them the source too.

This project grew out of [VIctory](https://github.com/Marvisak/VIctory) by Marvisak and contributors and [VIctory for macOS](https://github.com/pragyaangaur/VIctory-macOS) by Pragyaan Gaur and contributors; their history is kept in this repository, as the licence requires. The native macOS host, the GPU host, the Metal backend and the shader translator's split-wave work were built here, by the maintainer and by everyone who sent pull requests, sweeps, traces and test runs while the project was public.
