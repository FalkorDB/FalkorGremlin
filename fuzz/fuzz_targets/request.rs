//! Decodes and compiles one client request, as the server does. Decoding also happens before
//! authentication, so it must not crash, hang, or use much memory for any input.
#![no_main]

use gremlin_core::{compile, decode_request, request_id};
use libfuzzer_sys::fuzz_target;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// Counts memory in use, because libFuzzer limits only single allocations and the whole process.
struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let current = CURRENT.fetch_add(layout.size(), Relaxed) + layout.size();
        PEAK.fetch_max(current, Relaxed);
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        CURRENT.fetch_sub(layout.size(), Relaxed);
        System.dealloc(pointer, layout);
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fuzz_target!(|bytes: &[u8]| {
    let id = request_id(bytes);
    let before = CURRENT.load(Relaxed);
    PEAK.store(before, Relaxed);
    let decoded = decode_request(bytes);
    // A decoded value takes far more room than its bytes, but in proportion to them.
    let used = PEAK.load(Relaxed) - before;
    assert!(
        used <= 64 * 1024 + 256 * bytes.len(),
        "decoding {} bytes used {used} bytes",
        bytes.len()
    );
    let Ok(request) = decoded else {
        return;
    };
    assert_eq!(id, Some(request.id), "a decoded request must have an ID");
    if let Ok(query) = compile(&request) {
        check_quoting(&query.text);
    }
});

/// Client text may appear only inside quotes, so everything outside them must look like the Cypher
/// that the compiler writes itself.
fn check_quoting(query: &str) {
    let mut characters = query.chars();
    while let Some(character) = characters.next() {
        match character {
            '"' | '\'' | '`' => loop {
                match characters.next() {
                    Some('\\') if character != '`' => {
                        characters.next();
                    }
                    Some(next) if next == character => break,
                    Some(_) => {}
                    None => panic!("unterminated {character} in {query}"),
                }
            },
            _ => assert!(
                character.is_ascii_alphanumeric() || " $_.,:=<>+-*|()[]{}".contains(character),
                "unexpected {character:?} outside quotes in {query}"
            ),
        }
    }
}
