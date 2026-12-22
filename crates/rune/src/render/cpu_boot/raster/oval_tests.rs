//! Boxes with oval corners against the area they cover, counted row by thin row.

use super::super::super::shade::is_oval;
use super::super::super::{Scene, Target, blend, paint};
use super::Oval;
use crate::pixels::ImageAtlas;
use crate::render::{Instance, KIND_RECT, NO_CLIP};
use crate::text::Atlas;
use crate::{Color, Cx, El, Env, RendererKind, Runtime, el};

const SIZE: (u32, u32) = (96, 64);
const THIN: u32 = 64;

fn oval(rect: [f32; 4], [x, y]: [f32; 2], fill: [f32; 4]) -> Instance {
    Instance {
        rect,
        radii: [x.min(y); 4],
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0, y / x, 0.0, -2.0],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

/// The box `by` further in, as a rectangle and its radii.
fn further_in([left, top, w, h]: [f32; 4], [rx, ry]: [f32; 2], by: f32) -> ([f32; 4], [f32; 2]) {
    let radii = [rx.min(w * 0.5), ry.min(h * 0.5)].map(|r| (r - by).max(0.0));
    ([left + by, top + by, (w - 2.0 * by).max(0.0), (h - 2.0 * by).max(0.0)], radii)
}

/// How much of pixel (`x`, `y`) the box covers.
fn covered([left, top, w, h]: [f32; 4], radii: [f32; 2], x: u32, y: u32) -> f32 {
    if w <= 0.0 || h <= 0.0 { return 0.0; }
    let [left, top, w, h] = [left, top, w, h].map(f64::from);
    let (rx, ry) = (f64::from(radii[0]).min(w * 0.5), f64::from(radii[1]).min(h * 0.5));
    let x = f64::from(x);
    // The part of the row the box is in, so that an edge between two thin rows costs nothing.
    let (from, to) = (f64::from(y).max(top), (f64::from(y) + 1.0).min(top + h));
    if x + 1.0 <= left || x >= left + w || to <= from { return 0.0; }
    let sum: f64 = (0..THIN)
        .map(|n| {
            let at = from + (to - from) * (f64::from(n) + 0.5) / f64::from(THIN);
            let past = (top + ry - at).max(at - (top + h - ry));
            let v = if past > 0.0 { (past / ry).min(1.0) } else { 0.0 };
            let cut = rx * (1.0 - (1.0 - v * v).sqrt());
            ((left + w - cut).min(x + 1.0) - (left + cut).max(x)).max(0.0)
        })
        .sum();
    (sum / f64::from(THIN) * (to - from)) as f32
}

fn cases(count: usize, mut each: impl FnMut([f32; 4], [f32; 2])) {
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = |lo: f32, hi: f32| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        lo + (hi - lo) * ((seed >> 40) as f32 / (1u64 << 24) as f32)
    };
    each([10.0, 10.0, 40.0, 6.0], [4.0, 4.0]);
    each([10.0, 10.0, 0.6, 30.0], [9.0, 9.0]);
    for case in 0..count {
        let at = |v: f32| if case % 3 == 0 { v.round().max(1.0) } else { v };
        let rect = [at(next(-6.0, 60.0)), at(next(-6.0, 40.0)), at(next(0.3, 50.0)), at(next(0.3, 40.0))];
        let radius = at(next(0.3, 24.0));
        let other = if case % 2 == 0 { radius } else { at(next(0.3, 24.0)) };
        each(rect, [radius, other]);
    }
}

#[test]
fn each_pixel_is_covered_by_the_area_the_box_has_in_it() {
    cases(400, |rect, radii| {
        let box_ = Oval::of(&oval(rect, radii, [1.0; 4])).expect("an oval box");
        for y in 0..SIZE.1 {
            let row = box_.row(y);
            for x in 0..SIZE.0 {
                let got = row.as_ref().map_or(0.0, |row| box_.cover(row, x));
                let want = covered(rect, radii, x, y);
                assert!((got - want).abs() < 0.006, "{rect:?} {radii:?} at {x}, {y}: {got} for {want}");
            }
        }
    });
}

/// The whole of what is drawn, its spans included, inside a clip and out of one.
#[test]
fn the_painter_draws_what_each_pixel_is_covered_by() {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    cases(200, |rect, radii| {
        for clip in [NO_CLIP, [20.0, 4.0, 40.0, 50.0]] {
            let i = Instance { clip, ..oval(rect, radii, [0.5, 0.5, 0.5, 0.5]) };
            let scene = Scene::new(std::slice::from_ref(&i), &atlas, &images, SIZE, [0.0; 4]).srgb_blend(true);
            let mut got = vec![0u8; (SIZE.0 * SIZE.1 * 4) as usize];
            paint(&scene, &mut Target::new(&mut got, SIZE.0, SIZE.1), 1).expect("paints the box");
            for (at, px) in got.chunks(4).enumerate() {
                let (x, y) = (at as u32 % SIZE.0, at as u32 / SIZE.0);
                let inside = clip == NO_CLIP || (20..40).contains(&x) && (4..50).contains(&y);
                let want = if inside { blend::q(covered(rect, radii, x, y) * 127.5) } else { 0 };
                assert!(px[3].abs_diff(want) <= 1, "{rect:?} {radii:?} at {x}, {y}: {} for {want}", px[3]);
            }
        }
    });
}

