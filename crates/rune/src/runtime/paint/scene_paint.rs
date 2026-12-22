//! A picture an app paints itself: boxes, text, icons, images and shapes at device-pixel places,
//! written straight as the painter's [`Instance`]s. No element, commit or build stands between the
//! app's drawing and the pixels, so a frame costs its paint and little else.
//!
//! [`OverlaySpec::scene_paint`](crate::OverlaySpec::scene_paint) hands an overlay's app a
//! [`ScenePaint`]. The type itself knows no window: whoever owns a text system, an image atlas and
//! a painter can fill the fields and paint through it.

use super::content::clip::{apply_rounded_clip_to_instance, clamp_signed_radii, rounded_contains, trim_round_mask};
use super::*;
use crate::Direction;
use crate::pixels::{ImageAtlas, Pixels};
use crate::render::{Kind, LayerSpec};
use crate::runtime::commit::text_layout::{Elision, FIT_SLACK, layout_clamped_final};
use crate::text::{Alignment, Facing, Flow, IconKind, IconSource, TextDir, TextInput};

/// Paint at or below this alpha shows nothing, so it is left out.
const FAINT: f32 = 0.0005;

/// The rectangle some paint shows in, with corners that may be round and edges that may be soft.
/// Each paint is cut by itself: where two overlap under a soft edge, the lower one shows through.
/// Give the clip to [`ScenePaint::open`] to cut them as one picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SceneClip {
    /// The left, top, right and bottom edges.
    rect: [f32; 4],
    /// The radius of each corner `[tl, tr, br, bl]`.
    radii: [f32; 4],
    /// How wide the soft edge inside each side is.
    fade: [f32; 4],
    /// Where each soft edge starts: at its side, or outside it where another clip cut in.
    from: [f32; 4],
}

impl SceneClip {
    /// Clips nothing.
    pub const NONE: Self = Self::new(NO_CLIP);

    /// Shows what lies between the left, top, right and bottom edges `rect`, in device pixels.
    pub const fn new(rect: [f32; 4]) -> Self {
        Self { rect, radii: [0.0; 4], fade: [0.0; 4], from: NO_CLIP }
    }

    /// This clip with corners of `radii` `[tl, tr, br, bl]` in device pixels, none of them more than
    /// half its shorter side: 0 for a square one, negative for continuous ones. Radii that differ
    /// from each other round to half a pixel. To round two corners exactly, give all four their
    /// radius and put the edge between the others outside the window.
    pub fn round(self, radii: [f32; 4]) -> Self {
        Self { radii: clamp_signed_radii(self.rect, radii), ..self }
    }

    /// This clip with edges that show nothing at the side and all of the paint `fade` device pixels
    /// (left, top, right, bottom) further in, in proportion to the distance between. 0 is a hard
    /// edge.
    pub fn soft(self, fade: [f32; 4]) -> Self {
        let mut soft = Self { fade: [0.0; 4], from: NO_CLIP, ..self };
        inherit_fade(&mut soft.fade, &mut soft.from, self.rect, self.rect, fade.map(|width| width.max(0.0)));
        soft
    }

    /// The clip that shows what both this one and `outer` do, if one clip can. It takes two where an
    /// edge of one cuts through a round corner of the other, or where the corners left would not
    /// all keep their radius: then [`ScenePaint::open`] a group under the first, paint in it under
    /// the second, and close it. Paint that both [hold](Self::holds) needs neither.
    pub fn within(self, outer: Self) -> Result<Self, [Self; 2]> {
        let rect = intersect(self.rect, outer.rect);
        let (mut fade, mut from) = (outer.fade, outer.from);
        inherit_fade(&mut fade, &mut from, rect, self.from, self.fade);
        let cut = Self { rect, radii: [0.0; 4], fade, from };
        // The steps a clipping element takes inside another (`open_node_layers`), so that both
        // draw the same.
        let mut clip = outer.rect;
        let mut around = (outer.radii != [0.0; 4]).then_some((outer.rect, outer.radii));
        let mut own = Some((self.rect, self.radii));
        if trim_round_mask(&mut clip, &mut own, false) {
            trim_round_mask(&mut clip, &mut around, true);
        }
        let one = |(mask, radii)| (intersect(clip, mask) == mask).then_some(Self { rect: mask, radii, ..cut });
        match (around, own) {
            (None, None) => Ok(cut),
            (Some(around), None) => one(around).ok_or([cut, Self { rect: around.0, radii: around.1, ..Self::NONE }]),
            (around, Some(own)) => {
                let alone = around.is_none_or(|around| rounded_contains(around, own));
                one(own).filter(|_| alone).ok_or([outer, Self { rect: own.0, radii: own.1, ..self }])
            }
        }
    }

