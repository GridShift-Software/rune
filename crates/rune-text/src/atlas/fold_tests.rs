use crate::{Facing, Icon, IconSource, TextSystem};

static DOT: Icon = Icon { name: "fold-dot", view: 24.0, body: r#"<circle cx="12" cy="12" r="9" fill="currentColor"/>"# };
static BAR: Icon = Icon { name: "fold-bar", view: 24.0, body: r#"<rect x="4" y="9" width="16" height="6" fill="currentColor"/>"# };

fn place(ts: &mut TextSystem, icon: &'static Icon, size: f32) {
    ts.icon_quad_placed_source(&IconSource::Static(icon), size, [4.0, 4.0], Facing::Upright, 1.0).expect("a mask");
}

#[test]
fn a_folded_page_comes_back_byte_for_byte_and_takes_new_masks() {
    let [mut ts, mut plain] = [(); 2].map(|()| TextSystem::default());
    for ts in [&mut ts, &mut plain] {
        ts.begin_frame();
        place(ts, &DOT, 18.0);
    }
    ts.atlas.fold();
    assert!(ts.atlas.data.is_empty() && ts.atlas.cpu_bytes() < plain.atlas.cpu_bytes() / 20);
    ts.atlas.unfold();
    assert_eq!(ts.atlas.data, plain.atlas.data);

    // A mask that comes while it is folded lies beside the old one.
    ts.atlas.fold();
    for ts in [&mut ts, &mut plain] {
        place(ts, &BAR, 18.0);
    }
    assert_eq!(ts.atlas.data, plain.atlas.data);

    // So does one of the next frame, on a new shelf. A page of two shelves stays as it is.
    ts.atlas.fold();
    for ts in [&mut ts, &mut plain] {
        ts.begin_frame();
        (0..90).for_each(|step| place(ts, &DOT, 20.0 + step as f32));
    }
    assert_eq!(ts.atlas.data, plain.atlas.data);
    ts.atlas.fold();
    assert!(!ts.atlas.data.is_empty());
}

#[test]
fn a_page_that_is_released_while_folded_starts_empty() {
    let mut ts = TextSystem::default();
    ts.begin_frame();
    place(&mut ts, &DOT, 18.0);
    ts.atlas.fold();
    ts.release_masks();
    ts.atlas.unfold();
    assert!(ts.atlas.data.is_empty() && ts.atlas.cpu_bytes() == 0);
}
