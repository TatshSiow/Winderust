// Disposable allocation build only. Count process-wide Rust layout requests.
// A resize counts its new size once, regardless of allocator block reuse.
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};

struct Counter;
#[global_allocator]
static HEAP: Counter = Counter;
static ALLOCS: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn record(size: usize, old: usize) {
    ALLOCS.fetch_add(1, Relaxed);
    BYTES.fetch_add(size, Relaxed);
    let delta = size.wrapping_sub(old);
    let live = LIVE.fetch_add(delta, Relaxed).wrapping_add(delta);
    PEAK.fetch_max(live, Relaxed);
}

// SAFETY: Forward the exact allocation and layout to System. Accounting uses only atomics.
unsafe impl GlobalAlloc for Counter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: The caller supplies a valid nonzero layout.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            record(layout.size(), 0);
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: Same contract as System's zeroed allocation.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            record(layout.size(), 0);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Relaxed);
        // SAFETY: The block came from System and the original layout is unchanged.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: Preserve the caller's original block, layout and valid replacement size.
        let p = unsafe { System.realloc(ptr, layout, size) };
        if !p.is_null() {
            record(size, layout.size());
        }
        p
    }
}

fn before() {
    PEAK.store(LIVE.load(Relaxed), Relaxed);
    ALLOCS.store(0, Relaxed);
    BYTES.store(0, Relaxed);
}

fn after() -> (usize, usize, usize) {
    (
        ALLOCS.load(Relaxed),
        BYTES.load(Relaxed),
        PEAK.load(Relaxed),
    )
}