    /// Whether all of what is painted within the box `[x, y, w, h]` shows.
    pub fn holds(self, [x, y, w, h]: [f32; 4]) -> bool {
        let edges = [x, y, x + w, y + h];
        inside_rounded(edges, self.rect, self.radii) && (self.fade == [0.0; 4] || !in_fade(edges, self.rect, self.fade, self.from))
    }

    /// Whether it cuts by more than four straight, hard edges.
    fn shaped(self) -> bool {
        self.radii != [0.0; 4] || self.fade != [0.0; 4]
    }

    /// Its soft edges as an instance carries them. The painter reads a negative width as an even
    /// ramp.
    fn soft_edges(self) -> [u32; 4] {
        crate::render::pack_fade(self.fade.map(|width| if width > 0.0 { -width } else { 0.0 }), self.from, self.rect)
    }

    /// `inst` under this clip. Paint that stays clear of the soft edges and the round corners
    /// doesn't carry them. The painter then fills it as it fills paint under a square clip, and a
    /// straight edge at a part pixel cuts it once: a round clip counts its corners' own coverage
    /// there too.
    fn on(self, mut inst: Instance) -> Instance {
        inst.clip = self.rect;
        inst.fade = [0; 4];
        if !self.shaped() {
            return inst;
        }
        let [x, y, w, h] = inst.rect;
        let reach = if inst.params[1] == KIND_SHADOW { inst.params[2] * 3.0 + 1.0 } else { 0.0 };
        let grown = |by: f32| [x - by, y - by, x + w + by, y + h + by];
        if self.fade != [0.0; 4] && in_fade(grown(reach + 1.0), self.rect, self.fade, self.from) {
            inst.fade = self.soft_edges();
        }
        if self.radii != [0.0; 4] {
            let clear = |edges| inside_rounded(edges, self.rect, self.radii);
            // Past a straight edge, what shows can still be clear of the corners.
            if !clear(grown(reach)) && !clear(intersect(grown(reach + 1.0), self.rect)) {
                apply_rounded_clip_to_instance(&mut inst, self.radii);
            }
        }
        inst
    }
}

/// What an app paints its own picture through (see
/// [`OverlaySpec::scene_paint`](crate::OverlaySpec::scene_paint)).
///
/// Every frame starts from nothing: paint the whole picture, or [`Self::keep`] the last one.
/// Places and lengths are device pixels, and nothing is snapped but the baselines of text: a box
/// at a part pixel draws antialiased there. Colours written `[f32; 4]` are premultiplied sRGB,
/// `[r * a, g * a, b * a, a]`. Later paint covers earlier paint. To fade a part, multiply its
/// opacity into each colour, or draw it between [`Self::open`] and [`Self::close`] to fade it as
/// one.
pub struct ScenePaint<'a> {
    /// The width and height of the window.
    pub size: [f32; 2],
    /// Device pixels per point: a [`TextStyle`](crate::TextStyle) is in points.
    pub scale: f32,
    /// Lays out text and rasterizes glyphs and icons.
    pub text: &'a mut TextSystem,
    /// Holds the images the painter samples.
    pub images: &'a mut ImageAtlas,
    /// What the painter draws, in order.
    pub out: &'a mut Vec<Instance>,
    /// Scratch for one run's glyphs.
    pub quads: &'a mut Vec<GlyphQuad>,
    /// Whether the last picture painted here still stands in the window, as the host has it.
    pub stands: bool,
    /// Whether the app keeps that picture. The host then paints nothing, so leave it to
    /// [`Self::keep`], which asks [`Self::stands`].
    pub kept: bool,
}

