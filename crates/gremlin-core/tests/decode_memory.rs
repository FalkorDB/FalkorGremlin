//! Requests are decoded before authentication, so memory must follow the bytes received and not the
//! lengths they declare. This is a separate test binary because it replaces the global allocator.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let current = CURRENT.fetch_add(layout.size(), SeqCst) + layout.size();
        PEAK.fetch_max(current, SeqCst);
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        CURRENT.fetch_sub(layout.size(), SeqCst);
        System.dealloc(pointer, layout);
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const DECLARED: [u8; 4] = 16_384_i32.to_be_bytes();

fn string(value: &str) -> Vec<u8> {
    let mut bytes = (value.len() as i32).to_be_bytes().to_vec();
    bytes.extend_from_slice(value.as_bytes());
    bytes
}

fn request(argument: &[u8]) -> Vec<u8> {
    let mime = b"application/vnd.graphbinary-v1.0";
    let mut bytes = vec![mime.len() as u8];
    bytes.extend_from_slice(mime);
    bytes.push(0x81);
    bytes.extend_from_slice(&[7; 16]);
    bytes.extend(string("bytecode"));
    bytes.extend(string("traversal"));
    bytes.extend_from_slice(&1_i32.to_be_bytes());
    bytes.extend_from_slice(&[0x03, 0]);
    bytes.extend(string("gremlin"));
    bytes.extend_from_slice(argument);
    bytes
}

#[test]
fn declared_lengths_do_not_allocate() {
    let list = [&[0x09, 0][..], &DECLARED].concat();
    let predicate = [&[0x1e, 0][..], &string("within"), &DECLARED].concat();
    // Bytecode declares many steps, and its first step declares many arguments.
    let bytecode = [&[0x15, 0][..], &DECLARED, &string("V"), &DECLARED].concat();
    for (name, unit) in [("list", list), ("P", predicate), ("bytecode", bytecode)] {
        let message = request(&unit.repeat(40));
        let before = CURRENT.load(SeqCst);
        PEAK.store(before, SeqCst);
        let error = gremlin_core::decode_request(&message).unwrap_err();
        let used = PEAK.load(SeqCst) - before;
        assert!(error.contains("Truncated"), "{name}: {error}");
        assert!(
            used < 64 * 1024,
            "{name}: {used} bytes for {}",
            message.len()
        );
    }
}
