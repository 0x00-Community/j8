//! The pattern in which a locale writes the fields asked of a date and a time. CLDR has patterns for
//! the usual sets of fields; the nearest one is taken, its fields are widened or narrowed to
//! what was asked, and fields it lacks are appended. It is chosen as ICU's
//! `DateTimePatternGenerator` does it, which V8 uses, down to the order in which equals are met.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use super::cldr::Dates;

/// The fields of a date and time in the order of UTS #35, without the weeks and quarters `Intl` has
/// no options for
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum Field {
    Era,
    Year,
    Month,
    Weekday,
    Day,
    DayPeriod,
    Hour,
    Minute,
    Second,
    Fraction,
    Zone,
}

const FIELDS: usize = 11;
const DATE: u16 = (1 << Field::DayPeriod as u16) - 1;
const TIME: u16 = !DATE & ((1 << FIELDS) - 1);

/// How alike two widths of a field are: the difference of these is the distance
const NUMERIC: i32 = 0x100;
const NARROW: i32 = -0x101;
const SHORT: i32 = -0x103;
const LONG: i32 = -0x104;
/// Between two letters of one field
const DELTA: i32 = 0x10;
const EXTRA_FIELD: i32 = 0x10000;
const MISSING_FIELD: i32 = 0x1000;

const CANONICAL: [&str; 11] = ["G", "y", "M", "E", "d", "a", "H", "m", "s", "S", "v"];
const STYLES: [&str; 4] = ["full", "long", "medium", "short"];
pub(super) const FRACTION: char = 'S';
/// Written as the decimal separator of the locale
const DECIMAL: &str = ".";

#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum Token {
    Text(String),
    Field(char, usize),
}

#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub(super) struct Pattern(pub(super) Vec<Token>);

impl Field {
    pub(super) const ALL: [Self; FIELDS] = [Self::Era, Self::Year, Self::Month, Self::Weekday, Self::Day, Self::DayPeriod, Self::Hour, Self::Minute, Self::Second, Self::Fraction, Self::Zone];

    /// The field a letter of a pattern stands for, and what its width is alike to
    pub(super) fn of(letter: char, width: usize) -> Option<(Self, i32)> {
        let name = |short: i32| match width {
            4 => short + LONG - SHORT,
            5 => short + NARROW - SHORT,
            _ => short,
        };
        let digits = |numeric: i32| numeric + i32::try_from(width).unwrap_or(i32::MAX - 2 * NUMERIC);
        Some(match letter {
            'G' => (Self::Era, name(SHORT)),
            'y' => (Self::Year, digits(NUMERIC)),
            'Y' | 'u' => (Self::Year, digits(NUMERIC + DELTA)),
            'r' => (Self::Year, digits(NUMERIC + 3 * DELTA)),
            'U' => (Self::Year, name(SHORT)),
            'M' if width < 3 => (Self::Month, digits(NUMERIC)),
            'M' => (Self::Month, name(SHORT)),
            'L' if width < 3 => (Self::Month, digits(NUMERIC + DELTA)),
            'L' => (Self::Month, name(SHORT - DELTA)),
            'E' => (Self::Weekday, name(SHORT)),
            'c' if width < 3 => (Self::Weekday, digits(NUMERIC + 2 * DELTA)),
            'c' => (Self::Weekday, name(SHORT - 2 * DELTA)),
            'e' if width < 3 => (Self::Weekday, digits(NUMERIC + DELTA)),
            'e' => (Self::Weekday, name(SHORT - DELTA)),
            'd' => (Self::Day, digits(NUMERIC)),
            'a' => (Self::DayPeriod, name(SHORT)),
            'b' => (Self::DayPeriod, name(SHORT - DELTA)),
            'B' => (Self::DayPeriod, name(SHORT - 3 * DELTA)),
            'H' => (Self::Hour, digits(NUMERIC + 10 * DELTA)),
            'k' => (Self::Hour, digits(NUMERIC + 11 * DELTA)),
            'h' => (Self::Hour, digits(NUMERIC)),
            'K' => (Self::Hour, digits(NUMERIC + DELTA)),
            'm' => (Self::Minute, digits(NUMERIC)),
            's' => (Self::Second, digits(NUMERIC)),
            FRACTION => (Self::Fraction, digits(NUMERIC)),
            'v' => (Self::Zone, name(SHORT - 2 * DELTA)),
            'z' => (Self::Zone, name(SHORT)),
            'O' => (Self::Zone, name(SHORT - DELTA)),
            'Z' => (Self::Zone, NARROW - DELTA),
            _ => return None,
        })
    }

