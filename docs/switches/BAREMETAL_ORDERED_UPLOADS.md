# `BAREMETAL_ORDERED_UPLOADS`

Texture uploads ordered on the GPU timeline: an upload of title texels into a host texture that GPU work may already read, made while such work is still in flight, is written by a GPU blit that runs after that work and before any work committed later. The CPU never waits for it.

## Default

On. `0` turns it off: every upload is a CPU write (`replaceRegion`) made at once, as before.

## What it fixes

The host fills its copies of the title's textures from title memory just before the submission that needs them is encoded. Written by the CPU at that moment, the texels land while command buffers committed before may still sample the texture. Metal leaves that undefined: the driver may convert a GPU-optimised layout under the reader, and a reader can mix old and new texels. Work committed before an upload must read the texels it was committed with; work committed after must read the new ones.

Measured with the switch off on the cell checkpoint (headless, 7 Dec 2026): about 2,970 such CPU writes a second, besides about 2,800 a second into textures no GPU work had seen yet and 3,300 a second with nothing in flight. With the switch on there are none.

## How

- A texture is "seen" once GPU work can reach it: a heap entry names it, a blit or pass uses it, or it is a render target, a UAV texture or a texture over a buffer (seen from creation). The flag is shared with the texture's views and upload targets.
- An upload into a texture no GPU work has seen, or one made while no title command buffer is in flight and no staged upload is waiting, is written by the CPU at once. The first upload of a new texture therefore costs nothing more.
- Otherwise the texels are copied into a staging buffer and a buffer-to-texture blit is queued, with the pitch rules of the backend's own `CopyBufferToTexture` (1D rows, 3D images, the depth plane of a depth-stencil format). A pitch a blit cannot take is written by the CPU (counted as racing).
- Before any command buffer is made (the title's, and the present's), the queued blits are committed as one command buffer of an upload queue. It waits on the GPU for the done event of every title command buffer in flight, and raises the upload event. Every command buffer made after it waits for that event.
- Each committed title command buffer raises a done event at its end, taken from a pool. A command buffer that fails is paid at its completion handler, and one given up as lost is paid by `recover_lost`: its event is raised from the CPU and not used again. An upload command buffer that fails raises its own event from the CPU; one Metal has not reported on for 30 s is paid by `recover_lost` the same way.
- A CPU read of a texture (`read_texture`, private-texture readbacks) first commits its staged uploads and waits up to 5 s for them, then reads (with a warning if the limit ran out).

No deadlock: a committed command buffer waits on the GPU only for work committed before it. Value waits go to the GPU only once their producer was committed (the serve rule), and title fence waits are held on the CPU. So the upload command buffer, which sits between "committed before" and "made after", closes no cycle.

## What it logs

Every 30 s, `texture uploads, last 30 s`, with counts since the last line:

- `cpu_unseen`: CPU writes into textures no GPU work had seen.
- `cpu_idle`: CPU writes with no work in flight.
- `cpu_racing`: CPU writes under work in flight that may read the texture. With the switch on this stays 0 (only a failed staging buffer or an unusual pitch adds to it); with `0` it counts the writes this switch exists for.
- `staged`, `staged_mb`, `stage_ms`, `flushes`: blits staged, their bytes, the CPU time spent staging, and the upload command buffers.
- `live_peak_mb`: the most staged bytes waiting for their blit at once.
- `readback_waits`, `readback_wait_ms`, `failed`.

## Cost

No frame-rate cost could be measured. Cell checkpoint: 7.9 fps off, 7.8 on (median frame 121 ms off, 118 ms on over the last 150 s). Table walk in the same session: 6.9 fps off, 6.8 and 7.2 on. Errors, stalls, dims and pops were the same as with the switch off.

- About 3,250 blits a second are staged on the cell checkpoint (2,000 on the table walk), committed in 23-34 upload command buffers a second.
- Staging costs 23-27 ms of CPU time a second, mostly on the texture helper threads. The GPU now does the reordering of texels that `replaceRegion` did on the CPU.
- Staged bytes wait for their blit for about a frame: 147 MB at most at once while loading, 63 MB in play.

## Tests

`gfx::upload_order::tests` in `baremetal-metal`: work held on the GPU across an upload reads the old texels and work after it the new ones (this test fails with the switch off); an upload into a never-seen texture is written at once; a readback right after a staged upload returns the new texels; two staged uploads of one level land in order; an upload behind a lost command buffer runs once recovery pays it.
