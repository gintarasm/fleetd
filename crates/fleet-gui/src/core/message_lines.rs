//! Message lines in the graph (spec §7, ADRs 0089, 0106 and 0164): which
//! recent agent-to-agent messages are drawn, how faded, along which path,
//! and which one the pointer is on. Gpui-free; the view paints the routes
//! in the edges `canvas` pass.
//!
//! **One line per pair (ADR 0164).** Both directions of a pair are one
//! line, with an arrowhead at each end that received a message in the
//! window and a count badge.
//!
//! - **Parent and child** are already joined by a tree edge, so they draw
//!   no line of their own: the pair *lights* its own branch of that edge
//!   (from where its trunk segment starts to the child's border), in the
//!   accent colour. The trunk above that, shared with earlier siblings,
//!   stays grey.
//! - **Every other pair** gets a smooth curve, routed through the layout's
//!   free channels as ADR 0106 describes (lanes off the middle of a column
//!   gap, where the tree's elbows run; row gaps to pass a column) and then
//!   rounded: each corner becomes a cubic that stays inside the column gap,
//!   so the curve never enters a card and never reads as a tree edge.
//!
//! The lines never feed back into the layout: they read card rectangles
//! and tree edges and nothing else. Routes are computed again only when
//! the layout or the set of drawn pairs changes ([`RouteCache`]).

use std::collections::HashMap;

use super::graph_layout::metrics::{CARD_H, CARD_W, COL_GAP, ROW_GAP};
use super::graph_layout::{GraphLayout, intersects};
use super::layout::Rect;

/// A message draws a line for this long.
pub const WINDOW_MS: i64 = 5 * 60_000;
/// At most this many lines are drawn (the newest pairs, both directions of
/// a pair being one line).
pub const MAX_LINES: usize = 24;
/// Fade steps: lines of one step share one path (one `paint_path`).
pub const STEPS: usize = 3;
/// Barbs of the arrowhead, in world units.
const BARB: f32 = 7.0;
/// A line is under the pointer within this many screen pixels.
pub const HIT_PX: f32 = 5.0;
/// Lanes in a column gap: offsets from its middle (the tree's elbows).
const COL_LANES: [f32; 8] = [6.0, -6.0, 9.0, -9.0, 12.0, -12.0, 15.0, -15.0];
/// Lanes in a row gap: offsets from its middle.
const ROW_LANES: [f32; 5] = [0.0, -2.5, 2.5, -4.5, 4.5];
/// Ports on a card side: offsets from its middle (where tree edges attach).
const PORTS: [f32; 8] = [14.0, -14.0, 22.0, -22.0, 30.0, -30.0, 36.0, -36.0];
/// The largest corner of a curve, in world units.
const ROUND: f32 = 40.0;
/// A cubic's control points sit this far along its corner's sides (a
/// quarter circle's).
const KAPPA: f32 = 0.5523;
/// A curve keeps this far from a card's border inside a column gap.
const CLEAR: f32 = 1.0;
/// A count badge sits this far from the child's border on a lit edge.
const BADGE_IN: f32 = COL_GAP / 4.0;

/// What a message is (the kinds that draw a line, ADR 0089).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Kind {
    #[default]
    Message,
    Question,
    Answer,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Message => "message",
            Kind::Question => "question",
            Kind::Answer => "answer",
        }
    }
}

/// One message as the GUI learns it: who wrote to whom, what and when.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Edge {
    pub id: u64,
    pub from: u64,
    pub to: u64,
    pub kind: Kind,
    pub at_ms: i64,
}

/// An unordered pair worth a line: `a < b`, its newest message in the
/// window, how many it sent in the window (both directions), and which
/// ends received one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pair {
    pub a: u64,
    pub b: u64,
    /// The newest message's sender and recipient.
    pub from: u64,
    pub to: u64,
    /// Fade step of the newest message (0 newest … [`STEPS`]` - 1`).
    pub step: usize,
    pub kind: Kind,
    pub at_ms: i64,
    /// Messages in the window, both directions.
    pub count: usize,
    /// `a` received one in the window (an arrowhead at `a`'s end).
    pub to_a: bool,
    /// `b` received one in the window.
    pub to_b: bool,
}

impl Pair {
    /// The pair `(a, b)`, `a < b`.
    pub fn key(&self) -> (u64, u64) {
        (self.a, self.b)
    }
}

/// `(from, to)` as an unordered pair key.
pub fn pair_key(from: u64, to: u64) -> (u64, u64) {
    (from.min(to), from.max(to))
}

/// The fade step of a message `age_ms` old: 0 while fresh, up to
/// [`STEPS`]` - 1` near the end of the window; `None` once expired (or from
/// the future by a clock slip: then it is fresh).
pub fn step_of(age_ms: i64) -> Option<usize> {
    if age_ms >= WINDOW_MS {
        return None;
    }
    let age = age_ms.max(0);
    Some((age as usize * STEPS / WINDOW_MS as usize).min(STEPS - 1))
}

/// The opacity of fade step `step`, for a base colour.
pub fn opacity_of(step: usize) -> f32 {
    [0.9, 0.55, 0.25][step.min(STEPS - 1)]
}