    fn bit(self) -> u16 {
        1 << self as u16
    }

    /// What CLDR calls the field in its patterns to append one
    fn appended(self) -> &'static str {
        match self {
            Self::Era => "Era",
            Self::Year => "Year",
            Self::Month => "Month",
            Self::Weekday => "Day-Of-Week",
            Self::Day => "Day",
            Self::DayPeriod | Self::Hour => "Hour",
            Self::Minute => "Minute",
            Self::Second | Self::Fraction => "Second",
            Self::Zone => "Timezone",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Month => "field month",
            Self::Day => "field day",
            Self::Hour => "field hour",
            Self::Minute => "field minute",
            Self::Second => "field second",
            _ => "",
        }
    }
}

impl Pattern {
    pub(super) fn parse(text: &str) -> Self {
        let mut out = Self::default();
        let mut chars = text.chars().peekable();
        let mut quoted = false;
        while let Some(c) = chars.next() {
            if c == '\'' {
                if chars.next_if_eq(&'\'').is_some() {
                    out.text("'");
                } else {
                    quoted = !quoted;
                }
            } else if !quoted && c.is_ascii_alphabetic() {
                let mut width = 1;
                while chars.next_if_eq(&c).is_some() {
                    width += 1;
                }
                out.0.push(Token::Field(c, width));
            } else {
                out.text(c.encode_utf8(&mut [0; 4]));
            }
        }
        out
    }

    fn text(&mut self, text: &str) {
        match self.0.last_mut() {
            Some(Token::Text(last)) => last.push_str(text),
            _ => self.0.push(Token::Text(String::from(text))),
        }
    }

    pub(super) fn extend(&mut self, more: &Self) {
        for token in &more.0 {
            match token {
                Token::Text(text) => self.text(text),
                Token::Field(..) => self.0.push(token.clone()),
            }
        }
    }

    /// The slots `{0}`, `{1}`… of `text` and what is between them
    pub(super) fn slots(text: &str) -> Vec<Result<usize, &str>> {
        let mut out = Vec::new();
        let mut rest = text;
        while let Some((before, slot, after)) = rest.split_once('{').and_then(|(before, more)| more.split_once('}').map(|(slot, after)| (before, slot, after))) {
            out.push(Err(before));
            out.extend(slot.parse().ok().map(Ok));
            rest = after;
        }
        out.push(Err(rest));
        out.retain(|slot| *slot != Err(""));
        out
    }

    /// `glue` with the patterns in its slots
    pub(super) fn join(glue: &str, slots: &[&Self]) -> Self {
        let mut out = Self::default();
        for slot in Self::slots(glue) {
            match slot {
                Ok(i) => slots.get(i).into_iter().for_each(|pattern| out.extend(pattern)),
                Err(text) => out.extend(&Self::parse(text)),
            }
        }
        out
    }

    pub(super) fn fields(&self) -> impl Iterator<Item = (char, usize)> {
        self.0.iter().filter_map(|token| match token {
            Token::Field(letter, width) => Some((*letter, *width)),
            Token::Text(_) => None,
        })
    }

