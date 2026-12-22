//! The oracle for [`ScenePaint`]: one picture drawn as elements and drawn through the scene must
//! leave the CPU painter with the same bytes, at every scale, opacity and offset.

use super::*;
use crate::render::cpu_boot::{CpuPainter, Scene as Frame, Target, attach_text};
use crate::{Direction, Icon, LineCap, Path, ShapeGradient, TextStyle, canvas, el, icon, text};

/// The window, in device pixels: whole points at every scale below.
const WINDOW: (u32, u32) = (480, 300);
const SCALES: [f32; 4] = [1.0, 1.25, 1.5, 2.0];
const ALPHAS: [f32; 3] = [0.25, 0.5, 1.0];
/// Offsets in device pixels. Elements hold places in points and to a 64th of a pixel. A multiple of
/// 15 64ths comes back from both the same at every scale, and so do whole multiples of 15 pixels.
const SHIFTS: [[f32; 2]; 3] = [[0.0, 0.0], [0.46875, 0.703125], [0.234375, 0.46875]];

static CHECK: Icon = Icon { name: "scene-check", view: 24.0, body: r#"<path d="M4 12.5l5 5L20 6.5" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"# };
static BADGE: Icon = Icon { name: "scene-badge", view: 24.0, body: r##"<circle cx="12" cy="12" r="10" fill="#2f7cf6"/><path d="M7 12h10" stroke="#ffffff" stroke-width="2"/>"## };

const INK: Color = Color { r: 0.82, g: 0.86, b: 0.9, a: 1.0 };
const BLUE: Color = Color { r: 0.03, g: 0.2, b: 0.9, a: 1.0 };
const LINE: TextStyle = TextStyle::new(13.0, 480.0).lh(16.575);

/// One thing in a picture. Places are device pixels, shapes and text styles are in points.
#[derive(Clone)]
enum Piece {
    Rect { rect: [f32; 4], radius: f32, fill: Color },
    Oval { rect: [f32; 4], radii: [f32; 2], fill: Color, line: Option<(f32, Color)> },
    Bordered { rect: [f32; 4], radius: f32, fill: Color, width: f32, ink: Color },
    Rim { rect: [f32; 4], radius: f32, width: f32, stops: [Color; 2] },
    Gradient { rect: [f32; 4], radius: f32, stops: [Color; 2] },
    Shadow { rect: [f32; 4], radius: f32, blur: f32, ink: Color },
    Words { at: [f32; 2], width: Option<f32>, wrap: Option<Align>, dir: Direction, style: TextStyle, words: &'static str, ink: Color },
    Icon { rect: [f32; 4], icon: &'static Icon, ink: Color, snaps: bool },
    Image { rect: [f32; 4], radius: f32, pixels: Pixels },
    Shape { rect: [f32; 4], shape: Shape },
    Clip { rect: [f32; 4], radius: f32, inside: Vec<Piece> },
    Soft { rect: [f32; 4], fade: [f32; 4], inside: Vec<Piece> },
    Group { rect: [f32; 4], alpha: f32, inside: Vec<Piece> },
    Holed { rect: [f32; 4], radius: f32, hole: [f32; 4], inside: Vec<Piece> },
}

struct Page {
    scale: f32,
    alpha: f32,
    pieces: Vec<Piece>,
    /// What the scene answers when asked whether it still moves.
    again: bool,
}

impl Page {
    fn new(scale: f32, alpha: f32, pieces: Vec<Piece>) -> Page {
        Page { scale, alpha, pieces, again: false }
    }

    fn points(&self) -> (f32, f32) {
        (WINDOW.0 as f32 / self.scale, WINDOW.1 as f32 / self.scale)
    }
}

/// The picture as elements, each fading its own paint.
fn elements(page: &Page, _: &mut Cx<Page>) -> El {
    let (w, h) = page.points();
    el().size(w, h).children(page.pieces.iter().map(|piece| element(piece, page, [0.0; 2])))
}

fn element(piece: &Piece, page: &Page, from: [f32; 2]) -> El {
    let s = page.scale;
    let place = |e: El, [x, y, w, h]: [f32; 4]| e.absolute((x - from[0]) / s, (y - from[1]) / s).size(w / s, h / s).pixel_snap(false);
    match piece {
        Piece::Rect { rect, radius, fill } => place(el(), *rect).radius(radius / s).fill(*fill).opacity(page.alpha),
        Piece::Oval { rect, radii: [wide, tall], fill, line: None } => place(el(), *rect).radius_xy(wide / s, tall / s).fill(*fill).opacity(page.alpha),
        Piece::Oval { rect, radii: [wide, tall], fill, line: Some((width, ink)) } => {
            let oval = place(el(), *rect).radius_xy(wide / s, tall / s).fill(fill.alpha(fill.a * page.alpha));
            oval.border(width / s, ink.alpha(ink.a * page.alpha))
        }
        // An element's opacity makes its border hide the fill under it. Two paints of their own
        // alpha, as a scene has them, are two colours.
        Piece::Bordered { rect, radius, fill, width, ink } => {
            place(el(), *rect).radius(radius / s).fill(fill.alpha(fill.a * page.alpha)).border(width / s, ink.alpha(ink.a * page.alpha))
        }
        Piece::Rim { rect, radius, width, stops } => place(el(), *rect).radius(radius / s).border_gradient(width / s, stops[0], stops[1]).opacity(page.alpha),
        Piece::Gradient { rect, radius, stops } => place(el(), *rect).radius(radius / s).gradient(stops[0], stops[1]).opacity(page.alpha),
        Piece::Shadow { rect, radius, blur, ink } => {
            place(el(), *rect).radius(radius / s).box_shadow(crate::Shadow { blur: blur / s, color: *ink, ..crate::Shadow::default() }).opacity(page.alpha)
        }
        Piece::Words { at, width, wrap, dir, style, words, ink } => {
            let line = text(*words).font(*style).color(*ink).absolute((at[0] - from[0]) / s, (at[1] - from[1]) / s).pixel_snap(false).opacity(page.alpha);
            // Text under no direction goes by its own letters.
            let line = if *dir == Direction::Auto { line } else { line.dir(*dir) };
            match (width, wrap) {
                (None, _) => line,
                (Some(width), Some(align)) => line.w(width / s).wrap().align(*align),
                (Some(width), None) => line.w(width / s).max_lines(1),
            }
        }
        Piece::Icon { rect, icon: source, ink, snaps } => {
            icon(*source, rect[2] / s).absolute((rect[0] - from[0]) / s, (rect[1] - from[1]) / s).pixel_snap(*snaps).color(*ink).opacity(page.alpha)
        }
        Piece::Image { rect, radius, pixels } => place(el(), *rect).radius(radius / s).pixels(pixels).opacity(page.alpha),
        Piece::Shape { rect, shape } => place(canvas(shape.clone()), *rect).opacity(page.alpha),
        // What these hold inherits their snapping, and an icon that snaps has a whole pixel to land on.
        Piece::Clip { rect, radius, inside } => {
            let clip = place(el(), *rect).pixel_snap(on_whole_pixels(*rect)).clip_rounded(radius / s);
            clip.children(inside.iter().map(|piece| element(piece, page, [rect[0], rect[1]])))
        }
        Piece::Soft { rect, fade: [left, top, right, bottom], inside } => {
            let soft = place(el(), *rect).pixel_snap(on_whole_pixels(*rect)).clip_fade_linear(left / s, top / s, right / s, bottom / s);
            soft.children(inside.iter().map(|piece| element(piece, page, [rect[0], rect[1]])))
        }
        Piece::Group { rect, alpha, inside } => {
            place(el(), *rect).pixel_snap(true).layer_opacity(*alpha).children(inside.iter().map(|piece| element(piece, page, [rect[0], rect[1]])))
        }
        Piece::Holed { rect, radius, hole: [x, y, inner, outer], inside } => {
            let view = place(el(), *rect).pixel_snap(on_whole_pixels(*rect)).clip_rounded(radius / s);
            let holed = view.cutout_circle([(x - rect[0]) / s, (y - rect[1]) / s], inner / s, outer / s);
            holed.children(inside.iter().map(|piece| element(piece, page, [rect[0], rect[1]])))
        }
    }
}

fn on_whole_pixels(rect: [f32; 4]) -> bool {
    rect.iter().all(|v| v.fract() == 0.0)
}

/// The same picture through the scene, over one empty element as large as the window.
fn blank(page: &Page, _: &mut Cx<Page>) -> El {
    let (w, h) = page.points();
    el().size(w, h)
}

fn play(page: &mut Page, scene: &mut ScenePaint<'_>) -> bool {
    for piece in &page.pieces {
        paint(piece, page, scene, SceneClip::NONE);
    }
    page.again
}

/// `color` as an element fills its box with it: pure white stays pure, where the sRGB curve leaves
/// its last bit off.
fn flat(color: Color, alpha: f32) -> [f32; 4] {
    blend::flat_base(color, true, color.a * alpha < 1.0).map(|v| v * alpha)
}

fn paint(piece: &Piece, page: &Page, scene: &mut ScenePaint<'_>, clip: SceneClip) {
    let a = page.alpha;
    match piece {
        Piece::Rect { rect, radius, fill } => scene.rect(*rect, [*radius; 4], flat(*fill, a), None, clip),
        Piece::Oval { rect, radii, fill, line: None } => scene.oval(*rect, *radii, flat(*fill, a), None, clip),
        Piece::Oval { rect, radii, fill, line: Some((width, ink)) } => {
            scene.oval(*rect, *radii, fill.premul_srgb(a), Some((*width, ink.premul_srgb(a))), clip);
        }
        Piece::Bordered { rect, radius, fill, width, ink } => {
            scene.rect(*rect, [*radius; 4], fill.premul_srgb(a), Some((*width, [ink.premul_srgb(a); 2])), clip);
        }
        Piece::Rim { rect, radius, width, stops } => {
            scene.rect(*rect, [*radius; 4], [0.0; 4], Some((*width, stops.map(|c| c.premul_srgb(a)))), clip);
        }
        Piece::Gradient { rect, radius, stops } => {
            let (from, to) = ([rect[0], rect[1]], [rect[0], rect[1] + rect[3]]);
            scene.linear(*rect, [*radius; 4], from, to, stops.map(|c| c.premul_srgb(a)), clip);
        }
        Piece::Shadow { rect, radius, blur, ink } => scene.shadow(*rect, *radius, *blur, ink.premul_srgb(a), clip),
        Piece::Words { at, width, wrap, dir, style, words, ink } => {
            let laid = match (width, wrap) {
                (Some(width), Some(align)) => scene.wrapped(words, *style, *dir, *width, *align),
                (width, _) => scene.line(words, *style, *dir, *width),
            };
            scene.glyphs(&laid, *at, *ink, ink.premul_srgb(a), clip);
        }
        Piece::Icon { rect, icon: source, ink, snaps } => {
            let rect = if *snaps { landed(*rect) } else { *rect };
            scene.icon(&IconSource::Static(*source), rect, *ink, ink.premul_srgb(a), clip);
        }
        Piece::Image { rect, radius, pixels } => scene.image(pixels, *rect, *radius, a, clip),
        Piece::Shape { rect, shape } => scene.shape(shape, [rect[0], rect[1]], page.scale, a, clip),
        Piece::Clip { rect, radius, inside } => match SceneClip::new(edges(*rect)).round([*radius; 4]).within(clip) {
            Ok(clip) => inside.iter().for_each(|piece| paint(piece, page, scene, clip)),
            Err([group, clip]) => {
                scene.open(*rect, 1.0, group);
                inside.iter().for_each(|piece| paint(piece, page, scene, clip));
                scene.close();
            }
        },
        // An element clips what it holds, not itself, so each of those opens a group of its own.
        Piece::Soft { rect, fade, inside } => match SceneClip::new(edges(*rect)).soft(*fade).within(clip) {
            Ok(clip) => inside.iter().for_each(|piece| paint(piece, page, scene, clip)),
            Err([group, clip]) => inside.iter().for_each(|piece| {
                scene.open(*rect, 1.0, group);
                paint(piece, page, scene, clip);
                scene.close();
            }),
        },
        // The group is cut, not what it holds.
        Piece::Group { rect, alpha, inside } => {
            scene.open(*rect, *alpha, clip);
            inside.iter().for_each(|piece| paint(piece, page, scene, SceneClip::NONE));
            scene.close();
        }
        Piece::Holed { rect, radius, hole, inside } => {
            let (around, view) = match SceneClip::new(edges(*rect)).round([*radius; 4]).within(clip) {
                Ok(view) => (None, view),
                Err([around, view]) => (Some(around), view),
            };
            if let Some(around) = around { scene.open(*rect, 1.0, around); }
            scene.open_around(*rect, *hole, view);
            inside.iter().for_each(|piece| paint(piece, page, scene, SceneClip::NONE));
            scene.close();
            if around.is_some() { scene.close(); }
        }
    }
}

fn edges([x, y, w, h]: [f32; 4]) -> [f32; 4] {
    [x, y, x + w, y + h]
}

/// Where a square icon that snaps stands: on the whole pixel nearest to its place.
fn landed([x, y, w, h]: [f32; 4]) -> [f32; 4] {
    let whole = |v: f32| ((v * 64.0).round() / 64.0 + 0.5).floor();
    [whole(x), whole(y), w, h]
}

/// A runtime set up as a Windows CPU overlay's is.
fn runtime(page: Page, view: fn(&Page, &mut Cx<Page>) -> El) -> Runtime<Page> {
    let (scale, points) = (page.scale, page.points());
    let mut rt = Runtime::new(page, view, points, Env::new(true, scale));
    let core = rt.core_mut();
    core.transparent = true;
    core.images.set_exact_pages(true);
    attach_text(&mut core.text.atlas);
    rt.frame(0.0);
    rt
}

fn pixels_of(list: &[Instance], rt: &mut RuntimeCore, painter: &mut CpuPainter, pixels: &mut [u8]) -> usize {
    painter.fill_masks(&mut rt.text.atlas);
    let frame = Frame::new(list, &rt.text.atlas, &rt.images, WINDOW, [0.0; 4]).lcd(false).srgb_blend(rt.srgb_blend()).font_smoothing(rt.font_smoothing());
    painter.paint(&frame, &mut Target::new(pixels, WINDOW.0, WINDOW.1)).expect("the CPU painter draws it").rects.len()
}

fn buffer() -> Vec<u8> {
    vec![0; WINDOW.0 as usize * WINDOW.1 as usize * 4]
}

/// `pieces` as elements and through the scene: the pixels, and the instances they came from.
fn both(scale: f32, alpha: f32, pieces: &[Piece]) -> [(Vec<u8>, Vec<Instance>); 2] {
    let mut rt = runtime(Page::new(scale, alpha, pieces.to_vec()), elements);
    let (list, mut meant) = (rt.instances.clone(), buffer());
    pixels_of(&list, rt.core_mut(), &mut CpuPainter::new(1), &mut meant);

    let mut rt = runtime(Page::new(scale, alpha, pieces.to_vec()), blank);
    let (mut frame, mut drawn) = (SceneFrame::default(), buffer());
    rt.paint_scene(play, &mut frame, WINDOW);
    pixels_of(&frame.out, rt.core_mut(), &mut CpuPainter::new(1), &mut drawn);
    [(meant, list), (drawn, frame.out)]
}

/// How many bytes differ, by how much at most, and the first pixel that does.
fn difference(a: &[u8], b: &[u8]) -> Option<(usize, u8, [usize; 2])> {
    let mut found: Option<(usize, u8, [usize; 2])> = None;
    for (k, (a, b)) in a.iter().zip(b).enumerate().filter(|(_, (a, b))| a != b) {
        let at = [k / 4 % WINDOW.0 as usize, k / 4 / WINDOW.0 as usize];
        let (count, most, first) = found.unwrap_or((0, 0, at));
        found = Some((count + 1, most.max(a.abs_diff(*b)), first));
    }
    found
}

/// What of an instance shows. A box carries its element's opacity for a border over a fill.
fn shown(inst: &Instance) -> Instance {
    let bare = inst.params[1] == KIND_RECT && inst.params[0] == 0.0;
    Instance { params: if bare { [0.0, KIND_RECT, inst.params[2], 0.0] } else { inst.params }, ..*inst }
}

/// Draws `pieces(shift)` both ways at every scale, opacity and offset, and tells where they part:
/// each case in a line, the first two in full.
fn compare(name: &str, wrong: &mut Vec<String>, pieces: impl Fn([f32; 2], f32) -> Vec<Piece>) {
    let mut parted = 0;
    for scale in SCALES {
        for alpha in ALPHAS {
            for shift in SHIFTS {
                let [(meant, list), (drawn, own)] = both(scale, alpha, &pieces(shift, scale));
                assert!(meant.iter().any(|&b| b != 0), "{name}: the elements drew nothing");
                let Some((count, most, at)) = difference(&meant, &drawn) else { continue };
                parted += 1;
                wrong.push(format!("{name} at {scale}x, alpha {alpha}, shift {shift:?}: {count} bytes, by up to {most}, first at {at:?}"));
                if parted <= 2 {
                    let unlike = list.iter().zip(&own).position(|(a, b)| bytemuck::bytes_of(&shown(a)) != bytemuck::bytes_of(&shown(b)));
                    wrong.push(match unlike {
                        Some(k) => format!("  instance {k} of {} and {}\n  element {:?}\n  scene   {:?}", list.len(), own.len(), list[k], own[k]),
                        None => format!("  {} and {} instances, alike as far as both go", list.len(), own.len()),
                    });
                }
            }
        }
    }
}

fn settle(wrong: Vec<String>) {
    assert!(wrong.is_empty(), "the scene parts from its elements:\n{}", wrong.join("\n"));
}

fn at([dx, dy]: [f32; 2], [x, y, w, h]: [f32; 4]) -> [f32; 4] {
    [x + dx, y + dy, w, h]
}

fn picture(w: u32, h: u32, clear: bool) -> Pixels {
    let rgba = (0..w * h)
        .flat_map(|k| {
            let (x, y) = (k % w, k / w);
            let a = if clear && (x + y) % 5 == 0 { 90 } else { 255 };
            [(x * 255 / w) as u8, (y * 255 / h) as u8, ((x * 7 + y * 3) % 256) as u8, a]
        })
        .collect();
    Pixels::from_rgba(w, h, rgba)
}

fn wave(size: f32) -> Path {
    (0..24).fold(Path::new().move_to([0.0, size * 0.5]), |p, k| p.line_to([(k + 1) as f32 * size / 24.0, size * (0.5 + 0.4 * (k as f32 * 0.9).sin())]))
}

fn blob(size: f32) -> Path {
    Path::new()
        .move_to([size * 0.1, size * 0.5])
        .cubic_to([size * 0.1, size * 0.1], [size * 0.7, 0.0], [size * 0.9, size * 0.3])
        .line_to([size, size * 0.8])
        .cubic_to([size * 0.6, size], [size * 0.3, size * 0.9], [size * 0.1, size * 0.5])
        .close()
}

#[test]
fn boxes_match_their_elements() {
    let mut wrong = Vec::new();
    compare("plain boxes", &mut wrong, |d, _| {
        vec![
            Piece::Rect { rect: at(d, [15.0, 15.0, 210.0, 120.0]), radius: 0.0, fill: Color::BLACK },
            Piece::Rect { rect: at(d, [45.0, 30.0, 150.0, 90.0]), radius: 18.75, fill: BLUE },
            Piece::Rect { rect: at(d, [60.0, 45.0, 90.0, 7.5]), radius: 3.75, fill: Color::WHITE.alpha(0.2) },
            Piece::Rect { rect: at(d, [255.0, 15.0, 60.0, 60.0]), radius: 30.0, fill: INK },
        ]
    });
    compare("oval corners", &mut wrong, |d, _| {
        vec![
            Piece::Oval { rect: at(d, [15.0, 15.0, 240.0, 7.5]), radii: [15.0, 15.0], fill: BLUE, line: None },
            Piece::Oval { rect: at(d, [15.0, 45.0, 7.5, 60.0]), radii: [15.0, 15.0], fill: INK.alpha(0.7), line: None },
            Piece::Oval { rect: at(d, [45.0, 45.0, 150.0, 90.0]), radii: [30.0, 15.0], fill: Color::WHITE, line: None },
            Piece::Oval { rect: at(d, [210.0, 45.0, 90.0, 60.0]), radii: [0.0, 15.0], fill: INK, line: None },
        ]
    });
    compare("borders of oval corners", &mut wrong, |d, _| {
        vec![
            Piece::Oval { rect: at(d, [15.0, 15.0, 240.0, 15.0]), radii: [15.0, 15.0], fill: Color::BLACK, line: Some((1.0, Color::WHITE.alpha(0.16))) },
            Piece::Oval { rect: at(d, [15.0, 45.0, 30.0, 90.0]), radii: [22.5, 22.5], fill: Color::TRANSPARENT, line: Some((2.0, INK)) },
            Piece::Oval { rect: at(d, [60.0, 45.0, 150.0, 90.0]), radii: [30.0, 15.0], fill: BLUE, line: Some((3.0, Color::WHITE)) },
            Piece::Oval { rect: at(d, [225.0, 45.0, 90.0, 60.0]), radii: [0.0, 15.0], fill: Color::TRANSPARENT, line: Some((1.0, INK)) },
        ]
    });
    compare("borders", &mut wrong, |d, _| {
        vec![
            Piece::Bordered { rect: at(d, [15.0, 15.0, 225.0, 135.0]), radius: 15.0, fill: Color::BLACK, width: 1.0, ink: Color::WHITE.alpha(0.16) },
            Piece::Bordered { rect: at(d, [255.0, 15.0, 195.0, 180.0]), radius: 22.5, fill: Color::TRANSPARENT, width: 2.0, ink: INK },
            Piece::Bordered { rect: at(d, [30.0, 165.0, 45.0, 45.0]), radius: 22.5, fill: BLUE, width: 3.0, ink: Color::WHITE },
        ]
    });
    compare("borders of two colours", &mut wrong, |d, _| {
        vec![
            Piece::Rim { rect: at(d, [15.0, 15.0, 255.0, 150.0]), radius: 18.75, width: 1.0, stops: [Color::WHITE.alpha(0.3), Color::WHITE.alpha(0.04)] },
            Piece::Rim { rect: at(d, [285.0, 15.0, 90.0, 60.0]), radius: 0.0, width: 3.0, stops: [BLUE, INK] },
            Piece::Rim { rect: at(d, [285.0, 105.0, 90.0, 60.0]), radius: 30.0, width: 2.0, stops: [INK, Color::TRANSPARENT] },
        ]
    });
    compare("gradients", &mut wrong, |d, _| {
        vec![
            Piece::Gradient { rect: at(d, [15.0, 15.0, 240.0, 165.0]), radius: 18.75, stops: [BLUE, Color::BLACK] },
            Piece::Gradient { rect: at(d, [270.0, 30.0, 120.0, 7.5]), radius: 3.75, stops: [Color::WHITE.alpha(0.5), Color::WHITE.alpha(0.1)] },
        ]
    });
    compare("shadows", &mut wrong, |d, _| {
        vec![
            Piece::Shadow { rect: at(d, [60.0, 45.0, 180.0, 105.0]), radius: 18.75, blur: 22.5, ink: Color::BLACK.alpha(0.6) },
            Piece::Rect { rect: at(d, [60.0, 45.0, 180.0, 105.0]), radius: 18.75, fill: Color::BLACK },
            Piece::Shadow { rect: at(d, [300.0, 60.0, 60.0, 60.0]), radius: 30.0, blur: 7.5, ink: BLUE },
        ]
    });
    settle(wrong);
}

#[test]
fn text_matches_its_elements() {
    let mut wrong = Vec::new();
    compare("lines", &mut wrong, |d, _| {
        let line = |x: f32, y: f32, style: TextStyle, words, ink| Piece::Words { at: [x + d[0], y + d[1]], width: None, wrap: None, dir: Direction::Auto, style, words, ink };
        vec![
            Piece::Rect { rect: [0.0, 0.0, 480.0, 150.0], radius: 0.0, fill: Color::BLACK },
            line(15.0, 15.0, LINE, "Midnight City", Color::WHITE),
            line(15.0, 45.0, TextStyle::new(11.0, 420.0).lh(14.0).tracking(0.2), "M83 \u{2013} Hurry Up, We\u{2019}re Dreaming", INK.alpha(0.62)),
            line(15.0, 75.0, TextStyle::new(28.0, 640.0).lh(35.7), "12:47", Color::WHITE),
            line(15.0, 165.0, LINE, "Dark ink over nothing", Color::BLACK),
        ]
    });
    compare("cut and wrapped", &mut wrong, |d, _| {
        let words = "A long title that runs past the end of its row and has to stop somewhere";
        vec![
            Piece::Words { at: [15.0 + d[0], 15.0 + d[1]], width: Some(165.0), wrap: None, dir: Direction::Auto, style: LINE, words, ink: Color::WHITE },
            Piece::Words { at: [15.0 + d[0], 45.0 + d[1]], width: Some(420.0), wrap: None, dir: Direction::Auto, style: LINE, words: "Fits as it is", ink: INK },
            Piece::Words { at: [15.0 + d[0], 75.0 + d[1]], width: Some(180.0), wrap: Some(Align::Start), dir: Direction::Auto, style: LINE, words, ink: INK },
            Piece::Words { at: [225.0 + d[0], 75.0 + d[1]], width: Some(150.0), wrap: Some(Align::Start), dir: Direction::Auto, style: LINE, words: "Two paragraphs\n\nand an-extraordinarily-long-word-to-break", ink: BLUE },
        ]
    });
    compare("in the middle and at the end", &mut wrong, |d, _| {
        let words = "Nothing plays right now. Start a song and it shows up here.";
        let lines = |x: f32, width, align, style, ink| Piece::Words { at: [x + d[0], 30.0 + d[1]], width: Some(width), wrap: Some(align), dir: Direction::Auto, style, words, ink };
        vec![
            lines(15.0, 180.0, Align::Center, LINE, Color::WHITE),
            lines(210.0, 135.0, Align::Center, TextStyle::new(11.0, 420.0).lh(14.0).tracking(0.2), INK),
            lines(360.0, 105.0, Align::End, LINE, BLUE),
        ]
    });
    compare("from right to left", &mut wrong, |d, _| {
        // The mark in front is a strong letter that shows nothing.
        let (marked, words) = ("\u{200f}Quiet Harbour (live), 12:41!", "Stay (a while), it said. And then: 3, 2, 1!");
        let line = |x: f32, y: f32, width, wrap, dir, words, ink| Piece::Words { at: [x + d[0], y + d[1]], width, wrap, dir, style: LINE, words, ink };
        vec![
            line(15.0, 15.0, None, None, Direction::Ltr, marked, Color::WHITE),
            line(15.0, 45.0, Some(420.0), None, Direction::Ltr, marked, INK),
            line(15.0, 75.0, Some(420.0), None, Direction::Auto, marked, INK),
            line(15.0, 105.0, Some(135.0), None, Direction::Rtl, words, Color::WHITE),
            line(165.0, 105.0, Some(90.0), None, Direction::Rtl, words, INK),
            line(315.0, 105.0, Some(75.0), None, Direction::Auto, marked, BLUE),
            line(15.0, 135.0, Some(135.0), Some(Align::Start), Direction::Rtl, words, INK),
            line(165.0, 135.0, Some(135.0), Some(Align::Center), Direction::Rtl, words, INK),
            line(315.0, 135.0, Some(135.0), Some(Align::End), Direction::Rtl, words, BLUE),
        ]
    });
    settle(wrong);
}

#[test]
fn icons_images_and_shapes_match_their_elements() {
    let mut wrong = Vec::new();
    compare("icons", &mut wrong, |d, s| {
        vec![
            Piece::Icon { rect: at(d, [15.0, 15.0, 16.0 * s, 16.0 * s]), icon: &CHECK, ink: Color::WHITE, snaps: true },
            Piece::Icon { rect: at(d, [60.0, 15.0, 19.0 * s, 19.0 * s]), icon: &CHECK, ink: BLUE, snaps: true },
            Piece::Icon { rect: at(d, [120.0, 15.0, 20.0 * s, 20.0 * s]), icon: &BADGE, ink: Color::WHITE, snaps: true },
            // Between pixels, wherever the picture moves.
            Piece::Icon { rect: at(d, [15.234375, 75.703125, 16.0 * s, 16.0 * s]), icon: &CHECK, ink: Color::WHITE, snaps: false },
            Piece::Icon { rect: at(d, [60.234375, 75.703125, 19.0 * s, 19.0 * s]), icon: &CHECK, ink: BLUE, snaps: false },
            Piece::Icon { rect: at(d, [120.234375, 75.703125, 19.0 * s, 19.0 * s]), icon: &BADGE, ink: Color::WHITE, snaps: false },
        ]
    });
    let (cover, small) = (picture(90, 90, false), picture(40, 24, true));
    compare("images", &mut wrong, |d, _| {
        vec![
            Piece::Image { rect: at(d, [15.0, 15.0, 90.0, 90.0]), radius: 11.25, pixels: cover.clone() },
            Piece::Image { rect: at(d, [135.0, 15.0, 56.25, 56.25]), radius: 7.5, pixels: cover.clone() },
            Piece::Image { rect: at(d, [210.0, 15.0, 75.0, 45.0]), radius: 0.0, pixels: small.clone() },
        ]
    });
    compare("shapes", &mut wrong, |d, s| {
        let size = 75.0 / s;
        let wave = wave(size);
        let fade = ShapeGradient::linear([0.0, 0.0], [0.0, size], [(0.0, BLUE), (1.0, Color::WHITE)]);
        vec![
            Piece::Shape { rect: at(d, [15.0, 15.0, 75.0, 75.0]), shape: Shape::new().fill_path(&blob(size), BLUE) },
            Piece::Shape { rect: at(d, [105.0, 15.0, 75.0, 75.0]), shape: Shape::new().fill_area(&crate::Area::new(&blob(size), crate::FillRule::NonZero), INK) },
            Piece::Shape { rect: at(d, [210.0, 15.0, 75.0, 75.0]), shape: Shape::new().fill_path_gradient(&blob(size), fade) },
            Piece::Shape { rect: at(d, [315.0, 15.0, 75.0, 75.0]), shape: Shape::new().stroke_path(&wave, 2.0 / s, LineCap::Round, Color::WHITE) },
            Piece::Shape { rect: at(d, [15.0, 105.0, 75.0, 75.0]), shape: Shape::new().stroke_path(&wave, 1.5 / s, LineCap::Butt, INK) },
        ]
    });
    settle(wrong);
}

#[test]
fn clips_and_groups_match_their_elements() {
    let mut wrong = Vec::new();
    let cover = picture(90, 90, false);
    let holding = |d: [f32; 2], s: f32, cover: &Pixels, snaps: bool| {
        vec![
            Piece::Rect { rect: [30.0, 30.0, 300.0, 195.0], radius: 0.0, fill: Color::BLACK },
            Piece::Rect { rect: at(d, [15.0, 15.0, 60.0, 45.0]), radius: 7.5, fill: BLUE },
            Piece::Rect { rect: at(d, [300.0, 105.0, 60.0, 30.0]), radius: 7.5, fill: INK.alpha(0.7) },
            Piece::Oval { rect: at(d, [22.5, 135.0, 330.0, 7.5]), radii: [15.0, 15.0], fill: BLUE.alpha(0.7), line: None },
            Piece::Image { rect: at(d, [270.0, 165.0, 90.0, 90.0]), radius: 11.25, pixels: cover.clone() },
            Piece::Words { at: [30.0 + d[0], 195.0 + d[1]], width: None, wrap: None, dir: Direction::Auto, style: LINE, words: "Cut by the round corner and the edge of the panel, all of it", ink: Color::WHITE },
            Piece::Icon { rect: at(d, [30.0, 30.0, 16.0 * s, 16.0 * s]), icon: &CHECK, ink: Color::WHITE, snaps },
            Piece::Shape { rect: at(d, [270.0, 15.0, 75.0, 75.0]), shape: Shape::new().fill_path(&blob(75.0 / s), INK) },
            Piece::Shape { rect: at(d, [15.0, 165.0, 75.0, 75.0]), shape: Shape::new().stroke_path(&wave(75.0 / s), 3.0 / s, LineCap::Round, BLUE) },
            Piece::Bordered { rect: at(d, [30.0, 60.0, 120.0, 75.0]), radius: 9.375, fill: Color::TRANSPARENT, width: 1.0, ink: INK },
        ]
    };
    let inside = |d: [f32; 2], s: f32, cover: &Pixels| holding(d, s, cover, true);
    let panel = [30.0, 30.0, 300.0, 195.0];
    for radius in [0.0, 18.75] {
        compare(&format!("clip of radius {radius}"), &mut wrong, |d, s| {
            vec![Piece::Clip { rect: panel, radius, inside: inside(d, s, &cover) }]
        });
    }
    compare("soft clip", &mut wrong, |d, s| vec![Piece::Soft { rect: panel, fade: [45.0, 0.0, 60.0, 30.0], inside: inside(d, s, &cover) }]);
    compare("clips in a soft clip", &mut wrong, |d, s| {
        let inner = [
            // An edge past the start of the soft one, which goes on from where it was.
            Piece::Clip { rect: [45.0, 60.0, 90.0, 45.0], radius: 0.0, inside: inside(d, s, &cover) },
            // Round corners where the outer edge is soft.
            Piece::Clip { rect: [30.0, 120.0, 105.0, 75.0], radius: 15.0, inside: inside(d, s, &cover) },
            // Soft edges that cross, and soft edges clear of each other.
            Piece::Soft { rect: [240.0, 45.0, 75.0, 60.0], fade: [15.0, 15.0, 30.0, 0.0], inside: inside(d, s, &cover) },
            Piece::Soft { rect: [150.0, 120.0, 90.0, 90.0], fade: [0.0, 30.0, 0.0, 30.0], inside: inside(d, s, &cover) },
        ];
        vec![Piece::Soft { rect: panel, fade: [60.0, 0.0, 60.0, 30.0], inside: inner.to_vec() }]
    });
    let group = |alpha: f32, inside: Vec<Piece>| Piece::Group { rect: [0.0, 0.0, 480.0, 300.0], alpha, inside };
    compare("group", &mut wrong, |d, s| vec![group(0.4, inside(d, s, &cover))]);
    compare("groups of one piece", &mut wrong, |d, s| inside(d, s, &cover).into_iter().map(|piece| group(0.4, vec![piece])).collect());
    // The rows at the ends of a list, each faded as one picture.
    compare("groups in a soft clip", &mut wrong, |d, s| {
        let row = |y: f32| {
            vec![
                Piece::Rect { rect: at(d, [45.0, y, 210.0, 30.0]), radius: 7.5, fill: BLUE.alpha(0.7) },
                Piece::Icon { rect: at(d, [60.0, y + 7.5, 16.0 * s, 16.0 * s]), icon: &CHECK, ink: Color::WHITE, snaps: true },
                Piece::Words { at: [105.0 + d[0], y + 7.5 + d[1]], width: None, wrap: None, dir: Direction::Auto, style: LINE, words: "A row that fades as one", ink: INK },
            ]
        };
        let alone = vec![Piece::Rect { rect: at(d, [270.0, 30.0, 45.0, 45.0]), radius: 0.0, fill: INK.alpha(0.7) }];
        let rows = [group(0.999_999, row(30.0)), group(0.4, row(90.0)), group(0.999_999, row(180.0)), group(0.999_999, alone)];
        vec![Piece::Soft { rect: panel, fade: [0.0, 45.0, 0.0, 60.0], inside: rows.to_vec() }]
    });
    let holed = |rect: [f32; 4], radius: f32, middle: [f32; 2], inside: Vec<Piece>| {
        Piece::Holed { rect, radius, hole: [middle[0], middle[1], 89.531_25, 90.468_75], inside }
    };
    compare("around a round hole", &mut wrong, |d, s| {
        let ground = Piece::Rect { rect: at(d, [180.0, 15.0, 90.0, 105.0]), radius: 7.5, fill: BLUE.alpha(0.7) };
        let photo = Piece::Image { rect: at(d, [270.0, 30.0, 90.0, 90.0]), radius: 0.0, pixels: cover.clone() };
        vec![
            // The circle's middle on a corner of what is seen, as where a panel meets the screen's edge.
            holed([30.0, 30.0, 135.0, 195.0], 0.0, [30.0 + d[0], 225.0 + d[1]], inside(d, s, &cover)),
            // One paint alone, which the painter cuts without a pass of its own.
            holed([180.0, 30.0, 75.0, 90.0], 0.0, [270.0 + d[0], 30.0 + d[1]], vec![ground]),
            holed([270.0, 30.0, 75.0, 90.0], 0.0, [270.0 + d[0], 135.0 + d[1]], vec![photo]),
        ]
    });
    // An element keeps the inner radius from going below nothing, and the outer one from going below
    // the inner.
    compare("around round holes of odd radii", &mut wrong, |d, _| {
        let holes = [[-0.468_75, 0.468_75], [15.0, 7.5], [7.5, -7.5], [-7.5, -3.75]];
        let around = holes.iter().zip([30.0, 120.0, 210.0, 300.0]).map(|(&[inner, outer], x)| {
            let ground = Piece::Rect { rect: [x, 30.0, 75.0, 75.0], radius: 0.0, fill: BLUE };
            let hole = [x + 30.468_75 + d[0], 75.468_75 + d[1], inner, outer];
            Piece::Holed { rect: [x, 30.0, 75.0, 75.0], radius: 0.0, hole, inside: vec![ground] }
        });
        around.collect()
    });
    compare("a round hole in a round clip", &mut wrong, |d, s| {
        let view = holed([45.0, 30.0, 285.0, 165.0], 15.0, [330.0 + d[0], 195.0 + d[1]], inside(d, s, &cover));
        vec![Piece::Clip { rect: panel, radius: 18.75, inside: vec![view] }]
    });
    // One clip holds two corners of 15 pixels beside two square ones, but not two of 18.75.
    for radius in [15.0, 18.75] {
        compare(&format!("a soft clip in a round one of {radius}"), &mut wrong, |d, s| {
            let list = Piece::Soft { rect: [30.0, 75.0, 300.0, 150.0], fade: [0.0, 30.0, 0.0, 30.0], inside: inside(d, s, &cover) };
            vec![Piece::Clip { rect: panel, radius, inside: vec![list] }]
        });
        compare(&format!("clips in a round one of {radius}"), &mut wrong, |d, s| {
            let clips = [
                // Clear of the corners.
                ([45.0, 60.0, 90.0, 45.0], 0.0),
                // Past two edges, around the corner between them.
                ([150.0, 120.0, 405.0, 405.0], 0.0),
                // A round one in a round one.
                ([45.0, 135.0, 105.0, 75.0], 7.5),
                // An edge through a corner.
                ([195.0, 30.0, 120.0, 75.0], 0.0),
            ];
            let inside = clips.map(|(rect, radius)| Piece::Clip { rect, radius, inside: inside(d, s, &cover) });
            vec![Piece::Clip { rect: panel, radius, inside: inside.to_vec() }]
        });
    }
    // An icon doesn't snap where its parent keeps to part pixels.
    let gliding = |d: [f32; 2], s: f32| holding(d, s, &cover, false);
    compare("clips at part pixels", &mut wrong, |d, s| {
        vec![
            Piece::Clip { rect: at(d, [30.0, 30.0, 135.0, 195.0]), radius: 0.0, inside: gliding(d, s) },
            Piece::Soft { rect: at(d, [180.0, 30.0, 150.0, 195.0]), fade: [30.0, 0.0, 0.0, 45.0], inside: gliding(d, s) },
        ]
    });
    compare("a soft clip at part pixels in a round one", &mut wrong, |d, s| {
        let list = Piece::Soft { rect: at(d, [30.0, 75.0, 300.0, 135.0]), fade: [0.0, 30.0, 0.0, 30.0], inside: gliding(d, s) };
        vec![Piece::Clip { rect: panel, radius: 15.0, inside: vec![list] }]
    });
    settle(wrong);
}

#[test]
fn a_clip_within_a_clip_shows_what_both_do() {
    let square = SceneClip::new;
    // An island that hangs from the top of the screen.
    let island = square([20.0, -400.0, 320.0, 220.0]).round([18.0; 4]);
    let row = square([40.0, 60.0, 300.0, 200.0]);
    assert_eq!(row.within(SceneClip::NONE), Ok(row));
    assert_eq!(island.within(SceneClip::NONE), Ok(island));
    assert_eq!(SceneClip::NONE.within(island), Ok(island));
    assert_eq!(island.within(island), Ok(island));
    assert_eq!(row.within(island), Ok(row));
    let list = square([0.0, 60.0, 500.0, 400.0]);
    assert_eq!(list.within(island), Ok(square([20.0, 60.0, 320.0, 220.0]).round([0.0, 0.0, 18.0, 18.0])));
    let cover = square([24.0, 160.0, 80.0, 216.0]).round([10.0; 4]);
    assert_eq!(cover.within(island), Ok(cover));
    let pill = square([40.0, 60.0, 100.0, 80.0]).round([999.0; 4]);
    assert_eq!(pill, square([40.0, 60.0, 100.0, 80.0]).round([10.0; 4]), "no corner is larger than half the clip");
    assert_eq!(pill.within(island), Ok(pill));
    let gone = square([400.0, 0.0, 480.0, 90.0]).within(island).expect("no corner is cut");
    assert!(gone.rect[2] <= gone.rect[0], "{gone:?}");
    let soft = list.soft([0.0, 24.0, 0.0, 24.0]);
    assert_eq!(soft.within(SceneClip::NONE), Ok(soft));
    let both = soft.within(island).expect("no corner is cut");
    assert_eq!((both.rect, both.radii), ([20.0, 60.0, 320.0, 220.0], [0.0, 0.0, 18.0, 18.0]));
    assert_eq!((both.fade, both.from[1], both.from[3]), ([0.0, 24.0, 0.0, 24.0], 60.0, 400.0), "each soft edge starts where it did");
}

#[test]
fn a_clip_no_single_one_can_hold_takes_two() {
    let square = SceneClip::new;
    let island = square([20.0, -400.0, 320.0, 220.0]).round([18.0; 4]);
    let cuts = [
        ([0.0, 60.0, 500.0, 212.0], [20.0, 60.0, 320.0, 212.0], "its bottom edge cuts both corners"),
        ([0.0, 60.5, 500.0, 400.0], [20.0, 60.5, 320.0, 220.0], "a round clip counts an edge at a part pixel twice"),
    ];
    for (list, cut, why) in cuts {
        assert_eq!(square(list).within(island), Err([square(cut), island]), "{why}");
    }
    // Two corners of 18.3 beside two square ones would round to 18.5.
    let odd = square([20.0, -400.0, 320.0, 220.0]).round([18.3; 4]);
    let list = square([0.0, 60.0, 500.0, 400.0]);
    assert_eq!(list.within(odd), Err([square([20.0, 60.0, 320.0, 220.0]), odd]));
    let soft = list.soft([0.0, 24.0, 0.0, 24.0]);
    let [group, inside] = soft.within(odd).expect_err("the same corners");
    assert_eq!((group.rect, group.radii, group.fade), ([20.0, 60.0, 320.0, 220.0], [0.0; 4], [0.0, 24.0, 0.0, 24.0]));
    assert_eq!(inside, odd, "the soft edges are the group's");
    // A round one whose corner reaches over the other's edge.
    let across = square([10.0, 100.0, 60.0, 300.0]).round([12.0; 4]);
    assert_eq!(across.within(island), Err([island, across]));
}

#[test]
fn a_clip_holds_what_it_neither_cuts_nor_fades() {
    let island = SceneClip::new([20.0, -400.0, 320.0, 220.0]).round([18.0; 4]);
    for (held, rect, why) in [
        (true, [40.0, 10.0, 200.0, 40.0], "in the middle"),
        (true, [20.0, 0.0, 300.0, 200.0], "along three edges, above the corners"),
        (true, [26.0, 100.0, 40.0, 114.0], "around the corner"),
        (false, [21.0, 100.0, 40.0, 119.0], "in the corner"),
        (false, [19.0, 100.0, 40.0, 40.0], "past the left edge"),
        (false, [100.0, 100.0, 40.0, 121.0], "past the bottom edge"),
    ] {
        assert_eq!(island.holds(rect), held, "{why}");
    }
    let list = SceneClip::new([0.0, 60.0, 500.0, 200.0]).soft([0.0, 24.0, 0.0, 24.0]);
    assert!(list.holds([10.0, 85.0, 400.0, 90.0]));
    assert!(!list.holds([10.0, 80.0, 400.0, 90.0]), "in the soft edge");
    assert!(SceneClip::NONE.holds([-900.0, -900.0, 5000.0, 5000.0]));
}

/// A shape of several pieces that fades is drawn as one, so its joints don't show.
#[test]
fn a_faded_stroke_shows_no_joints() {
    let line = [[10.0, 10.0], [60.0, 10.0], [60.0, 50.0]];
    let path = line[1..].iter().fold(Path::new().move_to(line[0]), |path, to| path.line_to(*to));
    let shape = Shape::new().stroke_path(&path, 8.0, LineCap::Butt, Color::WHITE);
    assert!(shape.overlaps());
    let drawn = drawn_alone(|scene| {
        scene.shape(&shape, [0.0; 2], 1.0, 0.5, SceneClip::NONE);
        assert_eq!(scene.out.iter().filter(|inst| inst.params[1] == crate::render::KIND_LAYER).count(), 1);
        let kept = scene.out.len();
        scene.shape(&Shape::new().stroke_path(&path, 8.0, LineCap::Butt, Color::TRANSPARENT), [0.0; 2], 1.0, 0.5, SceneClip::NONE);
        assert_eq!(scene.out.len(), kept, "a shape that shows nothing leaves no group");
    });
    let alpha = |x: usize, y: usize| drawn[(y * WINDOW.0 as usize + x) * 4 + 3];
    for (x, y) in [(20, 10), (57, 8), (58, 12), (62, 12), (60, 40)] {
        assert!((127..=128).contains(&alpha(x, y)), "alpha at {x},{y} is {}", alpha(x, y));
    }
    assert_eq!(alpha(40, 30), 0);
}

#[test]
fn an_app_can_look_at_the_picture_it_paints() {
    let half = Piece::Rect { rect: [10.0, 0.0, 20.0, 20.0], radius: 0.0, fill: Color::WHITE.alpha(0.5) };
    let mut rt = runtime(Page::new(2.0, 1.0, vec![half]), blank);
    let drawn = rt.capture_scene_pixels(play).expect("the CPU painter draws it");
    assert_eq!(drawn.size(), WINDOW);
    let rgba = drawn.rgba();
    assert_eq!(rgba[36..40], [0; 4]);
    assert_eq!(rgba[40..43], [255; 3]);
    assert!((127..=128).contains(&rgba[43]), "alpha {}", rgba[43]);
}

/// The pixels of a window of scale 1 with nothing in it but what `paint` adds.
fn drawn_alone(mut paint: impl FnMut(&mut ScenePaint<'_>)) -> Vec<u8> {
    let mut rt = runtime(Page::new(1.0, 1.0, Vec::new()), blank);
    let (mut frame, mut drawn) = (SceneFrame::default(), buffer());
    rt.core_mut().record_scene(&mut frame, WINDOW, &mut |scene| {
        paint(scene);
        false
    });
    pixels_of(&frame.out, rt.core_mut(), &mut CpuPainter::new(1), &mut drawn);
    drawn
}

/// Direct2D covers a pixel by how much of it lies in the clip. An element's clip has no part pixels.
#[test]
fn a_round_clip_at_part_pixels_cuts_by_how_much_it_covers() {
    let clip = SceneClip::new([20.4, -400.0, 100.7, 60.3]).round([12.0; 4]);
    let drawn = drawn_alone(|scene| {
        for rect in [[0.0, 10.0, 480.0, 20.0], [40.0, 40.0, 30.0, 200.0]] {
            scene.rect(rect, [0.0; 4], [1.0; 4], None, clip);
        }
    });
    for (x, y, share) in [(19, 20, 0.0), (20, 20, 0.6), (21, 20, 1.0), (99, 20, 1.0), (100, 20, 0.7), (101, 20, 0.0), (50, 59, 1.0), (50, 60, 0.3), (50, 61, 0.0)] {
        let alpha = f32::from(drawn[(y * WINDOW.0 as usize + x) * 4 + 3]);
        assert!((alpha - share * 255.0).abs() <= 1.0, "alpha at {x},{y} is {alpha}, wants {}", share * 255.0);
    }
}

/// A soft edge as an even ramp, which goes on from where it started when another clip cuts into it.
#[test]
fn a_soft_edge_shows_as_much_as_the_way_across_it() {
    let list = SceneClip::new([20.0, 20.0, 220.0, 120.0]).soft([40.0, 0.0, 0.0, 20.0]);
    let row = SceneClip::new([40.0, 60.0, 400.0, 80.0]).within(list).expect("nothing is round");
    let drawn = drawn_alone(|scene| {
        scene.rect([0.0, 0.0, 480.0, 50.0], [0.0; 4], [1.0; 4], None, list);
        scene.rect([0.0, 50.0, 480.0, 40.0], [0.0; 4], [1.0; 4], None, row);
        scene.rect([0.0, 90.0, 480.0, 60.0], [0.0; 4], [1.0; 4], None, list);
    });
    for (x, y, share) in [
        (19, 30, 0.0),
        (20, 30, 0.5 / 40.0),
        (50, 30, 30.5 / 40.0),
        (60, 30, 1.0),
        (219, 30, 1.0),
        (220, 30, 0.0),
        (39, 70, 0.0),
        (40, 70, 20.5 / 40.0),
        (59, 70, 39.5 / 40.0),
        (100, 99, 1.0),
        (100, 109, 10.5 / 20.0),
        (100, 120, 0.0),
        (30, 109, 10.5 / 40.0 * 10.5 / 20.0),
    ] {
        let alpha = f32::from(drawn[(y * WINDOW.0 as usize + x) * 4 + 3]);
        assert!((alpha - share * 255.0).abs() <= 1.5, "alpha at {x},{y} is {alpha}, wants {}", share * 255.0);
    }
}

/// Direct2D's own reading of a gradient that runs any way: the colour at a pixel's middle is the
/// mix of the ends by how far along the line it lies.
#[test]
fn an_angled_gradient_mixes_along_its_line() {
    let stops = [[0.0, 0.1, 0.8, 1.0], [0.5, 0.3, 0.0, 0.5]];
    let rect = [20.0, 30.0, 120.0, 60.0];
    for (from, to) in [
        ([20.0, 30.0], [140.0, 90.0]),
        ([140.0, 90.0], [20.0, 30.0]),
        ([20.0, 0.0], [140.0, 0.0]),
        ([200.0, 60.0], [400.0, 61.0]),
        ([-300.0, 60.0], [-100.0, 80.0]),
        ([30.0, 45.0], [30.0, 75.0]),
        ([30.0, 90.0], [30.0, 30.0]),
        ([30.0, 0.0], [30.0, 200.0]),
    ] {
        let drawn = drawn_alone(|scene| scene.linear(rect, [0.0; 4], from, to, stops, SceneClip::NONE));
        let d = [to[0] - from[0], to[1] - from[1]];
        for (x, y) in [(20, 30), (139, 30), (20, 89), (139, 89), (80, 60), (47, 71)] {
            let p = [x as f32 + 0.5 - from[0], y as f32 + 0.5 - from[1]];
            let t = ((p[0] * d[0] + p[1] * d[1]) / (d[0] * d[0] + d[1] * d[1])).clamp(0.0, 1.0);
            let k = (y * WINDOW.0 as usize + x) * 4;
            for (byte, channel) in drawn[k..k + 4].iter().zip([2, 1, 0, 3]) {
                let want = (stops[0][channel] + (stops[1][channel] - stops[0][channel]) * t) * 255.0;
                assert!((f32::from(*byte) - want).abs() <= 1.0, "{from:?} to {to:?} at {x},{y}: channel {channel} is {byte}, wants {want}");
            }
        }
    }
}

#[test]
fn a_moving_scene_builds_nothing_and_a_still_one_changes_no_pixel() {
    let words = |k: usize| ["Midnight City", "Wait", "Outro", "Reunion"][k % 4];
    let cover = picture(64, 64, false);
    let pieces = |k: usize| {
        vec![
            Piece::Rect { rect: [10.0 + k as f32 * 1.25, 10.0, 200.0, 100.0], radius: 18.0, fill: Color::BLACK },
            Piece::Words { at: [20.0 + k as f32 * 1.25, 20.0], width: Some(120.0), wrap: None, dir: Direction::Auto, style: LINE, words: words(k), ink: Color::WHITE },
            Piece::Icon { rect: [20.0 + k as f32 * 0.25, 60.0, 16.0 + k as f32, 16.0 + k as f32], icon: &CHECK, ink: INK, snaps: false },
            Piece::Image { rect: [120.0, 40.0, 48.0 + k as f32, 48.0 + k as f32], radius: 8.0, pixels: cover.clone() },
        ]
    };
    let mut rt = runtime(Page::new(1.25, 1.0, pieces(0)), blank);
    let (mut frame, mut drawn) = (SceneFrame::default(), buffer());
    let mut painter = CpuPainter::new(1);
    rt.state.again = true;
    assert!(rt.paint_scene(play, &mut frame, WINDOW), "the scene's answer reaches the overlay");
    pixels_of(&frame.out, rt.core_mut(), &mut painter, &mut drawn);
    let commits = rt.commit.commits;
    for k in 1..40 {
        rt.state.pieces = pieces(k);
        rt.frame(1.0 / 120.0);
        assert_eq!(rt.core_mut().last_frame_paint_passes(), 0, "frame {k} built the tree");
        rt.paint_scene(play, &mut frame, WINDOW);
        assert!(pixels_of(&frame.out, rt.core_mut(), &mut painter, &mut drawn) > 0, "frame {k} moved");
        // What a painter that starts afresh draws of this frame.
        let mut fresh = buffer();
        pixels_of(&frame.out, rt.core_mut(), &mut CpuPainter::new(1), &mut fresh);
        assert_eq!(difference(&fresh, &drawn), None, "frame {k}: the kept window went stale");
    }
    assert_eq!(rt.commit.commits, commits, "a moving scene commits nothing");
    rt.state.again = false;
    let capacity = (frame.out.capacity(), frame.quads.capacity());
    for _ in 0..3 {
        rt.frame(1.0 / 120.0);
        assert!(!rt.paint_scene(play, &mut frame, WINDOW));
        assert_eq!(pixels_of(&frame.out, rt.core_mut(), &mut painter, &mut drawn), 0, "nothing changed");
    }
    assert_eq!(capacity, (frame.out.capacity(), frame.quads.capacity()));
}

/// What an app measures while it paints stays in the text system until a commit finds it unused. A
/// picture that moves for hours without one must not gather a layout for each second it showed.
#[test]
fn what_a_scene_measures_does_not_pile_up() {
    fn clock(seconds: &mut u32, scene: &mut ScenePaint<'_>) -> bool {
        *seconds += 1;
        let words = format!("{seconds} s");
        let wide = scene.measuring(|| crate::text::advance(&words, LINE));
        assert_eq!(scene.line(&words, LINE, Direction::Auto, None).full_width, wide);
        true
    }
    let mut rt = Runtime::new(0u32, |_, _| el(), (60.0, 20.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut frame = SceneFrame::default();
    let mut left = |frames: u32| {
        for _ in 0..frames {
            rt.paint_scene(clock, &mut frame, (60, 20));
        }
        rt.core_mut().text.cached_layout_count()
    };
    assert!(left(1) > 0, "the window's own text system measured");
    let few = left(10);
    assert!(left(500) <= few, "{few} layouts after ten frames, more after five hundred");
}

/// New sizes push old glyphs out of a full atlas, but none that the frame has painted before them and
/// none of the elements. A frame only the scene asks for steps no runtime (`frame::rests`), and the
/// glyphs age all the same.
#[test]
fn a_full_atlas_keeps_every_glyph_of_the_frame() {
    for steps in [true, false] {
        fill_the_atlas(steps);
    }
}

/// A view with a line of its own under the scene.
fn labelled(page: &Page, _: &mut Cx<Page>) -> El {
    let (w, h) = page.points();
    el().size(w, h).child(text("From the view").font(LINE).color(Color::WHITE).absolute(8.0, 8.0))
}

/// Every letter at one size, to fill the atlas with.
fn line(size: f32, y: f32) -> Piece {
    Piece::Words {
        at: [10.0, y],
        width: None,
        wrap: None,
        dir: Direction::Auto,
        style: TextStyle::new(size, 500.0).lh(130.0),
        words: "ABCDEFGHIJKLMNOPQRSTUVWXYZ abcdefghijklmnopqrstuvwxyz 0123456789",
        ink: Color::WHITE,
    }
}

/// Paints ever new sizes until pages of glyphs have gone, over a runtime that steps in each frame or
/// rests, and compares what shows with a window that never drew any other.
fn fill_the_atlas(steps: bool) {
    let mut rt = runtime(Page::new(1.0, 1.0, Vec::new()), labelled);
    let before = rt.core_mut().text.atlas.resets();
    let mut frame = SceneFrame::default();
    for k in 0..200u8 {
        rt.state.pieces = vec![line(20.0, 0.0), line(20.0 + f32::from(k) * 0.5, 120.0)];
        if steps {
            rt.frame(1.0 / 120.0);
        }
        rt.paint_scene(play, &mut frame, WINDOW);
        if k % 25 == 0 {
            let (mut drawn, mut fresh) = (buffer(), buffer());
            pixels_of(&frame.out, rt.core_mut(), &mut CpuPainter::new(1), &mut drawn);
            let mut other = runtime(Page::new(1.0, 1.0, rt.state.pieces.clone()), labelled);
            let mut once = SceneFrame::default();
            other.paint_scene(play, &mut once, WINDOW);
            pixels_of(&once.out, other.core_mut(), &mut CpuPainter::new(1), &mut fresh);
            assert_eq!(difference(&fresh, &drawn), None, "size {k} lost glyphs");
        }
    }
    assert!(rt.core_mut().text.atlas.resets() > before, "the atlas never filled up");
}

/// A rest starts a page of masks over once the last frame drew few of them, the letters of the view with
/// the others. The frame after has to build, though only the scene asks for it.
#[test]
fn a_build_stands_while_its_letters_have_their_place() {
    let mut rt = runtime(Page::new(1.0, 1.0, Vec::new()), labelled);
    let (mut frame, mut before, mut after) = (SceneFrame::default(), buffer(), buffer());
    for size in (20..40u8).rev() {
        rt.state.pieces = vec![line(f32::from(size), 120.0)];
        rt.paint_scene(play, &mut frame, WINDOW);
        assert!(rt.core_mut().build_stands(), "letters the scene adds move none of the view's");
    }
    rt.state.pieces.clear();
    rt.paint_scene(play, &mut frame, WINDOW);
    pixels_of(&frame.out, rt.core_mut(), &mut CpuPainter::new(1), &mut before);
    let resets = rt.core_mut().text.atlas.resets();
    rt.core_mut().rest();
    assert!(rt.core_mut().text.atlas.resets() > resets, "the page of masks stayed");
    assert!(!rt.core_mut().build_stands(), "the view's letters have no place");
    rt.frame(1.0 / 120.0);
    assert!(rt.core_mut().build_stands());
    rt.paint_scene(play, &mut frame, WINDOW);
    pixels_of(&frame.out, rt.core_mut(), &mut CpuPainter::new(1), &mut after);
    assert_eq!(difference(&before, &after), None);
}
