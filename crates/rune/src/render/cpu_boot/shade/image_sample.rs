//! Hoisted per-instance and per-row `KIND_IMAGE` sampling invariants and verified-opaque 1:1 sRGB
//! `RGBA -> BGRA` span swizzling.
//!
//! `PreparedImage` validates geometry, flags, wrap mode, atlas bounds, sRGB tables, and 1:1
//! interior eligibility once per instance instead of repeating them per pixel, keeping exact
//! bit-for-bit equivalence with [`super::image`].

use super::image::{decode_texel_bytes, image_gamut_from_flags, srgb_tables, straight, wrap_texel};
use super::super::bin::{Solid, TILE_W};
use super::{clamp01, mix4, scale4, sd_rounded};
use crate::render::Instance;
use crate::render::instance::shader_consts;

/// Exact integer-coordinate bounds where `f32` arithmetic for `rect` and `edges` is exact.
const EXACT_INT_ORIGIN_MAX: f32 = 1_048_576.0;
const EXACT_INT_SPAN_MAX: f32 = 16_384.0;
/// Conservative inset padding for fractional-rect interior `Solid` bounds so 1-ULP boundary
/// rounding stays on the exact SDF path.
const FRACTIONAL_INSET: f32 = 0.500_5;
/// Small corner-radius padding for `Solid` on rounded images so continuous/fractional corner
/// boundaries never misclassify an AA edge pixel as interior.
const ROUNDED_SOLID_PAD: f32 = 0.01;

/// Exact 1:1 unwrapped, untinted, sRGB interior span blit coordinates: at full opacity, or at any
/// for a page of straight alpha.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::render::cpu_boot) struct Direct1to1 {
    /// Integer destination rect origin `[rect[0] as i64, rect[1] as i64]`.
    pub(in crate::render::cpu_boot) origin: [i64; 2],
    /// Non-negative atlas texel origin `[lo[0] as usize, lo[1] as usize]`.
    pub(in crate::render::cpu_boot) tex_origin: [usize; 2],
}

/// Per-instance hoisted invariants for `KIND_IMAGE` rasterization.
pub(in crate::render::cpu_boot) struct PreparedImage<'p> {
    page_data: &'p [u8],
    page_width: u32,
    page_stride: usize,
    rect: [f32; 4],
    half: [f32; 2],
    radii: [f32; 4],
    fill: [f32; 4],
    border: [f32; 4],
    uv: [f32; 4],
    lo: [i32; 2],
    hi: [i32; 2],
    dim: [i32; 2],
    period: [f32; 2],
    premultiplied: bool,
    tinted: bool,
    invert: bool,
    /// True when `IMAGE_FLAG_NEAREST` is set or `is_unit_aligned_image(i)` holds (pixel centres).
    nearest_at_centres: bool,
    gamut: u8,
    wrap: u32,
    fill_finite: bool,
    tables: &'static ([f32; 256], [f32; 256]),
    direct_1to1: Option<Direct1to1>,
    interior: Option<Solid>,
}

/// Per-scanline hoisted Y sampling state for [`PreparedImage`].
#[derive(Clone, Copy)]
pub(in crate::render::cpu_boot) struct ImageRow<'p> {
    dy: f32,
    row0: Option<&'p [u8]>,
    row1: Option<&'p [u8]>,
    fy: f32,
}

