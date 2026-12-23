use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

static USED: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
pub(crate) static MAPPED: AtomicUsize = AtomicUsize::new(0);
static LIMIT: AtomicUsize = AtomicUsize::new(usize::MAX);

pub fn restrict_worker() {
    LIMIT.store(384 << 20, Relaxed);
}
pub fn peak() -> usize {
    PEAK.load(Relaxed)
}

struct Budget;
#[global_allocator]
static ALLOCATOR: Budget = Budget;

// Every allocation uses System with its original layout. Only the isolated worker has a ceiling.
unsafe impl GlobalAlloc for Budget {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let used = USED
            .fetch_add(layout.size(), Relaxed)
            .saturating_add(layout.size());
        if used.saturating_add(MAPPED.load(Relaxed)) > LIMIT.load(Relaxed) {
            std::process::abort();
        }
        PEAK.fetch_max(used, Relaxed);
        let ptr = unsafe { System.alloc(layout) };
        if ptr.is_null() {
            USED.fetch_sub(layout.size(), Relaxed);
        }
        ptr
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        USED.fetch_sub(layout.size(), Relaxed);
    }
}
