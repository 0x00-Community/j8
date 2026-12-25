//! The numerals of a date that are no digits of a numbering system: the days of the Chinese months,
//! Hebrew letters, a first year of a Japanese era. CLDR says with a pattern which of its fields have
//! them.

use alloc::string::String;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum System {
    /// 初五, 十七, 廿三
    ChineseDays,
    /// 一七
    ChineseDigits,
    /// ט״ז
    Hebrew,
    /// 元
    JapaneseYear,
    /// xii
    Roman,
}

/// What numbers of a pattern are written in, in the field of a letter or in all
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Numerals {
    system: System,
    field: Option<char>,
}

const DIGITS: [char; 10] = ['〇', '一', '二', '三', '四', '五', '六', '七', '八', '九'];
const ROMAN: [(u32, &str); 5] = [(10, "x"), (9, "ix"), (5, "v"), (4, "iv"), (1, "i")];
const HEBREW: [(u32, &str); 24] = [
    (400, "ת"),
    (300, "ש"),
    (200, "ר"),
    (100, "ק"),
    (90, "צ"),
    (80, "פ"),
    (70, "ע"),
    (60, "ס"),
    (50, "נ"),
    (40, "מ"),
    (30, "ל"),
    (20, "כ"),
    (16, "טז"),
    (15, "טו"),
    (10, "י"),
    (9, "ט"),
    (8, "ח"),
    (7, "ז"),
    (6, "ו"),
    (5, "ה"),
    (4, "ד"),
    (3, "ג"),
    (2, "ב"),
    (1, "א"),
];
const GERESH: char = '׳';
const GERSHAYIM: char = '״';

/// `number` by the largest `letters` that fit into what is left of it; the two that stand for 15 and 16, so as not to
/// spell a name of God, only for all of it
fn spelled(mut number: u32, letters: &[(u32, &str)]) -> String {
    let mut out = String::new();
    for &(value, letter) in letters {
        while number >= value && (!matches!(letter, "טז" | "טו") || number == value) {
            number -= value;
            out.push_str(letter);
        }
    }
    out
}

fn chinese_day(day: u32) -> String {
    let digit = |of: u32| DIGITS.get(of as usize).copied().unwrap_or_default();
    match day {
        1..=9 => String::from_iter(['初', digit(day)]),
        10 => String::from("初十"),
        11..=19 => String::from_iter(['十', digit(day - 10)]),
        20 => String::from("二十"),
        21..=29 => String::from_iter(['廿', digit(day - 20)]),
        _ => String::from("三十"),
    }
}

/// The thousands of a year of this millennium go without saying
fn hebrew(number: u32) -> String {
    const THOUSAND: u32 = 1000;
    let mut out = String::new();
    let (thousands, rest) = (number / THOUSAND, number % THOUSAND);
    if thousands != 0 && (thousands != 5 || rest == 0) {
        out.push_str(&spelled(thousands, &HEBREW));
        out.push(GERESH);
    }
    let mut letters = spelled(rest, &HEBREW);
    match letters.char_indices().next_back() {
        Some((0, _)) => letters.push(GERESH),
        Some((last, _)) => letters.insert(last, GERSHAYIM),
        None => {}
    }
    out + &letters
}

impl Numerals {
    /// Of what CLDR has with a pattern: `hanidec`, `d=hanidays`
    pub(super) fn of(text: &str) -> Option<Self> {
        let (field, system) = text.split_once('=').map_or((None, text), |(field, system)| (field.chars().next(), system));
        let system = match system {
            "hanidays" => System::ChineseDays,
            "hanidec" => System::ChineseDigits,
            "hebr" => System::Hebrew,
            "jpanyear" => System::JapaneseYear,
            "romanlow" => System::Roman,
            _ => return None,
        };
        Some(Self { system, field })
    }

    /// `number` of the field of a letter, where it is not written in the digits of the locale
    pub(super) fn write(self, letter: char, number: u32) -> Option<String> {
        if self.field.is_some_and(|field| field != letter) {
            return None;
        }
        match self.system {
            System::ChineseDays => Some(chinese_day(number)),
            System::ChineseDigits => Some(alloc::format!("{number}").chars().filter_map(|c| DIGITS.get(c.to_digit(10)? as usize)).collect()),
            System::Hebrew => Some(hebrew(number)),
            System::JapaneseYear => (number == 1).then(|| String::from("元")),
            System::Roman => Some(spelled(number, &ROMAN)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(system: &str, letter: char, numbers: &[u32]) -> String {
        let numerals = Numerals::of(system).expect("a system of numerals");
        numbers.iter().map(|&number| numerals.write(letter, number).unwrap_or_else(|| String::from("-"))).collect::<alloc::vec::Vec<_>>().join(" ")
    }

    #[test]
    fn numbers_of_dates_are_written_as_the_calendars_do() {
        assert_eq!(all("d=hanidays", 'd', &[1, 10, 11, 17, 20, 21, 30]), "初一 初十 十一 十七 二十 廿一 三十");
        assert_eq!(all("d=hanidays", 'y', &[1]), "-");
        assert_eq!(all("hanidec", 'd', &[1, 10, 17]), "一 一〇 一七");
        assert_eq!(all("hebr", 'y', &[1, 5, 15, 16, 17, 29, 5786, 5790, 5800, 5000, 6001]), "א׳ ה׳ ט״ו ט״ז י״ז כ״ט תשפ״ו תש״צ ת״ת ה׳ ו׳א׳");
        assert_eq!(all("y=jpanyear", 'y', &[1, 2]), "元 -");
        assert_eq!(all("M=romanlow", 'M', &[1, 4, 9, 12]), "i iv ix xii");
        assert_eq!(Numerals::of("latn"), None);
    }
}