impl ScenePaint<'_> {
    /// Leaves the last picture in the window, for a frame in which nothing it shows has changed,
    /// and returns whether that worked. If it did, paint nothing and return. If not, paint the
    /// whole picture: the window is new, was hidden or changed its size or scale, something under
    /// the picture changed, or a font came that its text may have waited for.
    ///
    /// It doesn't look into images, those of the view among them: paint the frame that is to show
    /// what [`Pixels::set`] wrote, or the next picture of an animated one.
    pub fn keep(&mut self) -> bool {
        self.kept = self.stands;
        self.kept
    }

    /// Runs `f`, in which [`crate::text::measure`] and the rest measure with this window's text
    /// system, as they do in a view. Elsewhere they load the fonts again for a copy of their own.
    pub fn measuring<R>(&mut self, f: impl FnOnce() -> R) -> R {
        crate::text::lend(self.text, f)
    }

    /// A box `[x, y, w, h]` with corner `radii` `[tl, tr, br, bl]` (negative for continuous
    /// corners), and a border inside its edge, over the fill: how wide it is, and its colours at
    /// the top and at the bottom of the box.
    pub fn rect(&mut self, rect: [f32; 4], radii: [f32; 4], fill: [f32; 4], border: Option<(f32, [[f32; 4]; 2])>, clip: SceneClip) {
        let (width, [top, bottom]) = border.filter(|(width, [top, bottom])| *width > 0.0 && top[3].max(bottom[3]) > FAINT).unwrap_or_default();
        if !has_area(rect) || (fill[3] <= FAINT && width == 0.0) {
            return;
        }
        let (kind, uv) = if top == bottom { (KIND_RECT, [0.0; 4]) } else { (KIND_GRADIENT, bottom) };
        let inst = Instance {
            radii,
            border: top,
            params: [width, kind, 0.0, 1.0],
            uv,
            ..rect_inst(rect, fill, 0.0, clip.rect, [0.0; 4])
        };
        if fill == [0.0; 4] && kind == KIND_RECT {
            bands::push_ring(self.out, clip.on(inst));
        } else {
            self.out.push(clip.on(inst));
        }
    }

    /// A box `[x, y, w, h]` whose corners are quarters of an ellipse, `radii` wide and tall, as
    /// [`El::radius_xy`](crate::El::radius_xy) rounds one: each radius is held to half of its own
    /// side. `border` is one inside its edge, over the fill: how wide it is, and its colour.
    pub fn oval(&mut self, rect: [f32; 4], [wide, tall]: [f32; 2], fill: [f32; 4], border: Option<(f32, [f32; 4])>, clip: SceneClip) {
        let radius = wide.min(tall);
        if radius <= 0.0 {
            return self.rect(rect, [0.0; 4], fill, border.map(|(width, ink)| (width, [ink; 2])), clip);
        }
        let (width, ink) = border.filter(|(width, ink)| *width > 0.0 && ink[3] > FAINT).unwrap_or_default();
        if !has_area(rect) || (fill[3] <= FAINT && width == 0.0) {
            return;
        }
        self.out.push(clip.on(Instance {
            border: ink,
            params: [width, KIND_RECT, 0.0, 1.0],
            uv: [0.0, tall / wide, 0.0, -2.0],
            ..rect_inst(rect, fill, radius, clip.rect, [0.0; 4])
        }));
    }

    /// A box `[x, y, w, h]` with corner `radii`, filled with a gradient that runs from `stops[0]`
    /// at the point `from` to `stops[1]` at `to`, and holds each end's colour beyond it.
    pub fn linear(&mut self, rect: [f32; 4], radii: [f32; 4], from: [f32; 2], to: [f32; 2], stops: [[f32; 4]; 2], clip: SceneClip) {
        if !has_area(rect) || stops[0][3].max(stops[1][3]) <= FAINT {
            return;
        }
        let (fill, paint) = gradient(rect, from, to, stops);
        self.out.push(clip.on(Instance { rect, radii, fill, clip: clip.rect, ..paint }));
    }

    /// Lays `words` out on one line that runs in `dir`: [`Direction::Auto`] goes by their first
    /// strong letter. Past `width` it ends in "…", as [`El::max_lines`](crate::El::max_lines) with
    /// one line has it. One from right to left starts at the right end of `width`.
    ///
    /// Nothing here keeps the layout: hold on to it, and lay it out again when
    /// `self.text.text_epoch()` changes.
    pub fn line(&mut self, words: &str, style: crate::TextStyle, dir: Direction, width: Option<f32>) -> Rc<BrokenParagraph> {
        let Some(width) = width else {
            return self.text.layout_live_spec(&text_input(words, style, dir), self.scale, None, Alignment::Start);
        };
        let mut spec = TextSpec::new(words.into());
        spec.set_style(style);
        spec.set_dir(text_dir(dir));
        spec.wrap = true;
        spec.max_lines = 1;
        let (laid, cut) = layout_clamped_final(self.text, &spec, words, self.scale, width, Some(width + FIT_SLACK), Alignment::Start, true);
        match cut {
            // A cut line gets `width` and no hair more. `glyphs` counts on one where lines run from right to left.
            Some(cut) if laid.is_rtl() => {
                let left = [&words[..cut.head], Elision::ELLIPSIS, &words[cut.tail..]].concat();
                self.text.layout_live_spec(&text_input(&left, style, Direction::Rtl), self.scale, Some(width + FIT_SLACK), Alignment::Start)
            }
            _ => laid,
        }
    }

    /// Lays `words` out in lines no wider than `width`, as [`El::wrap`](crate::El::wrap) does, each
    /// at the start, in the middle or at the end of that width. They run in `dir`, and nothing here
    /// keeps the layout (see [`Self::line`]).
    pub fn wrapped(&mut self, words: &str, style: crate::TextStyle, dir: Direction, width: f32, align: Align) -> Rc<BrokenParagraph> {
        let align = match align {
            Align::Start => Alignment::Start,
            Align::Center => Alignment::Center,
            Align::End => Alignment::End,
        };
        self.text.layout_live_spec(&text_input(words, style, dir), self.scale, Some(width + FIT_SLACK), align)
    }

    /// Text laid out by [`Self::line`] or [`Self::wrapped`], the top left of its first line's box
    /// at `at`. Baselines land on whole pixels. `fill` is what it draws in, and `color` that same
    /// ink before any fade, by whose lightness Windows weighs a glyph's edges.
    pub fn glyphs(&mut self, laid: &Rc<BrokenParagraph>, at: [f32; 2], color: Color, fill: [f32; 4], clip: SceneClip) {
        if fill[3] <= FAINT {
            return;
        }
        // Lines from right to left end where the layout does, a hair past the width asked for.
        let past = laid.is_rtl() && laid.alignment() == Alignment::Start && laid.layout_max_advance() < 1e6;
        let at = if past { [at[0] - FIT_SLACK, at[1]] } else { at };
        self.quads.clear();
        self.text.set_glyph_inks(color, &[]);
        self.text.glyphs_in_lines_cached(laid, 0..laid.len(), at, 1.0, false, self.quads);
        let exponent = self.text.coverage_exponent(fill);
        for q in self.quads.iter() {
            let [x, y, w, h] = q.rect;
            if y > clip.rect[3] || y + h < clip.rect[1] || x > clip.rect[2] || x + w < clip.rect[0] {
                continue;
            }
            let inst = if q.color == 0 {
                let mut inst = blend::glyph(q, fill, clip.rect, [0.0; 4]);
                inst.params[3] = exponent;
                Some(inst)
            } else {
                glyph_or_image(q, self.text, self.images, fill, clip.rect, [0.0; 4])
            };
            self.out.extend(inst.map(|inst| clip.on(inst)));
        }
    }

    /// An icon in the middle of `rect`, as wide and high as its shorter side, drawn where that is to
    /// an eighth of a pixel. `fill` tints a monochrome one. A colour icon takes only its alpha, and
    /// `color` where it asks for `currentColor`. A build without the `svg` feature draws that one in
    /// `fill` too.
    pub fn icon(&mut self, source: &IconSource, rect: [f32; 4], color: Color, fill: [f32; 4], clip: SceneClip) {
        let side = rect[2].min(rect[3]);
        if side <= 1e-4 || fill[3] <= FAINT {
            return;
        }
        let at = [rect[0] + (rect[2] - side) * 0.5, rect[1] + (rect[3] - side) * 0.5];
        if self.text.icon_kind_source(source) == IconKind::Color
            && let Some(pixels) = self.text.color_icon_scaled_source(source, side.round().max(1.0) as u32, color, false, 1.0)
        {
            let inst = image_inst(self.images, pixels, [at[0], at[1], side, side], 0.0, fill[3]);
            self.out.extend(inst.map(|inst| clip.on(inst)));
            return;
        }
        if let Some(q) = self.text.icon_quad_placed_source(source, side, at, Facing::Upright, 1.0) {
            let [x, y, canvas, _] = q.rect;
            self.out.push(clip.on(blend::icon_inst(&q, [x, y], canvas, 0.0, fill, clip.rect, [0.0; 4])));
        }
    }

    /// `pixels` stretched over the box `rect`, with corners of `radius`. An animated image shows
    /// its first frame.
    ///
    /// [`Pixels::set`] wakes no overlay for an image that is only drawn here: ask for the frame with
    /// [`OverlayHandle::redraw`](crate::OverlayHandle::redraw), and don't [`Self::keep`] in it. While
    /// the view shows an image or a colour glyph of its own, each new `Pixels` drawn here is held
    /// until the view builds or the overlay rests, so write into one rather than draw a new one a frame.
    pub fn image(&mut self, pixels: &Pixels, rect: [f32; 4], radius: f32, opacity: f32, clip: SceneClip) {
        if has_area(rect)
            && opacity > FAINT
            && let Some(inst) = image_inst(self.images, pixels, rect, radius, opacity)
        {
            self.out.push(clip.on(inst));
        }
    }

    /// The shadow of a box `rect` with corners of `radius`, blurred over `blur` pixels as CSS
    /// blurs one. It is drawn under the box too, so paint the box after it.
    pub fn shadow(&mut self, rect: [f32; 4], radius: f32, blur: f32, fill: [f32; 4], clip: SceneClip) {
        if !has_area(rect) || blur <= 0.0 || fill[3] <= FAINT {
            return;
        }
        let params = [0.0, KIND_SHADOW, (blur * 0.5).max(0.5), 1.0];
        self.out.push(clip.on(Instance { params, ..rect_inst(rect, fill, radius, clip.rect, [0.0; 4]) }));
    }

    /// A shape with its origin at `at` and `zoom` pixels to its unit. A filled path keeps its
    /// triangles in the [`Shape`] when it was added as an [`Area`](crate::Area): hold on to such a
    /// shape, and only its place is worked out each frame.
    pub fn shape(&mut self, shape: &Shape, at: [f32; 2], zoom: f32, opacity: f32, clip: SceneClip) {
        if opacity <= FAINT {
            return;
        }
        let start = self.out.len();
        // Faded alone, pieces show through each other where they overlap. These fade as one picture.
        let as_one = opacity < 1.0 && shape.overlaps();
        let (opacity, clip) = if as_one {
            self.open([0.0; 4], opacity, clip);
            (1.0, SceneClip::NONE)
        } else {
            (opacity, clip)
        };
        let first = self.out.len();
        shape::push_shape(
            self.out,
            shape,
            at,
            [zoom; 2],
            zoom,
            zoom,
            shape::RectSnap::Exact { origin: at },
            None,
            opacity,
            true,
            clip.rect,
            [0.0; 4],
            None,
        );
        if clip.shaped() {
            for inst in &mut self.out[first..] {
                *inst = clip.on(*inst);
            }
        }
        if as_one {
            let Some((x0, y0, x1, y1)) = self.out.get(first).map(Instance::layer_bounds_non_scope) else {
                self.out.truncate(start);
                return;
            };
            // The painter grows it by the pieces that follow.
            self.out[start].rect = [x0, y0, x1 - x0, y1 - y0];
            self.close();
        }
    }

    /// Starts a group that draws as one picture at `opacity`, up to the matching [`Self::close`],
    /// without which none of it shows. `bounds` `[x, y, w, h]` holds what the group paints. A group
    /// costs an extra pass over its pixels: a fade that is the same with each part faded alone should
    /// go into the colours.
    pub fn open(&mut self, bounds: [f32; 4], opacity: f32, clip: SceneClip) {
        let mut group = Instance::begin_layer(bounds, clip.rect, LayerSpec { opacity, ..LayerSpec::default() });
        group.fade = clip.soft_edges();
        group.round_clip_corners(clip.radii);
        self.out.push(group);
    }

    /// Starts a group as [`Self::open`] does, whole but for a round hole. `hole` is its middle
    /// `[x, y]`, the radius up to which nothing of the group shows and the one from which all of it
    /// does, with an even ramp between them, as [`El::cutout_circle`](crate::El::cutout_circle) cuts
    /// it: a negative radius counts as none, and the second is no smaller than the first. The ramp
    /// is at least a pixel wide, so two equal radii cut an antialiased edge.
    pub fn open_around(&mut self, bounds: [f32; 4], hole: [f32; 4], clip: SceneClip) {
        self.open(bounds, 1.0, clip);
        if let Some(group) = self.out.last_mut() {
            let [x, y, inner, outer] = hole;
            let inner = inner.max(0.0);
            group.radii = [x, y, inner, outer.max(inner)];
        }
    }

    /// Ends the group the last [`Self::open`] or [`Self::open_around`] started. One without a hole
    /// that turned out to hold a single paint becomes that paint, faded and cut as the group was, and
    /// costs no pass. Around a hole, only an image or a box without oval corners costs none.
    pub fn close(&mut self) {
        let mut inner = 0;
        let start = self.out.iter().rposition(|inst| {
            match inst.kind() {
                Some(Kind::LayerEnd) => inner += 1,
                Some(Kind::Layer) if inner == 0 => return true,
                Some(Kind::Layer) => inner -= 1,
                _ => {}
            }
            false
        });
        if let Some(start) = start {
            crate::render::end_layer(self.out, &mut [], &mut Vec::new(), start, 0);
        }
    }
}

