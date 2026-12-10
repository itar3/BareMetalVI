//! The table of every `BAREMETAL_*` switch (see the parent module for the columns).
//!
//! Keep it sorted by scope, then by name. After an edit, run `cargo xtask switches` to
//! regenerate `docs/switches.md`.

super::switches! {
    // Host
    CACHE_DIR: String = "config, else user cache", Host, Stable, Value,
        "Root folder for derived data (shader caches, images); must be outside the repository";
    CONFIG: String = "baremetal.toml", Host, Stable, Value,
        "Path of the config file to read instead of ./baremetal.toml; it must exist";
    DATA_DIR: String = "config, else user cache", Host, Stable, Value,
        "Folder for what titles save and must keep (persistent storage); must be outside the repository";
    FIDELITYFX_DIR: String = "unset", Host, Deprecated, Value,
        "Folder of the user's FidelityFX for PC, used instead of the title's console upscaler (Windows host only)";
    GAME_DIR: String = "unset", Host, Stable, Value,
        "Folder of the user's dump of the title";
    LOG: String = "default level", Host, Stable, Value,
        "Tracing filter (EnvFilter syntax, e.g. baremetal_loader=trace,info); falls back to RUST_LOG";
    TEST_TITLES: List = "config, else none", Host, Stable, Value,
        "Other title folders scanned beside the game folder when a command gets no paths (OS path-list separator)";
    TITLE_QOS: Enum = "off", Host, Experimental, Value,
        "Promotes title threads to user-interactive QoS: frame = main and present threads; all or 1 = also workers";
    HOST_QOS: Bool = "off", Host, Experimental, OnlyOne,
        "Runs the host's own frame threads (submit, host, probes, texture scan, drawables) at user-interactive QoS (#609)";
    NO_DEPTH_WRITE: List = "unset", Gpu, Experimental, Value,
        "Comma list of 16-digit pixel shader hashes whose pipelines get no depth writes (letterbox bar fill: edc1cad8ffb79bc9)";
    PIPELINE_COMPILE_THREADS: Int = "half the performance cores", Host, Experimental, Value,
        "Number of pipeline-compile threads (#605); default half the performance cores, at least 2";
    PIPELINE_COMPILE_QOS: Enum = "utility", Host, Experimental, Value,
        "QoS class of the pipeline-compile threads (#605): utility, or default for the OS default";

    // App
    ALLOW_SERIES_X_LOW_MEMORY: Bool = "off", App, Stable, OnlyOne,
        "Allows an explicit Series X request on Macs with less than 24 GB of physical memory when set to 1 (#8)";
    CRASH_SAVE: List = "unset", App, Deprecated, Value,
        "On a crash, saves title ranges <rva>:<len>,... (hex) to crash-<rva>.bin in the cache dir (Windows host only)";
    EMIT_DUMP: String = "unset", App, Deprecated, Value,
        "Directory for every emitted DXIL (with --list) and validator failure dumps from translate (Windows host only)";
    FRAME_DUMP: String = "unset", App, Diagnostic, Value,
        "<seconds>,<file.ppm>: after that many seconds, logs frame and shader counts and saves the last frame as PPM";
    LIFT_DIR: String = "unset", App, Experimental, Value,
        "Folder of the recompiled title units (<name>/lib<name>.dylib, rt/librt.dylib) for the arm64 host";
    LIST_DXIL: Bool = "off", App, Diagnostic, Set,
        "Tool input: translate --list also prints a hash of each translation's DXIL, to compare two builds";
    LOOKUP_EXIT: Bool = "on", App, KillSwitch, Value,
        "Patches the lookup miss path in the known build to exit, not loop; trimmed 0 leaves the code, 1 on";
    MESH_PAIRS_OUT: String = "unset", App, Diagnostic, Value,
        "Tool input: directory where translate --mesh-pairs also writes the DXIL of every pass and the pixel program";
    NATIVE_NO_APPNAP: Bool = "off", App, Experimental, Number,
        "Holds a latency-critical activity for the windowed process, including while macOS would apply App Nap (#627)";
    NO_HANG_WATCHDOG: Bool = "on", App, KillSwitch, UnlessZero,
        "Patches out the title's hang watchdog in the known build; 0 keeps the watchdog";
    PAIRS: List = "unset", App, Deprecated, Value,
        "Comma list of <vertex>+<pixel> shader names: translate builds a pipeline for each pair (Windows host only)";
    PATCH_MASKED: List = "unset", App, Deprecated, Value,
        "all, or comma list of hex RVAs: rewrites masked stores as plain stores at load (Windows host only)";
    PREBUILD_KEYS: String = "unset", App, Deprecated, Value,
        "File to write each pipeline record's key and shaders to; the pre-build then makes nothing (Windows host only)";
    PREWARM_FIRST: Bool = "on", App, KillSwitch, UnlessZero,
        "Translates last runs' shaders and builds their compute pipelines before the title starts; 0 skips it";
    SKIP_CPU_CHECK: Bool = "off", App, Deprecated, OnlyOne,
        "Skips the AVX2 check before the title runs, for CPU emulators (Windows host only)";
    STATS_HUD: Bool = "off", App, Stable, Number,
        "Shows the statistics overlay (FPS, CPU, RAM) at the top left of the macOS game window";

    // Loader
    CRASH_BREAKPOINTS: Bool = "off", Loader, Deprecated, Number,
        "Also writes first-chance breakpoint reports to the crash log file (Windows host only)";
    DUMP_MEM: String = "unset", Loader, Diagnostic, Value,
        "<hex address>,<count>: logs that many qwords from the address in each thread dump", requires DUMP_THREADS;
    DUMP_REGISTRY: String = "unset", Loader, Deprecated, Value,
        "Directory for the title's subsystem-registry state, written at its first int3 (Windows host only)";
    DUMP_REGS: Bool = "off", Loader, Diagnostic, Set,
        "Adds the title's callee-saved registers and the qwords they point at to each thread dump line";
    DUMP_STACK: Bool = "off", Loader, Diagnostic, Set,
        "Adds 96 stack words above the host call, and the data they point at, to each thread dump line";
    DUMP_THREADS: Int = "unset", Loader, Diagnostic, Value,
        "Seconds before the one-time dump of every title thread; 0 dumps at the first int3 or unhandled fault";
    FAULT_STACK: Bool = "off", Loader, Diagnostic, SetNotZero,
        "Logs a fault stack line of unwound return addresses after each first-chance exception's fault line";
    FIND_POOL: String = "unset", Loader, Diagnostic, Value,
        "<slot bytes>,<slots> (decimal or 0x): at the first pool trap, logs where a pool of that shape may be", requires STEP_OVER;
    FIND_QWORD: List = "unset", Loader, Diagnostic, Value,
        "Comma list of hex qwords (@<hex>: the qword at that address) searched in memory at each thread dump", requires DUMP_THREADS;
    HOLD_BYTE: String = "unset", Loader, Diagnostic, Value,
        "<hex address>:<hex byte>: rewrites that title memory byte to the value every 250 ms";
    OUTPUT: Enum = "unset", Loader, Stable, Value,
        "Title output size: 1280x720, 1664x936, 1920x1080, 2560x1440 or 3840x2160; other values warn";
    PATCH_ROSETTA_LOOPS: Bool = "on", Loader, KillSwitch, UnlessZero,
        "0 stops load-time patching of clwb, clflushopt and clzero loops; signal handlers take each trap";
    PEEK: List = "unset", Loader, Diagnostic, Value,
        "Comma list of hex RVAs: at a first-chance exception, logs those qwords of the faulting image and a call chain";
    PROFILE: Int = "unset", Loader, Diagnostic, Value,
        "Seconds between logs of the 40 title-to-host calls with the longest total time; junk is off";
    RENDER_SCALE: Float = "unset", Loader, Stable, Value,
        "Render scale 0.5 to 1.0 for the title's own upscaler (2/3 without it); out of range warns, ignored";
    SKIP_TITLE_INT3: List = "unset", Loader, Deprecated, Value,
        "Comma list of hex RVAs of title int3 asserts to step over (Windows host only)";
    STACKS: List = "unset", Loader, Deprecated, Value,
        "Comma list of seconds at which every thread's unwound stack is printed (Windows host only)";
    STACKS_FILE: String = "unset", Loader, Deprecated, Value,
        "File that receives the STACKS dumps as raw addresses, taking no locks (Windows host only)", requires STACKS;
    STEP_OVER: List = "unset", Loader, Experimental, Value,
        "Comma list of workarounds; only pool: resumes past a title int3; xor r,r trap with a null result";
    TIME_STEP_MAX: Float = "unset", Loader, Experimental, Value,
        "Raises the known simulation time step to a supported value up to 0.25 seconds (Rosetta, #627)";
    TRACE_CALLBACKS: Bool = "off", Loader, Diagnostic, Set,
        "Records title code addresses passed to host calls; the thread dump lists those never called back";
    TRACE_FAILS: Enum = "unset", Loader, Diagnostic, Value,
        "Bridged method logging: 0 or unset off, 2 every call, any other value (even empty) negative-eax calls";
    TRACE_IMPORTS: Bool = "off", Loader, Diagnostic, SetNotZero,
        "Logs every call of every import bound to a host function, with its DLL and name";
    TRACE_POOL: String = "unset", Loader, Diagnostic, Value,
        "<d|p|g><hex rva>,<slots>[,<seconds>]: counts live and free slots of the title pool every 5 s by default";
    TRACE_POOL_FIELDS: String = "unset", Loader, Diagnostic, Value,
        "<d|p><hex rva>[,<seconds>]: logs the structure's first 32 words when they change, every 5 s by default";
    TRACE_SPIN: Int = "unset", Loader, Diagnostic, Value,
        "Sample interval in ms to find title threads stuck in known spin sites; 0 or junk means 1000";
    TRAP_WRITES: List = "unset", Loader, Diagnostic, Value,
        "<hex page>,<hex address>,...: keeps the page read-only and logs title writes to the listed addresses";
    UPSCALER: Enum = "unset", Loader, Stable, Value,
        "Upscaler the title picks: 6 its own, 7 FidelityFX; other values warn and are ignored";
    WATCH_MEM: Int = "unset", Loader, Diagnostic, Value,
        "Hex address; every second logs the qwords of its 4 KiB page that changed";
    WATCH_POOL: String = "unset", Loader, Diagnostic, Value,
        "<d|p|g><hex rva>[,<hex bytes>]: arms a write watch on the title pool's generation words";

    // Hle
    AUDIO_CAPTURE: String = "unset", Hle, Deprecated, Value,
        "WAV file path: a child process records what the title plays, 48 kHz stereo 16-bit (Windows host only)";
    AUDIO_CAPTURE_OF: Int = "unset", Hle, Deprecated, Value,
        "Internal: the pid the audio recorder child records; the parent process sets it (Windows host only)";
    DSTORAGE_LOG: Bool = "off", Hle, Diagnostic, Set,
        "Logs DirectStorage staging bytes and per-lane queue counts every 3 s";
    APU_ASYNC: Bool = "off", Hle, Experimental, OnlyOne,
        "1: audio decoder commands are decoded on an audio thread, as the console's hardware does, not in the title's enqueue";
    DSTORAGE_REUSE_FILE_INPUT: Bool = "off", Hle, Experimental, OnlyOne,
        "Reuse up to 64 KiB of compressed file input per DirectStorage worker (#627; expires 2026-12-15)";
    DUMP_BCPACK: String = "unset", Hle, Diagnostic, Value,
        "Directory: writes the first 400 BC1/3/4/5 BCPack chunks, packed and as decoded";
    DUMP_DSP: String = "unset", Hle, Diagnostic, Value,
        "Directory: dumps each convolution DSP stream's impulse response and leading audio blocks as f32 files";
    GUESS_DSP: Bool = "off", Hle, Experimental, Set,
        "Turns on the unverified synthetic convolution reverb tail; off leaves the title's reverb silent";
    INPUT_LATCH: Bool = "off", Hle, Experimental, Value,
        "Holds pad presses and releases between two readings into the next; empty, 0 or off (trimmed) is off";
    KEYS: List = "unset", Hle, Stable, Value,
        "Scripted input: <seconds>:<key>,... holds each key 0.2 s at that time after input starts";
    KEYS_FILE: String = "unset", Hle, Stable, Value,
        "File path: each key name appended while the title runs is held 0.2 s (live input for headless runs)";
    MOUSE: String = "unset", Hle, Experimental, Value,
        "#611, ends 14 days after merge: 1 gives the title a mouse; only also drops the stand-in pad; empty or 0 is off";
    MOUSE_LOOK: Bool = "on", Hle, Stable, Number,
        "#611: captured mouse drives the stand-in pad while the physical controller is idle";
    MOUSE_LOOK_SENSITIVITY: Float = "0.025", Hle, Stable, Value,
        "#611: positive stick deflection per mouse delta unit", requires MOUSE_LOOK;
    MUTE: Bool = "off", Hle, Stable, Number,
        "Plays no sound: the title's audio is mixed at the device clock and dropped, as with no audio device";
    READ_CACHE: String = "unset", Hle, Experimental, Value,
        "<dir>:<prefix>: keeps 64 KiB DirectStorage read blocks of files under <prefix> in <dir> across runs";
    RELAUNCHED_FROM: Int = "unset", Hle, Deprecated, Value,
        "Internal: handle of the process a relaunched run replaces; it waits up to 30 s for it (Windows host only)";
    REPORT_HDR: Bool = "off", Hle, Experimental, OnlyOne,
        "Reports HDR to the title and presents 10-bit output as PQ/BT.2020";
    STICK_DEADZONE: Float = "unset", Hle, Experimental, Value,
        "Stick dead zone share from 0 to below 0.9; empty, 0 or off disables it; other values warn";
    TRACE_DSP: Bool = "off", Hle, Diagnostic, Set,
        "Logs the first 8 floats of each convolution DSP stream's own impulse response at activation";
    TRACE_DSTORAGE_FILES: Bool = "off", Hle, Diagnostic, Set,
        "Logs per source file the DirectStorage request count and bytes, at the first and each power of two";
    TRACE_FILES: Bool = "off", Hle, Diagnostic, Set,
        "Logs each CreateFile path and access mask, and each ReadFile, on the macOS file host";
    TRACE_HANDLES: Bool = "off", Hle, Diagnostic, Set,
        "Logs handle creation, semaphores and title thread exit, and turns on handle wait/release tracking";
    TRACE_OWNERS: Bool = "off", Hle, Diagnostic, Set,
        "Keeps the owners of physical-page views and logs when two owners come to share pages";
    TRACE_RESUME: Bool = "off", Hle, Diagnostic, Set,
        "Prints rip, return address and rsp each time an exception resumes at an unwound context";
    WASAPI_WAV: String = "unset", Hle, Diagnostic, Value,
        "Path of a float WAV file that records all audio the title sends to the audio device";
    WATCH_HANDLE: Int = "unset", Hle, Diagnostic, Value,
        "Hex handle (0x optional) whose waits and releases are logged with the caller chain; 0 or junk is none", requires TRACE_HANDLES;
    WINDOW_MAX: String = "unset", Hle, Experimental, Value,
        "WIDTHxHEIGHT limit for the title's top-level window inside the work area; render targets unchanged";
    XMA_DUMP: String = "unset", Hle, Diagnostic, Value,
        "Directory where the context words and input buffer of the first 32 enabled XMA voices are saved";

    // Gpu
    ALPHA_LIGHT: Float = "unset", Gpu, Experimental, Value,
        "Scales the alpha-light volume with the ray-tracing builder off: 0 clears it, 1 leaves it alone (#627)";
    ARGS_MEMO: Bool = "off", Gpu, Experimental, SetNotZero,
        "A root view's buffer, GPU address and pool view are kept until the pool table changes, not looked up per command";
    ATOMIC_LOCKS: Enum = "auto", Gpu, Experimental, Value,
        "0 or 1 forces 64-bit image atomics under lock words; unset or other: on when the GPU lacks them";
    BAKE_SOURCES: Bool = "on", Gpu, KillSwitch, Number,
        "Before draws that index heap textures from constants, makes, shows and reads those textures; 0 turns off";
    BAKE_RESCAN_AGE: String = "off", Gpu, Experimental, Value,
        "N (1-63): the bake scan skips held segments scanned in the last N submissions; verify: scans all, counts misses";
    BAKE_HELD_ONCE: String = "off", Gpu, Experimental, Value,
        "1: the bake scan reads a held segment once and reuses what it found for 64 submissions; verify: scans all, counts misses";
    CBV_FROM_MEMORY: Bool = "off", Gpu, Experimental, OnlyOne,
        "Scalar loads of table and heap constant buffers read title memory through the page table; keyed only when on";
    ENCODE_DEDUP: Bool = "off", Gpu, Experimental, SetNotZero,
        "Metal encoders skip root-argument bytes, vertex buffers, index-type words and resource uses an encoder already holds";
    ENTRY_CACHE: String = "off", Gpu, Experimental, Value,
        "1: a buffer view's pool lookup and entry words kept per view ticket and pool generation; verify: counts misses";
    ENSURE_MEMO: String = "off", Gpu, Experimental, Value,
        "1: the bake skips an entry its last full pass left shown and unchanged, for 16 submissions; verify: counts misses";
    BARRIER_FENCE: Enum = "unset", Gpu, Experimental, Value,
        "Form of LDS+UAV group barriers: combined, lds or split; unset or empty keeps the translator's own";
    BARRIER_LEGACY_READ_ONLY: Bool = "off", Gpu, Experimental, OnlyOne,
        "Elides legacy barriers between read-only resource states on the native Metal path (#627)";
    BARRIER_OWNERSHIP: Bool = "off", Gpu, Experimental, Number,
        "Enhanced texture barriers from UNDEFINED or with DISCARD mark the texture GPU-owned, so no stale upload";
    BIAS_AS_GRADIENTS: Enum = "auto", Gpu, Deprecated, Value,
        "0 or 1 forces biased compute samples as gradient samples; unset or other: on under Wine (Windows host only)";
    BAKE_PARALLEL: Int = "unset", Gpu, Experimental, Value,
        "N: a submission with N or more heap-indexing commands is bake-scanned on the texture helpers too; unset: off";
    BUFFER_FAST: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "Fast buffer path in the host-lock pass and the Metal heap; 0 restores the old path";
    BVH_BUILDER: Bool = "off", Gpu, Experimental, Number,
        "Runs the title's ray-tracing structure builder; off, ray tests use the empty scene fallback";
    CAPTURE: String = "unset", Gpu, Deprecated, Value,
        "Folder where power-of-two and listed presented frames are saved as PNG at half size (Windows host only)";
    CAPTURE_FRAMES: List = "unset", Gpu, Deprecated, Value,
        "Comma list of frame numbers to save and trace at debug level (Windows host only)", requires CAPTURE;
    CAPTURE_WORLD: List = "unset", Gpu, Deprecated, Value,
        "Comma list of frame offsets from the first 500-draw frame, saved like CAPTURE_FRAMES (Windows host only)", requires CAPTURE;
    CLOCK_SLOW: Float = "1.0", Gpu, Diagnostic, Value,
        "Guest clock rate, for example 0.25 for quarter speed; a non-number or a value <= 0 keeps 1.0";
    CLOCK_SLOW_AFTER: Float = "0", Gpu, Diagnostic, Value,
        "Seconds of real guest time before CLOCK_SLOW scaling starts", requires CLOCK_SLOW;
    COLD_HEAP_EVICT: Bool = "off", Gpu, Experimental, OnlyOne,
        "Over the texture budget, also evicts textures heap entries still name once idle and retired on the GPU";
    CONSOLE_COMPUTE: Bool = "off", Gpu, Experimental, Number,
        "Answers the console compute pipeline method 0x218 even when CONSOLE_PIPELINES=0";
    CONSOLE_PIPELINES: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "Answers the console pipeline methods; 0 returns E_NOTIMPL so the title uses stream pipelines";
    COPIES_IN_VIDEO_MEMORY: Bool = "off", Gpu, Deprecated, SetNotZero,
        "Puts host copies of title memory in CPU-mapped video memory to measure bus reads (Windows host only)";
    COPY_MODE: Enum = "guarded", Gpu, Deprecated, Value,
        "How copies of title memory run: plain, none (skipped); any other value or unset is guarded (Windows host only)";
    COVERED_CLEAR: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "Clears heap entries of a copy a newer placed view covers; 0 keeps them";
    COVERED_ONCE_A_FRAME: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: copies other placements cover are checked for release at every submission, as before, not once a frame";
    D3D12_DEBUG: Bool = "off", Gpu, Deprecated, SetNotZero,
        "Enables the D3D12 debug layer at device creation (Windows host only)";
    D3D12_DRED: Bool = "off", Gpu, Deprecated, SetNotZero,
        "Turns on device-removed breadcrumbs and page-fault data and names objects for it (Windows host only)";
    D3D12_WARP: Bool = "off", Gpu, Deprecated, SetNotZero,
        "Creates the device on the WARP software adapter, so a wild shader access crashes here (Windows host only)";
    DEBUG_DEPTH_ALWAYS: List = "unset", Gpu, Diagnostic, Value,
        "Comma list of shader hash suffixes, `+w` also writes depth: their pipelines draw with depth test ALWAYS";
    DEBUG_FILL_INPUT: String = "unset", Gpu, Diagnostic, Value,
        "`<hash>:<slot>.<entry>:<byte>`: fills that compute shader's input texture with the byte before each dispatch";
    DEBUG_NO_DEPTH: Bool = "off", Gpu, Diagnostic, Set,
        "Disables the depth test of pipelines with guessed state";
    DEBUG_NO_DEPTH_ATTACH: Bool = "off", Gpu, Diagnostic, Set,
        "Binds render targets without their depth attachment";
    DEBUG_ONLY_INDEXED: Bool = "off", Gpu, Diagnostic, Set,
        "Drops every non-indexed draw, so targets hold only the indexed (content) draws";
    DENSE_ENTRIES: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 restores the old sparse per-entry heap state, quick buffer mirrors and Metal ownership slab";
    DESCRIPTOR_BATCH_SYNC: Enum = "off", Gpu, Experimental, Value,
        "1 batches raw descriptor writes per submission. check compares ordered sync (#537, expires 2026-12-15)";
    DEPTH_TWIN_VIEWS: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: limits writable depth twins to mip 0 and identity shader mappings (#528, expires 7 days after merge)";
    DEPTH_TWINS: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 disables colour twins of depth planes for unordered views and later colour reads";
    DESCRIPTOR_AS_DATA: Bool = "off", Gpu, Experimental, OnlyOne,
        "Scalar loads through a root descriptor read the resource's memory (#11, ported from a fork); keyed only when on";
    DSV_SUBRESOURCES: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: draws use base depth and clears reject non-base views (#528, expires 7 days after merge)";
    DUMP_ALL_SHADERS: Bool = "off", Gpu, Diagnostic, Set,
        "Writes every translated shader container to the DUMP_REFUSED folder, not only refused ones", requires DUMP_REFUSED;
    DUMP_DESC: Bool = "off", Gpu, Diagnostic, Set,
        "Dumps the first shaderless pipeline descriptions and the bytes behind their pointers to stderr";
    DUMP_DESC_DIR: String = "unset", Gpu, Diagnostic, Value,
        "Folder: writes guessed pipelines' register images and dumped description blobs as .bin files";
    DUMP_REFUSED: String = "unset", Gpu, Diagnostic, Value,
        "Folder: writes each shader container the native host cannot translate as <stage>_<hash>.bin";
    DUMP_STATE: Bool = "off", Gpu, Diagnostic, Set,
        "Also dumps the bytes behind the host pointers at the end of each stage slot", requires DUMP_DESC;
    DUMP_TARGETS: List = "unset", Gpu, Diagnostic, Value,
        "`<dir>,<seconds>[,<every>]`: writes drawn colour targets as images once (or every N s) after that time", requires TRACE_TARGETS;
    DUMP_TITLE: List = "unset", Gpu, Diagnostic, Value,
        "`<dir>,<seconds>,...`: at each time, writes the title memory behind drawn 8-bit colour targets as images", requires TRACE_TARGETS;
    DUMP_WRITERS: List = "unset", Gpu, Deprecated, Value,
        "Comma list of shader hash substrings: logs the buffers their pipelines write (Windows host only)", requires DUMP_TARGETS;
    FAULT_TRACKING: Enum = "auto", Gpu, Deprecated, Value,
        "`1` forces title write-fault tracking on, `0` off; other values: on unless under Rosetta (Windows host only)";
    FRAME_COMPILE_BUDGET_MS: Int = "100", Gpu, Experimental, Value,
        "Most ms a frame waits for new pipelines before the rest compile in the background (draws put off); 10000 as before";
    FAST_HASH: Bool = "off", Gpu, Experimental, OnlyOne,
        "1 uses multiply hashing for internal GPU cache keys (#537, expires 2026-12-16)";
    FOLLOW_CHANGED: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 re-tests every heap view over title memory, not only views over ranges the pool table changed";
    FOLLOW_POOL_VIEWS: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 stops following heap buffer views of a pool run when the title maps other pool pages under them";
    GFX_PAGE_TABLE: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 refuses described graphics pipelines whose shaders read title memory at computed addresses";
    GPU_TIMING: Bool = "off", Gpu, Deprecated, SetNotZero,
        "Runs and times each list of a submission alone and logs slow ones with their commands (Windows host only)";
    GUESS_BLEND_ONLY: Bool = "off", Gpu, Diagnostic, Set,
        "Guessed pipeline state takes only the blend from the register image; the rest stays guessed", requires GUESS_GRAPHICS;
    EXPOSURE_REALTIME: Bool = "off", Gpu, Experimental, OnlyOne,
        "Steps the auto-exposure shader by the recent present interval (#627)";
    GRAPHICS_BUDGET_MS: Int = "unset", Gpu, Experimental, Value,
        "Limits non-screen Metal graphics pipeline waits per frame after frame 300 (milliseconds, #627)";
    GUESS_GRAPHICS: Bool = "off", Gpu, Experimental, Set,
        "Builds slot 0x1c8 pipelines from their shader pieces with guessed state instead of no shaders";
    HEAP_COPIES: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: shaders read heaps where the host writes them: committed work can read later entries (expires 7 days after merge)";
    HEAP_EAGER: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: queue copies keep index-read heap entries as last mirrored, a frame old (lighting dips; expires 7 days after merge)";
    HEAP_EAGER_ENTRIES: Int = "262144", Gpu, Experimental, Value,
        "Resource-heap entries, from the start, that HEAP_EAGER keeps current: the title reads its index-read descriptors there";
    HEAP_LIVE_RANGE: String = "327680-1245184", Gpu, Experimental, Value,
        "<first>-<end>: resource-heap entries queue copies share with the heap: the title's per-frame ring (0: none; lamps dip)", requires HEAP_COPIES;
    HOLD_LIMIT: Int = "unset", Gpu, Experimental, Value,
        "Seconds a held queue head waits before its wait is broken; unset, 0 or not a number: never";
    HOLD_UNTIL_FENCE: Bool = "off", Gpu, Experimental, OnlyOne,
        "1: keep retired pool blocks until submitted GPU work finishes (#533, review by 2026-12-16)";
    IMAGE_FORMATS: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: disables the additional integer, SNORM and signed BC image formats (#528, expires 7 days after merge)";
    LIST_BINDS_LOCAL: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 records binds under the title lock again instead of in the list-local path";
    LIST_LOCAL: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 restores list recording under the title lock instead of the list-local path";
    LOAD_BEFORE_WRITE: Bool = "on", Gpu, KillSwitch, Number,
        "A GPU-writable texture made after a submission's sync takes its first upload before that submission's work";
    MAGENTA: Bool = "off", Gpu, Diagnostic, Set,
        "Fills new render targets with magenta, so a target never drawn into stays magenta";
    MESH_FIT: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 leaves an over-limit linked mesh program as linked, so it is refused as before";
    MESH_OVER_LIMIT: Bool = "off", Gpu, Diagnostic, OnlyOne,
        "1 bypasses the guard that refuses mesh outputs above 32,768 bytes before conversion";
    METAL_TEXTURE_BUDGET_MB: Int = "unset", Gpu, Experimental, Value,
        "MiB of host texture copies to keep before evicting the least recently used; unset, 0 or not a number: no limit";
    MIRROR_BATCH: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 mirrors each descriptor of a range one at a time instead of as a batch";
    MIRROR_CACHE: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 disables the bounded descriptor-content cache, so each changed slot is decoded again";
    MIRROR_CACHE_KEEP: Bool = "off", Gpu, Experimental, Number,
        "1: a pool-table change keeps the cached descriptor snapshots it cannot have touched (#537, until 2026-12-15)";
    MIRROR_CACHE_LIMIT: Int = "8192", Gpu, Experimental, Value,
        "Entries in the descriptor-content cache; unset, 0 or not a number gives 8192";
    MIRROR_DEFER: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 takes the title lock at each device descriptor creation and copy instead of deferring it";
    NAMES_SKIP_PROTECTED: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0 restores the old names-path test that counts every covered copy, heap-read or not";
    NARROW_WAVES: Enum = "auto", Gpu, Deprecated, Value,
        "`0` or `1` turns 32-lane runs of wave64 programs off or on; else on only under Wine (Windows host only)";
    NATIVE_F16: Bool = "off", Gpu, Experimental, Number,
        "1: 16-bit float multiply-adds as one native half operation (#708, expires 14 days after merge); in the shader cache key";
    NO_COMM_WAVES: Bool = "off", Gpu, KillSwitch, Number,
        "Turns off the communicating multi-wave fallback of the translator; part of the shader cache key";
    NO_CPU_WARN: Bool = "off", Gpu, Stable, SetNotEmptyNotZero,
        "Turns off the background monitor that warns when other processes compete for the CPU";
    NO_IF_CONVERT: Bool = "off", Gpu, KillSwitch, Number,
        "Turns off the translator's acyclic if-conversion fallback; part of the shader cache key";
    NO_SHADER_CACHE: Bool = "off", Gpu, KillSwitch, SetNotEmptyNotZero,
        "Turns off the on-disk cache of native shader translations and Metal libraries";
    NO_SHADER_PREWARM: Bool = "off", Gpu, KillSwitch, SetNotEmptyNotZero,
        "Turns off translating registered shaders ahead of use on the prewarm threads";
    NO_SYNC_LOOPS: Bool = "off", Gpu, KillSwitch, Number,
        "Turns off the translator's synchronized-loop fallback; part of the shader cache key";
    ORDERED_UPLOADS: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: texture uploads are CPU writes made at once, while work committed before may still sample them (undefined in Metal)";
    PACKET_PREP: Enum = "off", Gpu, Experimental, Value,
        "1 prepares recorded list payloads off the title lock; check compares to ordered preparation (#609, expires 2026-12-15)";
    PAIRED_WAVES: Bool = "on", Gpu, KillSwitch, Value,
        "0 (spaces trimmed) turns off the paired lockstep retry for compute groups of several waves";
    PASS_TIMING_BY_PROGRAM: Bool = "off", Gpu, Diagnostic, Set,
        "Ends a compute pass where the program changes, so pass timing ranks programs, not passes";
    PIPELINE_LOG: String = "unset", Gpu, Deprecated, Value,
        "File path: logs each pipeline key created, used or built, to compare with the pre-build (Windows host only)";
    PLACED_AGAIN: Bool = "off", Gpu, Experimental, OnlyOne,
        "Reads a placed texture description again at the next submission when its memory differs from the host copy";
    PLACED_NAMED: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: placed views are made only when the title makes or copies their record (views whose memory came later stay blank)";
    PLACED_SHARE: Bool = "off", Gpu, Experimental, Number,
        "A placed view over GPU-written texture memory shows that texture when one host texture can show both";
    PLAIN_READS: Bool = "off", Gpu, Experimental, Number,
        "Read small ranges through the pool's own mapping when possible (#704, review by 2026-12-15)";
    PRESENT_COMPOSITE: Bool = "off", Gpu, Deprecated, Number,
        "Composites the overlay plane over the picture in a compute pass at present (Windows host only)";
    PRESENT_DELAY_MS: Int = "unset", Gpu, Diagnostic, Value,
        "Milliseconds to sleep at every present, to tell frame-driven from time-driven triggers; non-number means 0";
    PRESENT_PLANE: Int = "unset", Gpu, Diagnostic, Value,
        "Index (from 0) of the only display plane to show, which disables plane compositing";
    PREWARM_WORKERS: Int = "auto", Gpu, Experimental, Value,
        "Number of shader prewarm threads; 0 or non-number uses performance cores minus 2, at least 2";
    PROBES_ASYNC: Bool = "off", Gpu, Experimental, OnlyOne,
        "Runs the off-lock texture probe reads on a worker thread so the submitting thread does not wait", requires SYNC_PROBES_OFFLOCK;
    PROBE_ONCE_A_FRAME: Bool = "on", Gpu, KillSwitch, Number,
        "Texture probes run in the first submission of each frame only; later ones sync known-dirty textures (Halfwave fork)";
    PROBE_PER_FRAME: Bool = "off", Gpu, Experimental, Number,
        "Hot and blank texture probes share one time budget per presented frame instead of per submission";
    RECORD_LOADS: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: reads descriptor table records through kernel calls again instead of plain loads";
    RECT_STAGE_IN: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: refuses rectangle-list pipelines whose vertex shader takes stage-in attributes, as before";
    REMIRROR: Bool = "on", Gpu, KillSwitch, Number,
        "0: a texture made again is no longer shown again by every heap entry that showed it";
    RTV_VIEWS: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: disables layered and same-family color attachment views (#528, expires 7 days after merge)";
    SAMPLER_REDUCTION: Bool = "off", Gpu, Experimental, OnlyOne,
        "1: Apple10+ min/max reduction for fully linear dynamic samplers (#528, expires 14 days after merge)";
    RECORD_ROOT_ARGS: Enum = "off", Gpu, Experimental, Value,
        "1 replays recorded fixed shader arguments. check compares with submit-time packing (#536, review by 2026-12-15)";
    SAMPLE_MASK: Bool = "off", Gpu, Experimental, Number,
        "Applies the console's quad sample mask to Metal fragment shaders (audit tracker #528; review by 2026-12-15)";
    SHADER_PARTICLE_LOCAL_WAVES: Bool = "off", Gpu, Experimental, Number,
        "Uses each Metal SIMD group to reduce its own lights for the particle light atlas (#12; review by 2026-12-15)";
    SHADER_SHADOW_OCCLUSION: Bool = "off", Gpu, Experimental, Number,
        "Uses a synthetic occluder for shadow rays when the BVH builder is off (#54; review by 2026-12-15)";
    RENDER_COMPILE_OFFLOCK: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: a cold vertex/pixel pipeline's shader translation and Metal compile wait run under the title lock again";
    SCAN_TARGETS: Bool = "off", Gpu, Experimental, SetNotEmptyNotZero,
        "The texture scanner also reads render targets, as it did before";
    SIDE_VIEW_BITS: Enum = "off", Gpu, Experimental, Value,
        "1: forget_views skips its six side-map lookups for entries whose side-view bit is clear; verify counts misses";
    SKIP_DRAWS: List = "unset", Gpu, Diagnostic, Value,
        "Comma list of 16-digit shader hashes; drops every draw whose pipeline uses one; other entries are ignored";
    SKIP_DRAWS_ALTERNATE: Bool = "off", Gpu, Diagnostic, Set,
        "Drops the SKIP_DRAWS draws only in frames after an even number of presents", requires SKIP_DRAWS;
    SKIP_PIPELINES: List = "unset", Gpu, Diagnostic, Value,
        "Comma list of 16-digit shader hashes; drops every draw and dispatch of a pipeline that uses one";
    SPAN_PRUNE: Bool = "off", Gpu, Experimental, OnlyOne,
        "1: retires idle unreferenced span buffers beyond 64 (#8, expires 2026-12-16)";
    SUBMIT_TIMING: Bool = "off", Gpu, Diagnostic, Set,
        "Logs each submission's CPU time, split into prep and encode+commit";
    SYNC_PROBES_OFFLOCK: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: texture probe reads run under the title lock again instead of off the lock";
    SYNC_THREADS: Int = "6", Gpu, Experimental, Value,
        "Threads a submission's textures are read and its bake scan runs on, the submitting one included (2-12)";
    TABLE_CLEAN_RANGES: Bool = "off", Gpu, Experimental, OnlyOne,
        "1: entries found clean are kept as ranges, so a table overlapping others reads only the rest (contact's tree)";
    TABLE_TEXTURE_INDICES: Bool = "on", Gpu, KillSwitch, Number,
        "Before draws, prepare texture indices proven to come from raw table SRVs at a draw-constant offset", requires BAKE_SOURCES;
    TABLE_TEXTURE_INDICES_FROM_VIEWS: Bool = "off", Gpu, Experimental, Number,
        "1 also prepares texture indices at raw table SRV offsets read from another raw table view (#230, expires 2026-12-16)", requires TABLE_TEXTURE_INDICES;
    TABLE_CLEAN: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: disables the check that skips re-reading descriptor tables found clean within one submission";
    TEXTURE_BACK: Enum = "unset", Gpu, Experimental, Value,
        "Copies GPU-written UAV textures back to title memory: 1 or water: four water map shapes; all: every one";
    TEXTURE_BACK_WATER_ALIGNED: Bool = "off", Gpu, Experimental, Number,
        "64 KiB alignment for water height copy-back in render XOR layout (foxhound, #22, expires 2026-12-16)";
    TEXTURE_CHECKS_BY_RANGE: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: trimmed copies and aliases are all checked again at every pool change, not only those over the changed ranges";
    TEXTURE_DROP_TOP_MIP: Enum = "unset", Gpu, Experimental, Value,
        "Host drops top mips of large sampled textures: 1 drops level 0 (side >= 1024), 2 also level 1 (>= 4096)";
    TEXTURE_HELPERS: Bool = "off", Gpu, Experimental, Number,
        "Reuse texture read workers for upload batches and large probe rounds (#705, review by 2026-12-15)";
    TEXTURE_KEEP_PLACED_SRV: Bool = "off", Gpu, Experimental, OnlyOne,
        "Keeps a compatible placed texture SRV until its evicted replacement is ready (#627)";
    TEXTURE_SAMPLED_LEVELS: Bool = "off", Gpu, Experimental, OnlyOne,
        "Copies keep only levels views may sample, dropping unmapped or unsampled ones; title levels in shaders (expires 12-19)";
    TEXTURE_SCAN_MBPS: Int = "300", Gpu, Experimental, Value,
        "MiB per second the texture scanner may read; empty means 300; 0 or a non-number means no limit";
    TEXTURE_TRIMMED_LOD: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: keeps the original LOD clamp after trimming mips from a sampled texture (#528, expires 7 days after merge)";
    TEXTURE_WRITE_WATCH: String = "off", Gpu, Experimental, Value,
        "1 tracks completed writes and uploads dirty rows. check reports event and probe overlap (#128, expires 2026-12-15)";
    TIMER_COALESCE_PUMP: Bool = "off", Gpu, Experimental, OnlyOne,
        "Coalesces empty pumps and defers one periodic refresh to a submit (#23, expires 14 days after merge)";
    TIMER_COMPLETION_WAKE: Bool = "off", Gpu, Experimental, OnlyOne,
        "Wakes the host progress thread on Metal completion and polls less often for fences alone (#627)";
    TIMER_IDLE: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: the 1 ms host timer refreshes on every tick even when nothing is pending";
    TIMER_NONBLOCK: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: the 1 ms timer tick blocks on the title lock again instead of leaving the refresh to the lock holder";
    TRACE_BIND: Bool = "off", Gpu, Diagnostic, Set,
        "Logs pipeline binds: each pipeline's first bind, bind counts, and console pipeline state at its draw";
    TRACE_BVH_COPIES: Bool = "off", Gpu, Diagnostic, Number,
        "Logs each ray-tracing structure copy and reported size of the BVH builder, and copies that overlap a structure", requires BVH_BUILDER;
    TRACE_CONTENT: String = "unset", Gpu, Diagnostic, Value,
        "<dir>[,<seconds>[,<format>]]: dumps content draws' tables and textures, from that second, one format only";
    TRACE_DESCRIPTORS: Enum = "unset", Gpu, Diagnostic, Value,
        "Logs the descriptor table entries the host mirrors again; sites also logs the title's store sites";
    TRACE_DISPATCH_FLAGS: Bool = "off", Gpu, Diagnostic, Set,
        "Logs the first dispatch with each flags value and its unknown bits, and the first type-105 indirect one";
    TRACE_FLOW: List = "unset", Gpu, Diagnostic, Value,
        "<seconds>[,<frames>]: after that many seconds, captures the draw flow for that many presents (2)";
    TRACE_FLOW_DRAWS: Bool = "off", Gpu, Diagnostic, Set,
        "Adds a \"flow: draw\" line for every draw into HDR targets during the flow capture", requires TRACE_FLOW;
    TRACE_FLOW_DUMP: List = "unset", Gpu, Diagnostic, Value,
        "Comma list of shader hash suffixes; logs the words of the small buffers those shaders name", requires TRACE_FLOW;
    TRACE_FLOW_IMAGES: String = "unset", Gpu, Diagnostic, Value,
        "Existing folder: writes slice 0 of each texture the late flow statistics read, as a PPM image", requires TRACE_FLOW;
    TRACE_FLOW_SNAP: List = "unset", Gpu, Diagnostic, Value,
        "Comma list of shader hash suffixes; GPU-copies targets after chosen draws and UAVs around dispatches", requires TRACE_FLOW;
    TRACE_FLOW_SNAP_AT: List = "1,30,60,90,120", Gpu, Diagnostic, Value,
        "Comma list of draw numbers to snapshot (at most 16, above 0); empty or invalid uses 1,30,60,90,120", requires TRACE_FLOW_SNAP;
    TRACE_FLOW_TEXTURES: List = "unset", Gpu, Diagnostic, Value,
        "Comma list of compute shader hash suffixes; adds the textures they name to the late flow texture lines", requires TRACE_FLOW;
    TRACE_FLOW_WHEN: String = "unset", Gpu, Diagnostic, Value,
        "File path: the flow capture also waits until that file exists, then removes it", requires TRACE_FLOW;
    TRACE_FORMATS: Bool = "off", Gpu, Diagnostic, SetNotZero,
        "Logs each DXGI format the title uses that the native host does not map, once, with use counts";
    TRACE_FREED: Bool = "off", Gpu, Diagnostic, SetNotZero,
        "Logs host and GPU uses of title memory that the title's allocator has freed";
    TRACE_HEAP_DRAWS: List = "unset", Gpu, Diagnostic, Value,
        "Comma list of shader hashes, plus all, +all or 1 for a 15-frame scan summary; logs bindless heap state";
    TRACE_HEAP_SET: Int = "unset", Gpu, Diagnostic, Value,
        "Frames: every 64 frames reports heap residency, including entries no bound table named for that long";
    TRACE_HOLD: Bool = "off", Gpu, Diagnostic, Set,
        "Logs each queue head when it is first found held and when it goes on";
    TRACE_IC: Int = "unset", Gpu, Diagnostic, Value,
        "Traces the irradiance cache verify pass one frame in N; empty or 0 is off; a non-number means 16";
    TRACE_KIT: Bool = "off", Gpu, Diagnostic, Set,
        "Logs each console kit feature the title uses that the host does not handle";
    TRACE_MEMORY: Int = "unset", Gpu, Diagnostic, Value,
        "Seconds between memory-by-kind log lines; 0 or a non-number means 10";
    TRACE_MESH_COUNTS: Bool = "off", Gpu, Diagnostic, Set,
        "Logs mesh dispatch group counts and count-buffer values read from title memory, with a tally";
    TRACE_MISSING: Int = "unset", Gpu, Diagnostic, Value,
        "Logs the first calls of unimplemented object methods; value: bytes shown behind argument 3 (0x40)";
    TRACE_MISSING_CALLS: Int = "12", Gpu, Diagnostic, Value,
        "Calls logged per unimplemented method slot; a non-number means 12", requires TRACE_MISSING;
    TRACE_PASSES: List = "unset", Gpu, Diagnostic, Value,
        "<dir>,<skip>,<presents>: after skip world presents (100), traces N presents' passes (4) into dir (.)";
    TRACE_PASSES_DUMP_EACH: Bool = "off", Gpu, Diagnostic, Set,
        "Dumps the pass trace's named textures at every present of the window, not only at its last", requires TRACE_PASSES;
    TRACE_PASSES_EVERY: Int = "unset", Gpu, Diagnostic, Value,
        "Seconds between pass-trace windows, the first after <skip>; a non-number means no timer", requires TRACE_PASSES;
    TRACE_PASSES_KEY: Bool = "off", Gpu, Diagnostic, Number,
        "F9 in the game window opens the pass trace window; trace entries mark stale GPU mirrors", requires TRACE_PASSES;
    TRACE_PASSES_WHEN: String = "unset", Gpu, Diagnostic, Value,
        "Trigger file path: a pass-trace window opens when the file exists; each window deletes it", requires TRACE_PASSES;
    TRACE_PIPELINE_SKIPS: List = "unset", Gpu, Diagnostic, Value,
        "<first present>,<count>: logs pipeline skips per present in that window; bad values warn and stay off";
    TRACE_PIPES: Bool = "off", Gpu, Diagnostic, Set,
        "Logs each guessed render pipeline's depth, stencil and blend state, rect_strip and page_table";
    TRACE_PRESENT: Int = "unset", Gpu, Diagnostic, Value,
        "Logs draws into presented textures: the first, then every <n>th (0 acts as 1), at most 12";
    TRACE_RECORDS: List = "unset", Gpu, Diagnostic, Value,
        "Logs indirect dispatch records as the GPU reads them: 1 for every compute program, or a list of hashes";
    TRACE_RECORD_WRITERS: List = "unset", Gpu, Diagnostic, Value,
        "Logs zero mesh records and their candidate writers; a value of 16+ chars names compute hashes instead";
    TRACE_RECTS: Bool = "off", Gpu, Diagnostic, Set,
        "Logs the first 3 rect-list draws per pipeline with vertices, and the first 16 dropped indexed rect lists";
    TRACE_ROOT_MEMORY: List = "unset", Gpu, Diagnostic, Value,
        "16-hex shader hashes: logs root memory and arguments of the first 400 matching draws and direct dispatches (#745)";
    TRACE_ROOT_SIGNATURES: Bool = "off", Gpu, Diagnostic, SetNotEmptyNotZero,
        "Logs each distinct root signature the title creates, once, with every parameter and table range";
    TRACE_ROOT_SPAN: Int = "unset", Gpu, Diagnostic, Value,
        "Bytes: logs root views whose title range stops being linear in its pool within that span (default 1 MiB)";
    TRACE_SHADERS: List = "unset", Gpu, Deprecated, Value,
        "Comma list of shader hashes whose commands are always traced (Windows host only)";
    TRACE_SHADER_CACHE: Bool = "off", Gpu, Diagnostic, SetNotEmptyNotZero,
        "Adds a shader and Metal library cache hit and miss line to each 64-frame log";
    TRACE_SILENT: Bool = "off", Gpu, Diagnostic, Number,
        "Counts the places the host gives the GPU zeros instead of what the title asked, logged every 2 s";
    TRACE_STALE: Int = "unset", Gpu, Diagnostic, Value,
        "Every <seconds> (5 if not a positive number) checks that heap entries match title memory";
    TRACE_STREAM: Bool = "off", Gpu, Diagnostic, Set,
        "Logs each distinct pipeline state stream subobject sequence, with the first full stream";
    TRACE_TARGETS: Bool = "off", Gpu, Diagnostic, Set,
        "Logs per present the textures drawn, cleared and presented, dropped work, and first draws' root data";
    TRACE_TEXTURE_SYNC: Bool = "off", Gpu, Diagnostic, Set,
        "Logs texture sync cost (probes, uploads, hot textures) once a second, and address takeovers";
    TRACE_TITLE_LOCK: Bool = "off", Gpu, Diagnostic, Set,
        "Logs once a second how long the title lock was held and waited for, by call site";
    TRACE_TWIN: Bool = "off", Gpu, Diagnostic, Set,
        "Logs each twin copy and the kind of command it precedes";
    TRACE_UNMAPPED_LEVELS: Bool = "off", Gpu, Diagnostic, Set,
        "Every 64 submissions logs the bytes of texture mip levels whose title pages are all unmapped";
    TRACE_WARM_FAILS: Bool = "off", Gpu, Diagnostic, Number,
        "Logs the name and Metal error of each compute pipeline that fails in the warm-up before the title";
    TRACE_WATCH: Bool = "off", Gpu, Diagnostic, Set,
        "Logs watch-dirty uploads of 853x480 format-26 textures and a periodic upload count summary";
    TRACE_WRITES: Bool = "off", Gpu, Diagnostic, Set,
        "Warns on every list value write, memory-value wait and ExecuteCommandLists submission";
    TRACE_XMEM_PROTECT: Bool = "off", Gpu, Diagnostic, SetNotEmptyNotZero,
        "Logs XMemVirtualAlloc protections and, every 10 s, range counts by protection";
    UAV_CLEAR_REGIONS: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: restore whole-level slice-zero UAV clears for render targets only (#528, expires 7 days after merge)";
    UAV_VIEWS_GPU_WRITTEN: Bool = "on", Gpu, KillSwitch, UnlessZero,
        "0: a texture shown for unordered access is refilled from title memory on change, over what heap-indexing shaders wrote";
    UAV_DECLARED_ONLY: Bool = "off", Gpu, Experimental, Number,
        "A dispatch marks GPU-written only the table entries its shader declares, not at least 16";
    UNORDERED_NOW_KB: Int = "unset", Gpu, Experimental, Value,
        "Max KiB of UAV-only textures realized from view-heap records at heap creation; 1024: 1 MiB (#230, expires 2026-12-16)";
    VOLUME_UAV_RANGE: Bool = "off", Gpu, Experimental, OnlyOne,
        "1: bounds Texture3D UAV access to the descriptor W range (#528, expires 14 days after merge)";
    WRITTEN_BEFORE_SYNC: Bool = "off", Gpu, Experimental, Number,
        "Textures earlier dispatches wrote stop taking title memory before the next sync, not after it";

    // Metal
    AB_SCHEDULE: String = "unset", Metal, Diagnostic, Value,
        "Alternates live performance switches at presents and traces each phase: SWITCH=0;60s or @file";
    COMPUTE_BATCH_GATES: Bool = "on", Metal, KillSwitch, UnlessZero,
        "0 gates indirect compute dispatches one by one instead of one batched gate dispatch per wave";
    COMPUTE_BUFFER_BARRIERS: Bool = "off", Metal, Experimental, OnlyOne,
        "Adds a compute wave boundary where known buffer ranges overlap and either dispatch writes", requires CONCURRENT_COMPUTE;
    CONCURRENT_COMPUTE: Bool = "on", Metal, KillSwitch, UnlessZero,
        "0 opens Metal compute encoders as serial instead of concurrent";
    COUNT_GREEN: Bool = "off", Metal, Diagnostic, Set,
        "Probes nine pixels per presented frame, counts blank-movie green frames, logs present pacing each second";
    DEBUG_MESH_DEPTH_ONLY: Bool = "off", Metal, Diagnostic, Set,
        "Refuses mesh pipelines that have a pixel stage, so only depth-only mesh passes draw";
    DUMP_MESH_PAIRS: String = "unset", Metal, Diagnostic, Value,
        "Directory for converted libraries and descriptors of mesh pipelines with a pixel stage, by outcome";
    FENCE_ON_BARRIER: Bool = "off", Metal, Experimental, OnlyOne,
        "Chains passes with two-wave fence lists so compute and render passes with no barrier between them overlap";
    METAL_REQUEST_RESIDENCY: Bool = "off", Metal, Experimental, Number,
        "Each heap's residency set calls requestResidency after each commit instead of being made resident again";
    METAL_RESIDENCY_SETS: Enum = "auto", Metal, Experimental, Value,
        "0 per encoder; heap: heap sets; other: +pool sets. Unset: heap 32 GiB+, pool 48 GiB+ (#530, review by 2026-12-15)";
    MSC_DYLIB: String = "/usr/local/lib/libmetalirconverter.dylib", Metal, Stable, Value,
        "Path to the Metal Shader Converter library; unset or empty uses the installed default";
    MSC_TARGET: Enum = "off", Metal, Experimental, Value,
        "1: shader converter targets this macOS and GPU family. check compares each conversion (#745, expires 2026-12-15)";
    MSC_UNALIGNED_TYPED: Bool = "on", Metal, KillSwitch, UnlessZero,
        "0 converts typed-buffer modules without the unaligned-typed-buffer converter option (pre-27-November path)";
    NO_PIPELINE_ARCHIVE: Bool = "off", Metal, KillSwitch, Number,
        "Turns off the on-disk Metal binary pipeline archive; the plain library cache still works";
    PASSES_PER_BUFFER: Int = "0", Metal, Experimental, Value,
        "Most passes of a submission per command buffer; 0 puts the whole submission in one; bad values give 0";
    PASS_TIMING: Bool = "off", Metal, Diagnostic, SetNotEmptyNotZero,
        "Samples GPU timestamps per pass and logs the slowest passes and programs about every 10 seconds";
    PIPELINE_ARCHIVE_READ_ONLY: Bool = "off", Metal, Diagnostic, OnlyOne,
        "1: pipeline archives are read but nothing is added or deleted (diagnostic runs that change shaders; on with read marks)";
    REQUIRE_GPU: Bool = "off", Metal, Diagnostic, SetNotEmptyNotZero,
        "Tests only: a GPU or Metal test that would skip (no Metal device or converter) fails instead";
    ENCODE_THREAD: String = "unset", Metal, Experimental, Value,
        "1: Metal calls recorded on the host thread, made and committed on an encoder thread; inline: made at commit; unset: off";
    TEXBUF_WINDOW: Bool = "off", Metal, Experimental, Number,
        "Read-only typed views of a 256-element window share a texture (#23; expires 14 days after merge, bench verdict in #23)";
    TRACE_ARCHIVE: Bool = "off", Metal, Diagnostic, Number,
        "Logs one line per pipeline archive writer round with what was added and what is left";
    TRACE_COMMITS: Bool = "off", Metal, Diagnostic, Number,
        "Logs each command buffer when committed (encoders, pipelines, counts) and when it completes";
    TRACE_FRAME_TIME: Bool = "off", Metal, Diagnostic, Number,
        "Accounts native host wall time per scope and logs a frame time breakdown; 2 also splits GPU idle time by cause";
    TRACE_GATE: Bool = "off", Metal, Diagnostic, Number,
        "Records the largest dispatch record each gate let run or stopped and logs it once a second";
    TRACE_GPU_FAILS: Enum = "unset", Metal, Diagnostic, Value,
        "Any value labels command buffers and reports GPU failures; names keeps labels without encoder execution status";
    TRACE_INDIRECT_GPU: List = "unset", Metal, Diagnostic, Value,
        "Logs indirect dispatch group counts as the GPU left them; comma/space list of 8-16 hex hashes, 1 means all";
    TRACE_RESIDENCY: Bool = "off", Metal, Diagnostic, Number,
        "Times residency-set calls and commits; logs calls over 50 ms and a summary once a second";

    // Shader
    DEBUG_MISSING: Bool = "off", Shader, Diagnostic, Set,
        "Prints each instruction that reads a missing value while translating";
    DEBUG_PS: Enum = "unset", Shader, Diagnostic, Value,
        "Pixel float exports write a debug colour: white, id (program hash colour), alpha, or in<N> (raw input N)";
    DEBUG_PS_RED: Bool = "off", Shader, Diagnostic, Set,
        "Every translated pixel shader writes red";
    DEBUG_VS_PARAM: List = "unset", Shader, Diagnostic, Value,
        "Vertex shaders write 1.0 to every channel of the listed parameter rows; comma list of row numbers";
    DEBUG_VS_POS: Bool = "off", Shader, Diagnostic, Set,
        "Vertex positions come from the raw vertex xy scaled by 1/32768";
    DEBUG_VS_TRI: Bool = "off", Shader, Diagnostic, Set,
        "Every vertex shader draws a full-target triangle from the vertex id";
    DXIL: String = "unset", Shader, Deprecated, Value,
        "Path to dxil.dll for the DXIL validator; default is the newest Windows Kits copy (Windows host only)";
    EXPORT_INTERLEAVED: Bool = "off", Shader, Diagnostic, Set,
        "Emits each pixel export store right after its value (the old order) to compare pictures";
    GUESS_VERTEX_CONSTANT_TAIL: Bool = "on", Shader, KillSwitch, Number,
        "Extends a guessed vertex shader's trailing root constants through consecutive scalar inputs";
    LDS_BOUNDS: Bool = "off", Shader, Experimental, Number,
        "Bounds-checks shader LDS accesses (audit tracker #528; review by 2026-12-15)";
    LDS_FIRST_INIT: Bool = "off", Shader, Experimental, Number,
        "Lets thread zero initialize LDS even when EXEC masks it out (ported from foxhound, #22, expires 2026-12-16)";
    SHADER_WIDE_LOOP_EXITS: Bool = "off", Shader, Experimental, Number,
        "Retries split-wave compute loops with host-wave-uniform exits (ported from foxhound, #22, expires 2026-12-16)";
    SHADER_WATER_TILE_LIGHTING: Bool = "off", Shader, Experimental, Number,
        "Rewrites water tile allocation and lighting writers on wave32 hosts (ported from foxhound, #22, expires 2026-12-16)";
    NO_CONSOLE_FLOW: Bool = "off", Shader, KillSwitch, Number,
        "Uses the upstream lowering alone, never the console-flow lowering; part of the shader cache key";
    NO_ORDERED_ATOMICS: Bool = "off", Shader, KillSwitch, Number,
        "Pixel 64-bit image atomics at the own texel use the lock path instead of rasterizer-ordered views";
    PROVE_DESCRIPTOR_RELAYS: Bool = "on", Shader, KillSwitch, Number,
        "Carries a lockstep branch's mask proof through single-entry jumps when a descriptor dword has no host value";
    PROVE_MESH_SPILL_COPIES: Bool = "on", Shader, KillSwitch, Number,
        "Retries an unmade Wave64 mesh mask join after proving its spill arms copied one scalar dword (#11, remove 2026-12-08)";
    SHADER_LOOP_LIMIT: Int = "16384", Shader, Diagnostic, Value,
        "Iterations per entry before a translated loop stops and kills the lane; decimal or 0x hex; 0 or bad = 16384";
    SHADER_OPT: Int = "0", Shader, Experimental, Value,
        "Bit 64 groups raw loads, 128 folds exact quad swaps, 512 honors declared early depth (#627, review by 2026-12-15)";
    SHADER_READ_MARKS: Bool = "off", Shader, Experimental, OnlyOne,
        "Texture reads at heap indices mark the index: the host knows which copies shaders read (COLD_HEAP_EVICT); cache key";
    STALE_JOINS: Bool = "off", Shader, Experimental, Number,
        "Treats a join of an unknown descriptor dword with data or a mask as two variables sharing a register";
    TRACE_CONSOLE_FLOW: Bool = "off", Shader, Diagnostic, Set,
        "Prints one stderr line per program lowered with console flow and why, plus flow details";
    WARP: Bool = "off", Shader, Deprecated, Number,
        "Uses the D3D12 WARP software adapter instead of hardware (Windows host only)";

    // Diag
    BCPACK_CASES: String = "unset", Diag, Diagnostic, Value,
        "Test input: folder of packed BCn chunks with reference outputs for the ignored bcpack reference test";
    BCPACK_TABLES: String = "unset", Diag, Diagnostic, Value,
        "Test input: the format table file for the ignored bcpack reference test";
    CODE: String = "unset", Diag, Diagnostic, Value,
        "Tool input: path of a dumped code piece for the guess example";
    CONSOLE_DXC: String = "unset", Diag, Diagnostic, Value,
        "Test input: path to the console dxc; differential translation tests skip without it";
    CONTAINER: String = "unset", Diag, Diagnostic, Value,
        "Tool input: path of a shader container for the disasm and guess examples";
    DIFF_ONLY: String = "unset", Diag, Diagnostic, Value,
        "Test input: name of the one differential test case to run; unset runs all";
    DUMP_DXIL: String = "unset", Diag, Diagnostic, Value,
        "Test input: folder where wave32 tests write their DXIL containers for the Metal converter";
    DXC_DYLIB: String = "unset", Diag, Diagnostic, Value,
        "Tool input: path to libdxcompiler.dylib for the Metal demo and the --dxc tool; panics if unset";
    EXIT_CHILD: Bool = "off", Diag, Diagnostic, Set,
        "Test input: marks the child process of the thread-exit test, which then ends the other threads";
    HLE_PROBE: String = "unset", Diag, Diagnostic, Value,
        "Test input: path of a prebuilt hle_probe.dll fixture, used instead of building it with cargo";
    HOST_LOCK_CHILD: Bool = "off", Diag, Diagnostic, Set,
        "Test input: marks the child process of the loader-lock thread-attach test";
    IMPORTS: String = "unset", Diag, Diagnostic, Value,
        "Test input: path of a --list-imports dry run; checks that every served import has a signature";
    META: String = "unset", Diag, Diagnostic, Value,
        "Tool input: path of a dumped metadata piece for the guess example";
    PC_DXC: String = "unset", Diag, Diagnostic, Value,
        "Test input: path to the PC dxc.exe; default is dxc.exe next to dxil.dll";
    PIECE: String = "unset", Diag, Diagnostic, Value,
        "Tool input: path of a dumped code piece for the disasm example";
    PS: String = "unset", Diag, Diagnostic, Value,
        "Tool input: path of a pixel shader container for the pair example";
    REAL_VCRT: String = "unset", Diag, Diagnostic, Value,
        "Test input: path to the title's vcruntime140.dll for the real C++ exception test; skipped if unset";
    RECT: Bool = "off", Diag, Diagnostic, Set,
        "Tool input: the guess example translates with rectangle lists on";
    REF_PS: String = "unset", Diag, Diagnostic, Value,
        "Test input: path of a reference pixel shader DXIL that replaces the test's own";
    REF_VS: String = "unset", Diag, Diagnostic, Value,
        "Test input: path of a reference vertex shader DXIL; default is a stub vertex shader";
    SAVE_CHILD: String = "unset", Diag, Diagnostic, Value,
        "Test input: save root folder for the save crash-test child process";
    SAVE_OP: Enum = "unset", Diag, Diagnostic, Value,
        "Test input: crash-test child operation; update runs an update, any other value a delete";
    SAVE_STOP: Int = "unset", Diag, Diagnostic, Value,
        "Test input: step number at which the save crash-test child stops for good";
    SEMANTICS_REPORT: String = "unset", Diag, Diagnostic, Value,
        "Test input: file path where the semantics test writes its report";
    SHADER: String = "unset", Diag, Diagnostic, Value,
        "Tool input: path of a dumped shader whose first DXIL-part program the disasm example decodes";
    STAGE: Enum = "vs", Diag, Diagnostic, Value,
        "Tool input: stage for the guess example; ps = pixel, anything else = vertex";
    TEST_CLOCK_RATE: Float = "unset", Diag, Diagnostic, Value,
        "Test input: marks the clock test's child process and gives the clock rate it must see";
    TEST_CRASH_LOG: String = "unset", Diag, Diagnostic, Value,
        "Test input: crash log path for the child run of the first-chance breakpoint test";
    TITLE_MESH_PAIRS: String = "unset", Diag, Diagnostic, Value,
        "Test input: file of mesh and pixel shader hash pairs to link-check; unset checks four built-in pairs", requires TITLE_SHADERS;
    TITLE_SHADERS: String = "unset", Diag, Diagnostic, Value,
        "Test input: folder of the title's shader containers (<stage>_<hash>.bin); unset skips the mesh link tests";
    TRAP_LOG: String = "unset", Diag, Diagnostic, Value,
        "Test input: crash log path for the child run of the trapped-import test";
    UCRT_IMPORTS: String = "unset", Diag, Diagnostic, Value,
        "Test input: path to a dry-run import list; the test checks that every ucrt import in it is served";
    VS: String = "unset", Diag, Diagnostic, Value,
        "Tool input: path of a vertex shader container for the pair example";
    WAVE32: Bool = "off", Diag, Diagnostic, Set,
        "Tool input: the disasm example decodes the code piece as wave32";
    WRITE_DXIL: String = "unset", Diag, Diagnostic, Value,
        "Tool input: path where the baremetal-metal --demo binary writes the compiled DXIL test fixture";
    XMA_REFERENCE: String = "unset", Diag, Diagnostic, Value,
        "Test input: folder of mono/stereo XMA data with reference PCM decodes for the ignored decoder test";
    XMA_STREAMS: String = "unset", Diag, Diagnostic, Value,
        "Test input: folder of saved *.xma streams with *.ctx words for the ignored stream-walk test";
}
