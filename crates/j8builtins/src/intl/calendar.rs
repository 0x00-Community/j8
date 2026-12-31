//! Writes a moment in a pattern: the calendars and the names of months, weekdays, eras and time
//! zones are ICU4X's.

use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use icu_calendar::cal::hijri::{TabularAlgorithm, TabularAlgorithmEpoch, TabularAlgorithmLeapYears, UmmAlQura};
use icu_calendar::cal::{Buddhist, ChineseTraditional, Coptic, Ethiopian, EthiopianEraStyle, Hebrew, Hijri, Indian, Japanese, KoreanTraditional, Persian, Roc};
use icu_calendar::preferences::CalendarPreferences;
use icu_calendar::types::YearInfo;
use icu_calendar::{AnyCalendar, AnyCalendarKind, Gregorian, Iso};
use icu_datetime::DateTimeFormatterPreferences;
use icu_datetime::fieldsets::enums::CompositeFieldSet;
use icu_datetime::pattern::{DateTimePattern, FixedCalendarDateTimeNames};
use icu_time::ZonedDateTime;
use writeable::Part;
use writeable::adapters::LossyWrap;

use super::cldr::Dates;
use super::numerals::Numerals;
use super::pattern::{FRACTION, Pattern, Token};
use super::periods::DayPeriods;
use super::service::{LITERAL, Pieces};

/// A time in a zone
pub(super) struct Moment {
    pub(super) at: ZonedDateTime<Iso, icu_time::TimeZoneInfo<icu_time::zone::models::AtTime>>,
    /// Whether the zone has no daylight saving time around it
    pub(super) is_steady: bool,
}

const NARROW_SPACE: char = '\u{202f}';
const SECOND: &str = "second";
const DAY_PERIOD: &str = "dayPeriod";
const FRACTIONAL_SECOND: &str = "fractionalSecond";

/// A pattern with the names it needs
pub(super) trait Writer: Send + Sync {
    fn write(&self, moment: &Moment) -> Pieces;
}

/// What is written in one go
enum Segment {
    Fields(DateTimePattern),
    /// ICU4X has a fraction only after a second, which is left out again
    FractionAlone(DateTimePattern),
    DayPeriod(Box<DayPeriods>),
    /// The name of a zone the whole year round: where there is no daylight saving time, that of its standard time
    Zone {
        all_year: DateTimePattern,
        standard: DateTimePattern,
    },
}

struct Names<C> {
    calendar: C,
    known: FixedCalendarDateTimeNames<C, CompositeFieldSet>,
    segments: Vec<Segment>,
    has_minute: bool,
    has_second: bool,
    numbers: Numbers,
}

/// How the numbers of dates are written where ICU4X has the digits of the locale or Latin ones
#[derive(Clone, Copy)]
pub(super) struct Numbers {
    pub(super) numerals: Option<Numerals>,
    /// The digits of the locale
    pub(super) digits: [char; 10],
    pub(super) signs: Signs,
}

/// What is before how far a zone is from Greenwich, ahead of it and behind
#[derive(Clone, Copy)]
pub(super) struct Signs {
    ahead: &'static str,
    behind: &'static str,
}

impl Signs {
    pub(super) fn of(dates: &Dates) -> Self {
        let sign = |format: &'static str| format.split('H').next().unwrap_or_default().trim_start_matches(' ');
        let (ahead, behind) = dates.common("offset").split_once(';').unwrap_or_default();
        Self { ahead: sign(ahead), behind: sign(behind) }
    }

    /// ICU4X has a mark and a sign of its own before the digits
    fn apply(self, name: &str) -> Option<String> {
        const MARKS: [char; 2] = ['\u{200e}', '\u{61c}'];
        let (at, sign) = name.char_indices().find(|(_, c)| matches!(c, '+' | '-' | '\u{2212}'))?;
        let digits = &name[at + sign.len_utf8()..];
        digits.starts_with(char::is_numeric).then(|| alloc::format!("{}{}{digits}", name[..at].trim_end_matches(MARKS), if sign == '+' { self.ahead } else { self.behind }))
    }
}

/// The number of the year `y` stands for, that of the sixty of a cycle too
fn year(of: YearInfo) -> i32 {
    match of {
        YearInfo::Cyclic(year) => i32::from(year.year),
        _ => of.era_year_or_related_iso(),
    }
}

impl Numbers {
    fn apply(self, pieces: &mut Pieces, year: YearInfo, month: u8, day: u8) {
        for (kind, text) in &mut pieces.0 {
            let (letter, number) = match *kind {
                "timeZoneName" => {
                    if let Some(name) = self.signs.apply(text) {
                        *text = name;
                    }
                    continue;
                }
                "year" => ('y', self::year(year)),
                "month" if text.chars().all(char::is_numeric) => ('M', i32::from(month)),
                "day" => ('d', i32::from(day)),
                "relatedYear" => {
                    *text = self.localized(text);
                    continue;
                }
                _ => continue,
            };
            if let Some(written) = self.numerals.zip(u32::try_from(number).ok()).and_then(|(numerals, number)| numerals.write(letter, number)) {
                *text = written;
            } else if *kind == "year" && matches!(year, YearInfo::Cyclic(_)) {
                let width = if text.chars().count() == 2 { 2 } else { 1 };
                *text = self.localized(&alloc::format!("{number:0width$}"));
            }
        }
    }