/// Whether `[x, y, w, h]` has a width and a height. A box without one would still shade a line of
/// half covered pixels.
fn has_area(rect: [f32; 4]) -> bool {
    rect[2] > 0.0 && rect[3] > 0.0
}

/// `words` to lay out in one style, in paragraphs that run in `dir`.
fn text_input(words: &str, style: crate::TextStyle, dir: Direction) -> TextInput<'_> {
    TextInput { dir: text_dir(dir), ..TextInput::plain(words, &[], style) }
}

fn text_dir(dir: Direction) -> TextDir {
    match dir {
        Direction::Ltr => TextDir::Fixed(Flow::Ltr),
        Direction::Rtl => TextDir::Fixed(Flow::Rtl),
        Direction::Auto => TextDir::Auto,
    }
}

/// `pixels` over `rect` at `opacity`. None when the atlas has no room for them.
fn image_inst(images: &mut ImageAtlas, pixels: &Pixels, rect: [f32; 4], radius: f32, opacity: f32) -> Option<Instance> {
    let placed = images.place(pixels, [rect[2], rect[3]])?;
    Some(Instance {
        params: [placed.page as f32, KIND_IMAGE, placed_image_flags(&placed) as f32, 1.0],
        uv: placed.rect.map(|v| v as f32),
        ..rect_inst(rect, [0.0, 0.0, 0.0, opacity], radius, NO_CLIP, [0.0; 4])
    })
}

