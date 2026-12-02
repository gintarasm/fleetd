//! Throwaway spike for the M5.2 module canvas (issue #295, ADR 0180).
//!
//! A worker thread (standing in for a module's UI part) builds draw-command
//! lists at most 30 times a second; the render thread draws only the latest
//! one with gpui's low-level paint API, and sends mouse, scroll and key input
//! back to the worker. Nothing in the real GUI uses this file.
//!
//! ```sh
//! cargo run -p fleet-gui --release --example canvas_spike            # interactive, 1k commands
//! cargo run -p fleet-gui --release --example canvas_spike -- 10000   # interactive, 10k commands
//! cargo run -p fleet-gui --release --example canvas_spike -- --bench # measure 1k and 10k, print, quit
//! ```
//!
//! Results are advisory and live in
//! `docs/superpowers/specs/2026-12-02-canvas-spike.md`, never in baselines.

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("canvas_spike is macOS-only (gpui)");
}

#[cfg(target_os = "macos")]
fn main() {
    spike::main();
}

#[cfg(target_os = "macos")]
mod spike {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    use gpui::{
        App, Application, Bounds, Context, Corners, FocusHandle, Font, Hsla, KeyDownEvent,
        MouseButton, MouseDownEvent, MouseMoveEvent, PathBuilder, Pixels, Render, RenderImage,
        ScrollWheelEvent, SharedString, TextRun, Window, WindowBounds, WindowOptions, canvas, div,
        font, point, prelude::*, px, size,
    };

    // ---------------------------------------------------------------------
    // The proposed command set (see the spike doc). Coordinates are logical
    // pixels relative to the canvas origin, after the current transform.
    // ---------------------------------------------------------------------

    #[derive(Clone, Copy, Debug)]
    pub struct Rgba(pub u32); // 0xRRGGBBAA

    impl Rgba {
        fn hsla(self) -> Hsla {
            gpui::rgba(self.0).into()
        }
    }

    #[derive(Clone, Copy, Debug)]
    pub struct Rect {
        pub x: f32,
        pub y: f32,
        pub w: f32,
        pub h: f32,
    }

    #[derive(Clone, Debug)]
    pub enum Cmd {
        /// Push the current transform and clip.
        Save,
        /// Pop to the last `Save`.
        Restore,
        Translate {
            dx: f32,
            dy: f32,
        },
        /// Uniform scale (gpui cannot rotate or skew quads, text or images).
        Scale {
            s: f32,
        },
        /// Intersect the clip with a rectangle.
        Clip {
            rect: Rect,
        },
        FillRect {
            rect: Rect,
            color: Rgba,
            radius: f32,
        },
        StrokeRect {
            rect: Rect,
            color: Rgba,
            width: f32,
            radius: f32,
        },
        /// One line of text, top-left anchored, monospace or the UI font.
        Text {
            x: f32,
            y: f32,
            size: f32,
            color: Rgba,
            mono: bool,
            text: SharedString,
        },
        /// Polyline or polygon; fill and/or stroke.
        Path {
            points: Vec<(f32, f32)>,
            closed: bool,
            fill: Option<Rgba>,
            stroke: Option<(Rgba, f32)>,
        },
        /// An image uploaded earlier with `define_image`, drawn into `rect`.
        Image {
            id: u32,
            rect: Rect,
        },
    }

    /// One frame from the worker.
    pub struct Frame {
        pub cmds: Vec<Cmd>,
        /// When the worker finished building it.
        pub built_at: Instant,
        pub build_time: Duration,
        /// The newest input the worker had applied, with its send time.
        pub input: Option<(u64, Instant)>,
    }

    #[derive(Clone, Debug)]
    pub enum Input {
        MouseMove { x: f32, y: f32 },
        MouseDown { x: f32, y: f32, button: u8 },
        Scroll { dx: f32, dy: f32 },
        Key { key: String, modifiers: u8 },
        Resize { w: f32, h: f32 },
    }

    struct Stamped {
        seq: u64,
        sent: Instant,
        input: Input,
    }

    /// Latest-frame mailbox: the worker overwrites, the render thread takes.
    /// Frames the render thread never took are counted as dropped.
    #[derive(Default)]
    struct Mailbox {
        frame: Mutex<Option<Arc<Frame>>>,
        dropped: std::sync::atomic::AtomicU64,
    }

