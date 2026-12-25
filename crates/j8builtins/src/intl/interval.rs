//! The patterns in which a locale writes the time between two dates, by the largest field in which they
//! differ. They are found as ICU's `DateIntervalFormat` does it, which V8 uses.

use alloc::string::String;
use alloc::vec::Vec;

use super::cldr::Dates;
use super::pattern::{Field, Hour, Pattern, Patterns, Skeleton, Token};

/// The fields two dates are compared by, the largest first
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum Difference {
    Era,
    Year,
    Month,
    Day,
    DayPeriod,
    Hour,
    Minute,
    Second,
    Fraction,
}

const WITH_PATTERNS: usize = 7;
const LETTERS: [char; WITH_PATTERNS] = ['G', 'y', 'M', 'd', 'a', 'h', 'm'];
const DIFFERENT_FIELD: usize = 0x1000;
const NAME_AND_NUMBER: usize = 0x100;
const ALPHABET: usize = 58;
const A: usize = 'A' as usize;

/// How two dates are written
#[derive(Clone)]
pub(super) enum Interval {
    /// The first in one pattern and the second in the other, one after the other
    Halves(Pattern, Pattern),
    /// Both in this pattern, with the text for any two between them
    Whole(Pattern),
    /// The date once, and then both times
    Times { date: Pattern, time: Pattern },
    /// Nothing that is written differs
    Same,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Likeness {
    Same,
    /// Only fields of other widths
    Widths,
    /// Only other letters for a time zone, an hour or a part of the day
    Letters,
    /// Other fields
    Fields,
}

type Widths = [usize; ALPHABET];

pub(super) struct Intervals<'d> {
    dates: &'d Dates,
    patterns: &'d Patterns<'d>,
    /// The skeletons CLDR has intervals for
    skeletons: Vec<&'static str>,
}

/// The fields of a date and those of a time
struct Parts {
    date: String,
    time: String,
    normal_date: String,
    normal_time: String,
}

impl Difference {
    /// Where its letter is in `LETTERS`, for those that have patterns
    fn letter(self) -> Option<char> {
        LETTERS.get(self as usize).copied()
    }

    /// Whether a pattern shows nothing so small
    fn is_ignored(self, letters: impl Iterator<Item = char>) -> bool {
        let level = |letter: char| match letter {
            'y' | 'Y' | 'u' | 'r' | 'U' => Self::Year,
            'M' | 'L' => Self::Month,
            'd' | 'E' | 'c' | 'e' => Self::Day,
            'a' | 'b' | 'B' => Self::DayPeriod,
            'h' | 'H' | 'k' | 'K' => Self::Hour,
            'm' => Self::Minute,
            's' => Self::Second,
            'S' => Self::Fraction,
            _ => Self::Era,
        };
        letters.map(level).max().is_none_or(|smallest| self > smallest)
    }
}

impl Parts {
    fn of(skeleton: &str) -> Self {
        let mut out = Self { date: String::new(), time: String::new(), normal_date: String::new(), normal_time: String::new() };
        let count = |letter: char| skeleton.chars().filter(|c| *c == letter).count();
        for c in skeleton.chars() {
            match c {
                'E' | 'd' | 'M' | 'y' => out.date.push(c),
                'G' | 'Y' | 'u' | 'L' | 'c' | 'e' | 'U' | 'r' => {
                    out.date.push(c);
                    out.normal_date.push(c);
                }
                'a' | 'h' | 'H' | 'k' | 'K' | 'm' | 'z' | 'v' => out.time.push(c),
                _ => {
                    out.time.push(c);
                    out.normal_time.push(c);
                }
            }
        }
        let mut repeat = |letter: char, times: usize| (0..times).for_each(|_| out.normal_date.push(letter));
        repeat('y', count('y'));
        repeat('M', if count('M') < 3 { count('M').min(1) } else { count('M').min(5) });
        repeat('E', if count('E') <= 3 { count('E').min(1) } else { count('E').min(5) });
        repeat('d', count('d').min(1));
        for letter in ['h', 'H', 'k', 'K', 'm', 'z', 'v'] {
            if count(letter) > 0 {
                out.normal_time.push(letter);
            }
        }
        out
    }
}

impl<'d> Intervals<'d> {
    pub(super) fn new(dates: &'d Dates, patterns: &'d Patterns<'d>) -> Self {
        let mut skeletons: Vec<&'static str> = dates.all(|name| name.contains('/')).iter().filter_map(|(name, _)| name.split_once('/')).map(|(skeleton, _)| skeleton).collect();
        skeletons.dedup();
        Self { dates, patterns, skeletons }
    }