/// The pairs worth drawing: for each unordered pair its newest message
/// still in the window, the count in the window (both directions) and the
/// ends that received one; newest pairs first, at most [`MAX_LINES`],
/// between agents `shown` accepts. Self-messages draw nothing.
pub fn recent_pairs(edges: &[Edge], now_ms: i64, shown: &dyn Fn(u64) -> bool) -> Vec<Pair> {
    let mut live: Vec<&Edge> = edges
        .iter()
        .filter(|e| e.from != e.to && step_of(now_ms - e.at_ms).is_some())
        .filter(|e| shown(e.from) && shown(e.to))
        .collect();
    // Newest first (ids only grow), so the first of a pair is its newest.
    live.sort_by_key(|e| std::cmp::Reverse(e.id));
    let mut out: Vec<Pair> = Vec::new();
    let mut at: HashMap<(u64, u64), usize> = HashMap::new();
    for e in live {
        let (a, b) = pair_key(e.from, e.to);
        let i = *at.entry((a, b)).or_insert_with(|| {
            out.push(Pair {
                a,
                b,
                from: e.from,
                to: e.to,
                step: step_of(now_ms - e.at_ms).unwrap_or(0),
                kind: e.kind,
                at_ms: e.at_ms,
                count: 0,
                to_a: false,
                to_b: false,
            });
            out.len() - 1
        });
        let p = &mut out[i];
        p.count += 1;
        if e.to == a {
            p.to_a = true;
        } else {
            p.to_b = true;
        }
    }
    out.truncate(MAX_LINES);
    out
}

/// How a pair's line is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// Parent and child: their own branch of the tree edge, lit.
    LitEdge,
    /// Any other pair: a smooth curve of its own.
    Curve,
}

/// An arrowhead's two barbs, each from the tip.
pub type Arrow = [[(f32, f32); 2]; 2];

/// A pair's line in world space: a polyline from `a`'s end to `b`'s, an
/// arrowhead ready at each end (drawn for the ends that received a
/// message), and where its count badge goes.
#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    pub a: u64,
    pub b: u64,
    pub shape: Shape,
    pub points: Vec<(f32, f32)>,
    /// At `a`'s end, then at `b`'s.
    pub arrows: [Arrow; 2],
    /// The badge's centre.
    pub badge: (f32, f32),
    pub bounds: Rect,
}

impl Route {
    /// The straight pieces of the line (not the barbs).
    pub fn segments(&self) -> impl Iterator<Item = [(f32, f32); 2]> + '_ {
        self.points.windows(2).map(|w| [w[0], w[1]])
    }

    pub fn key(&self) -> (u64, u64) {
        (self.a, self.b)
    }
}

/// Hands out lanes (or ports) per key in turn, wrapping when a key runs
/// out.
#[derive(Default)]
struct Slots(HashMap<(u8, i64, i64), usize>);

impl Slots {
    fn take(&mut self, kind: u8, key: (f32, f32), of: &[f32]) -> f32 {
        let key = (kind, key.0.round() as i64, key.1.round() as i64);
        let n = self.0.entry(key).or_default();
        let v = of[*n % of.len()];
        *n += 1;
        v
    }
}

const COL_GAP_KEY: u8 = 0;
const ROW_GAP_KEY: u8 = 1;
const PORT_KEY: u8 = 2;

/// Routes every pair whose two cards the layout has, once per unordered
/// pair: a parent↔child pair lights its tree edge, any other pair gets a
/// curve. Lanes and ports are given out in `(a, b)` order, so the same set
/// of pairs always gets the same routes.
pub fn route_all(layout: &GraphLayout, pairs: &[(u64, u64)]) -> Vec<Route> {
    let mut sorted: Vec<(u64, u64)> = pairs.iter().map(|&(x, y)| pair_key(x, y)).collect();
    sorted.sort_unstable();
    sorted.dedup();
    // The tree edges by (parent, child), and each parent's elbows (the
    // child ends' heights, top to bottom).
    let tree: HashMap<(u64, u64), usize> = layout
        .edges
        .iter()
        .enumerate()
        .map(|(i, e)| ((e.parent, e.child), i))
        .collect();
    let mut elbows: HashMap<u64, Vec<f32>> = HashMap::new();
    for e in &layout.edges {
        elbows.entry(e.parent).or_default().push(e.points[3].1);
    }
    let mut slots = Slots::default();
    sorted
        .into_iter()
        .filter_map(|(a, b)| {
            let (ca, cb) = (layout.card(a)?, layout.card(b)?);
            if a == b {
                return None;
            }
            let edge = tree
                .get(&(a, b))
                .or_else(|| tree.get(&(b, a)))
                .map(|&i| &layout.edges[i]);
            Some(match edge {
                Some(e) => lit_edge(a, b, e, &elbows[&e.parent]),
                None => curve(a, b, &ca.rect, &cb.rect, &mut slots),
            })
        })
        .collect()
}

/// An arrowhead at `tip`, pointing along `dir` (a unit vector into the
/// card).
fn arrow(tip: (f32, f32), dir: (f32, f32)) -> Arrow {
    let back = (tip.0 - dir.0 * BARB, tip.1 - dir.1 * BARB);
    let side = (-dir.1 * BARB * 0.5, dir.0 * BARB * 0.5);
    [
        [tip, (back.0 + side.0, back.1 + side.1)],
        [tip, (back.0 - side.0, back.1 - side.1)],
    ]
}

/// The unit vector from `from` to `to`.
fn unit(from: (f32, f32), to: (f32, f32)) -> (f32, f32) {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let len = (dx * dx + dy * dy).sqrt().max(f32::EPSILON);
    (dx / len, dy / len)
}

fn bounds_of(points: &[(f32, f32)], arrows: &[Arrow; 2]) -> Rect {
    let barbs = arrows.iter().flatten().map(|b| &b[1]);
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in points.iter().chain(barbs) {
        (x0, y0, x1, y1) = (x0.min(p.0), y0.min(p.1), x1.max(p.0), y1.max(p.1));
    }
    Rect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    }
}

