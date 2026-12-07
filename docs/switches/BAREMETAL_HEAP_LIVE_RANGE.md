# `BAREMETAL_HEAP_LIVE_RANGE`

The resource-heap entries whose part of each queue copy (`BAREMETAL_HEAP_COPIES`) is the heap's own memory, not a copy. These entries are read as they are when the GPU runs the work, as they would be without copies. Every other entry is read as it was when the work was submitted.

## Default

`327680-1245184`: entries 327,680 to 1,245,183 of a resource heap, which is where the title keeps its per-frame descriptor ring. It has no effect unless `BAREMETAL_HEAP_COPIES` is on (the default). Heaps of 327,680 entries or fewer are copied whole, as are sampler heaps.

## Values

- `<first>-<end>`: entries `first` up to `end`, in decimal. The range is applied in whole 16 KiB pages, rounded inward: a page that holds entries on both sides of a bound is copied.
- `0`, `off` or an empty value: no entry is shared, and the copies hold every entry as it was at submission. This brings back the lighting dips (see Origin).
- Anything else is treated like `0`, and a warning is logged.

## What it fixes

`BAREMETAL_HEAP_COPIES` gives each GPU queue its own copy of the descriptor heaps, brought up to date at the start of each of its submissions. Work waiting behind a full queue then reads the entries as the title wrote them before it submitted, not entries the host wrote later for later work (a texture not filled yet, black for a frame). That is right for the entries the title writes once and keeps.

It is wrong for the title's per-frame ring. The title rewrites those entries for the work it is about to submit, and on the console the GPU reads them in place. The host mirrors some of them only while it prepares later submissions, after the copy for the earlier one was taken. A lamp whose light reads such an entry goes dark for that frame. In the cell this showed as about 15 whole-picture dims a minute, and in the intro as street lamps going out for a frame.

The two parts of the heap behave differently. Over a cell run, refreshing only the persistent part at GPU time brought back the black textures, refreshing only the ring part did not, and freezing everything kept the dims. This switch freezes the persistent part and makes the ring part live.

## How

When a queue's copy is made, the ring's pages of the copy are the heap buffer's own pages, mapped a second time (`mach_vm_remap`, shared). The copy is then wrapped as a Metal buffer (`newBufferWithBytesNoCopy`). The rest is copied once and brought up to date as before, and the pages written since the last submission are staged only where they are not shared. The side tables of the same entries (view strides, image words, view addresses) are shared the same way. The memory goes when Metal releases the copy.

Metal reaches a buffer through the pages mapped when it was wrapped, so which pages are shared is fixed when the copy is made.

## Cost

There is no work per frame: the pages are mapped once per copy. There is less work than with frozen copies alone, because the ring holds most of the entries rewritten each frame, and those are no longer staged and copied for every queue. It also saves memory. In a ten-minute window run, 15 copies (5 queues, a heap and two side tables each) shared 280 MB rather than holding their own. Frame rate was unchanged within measurement noise (8.2 to 8.8 fps on the cell reproducer, against 8.5 to 9.3 with frozen copies).

## What it logs

- Once per copy, if it cannot share (a heap buffer off a page boundary, or the kernel or Metal refusing): a warning starting `HEAP_LIVE_RANGE:`. That copy is made whole, as without the switch.
- Once a minute: `heap copies: entry bytes rewritten in the last minute, read live (HEAP_LIVE_RANGE) and staged`, with `live_mb` and `staged_mb`. In normal play `live_mb` is the large one.
- Once per run, if for five minutes in a row at least 64 MB a minute were staged and less than a sixteenth of that was read live: a warning that the title's ring may lie outside the range. See below.

## How the default was measured

The range comes from a per-entry comparison, at each lighting pass, of the queue copy with the heap's own entries, on the cell checkpoint. It also records when each changed entry was last written. Entries 0 to 327,679 hold the title's long-lived descriptors and change late only rarely. Entries 327,680 to 1,245,183 are rewritten for every frame's work, and all the late changes behind the dims were there (about 7% of each 64 Ki-entry block). The rest of the 2,097,152-entry heap was not used.

## If the range is wrong

- Lamps dark for a frame again, with the one-minute line showing mostly `staged_mb`: the ring, or part of it, lies outside the range. Measure it again (as above) and set the range. If the ring's place changes from one area to another, see the next section.
- Textures black for a frame: the range covers long-lived entries. Narrow it. `BAREMETAL_HEAP_LIVE_RANGE=0` confirms the cause: the black frames go and the dips return.

## The automatic version, and when it is needed

Instead of a fixed range, the host could find the ring itself by sharing the pages the title rewrites every frame. It is not built, because the fixed range costs nothing and has no warm-up. Build it only in one of these cases:

1. The ring moves during a run: the one-minute line or the warning shows the live share collapsing in some area while the dips come back there, and setting the range for that area breaks another.
2. The heap layout differs between builds or titles that should run without a hand-measured range.
3. The title keeps more than one ring, in places a short list of ranges cannot describe. A list of ranges, or one range per heap size, is the cheaper step to try first.

The design, if it is needed:

- Find the hot pages: each copy already records, per 16 KiB page, the write count when the page last changed (`page_writes`). Call a page hot when it was rewritten in at least 8 of the last 10 frames, and cold when it was not rewritten for 60 frames.
- Start from this switch's range, so nothing dips before enough frames have been seen. That is the moment the dips were first noticed: in the cell before the player can move.
- Change the shared pages only by making a new copy, because a wrapped buffer's pages cannot change. Build it at a submission boundary of its queue, with the hot pages shared and the rest copied from the current copy. The current copy is kept until the work already submitted with it is done, as a retired heap is. A 48 MB copy takes a few milliseconds to build, a visible hitch if repeated.
- Damp the changes: rebuild only when the hot set has differed by more than 64 pages for 10 seconds, and at most once per queue every 30 seconds. Never share a page that also holds long-lived entries, that is, one with writes that are not per frame.
- Tests: page classification (hot, cold, mixed pages), rebuild and swap with work in flight, the damping, and the same frame comparison and black-texture count on the cell checkpoint and in at least one outdoor area.

Estimated effort: 5 to 8 hours including tuning runs, with a risk of hitches and of new dims or black frames where the classification is wrong.

## Origin

The 7 Dec 2026 lighting dips: lamps going dark for a frame, about 15 times a minute in the cell and also during the intro cutscene. A bisect on a short cell reproducer showed they arrived with the copies (`24e3b2e0`). Turning the copies off removed the dips but brought back black textures. With the ring shared and `BAREMETAL_HEAP_EAGER` on, the cell reproducer showed 1 dim in the cutscene and none in play, and the table walk none. A ten-minute window run showed no dips, no black frames and no picture changes.