    /// The text for any two dates, with the slots `{0}` and `{1}`
    pub(super) fn separator(&self) -> &'static str {
        self.dates.get("interval").unwrap_or("{0} – {1}")
    }

    fn widths(skeleton: &str) -> Widths {
        let mut out = [0; ALPHABET];
        for c in skeleton.chars() {
            if let Some(width) = (c as usize).checked_sub(A).and_then(|i| out.get_mut(i)) {
                *width += 1;
            }
        }
        out
    }

    fn nearest(&self, asked: &str) -> Option<(&'static str, Likeness)> {
        let other = asked.contains(['z', 'k', 'K', 'a', 'b']);
        let plain: String = if other {
            let letter = |c: char| match c {
                'z' => Some('v'),
                'k' => Some('H'),
                'K' => Some('h'),
                'a' | 'b' => None,
                c => Some(c),
            };
            asked.chars().filter_map(letter).collect()
        } else {
            String::from(asked)
        };
        let mine = Self::widths(&plain);
        let mut best: Option<(usize, &'static str, Likeness)> = None;
        for skeleton in &self.skeletons {
            let (mut distance, mut likeness) = (0, Likeness::Widths);
            for (i, (mine, theirs)) in mine.iter().zip(Self::widths(skeleton)).enumerate() {
                if *mine == theirs {
                    continue;
                }
                distance += if *mine == 0 || theirs == 0 {
                    likeness = Likeness::Fields;
                    DIFFERENT_FIELD
                } else if i + A == 'M' as usize && (*mine <= 2) != (theirs <= 2) {
                    NAME_AND_NUMBER
                } else {
                    mine.abs_diff(theirs)
                };
            }
            if best.is_none_or(|(least, ..)| distance < least) {
                best = Some((distance, skeleton, if distance == 0 { Likeness::Same } else { likeness }));
            }
        }
        best.map(|(_, skeleton, likeness)| (skeleton, if other && likeness != Likeness::Fields { Likeness::Letters } else { likeness }))
    }

    fn get(&self, skeleton: &str, difference: Difference) -> Option<&'static str> {
        let letter = difference.letter()?;
        let of = |letter: char| self.dates.get(&alloc::format!("{skeleton}/{letter}"));
        of(letter).or_else(|| of('H').filter(|_| letter == 'h'))
    }

    /// The pattern for what is asked, found for a skeleton like it
    fn adjusted(pattern: &str, asked: &str, found: &str, likeness: Likeness) -> Pattern {
        let mut pattern = Pattern::parse(pattern);
        if likeness == Likeness::Same {
            return pattern;
        }
        let (mine, theirs) = (Self::widths(asked), Self::widths(found));
        let width = |widths: &Widths, letter: char| widths.get((letter as usize).wrapping_sub(A)).copied().unwrap_or(0);
        for token in &mut pattern.0 {
            let Token::Field(letter, there) = token else { continue };
            let named = if *letter == 'L' { 'M' } else { *letter };
            let (of_mine, of_theirs) = (width(&mine, named), width(&theirs, named));
            if of_theirs == *there && of_mine > of_theirs {
                *there = of_mine;
            }
            if likeness == Likeness::Letters {
                *letter = match *letter {
                    'v' if asked.contains('z') => 'z',
                    'h' if asked.contains('K') => 'K',
                    'H' if asked.contains('k') => 'k',
                    'a' if asked.contains('b') => 'b',
                    letter => letter,
                };
            }
        }
        pattern
    }

    /// Splits the pattern of an interval where its fields start again
    fn halves(pattern: Pattern) -> Interval {
        let mut seen = Vec::new();
        let at = pattern.0.iter().position(|token| {
            let Token::Field(letter, width) = token else { return false };
            // By the field: Persian has a month as `LLL` first and as `MMM` second
            let field = Field::of(*letter, *width).map(|(field, _)| field);
            let again = seen.contains(&field);
            seen.push(field);
            again
        });
        let mut first = pattern;
        let second = Pattern(at.map_or_else(Vec::new, |at| first.0.split_off(at)));
        Interval::Halves(first, second)
    }

    fn date_interval(&self, asked: &str, difference: Difference) -> Option<Pattern> {
        let (found, likeness) = self.nearest(asked).filter(|(_, likeness)| *likeness != Likeness::Fields)?;
        let (mut asked, mut found, mut likeness) = (String::from(asked), String::from(found), likeness);
        // A month without a year has no pattern for two years of its own: a larger field is put before it
        for larger in [Difference::Day, Difference::Month, Difference::Year, Difference::Era] {
            let mut pattern = self.get(&found, larger);
            let is_missing = pattern.is_none() && !larger.is_ignored(found.chars());
            if let Some(letter) = larger.letter().filter(|_| is_missing) {
                let (wider, mut wider_found) = (alloc::format!("{letter}{asked}"), alloc::format!("{letter}{found}"));
                pattern = self.get(&wider_found, larger);
                if pattern.is_none()
                    && likeness == Likeness::Same
                    && let Some((other, other_likeness)) = self.nearest(&wider_found).filter(|(_, likeness)| *likeness != Likeness::Fields)
                {
                    (wider_found, likeness) = (String::from(other), other_likeness);
                    pattern = self.get(&wider_found, larger);
                }
                if larger == difference {
                    return pattern.map(|pattern| Self::adjusted(pattern, &wider, &wider_found, likeness));
                }
                if larger == Difference::Month && pattern.is_some() {
                    (asked, found) = (wider, wider_found);
                }
                continue;
            }
            if larger == difference {
                return pattern.map(|pattern| Self::adjusted(pattern, &asked, &found, likeness));
            }
        }
        None
    }

    fn time_interval(&self, asked: &str, difference: Difference) -> Option<Pattern> {
        let (found, likeness) = self.nearest(asked).filter(|(_, likeness)| *likeness != Likeness::Fields)?;
        let is_half = difference == Difference::DayPeriod;
        let named = || self.dates.get(&alloc::format!("{found}/B"));
        let pattern = self.get(found, difference).or_else(|| named().filter(|_| is_half)).or_else(|| self.get(found, Difference::Hour).filter(|_| is_half))?;
        Some(Self::adjusted(pattern, asked, found, likeness))
    }

    fn whole(&self, skeleton: &str) -> Pattern {
        self.patterns.best(&Skeleton::of(Pattern::parse(skeleton).fields()), Hour::AsKnown)
    }

    /// The patterns for two dates that differ first in `difference`, with the fields of `skeleton`
    pub(super) fn find(&self, skeleton: &str, difference: Difference) -> Interval {
        let parts = Parts::of(skeleton);
        let whole = self.whole(skeleton);
        let is_ignored = |pattern: &Pattern| difference.is_ignored(pattern.fields().map(|(letter, _)| letter));
        let is_day = difference <= Difference::Day;
        if parts.time.is_empty() {
            if let Some(pattern) = self.date_interval(&parts.normal_date, difference) {
                return Self::halves(pattern);
            }
        } else if is_day {
            // With as much of the date as tells the days apart
            let missing = if parts.date.is_empty() { "yMd" } else { "" };
            let mut wider = String::from(missing);
            if parts.date.is_empty() {
                if difference == Difference::Era {
                    wider.insert(0, 'G');
                }
            } else if self.nearest(&parts.normal_time).is_some_and(|(_, likeness)| likeness != Likeness::Fields) {
                for (larger, field) in [(Difference::Day, 'd'), (Difference::Month, 'M'), (Difference::Year, 'y'), (Difference::Era, 'G')] {
                    if larger >= difference && !parts.date.contains(field) && !(field == 'M' && parts.date.contains('L')) {
                        wider.insert(0, field);
                    }
                }
                let needed = difference.letter().is_some_and(|letter| !parts.date.contains(letter));
                if !needed {
                    wider.clear();
                }
            }
            if !wider.is_empty() {
                return Interval::Whole(self.whole(&alloc::format!("{wider}{skeleton}")));
            }
        } else if let Some(times) = self.time_interval(&parts.normal_time, difference) {
            if parts.date.is_empty() {
                return Self::halves(times);
            }
            let date = self.whole(&parts.date);
            return Self::halves(Pattern::join(self.glue(), &[&times, &date]));
        }
        if is_ignored(&whole) {
            return Interval::Same;
        }
        if !is_day && !parts.date.is_empty() && !parts.time.is_empty() {
            return Interval::Times { date: self.whole(&parts.normal_date), time: self.whole(&parts.normal_time) };
        }
        Interval::Whole(whole)
    }

    /// Between a date and two times
    pub(super) fn glue(&self) -> &'static str {
        self.dates.common("glue interval")
    }

    /// The skeleton of a pattern: its fields in their order
    pub(super) fn skeleton(pattern: &Pattern, hour: char) -> String {
        let skeleton = Skeleton::of(pattern.fields());
        let mut out = String::new();
        for field in Field::ALL {
            let Some((letter, width)) = skeleton.get(field).filter(|(letter, _)| *letter != 'a') else { continue };
            let letter = if field == Field::Hour { hour } else { letter };
            let width = if letter == 'B' && width == 4 { 1 } else { width };
            (0..width).for_each(|_| out.push(letter));
        }
        out
    }
}
