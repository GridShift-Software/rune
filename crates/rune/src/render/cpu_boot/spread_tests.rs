use super::super::{CpuPainter, Scene, Target};
use super::spread;
use crate::pixels::ImageAtlas;
use crate::render::{Instance, KIND_BACKDROP_BLUR, KIND_GRADIENT, KIND_RECT, LayerSpec, NO_CLIP, pack_clip_radii};
use crate::text::Atlas;

const SIZE: (u32, u32) = (160, 96);

fn rect(bounds: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance { rect: bounds, radii: [6.0; 4], fill, border: [0.0; 4], params: [0.0, KIND_RECT, 0.0, 1.0], uv: [0.0; 4], clip: NO_CLIP, fade: [0; 4] }
}

fn fading(opacity: f32, clip: [f32; 4], radius: f32) -> Instance {
    let mut begin = Instance::begin_layer([0.0, 0.0, 160.0, 96.0], clip, LayerSpec { opacity, ..LayerSpec::default() }).with_fade_each(true);
    if radius > 0.0 { begin.fade[3] = pack_clip_radii(clip, [radius; 4]); }
    begin
}

fn painted(painter: &mut CpuPainter, instances: &[Instance], px: &mut [u8]) {
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let scene = Scene::new(instances, &atlas, &images, SIZE, [0.0, 0.0, 0.0, 1.0]).srgb_blend(true);
    painter.paint(&scene, &mut Target::new(px, SIZE.0, SIZE.1)).expect("the CPU paints it");
}

fn alone(instances: &[Instance]) -> Vec<u8> {
    let mut px = vec![0u8; (SIZE.0 * SIZE.1 * 4) as usize];
    painted(&mut CpuPainter::new(1), instances, &mut px);
    px
}

fn page(shift: f32) -> Vec<Instance> {
    let mut gradient = rect([shift + 70.5, 12.0, 60.0, 30.0], [0.2, 0.1, 0.0, 0.5]);
    (gradient.params[1], gradient.uv) = (KIND_GRADIENT, [0.0, 0.3, 0.6, 0.9]);
    let mut cut = rect([shift + 20.0, 40.0, 100.0, 40.0], [0.4, 0.4, 0.4, 0.4]);
    cut.clip = [30.0, 44.0, 110.0, 70.0];
    vec![rect([shift + 8.0, 8.0, 80.0, 50.0], [0.7, 0.0, 0.1, 0.8]), gradient, cut, rect([shift + 40.0, 30.0, 40.0, 40.0], [0.0, 0.9, 0.2, 1.0])]
}

/// What the layer stands for: the same paints with the opacity in their own colours.
fn by_hand(page: &[Instance], opacity: f32, clip: [f32; 4], fade: [u32; 4]) -> Vec<Instance> {
    page.iter()
        .map(|i| {
            let mut i = *i;
            i.scale_opacity(opacity);
            if i.clip == NO_CLIP { (i.clip, i.fade) = (clip, fade); }
            i
        })
        .collect()
}

fn same(a: &[Instance], b: &[Instance]) -> bool { bytemuck::cast_slice::<_, u8>(a) == bytemuck::cast_slice::<_, u8>(b) }

fn within(begin: Instance, page: Vec<Instance>) -> Vec<Instance> {
    std::iter::once(begin).chain(page).chain([Instance::end_layer()]).collect()
}

#[test]
fn a_fading_page_paints_as_its_paints_faded_one_by_one() {
    let round = [4.0, 4.0, 156.0, 92.0];
    for (clip, radius) in [(NO_CLIP, 0.0), ([10.0, 6.0, 150.0, 90.0], 0.0), (round, 18.0)] {
        let mut painter = CpuPainter::new(1);
        let mut live = vec![0u8; (SIZE.0 * SIZE.1 * 4) as usize];
        // One painter over the whole motion, so what it keeps between frames is under test too.
        for (opacity, shift) in [(0.0, 0.0), (0.2, 3.0), (0.2, 3.0), (0.55, 3.0), (0.8, 9.0), (1.0, 9.0), (0.4, 9.0)] {
            let begin = fading(opacity, clip, radius);
            let fade = if radius > 0.0 { begin.fade } else { [0; 4] };
            painted(&mut painter, &within(begin, page(shift)), &mut live);
            let expect = alone(&by_hand(&page(shift), opacity, clip, fade));
            assert!(live == expect, "opacity {opacity} shift {shift} clip {clip:?} radius {radius}");
        }
    }
}

