//! A box whose corners are quarters of an ellipse (`El::radius_xy`), and a border along its edge,
//! by the exact area of each pixel they cover. An ellipse has no simple distance for the ramp
//! `shade::boxes` takes, and the area has a closed form.

use super::Painter;
use super::super::shade::{Clip, is_oval};
use super::segments::{ceil_i32, centres, floor_i32, row_segments};
use crate::render::Instance;
use crate::render::instance::shader_consts::{OPACITY_EPSILON, OPAQUE_HIDE_THRESHOLD};

/// `x0, y0, x1, y1` and the two radii, each at most half its side.
pub(super) struct Oval {
    edges: [f32; 4],
    radii: [f32; 2],
}

/// One row of pixels: how tall the box is in it, how much of that lies between the corners, and
/// the parts in the top and the bottom corners, as heights from the corner's straight end (0) to
/// the box's edge (1).
struct Row {
    tall: f32,
    straight: f32,
    bent: [Option<Part>; 2],
}

#[derive(Clone, Copy)]
struct Part {
    from: f32,
    to: f32,
    /// [`under`] at both.
    area: [f32; 2],
}

/// The area under a unit circle's quarter from its middle to `v`.
fn under(v: f32) -> f32 {
    let rest = (1.0 - v * v).max(0.0).sqrt();
    0.5 * (v * rest + v.atan2(rest))
}

/// How far in from the box's side the edge of a corner is at height `v`, in x radii.
fn inward(v: f32) -> f32 { 1.0 - (1.0 - v * v).max(0.0).sqrt() }

impl Oval {
    /// `None` for a box `shade::boxes` draws.
    pub(super) fn of(i: &Instance) -> Option<Self> {
        if !is_oval(i) { return None; }
        let [x, y, w, h] = i.rect;
        // `radii` hold the smaller of the two, `uv[1]` the second one over the first.
        let (r, tall) = (i.radii[0], i.uv[1]);
        let (rx, ry) = if tall >= 1.0 { (r, r * tall) } else { (r / tall, r) };
        let all = [x, y, w, h, rx, ry];
        (w > 0.0 && h > 0.0 && r > 0.0 && all.iter().all(|v| v.is_finite()))
            .then(|| Self { edges: [x, y, x + w, y + h], radii: [rx.min(w * 0.5), ry.min(h * 0.5)] })
    }

    /// The box `by` further in on every side, if any of it is left.
    fn inset(&self, by: f32) -> Option<Self> {
        let [x0, y0, x1, y1] = self.edges;
        let edges = [x0 + by, y0 + by, x1 - by, y1 - by];
        (edges[2] > edges[0] && edges[3] > edges[1]).then(|| Self { edges, radii: self.radii.map(|r| (r - by).max(0.0)) })
    }

    fn row(&self, y: u32) -> Option<Row> {
        let [_, y0, _, y1] = self.edges;
        let (a, b) = ((y as f32).max(y0), ((y + 1) as f32).min(y1));
        if b <= a { return None; }
        let ry = self.radii[1];
        // Heights of the row's two ends into the corner whose straight end is at `at`, `down` 1
        // for the bottom one.
        let part = |at: f32, down: f32| {
            let (u, v) = ((a - at) * down / ry, (b - at) * down / ry);
            let (from, to) = (u.min(v).max(0.0), u.max(v).min(1.0));
            (to > from).then(|| Part { from, to, area: [under(from), under(to)] })
        };
        Some(Row {
            tall: b - a,
            straight: (b.min(y1 - ry) - a.max(y0 + ry)).max(0.0),
            bent: [part(y0 + ry, -1.0), part(y1 - ry, 1.0)],
        })
    }

    /// The box's area in `row` left of `d`, a distance in from its left side, were it to have no
    /// right side.
    fn left_of(&self, row: &Row, d: f32) -> f32 {
        if d <= 0.0 { return 0.0; }
        let [rx, ry] = self.radii;
        let mut area = row.straight * d;
        for part in row.bent.iter().flatten() {
            let (mut to, mut most) = (part.to, part.area[1]);
            if d < rx {
                // Above this height the corner's edge is right of `d`.
                let k = 1.0 - d / rx;
                let reach = (1.0 - k * k).max(0.0).sqrt();
                if reach <= part.from { continue; }
                if reach < to { (to, most) = (reach, under(reach)); }
            }
            area += ry * ((d - rx) * (to - part.from) + rx * (most - part.area[0]));
        }
        area
    }