/// Arrowheads at both ends of `points`, pointing out of the line (into
/// the cards), along the directions the line arrives in.
fn end_arrows(points: &[(f32, f32)], first_dir: (f32, f32), last_dir: (f32, f32)) -> [Arrow; 2] {
    [
        arrow(points[0], first_dir),
        arrow(points[points.len() - 1], last_dir),
    ]
}

/// A parent↔child pair: its own branch of the tree edge. The edge runs
/// from the parent's right side along its trunk to the child's elbow and
/// into the child; the trunk above the previous sibling's elbow is shared
/// with that sibling, so the branch starts there (the first child's edge
/// is all its own, from the parent's border).
fn lit_edge(a: u64, b: u64, e: &super::graph_layout::Edge, elbows: &[f32]) -> Route {
    let [start, (mid, top), _, end] = e.points;
    let prev = elbows
        .iter()
        .copied()
        .filter(|&y| y < end.1 - 0.5)
        .fold(None, |m: Option<f32>, y| Some(m.map_or(y, |m| m.max(y))));
    // From the parent's end to the child's.
    let (mut points, parent_dir) = match prev {
        // The first child: a straight line (its elbow is level).
        None if (top - end.1).abs() < 0.5 => (vec![start, end], (-1.0, 0.0)),
        None => (vec![start, (mid, top), (mid, end.1), end], (-1.0, 0.0)),
        Some(y) => (vec![(mid, y), (mid, end.1), end], (0.0, -1.0)),
    };
    let badge = (end.0 - BADGE_IN, end.1);
    let mut arrows = [arrow(points[0], parent_dir), arrow(end, (1.0, 0.0))];
    if e.parent != a {
        // `a` is the child: its end comes first.
        points.reverse();
        arrows.reverse();
    }
    Route {
        a,
        b,
        shape: Shape::LitEdge,
        bounds: bounds_of(&points, &arrows),
        points,
        arrows,
        badge,
    }
}

/// The middle of the column gap right of `r` (`right`) or left of it.
fn gap_mid(r: &Rect, right: bool) -> f32 {
    if right {
        r.x + r.w + COL_GAP / 2.0
    } else {
        r.x - COL_GAP / 2.0
    }
}

/// A port on the side of `r` facing right (`right`) or left: one per line
/// using that side, in turn.
fn port(slots: &mut Slots, r: &Rect, right: bool) -> (f32, f32) {
    let x = if right { r.x + r.w } else { r.x };
    (x, r.y + r.h / 2.0 + slots.take(PORT_KEY, (x, r.y), &PORTS))
}

fn lane(slots: &mut Slots, mid: f32) -> f32 {
    mid + slots.take(COL_GAP_KEY, (mid, 0.0), &COL_LANES)
}

/// The orthogonal path through the free channels (ADR 0106) from `a`'s
/// side to `b`'s, and for each of its points the middle of the column gap
/// it lies in (every point but the two ends is on a lane).
fn channels(a: &Rect, b: &Rect, slots: &mut Slots) -> (Vec<(f32, f32)>, Vec<f32>) {
    // Columns: the band layout puts every column at the same x in every
    // box, so comparing x compares columns.
    let same = (a.x - b.x).abs() < 1.0;
    let rightward = b.x > a.x + 1.0;
    // Which side of each card faces the route, and the gap it opens on.
    // Same column: both use the gap on their right.
    let (a_right, b_right) = if same {
        (true, true)
    } else if rightward {
        (true, false)
    } else {
        (false, true)
    };
    let start = port(slots, a, a_right);
    let tip = port(slots, b, b_right);
    let (mid_a, mid_b) = (gap_mid(a, a_right), gap_mid(b, b_right));
    if (mid_a - mid_b).abs() < 1.0 {
        // One gap: down (or up) a lane in it.
        let x = lane(slots, mid_a);
        let points = vec![start, (x, start.1), (x, tip.1), tip];
        (points, vec![mid_a; 4])
    } else {
        // Across columns: along the row gap next to the recipient, on the
        // side the sender is.
        let (xa, xb) = (lane(slots, mid_a), lane(slots, mid_b));
        let gap = if start.1 < b.y {
            b.y - ROW_GAP / 2.0
        } else {
            b.y + b.h + ROW_GAP / 2.0
        };
        let y = gap + slots.take(ROW_GAP_KEY, (gap, 0.0), &ROW_LANES);
        let points = vec![start, (xa, start.1), (xa, y), (xb, y), (xb, tip.1), tip];
        (points, vec![mid_a, mid_a, mid_a, mid_b, mid_b, mid_b])
    }
}