    /// Writes the hour, if there is one, with another letter
    pub(super) fn set_hour(&mut self, hour: char) {
        for token in &mut self.0 {
            if let Token::Field(letter @ ('h' | 'H' | 'K' | 'k'), _) = token {
                *letter = hour;
            }
        }
    }
}

impl fmt::Display for Pattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use fmt::Write;
        for token in &self.0 {
            match token {
                Token::Field(letter, width) => (0..*width).try_for_each(|_| f.write_char(*letter))?,
                Token::Text(text) if text.contains(|c: char| c == '\'' || c.is_ascii_alphabetic()) => write!(f, "'{}'", text.replace('\'', "''"))?,
                Token::Text(text) => f.write_str(text)?,
            }
        }
        Ok(())
    }
}

/// A set of fields and their widths
#[derive(Clone, Default)]
pub(super) struct Skeleton {
    /// By field: its letter and width, and what they are alike to, 0 where the field is not in it
    fields: [Option<(char, usize)>; FIELDS],
    kinds: [i32; FIELDS],
}

impl Skeleton {
    pub(super) fn of(fields: impl Iterator<Item = (char, usize)>) -> Self {
        let mut out = Self::default();
        fields.for_each(|(letter, width)| out.set(letter, width));
        let hour = out.get(Field::Hour);
        if out.has(Field::Minute) && out.has(Field::Fraction) && !out.has(Field::Second) {
            out.set('s', 1);
        }
        match hour {
            Some(('h' | 'K', _)) if !out.has(Field::DayPeriod) => out.set('a', 1),
            Some(('H' | 'k', _)) => {
                out.fields[Field::DayPeriod as usize] = None;
                out.kinds[Field::DayPeriod as usize] = 0;
            }
            _ => {}
        }
        out
    }

    fn parse(text: &str) -> Self {
        Self::of(Pattern::parse(text).fields())
    }

    /// Of one that is written as a skeleton: `yMMMd`
    pub(super) fn read(text: &str) -> Self {
        Self::of(text.as_bytes().chunk_by(|a, b| a == b).filter_map(|run| run.first().map(|letter| (char::from(*letter), run.len()))))
    }

    fn set(&mut self, letter: char, width: usize) {
        if let Some((field, kind)) = Field::of(letter, width) {
            self.fields[field as usize] = Some((letter, width));
            self.kinds[field as usize] = kind;
        }
    }

    pub(super) fn get(&self, field: Field) -> Option<(char, usize)> {
        self.fields[field as usize]
    }

    pub(super) fn has(&self, field: Field) -> bool {
        self.get(field).is_some()
    }

    fn mask(&self) -> u16 {
        self.kinds.iter().enumerate().filter(|(_, kind)| **kind != 0).fold(0, |mask, (i, _)| mask | 1 << i)
    }

    /// Whether `other` has the same fields by the same letters, and the same kinds of names; not how many digits
    fn is_alike(&self, other: &Self) -> bool {
        let of = |skeleton: &Self, i: usize| skeleton.fields[i].map(|(letter, _)| (letter, skeleton.kinds[i].min(1)));
        (0..FIELDS).all(|i| of(self, i) == of(other, i))
    }

    /// How far `other` is from the fields of this in `mask`, which of them it lacks, and which it has beyond them
    fn distance(&self, other: &Self, mask: u16) -> (i32, u16, u16) {
        let (mut distance, mut missing, mut extra) = (0, 0, 0);
        for i in 0..FIELDS {
            let mine = if mask & 1 << i == 0 { 0 } else { self.kinds[i] };
            let theirs = other.kinds[i];
            if mine == theirs {
                continue;
            }
            if mine == 0 {
                distance += EXTRA_FIELD;
                extra |= 1 << i;
            } else if theirs == 0 {
                distance += MISSING_FIELD;
                missing |= 1 << i;
            } else {
                distance += (mine - theirs).abs();
            }
        }
        (distance, missing, extra)
    }
}

