use rune_win32::Win32::Foundation::HWND;

use super::hands_back;

#[test]
fn modal_menu_guard_prevents_reentrant_menu_loops() {
    let outer = super::enter_menu_loop();
    assert!(outer.is_some());
    assert!(super::enter_menu_loop().is_none(), "nested modal menu loop must be refused");
    drop(outer);
    assert!(super::enter_menu_loop().is_some(), "next modal menu loop succeeds once the previous ends");
}

/// An overlay's menu gives the foreground back to the window that had it, whatever the overlay's
/// `KeyPolicy`: the decision reads only whether the owner is an overlay, not its styles.
#[test]
fn an_overlay_menu_hands_the_foreground_back() {
    let (owner, other, third): (HWND, HWND, HWND) = (std::ptr::without_provenance_mut(1), std::ptr::without_provenance_mut(2), std::ptr::without_provenance_mut(3));
    assert!(hands_back(true, other, owner, owner), "took it for the menu");
    assert!(!hands_back(false, other, owner, owner), "an ordinary window keeps what it took");
    assert!(!hands_back(true, owner, owner, owner), "had it before the menu (an OnDemand overlay the user clicked)");
    assert!(!hands_back(true, std::ptr::null_mut(), owner, owner), "nothing to give it back to");
    assert!(!hands_back(true, other, owner, third), "the foreground moved on meanwhile");
}