/// The fill and the rest of an instance that draws a two-stop gradient over `rect`.
///
/// One that runs straight down and reaches past the box at both ends is `KIND_GRADIENT` between the
/// colours it has at the top and bottom edges, of which the painter fills a row at a time. Any other
/// is an angled `KIND_RADIAL`: `uv` is the step of `t` per pixel, `t` is a half at the box's middle,
/// and `params` holds the stops. A stop at 1.5 or more would read as an open one, so a gradient
/// whose middle lies before its start runs from its other end.
fn gradient(rect: [f32; 4], from: [f32; 2], to: [f32; 2], stops: [[f32; 4]; 2]) -> ([f32; 4], Instance) {
    let blank = rect_inst(rect, [0.0; 4], 0.0, NO_CLIP, [0.0; 4]);
    let (top, bottom) = (rect[1], rect[1] + rect[3]);
    let (high, low) = if from[1] <= to[1] { (from[1], to[1]) } else { (to[1], from[1]) };
    if from[0] == to[0] && high < low && high <= top && low >= bottom {
        let at = |y: f32| -> [f32; 4] {
            let t = (y - from[1]) / (to[1] - from[1]);
            // The ends exactly, which a mix can miss by a bit.
            if t <= 0.0 { stops[0] } else if t >= 1.0 { stops[1] } else { std::array::from_fn(|k| stops[0][k] + (stops[1][k] - stops[0][k]) * t) }
        };
        return (at(top), Instance { params: [0.0, KIND_GRADIENT, 0.0, 1.0], uv: at(bottom), ..blank });
    }
    let run = |from: [f32; 2], to: [f32; 2]| {
        let d = [to[0] - from[0], to[1] - from[1]];
        let n = (d[0] * d[0] + d[1] * d[1]).max(1e-6);
        let uv = [d[0] / n, d[1] / n];
        let middle = [rect[0] + rect[2] * 0.5 - from[0], rect[1] + rect[3] * 0.5 - from[1]];
        (uv, middle[0] * uv[0] + middle[1] * uv[1])
    };
    let (uv, middle) = run(from, to);
    let (uv, middle, [first, last]) = if middle > 0.0 {
        (uv, middle, stops)
    } else {
        let (uv, middle) = run(to, from);
        (uv, middle, [stops[1], stops[0]])
    };
    (first, Instance { border: last, params: [0.5 - middle, KIND_RADIAL, 0.0, 1.5 - middle], uv: [uv[0], uv[1], 0.0, 0.0], ..blank })
}

