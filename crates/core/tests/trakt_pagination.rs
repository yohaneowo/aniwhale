//! Keep this test in its own binary so other tests cannot affect the heap counter.
//! Run with cargo test -p anime-core --release --test trakt_pagination -- --nocapture

use anime_core::{
    http::{Http, Method, Request, Response},
    model::Mapping,
    secrets::{MemoryStore, SecretStore},
    trakt::{Trakt, MAX_PAGES, TOKEN_KEY},
};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::{
        atomic::{AtomicUsize, Ordering::Relaxed},
        Arc,
    },
};

struct CountingAllocator;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: All allocations and frees go directly to System with the original
// layout and pointer. The counters themselves never allocate.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            PEAK.fetch_max(LIVE.fetch_add(layout.size(), Relaxed) + layout.size(), Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

struct Pages {
    count: usize,
    gets: AtomicUsize,
    body: String,
}

impl Http for Pages {
    fn send(&self, req: &Request) -> anyhow::Result<Response> {
        assert_eq!(req.method, Method::Get);
        self.gets.fetch_add(1, Relaxed);
        Ok(Response { status: 200, headers: vec![("X-Pagination-Page-Count".into(), self.count.to_string())], body: self.body.clone() })
    }
}

fn peak_bytes(count: usize) -> usize {
    // Repeat identical matches, including history. Only the input grows.
    let row = r#"{"episode":{"season":1,"number":3},"show":{"ids":{"trakt":42}},"season":{"number":1},"rating":7}"#;
    let http = Arc::new(Pages { count, gets: AtomicUsize::new(0), body: format!("[{}]", [row; 100].join(",")) });
    let store = Arc::new(MemoryStore::default());
    let token = serde_json::json!({
        "access_token": "mock", "refresh_token": "mock",
        "created_at": chrono::Utc::now().timestamp(), "expires_in": 7776000
    });
    store.set(TOKEN_KEY, &token.to_string()).unwrap();
    let client = Trakt::new(http.clone(), store, "mock", "").unpaced();
    let mapping: Mapping = serde_json::from_str(r#"{"status":"auto","kind":"show","trakt_id":42,"season":1}"#).unwrap();

    let base = LIVE.load(Relaxed);
    PEAK.store(base, Relaxed);
    let state = client.trakt_state(&mapping).unwrap();
    let peak = PEAK.load(Relaxed) - base;
    assert_eq!(http.gets.load(Relaxed), 5 * count);
    assert_eq!(state.watched, [3].into());
    assert!(state.watchlist);
    assert_eq!(state.rating, Some(7));
    assert_eq!(state.show_rating, Some(7));
    peak
}

#[test]
fn more_pages_do_not_accumulate_json() {
    let one = peak_bytes(1);
    let many = peak_bytes(MAX_PAGES as usize);
    eprintln!("peak incremental allocation in bytes for 1 vs {MAX_PAGES} pages per endpoint: {one} vs {many}");
    assert!(many < 2 * one, "retained multiple pages of JSON");
}
