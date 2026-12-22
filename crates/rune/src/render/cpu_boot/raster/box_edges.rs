//! A plain box's edge pixels, four at a time: what `shade::boxes` gives for a `KIND_RECT` or a
//! `KIND_GRADIENT` without a border, a slant or continuous corners, by the same operations in the
//! same order, so the same bits.

use super::super::blend;
use super::super::shade::is_slanted;
use crate::render::instance::shader_consts;
use crate::render::{Instance, Kind};

pub(super) struct BoxEdges {
    center: [f32; 2],
    half: [f32; 2],
    /// Top-left, top-right, bottom-right, bottom-left, each at most half the short side.
    radii: [f32; 4],
    /// The width of the edge's ramp.
    ramp: f32,
}

impl BoxEdges {
    /// `None` for a box `shade::boxes` has to shade.
    pub(super) fn of(i: &Instance, kind: Kind) -> Option<Self> {
        let plain = match kind {
            Kind::Rect => !is_slanted(i),
            Kind::Gradient => true,
            _ => false,
        };
        let finite = || i.rect.iter().chain(&i.radii).chain(&i.fill).chain(&i.uv).chain(&i.params[..3]).all(|v| v.is_finite());
        if !plain || i.params[0] > 0.0 || i.radii.iter().any(|&r| r < 0.0) || !finite() {
            return None;
        }
        let half = [i.rect[2] * 0.5, i.rect[3] * 0.5];
        let short = half[0].min(half[1]);
        Some(Self {
            center: [i.rect[0] + half[0], i.rect[1] + half[1]],
            half,
            radii: i.radii.map(|r| r.min(short)),
            ramp: i.params[2].max(shader_consts::SOFT_MIN) * 2.0,
        })
    }

    /// Blends `c`, by each pixel's coverage and then by `alpha`, over `row`: pixels from column
    /// `x` on the row with centre `py`. Returns how many the box covers.
    pub(super) fn blend(&self, row: &mut [u8], mut x: u32, py: f32, c: [f32; 4], alpha: f32) -> u32 {
        let dy = py - self.center[1];
        let mut covered = 0;
        let (quads, rest) = row.as_chunks_mut::<16>();
        for p in quads {
            covered += self.quad(p, 4, x, dy, c, alpha);
            x += 4;
        }
        if !rest.is_empty() {
            // The pixels past the run are blended in the copy alone.
            let mut p = [0u8; 16];
            p[..rest.len()].copy_from_slice(rest);
            covered += self.quad(&mut p, rest.len() / 4, x, dy, c, alpha);
            rest.copy_from_slice(&p[..rest.len()]);
        }
        covered
    }

    #[inline]
    fn quad(&self, p: &mut [u8; 16], wanted: usize, x: u32, dy: f32, c: [f32; 4], alpha: f32) -> u32 {
        let cover = self.cover(x, dy);
        let covered = cover[..wanted].iter().filter(|&&v| v > 0.0).count() as u32;
        if covered > 0 {
            blend::over_covered(p, c, &cover, alpha);
        }
        covered
    }

    /// `sd_rounded` and its ramp for the four pixels from column `x`, on a row whose centre lies
    /// `dy` below the box's.
    #[inline]
    #[allow(unsafe_code)]
    fn cover(&self, x: u32, dy: f32) -> [f32; 4] {
        let [top_left, top_right, bottom_right, bottom_left] = self.radii;
        let (left, right) = if dy > 0.0 { (bottom_left, bottom_right) } else { (top_left, top_right) };
        #[cfg(not(target_arch = "x86_64"))]
        return std::array::from_fn(|n| {
            let dx = (x + n as u32) as f32 + 0.5 - self.center[0];
            let r = if dx > 0.0 { right } else { left };
            let q = [dx.abs() - self.half[0] + r, dy.abs() - self.half[1] + r];
            let (a, b) = (q[0].max(0.0), q[1].max(0.0));
            let d = q[0].max(q[1]).min(0.0) + (a * a + b * b).sqrt() - r;
            (0.5 - d / self.ramp).clamp(0.0, 1.0)
        });
        #[cfg(target_arch = "x86_64")]
        // SAFETY: SSE2 is part of x86-64, and `out` holds four floats.
        unsafe {
            use std::arch::x86_64::*;
            let mut out = [0.0f32; 4];
            let (zero, half) = (_mm_setzero_ps(), _mm_set1_ps(0.5));
            let columns = _mm_add_epi32(_mm_set1_epi32(x as i32), _mm_setr_epi32(0, 1, 2, 3));
            let dx = _mm_sub_ps(_mm_add_ps(_mm_cvtepi32_ps(columns), half), _mm_set1_ps(self.center[0]));
            let to_right = _mm_cmpgt_ps(dx, zero);
            let r = _mm_or_ps(_mm_and_ps(to_right, _mm_set1_ps(right)), _mm_andnot_ps(to_right, _mm_set1_ps(left)));
            let qx = _mm_add_ps(_mm_sub_ps(_mm_andnot_ps(_mm_set1_ps(-0.0), dx), _mm_set1_ps(self.half[0])), r);
            let qy = _mm_add_ps(_mm_set1_ps(dy.abs() - self.half[1]), r);
            let (a, b) = (_mm_max_ps(qx, zero), _mm_max_ps(qy, zero));
            let beyond = _mm_sqrt_ps(_mm_add_ps(_mm_mul_ps(a, a), _mm_mul_ps(b, b)));
            let d = _mm_sub_ps(_mm_add_ps(_mm_min_ps(_mm_max_ps(qx, qy), zero), beyond), r);
            let cover = _mm_sub_ps(half, _mm_div_ps(d, _mm_set1_ps(self.ramp)));
            _mm_storeu_ps(out.as_mut_ptr(), _mm_min_ps(_mm_max_ps(cover, zero), _mm_set1_ps(1.0)));
            out
        }
    }
}

#[cfg(test)]
#[path = "box_edges_tests.rs"]
mod tests;
