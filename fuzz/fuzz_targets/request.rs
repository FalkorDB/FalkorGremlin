//! Decodes and compiles one client request, as the server does. Decoding also happens before
//! authentication, so it must not crash, hang, or use much memory for any input.
#![no_main]

use gremlin_core::{compile, decode_request, request_id, Request, Value};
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
        if grew_too_long(&request, &harmless) {
            return;
        }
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

/// The longest label that a pattern can contain. Longer ones are parameters.
const MAX_LABEL: usize = 512;

/// The steps whose string arguments are labels, or start with one.
const LABEL_STEPS: [&str; 8] = [
    "hasLabel", "has", "out", "in", "both", "outE", "inE", "bothE",
];

/// Calls `check` with every argument that can be a label.
fn labels(value: &Value, check: &mut impl FnMut(&str)) {
    match value {
        Value::Bytecode { steps, sources } => {
            for step in steps.iter().chain(sources) {
                for argument in &step.args {
                    match argument {
                        Value::String(text) if LABEL_STEPS.contains(&step.operator.as_str()) => {
                            check(text);
                        }
                        argument => labels(argument, check),
                    }
                }
            }
        }
        Value::List(values) | Value::Predicate { args: values, .. } => {
            values.iter().for_each(|value| labels(value, check));
        }
        Value::Map(entries) => entries.values().for_each(|value| labels(value, check)),
        Value::Entries(entries) => {
            for (key, value) in entries {
                labels(key, check);
                labels(value, check);
            }
        }
        _ => {}
    }
}

/// Replacing a quote makes the text longer, and the length decides how a label is written.
fn grew_too_long(before: &Request, after: &Request) -> bool {
    let count = |request: &Request| {
        let mut long = 0;
        for value in request.args.values() {
            labels(value, &mut |label| {
                long += usize::from(label.len() > MAX_LABEL);
            });
        }
        long
    };
    count(before) != count(after)
}

/// Replaces quotes in a label. One with a backtick is a parameter, and so is one with a control
/// character, which keeps the query the same.
fn replace_label_quotes(label: &mut String) {
    let backtick = label.contains('`');
    *label = without("`\"\\'", label);
    if backtick {
        label.push('\u{1}');
    }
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
        Value::Bytecode { steps, sources } => steps.iter_mut().chain(sources).for_each(|step| {
            // has(label, key, value) and has(T.label, label) start with, or end with, a label.
            let label = match (step.operator.as_str(), step.args.as_slice()) {
                ("has", [_, _, _]) => 0..1,
                ("has", [Value::Token(_), _]) => 1..2,
                ("has", _) => 0..0,
                (operator, args) if LABEL_STEPS.contains(&operator) => 0..args.len(),
                _ => 0..0,
            };
            for (index, argument) in step.args.iter_mut().enumerate() {
                match argument {
                    Value::String(text) if label.contains(&index) => replace_label_quotes(text),
                    argument => replace_quotes(argument),
                }
            }
        }),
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
