// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 AJ Banck

//! What a call allocates on its own thread, as a measure of the work it does: every lock the bit loop
//! reads bits behind allocates the bytes it reads, and a block of raw signal put together again
//! allocates its runs. Counted per thread, so tests running side by side do not see each other's.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

struct Counting;

thread_local! {
    /// Allocations and the bytes they asked for, on this thread.
    static COUNTED: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
}

fn count(bytes: usize) {
    // A thread being torn down has no counter left; what it frees then is no test's.
    let _ = COUNTED.try_with(|c| {
        let (n, b) = c.get();
        c.set((n + 1, b + bytes));
    });
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count(new_size);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// What `f` returns, and how many allocations it made on this thread and how many bytes they asked
/// for.
pub fn allocations<T>(f: impl FnOnce() -> T) -> (T, usize, usize) {
    let (n, b) = COUNTED.with(Cell::get);
    let got = f();
    let (n2, b2) = COUNTED.with(Cell::get);
    (got, n2 - n, b2 - b)
}
