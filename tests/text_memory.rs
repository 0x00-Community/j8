//! Text a builtin would make past the string length limit is refused before it is made: the bytes built outside the heap on the way stay small. Alone in its
//! test binary, as it counts every allocation the process makes, and one case at a time. A case that builds what it should refuse cannot take the machine
//! down: the process aborts once the bytes allocated pass [`CEILING`].

use std::alloc::{GlobalAlloc, Layout, System};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};

use j8builtins::Builtins;
use j8executor::{EventLoop, EventLoopSet, Executor};
use j8framework::{ScriptKind, Source};
use j8platform::DefaultPlatform;

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

/// More than any case needs (its input, at most 512 MiB, and the heap around it): past it a builtin is building what it should have refused.
const CEILING: usize = 2 << 30;

/// Count `bytes` more as live, and abort the process past [`CEILING`] (no allocation, no unwinding: it runs inside the allocator).
fn grow(bytes: usize) {
    let live = LIVE.fetch_add(bytes, Ordering::Relaxed) + bytes;
    PEAK.fetch_max(live, Ordering::Relaxed);
    if live > CEILING {
        std::process::abort();
    }
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            grow(layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        unsafe { System.dealloc(p, layout) };
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, p: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let q = unsafe { System.realloc(p, layout, size) };
        if !q.is_null() {
            LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
            grow(size);
        }
        q
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

const MIB: usize = 1 << 20;
const TOO_LONG: &str = "RangeError: Invalid string length";

fn eval(js: &EventLoop<'_>, text: &str) -> String {
    let wrapped = format!("globalThis.result = (() => {{ try {{ return String((() => {{ {text} }})()) }} catch (e) {{ return e.name + ': ' + e.message }} }})()");
    if let Err(e) = js.eval(&Source { text: &wrapped, file: "main.js" }, ScriptKind::Classic) {
        panic!("{text}: {e:?}")
    }
    let v = js.eval(&Source { text: "var r = globalThis.result; globalThis.result = undefined; r", file: "check.js" }, ScriptKind::Classic).expect("the result is there");
    js.enter(|a| {
        let v = a.local(&v);
        String::from(&**a.to_string(v).expect("the result is a string"))
    })
}

/// What `make` gives for the input `setup` left in `globalThis.s`, and the most bytes allocated outside the heap on the way.
fn measured(js: &EventLoop<'_>, setup: &str, make: &str) -> (String, usize) {
    assert_eq!(eval(js, &format!("globalThis.s = {setup}; return 'ready'")), "ready", "{setup}");
    let base = LIVE.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let result = eval(js, make);
    let grown = PEAK.load(Ordering::Relaxed).saturating_sub(base);
    assert_eq!(eval(js, "globalThis.s = undefined; return 'gone'"), "gone");
    (result, grown)
}

fn with_loop<R>(limit: usize, f: impl FnOnce(&EventLoop<'_>) -> R) -> R {
    let platform = DefaultPlatform::default();
    EventLoopSet::scope(&platform, NonZeroUsize::MIN, |set| {
        let js = set.spawn(Executor::default(), &Builtins);
        js.set_heap_limit(NonZeroUsize::new(limit), None);
        f(&js)
    })
}

/// `make` on the input `setup` makes under a heap limit of `limit` throws for a string past the length limit, with little built outside the heap.
fn refused(limit: usize, setup: &str, make: &str) {
    with_loop(limit, |js| {
        let (result, grown) = measured(js, setup, make);
        assert_eq!(result, TOO_LONG, "{make} on {setup}");
        assert!(grown < 64 * MIB, "{make} on {setup}: {} MiB built outside the heap before it was refused", grown / MIB);
    });
}

fn json_of_many_short_strings_past_the_limit_is_refused() {
    refused(256 * MIB, "new Array(1e6).fill('x'.repeat(1024))", "return JSON.stringify(s)");
}

fn json_of_three_long_strings_past_the_limit_is_refused() {
    refused(1024 * MIB, "'a'.repeat(2 ** 28)", "return JSON.stringify([s, s, s])");
}

fn json_of_one_long_string_many_times_is_refused() {
    refused(1024 * MIB, "'a'.repeat(2 ** 28)", "return JSON.stringify(new Array(20000).fill(s))");
}

fn upper_case_past_the_limit_is_refused() {
    refused(2048 * MIB, "'\\u00df'.repeat(2 ** 28)", "return s.toUpperCase()");
}

fn locale_upper_case_past_the_limit_is_refused() {
    refused(2048 * MIB, "'\\u00df'.repeat(2 ** 28)", "return s.toLocaleUpperCase('de')");
}

fn normalizing_past_the_limit_is_refused() {
    refused(2048 * MIB, "'\\ufdfa'.repeat(2 ** 25)", "return s.normalize('NFKD')");
}

fn a_list_past_the_limit_is_refused() {
    with_loop(1024 * MIB, |js| {
        let (result, grown) = measured(js, "'a'.repeat(2 ** 24)", "return new Intl.ListFormat('en').format(new Array(64).fill(s))");
        assert_eq!(result, TOO_LONG);
        assert!(grown < 64 * MIB, "{} MiB built outside the heap before it was refused", grown / MIB);
    });
}

fn a_replacement_repeating_the_match_past_the_limit_is_refused() {
    refused(1024 * MIB, "'a'.repeat(2 ** 19)", "return s.replace(/.+/, '$&'.repeat(1100))");
}

fn a_global_replace_past_the_limit_is_refused() {
    refused(1024 * MIB, "'\\u00e9'.repeat(2 ** 16)", "return s.replace(/\\u00e9/g, 'b'.repeat(9000))");
}

fn a_replace_all_of_a_string_past_the_limit_is_refused() {
    refused(1024 * MIB, "'\\u00e9'.repeat(2 ** 19)", "return s.replaceAll('\\u00e9', '$&'.repeat(1100))");
}

fn a_replacement_repeating_the_rest_past_the_limit_is_refused() {
    refused(1024 * MIB, "'\\u00e9'.repeat(2 ** 19)", r#"return s.replace('\u00e9', "$'".repeat(1100))"#);
}

fn a_replacement_repeating_a_named_group_past_the_limit_is_refused() {
    refused(1024 * MIB, "'a'.repeat(2 ** 19)", "return s.replace(/(?<x>.+)/, '$<x>'.repeat(1100))");
}

/// `make` on the input `setup` keeps a list in Rust that grows with the input (its matches, the places a pattern occurs, the pieces of a split): the
/// list is charged to the heap as it grows, so under a heap limit of `limit` it throws `error` with less than `bound` built outside the heap (the room
/// the limit left, and any copy of the input the builtin makes).
fn listed(limit: usize, setup: &str, make: &str, error: &str, bound: usize) {
    with_loop(limit, |js| {
        let (result, grown) = measured(js, setup, make);
        assert_eq!(result, error, "{make} on {setup}");
        assert!(grown < bound, "{make} on {setup}: {} MiB built outside the heap before it was refused", grown / MIB);
        eprintln!("{make} on {setup}: refused with {} MiB built outside the heap", grown / MIB);
    });
}

const TOO_MANY: &str = "RangeError: Invalid array length";

fn a_global_replace_with_a_match_at_every_place_is_refused_at_the_heap_limit() {
    listed(1100 * MIB, "'\\u00e9'.repeat(2 ** 28)", "return s.replace(/(?:)/g, '')", TOO_LONG, 128 * MIB);
}

fn a_replace_all_at_every_place_is_refused_at_the_heap_limit() {
    listed(320 * MIB, "'\\u00e9'.repeat(2 ** 26)", "return s.replaceAll('', '$&')", TOO_LONG, 224 * MIB);
}

fn a_split_into_more_pieces_than_the_heap_holds_is_refused() {
    listed(
        64 * MIB,
        "'a'.repeat(2 ** 20)",
        "return s.split(/(?:)(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?(x)?/).length",
        TOO_MANY,
        64 * MIB,
    );
}

fn a_global_match_with_more_matches_than_the_heap_holds_is_refused() {
    listed(224 * MIB, "'a'.repeat(2 ** 27)", "return s.match(/a/g).length", TOO_MANY, 96 * MIB);
}

fn text_under_the_limit_is_still_made() {
    with_loop(1024 * MIB, |js| {
        assert_eq!(eval(js, "return JSON.stringify(new Array(1e5).fill('ab')).length"), "500001");
        assert_eq!(eval(js, "return JSON.stringify(new Array(2e4).fill(1.5)).length"), "80001");
        assert_eq!(eval(js, "return '\\u00df'.repeat(1000).toUpperCase().length"), "2000");
        assert_eq!(eval(js, "return '\\ufdfa'.normalize('NFKD').length"), "18");
        assert_eq!(eval(js, "return new Intl.ListFormat('en').format(['a', 'b', 'c'])"), "a, b, and c");
        assert_eq!(
            eval(js, "return new Intl.ListFormat('en', { type: 'disjunction' }).formatToParts(new Set(['x', 'y'])).map((p) => p.type + ':' + p.value).join('|')"),
            "element:x|literal: or |element:y"
        );
        assert_eq!(eval(js, "return new Intl.DurationFormat('en', { style: 'long' }).format({ hours: 1, minutes: 2 })"), "1 hour, 2 minutes");
        assert_eq!(eval(js, r"return 'xaby'.replace(/(a)(b)/, '[$2$1|$&|$$|$`|$\'|$3|$<n>]')"), "x[ba|ab|$|x|y|$3|$<n>]y");
        assert_eq!(eval(js, r"return '2026-12'.replace(/(?<y>\d+)-(?<m>\d+)/, '$<m>/$<y>$<z>')"), "12/2026");
        assert_eq!(eval(js, r"return 'aXbXc'.replaceAll('X', '[$&$`]')"), "a[Xa]b[XaXb]c");
        assert_eq!(eval(js, r"return '\u00e9a\u00e9'.replace(/\u00e9/g, '<$&>')"), "<\u{e9}>a<\u{e9}>");
        assert_eq!(eval(js, r"return 'abc'.replace(/(?<l>b)/, (m, p1, off, str, g) => m + p1 + off + g.l)"), "abb1bc");
        assert_eq!(eval(js, "return 'a'.repeat(2 ** 16).replace(/a/g, '$&$&').length"), "131072");
        assert_eq!(eval(js, "return 'a'.repeat(2 ** 16).split(/(?:)/).length + 'a,b'.split(',').length + 'ab'.split('').length"), "65540");
        assert_eq!(eval(js, "return 'a'.repeat(2 ** 16).match(/a/g).length + '\\u00e9'.repeat(1000).replaceAll('', '-').length"), "67537");
    });
}

/// The cases one after the other: each counts what the whole process allocates.
#[test]
fn text_past_the_limit_is_refused_before_it_is_built() {
    let cases: [(&str, fn()); 17] = [
        ("json_of_many_short_strings_past_the_limit_is_refused", json_of_many_short_strings_past_the_limit_is_refused),
        ("json_of_three_long_strings_past_the_limit_is_refused", json_of_three_long_strings_past_the_limit_is_refused),
        ("json_of_one_long_string_many_times_is_refused", json_of_one_long_string_many_times_is_refused),
        ("upper_case_past_the_limit_is_refused", upper_case_past_the_limit_is_refused),
        ("locale_upper_case_past_the_limit_is_refused", locale_upper_case_past_the_limit_is_refused),
        ("normalizing_past_the_limit_is_refused", normalizing_past_the_limit_is_refused),
        ("a_list_past_the_limit_is_refused", a_list_past_the_limit_is_refused),
        ("a_replacement_repeating_the_match_past_the_limit_is_refused", a_replacement_repeating_the_match_past_the_limit_is_refused),
        ("a_global_replace_past_the_limit_is_refused", a_global_replace_past_the_limit_is_refused),
        ("a_replace_all_of_a_string_past_the_limit_is_refused", a_replace_all_of_a_string_past_the_limit_is_refused),
        ("a_replacement_repeating_the_rest_past_the_limit_is_refused", a_replacement_repeating_the_rest_past_the_limit_is_refused),
        ("a_replacement_repeating_a_named_group_past_the_limit_is_refused", a_replacement_repeating_a_named_group_past_the_limit_is_refused),
        ("a_global_replace_with_a_match_at_every_place_is_refused_at_the_heap_limit", a_global_replace_with_a_match_at_every_place_is_refused_at_the_heap_limit),
        ("a_replace_all_at_every_place_is_refused_at_the_heap_limit", a_replace_all_at_every_place_is_refused_at_the_heap_limit),
        ("a_split_into_more_pieces_than_the_heap_holds_is_refused", a_split_into_more_pieces_than_the_heap_holds_is_refused),
        ("a_global_match_with_more_matches_than_the_heap_holds_is_refused", a_global_match_with_more_matches_than_the_heap_holds_is_refused),
        ("text_under_the_limit_is_still_made", text_under_the_limit_is_still_made),
    ];
    let failed: Vec<&str> = cases.iter().filter(|(_, case)| std::panic::catch_unwind(case).is_err()).map(|(name, _)| *name).collect();
    assert!(failed.is_empty(), "failed: {failed:?}");
}
