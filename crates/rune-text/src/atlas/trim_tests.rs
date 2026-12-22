use crate::atlas::{ATLAS_SIZE, Atlas};
use crate::{TextSystem, outline};

#[test]
fn page0_reclaim_min_rows_is_512_and_compacts_512_row_idle_atlas_on_rest() {
    assert_eq!(Atlas::PAGE0_RECLAIM_MIN_ROWS, 512);

    let mut ts = TextSystem::default();
    // 16 × 520 px occupies >= 512 and < 1024 rows at < 12.5% density.
    let strip = vec![7u8; 16 * 520];
    let g = ts.atlas.put(16, 520, &strip, 0, 0).expect("520-row sparse glyph on page 0");
    assert_eq!(g.page, 0);
    let used = ts.atlas.page_used_rows(0);
    assert!(
        (512..1024).contains(&used),
        "expected used_rows in 512..1024 to exercise lowered threshold, got {used}",
    );

    // Drain dirty rect and advance two frames so page 0 enters `Use::Idle`.
    let _ = ts.atlas.take_dirty_rect(0);
    assert!(ts.atlas.cpu_bytes() >= (512 * ATLAS_SIZE) as usize);
    ts.begin_frame();
    ts.begin_frame();

    assert!(ts.rest(), "rest() must compact a sparse 512-row idle page 0");
    assert_eq!(ts.atlas.page_used_rows(0), 0, "compacted page 0 must reset used rows to 0");
    assert_eq!(ts.atlas.cpu_bytes(), 0, "compacted page 0 must release its 1 MiB CPU buffer");
}

#[test]
fn page0_below_512_rows_and_dense_512_row_atlas_survive_rest() {
    // 1. Sparse idle page 0 strictly below 512 rows is preserved without eviction churn.
    let mut small = TextSystem::default();
    let strip = vec![5u8; 16 * 400];
    let g = small.atlas.put(16, 400, &strip, 0, 0).expect("400-row sparse glyph on page 0");
    assert_eq!(g.page, 0);
    assert!(small.atlas.page_used_rows(0) < Atlas::PAGE0_RECLAIM_MIN_ROWS);
    let _ = small.atlas.take_dirty_rect(0);
    let gen_before = small.atlas.page_epoch(0);
    small.begin_frame();
    small.begin_frame();
    assert!(!small.rest(), "page 0 below 512 rows must not be compacted on rest()");
    assert_eq!(small.atlas.page_epoch(0), gen_before);

    // 2. Dense 512-row idle page 0 (>= 12.5% live density) survives rest().
    let mut dense = TextSystem::default();
    let block = vec![9u8; 1024 * 520];
    let d = dense.atlas.put(1024, 520, &block, 0, 0).expect("dense 520-row block on page 0");
    assert_eq!(d.page, 0);
    assert!(dense.atlas.page_used_rows(0) >= Atlas::PAGE0_RECLAIM_MIN_ROWS);
    let _ = dense.atlas.take_dirty_rect(0);
    let dense_gen = dense.atlas.page_epoch(0);
    dense.begin_frame();
    dense.begin_frame();
    assert!(!dense.rest(), "dense 512-row idle page 0 (>= 12.5% density) must survive rest()");
    assert_eq!(dense.atlas.page_epoch(0), dense_gen);
    assert!(dense.atlas.page_used_rows(0) >= Atlas::PAGE0_RECLAIM_MIN_ROWS);
}

#[test]
fn the_cpu_painters_page_starts_over_once_most_of_its_masks_go_undrawn() {
    let page_of = |w: u32, h: u32| {
        let mut ts = TextSystem::default();
        ts.atlas.outlines.set_support(outline::Support::MasksOnly);
        ts.atlas.put(w, h, &vec![7u8; (w * h) as usize], 0, 0).expect("a mask on page 0");
        ts.begin_frame();
        ts
    };

    // Few masks stay whatever the last frame drew: a page of text shown again finds its own.
    let mut few = page_of(16, 100);
    assert!(!few.trim_unused() && !few.rest());
    assert!(few.atlas.page_used_rows(0) > 100);

    // Many of which the last frame drew an eighth or more stay too.
    let mut drawn = page_of(1024, 200);
    assert!(!drawn.trim_unused() && !drawn.rest());

    // Many it hardly drew go, during an animation as at rest, and with them their rows.
    for rest in [false, true] {
        let mut stale = page_of(16, 200);
        let resets = stale.atlas.resets;
        assert!(if rest { stale.rest() } else { stale.trim_unused() });
        assert_eq!((stale.atlas.page_used_rows(0), stale.atlas.cpu_bytes()), (0, 0));
        assert!(stale.atlas.resets > resets, "whoever kept a slot of the page learns it is gone");
        assert!(!stale.trim_unused(), "once");
    }

    // A page a texture follows keeps its own rule.
    let mut textured = TextSystem::default();
    textured.atlas.put(16, 200, &[7u8; 16 * 200], 0, 0).expect("a mask on page 0");
    textured.begin_frame();
    assert!(!textured.trim_unused());
}