impl<'p> PreparedImage<'p> {
    /// Validates `i` against `page` and hoists all per-instance geometry, flag, wrap, and atlas
    /// invariants. Returns `None` when the entire instance produces transparent `[0.0; 4]`.
    pub(in crate::render::cpu_boot) fn new(
        i: &Instance,
        page: &'p super::super::Image<'_>,
    ) -> Option<Self> {
        if !(i.rect[2] > 0.0 && i.rect[3] > 0.0 && i.uv[2] > 0.0 && i.uv[3] > 0.0)
            || !i.rect[2].is_finite()
            || !i.rect[3].is_finite()
            || !i.uv[0].is_finite()
            || !i.uv[1].is_finite()
            || !i.uv[2].is_finite()
            || !i.uv[3].is_finite()
        {
            return None;
        }
        let flags = if i.params[2].is_finite() {
            (i.params[2].max(0.0) + 0.5) as u32
        } else {
            0
        };
        let premultiplied = (flags & shader_consts::IMAGE_FLAG_PREMULTIPLIED) != 0;
        let tinted = (flags & shader_consts::IMAGE_FLAG_TINT) != 0;
        let invert = (flags & shader_consts::IMAGE_FLAG_INVERT) != 0;
        let flag_nearest = (flags & shader_consts::IMAGE_FLAG_NEAREST) != 0;
        let gamut = image_gamut_from_flags(flags);
        let wrap = if i.params[3].is_finite() {
            (i.params[3].max(0.0) + 0.5) as u32
        } else {
            0
        };
        if wrap > 1
            && !(i.border[2] > 0.0
                && i.border[3] > 0.0
                && i.border.iter().all(|v| v.is_finite()))
        {
            return None;
        }
        if (tinted && i.fill == [0.0; 4]) || (!tinted && i.fill[3] == 0.0) {
            return None;
        }
        let unit_aligned = crate::render::upload::is_unit_aligned_image(i);
        let nearest_at_centres = flag_nearest || unit_aligned;
        let half = [i.rect[2] * 0.5, i.rect[3] * 0.5];
        let lo = [i.uv[0] as i32, i.uv[1] as i32];
        // Sub-texel crops (0 < uv < 1) span <1 texel and sample `lo` without bleeding neighbours.
        let hi = [
            lo[0].saturating_add((i.uv[2] as i32).saturating_sub(1).max(0)),
            lo[1].saturating_add((i.uv[3] as i32).saturating_sub(1).max(0)),
        ];
        let dim = [
            hi[0].saturating_sub(lo[0]).saturating_add(1),
            hi[1].saturating_sub(lo[1]).saturating_add(1),
        ];
        let scale = if wrap == shader_consts::IMAGE_WRAP_MIRROR {
            2.0
        } else {
            1.0
        };
        let period = [dim[0] as f32 * scale, dim[1] as f32 * scale];
        let rect_finite = i.rect[0].is_finite() && i.rect[1].is_finite();
        let radii_finite = i.radii.iter().all(|v| v.is_finite());
        let interior = (rect_finite && radii_finite).then(|| {
            let exact_int_rect = i.rect[0] == i.rect[0].floor()
                && i.rect[1] == i.rect[1].floor()
                && i.rect[2] == i.rect[2].floor()
                && i.rect[3] == i.rect[3].floor()
                && i.rect[0].abs() <= EXACT_INT_ORIGIN_MAX
                && i.rect[1].abs() <= EXACT_INT_ORIGIN_MAX
                && i.rect[2] <= EXACT_INT_SPAN_MAX
                && i.rect[3] <= EXACT_INT_SPAN_MAX;
            Solid {
                edges: [
                    i.rect[0],
                    i.rect[1],
                    i.rect[0] + i.rect[2],
                    i.rect[1] + i.rect[3],
                ],
                radii: conservative_solid_radii(i.radii),
                inset: if exact_int_rect { 0.5 } else { FRACTIONAL_INSET },
            }
        });
        let page_data: &'p [u8] = page.data.as_ref();
        let page_width = page.width;
        let page_stride = page_width as usize * 4;
        let direct_1to1 = if wrap <= 1
            && !tinted
            && !invert
            && gamut == 0
            && (i.fill[3] == 1.0 || (!premultiplied && i.fill[3].is_finite()))
            && unit_aligned
            && i.uv[2] == i.rect[2]
            && i.uv[3] == i.rect[3]
            && interior.is_some()
            && page_width > 0
            && lo[0] >= 0
            && lo[1] >= 0
        {
            let tex_w = i.rect[2] as u64;
            let tex_h = i.rect[3] as u64;
            let page_rows = (page_data.len() / page_stride) as u64;
            let in_bounds = (lo[0] as u64)
                .checked_add(tex_w)
                .is_some_and(|x1| x1 <= u64::from(page_width))
                && (lo[1] as u64)
                    .checked_add(tex_h)
                    .is_some_and(|y1| y1 <= page_rows);
            in_bounds.then_some(Direct1to1 {
                origin: [i.rect[0] as i64, i.rect[1] as i64],
                tex_origin: [lo[0] as usize, lo[1] as usize],
            })
        } else {
            None
        };
        Some(Self {
            page_data,
            page_width,
            page_stride,
            rect: i.rect,
            half,
            radii: i.radii,
            fill: i.fill,
            border: i.border,
            uv: i.uv,
            lo,
            hi,
            dim,
            period,
            premultiplied,
            tinted,
            invert,
            nearest_at_centres,
            gamut,
            wrap,
            fill_finite: i.fill.iter().all(|v| v.is_finite()),
            tables: srgb_tables(),
            direct_1to1,
            interior,
        })
    }