/// How wide the hour is
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Hour {
    AsAsked,
    AsKnown,
}

struct Known {
    skeleton: Skeleton,
    pattern: &'static str,
    /// Whether CLDR names the skeleton: a width that is asked for as it is there stays what the pattern
    /// makes of it (`yMd` is `dd/MM/y` in British English)
    is_named: bool,
}

struct Best {
    pattern: &'static str,
    named: Option<Skeleton>,
    missing: u16,
    extra: u16,
}

/// The patterns of a calendar in a locale
pub(super) struct Patterns<'d> {
    dates: &'d Dates,
    known: Vec<Known>,
}

impl<'d> Patterns<'d> {
    pub(super) fn new(dates: &'d Dates) -> Self {
        let mut out = Self { dates, known: Vec::new() };
        for pattern in CANONICAL {
            out.add(Skeleton::read(pattern), pattern, false);
        }
        for style in STYLES {
            for part in ["date", "time"] {
                if let Some(pattern) = dates.get(&alloc::format!("{part} {style}")) {
                    out.add_style(pattern);
                }
            }
        }
        for (skeleton, pattern) in dates.all(|name| !name.contains([' ', '/']) && name != "interval") {
            out.add(Skeleton::read(skeleton), pattern, true);
        }
        // Equals are met in the order of the letter their skeleton starts with
        let first = |known: &Known| known.skeleton.fields.iter().flatten().next().map_or('z', |(letter, _)| if *letter == 'L' { 'M' } else { *letter });
        out.known.sort_by_key(first);
        out
    }

    /// Adds the pattern of a style, unless one before it has the same fields but for their widths
    fn add_style(&mut self, pattern: &'static str) {
        let skeleton = Skeleton::parse(pattern);
        if !self.known.iter().any(|known| known.skeleton.is_alike(&skeleton)) {
            self.add(skeleton, pattern, false);
        }
    }

    fn add(&mut self, skeleton: Skeleton, pattern: &'static str, is_named: bool) {
        match self.known.iter_mut().find(|known| known.skeleton.kinds == skeleton.kinds) {
            Some(known) if is_named && !known.is_named => *known = Known { skeleton, pattern, is_named },
            Some(_) => {}
            None => self.known.push(Known { skeleton, pattern, is_named }),
        }
    }

    fn nearest(&self, asked: &Skeleton, mask: u16) -> Option<Best> {
        let mut best: Option<(i32, &Known, u16, u16)> = None;
        for known in &self.known {
            let (distance, missing, extra) = asked.distance(&known.skeleton, mask);
            if best.as_ref().is_none_or(|(least, _, fewest, _)| distance < *least || (distance == *least && *fewest < missing)) {
                best = Some((distance, known, missing, extra));
            }
        }
        best.map(|(_, known, missing, extra)| Best { pattern: known.pattern, named: known.is_named.then(|| known.skeleton.clone()), missing, extra })
    }

    /// The pattern with its fields as wide as they are asked for
    fn adjusted(asked: &Skeleton, best: &Best, hour: Hour) -> Pattern {
        let mut pattern = Pattern::parse(best.pattern);
        for token in &mut pattern.0 {
            let Token::Field(letter, width) = token else { continue };
            let Some((field, kind)) = Field::of(*letter, *width) else { continue };
            let Some((asked_letter, asked_width)) = asked.get(field) else { continue };
            let asked_width = if asked_letter == 'E' { asked_width.max(3) } else { asked_width };
            let mut wanted = asked_width;
            if let Some(named) = best.named.as_ref().filter(|_| !matches!(asked_letter, 'c' | 'e')) {
                let there = named.get(field).map_or(0, |(_, width)| width);
                let is_numeric = named.kinds[field as usize] > 0;
                if there == asked_width || (kind > 0) != is_numeric {
                    wanted = *width;
                }
            }
            if matches!(field, Field::Minute | Field::Second) || (field == Field::Hour && hour == Hour::AsKnown) {
                wanted = *width;
            }
            if !matches!(field, Field::Hour | Field::Month | Field::Weekday | Field::Year) {
                *letter = asked_letter;
            }
            *width = wanted;
        }
        pattern
    }

