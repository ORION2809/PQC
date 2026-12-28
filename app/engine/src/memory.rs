//! How much memory the app keeps for itself.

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