/// Rounds the corners of an orthogonal path whose inner points all lie on
/// column-gap lanes (`mids[i]`: the middle of point `i`'s gap). Each corner
/// becomes a cubic inside the rectangle its two cut points span; its level
/// side is kept inside the column gap, which is free of cards from top to
/// bottom, so the curve never enters a card. An end piece may be cut to
/// its full length (the curve then leaves the card level), an inner piece
/// to half (it is shared by two corners).
fn smooth(points: &[(f32, f32)], mids: &[f32]) -> Vec<(f32, f32)> {
    let n = points.len();
    let len = |i: usize| {
        let (p, q) = (points[i], points[i + 1]);
        (q.0 - p.0).abs() + (q.1 - p.1).abs()
    };
    let room = |i: usize| {
        if i == 0 || i == n - 2 {
            len(i)
        } else {
            len(i) / 2.0
        }
    };
    let mut out = vec![points[0]];
    for i in 1..n - 1 {
        let (p, c, q) = (points[i - 1], points[i], points[i + 1]);
        let (din, dout) = (unit(p, c), unit(c, q));
        let (mut rin, mut rout) = (room(i - 1).min(ROUND), room(i).min(ROUND));
        // The level side stays in the gap.
        let half = COL_GAP / 2.0 - CLEAR;
        let gap_room = |d: f32| {
            if d > 0.0 {
                mids[i] + half - c.0
            } else {
                c.0 - (mids[i] - half)
            }
        };
        if din.1 == 0.0 {
            rin = rin.min(gap_room(-din.0));
        }
        if dout.1 == 0.0 {
            rout = rout.min(gap_room(dout.0));
        }
        if rin < 0.5 || rout < 0.5 || (din.0 * dout.0 + din.1 * dout.1).abs() > 0.99 {
            out.push(c);
            continue;
        }
        let s = (c.0 - din.0 * rin, c.1 - din.1 * rin);
        let e = (c.0 + dout.0 * rout, c.1 + dout.1 * rout);
        let c1 = (s.0 + din.0 * rin * KAPPA, s.1 + din.1 * rin * KAPPA);
        let c2 = (e.0 - dout.0 * rout * KAPPA, e.1 - dout.1 * rout * KAPPA);
        if out.last() != Some(&s) {
            out.push(s);
        }
        let steps = ((rin + rout) / 4.0).clamp(6.0, 20.0) as usize;
        for k in 1..=steps {
            let t = k as f32 / steps as f32;
            let u = 1.0 - t;
            let (w0, w1, w2, w3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            out.push((
                w0 * s.0 + w1 * c1.0 + w2 * c2.0 + w3 * e.0,
                w0 * s.1 + w1 * c1.1 + w2 * c2.1 + w3 * e.1,
            ));
        }
    }
    if out.last() != Some(&points[n - 1]) {
        out.push(points[n - 1]);
    }
    out
}

/// The point halfway along a polyline.
fn halfway(points: &[(f32, f32)]) -> (f32, f32) {
    let d = |p: (f32, f32), q: (f32, f32)| ((q.0 - p.0).powi(2) + (q.1 - p.1).powi(2)).sqrt();
    let total: f32 = points.windows(2).map(|w| d(w[0], w[1])).sum();
    let mut left = total / 2.0;
    for w in points.windows(2) {
        let l = d(w[0], w[1]);
        if l >= left && l > 0.0 {
            let t = left / l;
            return (
                w[0].0 + (w[1].0 - w[0].0) * t,
                w[0].1 + (w[1].1 - w[0].1) * t,
            );
        }
        left -= l;
    }
    points[points.len() - 1]
}

/// Any other pair: a curve of its own from `a`'s side to `b`'s.
fn curve(a: u64, b: u64, ra: &Rect, rb: &Rect, slots: &mut Slots) -> Route {
    let (orth, mids) = channels(ra, rb, slots);
    let n = orth.len();
    // The ends are level; the arrowheads point into the cards.
    let arrows = end_arrows(
        &orth,
        unit(orth[1], orth[0]),
        unit(orth[n - 2], orth[n - 1]),
    );
    let points = smooth(&orth, &mids);
    Route {
        a,
        b,
        shape: Shape::Curve,
        bounds: bounds_of(&points, &arrows),
        badge: halfway(&points),
        points,
        arrows,
    }
}

/// Routes, kept until the layout or the set of drawn pairs changes: a frame
/// with neither change costs one comparison.
#[derive(Default)]
pub struct RouteCache {
    key: Option<(usize, Vec<(u64, u64)>)>,
    routes: Vec<Route>,
}

impl RouteCache {
    /// The routes for `pairs` over the layout numbered `generation` (a
    /// number that changes whenever the layout does).
    pub fn get(&mut self, generation: usize, layout: &GraphLayout, pairs: &[Pair]) -> &[Route] {
        let mut ids: Vec<(u64, u64)> = pairs.iter().map(Pair::key).collect();
        ids.sort_unstable();
        let key = (generation, ids);
        if self.key.as_ref() != Some(&key) {
            self.routes = route_all(layout, &key.1);
            self.key = Some(key);
        }
        &self.routes
    }

    /// The routes as last computed.
    pub fn routes(&self) -> &[Route] {
        &self.routes
    }

    pub fn clear(&mut self) {
        self.key = None;
        self.routes.clear();
    }
}

/// The routes that touch `view` (world space): culled like the cards.
pub fn in_view<'a>(routes: &'a [Route], view: &'a Rect) -> impl Iterator<Item = &'a Route> {
    routes.iter().filter(move |r| intersects(&r.bounds, view))
}

fn dist_to_segment(p: (f32, f32), s: [(f32, f32); 2]) -> f32 {
    let (a, b) = (s[0], s[1]);
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 == 0.0 {
        0.0
    } else {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0)
    };
    let (qx, qy) = (a.0 + t * dx, a.1 + t * dy);
    ((p.0 - qx).powi(2) + (p.1 - qy).powi(2)).sqrt()
}

fn inside(p: (f32, f32), r: &Rect) -> bool {
    p.0 > r.x && p.0 < r.x + r.w && p.1 > r.y && p.1 < r.y + r.h
}

/// What the pointer at `p` (world) is over: a card, else the nearest line
/// (a curve or a lit edge) within `tolerance` (world units: [`HIT_PX`] over
/// the zoom). A card always wins, so hovering a card never hovers a line
/// and the reverse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hover {
    Card(u64),
    /// A pair's line: `a < b`.
    Line {
        a: u64,
        b: u64,
    },
}