    fn localized(self, text: &str) -> String {
        text.chars().map(|c| c.to_digit(10).map_or(c, |digit| self.digits[digit as usize])).collect()
    }
}

macro_rules! writer {
    ($calendar:expr, $prefs:expr, $dates:expr, $numbers:expr, $pattern:expr) => {{
        let mut names = FixedCalendarDateTimeNames::try_new($prefs).ok()?;
        let segments = segments($dates, $pattern)?;
        for pattern in segments.iter().flat_map(Segment::patterns).flatten() {
            names.include_for_pattern(pattern).ok()?;
        }
        let has = |field: char| $pattern.fields().any(|(letter, _)| letter == field);
        Some(Box::new(Names { calendar: $calendar, known: names, segments, has_minute: has('m'), has_second: has('s'), numbers: $numbers }))
    }};
}

macro_rules! writers {
    ($($calendar:ty),+) => {
        $(impl Writer for Names<$calendar> {
            fn write(&self, moment: &Moment) -> Pieces {
                let Moment { at, is_steady } = moment;
                let at = ZonedDateTime { date: at.date.to_calendar(self.calendar), time: at.time, zone: at.zone };
                let write = |pattern: &DateTimePattern| Pieces::collect(&LossyWrap(self.known.with_pattern_unchecked(pattern).format(&at)), part);
                let mut out = Pieces::default();
                for segment in &self.segments {
                    match segment {
                        Segment::Fields(pattern) => out.extend(&write(pattern)),
                        Segment::FractionAlone(pattern) => write(pattern).0.iter().filter(|(kind, _)| *kind == FRACTIONAL_SECOND).for_each(|(kind, text)| out.push(kind, text)),
                        Segment::Zone { all_year, standard } => out.extend(&write(if *is_steady { standard } else { all_year })),
                        Segment::DayPeriod(periods) => {
                            let is_sharp = !(self.has_minute && at.time.minute.number() != 0) && !(self.has_second && at.time.second.number() != 0);
                            out.push(DAY_PERIOD, periods.name(usize::from(at.time.hour.number()), is_sharp).unwrap_or_default());
                        }
                    }
                }
                let mut pieces = finished(out);
                self.numbers.apply(&mut pieces, at.date.year().into(), at.date.month().ordinal, at.date.day_of_month().0);
                pieces
            }
        })+
    };
}

writers!(Gregorian, Buddhist, ChineseTraditional, Coptic, Ethiopian, Hebrew, Hijri<TabularAlgorithm>, Hijri<UmmAlQura>, Indian, Japanese, KoreanTraditional, Persian, Roc);

impl Segment {
    fn patterns(&self) -> [Option<&DateTimePattern>; 2] {
        match self {
            Self::Fields(pattern) | Self::FractionAlone(pattern) => [Some(pattern), None],
            Self::Zone { all_year, standard } => [Some(all_year), Some(standard)],
            Self::DayPeriod(_) => [None, None],
        }
    }
}

/// A pattern cut around what ICU4X does not write as asked
fn segments(dates: &Dates, pattern: &Pattern) -> Option<Vec<Segment>> {
    const LONG: usize = 4;
    let read = |tokens: Vec<Token>| DateTimePattern::try_from_pattern_str(&Pattern(tokens).to_string()).ok();
    let has_second = pattern.fields().any(|(letter, _)| letter == 's');
    let mut out = Vec::new();
    let mut plain = Vec::new();
    for token in &pattern.0 {
        let segment = match token {
            Token::Field(FRACTION, _) if !has_second => Some(Segment::FractionAlone(read(alloc::vec![Token::Field('s', 1), Token::Text(String::from(".")), token.clone()])?)),
            Token::Field('B', width) => match DayPeriods::new(dates, *width) {
                Some(periods) => Some(Segment::DayPeriod(Box::new(periods))),
                None => {
                    plain.push(Token::Field('a', *width));
                    continue;
                }
            },
            Token::Field('v', LONG) => Some(Segment::Zone { all_year: read(alloc::vec![token.clone()])?, standard: read(alloc::vec![Token::Field('z', LONG)])? }),
            _ => None,
        };
        let Some(segment) = segment else {
            plain.push(token.clone());
            continue;
        };
        if !plain.is_empty() {
            out.push(Segment::Fields(read(core::mem::take(&mut plain))?));
        }
        out.push(segment);
    }
    if !plain.is_empty() {
        out.push(Segment::Fields(read(plain)?));
    }
    Some(out)
}

