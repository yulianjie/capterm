//! Optional heap statistics for memory investigations (Cargo feature `memstat`).
//!
//! Build with `cargo build --release --features memstat` and start CapTerm with
//! `CAPTERM_MEMSTAT=<file>`. Once per second the file is overwritten with the live Rust heap size
//! and a breakdown by power-of-two allocation size class, which separates Rust-owned memory from
//! native (DirectX, DirectWrite, driver) memory in the process working set.

use std::alloc::{GlobalAlloc, Layout, System};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

const CLASSES: usize = 48;

pub struct CountingAllocator;

static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
static LIVE_COUNT: AtomicUsize = AtomicUsize::new(0);
static PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);
static CLASS_BYTES: [AtomicUsize; CLASSES] = [const { AtomicUsize::new(0) }; CLASSES];
static CLASS_COUNT: [AtomicUsize; CLASSES] = [const { AtomicUsize::new(0) }; CLASSES];

fn class(size: usize) -> usize {
    ((usize::BITS - size.max(1).leading_zeros()) as usize).min(CLASSES - 1)
}

fn record_alloc(size: usize) {
    let live = LIVE_BYTES.fetch_add(size, Relaxed).wrapping_add(size);
    LIVE_COUNT.fetch_add(1, Relaxed);
    PEAK_BYTES.fetch_max(live, Relaxed);
    let class = class(size);
    CLASS_BYTES[class].fetch_add(size, Relaxed);
    CLASS_COUNT[class].fetch_add(1, Relaxed);
}

fn record_free(size: usize) {
    LIVE_BYTES.fetch_sub(size, Relaxed);
    LIVE_COUNT.fetch_sub(1, Relaxed);
    let class = class(size);
    CLASS_BYTES[class].fetch_sub(size, Relaxed);
    CLASS_COUNT[class].fetch_sub(1, Relaxed);
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            record_alloc(layout.size());
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            record_alloc(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        record_free(layout.size());
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new = unsafe { System.realloc(ptr, layout, new_size) };
        if !new.is_null() {
            record_free(layout.size());
            record_alloc(new_size);
        }
        new
    }
}

fn mb(bytes: usize) -> f64 {
    bytes as f64 / 1_048_576.0
}

fn snapshot() -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "rust_live_mb={:.2} live_allocs={} peak_mb={:.2}",
        mb(LIVE_BYTES.load(Relaxed)),
        LIVE_COUNT.load(Relaxed),
        mb(PEAK_BYTES.load(Relaxed)),
    );
    for class in 0..CLASSES {
        let bytes = CLASS_BYTES[class].load(Relaxed);
        if bytes >= 128 * 1024 && bytes < usize::MAX / 2 {
            let _ = writeln!(
                out,
                "  size {:>10} ..{:>10} B: {:>8.2} MB in {:>8} allocs",
                (1usize << class) >> 1,
                (1usize << class) - 1,
                mb(bytes),
                CLASS_COUNT[class].load(Relaxed),
            );
        }
    }
    out
}

/// Starts the once-per-second reporter when `CAPTERM_MEMSTAT` names an output file.
pub fn start_reporter() {
    let Some(path) = std::env::var_os("CAPTERM_MEMSTAT") else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("capterm-memstat".into())
        .spawn(move || {
            loop {
                let _ = std::fs::write(&path, snapshot());
                std::thread::sleep(Duration::from_secs(1));
            }
        });
}