    fn with_fraction(pattern: &mut Pattern, digits: usize) {
        if let Some(at) = pattern.0.iter().position(|token| matches!(token, Token::Field('s', _))) {
            pattern.0.insert(at + 1, Token::Text(String::from(DECIMAL)));
            pattern.0.insert(at + 2, Token::Field(FRACTION, digits));
        }
    }

    /// The pattern for the fields in `mask`, those that no one pattern has appended
    fn appended(&self, asked: &Skeleton, mask: u16, hour: Hour) -> Option<Pattern> {
        let best = self.nearest(asked, mask)?;
        let mut pattern = Self::adjusted(asked, &best, hour);
        let mut missing = best.missing;
        while missing != 0 {
            let fraction = Field::Fraction.bit();
            if missing & (Field::Second.bit() | fraction) == fraction && mask & Field::Second.bit() != 0 {
                Self::with_fraction(&mut pattern, asked.get(Field::Fraction).map_or(0, |(_, width)| width));
                missing &= !fraction;
                continue;
            }
            let best = self.nearest(asked, missing)?;
            let found = missing & !best.missing;
            let Some(top) = asked.top(found) else { break };
            let name = Pattern(alloc::vec![Token::Text(String::from(self.dates.common(top.name())))]);
            let glue = self.dates.common(&alloc::format!("append {}", top.appended()));
            pattern = Pattern::join(glue, &[&pattern, &Self::adjusted(asked, &best, hour), &name]);
            missing = best.missing;
        }
        Some(pattern)
    }

    /// The pattern for all of the fields asked for
    pub(super) fn best(&self, asked: &Skeleton, hour: Hour) -> Pattern {
        let mask = asked.mask();
        if let Some(best) = self.nearest(asked, mask).filter(|best| best.missing == 0 && best.extra == 0) {
            return Self::adjusted(asked, &best, hour);
        }
        let part = |of: u16| if mask & of == 0 { None } else { self.appended(asked, mask & of, hour) };
        match (part(DATE), part(TIME)) {
            (Some(date), Some(time)) => Pattern::join(self.glue(Self::style(asked)), &[&time, &date]),
            (date, time) => date.or(time).unwrap_or_default(),
        }
    }

    pub(super) fn style(asked: &Skeleton) -> &'static str {
        match asked.get(Field::Month) {
            Some((_, 4)) if asked.has(Field::Weekday) => "full",
            Some((_, 4)) => "long",
            Some((_, 3)) => "medium",
            _ => "short",
        }
    }

    pub(super) fn glue(&self, style: &str) -> &'static str {
        self.dates.common(&alloc::format!("glue {style}"))
    }

    /// The pattern of `dateStyle` and `timeStyle`
    pub(super) fn styled(&self, date: Option<&str>, time: Option<&str>) -> Pattern {
        let part = |kind: &str, style: Option<&str>| style.and_then(|style| self.dates.get(&alloc::format!("{kind} {style}"))).map(Pattern::parse);
        match (part("date", date), part("time", time)) {
            (Some(of_date), Some(of_time)) => Pattern::join(self.glue(date.unwrap_or_default()), &[&of_time, &of_date]),
            (date, time) => date.or(time).unwrap_or_default(),
        }
    }
}

impl Skeleton {
    /// The last of its fields in `mask`
    fn top(&self, mask: u16) -> Option<Field> {
        let present = self.fields.iter().enumerate().filter(|(i, _)| mask & 1 << i != 0);
        present.filter_map(|(_, field)| field.and_then(|(letter, width)| Field::of(letter, width))).map(|(field, _)| field).next_back()
    }
}
