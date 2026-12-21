//! Layers whose opacity is each paint's (`Instance::layer_fades_each`, `El::fade_each`): before
//! anything else looks at a frame, that opacity goes into what the layer holds, and the layer
//! stays behind as one that draws straight into its parent. Everything after sees plain paints
//! whose colours changed, so binning, damage and occlusion need to know nothing of it, and a
//! fading page costs its own pixels instead of a half-float target and a composite over them.

use super::bin::covers;
use super::shade::Clip;
use crate::render::{Instance, Kind, NO_CLIP, compose_hard_clip};

/// Copies `instances` to `out`, index for index, with every such layer spread over its paints.
/// `false`, with `out` untouched, for a frame that has none.
pub(super) fn spread(instances: &[Instance], out: &mut Vec<Instance>) -> bool {
    let Some(first) = instances.iter().position(Instance::layer_fades_each) else { return false };
    out.clear();
    out.extend_from_slice(instances);
    // Outer layers first: one inside another has taken the outer's opacity by its turn.
    for at in first..out.len() {
        if out[at].layer_fades_each() { spread_one(&mut out[at..]); }
    }
    true
}

/// Spreads the layer `scope[0]` begins, if everything directly in it can take its opacity and
/// its clip. Otherwise the layer stays as it was and fades as a group.
fn spread_one(scope: &mut [Instance]) {
    let begin = scope[0];
    if !begin.layer_is_plain() || begin.params[2] != 0.0 || begin.params[3] != 0.0 || begin.border[1] != 0.0 || begin.radii != [0.0; 4] {
        return;
    }
    if !each_inside(&mut scope[1..], &mut |i| clip_inside(i, &begin).is_some()) { return; }
    each_inside(&mut scope[1..], &mut |i| {
        if let Some((clip, fade)) = clip_inside(i, &begin) { (i.clip, i.fade) = (clip, fade); }
        i.scale_opacity(begin.fill[3]);
        true
    });
    // What it was stays in a word a plain layer doesn't read, so a frame that only fades still
    // differs from the one before by its layer (`scroll::plan`).
    scope[0] = Instance { fill: [begin.fill[3], 0.0, 0.0, 1.0], clip: NO_CLIP, fade: [0; 4], ..begin.with_fade_each(false) };
}

/// Hands `f` each thing directly inside a layer, given what follows its begin record: paints, and
/// whole layers by their own begin records. `false` once `f` is, or if the layer never ends.
fn each_inside(rest: &mut [Instance], f: &mut dyn FnMut(&mut Instance) -> bool) -> bool {
    let mut depth = 0usize;
    for i in rest {
        let kind = i.kind();
        if kind == Some(Kind::LayerEnd) {
            if depth == 0 { return true; }
            depth -= 1;
            continue;
        }
        if depth == 0 && !f(i) { return false; }
        if kind == Some(Kind::Layer) { depth += 1; }
    }
    false
}

/// The clip and soft or round edges `i` has once it draws outside the layer `begin` opens, when
/// one instance can say both its own and the layer's. `None` too for what a layer's opacity
/// can't go into: an effect slot, and a backdrop blur, which reads what is under it.
fn clip_inside(i: &Instance, begin: &Instance) -> Option<([f32; 4], [u32; 4])> {
    if matches!(i.kind(), Some(Kind::Effect | Kind::BackdropBlur) | None) { return None; }
    if begin.clip == NO_CLIP && begin.fade == [0; 4] { return Some((i.clip, i.fade)); }
    if i.clip == NO_CLIP && i.fade == [0; 4] { return Some((begin.clip, begin.fade)); }
    if begin.fade == [0; 4]
        && let Some(clip) = compose_hard_clip(i.clip, begin.clip)
        // Soft edges are measured from the clip's own.
        && (i.fade == [0; 4] || clip == i.clip)
    {
        return Some((clip, i.fade));
    }
    // Only one of the two can be soft or round. The paint's own is enough where the layer's is
    // whole over all of it. (A layer's record bounds its own box, not all it holds.)
    let reach = if i.kind() == Some(Kind::Layer) { i.clip } else { i.quad_bounds()? };
    let r = [
        reach[0].max(i.clip[0]).floor() - 1.0,
        reach[1].max(i.clip[1]).floor() - 1.0,
        reach[2].min(i.clip[2]).ceil() + 1.0,
        reach[3].min(i.clip[3]).ceil() + 1.0,
    ];
    (r[2] <= r[0] || r[3] <= r[1] || covers(None, &Clip::of(begin), r)).then_some((i.clip, i.fade))
}

#[cfg(test)]
#[path = "spread_tests.rs"]
mod tests;