    #[inline]
    pub(in crate::render::cpu_boot) fn direct_1to1(&self) -> Option<Direct1to1> {
        self.direct_1to1
    }

    /// The opacity the image is drawn with.
    #[inline]
    pub(in crate::render::cpu_boot) fn opacity(&self) -> f32 {
        self.fill[3]
    }

    /// Whether the page's colours are stored as they are, not times their alpha.
    #[inline]
    pub(in crate::render::cpu_boot) fn is_straight(&self) -> bool {
        !self.premultiplied
    }

    #[inline]
    pub(in crate::render::cpu_boot) fn interior(&self) -> Option<Solid> {
        self.interior
    }

    /// The box the image fills, with its own corners; without them for a tint that isn't finite,
    /// which isn't clear at no coverage.
    #[inline]
    pub(in crate::render::cpu_boot) fn outline(&self) -> Solid {
        Solid {
            edges: [self.rect[0], self.rect[1], self.rect[0] + self.rect[2], self.rect[1] + self.rect[3]],
            radii: if self.fill_finite { self.radii } else { [0.0; 4] },
            inset: 0.0,
        }
    }

    /// Tightly packed RGBA8 source bytes for interior span `x0..x1` on row `y` of a verified
    /// `Direct1to1` instance.
    #[inline]
    pub(in crate::render::cpu_boot) fn direct_src_span(
        &self,
        d1: Direct1to1,
        x0: u32,
        x1: u32,
        y: u32,
    ) -> &'p [u8] {
        let sy = (i64::from(y) - d1.origin[1]) as usize + d1.tex_origin[1];
        let sx = (i64::from(x0) - d1.origin[0]) as usize + d1.tex_origin[0];
        let off = sy * self.page_stride + sx * 4;
        let len = (x1 - x0) as usize * 4;
        &self.page_data[off..off + len]
    }

    /// Exact sRGB decode of one translucent (`0 < px[3] < 255`) texel using the hoisted tables.
    #[inline]
    pub(in crate::render::cpu_boot) fn decode_srgb_translucent(&self, px: [u8; 4]) -> [f32; 4] {
        let a = px[3] as f32 / 255.0;
        if !self.premultiplied {
            return [
                (px[0] as f32 / 255.0) * a,
                (px[1] as f32 / 255.0) * a,
                (px[2] as f32 / 255.0) * a,
                a,
            ];
        }
        let (decoded, _) = self.tables;
        let e = |v: u8| crate::color::srgb_encode((decoded[v as usize] / a).clamp(0.0, 1.0)) * a;
        [e(px[0]), e(px[1]), e(px[2]), a]
    }

    /// Whether the picture mixes neighbouring texels of straight alpha that need no other colour
    /// space, so that [`ImageRows`] may decode a run of them.
    fn takes_runs(&self) -> bool {
        self.gamut == 0 && !self.premultiplied && !self.nearest_at_centres
    }

    #[inline]
    fn row_slice(&self, ty: i32) -> Option<&'p [u8]> {
        if ty < 0 || self.page_width == 0 {
            return None;
        }
        let start = (ty as usize).checked_mul(self.page_stride)?;
        if start >= self.page_data.len() {
            return None;
        }
        let end = start.saturating_add(self.page_stride).min(self.page_data.len());
        Some(&self.page_data[start..end])
    }

    #[inline]
    fn texel_from_row(&self, row: Option<&'p [u8]>, tx: i32) -> [f32; 4] {
        let Some(row) = row else {
            return [0.0; 4];
        };
        if tx < 0 || tx as u32 >= self.page_width {
            return [0.0; 4];
        }
        let at = tx as usize * 4;
        let Some(c) = row.get(at..at + 4) else {
            return [0.0; 4];
        };
        decode_texel_bytes(
            [c[0], c[1], c[2], c[3]],
            self.premultiplied,
            self.gamut,
            self.tables,
        )
    }

    /// Hoists Y coordinate mapping, wrap reduction, and source row slices once per scanline `y`.
    /// Returns `None` when the row's Y coordinate is non-finite and draws nothing.
    #[inline]
    pub(in crate::render::cpu_boot) fn prepare_row(&self, y: u32) -> Option<ImageRow<'p>> {
        let py = y as f32 + 0.5;
        let dy = py - self.rect[1] - self.half[1];
        if self.fill_finite && self.radii == [0.0; 4] && dy.abs() - self.half[1] >= 0.5 {
            return None;
        }
        if self.wrap <= 1 {
            let uv_y = (py - self.rect[1]) * self.uv[3] / self.rect[3];
            if !uv_y.is_finite() {
                return None;
            }
            if self.nearest_at_centres {
                let ty = self
                    .lo[1]
                    .saturating_add(uv_y.floor() as i32)
                    .clamp(self.lo[1], self.hi[1]);
                return Some(ImageRow {
                    dy,
                    row0: self.row_slice(ty),
                    row1: None,
                    fy: 0.0,
                });
            }
            let local_y = uv_y - 0.5;
            let base_y = local_y.floor();
            let fy = local_y - base_y;
            let by = self.lo[1].saturating_add(base_y as i32);
            let ty0 = by.clamp(self.lo[1], self.hi[1]);
            let ty1 = by.saturating_add(1).clamp(self.lo[1], self.hi[1]);
            let row0 = self.row_slice(ty0);
            let row1 = if ty1 == ty0 { row0 } else { self.row_slice(ty1) };
            return Some(ImageRow { dy, row0, row1, fy });
        }
        let mut uv_y = (py - self.border[1]) * self.uv[3] / self.border[3];
        if !uv_y.is_finite() {
            return None;
        }
        if self.wrap == shader_consts::IMAGE_WRAP_EXTEND {
            uv_y = uv_y.clamp(-1.0, self.dim[1] as f32 + 1.0);
        } else if uv_y.abs() > 1_048_576.0 {
            uv_y -= self.period[1] * (uv_y / self.period[1]).floor();
        }
        if self.nearest_at_centres {
            let by = uv_y.floor() as i32;
            let ty = self.lo[1] + wrap_texel(by, self.dim[1], self.wrap);
            return Some(ImageRow {
                dy,
                row0: self.row_slice(ty),
                row1: None,
                fy: 0.0,
            });
        }
        let local_y = uv_y - 0.5;
        let base_y = local_y.floor();
        let fy = local_y - base_y;
        let by = base_y as i32;
        let ty0 = self.lo[1] + wrap_texel(by, self.dim[1], self.wrap);
        let ty1 = self.lo[1] + wrap_texel(by.saturating_add(1), self.dim[1], self.wrap);
        let row0 = self.row_slice(ty0);
        let row1 = if ty1 == ty0 { row0 } else { self.row_slice(ty1) };
        Some(ImageRow { dy, row0, row1, fy })
    }
}

