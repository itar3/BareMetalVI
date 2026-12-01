<h1 align="center">BareMetalVI</h1>

<p align="center">
A console title running <b>natively</b> on Apple Silicon.<br>
No Wine, no CrossOver, no Game Porting Toolkit. The title's own code runs in our process, and its graphics go straight to Metal.
</p>

<p align="center">
<img alt="Apple Silicon M1 or newer" src="https://img.shields.io/badge/Apple%20Silicon-M1%2B-555555">
<img alt="macOS 15 or newer" src="https://img.shields.io/badge/macOS-15%2B-blue">
<a href="https://discord.gg/GfhqdQ37Gu"><img alt="Join the Discord" src="https://img.shields.io/badge/Discord-join-5865F2?logo=discord&logoColor=white"></a>
</p>

> [!IMPORTANT]
> No files from the title are stored here, ever. Everyone runs against their own legally obtained copy.

## Where we are

The title boots, plays its opening movie, shows its start screen and every setup screen with sound and controller input, loads the story and runs into the first scene with dialogue playing. Outdoors looks close to right; indoors is still faulty. It is not playable yet: the world runs slowly, with picture faults and some crashes.

Numbers (frame rate, crash rate, refused shaders, load time) are in [docs/status.md](docs/status.md), written by `tools/macos/bench.sh`. They appear nowhere else. Work is planned by milestone in [docs/ROADMAP.md](docs/ROADMAP.md).

Credit: the lead for the probe tracer and the structure builder came from bulbulogludemir's [VIctory-Metal](https://github.com/bulbulogludemir/VIctory-Metal) fork, with his permission: many thanks to him.

### What works

- The title's x86-64 code runs in our own process under Rosetta. There is no Windows layer underneath.
- About 1,000 Windows and console system calls are reimplemented in Rust for macOS.
- The console's Direct3D 12 command stream is executed on Metal by our own GPU host.
- The console's shaders are translated to DXIL and then to Metal by Apple's Metal Shader Converter.
- Keyboard, Xbox, DualShock 4 and DualSense controllers. Sound through Core Audio.
- The first story scene: outdoors lit by the sun, walls and furniture drawn. Bounced light indoors needs the ray-tracing structure builder, which is off by default (#54, #329).

### What is broken

The full list is the [issue tracker](../../issues), ranked P0 to P2 and planned in [docs/ROADMAP.md](docs/ROADMAP.md). The top of it:

1. **Picture faults:** exploded geometry, huge flat polygons and stray triangles (#533, #534, #535); character hair (#308).
2. **Frame rate** in the world (#23).
3. **Indoor light:** near black without the structure builder, corrupted geometry or white scenes with it (#54, #329).
4. **Crashes, freezes and GPU time-outs** in the world (#366, #227, #9, #529, #530).
5. **Dropped work:** some world draws have no pipeline (#13).
6. **Slow loading:** minutes to the first world frame (#19).

## How it is built

| Layer | What we do | Code |
| --- | --- | --- |
| Title code (x86-64) | Loaded and run in our own process under Rosetta | `crates/baremetal-loader` |
| System calls | Reimplemented in Rust for macOS | `crates/baremetal-hle` |
| Graphics commands (D3D12-style) | Decoded and executed on Metal | `crates/baremetal-gpu`, `crates/baremetal-metal` |
| Shaders (GFX10 machine code) | Translated to DXIL, then converted to Metal | `crates/baremetal-shader` |
| App, window, input | The `baremetal` binary | `apps/baremetal` |

The project is BareMetalVI; in the code, the crates and binary are `baremetal*` and the switches `BAREMETAL_*`.

Deep notes live in [`docs/native-host.md`](docs/native-host.md) and [`docs/native-host-2.md`](docs/native-host-2.md) (frozen: no new entries). Every switch is listed in [`docs/switches.md`](docs/switches.md). The design of the pieces is in [`docs/architecture.md`](docs/architecture.md) and [`docs/metal-backend.md`](docs/metal-backend.md).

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

Tasks are issues; branch from `main` and open a pull request against `main`. The rules for merging, evidence, switches, docs and agents, and the commands to run before a pull request, are in [CONTRIBUTING.md](CONTRIBUTING.md). Agents read [AGENTS.md](AGENTS.md) first. Nothing from the title goes in this repository or to any outside service; `cargo xtask policy` enforces the file rules.

## Licence and credits

Licensed under the [GPL-3.0](LICENSE). If you give anyone a build, you must give them the source too.

This project grew out of [VIctory](https://github.com/Marvisak/VIctory) by Marvisak and contributors and [VIctory for macOS](https://github.com/pragyaangaur/VIctory-macOS) by Pragyaan Gaur and contributors; their history is kept in this repository, as the licence requires. The native macOS host, the GPU host, the Metal backend and the shader translator's split-wave work were built here, by the maintainer and by everyone who sent pull requests, sweeps, traces and test runs while the project was public.
