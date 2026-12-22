//! `KIND_IMAGE` tile rasterization: hoisted instance invariants, verified-opaque 1:1 sRGB
//! `RGBA -> BGRA` span swizzling, whole rows of faded 1:1 spans, and exact scalar fallback for
//! edges, filters, tints, wraps, Display P3, and scratch layers.

use super::Painter;
use super::segments::{Segment, centres, row_segments};
use super::super::bin::{Solid, TILE_W, intersect};
use super::super::blend;
use super::super::shade::{
    Clip, ImageRow, ImageRows, PreparedImage, is_span_opaque, swizzle_opaque_rgba_to_bgra,
};
use crate::render::Instance;

/// The pixels of row `py` the image covers whole, and those it covers at all, with round corners
/// followed along their arcs (`seg.solid` leaves a corner's square out for all of its rows).
#[inline]
fn row_cover(interior: Option<&Solid>, (outline, bent): &(Solid, (f32, f32)), seg: &Segment, py: f32, r: [u32; 4]) -> ((u32, u32), (u32, u32)) {
    match interior {
        Some(s) if py < bent.0 || py > bent.1 => (
            centres(intersect(s.row(py), seg.whole), r[0], r[2]),
            centres(outline.touched(py, 0.5), r[0], r[2]),
        ),
        _ => (seg.solid, (r[0], r[2])),
    }
}

