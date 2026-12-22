//! An icon's markup read once: its shapes, transforms, paints and groups, as numbers in its own
//! units. An icon that slides takes a mask for each eighth of a pixel it is drawn at, and one that
//! grows a mask for each size. Most of what each cost was reading the markup again.

use std::ops::Range;

use rune_svg::{Cap, Fill, Join, Point, Transform};

use super::area::{Pen, Shape};
use super::convex::{self, El};
use super::dynamic::{IconCacheKey, IconData};
use super::{NON_RENDERING, attr, clip, ctm_is_safe, dash, element_path, element_shape, opacity, paint_shape_clipped, then, transform, union, view_box};
use crate::FxHashMap;

/// Paint attributes SVG passes from a group to the elements inside it.
const INHERITED: [&str; 11] = [
    "fill", "stroke", "stroke-width", "stroke-linecap", "stroke-linejoin", "stroke-miterlimit", "fill-rule", "fill-opacity", "stroke-opacity", "stroke-dasharray", "stroke-dashoffset",
];

/// What an icon draws, in the order of its markup.
pub(crate) struct Drawing {
    view_box: [f32; 4],
    steps: Box<[Step]>,
}

enum Step {
    /// An element that holds others, up to its `Close`.
    Open { transform: Option<Transform>, group: Option<Group> },
    Close,
    Paint(Paint),
}

/// What a `<g>` does to all it holds.
struct Group {
    alpha: f32,
    clip: Option<Clip>,
}

/// A `clip-path="url(#id)"`: where the body names the id, and where it says how large the clipped
/// thing is, a shape's own element or all that follows a group's.
struct Clip {
    id: Range<usize>,
    of: Range<usize>,
}

struct Paint {
    transform: Option<Transform>,
    elements: Box<[El]>,
    /// What Blink draws the element as when that is no path.
    shape: Option<Shape<'static>>,
    fill: Option<(Fill, f32)>,
    stroke: Option<Stroke>,
    clip: Option<Clip>,
}

struct Stroke {
    pen: Pen,
    /// `vector-effect="non-scaling-stroke"`.
    keeps_width: bool,
    alpha: f32,
}

/// Where a mask lies: `px` × `px` device pixels at `origin`, the icon `size` across and `inset` in.
#[derive(Clone, Copy)]
pub(super) struct Canvas {
    pub px: u32,
    pub size: f32,
    pub inset: Point,
    pub origin: Point,
}

/// Where `part`, cut out of `body`, lies in it.
fn span(body: &str, part: &str) -> Range<usize> {
    let from = part.as_ptr().addr() - body.as_ptr().addr();
    from..from + part.len()
}

