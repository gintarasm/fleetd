# Modules canvas spike (M5, issue #295)

**Status:** spike result · 2026-12-02 · input to the M5.2 UI-host ADR (0181–0189). Context: [ADR 0180](../../decisions/0180-modules.md), [modules spec](2026-12-02-modules-design.md) §5 and §10.

**Question:** can fleet-gui (gpui 0.2.2) draw a module canvas from draw commands built on a worker thread, with input going back, at 30 fps, without hurting the rest of the GUI? And which command and input set should M5.2 fix?

**Answer:** yes for scenes up to a couple of thousand commands, but not for 10k. Getting frames from the worker to the screen cost almost nothing here. The cost is render-thread time recording the gpui scene: ~0.9 ms a frame at 1k commands, ~6.7 ms at 4k and ~12 ms at 10k, all visible. Per-primitive cost grows with scene size, and paths and text cost even when clipped. On this machine's 120 Hz display the main thread has 8.3 ms a frame, so M5.2 should cap the command count, cull on the host before calling gpui, let modules skip unchanged frames, and have them upload paths and images once and refer to them by id. The spike did not measure the effect on the rest of the GUI (other views' frame time, gpui's draw and present).

## Prototype

`crates/fleet-gui/examples/canvas_spike.rs`: a cargo example, so it is not built with the GUI binary and touches no normal GUI path. Its only footprint outside the example is a macOS dev-dependency on `image` (already in the lockfile through gpui), for the test image.

```sh
cargo run -p fleet-gui --release --example canvas_spike            # interactive, ~1k commands
cargo run -p fleet-gui --release --example canvas_spike -- 10000   # interactive, ~10k commands
cargo run -p fleet-gui --release --example canvas_spike -- --bench # 1k, 4k, 10k: 2 s warm-up + 10 s each, prints the table, quits
CANVAS_SPIKE_NOFIT=1 cargo run -p fleet-gui --release --example canvas_spike -- --bench
```

