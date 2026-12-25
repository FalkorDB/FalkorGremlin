//! Decodes and compiles one client request, as the server does. Decoding also happens before
//! authentication, so it must not crash, hang, or use much memory for any input.
#![no_main]

use gremlin_core::{compile, decode_request, request_id, Value};
use libfuzzer_sys::fuzz_target;
use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::HashSet;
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
        let mut strings = HashSet::from(["vertex"]);
        request
            .args
            .values()
            .for_each(|value| collect_strings(value, &mut strings));
        check_quoting(&query.text, &strings);
    }
});

/// Collects the strings that a query may quote.
fn collect_strings<'a>(value: &'a Value, strings: &mut HashSet<&'a str>) {
    match value {
        Value::String(value) => {
            strings.insert(value);
        }
        Value::List(values) | Value::Predicate { args: values, .. } => {
            values.iter().for_each(|v| collect_strings(v, strings));
        }
        Value::Map(entries) => {
            for (key, value) in entries {
                strings.insert(key);
                collect_strings(value, strings);
            }
        }
        Value::Entries(entries) => {
            for (key, value) in entries {
                collect_strings(key, strings);
                collect_strings(value, strings);
            }
        }
        Value::Bytecode { steps, .. } => steps
            .iter()
            .flat_map(|step| &step.args)
            .for_each(|v| collect_strings(v, strings)),
        _ => {}
    }
}

/// Requires every quoted name and string to be exactly one that the client sent. Client text that
/// ends its quotes early is split into pieces, which do not match. The pieces could match other
/// strings, so a string with a backtick must also never be quoted as a name.
fn check_quoting(query: &str, strings: &HashSet<&str>) {
    let mut unparameterized = String::new();
    let mut characters = query.chars();
    while let Some(quote) = characters.next() {
        if !matches!(quote, '"' | '\'' | '`') {
            assert!(
                quote.is_ascii_alphanumeric() || " $_.,:=<>+-*|()[]{}".contains(quote),
                "unexpected {quote:?} outside quotes in {query}"
            );
            unparameterized.push(quote);
            continue;
        }
        let mut text = String::new();
        loop {
            match characters.next() {
                Some('\\') if quote == '"' => text.push(unescape(&mut characters)),
                Some(next) if next == quote => break,
                Some(next) => text.push(next),
                None => panic!("unterminated {quote} in {query}"),
            }
        }
        if quote != '"' {
            unparameterized.push_str(&format!("{quote}{text}{quote}"));
        }
        if quote == '\'' {
            // Only the compiler writes these, for type names and empty strings.
            assert!(
                text.chars().all(|c| c.is_ascii_alphabetic()),
                "unexpected '{text}' in {query}"
            );
        } else {
            assert!(
                strings.contains(text.as_str()),
                "{quote}{text}{quote} was not sent by the client, in {query}"
            );
        }
    }
    for text in strings.iter().filter(|text| text.contains('`')) {
        assert!(
            !unparameterized.contains(&format!("`{text}`")),
            "{text:?} is quoted as a name in {query}"
        );
    }
}

fn unescape(characters: &mut std::str::Chars) -> char {
    match characters.next().expect("an escape needs a character") {
        'n' => '\n',
        'r' => '\r',
        't' => '\t',
        'b' => '\u{08}',
        'f' => '\u{0c}',
        'u' => {
            let code: String = characters.take(4).collect();
            let code = u32::from_str_radix(&code, 16).expect("an escape needs four hex digits");
            char::from_u32(code).expect("an escape must be a character")
        }
        character @ ('\\' | '"') => character,
        character => panic!("unknown escape {character:?}"),
    }
}