impl Drawing {
    pub(super) fn read(body: &str, view_box: [f32; 4]) -> Self {
        /// An open element: its text if it is a group's, and whether anything in it can paint. Only
        /// such a one has its `Open` and `Close` among the steps.
        struct Scope<'a> {
            group: Option<&'a str>,
            paints: bool,
        }
        let clips = body.contains("clipPath");
        let clip_of = |el: &str, of: Range<usize>| {
            clips.then(|| clip::clip_path_ref(el)).flatten().map(|id| Clip { id: span(body, id), of })
        };
        let diagonal = dash::view_box_diagonal(view_box);
        let mut steps = Vec::new();
        let mut scopes: Vec<Scope> = Vec::new();
        let mut elements = 0usize;
        let mut rest = body;
        while let Some(el) = clip::next_tag(&mut rest) {
            if el.starts_with("</") {
                if scopes.pop().is_some_and(|scope| scope.paints) {
                    steps.push(Step::Close);
                }
                continue;
            }
            elements += 1;
            if elements > 1024 || scopes.len() >= 64 {
                break;
            }
            let tag = el.trim_start_matches('<').split_whitespace().next().unwrap_or("").trim_end_matches('/');
            let open = !el.ends_with('/');
            let paints = scopes.last().is_none_or(|scope| scope.paints) && attr(el, "display") != Some("none") && !NON_RENDERING.contains(&tag);
            let placed = attr(el, "transform").map(transform);
            if tag == "g" || tag == "a" || tag == "svg" {
                if open {
                    if paints {
                        let group = Group { alpha: opacity(attr(el, "opacity")), clip: clip_of(el, span(body, rest)) };
                        steps.push(Step::Open { transform: placed, group: Some(group) });
                    }
                    scopes.push(Scope { group: Some(el), paints });
                }
                continue;
            }
            let groups = scopes.iter().rev().filter_map(|scope| scope.group);
            if paints && let Some(paint) = Paint::read(el, groups, placed, clip_of(el, span(body, el)), diagonal) {
                steps.push(Step::Paint(paint));
            }
            if open {
                // Only a group's children paint.
                scopes.push(Scope { group: None, paints: false });
            }
        }
        Drawing { view_box, steps: steps.into() }
    }

    /// The drawing's coverage, row by row. `body` is the text it was read from.
    pub(super) fn cover(&self, body: &str, canvas: Canvas, stroke_scale: f32) -> Vec<u8> {
        /// An open group: its transform to device pixels, whether it paints at all, and whether it
        /// fades or clips what it holds as one, drawn into its own layer.
        struct Scope {
            ctm: Transform,
            paints: bool,
            layer: bool,
        }
        let Canvas { px, size, inset, origin } = canvas;
        let len = px as usize * px as usize;
        let mut acc = vec![0u8; len];
        let mut buf = vec![0u8; len];
        let clips = clip::ClipDefs::parse(if self.clips() { body } else { "" });
        let masks = !clips.is_empty();
        // Each open group with an `opacity` and/or `clip-path`: what it holds so far.
        let mut layers: Vec<Layer> = Vec::new();
        let fit = view_box::transform(self.view_box, size);
        let root = Scope { ctm: Transform { x: fit.x + inset.x, y: fit.y + inset.y, ..fit }, paints: true, layer: false };
        let mut scopes: Vec<Scope> = Vec::new();
        for step in &*self.steps {
            let up = scopes.last().unwrap_or(&root);
            let placed = |transform: &Option<Transform>| transform.map_or(up.ctm, |t| then(t, up.ctm));
            match step {
                Step::Close => {
                    if scopes.pop().is_some_and(|scope| scope.layer) {
                        pop_layer(&mut layers, &mut acc);
                    }
                }
                Step::Open { transform, group } => {
                    let ctm = placed(transform);
                    let mut paints = up.paints && ctm_is_safe(ctm);
                    let mut layer = false;
                    if let Some(group) = group.as_ref().filter(|_| paints) {
                        let mask = group.clip.as_ref().filter(|_| masks)
                            .and_then(|c| clips.resolve_group_mask(&body[c.id.clone()], ctm, origin, px, &body[c.of.clone()]));
                        if mask.as_deref().is_some_and(clip::is_empty_mask) {
                            paints = false;
                        } else if group.alpha < 1.0 || mask.is_some() {
                            layer = layers.len() < clip::MAX_LAYERS;
                            if layer {
                                layers.push(Layer { buf: vec![0u8; len], alpha: group.alpha, clip: mask });
                            } else if mask.is_some() {
                                // Never leak unclipped pixels if nesting exceeds MAX_LAYERS.
                                paints = false;
                            }
                        }
                    }
                    scopes.push(Scope { ctm, paints, layer });
                }
                Step::Paint(paint) => {
                    let ctm = placed(&paint.transform);
                    if !(up.paints && ctm_is_safe(ctm)) {
                        continue;
                    }
                    let mask = paint.clip.as_ref().filter(|_| masks).and_then(|c| {
                        clips.resolve_shape_mask(&body[c.id.clone()], ctm, origin, px, || clip::shape_bbox(&body[c.of.clone()], &paint.elements))
                    });
                    if mask.as_deref().is_some_and(clip::is_empty_mask) {
                        continue;
                    }
                    let into: &mut [u8] = layers.last_mut().map_or(&mut acc, |l| &mut l.buf);
                    // A clip cuts a fill and a stroke together, once both are drawn.
                    let mut both = (mask.is_some() && paint.fill.is_some() && paint.stroke.is_some()).then(|| vec![0u8; len]);
                    let direct = if both.is_some() { None } else { mask.as_deref() };
                    paint.cover(ctm, canvas, stroke_scale, direct, &mut buf, both.as_deref_mut().unwrap_or(&mut *into));
                    if let (Some(mut both), Some(mask)) = (both, mask.as_deref()) {
                        clip::mul_mask(&mut both, mask);
                        union(into, &both, 1.0);
                    }
                }
            }
        }
        // A group left open still ends at the body's end.
        while !layers.is_empty() {
            pop_layer(&mut layers, &mut acc);
        }
        acc
    }

    /// The bytes its lists take.
    fn weight(&self) -> usize {
        let elements = |step: &Step| if let Step::Paint(paint) = step { size_of_val(&*paint.elements) } else { 0 };
        size_of_val(&*self.steps) + self.steps.iter().map(elements).sum::<usize>()
    }

    /// Whether `cover` looks into the body again.
    fn clips(&self) -> bool {
        self.steps.iter().any(|step| match step {
            Step::Open { group: Some(group), .. } => group.clip.is_some(),
            Step::Paint(paint) => paint.clip.is_some(),
            _ => false,
        })
    }
}