impl PreparedImage<'_> {
    /// The source columns pixel centre `px` lies between, as the shader maps it: clamped to the
    /// crop, or wrapped by the image's own tiling.
    fn column(&self, px: f32) -> Column {
        let (lo, hi) = (self.lo[0], self.hi[0]);
        if self.wrap <= 1 {
            let uv_x = (px - self.rect[0]) * self.uv[2] / self.rect[2];
            if !uv_x.is_finite() { return None; }
            if self.nearest_at_centres {
                let tx = lo.saturating_add(uv_x.floor() as i32).clamp(lo, hi);
                return Some((tx, tx, 0.0));
            }
            let local_x = uv_x - 0.5;
            let base_x = local_x.floor();
            let bx = lo.saturating_add(base_x as i32);
            return Some((bx.clamp(lo, hi), bx.saturating_add(1).clamp(lo, hi), local_x - base_x));
        }
        let mut uv_x = (px - self.border[0]) * self.uv[2] / self.border[2];
        if !uv_x.is_finite() { return None; }
        if self.wrap == shader_consts::IMAGE_WRAP_EXTEND {
            uv_x = uv_x.clamp(-1.0, self.dim[0] as f32 + 1.0);
        } else if uv_x.abs() > 1_048_576.0 {
            uv_x -= self.period[0] * (uv_x / self.period[0]).floor();
        }
        if self.nearest_at_centres {
            let tx = lo + wrap_texel(uv_x.floor() as i32, self.dim[0], self.wrap);
            return Some((tx, tx, 0.0));
        }
        let local_x = uv_x - 0.5;
        let base_x = local_x.floor();
        let bx = base_x as i32;
        Some((
            lo + wrap_texel(bx, self.dim[0], self.wrap),
            lo + wrap_texel(bx.saturating_add(1), self.dim[0], self.wrap),
            local_x - base_x,
        ))
    }

    /// A sampled texel as the interior draws it: inverted or tinted, and faded.
    #[inline]
    fn finish_interior(&self, c: [f32; 4]) -> [f32; 4] {
        let c = if self.invert && !self.tinted {
            [(c[3] - c[0]).max(0.0), (c[3] - c[1]).max(0.0), (c[3] - c[2]).max(0.0), c[3]]
        } else {
            c
        };
        if self.tinted {
            scale4(self.fill, c[3])
        } else if self.fill[3] == 1.0 {
            c
        } else {
            scale4(c, self.fill[3])
        }
    }
}

