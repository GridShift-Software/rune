use super::*;

#[test]
fn dead_range_keeps_the_margin_and_page_alignment() {
    let low = 0x10_0000;
    let here = low + 0x8_0123;
    let (start, len) = dead_range(low, here).expect("half a megabyte below the frame");
    assert_eq!(start, low);
    assert_eq!(start + len, (here - MARGIN) & !(PAGE - 1));
    assert!(start + len + MARGIN <= here);
}

#[test]
fn dead_range_skips_small_spans() {
    let low = 0x10_0000;
    assert_eq!(dead_range(low, low + MARGIN + MIN_RELEASE - PAGE), None);
    assert_eq!(dead_range(low, low + MARGIN), None);
    assert_eq!(dead_range(low, low), None);
    assert_eq!(dead_range(low, 0), None);
}

#[test]
fn releasing_the_current_stack_keeps_it_usable() {
    #[inline(never)]
    fn deep(level: u32) -> u64 {
        let mut block = [0u8; 16 * 1024];
        block[0] = level as u8;
        let block = std::hint::black_box(&mut block);
        if level == 0 { u64::from(block[0]) } else { deep(level - 1) + u64::from(block[0]) }
    }
    let expected = deep(16);
    release();
    assert_eq!(deep(16), expected);
}