impl Paint {
    /// `groups` are the texts of the groups `el` lies in, the innermost first.
    fn read<'a>(el: &'a str, groups: impl Iterator<Item = &'a str> + Clone, transform: Option<Transform>, clip: Option<Clip>, diagonal: f32) -> Option<Self> {
        let d = element_path(el).filter(|d| d.len() <= 128 * 1024)?;
        // The element's own attribute, else the innermost group's that sets it.
        let get = |name: &str| {
            attr(el, name).or_else(|| groups.clone().find_map(|g| attr(g, name)).filter(|_| INHERITED.contains(&name)))
        };
        let strokes = get("stroke").is_some_and(|v| v != "none");
        let fills = get("fill").map_or(!strokes, |v| v != "none");
        let whole = opacity(attr(el, "opacity"));
        let fill = fills.then(|| {
            let rule = if get("fill-rule") == Some("evenodd") { Fill::EvenOdd } else { Fill::NonZero };
            (rule, whole * opacity(get("fill-opacity")))
        });
        let stroke = strokes.then(|| {
            let cap = match get("stroke-linecap") {
                Some("round") => Cap::Round,
                Some("square") => Cap::Square,
                _ => Cap::Butt,
            };
            let join = match get("stroke-linejoin") {
                Some("round") => Join::Round,
                Some("bevel") => Join::Bevel,
                _ => Join::Miter,
            };
            // Here a value that can't be read counts as none, and the next group's is taken.
            let texts = || std::iter::once(el).chain(groups.clone());
            let array = texts().find_map(|t| dash::parse_dash_array(attr(t, "stroke-dasharray")?, diagonal, false));
            let dash = array.filter(|array| !array.is_none()).map(|array| dash::StrokeDashSpec {
                array,
                offset: texts().find_map(|t| dash::parse_dash_len(attr(t, "stroke-dashoffset")?, diagonal, true)).unwrap_or(0.0),
                path_length: attr(el, "pathLength").and_then(dash::parse_path_length),
            });
            Stroke {
                pen: Pen {
                    width: get("stroke-width").and_then(|v| v.trim_end_matches("px").parse().ok()).unwrap_or(1.0),
                    cap,
                    join,
                    miter_limit: get("stroke-miterlimit").and_then(|v| v.parse().ok()).unwrap_or(4.0),
                    dash,
                },
                keeps_width: attr(el, "vector-effect").is_some_and(|v| v.trim() == "non-scaling-stroke"),
                alpha: whole * opacity(get("stroke-opacity")),
            }
        });
        // Skia's elements: an arc stays the conics Blink's `SkPath::arcTo` makes.
        Some(Paint { transform, elements: convex::parse(&d).into(), shape: element_shape(el), fill, stroke, clip })
    }

    fn cover(&self, ctm: Transform, Canvas { px, origin, .. }: Canvas, stroke_scale: f32, mask: Option<&[u8]>, buf: &mut [u8], into: &mut [u8]) {
        let path = Shape::Path(&self.elements);
        let shape = self.shape.as_ref().unwrap_or(&path);
        if let Some((rule, alpha)) = self.fill {
            paint_shape_clipped(shape, ctm, origin, px, None, rule, alpha, mask, buf, into);
        }
        if let Some(Stroke { pen, keeps_width, alpha }) = &self.stroke {
            // The transform scales the width with the geometry.
            let pen = Pen { width: if *keeps_width { pen.width } else { pen.width * stroke_scale }, ..*pen };
            if pen.width.is_finite() && pen.width > 0.0 {
                paint_shape_clipped(shape, ctm, origin, px, Some(&pen), Fill::NonZero, *alpha, mask, buf, into);
            }
        }
    }
}