- **Worker** (`canvas-worker` thread, a stand-in for a module's UI part): drains input, builds a `Vec<Cmd>`, publishes it to a **latest-frame mailbox** (a mutex slot the worker overwrites; an untaken frame counts as dropped), wakes the render thread through a 1-slot `async_channel`, and sleeps to its next tick (33.9 ms, see Measurements): the 30 fps cap lives in the worker's host loop, not in the module.
- **Render thread:** a gpui task turns each wake into `cx.notify()`. `render()` takes the newest frame; a `canvas()` element walks the commands and calls `paint_quad`, `paint_path`, `ShapedLine::paint` and `paint_image` directly (no element tree per command). `Save`/`Restore` become recursion, because gpui's clip (`with_content_mask`) is closure-scoped; translate and uniform scale are applied on the CPU.
- **Input:** the canvas's div gets mouse move, mouse down (left/right), scroll wheel and key down (focus handle), converts positions to canvas-local logical pixels and sends them, sequence-numbered and time-stamped, over an `mpsc` channel. The worker tags each frame with the newest input it applied; the render thread records input→paint latency when it first paints that input. The scene reacts to it (hover highlight, crosshair, scroll pans, last key and click shown in the header).
- **Scene:** a dashboard-like grid of cards: per card `Save, Translate, FillRect (rounded), StrokeRect, Text (mono 10 px), Path (8-point sparkline stroke), Image (every 8th card, 16×16), Restore` (~7.1 commands), inside one clip and one scale, plus a header and a crosshair. Everything animates every frame.

## Measurements

Advisory only: local runs on an Apple M1 Pro, 32 GB, macOS 26.6.2, built-in Liquid Retina XDR display (ProMotion, up to 120 Hz, so 8.3 ms a frame; scale 2), window 1200×800, release build, no CI job running. **Not baselines**; nothing in `bench/` changed. In bench mode synthetic mouse moves are sent every 50 ms.

The worker ticks every **33.9 ms (29.5 fps)**. A first run used exactly 33.334 ms, which is 4 display frames at 120 Hz, and could have phase-locked the worker to vsync (`CANVAS_SPIKE_LOCKED=1` brings it back); the drifting period gave the same publish→paint numbers, so the tables below are from the drifting runs.

What is measured:
- **render: our paint closure**: render-thread time to walk the commands and record them in gpui's scene. It includes the spike's own timing (two `Instant::now()` a command, roughly 0.3–0.7 ms at 10k).
- **render: render() → paint end**: from our view's `render()` to the end of our paint. It adds layout and prepaint; our tree is two elements, so it is ≈ the line above.
- **worker publish → render paint**: from the worker's publish to the start of the paint that uses it.
- **input sent → painted**: from the input listener to the end of the first paint that shows it.
- **of which …**: time per frame in each command kind. "Card text" is the per-card labels (the same strings every frame, so gpui's line cache is warm). "Header text" is the one header line, which shows the mouse position and so changes with every input.
- **Not measured:** GPU time; the rest of gpui's frame (Metal encode, present); other views' frame time; and the cost of the WASM call itself (the worker here is native Rust).

### A: whole scene visible (scaled to fit)

Cards: 142 at 1k (scale 1), 571 at 4k (scale ≈ 0.61), 1,428 at 10k (scale ≈ 0.24). At 10k the card labels fall below 4 px and are skipped, as a host would; all quads, paths and images are drawn.

| scene | metric | p50 ms | p95 ms | max ms |
|---|---|---|---|---|
| 1k (1,022 cmds) | render: our paint closure | 0.93 | 2.69 | 3.51 |
| 1k | render: render() → paint end | 0.96 | 2.87 | 3.69 |
| 1k | worker: build frame | 0.03 | 0.13 | 1.90 |
| 1k | worker publish → render paint | 0.06 | 0.26 | 0.32 |
| 1k | input sent → painted | 18.9 | 33.3 | 39.7 |
| 1k | of which fill / stroke / card text / path / image / header text | 0.08 / 0.08 / 0.20 / 0.31 / 0.01 / 0.21 | | |
| 4k (4,079 cmds) | render: our paint closure | **6.69** | **9.68** | 11.62 |
| 4k | render: render() → paint end | 6.82 | 9.83 | 11.92 |
| 4k | worker: build frame | 0.19 | 0.35 | 1.24 |
| 4k | worker publish → render paint | 0.15 | 0.25 | 0.62 |
| 4k | input sent → painted | 23.1 | 35.9 | 53.8 |
| 4k | of which fill / stroke / card text / path / image / header text | 0.90 / 0.85 / 1.92 / 2.51 / 0.14 / 0.21 | | |
| 10k (10,185 cmds) | render: our paint closure | **11.88** | **12.93** | 13.45 |
| 10k | render: render() → paint end | 11.95 | 12.99 | 13.54 |
| 10k | worker: build frame | 0.14 | 0.16 | 0.24 |
| 10k | worker publish → render paint | 0.09 | 0.10 | 0.19 |
| 10k | input sent → painted | 29.9 | 46.1 | 49.9 |
| 10k | of which fill / stroke / card text / path / image / header text | 3.13 / 2.79 / 0.03 / 5.16 / 0.38 / 0.20 | | |

Every size held 29.5 fps (the worker's rate) over ~295 frames with **0 dropped** worker frames. The 1k p95 is noisier than the 4k and 10k runs; that run probably shared the machine with something else.

### B: scale 1, most of the scene outside the clip (`CANVAS_SPIKE_NOFIT=1`)

About 340 cards are on screen (19 rows × 18 columns); the rest are clipped.

| scene | metric | p50 ms | p95 ms | max ms |
|---|---|---|---|---|
| 4k (4,079 cmds) | render: our paint closure | 2.53 | 2.82 | 6.41 |
| 4k | input sent → painted | 19.9 | 33.2 | 41.0 |
| 4k | of which fill / stroke / card text / path / image / header text | 0.28 / 0.27 / 0.64 / 1.03 / 0.04 / 0.20 | | |
| 10k (10,185 cmds) | render: our paint closure | 4.03 | 9.96 | 10.58 |
| 10k | input sent → painted | 21.5 | 35.5 | 55.4 |
| 10k | of which fill / stroke / card text / path / image / header text | 0.31 / 0.30 / 0.88 / 2.04 / 0.05 / 0.20 | | |

### What the numbers say

1. **The worker-to-render pipeline was cheap here.** Building 10k commands takes ~0.2 ms; publish→paint was ≤ 0.7 ms in every run, locked or drifting; nothing was dropped. The spike did not find out why paints follow publishes so closely, given that gpui draws on the display link. M5.2 should plan for up to one display frame (8.3 ms at 120 Hz) of extra delivery latency. Input→paint (19–30 ms p50, ≤ 55 ms max) is mostly waiting for the worker's next tick (half a tick, ~17 ms, on average), plus the paint. The host can cut it by up to one tick by also waking the worker when input arrives.
2. **Render-thread cost is the limit, and the cost per primitive grows with the scene.** Fill quads cost ~0.55 µs each at 1k, ~1.6 µs at 4k and ~2.2 µs at 10k (images follow the same curve), so 10× the commands take ~13× the time. The spike does not show the cause: total scene size, denser packing at smaller scales, gpui's scene ordering or the sprite atlas are all possible, and a run that varies one at a time would settle it. On a 120 Hz display, 4k visible commands (6.7 ms p50, 9.7 ms p95) already take most or all of a frame, and the canvas competes with terminals and the rest of the GUI for the same main thread.
3. **Clipping does not make paths or text free.** In run B, ~340 of 1,428 cards are on screen. Quads and images then average ~0.2 µs each, because gpui drops them early when they fall outside the content mask. Paths still average ~1.4 µs and labels ~0.6 µs. The spike builds the path (lyon tessellation in `PathBuilder::build`) and shapes the text (`shape_line`) before gpui sees the bounds, and a host would have to do the same, so the host must cull commands against the clip itself before it builds anything.
4. **Changing text is expensive; cached text is not.** The one header line that changes with input costs ~0.2 ms a frame on its own. A card label with the same string every frame costs ~1.4 µs at 1k (warm line cache), about 100× less. A module that redraws many changing strings each frame (counters, timestamps) would hit this hard. M5.2's benchmark should include changing labels, and the host may want to cap shaped-text per frame.
5. **gpui has no transform stack.** Quads, text and images can only be translated and uniformly scaled (the spike does it on the CPU); rotation and skew are only possible for paths. Clips are axis-aligned rectangles only, and nest through closures.
6. **Images must be uploaded once, and swizzled.** `RenderImage` is keyed by an id in gpui's sprite atlas, so sending pixels in each frame would re-upload them every frame. The spike registers images once and refers to them by id. gpui holds BGRA, so a host taking RGBA8 from modules swaps channels once per upload.

## Proposal for the M5.2 ADR

### Limits (host-enforced)

- At most **30 frames a second** per module, enforced by the host's worker loop; the render thread only draws the newest frame (intermediate frames dropped, as here).
- At most **2,048 commands a frame** by default (on this machine 1k visible ≈ 0.9 ms and 4k ≈ 6.7 ms, so 2k should be ~2–3 ms; not measured). A frame over the limit is truncated and the module gets a warning event. The number is a proposal; the user sets the canvas budgets after M5.2's first measurement (ADR 0014, spec §7).
- Frames are **immutable and shared** (`Arc`) between the worker and the render thread: no copy on the render thread.
- The host **culls** each draw command against the current clip before calling gpui (paths by their bounding box, text by its origin and an estimated extent).
- A module may send **"unchanged"** instead of a frame, and the host then skips its repaint entirely; a static canvas then costs nothing per frame.
- The host wakes the worker on input as well as on its tick (still at most 30 frames a second), to cut input→paint latency.

### Command set (v1)

Coordinates are logical pixels (f32) from the canvas's top-left, after the current transform. Colours are `0xRRGGBBAA`. The canvas's size comes in as an input event.

| Command | Fields | Notes |
|---|---|---|
| `save` / `restore` | — | push/pop transform and clip; unbalanced `restore` is ignored, missing ones are closed at frame end |
| `translate` | dx, dy | |
| `scale` | s | uniform only (no rotate/skew: gpui cannot rotate quads, text or images) |
| `clip-rect` | rect | intersects the clip; axis-aligned only |
| `fill-rect` | rect, color, radius | rounded corners |
| `stroke-rect` | rect, color, width, radius | |
| `text` | x, y, string, size, color, font (`ui` \| `mono`), weight (`normal` \| `bold`) | one line, top-left anchored; no wrapping (the module lays out) |
| `measure-text` (host call, not a command) | string, size, font → width, height | synchronous from the UI part, so modules can lay out text |
| `path` | path id **or** inline points, closed, fill color?, stroke (color, width)? | inline: polyline/polygon of ≤ 256 points |
| `define-path` (host call) | id, ops (`move`, `line`, `quad`, `cubic`, `arc`, `close`) | built and tessellated once by the host, drawn by id |
| `image` | image id, rect, corner radius, grayscale | |
| `define-image` (host call) | id, width, height, RGBA8 bytes (or PNG) | uploaded once (the host swizzles to BGRA); ≤ 4 MiB each, ≤ 16 MiB per module; `drop-image` frees it |
| `hit-region` | rect, region id, cursor (`default` \| `pointer` \| `text` \| `grab`) | gives the host what it needs for cursors and tooltips without a round trip; input events report the region id under the pointer |

Left out of v1: gradients (gpui has linear gradients for quads and paths; easy to add later), shadows, rotation, dashed strokes, rich text runs.

### Input event set (v1)

All positions are canvas-local logical pixels. Delivered in order, coalesced on the worker (consecutive moves and scrolls are merged when it falls behind), each tagged with the region id from `hit-region`, if any.

| Event | Fields |
|---|---|
| `resize` | width, height, scale factor |
| `pointer-move` | x, y, region, buttons held, modifiers |
| `pointer-down` / `pointer-up` | x, y, region, button (`left` \| `right` \| `middle`), click count, modifiers |
| `pointer-leave` | — |
| `scroll` | x, y, dx, dy (pixels; lines converted by the host), precise (trackpad) yes/no, modifiers |
| `key-down` / `key-up` | key (gpui key name), text (typed characters, if any), modifiers, repeat |
| `focus` / `blur` | — |

Keys follow spec §5: a focused canvas gets keys first, except the reserved set. Modifiers: shift, control, alt, cmd.

### Benchmark for M5.2 (no budget proposed; the user sets it)

Spec §7's "GUI frame time with one canvas at 30 fps" should use this spike's scene at 1k and 2k commands, both fully visible and mostly clipped, with and without labels that change every frame. It should measure render-thread time per frame, input→paint latency and the frame time of the rest of the window (a terminal pane next to the canvas), plus GPU frame time if `fleet-perf` can read it.

## Left open

- The WASM call cost (wit-bindgen marshalling of 4k commands a frame) is not measured here; the M5.2 UI-host work should measure it, and may want a flat binary command buffer instead of a WIT list of variants if it is high.
- Whether to move scene recording off the main thread: gpui records scenes on the main thread only, so the host can only cut the work (culling, id'd paths and images, "unchanged" frames), not move it.