    /// How much of pixel `x` on `row` the box covers. Its right side is its left one mirrored.
    fn cover(&self, row: &Row, x: u32) -> f32 {
        let left = x as f32 - self.edges[0];
        let right = self.edges[2] - x as f32 - 1.0;
        let from = |d: f32| self.left_of(row, d + 1.0) - self.left_of(row, d);
        (from(left) + from(right) - row.tall).clamp(0.0, 1.0)
    }

    /// The pixels the box touches on `row`, and those of them it covers from side to side.
    fn span(&self, row: &Row) -> ((f32, f32), (f32, f32)) {
        let bent = row.bent.iter().flatten();
        let near = if row.straight > 0.0 { 0.0 } else { bent.clone().fold(1.0, |a: f32, p| a.min(p.from)) };
        let far = bent.fold(0.0, |a: f32, p| a.max(p.to));
        let [x0, _, x1, _] = self.edges;
        let (out, inn) = (inward(near) * self.radii[0], inward(far) * self.radii[0]);
        ((x0 + out, x1 - out), (x0 + inn, x1 - inn))
    }
}

impl Painter<'_, '_> {
    pub(super) fn oval(&mut self, i: &Instance, oval: &Oval, r: [u32; 4], clip: &Clip) {
        let line = i.params[0].max(0.0);
        // As in `shade::border_over`: a border that hides the fill has it end half way under
        // itself, so that none of it shows along the outer edge.
        let hide = (i.border[3] / i.params[3].clamp(OPACITY_EPSILON, 1.0)).clamp(0.0, 1.0);
        let under = if hide > OPAQUE_HIDE_THRESHOLD { line * 0.5 } else { 0.0 };
        // The box the fill ends at and the one the border leaves.
        let further = (line > 0.0).then(|| [oval.inset(under), oval.inset(line)]);
        let segs = self.segments(r, None, clip);
        for (y, seg) in row_segments(&segs, r[1]..r[3]) {
            let py = y as f32 + 0.5;
            let row_alpha = seg.row_alpha(clip, py);
            if seg.vis.is_empty() || row_alpha <= 0.0 { continue; }
            let Some(row) = oval.row(y) else { continue };
            let (touched, mut inside) = oval.span(&row);
            let rows = further.as_ref().map(|boxes| boxes.each_ref().map(|b| b.as_ref().and_then(|b| Some((b, b.row(y)?)))));
            for (inner, row) in rows.iter().flatten().flatten() {
                let all = inner.span(row).1;
                inside = (inside.0.max(all.0), inside.1.min(all.1));
            }
            // The colour of pixel `x`, or of those the boxes cover from side to side.
            let color = |x: Option<u32>| {
                let cover = |b: &Oval, row: &Row| x.map_or(row.tall, |x| b.cover(row, x));
                let all = cover(oval, &row);
                let Some(rows) = &rows else { return i.fill.map(|v| v * all) };
                let [under, inner] = rows.each_ref().map(|r| r.as_ref().map_or(0.0, |(b, row)| cover(b, row)));
                let ring = (all - inner).max(0.0);
                std::array::from_fn(|n| i.border[n] * ring + i.fill[n] * (under * (1.0 - hide * ring)))
            };
            let within = |v: i32| (v.max(0) as u32).clamp(r[0], r[2]);
            let (ta, tb) = (within(floor_i32(touched.0)), within(ceil_i32(touched.1)));
            let whole = centres(seg.whole, ta, tb);
            let ia = within(ceil_i32(inside.0)).clamp(whole.0, whole.1);
            let ib = within(floor_i32(inside.1)).clamp(ia, whole.1);
            let c = color(None).map(|v| v * row_alpha);
            for (va, vb) in seg.vis.iter() {
                let (va, vb) = (va.max(ta), vb.min(tb));
                if vb <= va { continue; }
                for x in (va..ia.clamp(va, vb)).chain(ib.clamp(va, vb)..vb) {
                    let alpha = if x >= whole.0 && x < whole.1 { row_alpha } else { clip.alpha([x as f32 + 0.5, py]) };
                    let c = if alpha > 0.0 { color(Some(x)).map(|v| v * alpha) } else { [0.0; 4] };
                    if c != [0.0; 4] {
                        self.stats.shaded_px += 1;
                        self.put(x, y, c);
                    }
                }
                if c != [0.0; 4] { self.put_span(ia.max(va), ib.min(vb), y, c); }
            }
        }
        self.segs = segs;
    }
}

#[cfg(test)]
#[path = "oval_tests.rs"]
mod tests;