#[test]
fn a_picture_of_a_fading_page_is_what_the_window_shows() {
    let frame = within(fading(0.5, NO_CLIP, 0.0), page(0.0));
    let (atlas, images) = (Atlas::new(), ImageAtlas::default());
    let scene = Scene::new(&frame, &atlas, &images, SIZE, [0.0, 0.0, 0.0, 1.0]).srgb_blend(true);
    let mut once = vec![0u8; (SIZE.0 * SIZE.1 * 4) as usize];
    super::super::paint(&scene, &mut Target::new(&mut once, SIZE.0, SIZE.1), 1).expect("the CPU paints it");
    assert!(once == alone(&frame));
}

#[test]
fn a_frame_without_such_a_layer_is_not_copied() {
    let mut out = Vec::new();
    assert!(!spread(&page(0.0), &mut out));
    let grouped = fading(0.5, NO_CLIP, 0.0).with_fade_each(false);
    assert!(!spread(&within(grouped, page(0.0)), &mut out));
    assert!(out.is_empty() && out.capacity() == 0);
}

#[test]
fn a_layer_inside_takes_the_outer_fade_once() {
    let mut inner = within(fading(0.5, NO_CLIP, 0.0), vec![rect([10.0, 10.0, 40.0, 40.0], [1.0; 4])]);
    let group = within(fading(0.25, NO_CLIP, 0.0).with_fade_each(false), vec![rect([60.0, 10.0, 40.0, 40.0], [1.0; 4])]);
    inner.extend(group);
    let all = within(fading(0.5, NO_CLIP, 0.0), inner);
    let mut out = Vec::new();
    assert!(spread(&all, &mut out));
    assert_eq!(out.len(), all.len(), "indices stay");
    assert_eq!(out[2].fill, [0.25; 4], "both fades reach a paint of the inner one");
    assert_eq!(out[4].fill[3], 0.125, "a group inside keeps its layer, faded once more");
    assert_eq!(out[5].fill, [1.0; 4], "and its paints as they were");
    assert!(out.iter().all(|i| !i.layer_fades_each()));
}

#[test]
fn what_cannot_take_the_fade_keeps_the_layer() {
    let mut out = Vec::new();
    let mut blur = rect([20.0, 20.0, 40.0, 40.0], [0.0, 0.0, 0.0, 1.0]);
    (blur.params[0], blur.params[1]) = (8.0, KIND_BACKDROP_BLUR);
    let all = within(fading(0.5, NO_CLIP, 0.0), vec![rect([10.0, 10.0, 40.0, 40.0], [1.0; 4]), blur]);
    assert!(spread(&all, &mut out));
    assert!(same(&out, &all), "a backdrop blur reads what is under its group");

    // A paint clipped on its own, across the layer's round corner.
    let mut corner = rect([0.0, 0.0, 60.0, 60.0], [1.0; 4]);
    corner.clip = [0.0, 0.0, 40.0, 40.0];
    let all = within(fading(0.5, [0.0, 0.0, 160.0, 96.0], 24.0), vec![corner]);
    assert!(spread(&all, &mut out));
    assert!(same(&out, &all), "one record can't hold both clips");

    // Clear of the corner it only needs its own.
    corner.clip = [30.0, 30.0, 60.0, 60.0];
    let all = within(fading(0.5, [0.0, 0.0, 160.0, 96.0], 24.0), vec![corner]);
    assert!(spread(&all, &mut out));
    assert_eq!((out[1].clip, out[1].fill), (corner.clip, [0.5; 4]));
    assert_eq!(out[0].fill[3], 1.0);
}