impl<'p> ImageRow<'p> {
    #[inline]
    fn sample_texel(&self, prep: &PreparedImage<'p>, px: f32) -> [f32; 4] {
        let Some((tx0, tx1, fx)) = prep.column(px) else {
            return [0.0; 4];
        };
        if prep.nearest_at_centres {
            return prep.texel_from_row(self.row0, tx0);
        }
        let across = |row| mix4(prep.texel_from_row(row, tx0), prep.texel_from_row(row, tx1), fx);
        mix4(across(self.row0), across(self.row1), self.fy)
    }

    /// Samples an edge/corner pixel with exact `sd_rounded` coverage.
    #[inline]
    pub(in crate::render::cpu_boot) fn sample_edge(
        &self,
        prep: &PreparedImage<'p>,
        px: f32,
    ) -> [f32; 4] {
        let d = sd_rounded(
            [px - prep.rect[0] - prep.half[0], self.dy],
            prep.half,
            prep.radii,
        );
        let cov = clamp01(0.5 - d);
        if cov == 0.0 && prep.fill_finite {
            return [0.0; 4];
        }
        let c = self.sample_texel(prep, px);
        let c = if prep.invert && !prep.tinted {
            [(c[3] - c[0]).max(0.0), (c[3] - c[1]).max(0.0), (c[3] - c[2]).max(0.0), c[3]]
        } else {
            c
        };
        if prep.tinted {
            scale4(prep.fill, c[3] * cov)
        } else {
            scale4(c, prep.fill[3] * cov)
        }
    }
}

/// Where one destination column of an image takes its texels: two source columns and the weight
/// of the second. `None` where the shader's own coordinate isn't finite, which draws nothing.
type Column = Option<(i32, i32, f32)>;

/// One source row taken at every destination column of a tile.
struct HeldRow<'p> {
    /// The source row `px` was taken from; the outer `None` until there is one.
    row: Option<Option<&'p [u8]>>,
    px: [[f32; 4]; TILE_W as usize],
}

/// An image's interior in one tile, sampled a row at a time. The shader mixes across a source
/// row, then between two of them, so a source row mixed once serves every row of pixels that
/// falls beside it: a pixel costs one mix and its share of another rather than three and four
/// texels decoded anew. The same operations in the same order, so the same bits.
pub(in crate::render::cpu_boot) struct ImageRows<'p> {
    columns: [Column; TILE_W as usize],
    len: usize,
    /// The first source column and how many the tile takes, where it can decode them as one run.
    run: Option<(usize, usize)>,
    held: [HeldRow<'p>; 2],
}

/// The longest run of source texels decoded at once: a tile of a picture at its own size takes one
/// more than it has columns.
const RUN: usize = TILE_W as usize + 2;

impl<'p> ImageRows<'p> {
    /// The columns `x0..x1` of a tile.
    pub(in crate::render::cpu_boot) fn new(prep: &PreparedImage<'p>, x0: u32, x1: u32) -> Self {
        let len = ((x1 - x0) as usize).min(TILE_W as usize);
        let mut columns = [None; TILE_W as usize];
        for (c, x) in columns[..len].iter_mut().zip(x0..) { *c = prep.column(x as f32 + 0.5); }
        let held = || HeldRow { row: None, px: [[0.0; 4]; TILE_W as usize] };
        let run = if prep.takes_runs() { run_of(&columns[..len], prep.page_width) } else { None };
        Self { columns, len, run, held: [held(), held()] }
    }