pub fn hover_at(
    layout: &GraphLayout,
    routes: &[Route],
    p: (f32, f32),
    tolerance: f32,
) -> Option<Hover> {
    let probe = Rect {
        x: p.0,
        y: p.1,
        w: 0.0,
        h: 0.0,
    };
    if let Some(c) = layout.cards_in(&probe).find(|c| inside(p, &c.rect)) {
        return Some(Hover::Card(c.id));
    }
    routes
        .iter()
        .filter_map(|r| {
            let d = r
                .segments()
                .map(|s| dist_to_segment(p, s))
                .fold(f32::MAX, f32::min);
            (d <= tolerance).then_some((d, r))
        })
        .min_by(|x, y| x.0.total_cmp(&y.0))
        .map(|(_, r)| Hover::Line { a: r.a, b: r.b })
}

/// How long ago, for a tooltip: "just now", "1 min ago", "4 min ago".
pub fn age_label(age_ms: i64) -> String {
    match age_ms.max(0) / 60_000 {
        0 => "just now".to_owned(),
        m => format!("{m} min ago"),
    }
}

/// The tooltip of a hovered line, about its newest message: `ui2-167 →
/// fleetd-wolf · message · 2 min ago`, and `· 3 in 5 min` when the pair
/// sent several (both directions). `name` names an agent.
pub fn tooltip(name: &dyn Fn(u64) -> String, pair: &Pair, now_ms: i64) -> String {
    let mut s = format!(
        "{} → {} · {} · {}",
        name(pair.from),
        name(pair.to),
        pair.kind.label(),
        age_label(now_ms - pair.at_ms)
    );
    if pair.count > 1 {
        s.push_str(&format!(" · {} in 5 min", pair.count));
    }
    s
}

