//! Memory used by a request.
//!
//! With the `global-allocator` feature (or [`crate::CountingAllocator`]
//! wrapping your own allocator) every allocation is counted per thread, and a
//! request is charged what it allocates while it is being polled — accurate
//! even with many requests in flight. Otherwise the growth of the process's
//! resident memory over the request is used, which is best-effort.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

static COUNTING: AtomicBool = AtomicBool::new(false);

thread_local! {
    static ALLOCATED: Cell<u64> = const { Cell::new(0) };
}

pub(crate) fn counting() -> bool {
    COUNTING.load(Ordering::Relaxed)
}

/// Bytes allocated so far on this thread (0 without a counting allocator).
pub(crate) fn thread_allocated() -> u64 {
    ALLOCATED.try_with(Cell::get).unwrap_or(0)
}

/// A global allocator that counts allocations for MetrixWire's `memory_spike`
/// detection, delegating to `A`. Use it to wrap a custom allocator:
///
/// ```ignore
/// #[global_allocator]
/// static ALLOC: metrixwire::CountingAllocator<mimalloc::MiMalloc> =
///     metrixwire::CountingAllocator::new(mimalloc::MiMalloc);
/// ```
///
/// Without a custom allocator, enable the `global-allocator` feature instead.
pub struct CountingAllocator<A = System> {
    inner: A,
}

impl<A> CountingAllocator<A> {
    pub const fn new(inner: A) -> Self {
        CountingAllocator { inner }
    }
}

#[inline]
fn count(size: usize) {
    let _ = ALLOCATED.try_with(|c| c.set(c.get().wrapping_add(size as u64)));
    if !COUNTING.load(Ordering::Relaxed) {
        COUNTING.store(true, Ordering::Relaxed);
    }
}

unsafe impl<A: GlobalAlloc> GlobalAlloc for CountingAllocator<A> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        self.inner.alloc(layout)
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count(layout.size());
        self.inner.alloc_zeroed(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        self.inner.dealloc(ptr, layout)
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size > layout.size() {
            count(new_size - layout.size());
        }
        self.inner.realloc(ptr, layout, new_size)
    }
}

#[cfg(feature = "global-allocator")]
#[global_allocator]
static GLOBAL: CountingAllocator<System> = CountingAllocator::new(System);

/// Resident set size of the process, in bytes (0 if unknown).
pub(crate) fn rss_bytes() -> u64 {
    if counting() {
        return 0;
    }
    rss()
}

#[cfg(target_os = "linux")]
fn rss() -> u64 {
    let statm = std::fs::read_to_string("/proc/self/statm").unwrap_or_default();
    let pages: u64 = statm
        .split_whitespace()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    pages * unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64
}

#[cfg(target_vendor = "apple")]
fn rss() -> u64 {
    unsafe {
        let mut info: libc::rusage_info_v0 = std::mem::zeroed();
        let ptr = &mut info as *mut libc::rusage_info_v0 as *mut libc::rusage_info_t;
        if libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V0, ptr) == 0 {
            info.ri_resident_size
        } else {
            0
        }
    }
}

#[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
fn rss() -> u64 {
    0
}
