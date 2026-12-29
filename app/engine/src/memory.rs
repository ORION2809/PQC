//! How much memory the app keeps for itself, and that nothing readable stays in what it gives back.

use std::alloc::{GlobalAlloc, Layout, System};

/// Keys, passwords and messages pass through many hands, and each leaves copies behind in memory that
/// nobody uses any more. They could still be read there long after the app is locked. So all memory is
/// emptied when it's given back.
#[global_allocator]
static MEMORY: Emptied<System> = Emptied(System);

struct Emptied<A>(A);

/// Linux moves pieces from this size on without a copy, see `give_back`. They are parts of files, and
/// making them grow by copying would take twice the memory. Elsewhere that's what happens anyway.
/// Smaller ones than this can come from the heap, when it has a hole of that size. They'd be copied
/// and left as they are.
const LARGE: usize = if cfg!(all(target_os = "linux", target_env = "gnu")) {
    4 * 1024 * 1024
} else {
    usize::MAX
};

/// # Safety
/// The memory has to be the caller's, for writing.
unsafe fn empty(start: *mut u8, size: usize) {
    // SAFETY: as above.
    unsafe { start.write_bytes(0, size) };
    // Nobody reads it again, so without this the compiler would leave the writing out.
    std::hint::black_box(start);
}

// SAFETY: everything comes from the allocator below, with the layout that the caller gave.
unsafe impl<A: GlobalAlloc> GlobalAlloc for Emptied<A> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller keeps to the same rules.
        unsafe { self.0.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller keeps to the same rules.
        unsafe { self.0.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, start: *mut u8, layout: Layout) {
        // SAFETY: until the second line the memory is still the caller's, and they give it away.
        unsafe {
            empty(start, layout.size());
            self.0.dealloc(start, layout);
        }
    }

    unsafe fn realloc(&self, start: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let kept = layout.size().min(size);
        // SAFETY: the caller promises that `size` isn't zero and fits the alignment. What's cut off
        // is theirs until the memory is given back.
        unsafe {
            // For an alignment that is out of the ordinary, `System` copies by itself.
            if kept >= LARGE && layout.align() <= 16 {
                empty(start.add(kept), layout.size() - kept);
                return self.0.realloc(start, layout, size);
            }
            let new = self
                .0
                .alloc(Layout::from_size_align_unchecked(size, layout.align()));
            if !new.is_null() {
                new.copy_from_nonoverlapping(start, kept);
                self.dealloc(start, layout);
            }
            new
        }
    }
}

/// On Linux freed memory stays with the app, in up to eight pools for each processor core, and each
/// big file makes the pools take bigger pieces. Three files of 15 MB left it with 768 MB in use. With
/// two pools, and pieces above 256 KB going back at once, it's 82 MB. The other systems do this well
/// by themselves.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(crate) fn give_back() {
    use std::ffi::c_int;

    unsafe extern "C" {
        fn mallopt(option: c_int, value: c_int) -> c_int;
    }
    const M_TRIM_THRESHOLD: c_int = -1;
    const M_MMAP_THRESHOLD: c_int = -3;
    const M_ARENA_MAX: c_int = -8;
    // SAFETY: it takes two numbers, changes only settings of the allocator, and may be called at
    // any time.
    unsafe {
        mallopt(M_ARENA_MAX, 2);
        mallopt(M_MMAP_THRESHOLD, 256 * 1024);
        mallopt(M_TRIM_THRESHOLD, 256 * 1024);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub(crate) fn give_back() {}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gives nothing back, and looks at what comes.
    struct Looks;

    // SAFETY: it passes everything on, and keeps what it should give back.
    unsafe impl GlobalAlloc for Looks {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            // SAFETY: the same.
            unsafe { System.alloc(layout) }
        }
        unsafe fn dealloc(&self, start: *mut u8, layout: Layout) {
            // SAFETY: the caller gives the whole piece.
            let left = unsafe { std::slice::from_raw_parts(start, layout.size()) };
            assert!(left.iter().all(|byte| *byte == 0));
        }
        unsafe fn realloc(&self, start: *mut u8, layout: Layout, size: usize) -> *mut u8 {
            // Large pieces move without a copy.
            assert!(layout.size().min(size) >= LARGE);
            // SAFETY: the caller keeps to the rules, and nobody sees the old place again.
            unsafe {
                let new = self.alloc(Layout::from_size_align_unchecked(size, layout.align()));
                new.copy_from_nonoverlapping(start, layout.size().min(size));
                new
            }
        }
    }

    #[test]
    fn nothing_stays_in_memory_that_is_given_back() {
        let memory = Emptied(Looks);
        let layout = |size| Layout::from_size_align(size, 8).unwrap();
        let large = 4 * 1024 * 1024;
        let some = 300 * 1024;
        for (size, new) in [
            (32, 64),
            (32, 16),
            (some, 2 * some),
            (large, 2 * large),
            (large, 100),
        ] {
            // SAFETY: the sizes and the alignment are those that the memory was asked for with.
            unsafe {
                let start = memory.alloc(layout(size));
                start.write_bytes(7, size);
                let moved = memory.realloc(start, layout(size), new);
                let kept = std::slice::from_raw_parts(moved, size.min(new));
                assert!(kept.iter().all(|byte| *byte == 7));
                moved.write_bytes(9, new);
                memory.dealloc(moved, layout(new));
            }
        }
    }
}