/// Card sizes the routing relies on (a column gap fits the lanes, a card
/// side fits the ports).
const _: () = {
    assert!(COL_LANES[7].abs() + BARB < COL_GAP / 2.0);
    assert!(PORTS[7].abs() < CARD_H / 2.0);
    assert!(ROW_LANES[4].abs() < ROW_GAP / 2.0);
    assert!(CARD_W > 0.0);
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::graph::tree_by_id;
    use crate::core::graph_layout::{Card, LayoutInput, layout};
    use std::collections::HashSet;

    fn e(id: u64, from: u64, to: u64, at_ms: i64) -> Edge {
        Edge {
            id,
            from,
            to,
            kind: Kind::Message,
            at_ms,
        }
    }

    fn lay(nodes: &[(u64, Option<u64>)], project: &dyn Fn(u64) -> String) -> GraphLayout {
        let forest = tree_by_id(nodes.iter().copied());
        let collapsed = HashSet::new();
        let roots: HashMap<u64, u64> = nodes.iter().map(|n| (n.0, forest.root_of(n.0))).collect();
        let by_root = |id: u64| project(roots[&id]);
        layout(&LayoutInput {
            forest: &forest,
            machine: "This Mac",
            project: &by_root,
            collapsed: &collapsed,
            shown: None,
        })
    }

    /// The issue's tree: a parent with six children (some with their own
    /// children), a second root, and a tree in another project.
    fn fleet() -> GraphLayout {
        lay(
            &[
                (1, None),
                (2, Some(1)),
                (3, Some(1)),
                (4, Some(1)),
                (5, Some(1)),
                (6, Some(1)),
                (7, Some(1)),
                (8, Some(2)),
                (9, Some(2)),
                (10, Some(4)),
                (11, Some(10)),
                (12, None),
                (13, Some(12)),
                (20, None),
                (21, Some(20)),
                (22, Some(21)),
            ],
            &|root| if root == 20 { "b".into() } else { "a".into() },
        )
    }

    /// Whether segment `s` passes through the inside of `r` (touching its
    /// border does not count). Conservative for a slanted piece: its
    /// bounding box must stay out.
    fn crosses(s: [(f32, f32); 2], r: &Rect) -> bool {
        let eps = 0.01;
        let (x0, x1) = (s[0].0.min(s[1].0), s[0].0.max(s[1].0));
        let (y0, y1) = (s[0].1.min(s[1].1), s[0].1.max(s[1].1));
        x1 > r.x + eps && x0 < r.x + r.w - eps && y1 > r.y + eps && y0 < r.y + r.h - eps
    }

    fn assert_clear(l: &GraphLayout, pairs: &[(u64, u64)]) {
        let routes = route_all(l, pairs);
        let distinct: HashSet<(u64, u64)> = pairs.iter().map(|&(a, b)| pair_key(a, b)).collect();
        assert_eq!(routes.len(), distinct.len());
        for r in &routes {
            for s in r.segments().chain(r.arrows.iter().flatten().copied()) {
                for c in &l.cards {
                    assert!(
                        !crosses(s, &c.rect),
                        "{}–{}: {s:?} crosses card {}",
                        r.a,
                        r.b,
                        c.id
                    );
                }
            }
        }
    }

    fn card(l: &GraphLayout, id: u64) -> &Card {
        l.card(id).unwrap()
    }

    fn tree_edge(l: &GraphLayout, child: u64) -> &crate::core::graph_layout::Edge {
        l.edges.iter().find(|e| e.child == child).unwrap()
    }

    /// Whether `p` lies on the polyline `pts` (within 0.01).
    fn on(pts: &[(f32, f32)], p: (f32, f32)) -> bool {
        pts.windows(2)
            .any(|w| dist_to_segment(p, [w[0], w[1]]) < 0.01)
    }

    #[test]
    fn a_parent_child_pair_lights_its_tree_edge_and_routes_nothing_of_its_own() {
        let l = fleet();
        for pair in [(1, 7), (7, 1)] {
            let routes = route_all(&l, &[pair]);
            assert_eq!(routes.len(), 1);
            let r = &routes[0];
            assert_eq!((r.a, r.b, r.shape), (1, 7, Shape::LitEdge));
            // Every piece lies on the tree edge.
            let tree = tree_edge(&l, 7).points;
            for p in &r.points {
                assert!(on(&tree, *p), "{p:?} off the tree edge {tree:?}");
            }
            // It ends on the child's border, at the edge's end.
            assert_eq!(*r.points.last().unwrap(), tree[3]);
            // The arrow at the child's end points into the child.
            let child = r.arrows[1];
            assert!(child.iter().all(|b| b[0] == tree[3] && b[1].0 < tree[3].0));
        }
        // A grandchild and its parent, and a pair in another project.
        for (p, c) in [(10, 11), (21, 22)] {
            assert_eq!(route_all(&l, &[(c, p)])[0].shape, Shape::LitEdge);
        }
    }

    #[test]
    fn a_lit_edge_lights_only_its_own_branch_of_the_trunk() {
        let l = fleet();
        // 7 is the last of six children: its branch starts at 6's elbow;
        // the trunk above it is shared and stays grey.
        let r = &route_all(&l, &[(1, 7)])[0];
        let above = tree_edge(&l, 6).points[3].1;
        assert!(r.points.iter().all(|p| p.1 >= above - 0.01));
        assert_eq!(r.points[0].1, above);
        // The arrow at the parent's end points up the trunk.
        assert!(r.arrows[0].iter().all(|b| b[1].1 > b[0].1));
        // The first child's edge is all its own: from the parent's border.
        let r = &route_all(&l, &[(2, 1)])[0];
        let p = card(&l, 1).rect;
        assert_eq!(r.points[0].0, p.x + p.w);
        assert_eq!(r.points.len(), 2, "a level edge: {:?}", r.points);
        assert!(
            r.arrows[0].iter().all(|b| b[1].0 > b[0].0),
            "into the parent"
        );
    }

    #[test]
    fn a_lit_edge_is_badged_near_the_child() {
        let l = fleet();
        let r = &route_all(&l, &[(1, 5)])[0];
        let end = tree_edge(&l, 5).points[3];
        assert_eq!(r.badge, (end.0 - BADGE_IN, end.1));
        assert!(on(&r.points, r.badge));
    }

    #[test]
    fn a_non_tree_pair_gets_one_curve_for_both_directions() {
        let now = 1_000_000;
        let l = fleet();
        let edges = [e(1, 2, 7, now - 3_000), e(2, 7, 2, now - 2_000)];
        let pairs = recent_pairs(&edges, now, &|_| true);
        assert_eq!(pairs.len(), 1);
        let p = pairs[0];
        assert_eq!((p.a, p.b, p.to_a, p.to_b, p.count), (2, 7, true, true, 2));
        assert_eq!((p.from, p.to), (7, 2), "the newest message");
        let keys: Vec<(u64, u64)> = pairs.iter().map(Pair::key).collect();
        let routes = route_all(&l, &keys);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].shape, Shape::Curve);
        // Asking for both directions still routes one line.
        assert_eq!(route_all(&l, &[(2, 7), (7, 2)]).len(), 1);
    }

    #[test]
    fn arrows_go_to_the_ends_that_received() {
        let now = 1_000_000;
        // Only 7 → 2: the arrowhead at 2 (a), none at 7.
        let p = recent_pairs(&[e(1, 7, 2, now)], now, &|_| true)[0];
        assert_eq!((p.a, p.b, p.to_a, p.to_b), (2, 7, true, false));
        let p = recent_pairs(&[e(1, 2, 7, now)], now, &|_| true)[0];
        assert_eq!((p.to_a, p.to_b), (false, true));
    }

    #[test]
    fn counts_aggregate_per_pair() {
        let now = 1_000_000;
        let edges = [
            e(1, 1, 2, now - 200_000),
            e(2, 1, 2, now - 1_000),
            e(3, 2, 1, now - 2_000),
            e(4, 3, 1, now - WINDOW_MS - 1),
            e(5, 4, 4, now),
            e(6, 3, 5, now - 500),
        ];
        let got = recent_pairs(&edges, now, &|_| true);
        let keys: Vec<((u64, u64), usize)> = got.iter().map(|p| (p.key(), p.count)).collect();
        // The expired and the self-message are gone; newest pair first.
        assert_eq!(keys, [((3, 5), 1), ((1, 2), 3)]);
        // The newest of the pair is the newest id (2 → 1).
        assert_eq!(got[1].at_ms, now - 2_000, "the newest one's time");
        assert_eq!((got[1].from, got[1].to), (2, 1));
        assert!(got[1].to_a && got[1].to_b);
        assert_eq!(got[1].step, 0);
    }

    /// Every pair of the fleet: tree pairs light, the rest curve, and no
    /// line enters a card.
    fn all_pairs(l: &GraphLayout) -> Vec<(u64, u64)> {
        let ids: Vec<u64> = l.cards.iter().map(|c| c.id).collect();
        ids.iter()
            .flat_map(|&a| ids.iter().map(move |&b| (a, b)))
            .filter(|(a, b)| a != b)
            .collect()
    }

    #[test]
    fn siblings_curve_around_the_cards_between_them() {
        let l = fleet();
        assert_clear(&l, &[(7, 2), (3, 5)]);
    }

    #[test]
    fn cousins_and_other_trees_curve_around_cards() {
        let l = fleet();
        assert_clear(&l, &[(8, 10), (9, 13), (11, 12), (11, 1), (8, 1)]);
    }

    #[test]
    fn cross_project_pairs_curve_around_cards() {
        let l = fleet();
        assert_clear(&l, &[(22, 7), (21, 1), (20, 11)]);
    }

    #[test]
    fn every_pair_of_the_fleet_routes_clear_at_once() {
        let l = fleet();
        let pairs = all_pairs(&l);
        assert_clear(&l, &pairs);
        let routes = route_all(&l, &pairs);
        let lit = routes.iter().filter(|r| r.shape == Shape::LitEdge).count();
        assert_eq!(lit, l.edges.len(), "one lit edge per tree edge");
    }

    #[test]
    fn curves_have_no_square_corners() {
        // It must never read as a tree edge (whose elbows are square):
        // consecutive pieces turn by less than 45°.
        let l = fleet();
        for r in route_all(&l, &all_pairs(&l))
            .iter()
            .filter(|r| r.shape == Shape::Curve)
        {
            for w in r.points.windows(3) {
                let (u, v) = (unit(w[0], w[1]), unit(w[1], w[2]));
                let cos = u.0 * v.0 + u.1 * v.1;
                assert!(cos > 0.7, "{}–{} turns sharply at {:?}", r.a, r.b, w[1]);
            }
        }
    }

    #[test]
    fn a_curve_leaves_and_enters_by_the_sides_facing_the_route() {
        let l = fleet();
        // 8 (column 2) and 13 (column 1): out of 8's left side, into 13's
        // right side, both ends level, the arrowheads pointing into the
        // cards.
        let r = &route_all(&l, &[(13, 8)])[0];
        assert_eq!((r.a, r.b), (8, 13));
        let (c8, c13) = (card(&l, 8).rect, card(&l, 13).rect);
        let (start, tip) = (r.points[0], *r.points.last().unwrap());
        assert_eq!(start.0, c8.x);
        assert!(start.1 > c8.y && start.1 < c8.y + c8.h);
        assert_eq!(tip.0, c13.x + c13.w);
        assert!(tip.1 > c13.y && tip.1 < c13.y + c13.h);
        assert!(
            r.arrows[0]
                .iter()
                .all(|b| b[0] == start && b[1].0 < start.0)
        );
        assert!(r.arrows[1].iter().all(|b| b[0] == tip && b[1].0 > tip.0));
    }

    #[test]
    fn curves_keep_off_the_tree_edges() {
        let l = fleet();
        let routes = route_all(&l, &[(2, 7), (11, 1), (8, 13), (22, 7)]);
        for r in &routes {
            for s in r.segments() {
                for t in &l.edges {
                    for w in t.points.windows(2) {
                        // Parallel and on the same line (within 3 units),
                        // overlapping: running along a tree edge.
                        let vertical = s[0].0 == s[1].0 && w[0].0 == w[1].0;
                        let level = s[0].1 == s[1].1 && w[0].1 == w[1].1;
                        let along = if vertical {
                            (s[0].0 - w[0].0).abs() < 3.0
                                && s[0].1.max(s[1].1) > w[0].1.min(w[1].1)
                                && s[0].1.min(s[1].1) < w[0].1.max(w[1].1)
                        } else if level {
                            (s[0].1 - w[0].1).abs() < 3.0
                                && s[0].0.max(s[1].0) > w[0].0.min(w[1].0)
                                && s[0].0.min(s[1].0) < w[0].0.max(w[1].0)
                        } else {
                            false
                        };
                        assert!(!along, "{}–{} {s:?} along tree {w:?}", r.a, r.b);
                    }
                }
            }
        }
    }

    #[test]
    fn curves_sharing_a_card_side_get_separate_ports() {
        let l = fleet();
        // Three siblings above 7 write to it: all on 7's right side.
        let routes = route_all(&l, &[(2, 7), (3, 7), (5, 7)]);
        let tips: HashSet<i64> = routes
            .iter()
            .map(|r| r.points.last().unwrap().1 as i64)
            .collect();
        assert_eq!(tips.len(), 3);
        // And their runs down the gap are apart (the badge is halfway,
        // on the run).
        let runs: HashSet<i64> = routes.iter().map(|r| (r.badge.0 * 10.0) as i64).collect();
        assert_eq!(runs.len(), 3);
    }

    #[test]
    fn routes_are_the_same_whatever_the_pair_order() {
        let l = fleet();
        let a = route_all(&l, &[(7, 1), (2, 7), (8, 10)]);
        let b = route_all(&l, &[(8, 10), (7, 2), (1, 7)]);
        assert_eq!(a, b);
    }

    #[test]
    fn missing_cards_route_nothing() {
        let l = fleet();
        assert!(route_all(&l, &[(1, 99), (99, 1), (1, 1)]).is_empty());
    }

    fn pair(a: u64, b: u64) -> Pair {
        Pair {
            a,
            b,
            from: a,
            to: b,
            step: 0,
            kind: Kind::Message,
            at_ms: 0,
            count: 1,
            to_a: false,
            to_b: true,
        }
    }

    #[test]
    fn the_cache_routes_again_only_on_a_change() {
        let l = fleet();
        let mut cache = RouteCache::default();
        let first = cache.get(1, &l, &[pair(2, 7)]).to_vec();
        assert_eq!(first.len(), 1);
        // Same generation, same pairs (a step or a direction changed):
        // same routes.
        let q = Pair {
            step: 2,
            to_a: true,
            ..pair(2, 7)
        };
        assert_eq!(cache.get(1, &l, &[q]), first.as_slice());
        assert_eq!(cache.get(1, &l, &[pair(2, 7), pair(1, 7)]).len(), 2);
        let other = lay(&[(1, None), (2, Some(1)), (7, Some(1))], &|_| "a".into());
        let moved = cache.get(2, &other, &[pair(2, 7)]).to_vec();
        assert_ne!(moved, first);
    }

    #[test]
    fn hovering_finds_a_curve_within_the_tolerance_and_cards_win() {
        let l = fleet();
        let routes = route_all(&l, &[(2, 7)]);
        let r = &routes[0];
        // Halfway: on the run down the column gap.
        let mid = r.badge;
        let line = Some(Hover::Line { a: 2, b: 7 });
        assert_eq!(hover_at(&l, &routes, mid, 4.0), line);
        assert_eq!(hover_at(&l, &routes, (mid.0 + 3.5, mid.1), 4.0), line);
        assert_eq!(hover_at(&l, &routes, (mid.0 + 4.5, mid.1), 4.0), None);
        // At 25 % zoom the same 5 px is 20 world units.
        assert_eq!(
            hover_at(&l, &routes, (mid.0 + 15.0, mid.1), HIT_PX / 0.25),
            line
        );
        // Inside a card: the card, never the line (its port is on the
        // border).
        let c = card(&l, 2).rect;
        let start = r.points[0];
        assert_eq!(
            hover_at(&l, &routes, (start.0 - 2.0, start.1), 4.0),
            Some(Hover::Card(2))
        );
        assert_eq!(
            hover_at(&l, &routes, (c.x + 50.0, c.y + 10.0), 4.0),
            Some(Hover::Card(2))
        );
    }

    #[test]
    fn hovering_a_lit_edge_returns_its_pair() {
        let l = fleet();
        let routes = route_all(&l, &[(7, 1), (2, 7)]);
        let lit = routes.iter().find(|r| r.shape == Shape::LitEdge).unwrap();
        // Halfway down its own trunk segment.
        let (a, b) = (lit.points[0], lit.points[1]);
        let p = ((a.0 + b.0) / 2.0 + 2.0, (a.1 + b.1) / 2.0);
        assert_eq!(
            hover_at(&l, &routes, p, 4.0),
            Some(Hover::Line { a: 1, b: 7 })
        );
        // The shared trunk above it is not the pair's.
        assert_eq!(hover_at(&l, &routes, (a.0, a.1 - 20.0), 4.0), None);
    }

    #[test]
    fn culling_keeps_routes_that_touch_the_view() {
        let l = fleet();
        let routes = route_all(&l, &[(7, 1), (22, 21)]);
        // A small view just left of 22, where its lit edge arrives.
        let c = card(&l, 22).rect;
        let view = Rect {
            x: c.x - 10.0,
            y: c.y,
            w: 10.0,
            h: c.h,
        };
        let got: Vec<(u64, u64)> = in_view(&routes, &view).map(Route::key).collect();
        assert_eq!(got, [(21, 22)]);
    }

    #[test]
    fn the_tooltip_says_who_what_and_when() {
        let name = |id: u64| match id {
            1 => "ui2-167".to_owned(),
            2 => "fleetd-wolf".to_owned(),
            n => format!("a{n}"),
        };
        let p = Pair {
            at_ms: 0,
            ..pair(1, 2)
        };
        assert_eq!(
            tooltip(&name, &p, 2 * 60_000 + 5_000),
            "ui2-167 → fleetd-wolf · message · 2 min ago"
        );
        let several = Pair {
            from: 2,
            to: 1,
            kind: Kind::Question,
            count: 3,
            ..p
        };
        assert_eq!(
            tooltip(&name, &several, 10_000),
            "fleetd-wolf → ui2-167 · question · just now · 3 in 5 min"
        );
        assert_eq!(age_label(-1), "just now");
    }

    #[test]
    fn fading_goes_from_fresh_to_gone() {
        assert_eq!(step_of(0), Some(0));
        assert_eq!(step_of(-5_000), Some(0), "a clock slip is fresh");
        assert_eq!(step_of(WINDOW_MS / 2), Some(1));
        assert_eq!(step_of(WINDOW_MS - 1), Some(STEPS - 1));
        assert_eq!(step_of(WINDOW_MS), None);
        assert!(opacity_of(0) > opacity_of(1) && opacity_of(1) > opacity_of(2));
    }

    #[test]
    fn lines_are_capped_to_the_newest_pairs() {
        let now = 10_000;
        // 100 pairs, each in both directions: the cap counts pairs.
        let edges: Vec<Edge> = (1..=100)
            .flat_map(|i| {
                [
                    e(2 * i, i, i + 1000, now - i as i64),
                    e(2 * i + 1, i + 1000, i, now - i as i64),
                ]
            })
            .collect();
        let got = recent_pairs(&edges, now, &|_| true);
        assert_eq!(got.len(), MAX_LINES);
        assert_eq!(got[0].a, 100, "newest first");
        assert!(got.iter().all(|p| p.count == 2 && p.to_a && p.to_b));
    }

    #[test]
    fn hidden_cards_draw_no_line() {
        let edges = [e(1, 1, 2, 0), e(2, 1, 3, 0)];
        let got: Vec<(u64, u64)> = recent_pairs(&edges, 0, &|id| id != 3)
            .iter()
            .map(Pair::key)
            .collect();
        assert_eq!(got, [(1, 2)]);
    }
}