    // ---------------------------------------------------------------------
    // Worker: a stand-in for a module's UI part.
    // ---------------------------------------------------------------------

    const FRAME: Duration = Duration::from_micros(33_334); // 30 fps cap

    fn worker(
        n: Arc<std::sync::atomic::AtomicUsize>,
        inputs: mpsc::Receiver<Stamped>,
        mailbox: Arc<Mailbox>,
        wake: async_channel::Sender<()>,
    ) {
        let start = Instant::now();
        let mut mouse = (0.0f32, 0.0f32);
        let mut pan = (0.0f32, 0.0f32);
        let mut last_input: Option<(u64, Instant)> = None;
        let mut clicks = 0u32;
        let mut last_key = String::new();
        let mut viewport = (1200.0f32, 800.0f32);
        let mut next = Instant::now();
        // A tick of exactly 33.334 ms is 4 display frames at 120 Hz, so the
        // worker phase-locks to vsync and publish → paint looks free. 33.9 ms
        // (29.5 fps) drifts across the vsync cycle, as a real module would.
        let period = if std::env::var_os("CANVAS_SPIKE_LOCKED").is_some() {
            FRAME
        } else {
            Duration::from_micros(33_900)
        };
        loop {
            // Drain input.
            loop {
                match inputs.try_recv() {
                    Ok(s) => {
                        last_input = Some((s.seq, s.sent));
                        match s.input {
                            Input::MouseMove { x, y } => mouse = (x, y),
                            Input::MouseDown { x, y, button } => {
                                mouse = (x, y);
                                clicks += 1;
                                last_key = format!("mouse{button}");
                            }
                            Input::Scroll { dx, dy } => {
                                pan.0 += dx;
                                pan.1 += dy;
                            }
                            Input::Key { key, modifiers } => {
                                last_key = format!("{key}+m{modifiers}")
                            }
                            Input::Resize { w, h } => viewport = (w, h),
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => return,
                }
            }
            let t0 = Instant::now();
            let count = n.load(std::sync::atomic::Ordering::Relaxed);
            let t = start.elapsed().as_secs_f32();
            let cmds = build_scene(count, t, mouse, pan, viewport, clicks, &last_key);
            let frame = Arc::new(Frame {
                cmds,
                built_at: Instant::now(),
                build_time: t0.elapsed(),
                input: last_input,
            });
            if mailbox.frame.lock().unwrap().replace(frame).is_some() {
                mailbox
                    .dropped
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            let _ = wake.try_send(());
            next += period;
            let now = Instant::now();
            if next > now {
                thread::sleep(next - now);
            } else {
                next = now;
            }
        }
    }

    /// A busy dashboard-like scene of roughly `n` draw commands: a grid of
    /// cards (rect + border + label + sparkline), some icons, clipped and
    /// transformed groups, and a cursor crosshair driven by input.
    fn build_scene(
        n: usize,
        t: f32,
        mouse: (f32, f32),
        pan: (f32, f32),
        viewport: (f32, f32),
        clicks: u32,
        last_key: &str,
    ) -> Vec<Cmd> {
        let mut cmds = Vec::with_capacity(n + 16);
        cmds.push(Cmd::FillRect {
            rect: Rect {
                x: 0.0,
                y: 0.0,
                w: viewport.0,
                h: viewport.1,
            },
            color: Rgba(0x1e1e2eff),
            radius: 0.0,
        });
        // A card is 6 commands: Save, Translate, FillRect, StrokeRect, Text, Path, (+Image every 8th) Restore.
        let cards = n / 7;
        let cols = ((viewport.0 / 64.0) as usize).max(1);
        cmds.push(Cmd::Save);
        cmds.push(Cmd::Clip {
            rect: Rect {
                x: 0.0,
                y: 24.0,
                w: viewport.0,
                h: viewport.1 - 24.0,
            },
        });
        cmds.push(Cmd::Translate {
            dx: pan.0,
            dy: pan.1 + 24.0,
        });
        // Scale the whole grid so 10k commands still fit on one screen.
        let rows = cards.div_ceil(cols).max(1) as f32;
        // `CANVAS_SPIKE_NOFIT=1` keeps scale 1, so most of a 10k scene lies
        // outside the clip (a scrolled canvas) and every label is shaped.
        let fit = if std::env::var_os("CANVAS_SPIKE_NOFIT").is_some() {
            1.0
        } else {
            ((viewport.1 - 24.0) / (rows * 40.0)).min(1.0)
        };
        cmds.push(Cmd::Scale { s: fit });
        for i in 0..cards {
            let (cx, cy) = ((i % cols) as f32 * 64.0, (i / cols) as f32 * 40.0);
            let phase = t * 2.0 + i as f32 * 0.13;
            let hot = (mouse.0 - pan.0 - cx * fit).abs() < 60.0 * fit
                && (mouse.1 - pan.1 - 24.0 - cy * fit).abs() < 40.0 * fit;
            cmds.push(Cmd::Save);
            cmds.push(Cmd::Translate { dx: cx, dy: cy });
            cmds.push(Cmd::FillRect {
                rect: Rect {
                    x: 2.0,
                    y: 2.0,
                    w: 60.0,
                    h: 36.0,
                },
                color: if hot {
                    Rgba(0x45475aff)
                } else {
                    Rgba(0x313244ff)
                },
                radius: 4.0,
            });
            cmds.push(Cmd::StrokeRect {
                rect: Rect {
                    x: 2.0,
                    y: 2.0,
                    w: 60.0,
                    h: 36.0,
                },
                color: Rgba(0x585b70ff),
                width: 1.0,
                radius: 4.0,
            });
            cmds.push(Cmd::Text {
                x: 6.0,
                y: 4.0,
                size: 10.0,
                color: Rgba(0xcdd6f4ff),
                mono: true,
                text: SharedString::from(format!("pod-{}", i % 512)),
            });
            let points = (0..8)
                .map(|k| {
                    (
                        6.0 + k as f32 * 7.0,
                        30.0 - 8.0 * ((phase + k as f32 * 0.7).sin() * 0.5 + 0.5),
                    )
                })
                .collect();
            cmds.push(Cmd::Path {
                points,
                closed: false,
                fill: None,
                stroke: Some((Rgba(0xa6e3a1ff), 1.0)),
            });
            if i % 8 == 0 {
                cmds.push(Cmd::Image {
                    id: 1,
                    rect: Rect {
                        x: 46.0,
                        y: 4.0,
                        w: 12.0,
                        h: 12.0,
                    },
                });
            }
            cmds.push(Cmd::Restore);
        }
        cmds.push(Cmd::Restore);
        // Header and cursor, in canvas coordinates.
        cmds.push(Cmd::FillRect {
            rect: Rect {
                x: 0.0,
                y: 0.0,
                w: viewport.0,
                h: 24.0,
            },
            color: Rgba(0x11111bff),
            radius: 0.0,
        });
        cmds.push(Cmd::Text {
            x: 8.0,
            y: 5.0,
            size: 12.0,
            color: Rgba(0xf9e2afff),
            mono: false,
            text: SharedString::from(format!(
                "{} cmds · mouse {:.0},{:.0} · clicks {clicks} · key {last_key:?} · scroll to pan",
                n, mouse.0, mouse.1
            )),
        });
        cmds.push(Cmd::Path {
            points: vec![(mouse.0 - 10.0, mouse.1), (mouse.0 + 10.0, mouse.1)],
            closed: false,
            fill: None,
            stroke: Some((Rgba(0xf38ba8ff), 1.5)),
        });
        cmds.push(Cmd::Path {
            points: vec![(mouse.0, mouse.1 - 10.0), (mouse.0, mouse.1 + 10.0)],
            closed: false,
            fill: None,
            stroke: Some((Rgba(0xf38ba8ff), 1.5)),
        });
        cmds
    }

    // ---------------------------------------------------------------------
    // Render side.
    // ---------------------------------------------------------------------

    #[derive(Clone, Copy)]
    struct Xf {
        dx: f32,
        dy: f32,
        s: f32,
    }

    impl Xf {
        fn pt(&self, x: f32, y: f32) -> gpui::Point<Pixels> {
            point(px(self.dx + x * self.s), px(self.dy + y * self.s))
        }
        fn rect(&self, r: Rect) -> Bounds<Pixels> {
            Bounds {
                origin: self.pt(r.x, r.y),
                size: size(px(r.w * self.s), px(r.h * self.s)),
            }
        }
    }

    /// Draws `cmds` into `bounds`. Clips nest through gpui's content-mask
    /// stack, which is closure-scoped, so `Save`/`Restore` is turned into
    /// recursion.
    fn paint_cmds(
        cmds: &[Cmd],
        xf: Xf,
        images: &[(u32, Arc<RenderImage>)],
        fonts: &(Font, Font),
        acc: &mut [f64; 6],
        window: &mut Window,
        cx: &mut App,
    ) -> usize {
        let mut xf = xf;
        let mut i = 0;
        while i < cmds.len() {
            let k0 = Instant::now();
            let kind = match &cmds[i] {
                Cmd::FillRect { .. } => Some(0),
                Cmd::StrokeRect { .. } => Some(1),
                Cmd::Text { mono: true, .. } => Some(2),
                Cmd::Text { mono: false, .. } => Some(5),
                Cmd::Path { .. } => Some(3),
                Cmd::Image { .. } => Some(4),
                _ => None,
            };
            match &cmds[i] {
                Cmd::Save => {
                    // Find the matching Restore and draw the group with its own state.
                    let mut depth = 0;
                    let mut j = i + 1;
                    while j < cmds.len() {
                        match cmds[j] {
                            Cmd::Save => depth += 1,
                            Cmd::Restore if depth == 0 => break,
                            Cmd::Restore => depth -= 1,
                            _ => {}
                        }
                        j += 1;
                    }
                    paint_cmds(&cmds[i + 1..j], xf, images, fonts, acc, window, cx);
                    i = j + 1;
                    continue;
                }
                Cmd::Restore => {}
                Cmd::Translate { dx, dy } => {
                    xf.dx += dx * xf.s;
                    xf.dy += dy * xf.s;
                }
                Cmd::Scale { s } => xf.s *= s,
                Cmd::Clip { rect } => {
                    let mask = gpui::ContentMask {
                        bounds: xf.rect(*rect),
                    };
                    window.with_content_mask(Some(mask), |window| {
                        paint_cmds(&cmds[i + 1..], xf, images, fonts, acc, window, cx)
                    });
                    return cmds.len();
                }
                Cmd::FillRect {
                    rect,
                    color,
                    radius,
                } => {
                    window.paint_quad(
                        gpui::fill(xf.rect(*rect), color.hsla()).corner_radii(px(radius * xf.s)),
                    );
                }
                Cmd::StrokeRect {
                    rect,
                    color,
                    width,
                    radius,
                } => {
                    window.paint_quad(gpui::quad(
                        xf.rect(*rect),
                        px(radius * xf.s),
                        gpui::transparent_black(),
                        px(width * xf.s),
                        color.hsla(),
                        gpui::BorderStyle::Solid,
                    ));
                }
                Cmd::Text {
                    x,
                    y,
                    size: fs,
                    color,
                    mono,
                    text,
                } => {
                    let fsz = px(fs * xf.s);
                    // Skip text too small to read; a real host would do the same.
                    if fs * xf.s >= 4.0 {
                        let run = TextRun {
                            len: text.len(),
                            font: if *mono {
                                fonts.0.clone()
                            } else {
                                fonts.1.clone()
                            },
                            color: color.hsla(),
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        };
                        let line = window
                            .text_system()
                            .shape_line(text.clone(), fsz, &[run], None);
                        let _ = line.paint(xf.pt(*x, *y), fsz * 1.2, window, cx);
                    }
                }
                Cmd::Path {
                    points,
                    closed,
                    fill,
                    stroke,
                } => {
                    if points.len() >= 2 {
                        if let Some(c) = fill {
                            let mut b = PathBuilder::fill();
                            b.move_to(xf.pt(points[0].0, points[0].1));
                            for p in &points[1..] {
                                b.line_to(xf.pt(p.0, p.1));
                            }
                            b.close();
                            if let Ok(path) = b.build() {
                                window.paint_path(path, c.hsla());
                            }
                        }
                        if let Some((c, w)) = stroke {
                            let mut b = PathBuilder::stroke(px((w * xf.s).max(0.5)));
                            b.move_to(xf.pt(points[0].0, points[0].1));
                            for p in &points[1..] {
                                b.line_to(xf.pt(p.0, p.1));
                            }
                            if *closed {
                                b.close();
                            }
                            if let Ok(path) = b.build() {
                                window.paint_path(path, c.hsla());
                            }
                        }
                    }
                }
                Cmd::Image { id, rect } => {
                    if let Some((_, img)) = images.iter().find(|(k, _)| k == id) {
                        let _ = window.paint_image(
                            xf.rect(*rect),
                            Corners::default(),
                            img.clone(),
                            0,
                            false,
                        );
                    }
                }
            }
            if let Some(k) = kind {
                acc[k] += k0.elapsed().as_secs_f64() * 1e3;
            }
            i += 1;
        }
        cmds.len()
    }

    fn checker_image() -> Arc<RenderImage> {
        // gpui's RenderImage holds BGRA, so the bytes are swizzled here; a
        // host taking RGBA8 from modules pays this once per upload.
        let img = image::RgbaImage::from_fn(16, 16, |x, y| {
            if (x / 4 + y / 4) % 2 == 0 {
                image::Rgba([0xaf, 0xe2, 0xf9, 0xff])
            } else {
                image::Rgba([0xfa, 0xb4, 0x89, 0xff])
            }
        });
        Arc::new(RenderImage::new(vec![image::Frame::new(img)]))
    }

    // --- measurements ---

    #[derive(Default)]
    struct Samples {
        paint: Vec<f64>, // ms in our paint closure (command translation + scene recording)
        render_total: Vec<f64>, // ms from render() start to paint end (layout + prepaint + paint)
        build: Vec<f64>, // ms the worker took to build the frame
        latency: Vec<f64>, // ms from worker publish to render-thread paint start
        input: Vec<f64>, // ms from input sent to first paint showing it
        painted_at: Vec<Instant>,
        by_kind: Vec<[f64; 6]>, // ms per frame: fill, stroke, card text, path, image, header text
    }

    impl Samples {
        fn clear(&mut self) {
            *self = Samples::default();
        }
    }

    fn pct(v: &[f64], p: f64) -> f64 {
        if v.is_empty() {
            return f64::NAN;
        }
        let mut s = v.to_vec();
        s.sort_by(|a, b| a.partial_cmp(b).unwrap());
        s[((s.len() - 1) as f64 * p).round() as usize]
    }

    struct BenchPlan {
        sizes: Vec<usize>,
        idx: usize,
        warmup_until: Instant,
        end_at: Instant,
        results: Vec<String>,
    }

    const WARMUP: Duration = Duration::from_secs(2);
    const MEASURE: Duration = Duration::from_secs(10);

    pub struct CanvasSpike {
        focus: FocusHandle,
        mailbox: Arc<Mailbox>,
        frame: Option<Arc<Frame>>,
        n: Arc<std::sync::atomic::AtomicUsize>,
        input_tx: mpsc::Sender<Stamped>,
        seq: u64,
        origin: Rc<Cell<gpui::Point<Pixels>>>,
        size: (f32, f32),
        images: Rc<Vec<(u32, Arc<RenderImage>)>>,
        fonts: Rc<(Font, Font)>,
        samples: Rc<RefCell<Samples>>,
        last_input_painted: Rc<Cell<u64>>,
        last_frame: Rc<Cell<usize>>,
        bench: Option<BenchPlan>,
        dropped_at_start: u64,
    }

    impl CanvasSpike {
        fn send(&mut self, input: Input) {
            self.seq += 1;
            let _ = self.input_tx.send(Stamped {
                seq: self.seq,
                sent: Instant::now(),
                input,
            });
        }

        fn local(&self, p: gpui::Point<Pixels>) -> (f32, f32) {
            let o = self.origin.get();
            (f32::from(p.x - o.x), f32::from(p.y - o.y))
        }

        fn mouse_move(&mut self, e: &MouseMoveEvent, _: &mut Window, _: &mut Context<Self>) {
            let (x, y) = self.local(e.position);
            self.send(Input::MouseMove { x, y });
        }

        fn mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, _: &mut Context<Self>) {
            window.focus(&self.focus);
            let (x, y) = self.local(e.position);
            let button = match e.button {
                MouseButton::Left => 0,
                MouseButton::Right => 1,
                _ => 2,
            };
            self.send(Input::MouseDown { x, y, button });
        }

        fn scroll(&mut self, e: &ScrollWheelEvent, _: &mut Window, _: &mut Context<Self>) {
            let d = e.delta.pixel_delta(px(16.0));
            self.send(Input::Scroll {
                dx: f32::from(d.x),
                dy: f32::from(d.y),
            });
        }

        fn key_down(&mut self, e: &KeyDownEvent, _: &mut Window, _: &mut Context<Self>) {
            let m = &e.keystroke.modifiers;
            let modifiers = (m.shift as u8)
                | (m.control as u8) << 1
                | (m.alt as u8) << 2
                | (m.platform as u8) << 3;
            self.send(Input::Key {
                key: e.keystroke.key.clone(),
                modifiers,
            });
        }

        /// Bench driver, run once per rendered frame.
        fn bench_tick(&mut self, cx: &mut Context<Self>) {
            let Some(plan) = self.bench.as_mut() else {
                return;
            };
            if plan.idx >= plan.sizes.len() {
                return;
            }
            let now = Instant::now();
            if now < plan.warmup_until {
                self.samples.borrow_mut().clear();
                self.dropped_at_start = self
                    .mailbox
                    .dropped
                    .load(std::sync::atomic::Ordering::Relaxed);
                return;
            }
            if now < plan.end_at {
                return;
            }
            let n = plan.sizes[plan.idx];
            let s = self.samples.borrow();
            let frames = s.painted_at.len();
            let fps = if frames > 1 {
                (frames - 1) as f64
                    / s.painted_at[frames - 1]
                        .duration_since(s.painted_at[0])
                        .as_secs_f64()
            } else {
                0.0
            };
            let dropped = self
                .mailbox
                .dropped
                .load(std::sync::atomic::Ordering::Relaxed)
                - self.dropped_at_start;
            let cmds = self.frame.as_ref().map(|f| f.cmds.len()).unwrap_or(0);
            let row = |name: &str, v: &[f64]| {
                format!(
                    "| {n} ({cmds} cmds) | {name} | {:.2} | {:.2} | {:.2} | {} |",
                    pct(v, 0.5),
                    pct(v, 0.95),
                    pct(v, 1.0),
                    v.len()
                )
            };
            plan.results
                .push(row("render: our paint closure", &s.paint));
            plan.results
                .push(row("render: render() → paint end", &s.render_total));
            plan.results.push(row("worker: build frame", &s.build));
            plan.results
                .push(row("worker publish → render paint", &s.latency));
            plan.results.push(row("input sent → painted", &s.input));
            for (k, name) in [
                "fill rect",
                "stroke rect",
                "card text (same strings)",
                "path",
                "image",
                "header text (changes)",
            ]
            .iter()
            .enumerate()
            {
                let v: Vec<f64> = s.by_kind.iter().map(|a| a[k]).collect();
                plan.results
                    .push(row(&format!("render: of which {name}"), &v));
            }
            plan.results.push(format!("| {n} ({cmds} cmds) | achieved fps {fps:.1}, frames {frames}, worker frames dropped {dropped} | | | | |"));
            drop(s);
            plan.idx += 1;
            if plan.idx == plan.sizes.len() {
                println!("| scene | metric | p50 ms | p95 ms | max ms | samples |");
                println!("|---|---|---|---|---|---|");
                for r in &plan.results {
                    println!("{r}");
                }
                cx.quit();
                return;
            }
            self.n
                .store(plan.sizes[plan.idx], std::sync::atomic::Ordering::Relaxed);
            plan.warmup_until = now + WARMUP;
            plan.end_at = now + WARMUP + MEASURE;
        }
    }

    impl Render for CanvasSpike {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let render_start = Instant::now();
            self.bench_tick(cx);
            if let Some(f) = self.mailbox.frame.lock().unwrap().take() {
                self.frame = Some(f);
            }
            let vp = window.viewport_size();
            let size = (f32::from(vp.width), f32::from(vp.height));
            if size != self.size {
                self.size = size;
                self.send(Input::Resize {
                    w: size.0,
                    h: size.1,
                });
            }
            let frame = self.frame.clone();
            let images = self.images.clone();
            let fonts = self.fonts.clone();
            let samples = self.samples.clone();
            let origin = self.origin.clone();
            let last_input_painted = self.last_input_painted.clone();
            let last_frame = self.last_frame.clone();
            div()
                .size_full()
                .track_focus(&self.focus)
                .on_key_down(cx.listener(Self::key_down))
                .on_mouse_move(cx.listener(Self::mouse_move))
                .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
                .on_mouse_down(MouseButton::Right, cx.listener(Self::mouse_down))
                .on_scroll_wheel(cx.listener(Self::scroll))
                .child(
                    canvas(
                        move |bounds, _, _| origin.set(bounds.origin),
                        move |bounds, (), window, cx| {
                            let Some(frame) = frame else { return };
                            let t0 = Instant::now();
                            let mut acc = [0.0; 6];
                            let mask = gpui::ContentMask { bounds };
                            window.with_content_mask(Some(mask), |window| {
                                paint_cmds(
                                    &frame.cmds,
                                    Xf {
                                        dx: f32::from(bounds.origin.x),
                                        dy: f32::from(bounds.origin.y),
                                        s: 1.0,
                                    },
                                    &images,
                                    &fonts,
                                    &mut acc,
                                    window,
                                    cx,
                                );
                            });
                            let t1 = Instant::now();
                            let mut s = samples.borrow_mut();
                            // Only count frames the worker produced since the last paint.
                            let id = Arc::as_ptr(&frame) as usize;
                            if last_frame.replace(id) != id {
                                s.paint.push((t1 - t0).as_secs_f64() * 1e3);
                                s.render_total.push((t1 - render_start).as_secs_f64() * 1e3);
                                s.build.push(frame.build_time.as_secs_f64() * 1e3);
                                s.latency.push(
                                    t0.saturating_duration_since(frame.built_at).as_secs_f64()
                                        * 1e3,
                                );
                                s.painted_at.push(t1);
                                s.by_kind.push(acc);
                                if let Some((seq, sent)) = frame.input
                                    && seq > last_input_painted.get()
                                {
                                    last_input_painted.set(seq);
                                    s.input.push((t1 - sent).as_secs_f64() * 1e3);
                                }
                            }
                        },
                    )
                    .size_full(),
                )
        }
    }

    pub fn main() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let bench = args.iter().any(|a| a == "--bench");
        let n: usize = args.iter().find_map(|a| a.parse().ok()).unwrap_or(1000);

        Application::new().run(move |cx: &mut App| {
            let bounds = Bounds::centered(None, size(px(1200.), px(800.)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                move |window, cx| {
                    cx.new(|cx| {
                        let sizes = if bench {
                            vec![1000, 4000, 10_000]
                        } else {
                            vec![n]
                        };
                        let n = Arc::new(std::sync::atomic::AtomicUsize::new(sizes[0]));
                        let mailbox = Arc::new(Mailbox::default());
                        let (input_tx, input_rx) = mpsc::channel();
                        let (wake_tx, wake_rx) = async_channel::bounded(1);
                        {
                            let (n, mailbox) = (n.clone(), mailbox.clone());
                            thread::Builder::new()
                                .name("canvas-worker".into())
                                .spawn(move || worker(n, input_rx, mailbox, wake_tx))
                                .unwrap();
                        }
                        // Repaint when the worker publishes; frames published
                        // between two repaints overwrite each other.
                        cx.spawn(async move |this, cx| {
                            while wake_rx.recv().await.is_ok() {
                                if this.update(cx, |_, cx| cx.notify()).is_err() {
                                    break;
                                }
                            }
                        })
                        .detach();
                        // Synthetic input in bench mode, every 50 ms, to measure input → paint.
                        if bench {
                            cx.spawn(async move |this, cx| {
                                let mut k = 0f32;
                                loop {
                                    gpui::Timer::after(Duration::from_millis(50)).await;
                                    k += 1.0;
                                    let r = this.update(cx, |this: &mut CanvasSpike, _| {
                                        this.send(Input::MouseMove {
                                            x: 300.0 + (k * 0.3).sin() * 200.0,
                                            y: 300.0,
                                        })
                                    });
                                    if r.is_err() {
                                        break;
                                    }
                                }
                            })
                            .detach();
                        }
                        let focus = cx.focus_handle();
                        window.focus(&focus);
                        let now = Instant::now();
                        CanvasSpike {
                            focus,
                            mailbox,
                            frame: None,
                            n,
                            input_tx,
                            seq: 0,
                            origin: Rc::new(Cell::new(point(px(0.), px(0.)))),
                            size: (0.0, 0.0),
                            images: Rc::new(vec![(1, checker_image())]),
                            fonts: Rc::new((font("Menlo"), font(".SystemUIFont"))),
                            samples: Rc::default(),
                            last_input_painted: Rc::default(),
                            last_frame: Rc::default(),
                            bench: bench.then(|| BenchPlan {
                                sizes,
                                idx: 0,
                                warmup_until: now + WARMUP,
                                end_at: now + WARMUP + MEASURE,
                                results: Vec::new(),
                            }),
                            dropped_at_start: 0,
                        }
                    })
                },
            )
            .unwrap();
            cx.activate(true);
        });
    }
}
