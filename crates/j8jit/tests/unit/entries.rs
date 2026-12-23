use j8framework::FuncId;

use super::{Entries, Target};

const FUNCTIONS: u32 = 100_000;

fn found(entries: &Entries, f: u32) -> Option<(usize, bool)> {
    entries.get(FuncId(f)).map(|t| (t.code, t.wraps_this))
}

#[test]
fn a_function_is_found_from_when_its_code_is_entered_until_it_is_taken_out() {
    let mut entries = Entries::default();
    assert_eq!(found(&entries, 0), None);
    entries.clear(FuncId(3));
    entries.set(FuncId(5), Target { code: 0x40, wraps_this: true, has_more: false });
    entries.set(FuncId(2), Target { code: 0x80, wraps_this: false, has_more: false });
    assert_eq!([0, 2, 3, 5, 6].map(|f| found(&entries, f)), [None, Some((0x80, false)), None, Some((0x40, true)), None]);
    entries.clear(FuncId(5));
    assert_eq!([2, 5].map(|f| found(&entries, f)), [Some((0x80, false)), None], "the other stays");
    entries.set(FuncId(5), Target { code: 0xc0, wraps_this: false, has_more: false });
    assert_eq!(found(&entries, 5), Some((0xc0, false)), "compiled again");
}

#[test]
fn the_table_takes_one_word_for_each_function_there_was() {
    let mut entries = Entries::default();
    assert_eq!(entries.bytes(), 0);
    for f in 0..FUNCTIONS {
        entries.set(FuncId(f), Target { code: 0x40, wraps_this: false, has_more: false });
        entries.clear(FuncId(f));
    }
    let least = FUNCTIONS as usize * size_of::<usize>();
    assert!((least..=2 * least).contains(&entries.bytes()), "{} bytes for {FUNCTIONS} functions, all given up", entries.bytes());
}

#[test]
fn what_is_known_of_a_function_is_kept_beside_its_code() {
    let mut entries = Entries::default();
    for (i, (wraps_this, has_more)) in (0..).zip([(false, false), (false, true), (true, false), (true, true)]) {
        entries.set(FuncId(i), Target { code: 0x7f_0010, wraps_this, has_more });
        assert_eq!(entries.get(FuncId(i)).map(|t| (t.code, t.wraps_this, t.has_more)), Some((0x7f_0010, wraps_this, has_more)));
    }
}