/// The frame an app paints itself, in lists whoever paints it keeps from one to the next.
#[derive(Default)]
pub(crate) struct SceneFrame {
    /// What the painter draws, in order: the elements' instances, then the scene's.
    pub(crate) out: Vec<Instance>,
    quads: Vec<GlyphQuad>,
    /// Told to the app: whether the last frame painted still stands in the window.
    pub(crate) stands: bool,
    /// The app's answer: it stays, and there is nothing in `out` to paint.
    pub(crate) kept: bool,
    /// Whether the app asked for another frame.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub(crate) again: bool,
}

impl SceneFrame {
    /// Frees the lists, which each frame fills from nothing.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub(crate) fn rest(&mut self) {
        (self.out, self.quads) = Default::default();
    }
}

impl RuntimeCore {
    /// Lists in `frame` what to draw: this runtime's own instances, then what `paint` adds.
    /// Returns whether `paint` wants another frame.
    fn record_scene(&mut self, frame: &mut SceneFrame, size: (u32, u32), paint: &mut dyn FnMut(&mut ScenePaint<'_>) -> bool) -> bool {
        // Glyphs and strokes rasterized here change nothing the elements drew, so they mustn't
        // cost the next step its idle skip.
        let stamp = self.idle_stamp_loop_snapshot();
        let (mut pages, mut outlines, mut pictures) = (0u32, false, false);
        for inst in &self.instances {
            if inst.params[1] == KIND_GLYPH {
                outlines |= inst.radii[3] > 0.0;
                pages |= 1u32.checked_shl(inst.params[2] as u32).unwrap_or(0);
            }
            pictures |= inst.params[1] == KIND_IMAGE;
        }
        // A build starts the text system's frame, for the one picture painted after it, and the
        // commit before it lets go of layouts nothing measures any more. Without them the ages of
        // both stand still, and the pages the kept instances sample have to be named. A full atlas
        // lets go of no page this frame has named or painted from.
        if std::mem::take(&mut self.paint.keep.frame_paint_passes) == 0 {
            if let Some(after) = self.text.begin_frame_with_pins(pages, outlines) {
                self.schedule_wakes([after]);
            }
            self.text.end_commit();
        }
        shape::begin_stroke_frame();
        frame.out.clear();
        frame.out.extend_from_slice(&self.instances);
        let mut scene = ScenePaint {
            size: [size.0 as f32, size.1 as f32],
            scale: self.env.scale,
            text: &mut self.text,
            images: &mut self.images,
            out: &mut frame.out,
            quads: &mut frame.quads,
            stands: frame.stands,
            kept: false,
        };
        let again = paint(&mut scene);
        (frame.kept, frame.again) = (scene.kept, again);
        shape::end_stroke_frame();
        // The end of a frame lets go of images nothing placed in it. The elements place theirs only
        // when they build, so a runtime that shows one waits for that.
        if !pictures && !frame.kept {
            self.images.end_frame();
        }
        self.sync_idle_stamp_after_loop_step(stamp, false, false);
        again
    }
}

impl<S: 'static> Runtime<S> {
    /// Lists in `frame` what to draw when the app paints its own picture through `paint`, over the
    /// elements. Returns whether it asks for another frame.
    pub(crate) fn paint_scene(&mut self, paint: fn(&mut S, &mut ScenePaint<'_>) -> bool, frame: &mut SceneFrame, size: (u32, u32)) -> bool {
        let (core, app) = self.split_mut();
        let state = app.state;
        core.record_scene(frame, size, &mut |scene| app_call!(paint, &mut *state, scene))
    }

    /// What [`OverlaySpec::scene_paint`](crate::OverlaySpec::scene_paint) shows in a window of this
    /// runtime's size: the last frame's elements with the picture `paint` draws over them, as
    /// straight-alpha sRGB [`Pixels`]. For an app's own tests of what it paints.
    ///
    /// ```
    /// use rune::{Env, Runtime, SceneClip, el};
    ///
    /// let mut rt = Runtime::new((), |_, _| el(), (40.0, 20.0), Env::new(true, 1.0));
    /// rt.frame(0.0);
    /// let drawn = rt.capture_scene_pixels(|_, scene| {
    ///     scene.rect([0.0, 0.0, 40.0, 20.0], [0.0; 4], [1.0, 0.0, 0.0, 1.0], None, SceneClip::NONE);
    ///     false
    /// });
    /// assert_eq!(drawn.unwrap().rgba()[..4], [255, 0, 0, 255]);
    /// ```
    pub fn capture_scene_pixels(&mut self, paint: fn(&mut S, &mut ScenePaint<'_>) -> bool) -> Result<Pixels, String> {
        let (w, h) = self.viewport;
        let px = |side: f32| (side * self.env.scale).round().max(1.0) as u32;
        let size = (px(w), px(h));
        let mut frame = SceneFrame::default();
        self.paint_scene(paint, &mut frame, size);
        let core = self.core_mut();
        let picture = crate::render::SubtreeCapture {
            instances: frame.out,
            size,
            srgb_blend: core.srgb_blend(),
            fade_stops: core.fade_stops(),
            font_smoothing: core.font_smoothing(),
            has_surfaces: false,
            element_shaders: Vec::new(),
            layer_masks: Vec::new(),
            layer_motion_blurs: Vec::new(),
            layer_scroll_fade_blurs: Vec::new(),
            layer_drop_shadows: Vec::new(),
            backdrop_filters: Vec::new(),
            effect_backdrops: Vec::new(),
        };
        crate::render::cpu_boot::subtree::paint_prepared_subtree_pixels(&picture, "scene", &mut core.text.atlas, &core.images, None)
    }
}

#[cfg(test)]
#[path = "scene_paint_tests.rs"]
mod tests;