/// A border covers what lies between the box and the one inside it, over the fill or over nothing.
#[test]
fn a_border_covers_the_area_between_two_oval_boxes() {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let mut case = 0;
    cases(300, |rect, radii| {
        case += 1;
        let line = [1.0, 2.0, 2.5, 7.0][case % 4];
        for (fill, border) in [(0.0, 0.8), (0.5, 0.25), (0.5, 1.0)] {
            let i = Instance { fill: [fill; 4], border: [border; 4], params: [line, KIND_RECT, 0.0, 1.0], ..oval(rect, radii, [0.0; 4]) };
            assert!(is_oval(&i));
            let scene = Scene::new(std::slice::from_ref(&i), &atlas, &images, SIZE, [0.0; 4]).srgb_blend(true);
            let mut got = vec![0u8; (SIZE.0 * SIZE.1 * 4) as usize];
            paint(&scene, &mut Target::new(&mut got, SIZE.0, SIZE.1), 1).expect("paints the box");
            let (inner, left) = further_in(rect, radii, line);
            // An opaque border hides the fill, which then ends half way under it.
            let (under, to) = further_in(rect, radii, if border == 1.0 { line * 0.5 } else { 0.0 });
            for (at, px) in got.chunks(4).enumerate() {
                let (x, y) = (at as u32 % SIZE.0, at as u32 / SIZE.0);
                let ring = (covered(rect, radii, x, y) - covered(inner, left, x, y)).max(0.0);
                let want = blend::q((border * ring + fill * covered(under, to, x, y) * (1.0 - border * ring)) * 255.0);
                assert!(px[3].abs_diff(want) <= 3, "{rect:?} {radii:?} line {line}, {fill} under {border} at {x}, {y}: {} for {want}", px[3]);
            }
        }
    });
}

fn bar(_: &(), _: &mut Cx<()>) -> El {
    let bar = |y: f32| el().absolute(10.0, y).size(40.0, 6.0).fill(Color::WHITE);
    el().size(96.0, 64.0)
        .child(bar(4.0).radius_xy(4.0, 4.0))
        .child(bar(14.0).radius_xy(4.0, 2.0))
        .child(bar(24.0).radius_xy(4.0, 2.0).radius(3.0))
        .child(bar(34.0).radius_xy(0.0, 2.0))
        .child(bar(44.0).radius_xy(4.0, 3.0).border(1.0, Color::WHITE.alpha(0.5)))
}

#[test]
fn an_element_draws_its_oval_corners_in_one_instance() {
    let mut rt = Runtime::new((), bar, (96.0, 64.0), Env::default());
    rt.set_renderer_kind(RendererKind::Cpu);
    rt.frame(0.0);
    let boxes: Vec<&Instance> = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Rect) && i.fill[3] > 0.0).collect();
    let shape = |i: &Instance| (i.radii, i.uv, is_oval(i));
    assert_eq!(boxes.iter().map(|i| shape(i)).collect::<Vec<_>>(), [
        ([4.0; 4], [0.0, 1.0, 0.0, -2.0], true),
        ([2.0; 4], [0.0, 0.5, 0.0, -2.0], true),
        ([3.0; 4], [0.0; 4], false),
        ([0.0; 4], [0.0; 4], false),
        ([3.0; 4], [0.0, 0.75, 0.0, -2.0], true),
    ]);
}

/// The bar of `bar`'s second row, with a round hole at its right end or whole.
fn holed(cut: &bool, _: &mut Cx<bool>) -> El {
    let bar = el().absolute(10.0, 14.0).size(40.0, 6.0).fill(Color::WHITE).radius_xy(4.0, 2.0);
    el().size(96.0, 64.0).child(if *cut { bar.cutout_circle([40.0, 3.0], 5.0, 6.0) } else { bar })
}

#[test]
fn a_round_hole_leaves_a_box_its_oval_corners() {
    let [whole, cut] = [false, true].map(|cut| {
        let mut rt = Runtime::new(cut, holed, (96.0, 64.0), Env::default());
        rt.set_renderer_kind(RendererKind::Cpu);
        rt.frame(0.0);
        let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, SIZE, [0.0; 4]).srgb_blend(true);
        let mut got = vec![0u8; (SIZE.0 * SIZE.1 * 4) as usize];
        paint(&scene, &mut Target::new(&mut got, SIZE.0, SIZE.1), 1).expect("paints the bar");
        got
    });
    let alpha = |picture: &[u8], x: u32, y: u32| picture[((y * SIZE.0 + x) * 4 + 3) as usize];
    for y in 0..SIZE.1 {
        for x in 0..40 {
            let (cut, whole) = (alpha(&cut, x, y), alpha(&whole, x, y));
            assert!(cut.abs_diff(whole) <= 1, "at {x}, {y}: {cut} for {whole}");
        }
    }
    assert_eq!((alpha(&whole, 49, 17), alpha(&cut, 49, 17)), (255, 0), "the hole is cut");
}
