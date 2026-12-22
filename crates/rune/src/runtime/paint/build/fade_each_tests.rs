use crate::render::{Instance, KIND_RECT};
use crate::{Color, Cx, El, Env, Live, RendererKind, Runtime, el};

struct Page {
    opacity: Live<f32>,
    raised: bool,
}

fn view(page: &Page, _: &mut Cx<Page>) -> El {
    let part = el().key("part").absolute(40.0, 0.0).size(20.0, 20.0).fill(Color::WHITE);
    el().key("page")
        .size(100.0, 40.0)
        .live_opacity(&page.opacity)
        .fade_each(true)
        // Two of them: a layer around one paint alone is folded into it.
        .child(el().key("still").absolute(0.0, 0.0).size(10.0, 10.0).fill(Color::WHITE))
        .child(el().key("beside").absolute(12.0, 0.0).size(14.0, 10.0).fill(Color::WHITE))
        .child(if page.raised { part.raise() } else { part })
}

/// The boxes 10 and 20 points wide as a frame at half the page's opacity draws them, and whether
/// each lies inside the page's layer.
fn boxes(raised: bool, kind: RendererKind) -> [(f32, bool); 2] {
    let page = Page { opacity: Live::new(0.5), raised };
    let mut rt = Runtime::new(page, view, (200.0, 100.0), Env::default());
    rt.set_renderer_kind(kind);
    rt.frame(0.0);
    rt.frame(1.0);
    let open = rt.instances.iter().position(|i| i.kind() == Some(crate::render::Kind::Layer)).expect("a layer");
    let close = rt.instances.iter().position(|i| i.kind() == Some(crate::render::Kind::LayerEnd)).expect("its end");
    [10.0, 20.0].map(|width| {
        let is_it = |i: &Instance| i.params[1] == KIND_RECT && (i.rect[2] - width).abs() < 0.5;
        let at = rt.instances.iter().position(is_it).expect("the box");
        (rt.instances[at].fill[3], (open..close).contains(&at))
    })
}

#[test]
fn a_raised_part_fades_with_its_page() {
    for kind in [RendererKind::Cpu, RendererKind::Gpu] {
        assert_eq!(boxes(false, kind), [(1.0, true), (1.0, true)], "the layer fades what is in it");
        let [(_, inside), (part, part_inside)] = boxes(true, kind);
        assert!(inside && !part_inside, "a raised part is drawn above the layer");
        assert!((part - 0.5).abs() < 0.01, "and takes the page's opacity itself, not {part}");
    }
}