fn part(parts: &[&Part]) -> &'static str {
    let Some(inner) = parts.iter().rev().find(|p| p.category == "datetime") else { return LITERAL };
    if inner.value == SECOND {
        match parts.last() {
            Some(p) if p.category == "decimal" && p.value == "fraction" => return FRACTIONAL_SECOND,
            Some(p) if p.category == "decimal" && p.value == "decimal" => return LITERAL,
            _ => {}
        }
    }
    inner.value
}

/// V8 writes a plain space where CLDR has a narrow one, for the sake of what reads dates back
fn finished(mut pieces: Pieces) -> Pieces {
    for (_, text) in &mut pieces.0 {
        if text.contains(NARROW_SPACE) {
            *text = text.replace(NARROW_SPACE, " ");
        }
    }
    pieces
}

#[derive(Clone, Copy)]
pub(super) struct Calendar {
    kind: AnyCalendarKind,
}

impl Calendar {
    pub(super) fn of(prefs: DateTimeFormatterPreferences) -> Self {
        let kind = AnyCalendarKind::try_new(CalendarPreferences::from(&prefs)).unwrap_or(AnyCalendarKind::Gregorian);
        Self { kind }
    }

    pub(super) fn name(self) -> &'static str {
        match self.kind {
            AnyCalendarKind::Buddhist => "buddhist",
            AnyCalendarKind::Chinese => "chinese",
            AnyCalendarKind::Coptic => "coptic",
            AnyCalendarKind::Dangi => "dangi",
            AnyCalendarKind::Ethiopian => "ethiopic",
            AnyCalendarKind::EthiopianAmeteAlem => "ethioaa",
            AnyCalendarKind::Hebrew => "hebrew",
            AnyCalendarKind::Indian => "indian",
            AnyCalendarKind::HijriTabularTypeIIFriday => "islamic-civil",
            AnyCalendarKind::HijriTabularTypeIIThursday => "islamic-tbla",
            AnyCalendarKind::HijriUmmAlQura => "islamic-umalqura",
            AnyCalendarKind::Iso => "iso8601",
            AnyCalendarKind::Japanese => "japanese",
            AnyCalendarKind::Persian => "persian",
            AnyCalendarKind::Roc => "roc",
            _ => "gregory",
        }
    }

    pub(super) fn writer(self, prefs: DateTimeFormatterPreferences, dates: &Dates, numbers: Numbers, pattern: &Pattern) -> Option<Box<dyn Writer>> {
        let tabular = |epoch| Hijri::new_tabular(TabularAlgorithmLeapYears::TypeII, epoch);
        Some(match self.kind {
            AnyCalendarKind::Buddhist => writer!(Buddhist, prefs, dates, numbers, pattern)?,
            AnyCalendarKind::Chinese => writer!(ChineseTraditional::new(), prefs, dates, numbers, pattern)?,
            AnyCalendarKind::Coptic => writer!(Coptic, prefs, dates, numbers, pattern)?,
            AnyCalendarKind::Dangi => writer!(KoreanTraditional::new(), prefs, dates, numbers, pattern)?,
            AnyCalendarKind::Ethiopian => writer!(Ethiopian::new_with_era_style(EthiopianEraStyle::AmeteMihret), prefs, dates, numbers, pattern)?,
            AnyCalendarKind::EthiopianAmeteAlem => writer!(Ethiopian::new_with_era_style(EthiopianEraStyle::AmeteAlem), prefs, dates, numbers, pattern)?,
            AnyCalendarKind::Hebrew => writer!(Hebrew, prefs, dates, numbers, pattern)?,
            AnyCalendarKind::Indian => writer!(Indian, prefs, dates, numbers, pattern)?,
            AnyCalendarKind::HijriTabularTypeIIFriday => writer!(tabular(TabularAlgorithmEpoch::Friday), prefs, dates, numbers, pattern)?,
            AnyCalendarKind::HijriTabularTypeIIThursday => writer!(tabular(TabularAlgorithmEpoch::Thursday), prefs, dates, numbers, pattern)?,
            AnyCalendarKind::HijriUmmAlQura => writer!(Hijri::new_umm_al_qura(), prefs, dates, numbers, pattern)?,
            AnyCalendarKind::Japanese => writer!(Japanese::new(), prefs, dates, numbers, pattern)?,
            AnyCalendarKind::Persian => writer!(Persian, prefs, dates, numbers, pattern)?,
            AnyCalendarKind::Roc => writer!(Roc, prefs, dates, numbers, pattern)?,
            _ => writer!(Gregorian, prefs, dates, numbers, pattern)?,
        })
    }

    /// The era, year, month and day of a moment, to tell two apart
    pub(super) fn date(self, moment: &Moment) -> (Option<u8>, i32, u8, u8) {
        let date = moment.at.date.to_calendar(AnyCalendar::new(self.kind));
        let era = match date.year() {
            YearInfo::Era(year) => year.era_index,
            _ => None,
        };
        (era, date.year().era_year_or_related_iso(), date.month().ordinal, date.day_of_month().0)
    }
}