/// An isolated group layer for group `opacity` and/or `clip-path`.
struct Layer {
    buf: Vec<u8>,
    alpha: f32,
    clip: Option<Vec<u8>>,
}

fn pop_layer(layers: &mut Vec<Layer>, acc: &mut [u8]) {
    if let Some(mut top) = layers.pop() {
        if let Some(mask) = &top.clip {
            clip::mul_mask(&mut top.buf, mask);
        }
        union(layers.last_mut().map_or(acc, |l| &mut l.buf), &top.buf, top.alpha);
    }
}

static DRAWINGS_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.text.icon_drawings");

/// The drawings of icons that move or grow, for the masks they take next. All go at rest.
pub(crate) struct Drawings {
    kept: FxHashMap<IconCacheKey, Drawing>,
    lease: procwatch::Lease,
}

impl Default for Drawings {
    fn default() -> Self { Self { kept: FxHashMap::default(), lease: procwatch::Lease::empty(&DRAWINGS_GAUGE) } }
}

impl Drawings {
    /// Bytes kept at the most: some fifty icons of the usual two or three paths.
    pub(super) const MOST_BYTES: usize = 96 * 1024;
    pub(super) const MOST: usize = 64;

    /// The drawing of `icon`, read now or before. `None` for one that needs its body again for each
    /// mask, a clip's or a moving picture's, for one too long to keep, and for one without a box.
    /// One too heavy to keep lies in `once`, for the mask it was read for.
    pub(crate) fn of<'a>(&'a mut self, key: IconCacheKey, icon: IconData<'_>, once: &'a mut Option<Drawing>) -> Option<&'a Drawing> {
        if !self.kept.contains_key(&key) {
            if icon.body.len() > 32 * 1024 || ["clipPath", "<animate", "<set"].iter().any(|word| icon.body.contains(word)) {
                return None;
            }
            let drawing = Drawing::read(icon.body, icon.view_box()?);
            let weight = drawing.weight();
            if weight > Self::MOST_BYTES {
                return Some(once.insert(drawing));
            }
            if self.kept.len() == Self::MOST || self.lease.bytes() + weight > Self::MOST_BYTES {
                self.clear();
            }
            self.lease.set(self.lease.bytes() + weight);
            self.kept.insert(key, drawing);
        }
        self.have(key)
    }

    /// The drawing of an icon that was read before.
    pub(crate) fn have(&self, key: IconCacheKey) -> Option<&Drawing> { self.kept.get(&key) }

    pub(crate) fn clear(&mut self) { *self = Self::default(); }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize { self.kept.len() }

    #[cfg(test)]
    pub(super) fn bytes(&self) -> usize { self.lease.bytes() }
}