impl Painter<'_, '_> {
    /// A `KIND_IMAGE` from its image page.
    pub(super) fn image(&mut self, i: &Instance, r: [u32; 4], clip: &Clip) {
        let scene = self.scene;
        let Some(page) = scene.images.get(i.params[0] as usize) else {
            return;
        };
        let Some(prep) = PreparedImage::new(i, page) else {
            return;
        };
        let (interior, outline) = (prep.interior(), prep.outline());
        let outline = (outline, outline.bent());
        let segs = self.segments(r, interior, clip);
        if self.depth == 0
            && let Some(d1) = prep.direct_1to1()
        {
            let opacity = prep.opacity();
            for (y, seg) in row_segments(&segs, r[1]..r[3]) {
                let py = y as f32 + 0.5;
                let row_alpha = seg.row_alpha(clip, py);
                if row_alpha <= 0.0 {
                    continue;
                }
                let whole = seg.whole;
                let (inside, touched) = row_cover(interior.as_ref(), &outline, seg, py, r);
                let (ia, ib) = if row_alpha == 1.0 || prep.is_straight() { inside } else { (r[2], r[2]) };
                let mut edge_row: Option<Option<ImageRow<'_>>> = None;
                for (va, vb) in seg.vis.iter() {
                    let (va, vb) = (va.max(touched.0), vb.min(touched.1));
                    if vb <= va { continue; }
                    let left_end = ia.clamp(va, vb);
                    if va < left_end {
                        let row = *edge_row.get_or_insert_with(|| prep.prepare_row(y));
                        if let Some(row) = row {
                            self.image_edge_run(&prep, &row, clip, whole, row_alpha, y, py, va..left_end);
                        }
                    }
                    let mid_a = ia.max(va);
                    let mid_b = ib.min(vb);
                    if mid_b > mid_a {
                        let src_bytes = prep.direct_src_span(d1, mid_a, mid_b, y);
                        let dst_bytes = self.surface.row(mid_a, y, mid_b - mid_a);
                        let src_px = src_bytes.as_chunks::<4>().0;
                        let dst_px = dst_bytes.as_chunks_mut::<4>().0;
                        if opacity != 1.0 || row_alpha != 1.0 {
                            blend::fade_rgba8_row(dst_bytes, src_bytes, opacity, row_alpha);
                            self.stats.shaded_px += u64::from(mid_b - mid_a);
                        } else if is_span_opaque(src_px) {
                            swizzle_opaque_rgba_to_bgra(dst_px, src_px);
                            self.stats.span_px += u64::from(mid_b - mid_a);
                        } else {
                            let (opaque_px, blended_px) =
                                blit_1to1_srgb_mixed(&prep, dst_px, src_px);
                            self.stats.span_px += opaque_px;
                            self.stats.shaded_px += blended_px;
                        }
                    }
                    let right_start = ib.clamp(va, vb);
                    if right_start < vb {
                        let row = *edge_row.get_or_insert_with(|| prep.prepare_row(y));
                        if let Some(row) = row {
                            self.image_edge_run(&prep, &row, clip, whole, row_alpha, y, py, right_start..vb);
                        }
                    }
                }
            }
            self.segs = segs;
            return;
        }
        let mut rows = ImageRows::new(&prep, r[0], r[2]);
        let mut sampled = [[0.0f32; 4]; TILE_W as usize];
        for (y, seg) in row_segments(&segs, r[1]..r[3]) {
            let py = y as f32 + 0.5;
            let row_alpha = seg.row_alpha(clip, py);
            if row_alpha <= 0.0 {
                continue;
            }
            let Some(row) = prep.prepare_row(y) else {
                continue;
            };
            let whole = seg.whole;
            let ((ia, ib), touched) = row_cover(interior.as_ref(), &outline, seg, py, r);
            let mut taken = false;
            for (va, vb) in seg.vis.iter() {
                let (va, vb) = (va.max(touched.0), vb.min(touched.1));
                if vb <= va { continue; }
                let left_end = ia.clamp(va, vb);
                if va < left_end {
                    self.image_edge_run(&prep, &row, clip, whole, row_alpha, y, py, va..left_end);
                }
                let mid_a = ia.max(va);
                let mid_b = ib.min(vb);
                if mid_b > mid_a {
                    if !std::mem::replace(&mut taken, true) { rows.sample(&prep, &row, &mut sampled); }
                    let src = &sampled[(mid_a - r[0]) as usize..(mid_b - r[0]) as usize];
                    self.stats.shaded_px += u64::from(mid_b - mid_a);
                    if self.depth == 0 {
                        blend::composite_row_by(self.surface.row(mid_a, y, mid_b - mid_a), src, row_alpha);
                    } else {
                        for (x, c) in (mid_a..mid_b).zip(src) {
                            if *c != [0.0; 4] {
                                self.put(x, y, if row_alpha == 1.0 { *c } else { c.map(|v| v * row_alpha) });
                            }
                        }
                    }
                }
                let right_start = ib.clamp(va, vb);
                if right_start < vb {
                    self.image_edge_run(&prep, &row, clip, whole, row_alpha, y, py, right_start..vb);
                }
            }
        }
        self.segs = segs;
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn image_edge_run(
        &mut self,
        prep: &PreparedImage<'_>,
        row: &ImageRow<'_>,
        clip: &Clip,
        whole: (f32, f32),
        row_alpha: f32,
        y: u32,
        py: f32,
        xs: std::ops::Range<u32>,
    ) {
        for x in xs {
            let px = x as f32 + 0.5;
            let c = row.sample_edge(prep, px);
            if c == [0.0; 4] {
                continue;
            }
            let a = if px >= whole.0 && px <= whole.1 {
                row_alpha
            } else {
                clip.alpha([px, py])
            };
            self.stats.shaded_px += 1;
            self.put(x, y, c.map(|v| v * a));
        }
    }
}

/// Blits a mixed-alpha 1:1 sRGB untinted full-opacity interior span into `dst_px`: clear pixels
/// are skipped, opaque pixels swizzle directly, and translucent pixels blend through the exact
/// sRGB premul/straight decoder. Returns `(opaque_px, blended_px)`.
#[inline]
fn blit_1to1_srgb_mixed(
    prep: &PreparedImage<'_>,
    dst_px: &mut [[u8; 4]],
    src_px: &[[u8; 4]],
) -> (u64, u64) {
    let mut opaque_px = 0u64;
    let mut blended_px = 0u64;
    for (d, s) in dst_px.iter_mut().zip(src_px.iter()) {
        match s[3] {
            0 => {}
            255 => {
                *d = [s[2], s[1], s[0], 255];
                opaque_px += 1;
            }
            _ => {
                let c = prep.decode_srgb_translucent(*s);
                blend::over_rgba(d, c);
                blended_px += 1;
            }
        }
    }
    (opaque_px, blended_px)
}
