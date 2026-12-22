//! Boxes painted a run of edge pixels at a time against the shader's branch for each pixel.

use super::super::super::shade::{self, Clip};
use super::super::super::{Scene, Target, blend, paint};
use crate::pixels::ImageAtlas;
use crate::render::{ClipCurve, Instance, KIND_GRADIENT, KIND_RECT, NO_CLIP, pack_fade};
use crate::text::Atlas;

const SIZE: (u32, u32) = (160, 96);
const CLEAR: [f32; 4] = [0.1, 0.2, 0.3, 0.9];

fn one_pixel_at_a_time(i: &Instance) -> Vec<u8> {
    let clear = [CLEAR[2], CLEAR[1], CLEAR[0], CLEAR[3]].map(|v| blend::q(v * 255.0));
    let mut out = clear.repeat((SIZE.0 * SIZE.1) as usize);
    let (clip, kind) = (Clip::of(i), i.kind().expect("a box"));
    let bounds = i.pixel_bounds(SIZE.0 as i32, SIZE.1 as i32);
    for y in bounds[1]..bounds[3] {
        for x in bounds[0]..bounds[2] {
            let p = [x as f32 + 0.5, y as f32 + 0.5];
            let c = shade::boxes(i, kind, p).map(|v| v * clip.alpha(p));
            let at = (y as usize * SIZE.0 as usize + x as usize) * 4;
            blend::over_rgba(&mut out[at..at + 4], c);
        }
    }
    out
}

/// A border on some sides only leaves an inner box that may be too low for the box's radius, and
/// so rounds by less than the box does.
#[test]
fn boxes_with_a_border_on_some_sides_match_the_shader() {
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = |lo: f32, hi: f32| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        lo + (hi - lo) * ((seed >> 40) as f32 / (1u64 << 24) as f32)
    };
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    for case in 0..1500 {
        let at = |v: f32| if case % 3 == 0 { v.round() } else { v };
        let sides: [f32; 4] = if case == 0 {
            [5.0, 0.0, 0.0, 0.0]
        } else {
            std::array::from_fn(|_| [0.0, 0.0, 1.0, at(next(0.0, 6.0))][next(0.0, 4.0) as usize % 4])
        };
        let i = Instance {
            rect: if case == 0 { [2.0, 2.0, 150.0, 40.0] } else { [at(next(-3.0, 40.0)), at(next(-3.0, 30.0)), at(next(6.0, 110.0)), at(next(6.0, 60.0))] },
            radii: if case == 0 { [20.0; 4] } else { std::array::from_fn(|_| [0.0, next(0.0, 12.0), next(0.0, 40.0), 999.0][next(0.0, 4.0) as usize % 4]) },
            fill: [0.4, 0.1, 0.5, 1.0],
            border: [0.2, 0.6, 0.1, 1.0],
            params: [sides.iter().fold(0.0, |most, &w| w.max(most)), KIND_RECT, 0.0, 1.0],
            uv: sides,
            clip: NO_CLIP,
            fade: [0; 4],
        };
        if !shade::has_sides(&i) { continue; }
        let scene = Scene::new(std::slice::from_ref(&i), &atlas, &images, SIZE, CLEAR).srgb_blend(true);
        let mut got = vec![0u8; (SIZE.0 * SIZE.1 * 4) as usize];
        paint(&scene, &mut Target::new(&mut got, SIZE.0, SIZE.1), 1).expect("paints the box");
        let want = one_pixel_at_a_time(&i);
        let off = got.iter().zip(&want).position(|(g, w)| g != w);
        assert!(off.is_none(), "case {case} at byte {off:?}: {:?} {:?} sides {sides:?}", i.rect, i.radii);
    }
}

#[test]
fn edges_match_the_shader_for_every_box() {
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = |lo: f32, hi: f32| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        lo + (hi - lo) * ((seed >> 40) as f32 / (1u64 << 24) as f32)
    };
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    for case in 0..3000 {
        let at = |v: f32| if case % 3 == 0 { v.round() } else { v };
        let rect = [at(next(-20.0, 140.0)), at(next(-20.0, 80.0)), at(next(0.3, 90.0)), at(next(0.3, 70.0))];
        let radii = std::array::from_fn(|_| match next(0.0, 4.0) as u32 {
            0 => 0.0,
            1 => next(0.0, 3.0),
            _ => next(0.0, 50.0),
        });
        let gradient = case % 4 == 1;
        let mut i = Instance {
            rect,
            radii,
            fill: [next(0.0, 0.6), next(0.0, 0.6), next(0.0, 0.6), next(0.6, 1.0)],
            border: [0.0; 4],
            params: [0.0, if gradient { KIND_GRADIENT } else { KIND_RECT }, if case % 5 == 0 { next(0.0, 4.0) } else { 0.0 }, 1.0],
            uv: if gradient { [next(0.0, 0.5), next(0.0, 0.5), next(0.0, 0.5), next(0.5, 1.0)] } else { [0.0; 4] },
            clip: NO_CLIP,
            fade: [0; 4],
        };
        if case % 7 == 2 {
            i.clip = [next(0.0, 60.0), next(0.0, 40.0), next(60.0, 160.0), next(40.0, 96.0)];
            if case % 2 == 0 {
                i.round_clip(next(1.0, 20.0), ClipCurve::Circular);
            } else {
                i.fade = pack_fade([0.0, 18.0, 0.0, 11.0], i.clip, i.clip);
            }
        }
        let scene = Scene::new(std::slice::from_ref(&i), &atlas, &images, SIZE, CLEAR).srgb_blend(true);
        let mut got = vec![0u8; (SIZE.0 * SIZE.1 * 4) as usize];
        paint(&scene, &mut Target::new(&mut got, SIZE.0, SIZE.1), 1).expect("paints the box");
        let want = one_pixel_at_a_time(&i);
        let off = got.iter().zip(&want).position(|(g, w)| g != w);
        assert!(off.is_none(), "case {case} at byte {off:?}: {rect:?} {radii:?} clip {:?}", i.clip);
    }
}