    /// Which of `held` is `row` at every column, taking it if neither is.
    fn hold(&mut self, prep: &PreparedImage<'p>, row: Option<&'p [u8]>, keep: usize) -> usize {
        let same = |h: &HeldRow<'p>| h.row.is_some_and(|r| r.map(<[u8]>::as_ptr) == row.map(<[u8]>::as_ptr));
        if let Some(at) = self.held.iter().position(same) { return at; }
        let at = 1 - keep;
        let held = &mut self.held[at];
        held.row = Some(row);
        // Next to each other two columns share a texel, and stretched ones share both.
        if let Some((first, len)) = self.run
            && let Some(bytes) = row.and_then(|row| row.get(first * 4..(first + len) * 4))
        {
            let mut texels = [[0.0f32; 4]; RUN];
            for (texel, c) in texels.iter_mut().zip(bytes.as_chunks::<4>().0) { *texel = straight(*c); }
            for (out, column) in held.px[..self.len].iter_mut().zip(&self.columns) {
                let Some((a, b, t)) = *column else { continue };
                *out = mix4(texels[a as usize - first], texels[b as usize - first], t);
            }
            return at;
        }
        for (out, column) in held.px[..self.len].iter_mut().zip(&self.columns) {
            *out = match *column {
                None => [0.0; 4],
                Some((a, _, _)) if prep.nearest_at_centres => prep.texel_from_row(row, a),
                Some((a, b, t)) => mix4(prep.texel_from_row(row, a), prep.texel_from_row(row, b), t),
            };
        }
        at
    }

    /// The colour at every column on `row`, into `out`, for pixels the image covers whole.
    pub(in crate::render::cpu_boot) fn sample(&mut self, prep: &PreparedImage<'p>, row: &ImageRow<'p>, out: &mut [[f32; 4]; TILE_W as usize]) {
        let top = self.hold(prep, row.row0, 1);
        let out = &mut out[..self.len];
        // On the middle of a source row the one below it has no share.
        if prep.nearest_at_centres || row.fy == 0.0 {
            out.copy_from_slice(&self.held[top].px[..self.len]);
        } else {
            let bottom = self.hold(prep, row.row1, top);
            for ((o, column), (a, b)) in out.iter_mut().zip(&self.columns).zip(self.held[top].px.iter().zip(&self.held[bottom].px)) {
                *o = if column.is_some() { mix4(*a, *b, row.fy) } else { [0.0; 4] };
            }
        }
        if prep.invert || prep.tinted || prep.fill[3] != 1.0 {
            for o in out { *o = prep.finish_interior(*o); }
        }
    }
}

/// The source columns `columns` take, first and count, when they are all of the page and no more
/// than [`RUN`].
fn run_of(columns: &[Column], page_width: u32) -> Option<(usize, usize)> {
    let (mut first, mut last) = (i32::MAX, i32::MIN);
    for column in columns {
        let (a, b, _) = (*column)?;
        (first, last) = (first.min(a).min(b), last.max(a).max(b));
    }
    let len = usize::try_from(last.checked_sub(first)?).ok()? + 1;
    (first >= 0 && (last as u32) < page_width && len <= RUN).then_some((first as usize, len))
}

/// Conservative corner radii for `Solid` interior detection: zero radii stay zero (100% interior
/// on unrounded integer rects); non-zero radii gain a tiny outward safety margin and mirror
/// continuous-corner extent vertically per side so odd-height asymmetric midpoint rows never
/// misclassify an AA edge pixel.
#[inline]
fn conservative_solid_radii(radii: [f32; 4]) -> [f32; 4] {
    if radii == [0.0; 4] {
        return [0.0; 4];
    }
    let mut padded = radii.map(|r| {
        if r > 0.0 {
            r + ROUNDED_SOLID_PAD
        } else if r < 0.0 {
            r - ROUNDED_SOLID_PAD
        } else {
            0.0
        }
    });
    if padded[0] < 0.0 || padded[3] < 0.0 {
        let left = padded[0].min(padded[3]);
        padded[0] = left;
        padded[3] = left;
    }
    if padded[1] < 0.0 || padded[2] < 0.0 {
        let right = padded[1].min(padded[2]);
        padded[1] = right;
        padded[2] = right;
    }
    padded
}

/// Returns `true` when every pixel in `src` has opaque alpha (`255`).
///
/// Operates strictly on the active tile span (`<= TILE_W` pixels already loaded for blitting),
/// never scanning an atlas page.
#[inline]
pub(in crate::render::cpu_boot) fn is_span_opaque(src: &[[u8; 4]]) -> bool {
    src.iter().fold(0xffu8, |acc, px| acc & px[3]) == 0xff
}

/// Copies a verified-opaque RGBA8 span into a BGRA8 destination span in one tight swizzle loop.
#[inline]
pub(in crate::render::cpu_boot) fn swizzle_opaque_rgba_to_bgra(
    dst: &mut [[u8; 4]],
    src: &[[u8; 4]],
) {
    for (d, s) in dst.iter_mut().zip(src.iter()) {
        *d = [s[2], s[1], s[0], 255];
    }
}

#[cfg(test)]
#[path = "image_sample_tests.rs"]
mod tests;
