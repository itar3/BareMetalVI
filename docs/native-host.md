# Native macOS host

These frozen notes are organized by topic. The links in this index preserve the original section addresses. Files of the old Windows host are at the tag `last-windows-host`.

This is the design and status of the host that runs baremetal on macOS with no Wine: a macOS process that maps the title's x86-64 PE image itself, binds its imports to `baremetal-hle`, and runs it. Today the title's code runs as x86-64 under Rosetta in an x86-64 macOS process. The ARM64 static recompiler plugs into the same host interfaces from an arm64 process, and the Metal backend runs behind `baremetal-gpu`.

See [switch documentation](switches/) for individual switch entries.

- [Native host platform and loader](native-host-platform.md)
- [Native GPU host and submission](native-host-gpu.md)
- [Native shader translation](native-host-shaders.md)
- [Native textures and descriptors](native-host-textures.md)
- [Native rendering and lighting](native-host-rendering.md)
- [Native host diagnostics and performance](native-host-diagnostics.md)

<a name="macos-setup-and-launcher-paths"></a>

[macOS setup and launcher paths](native-host-platform.md#macos-setup-and-launcher-paths)

<a name="status"></a>

[Status](native-host-platform.md#status)

<a name="function-pointers-we-hand-to-title-code-and-title-pointers-we-call"></a>

[Function pointers we hand to title code, and title pointers we call](native-host-platform.md#function-pointers-we-hand-to-title-code-and-title-pointers-we-call)

<a name="which-win32-apis-the-loader-and-hle-depend-on"></a>

[Which Win32 APIs the loader and HLE depend on](native-host-platform.md#which-win32-apis-the-loader-and-hle-depend-on)

<a name="memory"></a>

[Memory](native-host-platform.md#memory)

<a name="threads-and-synchronisation"></a>

[Threads and synchronisation](native-host-platform.md#threads-and-synchronisation)

<a name="files"></a>

[Files](native-host-platform.md#files)

<a name="exceptions-seh-and-vectored-handlers"></a>

[Exceptions: SEH and vectored handlers](native-host-platform.md#exceptions-seh-and-vectored-handlers)

<a name="tls"></a>

[TLS](native-host-platform.md#tls)

<a name="time"></a>

[Time](native-host-platform.md#time)

<a name="not-in-these-groups-still-needed"></a>

[Not in these groups, still needed](native-host-platform.md#not-in-these-groups-still-needed)

<a name="the-platform-seam"></a>

[The platform seam](native-host-platform.md#the-platform-seam)

<a name="interfaces-for-the-metal-backend"></a>

[Interfaces for the Metal backend](native-host-gpu.md#interfaces-for-the-metal-backend)

<a name="interfaces-for-the-recompiler"></a>

[Interfaces for the recompiler](native-host-platform.md#interfaces-for-the-recompiler)

<a name="exceptions-threads-and-files-on-macos-nativeseh-host_posix"></a>

[Exceptions, threads and files on macOS (`native::seh`, `host_posix`)](native-host-platform.md#exceptions-threads-and-files-on-macos-nativeseh-host_posix)

<a name="running-a-title-natively-baremetal-run-on-macos"></a>

[Running a title natively (`baremetal run` on macOS)](native-host-platform.md#running-a-title-natively-baremetal-run-on-macos)

<a name="next-steps-in-order"></a>

[Next steps, in order](native-host-platform.md#next-steps-in-order)

<a name="the-c-runtime-host_posixucrt"></a>

[The C runtime (`host_posix/ucrt`)](native-host-platform.md#the-c-runtime-host_posixucrt)

<a name="descriptors-changed-after-loading"></a>

[Descriptors changed after loading](native-host-textures.md#descriptors-changed-after-loading)

<a name="known-limits-of-this-slice"></a>

[Known limits of this slice](native-host-platform.md#known-limits-of-this-slice)

<a name="constant-operands-of-packed-16-bit-instructions"></a>

[Constant operands of packed 16-bit instructions](native-host-shaders.md#constant-operands-of-packed-16-bit-instructions)

<a name="root-signatures-without-a-host-d3d12dll"></a>

[Root signatures without a host `d3d12.dll`](native-host-shaders.md#root-signatures-without-a-host-d3d12dll)

<a name="lane-masks-holding-lanes-elsewhere-read-as-data"></a>

[Lane masks holding lanes elsewhere, read as data](native-host-shaders.md#lane-masks-holding-lanes-elsewhere-read-as-data)

<a name="buffer-atomic-subtraction"></a>

[Buffer atomic subtraction](native-host-shaders.md#buffer-atomic-subtraction)

<a name="integer-pairs-packed-to-16-bits"></a>

[Integer pairs packed to 16 bits](native-host-shaders.md#integer-pairs-packed-to-16-bits)

<a name="clamped-integer-sums-and-differences"></a>

[Clamped integer sums and differences](native-host-shaders.md#clamped-integer-sums-and-differences)

<a name="a-half-kept-by-one-v_fma_mix-and-replaced-by-the-other"></a>

[A half kept by one `v_fma_mix` and replaced by the other](native-host-shaders.md#a-half-kept-by-one-v_fma_mix-and-replaced-by-the-other)

<a name="barycentrics-read-as-data"></a>

[Barycentrics read as data](native-host-shaders.md#barycentrics-read-as-data)

<a name="lds-instructions-addressed-by-m0"></a>

[LDS instructions addressed by M0](native-host-shaders.md#lds-instructions-addressed-by-m0)

<a name="legacy-multiply-adds-on-rdna2-321"></a>

[Legacy multiply-adds on RDNA2 (#321)](native-host-shaders.md#legacy-multiply-adds-on-rdna2-321)

<a name="scalar-absolute-difference"></a>

[Scalar absolute difference](native-host-shaders.md#scalar-absolute-difference)

<a name="doubles-531"></a>

[Doubles (#531)](native-host-shaders.md#doubles-531)

<a name="16-bit-reads-of-inputs-not-marked-16-bit"></a>

[16-bit reads of inputs not marked 16-bit](native-host-shaders.md#16-bit-reads-of-inputs-not-marked-16-bit)

<a name="16-bit-parameters-of-guessed-pipelines"></a>

[16-bit parameters of guessed pipelines](native-host-shaders.md#16-bit-parameters-of-guessed-pipelines)

<a name="bring-up-diagnostics-native-path"></a>

[Bring-up diagnostics (native path)](native-host-diagnostics.md#bring-up-diagnostics-native-path)

<a name="sweeping-a-shader-corpus"></a>

[Sweeping a shader corpus](native-host-shaders.md#sweeping-a-shader-corpus)

<a name="lane-masks-joined-with-data"></a>

[Lane masks joined with data](native-host-shaders.md#lane-masks-joined-with-data)

<a name="liveness-of-phi-edges-a-bound-on-the-paths-walked"></a>

[Liveness of phi edges: a bound on the paths walked](native-host-shaders.md#liveness-of-phi-edges-a-bound-on-the-paths-walked)

<a name="console-pipeline-descriptions-device-slots-0x1c8-and-0x218"></a>

[Console pipeline descriptions (device slots 0x1c8 and 0x218)](native-host-gpu.md#console-pipeline-descriptions-device-slots-0x1c8-and-0x218)

<a name="guessed-graphics-pipelines-baremetal_guess_graphics1"></a>

[Guessed graphics pipelines (`BAREMETAL_GUESS_GRAPHICS=1`)](native-host-rendering.md#guessed-graphics-pipelines-baremetal_guess_graphics1)

<a name="native-present-planes"></a>

[Native present planes](native-host-rendering.md#native-present-planes)

<a name="why-guessed-draws-leave-the-target-black-findings"></a>

[Why guessed draws leave the target black (findings)](native-host-rendering.md#why-guessed-draws-leave-the-target-black-findings)

<a name="the-fullscreen-quad-draws-trace-of-what-they-bind"></a>

[The fullscreen quad draws (trace of what they bind)](native-host-rendering.md#the-fullscreen-quad-draws-trace-of-what-they-bind)

<a name="rectangle-lists-dropped-command-counters-variants-guessed-path"></a>

[Rectangle lists, dropped-command counters, variants (guessed path)](native-host-rendering.md#rectangle-lists-dropped-command-counters-variants-guessed-path)

<a name="the-sampled-targets-title-memory-and-the-compute-at-frame-600"></a>

[The sampled target's title memory, and the compute at frame ~600](native-host-rendering.md#the-sampled-targets-title-memory-and-the-compute-at-frame-600)

<a name="the-int3-at-image0x4dcbc9d-analysis-nativeperf"></a>

[The int3 at image+0x4dcbc9d (analysis, `native/perf`)](native-host-rendering.md#the-int3-at-image0x4dcbc9d-analysis-nativeperf)

<a name="what-the-boot-waits-on-20-to-50-s-runs-baremetal_profile-baremetal_trace_fails"></a>

[What the boot waits on (20 to 50 s runs, `BAREMETAL_PROFILE`, `BAREMETAL_TRACE_FAILS`)](native-host-rendering.md#what-the-boot-waits-on-20-to-50-s-runs-baremetal_profile-baremetal_trace_fails)

<a name="extra-vertex-outputs-periodic-dumps-first-content-draws"></a>

[Extra vertex outputs, periodic dumps, first content draws](native-host-rendering.md#extra-vertex-outputs-periodic-dumps-first-content-draws)

<a name="the-content-draws-baremetal_trace_contentdirsecondsformat"></a>

[The content draws (`BAREMETAL_TRACE_CONTENT=<dir>[,<seconds>[,<format>]]`)](native-host-rendering.md#the-content-draws-baremetal_trace_contentdirsecondsformat)

<a name="rectangle-corner-order-a-content-pixel-shader-and-the-depth-suspect"></a>

[Rectangle corner order, a content pixel shader, and the depth suspect](native-host-rendering.md#rectangle-corner-order-a-content-pixel-shader-and-the-depth-suspect)

<a name="split-pixel-inputs-depth-video-guessed-path"></a>

[Split pixel inputs, depth, video (guessed path)](native-host-rendering.md#split-pixel-inputs-depth-video-guessed-path)

<a name="the-logo-and-why-the-content-draws-are-invisible-constant-buffer-reads-zero-in-their-vertex-shader"></a>

[The logo, and why the content draws are invisible (constant buffer reads zero in their vertex shader)](native-host-rendering.md#the-logo-and-why-the-content-draws-are-invisible-constant-buffer-reads-zero-in-their-vertex-shader)

<a name="first-real-frame-two-causes-of-the-zero-constant-buffers-resolved"></a>

[First real frame: two causes of the zero constant buffers (resolved)](native-host-rendering.md#first-real-frame-two-causes-of-the-zero-constant-buffers-resolved)

<a name="green-movie-frames-textures-written-after-their-first-upload-resolved"></a>

[Green movie frames: textures written after their first upload (resolved)](native-host-rendering.md#green-movie-frames-textures-written-after-their-first-upload-resolved)

<a name="texture-sync-without-the-hosts-lock-27-november-series-s-headless"></a>

[Texture sync without the host's lock (27 November, Series S, headless)](native-host-rendering.md#texture-sync-without-the-hosts-lock-27-november-series-s-headless)

<a name="text-drawn-as-boxes-blend-from-the-0x1c8-register-image-resolved"></a>

[Text drawn as boxes: blend from the 0x1c8 register image (resolved)](native-host-rendering.md#text-drawn-as-boxes-blend-from-the-0x1c8-register-image-resolved)

<a name="method-tables-checked-against-the-gdk-reference-40"></a>

[Method tables checked against the GDK reference (#40)](native-host-rendering.md#method-tables-checked-against-the-gdk-reference-40)

<a name="kit-gaps-the-title-may-hit-baremetal_trace_kit1"></a>

[Kit gaps the title may hit (`BAREMETAL_TRACE_KIT=1`)](native-host-rendering.md#kit-gaps-the-title-may-hit-baremetal_trace_kit1)

<a name="indirect-mesh-dispatches-dispatchmeshx"></a>

[Indirect mesh dispatches (`DispatchMeshX`)](native-host-rendering.md#indirect-mesh-dispatches-dispatchmeshx)

<a name="dropped-work-is-logged-loudly"></a>

[Dropped work is logged loudly](native-host-rendering.md#dropped-work-is-logged-loudly)

<a name="title-memory-view-pairs-of-released-pools-are-reused"></a>

[Title memory view pairs of released pools are reused](native-host-rendering.md#title-memory-view-pairs-of-released-pools-are-reused)

<a name="placed-textures-are-released"></a>

[Placed textures are released](native-host-rendering.md#placed-textures-are-released)

<a name="a-placed-view-at-a-gpu-written-textures-address"></a>

[A placed view at a GPU-written texture's address](native-host-rendering.md#a-placed-view-at-a-gpu-written-textures-address)

<a name="a-byte-budget-on-host-texture-copies-294"></a>

[A byte budget on host texture copies (#294)](native-host-rendering.md#a-byte-budget-on-host-texture-copies-294)

<a name="one-copy-per-range-of-title-memory-356"></a>

[One copy per range of title memory (#356)](native-host-rendering.md#one-copy-per-range-of-title-memory-356)

<a name="a-views-component-mapping"></a>

[A view's component mapping](native-host-rendering.md#a-views-component-mapping)

<a name="bcpack-index-order-in-bc1-three-colour-and-bc4-six-value-blocks"></a>

[BCPack index order in BC1 three-colour and BC4 six-value blocks](native-host-rendering.md#bcpack-index-order-in-bc1-three-colour-and-bc4-six-value-blocks)

<a name="a-views-minimum-lod-clamp"></a>

[A view's minimum LOD clamp](native-host-rendering.md#a-views-minimum-lod-clamp)

<a name="texture-views-over-2d-arrays"></a>

[Texture views over 2D arrays](native-host-rendering.md#texture-views-over-2d-arrays)

<a name="earlier-eager-typed-buffer-implementation-historical"></a>

[Earlier eager typed-buffer implementation (historical)](native-host-rendering.md#earlier-eager-typed-buffer-implementation-historical)

<a name="typed-and-structured-buffer-views-lazily-carry-a-metal-texture_buffer"></a>

[Typed and structured buffer views lazily carry a Metal `texture_buffer`](native-host-rendering.md#typed-and-structured-buffer-views-lazily-carry-a-metal-texture_buffer)

<a name="stage-in-vertex-buffers-index-buffers-and-blits-across-non-linear-title-pages-442"></a>

[Stage-in vertex buffers, index buffers, and blits across non-linear title pages (`#442`)](native-host-rendering.md#stage-in-vertex-buffers-index-buffers-and-blits-across-non-linear-title-pages-442)

<a name="a-command-buffer-the-gpu-fails-still-pays-its-signals-and-value-writes"></a>

[A command buffer the GPU fails still pays its signals and value writes](native-host-rendering.md#a-command-buffer-the-gpu-fails-still-pays-its-signals-and-value-writes)

<a name="a-command-buffer-the-gpu-never-reports-on-is-paid-too"></a>

[A command buffer the GPU never reports on is paid too](native-host-rendering.md#a-command-buffer-the-gpu-never-reports-on-is-paid-too)

<a name="a-held-wait-is-broken-after-baremetal_hold_limit"></a>

[A held wait is broken after `BAREMETAL_HOLD_LIMIT`](native-host-rendering.md#a-held-wait-is-broken-after-baremetal_hold_limit)

<a name="a-refused-submission-still-pays-its-value-writes"></a>

[A refused submission still pays its value writes](native-host-rendering.md#a-refused-submission-still-pays-its-value-writes)

<a name="a-split-submission-still-pays-its-fence-signals"></a>

[A split submission still pays its fence signals](native-host-rendering.md#a-split-submission-still-pays-its-fence-signals)

<a name="a-pass-refused-mid-encoding-ends-its-encoder"></a>

[A pass refused mid-encoding ends its encoder](native-host-rendering.md#a-pass-refused-mid-encoding-ends-its-encoder)

<a name="heap-samplers-live-as-long-as-the-backend"></a>

[Heap samplers live as long as the backend](native-host-rendering.md#heap-samplers-live-as-long-as-the-backend)

<a name="cpu-texture-transfers-are-bounds-checked"></a>

[CPU texture transfers are bounds-checked](native-host-rendering.md#cpu-texture-transfers-are-bounds-checked)

<a name="rectangle-list-corners-and-the-brightness-logo-resolved-16"></a>

[Rectangle-list corners and the Brightness logo (resolved, #16)](native-host-rendering.md#rectangle-list-corners-and-the-brightness-logo-resolved-16)

<a name="raster-depth-stencil-and-write-mask-from-the-register-image"></a>

[Raster, depth, stencil and write mask from the register image](native-host-rendering.md#raster-depth-stencil-and-write-mask-from-the-register-image)

<a name="the-first-world-frame-is-black-27-november-series-s-headless"></a>

[The first world frame is black (27 November, Series S, headless)](native-host-rendering.md#the-first-world-frame-is-black-27-november-series-s-headless)

<a name="render-targets-of-different-sizes"></a>

[Render targets of different sizes](native-host-rendering.md#render-targets-of-different-sizes)

<a name="independent-depth-and-stencil-clears"></a>

[Independent depth and stencil clears](native-host-rendering.md#independent-depth-and-stencil-clears)

<a name="large-sampled-textures-without-their-top-mips-baremetal_texture_drop_top_mip1-or-2"></a>

[Large sampled textures without their top mips (`BAREMETAL_TEXTURE_DROP_TOP_MIP=1` or `2`)](native-host-rendering.md#large-sampled-textures-without-their-top-mips-baremetal_texture_drop_top_mip1-or-2)

<a name="gpu-written-textures-copied-back-into-title-memory-baremetal_texture_back1"></a>

[GPU-written textures copied back into title memory (`BAREMETAL_TEXTURE_BACK=1`)](native-host-rendering.md#gpu-written-textures-copied-back-into-title-memory-baremetal_texture_back1)

<a name="a-pool-link-with-a-garbage-offset-image0x4dac5bf-339"></a>

[A pool link with a garbage offset (image+0x4dac5bf, #339)](native-host-rendering.md#a-pool-link-with-a-garbage-offset-image0x4dac5bf-339)

<a name="size-queries-of-writable-images-read-0-fixed"></a>

[Size queries of writable images read 0 (fixed)](native-host-rendering.md#size-queries-of-writable-images-read-0-fixed)

<a name="stencil-plane-views-read-the-stencil-in-green"></a>

[Stencil-plane views read the stencil, in green](native-host-rendering.md#stencil-plane-views-read-the-stencil-in-green)

<a name="a-loop-left-lane-by-lane-before-a-null-export-is-no-discard"></a>

[A loop left lane by lane before a null export is no discard](native-host-rendering.md#a-loop-left-lane-by-lane-before-a-null-export-is-no-discard)

<a name="texture-formats-the-host-lacked"></a>

[Texture formats the host lacked](native-host-rendering.md#texture-formats-the-host-lacked)

<a name="cube-cube-array-3d-and-1d-texture-views-uav-mip-words-and-heap-samplers-16"></a>

[Cube, cube-array, 3D and 1D texture views, UAV mip words and heap samplers (#16)](native-host-rendering.md#cube-cube-array-3d-and-1d-texture-views-uav-mip-words-and-heap-samplers-16)

<a name="scaled-byte-vertex-fetches"></a>

[Scaled byte vertex fetches](native-host-rendering.md#scaled-byte-vertex-fetches)

<a name="whole-wave-sections-the-simulation-does-not-follow"></a>

[Whole-wave sections the simulation does not follow](native-host-shaders.md#whole-wave-sections-the-simulation-does-not-follow)

<a name="groups-whose-lanes-are-not-a-multiple-of-64-wave32-host"></a>

[Groups whose lanes are not a multiple of 64 (wave32 host)](native-host-shaders.md#groups-whose-lanes-are-not-a-multiple-of-64-wave32-host)

<a name="executeindirect-on-the-native-host"></a>

[ExecuteIndirect on the native host](native-host-gpu.md#executeindirect-on-the-native-host)

<a name="wine-route-fixes-ported-to-the-native-host-2026-11-26"></a>

[Wine-route fixes ported to the native host (2026-11-26)](native-host-platform.md#wine-route-fixes-ported-to-the-native-host-2026-11-26)

<a name="native-mesh-pipelines-known-containers-raw-0x1c8-layout-still-open"></a>

[Native mesh pipelines (known containers; raw 0x1c8 layout still open)](native-host-gpu.md#native-mesh-pipelines-known-containers-raw-0x1c8-layout-still-open)

<a name="mesh-programs-over-metals-output-limit"></a>

[Mesh programs over Metal's output limit](native-host-gpu.md#mesh-programs-over-metals-output-limit)

<a name="native-shader-translation-without-a-gpu"></a>

[Native shader translation without a GPU](native-host-shaders.md#native-shader-translation-without-a-gpu)

<a name="dispatchx-with-thread-counts"></a>

[`DispatchX` with thread counts](native-host-gpu.md#dispatchx-with-thread-counts)

<a name="g-buffer-and-upscale-pipelines-refused-guessed-path"></a>

[G-buffer and upscale pipelines refused (guessed path)](native-host-rendering.md#g-buffer-and-upscale-pipelines-refused-guessed-path)

<a name="the-g-buffers-mesh-draws-dispatch-no-groups-their-culling-shaders-were-refused-182"></a>

[The G-buffer's mesh draws dispatch no groups: their culling shaders were refused (#182)](native-host-rendering.md#the-g-buffers-mesh-draws-dispatch-no-groups-their-culling-shaders-were-refused-182)

<a name="heap-buffer-views-not-linear-in-one-pool-258"></a>

[Heap buffer views not linear in one pool (#258)](native-host-textures.md#heap-buffer-views-not-linear-in-one-pool-258)

<a name="view-addresses-on-the-native-host-306"></a>

[View addresses on the native host (#306)](native-host-textures.md#view-addresses-on-the-native-host-306)

<a name="descriptor-dwords-read-as-data"></a>

[Descriptor dwords read as data](native-host-textures.md#descriptor-dwords-read-as-data)

<a name="the-devices-own-memory-ceiling-logged-at-native-host-startup-issue-8"></a>

[The device's own memory ceiling, logged at native host startup (issue #8)](native-host-diagnostics.md#the-devices-own-memory-ceiling-logged-at-native-host-startup-issue-8)

<a name="each-submission-drains-its-own-autorelease-pool"></a>

[Each submission drains its own autorelease pool](native-host-diagnostics.md#each-submission-drains-its-own-autorelease-pool)

<a name="reverb-and-convolution-dsp-chaddll-a-cpu-fallback-baremetal_guess_dsp1"></a>

[Reverb and convolution DSP (`chad.dll`), a CPU fallback (`BAREMETAL_GUESS_DSP=1`)](native-host-platform.md#reverb-and-convolution-dsp-chaddll-a-cpu-fallback-baremetal_guess_dsp1)

<a name="depth-stencil-textures-are-not-watched-or-uploaded-from-cpu-memory"></a>

[Depth-stencil textures are not watched or uploaded from CPU memory](native-host-textures.md#depth-stencil-textures-are-not-watched-or-uploaded-from-cpu-memory)

<a name="depth-textures-compute-writes-colour-twins-258"></a>

[Depth textures compute writes: colour twins (#258)](native-host-textures.md#depth-textures-compute-writes-colour-twins-258)

<a name="command-buffers-of-at-most-n-passes"></a>

[Command buffers of at most N passes](native-host-gpu.md#command-buffers-of-at-most-n-passes)

<a name="the-g-buffers-shards-a-mesh-programs-first-lane-read-was-each-host-waves-517"></a>

[The G-buffer's shards: a mesh program's first-lane read was each host wave's (#517)](native-host-gpu.md#the-g-buffers-shards-a-mesh-programs-first-lane-read-was-each-host-waves-517)

<a name="the-g-buffers-shards-a-mesh-programs-first-lane-read-was-each-host-waves-517-1"></a>

[The G-buffer's shards: a mesh program's first-lane read was each host wave's (#517)](native-host-gpu.md#the-g-buffers-shards-a-mesh-programs-first-lane-read-was-each-host-waves-517-1)

<a name="zero-count-dispatches-draws-and-buffer-blits"></a>

[Zero-count dispatches, draws and buffer blits](native-host-gpu.md#zero-count-dispatches-draws-and-buffer-blits)

<a name="described-pipeline-rectangle-list-draws-complete-their-outputs"></a>

[Described pipeline rectangle-list draws complete their outputs](native-host-gpu.md#described-pipeline-rectangle-list-draws-complete-their-outputs)

<a name="described-rectangle-lists-with-stage-in-attributes"></a>

[Described rectangle lists with stage-in attributes](native-host-gpu.md#described-rectangle-lists-with-stage-in-attributes)

<a name="the-page-table-in-described-graphics-pipelines"></a>

[The page table in described graphics pipelines](native-host-gpu.md#the-page-table-in-described-graphics-pipelines)

<a name="dual-source-conversion-on-every-render-entry-path"></a>

[Dual-source conversion on every render entry path](native-host-gpu.md#dual-source-conversion-on-every-render-entry-path)

<a name="texture-copies-on-the-native-metal-host"></a>

[Texture copies on the native Metal host](native-host-textures.md#texture-copies-on-the-native-metal-host)

<a name="depth-textures-written-through-unordered-access-the-writable-twin-native-host"></a>

[Depth textures written through unordered access: the writable twin (native host)](native-host-textures.md#depth-textures-written-through-unordered-access-the-writable-twin-native-host)

<a name="what-the-tiled-lighting-still-lacks-state-of-2026-11-27"></a>

[What the tiled lighting still lacks (state of 2026-11-27)](native-host-textures.md#what-the-tiled-lighting-still-lacks-state-of-2026-11-27)

<a name="the-opening-cutscenes-outfit-placed-copies-that-are-nulled-or-late-27-november-2026"></a>

[The opening cutscene's outfit: placed copies that are nulled or late (27 November 2026)](native-host-textures.md#the-opening-cutscenes-outfit-placed-copies-that-are-nulled-or-late-27-november-2026)

<a name="interior-lighting-after-the-merge-three-causes-27-november-2026"></a>

[Interior lighting after the merge: three causes (27 November 2026)](native-host-rendering.md#interior-lighting-after-the-merge-three-causes-27-november-2026)

<a name="upstream-integrations"></a>

[Upstream integrations](native-host-platform.md#upstream-integrations)

<a name="world-geometry-drawn-as-shards-open"></a>

[World geometry drawn as shards (open)](native-host-rendering.md#world-geometry-drawn-as-shards-open)

<a name="loads-whose-dwords-cross-a-title-page-fixed"></a>

[Loads whose dwords cross a title page (fixed)](native-host-rendering.md#loads-whose-dwords-cross-a-title-page-fixed)

## Moved to `native-host-2.md`

To keep this file under the repository's size limit for one file, these sections are in
[native-host-2.md](native-host-2.md): the shader and pipeline cache on disk, the ray-tracing
structure builder's defaults, the native loader, the shader corpus sweep, the shapes the
translator accepted and computed wrongly (#5), output store order (#181), vertex-ID rectangle
lists (#360) and mip-aware texture probes (#179).
