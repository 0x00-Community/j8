//! `DateWriter`: days and times as a locale writes them, without a realm

use j8::builtins::DateWriter;

/// 2026-11-25T13:05:07Z
const AT: f64 = 1_795_611_907_000.0;

fn text(locale: &str, skeleton: &str) -> String {
    let parts = DateWriter::new(locale, skeleton).unwrap().parts(AT);
    parts.iter().map(|(kind, text)| format!("{}{text}", if *kind == "literal" { "" } else { &kind[..1] })).collect()
}

#[test]
fn a_locale_writes_fields_as_format_to_parts_does() {
    for (locale, date, time, month) in [
        ("en-US", "m11/d25/y2026", "h01:m05:s07 dPM", "mNovember y2026"),
        ("zh-CN", "y2026/m11/d25", "h13:m05:s07", "y2026年m11月"),
        ("de", "d25.m11.y2026", "h13:m05:s07", "mNovember y2026"),
        ("ja", "y2026/m11/d25", "h13:m05:s07", "y2026年m11月"),
        // the Buddhist calendar is Thai's own
        ("th", "d25/m11/y2026", "h13:m05:s07", "mพฤศจิกายน y2026"),
        ("en-GB-u-ca-buddhist", "d25/m11/y2026", "h13:m05:s07", "mNovember y2026"),
    ] {
        assert_eq!([text(locale, "yMMdd"), text(locale, "jjmmss").replace('\u{202f}', " "), text(locale, "yMMMM")], [date, time, month], "{locale}");
    }
    assert_eq!(text("en-US", "HHmm"), "h13:m05");
    assert_eq!(text("de", "ccccc"), "wM");
}

#[test]
fn what_is_no_locale_or_no_field_or_no_time_is_answered_with_none() {
    assert!(DateWriter::new("not a tag", "y").is_none());
    assert!(DateWriter::new("en", "").is_none());
    assert!(DateWriter::new("en", "?!").is_none());
    let year = DateWriter::new("en", "y").unwrap();
    assert!(year.parts(f64::NAN).is_empty() && year.parts(8.64e15 + 1.0).is_empty());
    assert_eq!(year.parts(8.64e15), [("year", "275760".to_owned())]);
}
