//! Gives the loop thread's dead stack pages back once a CPU overlay rests.
//!
//! Start-up and an overlay's first frame run deep call chains, down through the event loop, the
//! commit and the shaper, and every page they touch stays in the working set after they return:
//! some 100 KiB for a small overlay app. When the overlay has come to rest, every committed page
//! more than [`MARGIN`] below the current frame holds finished frames only, so its contents are
//! discarded. The pages stay committed and come back empty when a later call gets that deep.

#![allow(unsafe_code)]

use rune_win32::Win32::System::Memory::{
    DiscardVirtualMemory, MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery,
};

const PAGE: usize = 4096;
/// Room left untouched below the current frame, for the release itself and anything the system
/// pushes below the stack pointer.
const MARGIN: usize = 16 * 1024;
/// Less than this is not worth the system calls.
const MIN_RELEASE: usize = 32 * 1024;

/// The page range to discard for a stack whose lowest committed page is `low` and whose current
/// frame sits at `here`, or `None` when too little lies below the margin.
fn dead_range(low: usize, here: usize) -> Option<(usize, usize)> {
    let top = here.checked_sub(MARGIN)? & !(PAGE - 1);
    let low = low.checked_next_multiple_of(PAGE)?;
    (top > low && top - low >= MIN_RELEASE).then_some((low, top - low))
}

/// Discards the calling thread's stack pages below the current frame.
#[inline(never)]
pub(crate) fn release() {
    let marker = 0u8;
    let here = std::hint::black_box(&raw const marker) as usize;
    let Some(low) = lowest_committed(here) else { return };
    let Some((start, len)) = dead_range(low, here) else { return };
    // SAFETY: `[start, start + len)` is committed read-write memory of this thread's own stack,
    // at least `MARGIN` below the live frame, so no live frame or local lies in it. Discarding
    // leaves the pages committed and accessible; only their contents become undefined.
    unsafe { DiscardVirtualMemory(start as *mut core::ffi::c_void, len) };
}

/// The lowest committed read-write page of the stack that holds `inside`: the stack's reservation
/// runs from its uncommitted tail, through the guard page, to the committed pages.
fn lowest_committed(inside: usize) -> Option<usize> {
    let stack = query(inside)?.AllocationBase as usize;
    let mut at = stack;
    while at < inside {
        let info = query(at)?;
        if info.AllocationBase as usize != stack {
            return None;
        }
        if info.State == MEM_COMMIT && info.Protect == PAGE_READWRITE {
            return Some(info.BaseAddress as usize);
        }
        at = (info.BaseAddress as usize).checked_add(info.RegionSize)?;
    }
    None
}

fn query(address: usize) -> Option<MEMORY_BASIC_INFORMATION> {
    let mut info = MEMORY_BASIC_INFORMATION::default();
    // SAFETY: `VirtualQuery` only reads the address space layout and writes `info`.
    let written = unsafe {
        VirtualQuery(address as *const core::ffi::c_void, &raw mut info, size_of::<MEMORY_BASIC_INFORMATION>())
    };
    (written != 0).then_some(info)
}

#[cfg(test)]
#[path = "dead_stack_tests.rs"]
mod tests;
