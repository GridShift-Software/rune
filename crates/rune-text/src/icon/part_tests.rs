//! Icons whose drawing starts inside a pixel ([`Part`]).

use super::*;
use crate::TextSystem;

static PLAY: Icon = Icon {
    name: "part-play",
    view: 24.0,
    body: r#"<path d="M7 4L20 12L7 20Z" fill="currentColor"/>"#,
};
static CLOCK: Icon = Icon {
    name: "part-clock",
    view: 24.0,
    body: r#"<circle cx="12" cy="12" r="9" fill="none" stroke="currentColor" stroke-width="2"/><path d="M12 7V12L15.5 14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>"#,
};
static BARS: Icon = Icon {
    name: "part-bars",
    view: 24.0,
    body: r#"<g opacity=".8"><rect x="4" y="9" width="4" height="11" fill="currentColor"/><rect x="14" y="4" width="5" height="16" rx="2" fill="currentColor"/></g>"#,
};

/// Groups in groups, what they hand down, turns, dashes and three kinds of opacity.
static NESTED: Icon = Icon {
    name: "part-nested",
    view: 24.0,
    body: r#"<g transform="rotate(30 12 12)" stroke="currentColor" stroke-width="1.5" fill="none" opacity=".6"><g stroke-dasharray="3 2" stroke-dashoffset="1"><path d="M4 6C8 2 16 2 20 6"/></g><circle cx="12" cy="14" r="5" opacity=".5"/><path transform="translate(1 2)" d="M9 14h6" stroke-linecap="round"/></g><rect x="3" y="18" width="18" height="3" rx="1.5" fill="currentColor" fill-opacity="50%"/><g display="none"><path d="M0 0H24V24Z"/></g>"#,
};

/// The coverage in pixels and where its middle lies.
fn weigh(cov: &[u8], px: u32) -> (f64, [f64; 2]) {
    let (mut sum, mut at) = (0.0, [0.0; 2]);
    for (i, &c) in cov.iter().enumerate() {
        let c = f64::from(c) / 255.0;
        sum += c;
        at[0] += c * (f64::from(i as u32 % px) + 0.5);
        at[1] += c * (f64::from(i as u32 / px) + 0.5);
    }
    assert!(sum > 0.0, "nothing drawn");
    (sum, at.map(|v| v / sum))
}

fn canvas(size: f32, part: Part) -> u32 {
    let [x, y] = part.px();
    (size + x.max(y) - 1.0 / 64.0).ceil() as u32
}

fn covered(icon: &Icon, size: f32, part: Part) -> (Vec<u8>, u32) {
    let (px, [x, y]) = (canvas(size, part), part.px());
    let zero = Point::new(0.0, 0.0);
    (icon_coverage_in(dynamic::IconData::from_icon(icon), px, size, Point::new(x, y), zero, 1.0), px)
}

#[test]
fn a_drawing_keeps_its_weight_and_moves_by_the_part_of_a_pixel() {
    for icon in [&PLAY, &CLOCK, &BARS] {
        for size in [18.0, 22.5, 27.0] {
            let (whole, px) = covered(icon, size, Part::default());
            let (ink, middle) = weigh(&whole, px);
            for (x, y) in (0..8u8).flat_map(|x| (0..8u8).map(move |y| (x, y))) {
                let part = Part { x, y };
                let (cov, px) = covered(icon, size, part);
                let (there, at) = weigh(&cov, px);
                let label = format!("{} at {size} px, part {x}/8, {y}/8", icon.name);
                assert!((there / ink - 1.0).abs() < 0.03, "{label}: {there} pixels of ink, {ink} on whole pixels");
                for (axis, by) in part.px().into_iter().enumerate() {
                    let moved = at[axis] - middle[axis];
                    // The scan converter rounds edges a little differently in each place, so the
                    // middle may be off, but by less than the step to the next part.
                    assert!((moved - f64::from(by)).abs() < 0.1, "{label}: moved {moved} on axis {axis}");
                }
            }
        }
    }
}

#[test]
fn a_mirrored_drawing_moves_the_same_way() {
    let mut ts = TextSystem::default();
    let icon = IconSource::Static(&PLAY);
    let mut middle = |origin: [f32; 2], facing| {
        let q = ts.icon_quad_placed_source(&icon, 18.0, origin, facing, 1.0).expect("a mask");
        let (cov, px) = (mask(&ts, &q), q.rect[2] as u32);
        f64::from(q.rect[0]) + weigh(&cov, px).1[0]
    };
    let upright = middle([40.0, 8.0], Facing::Upright);
    // The triangle leans right of its box's middle by as much as its mirror image leans left.
    assert!((middle([40.375, 8.0], Facing::Mirrored) - (2.0 * 49.0 + 0.375 - upright)).abs() < 0.06);
}

/// The texels a quad draws.
fn mask(ts: &TextSystem, q: &crate::GlyphQuad) -> Vec<u8> {
    let (x, y, side) = (q.uv[0] as usize, q.uv[1] as usize, q.rect[2] as usize);
    let stride = crate::ATLAS_SIZE as usize;
    (0..side).flat_map(|row| ts.atlas.data[(y + row) * stride + x..][..side].iter().copied()).collect()
}

