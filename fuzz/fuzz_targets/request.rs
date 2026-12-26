//! Decodes and compiles one client request, as the server does. Decoding also happens before
//! authentication, so it must not crash, hang, or use much memory for any input.
#![no_main]

use gremlin_core::{compile, decode_request, request_id, Value};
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
    let check_memory = |step: &str, limit: usize| {
        let used = PEAK.load(Relaxed) - before;
        assert!(
            used <= limit,
            "{step} {} bytes used {used} bytes",
            bytes.len()
        );
    };
    let decoded = decode_request(bytes);
    // A decoded value takes far more room than its bytes, but in proportion to them.
    check_memory("decoding", 64 * 1024 + 256 * bytes.len());
    let Ok(request) = decoded else {
        return;
    };
    assert_eq!(id, Some(request.id), "a decoded request must have an ID");
    let compiled = compile(&request);
    check_memory("compiling", 256 * 1024 + 1024 * bytes.len());
    if let Ok(query) = compiled {
        let mut harmless = request.clone();
        harmless.args.values_mut().for_each(replace_quotes);
        let expected = compile(&harmless).expect("quotes must not decide whether a request works");
        assert_eq!(
            structure(&query.text),
            structure(&expected.text),
            "quotes in client text changed the query: {}",
            query.text
        );
    }
});

/// Replaces some quote characters. U+E000 marks each replacement and is itself replaced, so that
/// different strings stay different.
fn without(quotes: &str, text: &str) -> String {
    let mut replaced = String::with_capacity(text.len());
    for character in text.chars() {
        match quotes.find(character) {
            Some(index) => replaced.extend(['\u{e000}', char::from(b'1' + index as u8)]),
            None if character == '\u{e000}' => replaced.push_str("\u{e000}0"),
            None => replaced.push(character),
        }
    }
    replaced
}

/// Replaces the characters that could end a quoted name or string.
fn replace_quotes(value: &mut Value) {
    match value {
        Value::String(text) => {
            *text = without("`\"\\'", text);
        }
        Value::List(values) | Value::Predicate { args: values, .. } => {
            values.iter_mut().for_each(replace_quotes);
        }
        // Keys are sorted, so replacing other quotes in them could reorder the query. A key with a
        // backtick is never accepted.
        Value::Map(entries) => {
            *entries = std::mem::take(entries)
                .into_iter()
                .map(|(key, mut value)| {
                    replace_quotes(&mut value);
                    (without("`", &key), value)
                })
                .collect();
        }
        Value::Entries(entries) => {
            for (key, value) in entries {
                if let Value::String(key) = key {
                    *key = without("`", key);
                }
                replace_quotes(value);
            }
        }
        Value::Bytecode { steps, sources } => steps
            .iter_mut()
            .chain(sources)
            .flat_map(|step| &mut step.args)
            .for_each(replace_quotes),
        _ => {}
    }
}

/// Returns the query with the contents of its quotes removed.
fn structure(query: &str) -> String {
    let mut structure = String::new();
    let mut characters = query.chars();
    while let Some(character) = characters.next() {
        structure.push(character);
        if !matches!(character, '"' | '\'' | '`') {
            assert!(
                character.is_ascii_alphanumeric() || " $_.,:=<>+-*/%|()[]{}".contains(character),
                "unexpected {character:?} outside quotes in {query}"
            );
            continue;
        }
        loop {
            match characters.next() {
                Some('\\') if character == '"' => {
                    characters.next();
                }
                Some(next) if next == character => break,
                Some(_) => {}
                None => panic!("unterminated {character} in {query}"),
            }
        }
    }
    assert!(
        !structure.contains("//") && !structure.contains("/*"),
        "a comment in {query}"
    );
    structure
}