#[test]
fn a_placed_icon_stands_on_whole_pixels_with_its_part_in_the_mask() {
    let mut ts = TextSystem::default();
    let icon = IconSource::Static(&CLOCK);
    let q = ts.icon_quad_placed_source(&icon, 18.0, [5.27, -6.5], Facing::Upright, 1.0).expect("a mask");
    assert_eq!(q.rect, [5.0, -7.0, 19.0, 19.0], "5.27 is drawn at 5 1/4, -6.5 at half past -7");
    assert_eq!(mask(&ts, &q), covered(&CLOCK, 18.0, Part { x: 2, y: 4 }).0);
}

#[test]
fn whole_pixels_share_one_mask_and_a_slide_takes_eight() {
    let mut ts = TextSystem::default();
    let icon = IconSource::Static(&PLAY);
    let still = ts.icon_quad_sized_scaled_source(&icon, (18, 18.0), [5.0, 7.0], Facing::Upright, 1.0).expect("a mask");
    let placed = ts.icon_quad_placed_source(&icon, 18.0, [5.0, 7.0], Facing::Upright, 1.0).expect("a mask");
    assert_eq!((placed.rect, placed.uv), (still.rect, still.uv));
    assert_eq!(ts.atlas.icons.len(), 1, "the mask of any other icon on whole pixels");
    for step in 0..400 {
        ts.icon_quad_placed_source(&icon, 18.0, [step as f32 * 0.137, 7.0], Facing::Upright, 1.0).expect("a mask");
    }
    assert_eq!(ts.atlas.icons.len(), 8, "one mask for each part of a pixel a slide stops at");
    assert_eq!(ts.drawings.len(), 1, "the markup is read once for them");
    ts.rest();
    assert_eq!(ts.drawings.len(), 0, "an app at rest keeps no drawing");
}

#[test]
fn a_kept_drawing_covers_what_its_markup_does() {
    let mut drawings = drawing::Drawings::default();
    for icon in [&PLAY, &CLOCK, &BARS, &NESTED] {
        let (data, key) = (dynamic::IconData::from_icon(icon), IconCacheKey::Static(std::ptr::from_ref(icon).addr()));
        for size in [14.0, 18.0, 22.5, 27.0] {
            for (x, y) in (0..8u8).flat_map(|x| (0..8u8).map(move |y| (x, y))) {
                let part = Part { x, y };
                let (read, px) = covered(icon, size, part);
                let [left, top] = part.px();
                let place = Canvas { px, size, inset: Point::new(left, top), origin: Point::new(0.0, 0.0) };
                let kept = drawings.of(key, data, &mut None).expect("an icon of its own shapes").cover("", place, 1.0);
                assert!(read.iter().any(|&c| c != 0) && kept == read, "{} at {size} px, part {x}/8, {y}/8", icon.name);
            }
        }
    }
    assert_eq!(drawings.len(), 4);
}

#[test]
fn drawings_are_bound_in_number_and_in_bytes() {
    let kept = |drawings: &mut drawing::Drawings, key: u64, lines: usize| {
        let body = format!(r#"<path d="M1 1{}"/>"#, "h1".repeat(lines)).leak();
        let icon = Icon { name: "part-bound", view: 24.0, body };
        let mut once = None;
        drawings.of(IconCacheKey::Dynamic(key), dynamic::IconData::from_icon(&icon), &mut once).expect("a drawing");
        once.is_none()
    };
    let (most, most_bytes) = (drawing::Drawings::MOST, drawing::Drawings::MOST_BYTES);
    for lines in [3, 1500] {
        let mut drawings = drawing::Drawings::default();
        for key in 0..200 {
            assert!(kept(&mut drawings, key, lines), "{lines} lines");
            assert!(drawings.len() <= most && drawings.bytes() <= most_bytes, "{lines} lines");
        }
        drawings.clear();
        assert_eq!((drawings.len(), drawings.bytes()), (0, 0));
    }
    let mut drawings = drawing::Drawings::default();
    assert!(!kept(&mut drawings, 0, 15_000) && drawings.len() == 0, "one that is over the limit by itself");
}

#[test]
fn an_icon_that_needs_its_markup_again_is_not_kept() {
    let mut drawings = drawing::Drawings::default();
    for body in [
        r#"<defs><clipPath id="a"><rect width="12" height="24"/></clipPath></defs><path clip-path="url(#a)" d="M0 0H24V24H0Z"/>"#,
        r#"<circle cx="12" cy="12" r="4"><animate attributeName="r" values="4;8" dur="1s"/></circle>"#,
    ] {
        let icon = Icon { name: "part-again", view: 24.0, body };
        assert!(drawings.of(IconCacheKey::Dynamic(1), dynamic::IconData::from_icon(&icon), &mut None).is_none());
    }
    assert_eq!(drawings.len(), 0);
}
