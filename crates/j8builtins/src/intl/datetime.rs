use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use fixed_decimal::Decimal;
use icu_calendar::Date;
use icu_calendar::types::RataDie;
use icu_datetime::DateTimeFormatterPreferences;
use icu_datetime::preferences::{CalendarAlgorithm, HourCycle, NumberingSystem};
use icu_decimal::options::{DecimalFormatterOptions, GroupingStrategy};
use icu_decimal::{DecimalFormatter, DecimalFormatterPreferences};
use icu_locale::LocaleExpander;
use icu_locale_core::extensions::unicode::{Key, Value as Keyword};
use icu_locale_core::{LanguageIdentifier, Locale};
use icu_provider::DataLocale;
use icu_time::zone::{UtcOffset, ZoneNameTimestamp};
use icu_time::{Time, ZonedDateTime};
use j8framework::{Error, ErrorKind, JsObject, ObjectKind, Scope, Value, ValueKind};
use writeable::Writeable;

use super::calendar::{Calendar, Moment, Numbers, Signs, Writer};
use super::cldr::{Cldr, Dates};
use super::interval::{Difference, Interval, Intervals};
use super::locale::{ExtKey, LocaleData, Options, Tags, choices};
use super::number::NumberFormat;
use super::numerals::Numerals;
use super::pattern::{Hour, Pattern, Patterns, Skeleton};
use super::service::{Hosted, LITERAL, Pieces, RangePieces, Service, Source, TARGET_SLOT};
use super::zone::Zone;
use crate::Args;
use crate::date::Civil;

choices! {
    Width { Narrow = "narrow", Short = "short", Long = "long" }
    Digits2 { Numeric = "numeric", TwoDigit = "2-digit" }
    MonthStyle { Numeric = "numeric", TwoDigit = "2-digit", Narrow = "narrow", Short = "short", Long = "long" }
    ZoneName { Short = "short", Long = "long", ShortOffset = "shortOffset", LongOffset = "longOffset", ShortGeneric = "shortGeneric", LongGeneric = "longGeneric" }
    Style { Full = "full", Long = "long", Medium = "medium", Short = "short" }
    Cycle { H11 = "h11", H12 = "h12", H23 = "h23", H24 = "h24" }
    FormatMatcher { Basic = "basic", BestFit = "best fit" }
}

const MS_PER_SECOND: f64 = 1000.0;
/// 1970-01-01 as a day of the calendar that counts from 0001-01-01
const EPOCH_DAY: i64 = 719_163;
const NS_PER_MS: u32 = 1_000_000;
const NOON: u8 = 12;
const KEPT_SLOT: usize = 0;
const MAX_TIME: f64 = 8.64e15;
const KEY_CALENDAR: usize = 0;
const KEY_CYCLE: usize = 1;
const KEY_NUMBERING: usize = 2;
const FRACTION_MAX: u32 = 3;
const CALENDARS: [&str; 16] =
    ["buddhist", "chinese", "coptic", "dangi", "ethioaa", "ethiopic", "gregory", "hebrew", "indian", "islamic-civil", "islamic-tbla", "islamic-umalqura", "iso8601", "japanese", "persian", "roc"];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Required {
    Date,
    Time,
    Any,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Defaults {
    Date,
    Time,
    All,
}

#[derive(Clone, Copy, Default)]
struct Components {
    weekday: Option<Width>,
    era: Option<Width>,
    year: Option<Digits2>,
    month: Option<MonthStyle>,
    day: Option<Digits2>,
    day_period: Option<Width>,
    hour: Option<Digits2>,
    minute: Option<Digits2>,
    second: Option<Digits2>,
    fraction: Option<u32>,
    zone_name: Option<ZoneName>,
}

impl Components {
    fn read<'scope>(a: &mut Scope<'scope, '_>, options: Options<'scope>) -> Result<Self, Error> {
        Ok(Self {
            weekday: options.choice(a, "weekday")?,
            era: options.choice(a, "era")?,
            year: options.choice(a, "year")?,
            month: options.choice(a, "month")?,
            day: options.choice(a, "day")?,
            day_period: options.choice(a, "dayPeriod")?,
            hour: options.choice(a, "hour")?,
            minute: options.choice(a, "minute")?,
            second: options.choice(a, "second")?,
            fraction: options.number(a, "fractionalSecondDigits", 1, FRACTION_MAX)?,
            zone_name: options.choice(a, "timeZoneName")?,
        })
    }

    fn any(&self) -> bool {
        self.has_date() || self.has_time() || self.era.is_some() || self.zone_name.is_some()
    }

    fn has_date(&self) -> bool {
        self.weekday.is_some() || self.year.is_some() || self.month.is_some() || self.day.is_some()
    }

    fn has_time(&self) -> bool {
        self.day_period.is_some() || self.hour.is_some() || self.minute.is_some() || self.second.is_some() || self.fraction.is_some()
    }

    fn defaults(&mut self, required: Required, defaults: Defaults) {
        let need = match required {
            Required::Date => !self.has_date(),
            Required::Time => !self.has_time(),
            Required::Any => !self.has_date() && !self.has_time(),
        };
        if need && matches!(defaults, Defaults::Date | Defaults::All) {
            (self.year, self.month, self.day) = (Some(Digits2::Numeric), Some(MonthStyle::Numeric), Some(Digits2::Numeric));
        }
        if need && matches!(defaults, Defaults::Time | Defaults::All) {
            (self.hour, self.minute, self.second) = (Some(Digits2::Numeric), Some(Digits2::Numeric), Some(Digits2::Numeric));
        }
    }

    /// The fields of a pattern that are asked for
    fn skeleton(&self, hour: char) -> Skeleton {
        let name = |width: Width| match width {
            Width::Narrow => 5,
            Width::Short => 3,
            Width::Long => 4,
        };
        let digits = |digits: Digits2| if digits == Digits2::TwoDigit { 2 } else { 1 };
        let month = |month: MonthStyle| match month {
            MonthStyle::Numeric => 1,
            MonthStyle::TwoDigit => 2,
            MonthStyle::Short => 3,
            MonthStyle::Long => 4,
            MonthStyle::Narrow => 5,
        };
        let fields = [
            self.weekday.map(|w| ('E', name(w))),
            self.era.map(|w| ('G', name(w))),
            self.year.map(|d| ('y', digits(d))),
            self.month.map(|m| ('M', month(m))),
            self.day.map(|d| ('d', digits(d))),
            self.day_period.map(|w| ('B', if w == Width::Short { 1 } else { name(w) })),
            self.hour.map(|d| (hour, digits(d))),
            self.minute.map(|d| ('m', digits(d))),
            self.second.map(|d| ('s', digits(d))),
            self.fraction.map(|f| ('S', usize::try_from(f).unwrap_or_default())),
            self.zone_name.map(ZoneName::field),
        ];
        Skeleton::of(fields.into_iter().flatten())
    }

    fn of(pattern: &Pattern) -> Self {
        let mut c = Self::default();
        for (letter, n) in pattern.fields() {
            let digits = if n >= 2 { Digits2::TwoDigit } else { Digits2::Numeric };
            let width = match n {
                4 => Width::Long,
                5 => Width::Narrow,
                _ => Width::Short,
            };
            match letter {
                // One letter is what a calendar has by itself, not what is asked for
                'G' => c.era = (n > 1).then_some(width),
                'y' | 'Y' | 'u' | 'r' => c.year = Some(if n == 2 { Digits2::TwoDigit } else { Digits2::Numeric }),
                'M' | 'L' => {
                    c.month = Some(match n {
                        1 => MonthStyle::Numeric,
                        2 => MonthStyle::TwoDigit,
                        3 => MonthStyle::Short,
                        4 => MonthStyle::Long,
                        _ => MonthStyle::Narrow,
                    });
                }
                'd' => c.day = Some(digits),
                'E' | 'c' | 'e' => c.weekday = Some(width),
                'B' => c.day_period = Some(width),
                'h' | 'H' | 'K' | 'k' => c.hour = Some(digits),
                'm' => c.minute = Some(digits),
                's' => c.second = Some(digits),
                'S' => c.fraction = u32::try_from(n).ok(),
                'z' => c.zone_name = Some(if n >= 4 { ZoneName::Long } else { ZoneName::Short }),
                'O' => c.zone_name = Some(if n >= 4 { ZoneName::LongOffset } else { ZoneName::ShortOffset }),
                'v' => c.zone_name = Some(if n >= 4 { ZoneName::LongGeneric } else { ZoneName::ShortGeneric }),
                _ => {}
            }
        }
        c
    }
}

impl ZoneName {
    fn field(self) -> (char, usize) {
        match self {
            Self::Short => ('z', 1),
            Self::Long => ('z', 4),
            Self::ShortOffset => ('O', 1),
            Self::LongOffset => ('O', 4),
            Self::ShortGeneric => ('v', 1),
            Self::LongGeneric => ('v', 4),
        }
    }
}

impl Cycle {
    fn letter(self) -> char {
        match self {
            Self::H11 => 'K',
            Self::H12 => 'h',
            Self::H23 | Self::H24 => 'H',
        }
    }
}

impl From<Cycle> for HourCycle {
    fn from(c: Cycle) -> Self {
        match c {
            Cycle::H11 => Self::H11,
            Cycle::H12 => Self::H12,
            Cycle::H23 | Cycle::H24 => Self::H23,
        }
    }
}

#[derive(Clone)]
struct Settings {
    locale: String,
    calendar: String,
    numbering_system: String,
    time_zone: String,
    cycle: Option<Cycle>,
    components: Components,
    date_style: Option<Style>,
    time_style: Option<Style>,
}

pub(crate) struct DateTimeFormat {
    writer: Box<dyn Writer>,
    /// Of one a method of a date keeps: the locale asked for, and those of the platform it was made with
    key: Option<[Option<String>; 3]>,
    numbers: Numbers,
    prefs: DateTimeFormatterPreferences,
    calendar: Calendar,
    /// The locale the patterns are of
    data: DataLocale,
    /// The fields of its pattern, and the letter of its hour
    skeleton: String,
    hour: char,
    zone: Zone,
    settings: Settings,
}

struct DateTimeData;

impl LocaleData for DateTimeData {
    const KEYS: &'static [ExtKey] = &[ExtKey::Calendar, ExtKey::HourCycle, ExtKey::Numbering];

    fn default_value(key: ExtKey, locale: &Locale) -> Option<String> {
        match key {
            ExtKey::Numbering => Some(NumberFormat::default_numbering(locale)),
            _ => None,
        }
    }

    fn supports(key: ExtKey, value: &str, _: &Locale) -> bool {
        match key {
            ExtKey::Calendar => CALENDARS.contains(&value),
            ExtKey::HourCycle => Cycle::try_from(value).is_ok(),
            ExtKey::Numbering => NumberFormat::numbering_systems().contains(&value),
            _ => false,
        }
    }
}

impl DateTimeFormat {
    pub(crate) fn calendars() -> &'static [&'static str] {
        &CALENDARS
    }

    pub(crate) fn new<'scope>(a: &mut Scope<'scope, '_>, locales: Value<'scope>, options: Value<'scope>, required: Required, defaults: Defaults) -> Result<Self, Error> {
        let requested = Tags::list(a, locales)?;
        let options = Options::coerce(a, options)?;
        options.matcher(a)?;
        let calendar = options.text(a, "calendar")?;
        let numbering = options.text(a, "numberingSystem")?;
        if calendar.iter().chain(numbering.iter()).any(|s| !NumberFormat::valid_numbering(s)) {
            return Err(a.throw(ErrorKind::Range, "Invalid calendar or numberingSystem"));
        }
        let hour12 = options.boolean(a, "hour12")?;
        let cycle_option: Option<Cycle> = options.choice(a, "hourCycle")?;
        let cycle_option = if hour12.is_some() { None } else { cycle_option.map(|c| String::from(c.name())) };
        let mut resolved = Tags::resolve::<DateTimeData>(a, &requested, &[calendar, cycle_option, numbering]);
        if hour12.is_some() {
            resolved.locale.extensions.unicode.keywords.remove(Key::from(ExtKey::HourCycle));
        }
        let zone_value = options.value(a, "timeZone")?;
        let zone = match zone_value.kind() {
            ValueKind::Undefined => Zone::host(a.platform.time_zone()),
            _ => {
                let name = a.to_string(zone_value)?;
                Zone::parse(name.as_str()).ok_or_else(|| a.throw(ErrorKind::Range, &alloc::format!("Invalid time zone specified: {}", name.as_str())))?
            }
        };
        let mut components = Components::read(a, options)?;
        options.choice::<FormatMatcher>(a, "formatMatcher")?;
        let date_style: Option<Style> = options.choice(a, "dateStyle")?;
        let time_style: Option<Style> = options.choice(a, "timeStyle")?;
        let styled = date_style.is_some() || time_style.is_some();
        if styled {
            if components.any() {
                return Err(a.throw(ErrorKind::Type, "Can't set option with dateStyle or timeStyle"));
            }
            if (required == Required::Date && time_style.is_some()) || (required == Required::Time && date_style.is_some()) {
                return Err(a.throw(ErrorKind::Type, "Invalid option for this method"));
            }
        } else {
            components.defaults(required, defaults);
        }
        let cycle = if hour12.is_some() { None } else { resolved.value(KEY_CYCLE).and_then(|c| Cycle::try_from(c).ok()) };
        let mut prefs = DateTimeFormatterPreferences::from(&Locale::from(resolved.locale.id.clone()));
        prefs.numbering_system = resolved.value(KEY_NUMBERING).and_then(|n| Keyword::try_from_str(n).ok()).and_then(|k| NumberingSystem::try_from(&k).ok());
        prefs.calendar_algorithm = resolved.value(KEY_CALENDAR).and_then(|c| Keyword::try_from_str(c).ok()).and_then(|k| CalendarAlgorithm::try_from(&k).ok());
        prefs.hour_cycle = match hour12 {
            Some(true) => Some(HourCycle::Clock12),
            Some(false) => Some(HourCycle::Clock24),
            None => cycle.map(HourCycle::from),
        };
        let id = resolved.locale.id.clone();
        let hour = match hour12 {
            Some(false) => 'H',
            Some(true) => {
                let is_from_zero = id.region.is_some_and(|region| region.as_str() == "JP");
                if is_from_zero { 'K' } else { 'h' }
            }
            None => cycle.unwrap_or_else(|| Cycle::of(&id)).letter(),
        };
        let kind = Calendar::of(prefs);
        let calendar = String::from(resolved.value(KEY_CALENDAR).unwrap_or_else(|| kind.name()));
        let numbering_system = String::from(resolved.value(KEY_NUMBERING).unwrap_or("latn"));
        let data = DataLocale::from(&id);
        let dates = Dates::load(&data, kind.name());
        let patterns = Patterns::new(&dates);
        let mut pattern = if styled { patterns.styled(date_style.map(Style::name), time_style.map(Style::name)) } else { patterns.best(&components.skeleton(hour), Hour::AsAsked) };
        let mut numbers =
            Numbers { numerals: date_style.and_then(|style| dates.get(&alloc::format!("numbers {}", style.name()))).and_then(Numerals::of), digits: digits_of(prefs), signs: Signs::of(&dates) };
        if styled && (hour12.is_some() || cycle.is_some()) && pattern.fields().any(|(letter, _)| matches!(letter, 'h' | 'H' | 'K' | 'k') && letter != hour) {
            let skeleton = Skeleton::of(Pattern::parse(&Intervals::skeleton(&pattern, hour)).fields());
            pattern = patterns.best(&skeleton, Hour::AsAsked);
            numbers.numerals = None;
        }
        pattern.set_hour(hour);
        let writer = kind.writer(prefs, &dates, numbers, &pattern).ok_or_else(|| a.throw(ErrorKind::Range, "Unsupported date-time format options"))?;
        let shown = Components::of(&pattern);
        let cycle = shown.hour.map(|_| match hour {
            'K' => Cycle::H11,
            'h' => Cycle::H12,
            _ if cycle == Some(Cycle::H24) => Cycle::H24,
            _ => Cycle::H23,
        });
        let shown = if styled { Components::default() } else { shown };
        let settings = Settings { locale: resolved.tag(), calendar, numbering_system, time_zone: zone.identifier(), cycle, components: shown, date_style, time_style };
        Ok(Self { writer, key: None, prefs, numbers, calendar: kind, data, skeleton: Intervals::skeleton(&pattern, hour), hour, zone, settings })
    }

    fn input(&self, t: f64) -> Option<Moment> {
        Moment::at(t, &self.zone)
    }

    pub(crate) fn pieces(&self, t: f64) -> Pieces {
        self.input(t).map_or_else(Pieces::default, |moment| self.writer.write(&moment))
    }

    /// The largest field in which two moments differ
    fn difference(&self, from: &Moment, to: &Moment) -> Option<Difference> {
        let (start, end) = (self.calendar.date(from), self.calendar.date(to));
        let (first, last) = (from.at.time, to.at.time);
        [
            (Difference::Era, start.0 != end.0),
            (Difference::Year, start.1 != end.1),
            (Difference::Month, start.2 != end.2),
            (Difference::Day, start.3 != end.3),
            (Difference::DayPeriod, (first.hour.number() < NOON) != (last.hour.number() < NOON)),
            (Difference::Hour, first.hour != last.hour),
            (Difference::Minute, first.minute != last.minute),
            (Difference::Second, first.second != last.second),
            (Difference::Fraction, first.subsecond != last.subsecond),
        ]
        .into_iter()
        .find_map(|(difference, is_there)| is_there.then_some(difference))
    }

    fn range(&self, start: f64, end: f64) -> Option<RangePieces> {
        let (from, to) = (self.input(start)?, self.input(end)?);
        let dates = Dates::load(&self.data, self.calendar.name());
        let write = |pattern: &Pattern, moment: &Moment| {
            let mut pattern = pattern.clone();
            pattern.set_hour(self.hour);
            Some(self.calendar.writer(self.prefs, &dates, Numbers { numerals: None, ..self.numbers }, &pattern)?.write(moment))
        };
        let patterns = Patterns::new(&dates);
        let intervals = Intervals::new(&dates, &patterns);
        let Some(difference) = self.difference(&from, &to) else { return Some(RangePieces::halves(self.pieces(start))) };
        let both = |pattern: &Pattern, out: &mut RangePieces| {
            for token in Pattern::slots(intervals.separator()) {
                match token {
                    Ok(0) => out.push_fields(Source::Start, write(pattern, &from)?),
                    Ok(_) => out.push_fields(Source::End, write(pattern, &to)?),
                    Err(text) => out.push(Source::Shared, &Pieces(alloc::vec![(LITERAL, String::from(text))])),
                }
            }
            Some(())
        };
        let mut out = RangePieces::default();
        match intervals.find(&self.skeleton, difference) {
            Interval::Same => return Some(RangePieces::halves(self.pieces(start))),
            Interval::Halves(first, second) => {
                let mut pieces = write(&first, &from)?;
                pieces.extend(&write(&second, &to)?);
                return Some(RangePieces::halves(pieces));
            }
            Interval::Whole(pattern) => both(&pattern, &mut out)?,
            Interval::Times { date, time } => {
                for token in Pattern::slots(intervals.glue()) {
                    match token {
                        Ok(0) => both(&time, &mut out)?,
                        Ok(_) => out.push(Source::Shared, &write(&date, &from)?),
                        Err(text) => out.push(Source::Shared, &Pieces(alloc::vec![(LITERAL, String::from(text))])),
                    }
                }
            }
        }
        Some(out)
    }

    pub(crate) fn format(&self, t: f64) -> String {
        self.pieces(t).text()
    }
}

impl Moment {
    /// The time value `t` where `zone` is
    fn at(t: f64, zone: &Zone) -> Option<Self> {
        let offset = zone.offset_seconds(t);
        let c = Civil::from(t + f64::from(offset) * MS_PER_SECOND);
        // Not from a year: ICU4X takes four digits of it, and a time value goes to the year 275760
        let date = Date::from_rata_die(RataDie::new(EPOCH_DAY + c.day), icu_calendar::Iso);
        let time = Time::try_new(c.hour, c.minute, c.second, u32::from(c.millisecond) * NS_PER_MS).ok()?;
        #[expect(clippy::cast_possible_truncation, reason = "time values are within ±8.64e15")]
        let seconds = j8framework::rounding::floor(t / MS_PER_SECOND) as i64;
        let info = zone.id().with_offset(UtcOffset::try_from_seconds(offset).ok()).with_zone_name_timestamp(ZoneNameTimestamp::from_epoch_seconds(seconds));
        Some(Self { at: ZonedDateTime { date, time, zone: info }, is_steady: zone.is_steady(t) })
    }
}

/// Writes days and times (in UTC, of the Gregorian calendar) as a locale does, in no realm: for what an embedder shows of
/// its own, such as the fields of a date control.
///
/// ```
/// let date = j8builtins::DateWriter::new("de", "yMMdd").unwrap();
/// let text: String = date.parts(0.0).into_iter().map(|(_, text)| text).collect();
/// assert_eq!(text, "01.01.1970");
/// ```
pub struct DateWriter(Box<dyn Writer>);

impl core::fmt::Debug for DateWriter {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("DateWriter")
    }
}

impl DateWriter {
    /// `skeleton` has the fields wanted, by the letters of CLDR and as wide as they are to be: `yMMdd`, `yMMMM`, `jjmm` (`j`
    /// is the hour as the locale counts it). `None` for what is no language tag, or a skeleton without a field.
    #[must_use]
    pub fn new(locale: &str, skeleton: &str) -> Option<Self> {
        let id = Locale::try_from_str(locale).ok()?.id;
        let hour = Cycle::of(&id).letter();
        let asked: String = skeleton.chars().map(|letter| if letter == 'j' { hour } else { letter }).collect();
        let hour = asked.chars().find(|letter| matches!(letter, 'h' | 'H' | 'K' | 'k')).unwrap_or(hour);
        let mut prefs = DateTimeFormatterPreferences::from(&Locale::from(id.clone()));
        prefs.calendar_algorithm = Some(CalendarAlgorithm::Gregory);
        prefs.hour_cycle = Some(if matches!(hour, 'h' | 'K') { HourCycle::Clock12 } else { HourCycle::Clock24 });
        let kind = Calendar::of(prefs);
        let dates = Dates::load(&DataLocale::from(&id), kind.name());
        let mut pattern = Patterns::new(&dates).best(&Skeleton::read(&asked), Hour::AsAsked);
        pattern.fields().next()?;
        pattern.set_hour(hour);
        let numbers = Numbers { numerals: None, digits: digits_of(prefs), signs: Signs::of(&dates) };
        kind.writer(prefs, &dates, numbers, &pattern).map(Self)
    }

    /// The time value `t` as `Intl.DateTimeFormat.prototype.formatToParts` gives it: the types of the parts and their text
    #[must_use]
    pub fn parts(&self, t: f64) -> Vec<(&'static str, String)> {
        if libm::fabs(t) > MAX_TIME || t.is_nan() {
            return Vec::new();
        }
        Moment::at(t, &Zone::Utc).map_or_else(Vec::new, |moment| self.0.write(&moment).0)
    }
}

impl Settings {
    fn resolved<'scope>(&self, a: &mut Scope<'scope, '_>) -> Result<Value<'scope>, Error> {
        let o = a.object();
        let text = |a: &mut Scope<'scope, '_>, s: &str| -> Value<'scope> { a.string(s).into() };
        let mut fields: Vec<(&str, Value<'scope>)> =
            alloc::vec![("locale", text(a, &self.locale)), ("calendar", text(a, &self.calendar)), ("numberingSystem", text(a, &self.numbering_system)), ("timeZone", text(a, &self.time_zone)),];
        if let Some(c) = self.cycle {
            fields.push(("hourCycle", text(a, c.name())));
            fields.push(("hour12", matches!(c, Cycle::H11 | Cycle::H12).into()));
        }
        let c = &self.components;
        let named: [(&str, Option<&str>); 9] = [
            ("weekday", c.weekday.map(Width::name)),
            ("era", c.era.map(Width::name)),
            ("year", c.year.map(Digits2::name)),
            ("month", c.month.map(MonthStyle::name)),
            ("day", c.day.map(Digits2::name)),
            ("dayPeriod", c.day_period.map(Width::name)),
            ("hour", c.hour.map(Digits2::name)),
            ("minute", c.minute.map(Digits2::name)),
            ("second", c.second.map(Digits2::name)),
        ];
        for (k, v) in named {
            if let Some(v) = v {
                fields.push((k, text(a, v)));
            }
        }
        if let Some(f) = c.fraction {
            fields.push(("fractionalSecondDigits", f64::from(f).into()));
        }
        if let Some(z) = c.zone_name {
            fields.push(("timeZoneName", text(a, z.name())));
        }
        if let Some(d) = self.date_style {
            fields.push(("dateStyle", text(a, d.name())));
        }
        if let Some(t) = self.time_style {
            fields.push(("timeStyle", text(a, t.name())));
        }
        for (k, v) in fields {
            Tags::put(a, o, k, v)?;
        }
        Ok(o.into())
    }
}

pub(crate) struct DateTimeFormats;

impl DateTimeFormats {
    pub(crate) fn construct<'scope>(a: &mut Scope<'scope, '_>, ctor: JsObject<'scope>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let proto = Hosted::proto(a, ctor, this);
        let dtf = DateTimeFormat::new(a, args.at(0), args.at(1), Required::Any, Defaults::Date)?;
        Ok(Hosted::alloc(a, Service::DateTime(Box::new(dtf)), proto).into())
    }

    fn with<'scope, R>(a: &Scope<'scope, '_>, this: Value<'scope>, method: &str, f: impl FnOnce(&DateTimeFormat) -> R) -> Result<R, Error> {
        Hosted::with(a, this, |h| match &h.service {
            Service::DateTime(d) => Some(f(d)),
            _ => None,
        })
        .ok_or_else(|| Hosted::incompatible(a, method))
    }

    fn time<'scope>(a: &mut Scope<'scope, '_>, date: Value<'scope>) -> Result<f64, Error> {
        let t = match date.kind() {
            ValueKind::Undefined => {
                #[expect(clippy::cast_precision_loss, reason = "millisecond count is far below 2^53")]
                let now = a.platform.wall_clock().as_millis() as f64;
                now
            }
            _ => a.to_number(date)?,
        };
        Self::clip(a, t)
    }

    fn clip(a: &Scope<'_, '_>, t: f64) -> Result<f64, Error> {
        if !t.is_finite() || t.abs() > MAX_TIME {
            return Err(a.throw(ErrorKind::Range, "Invalid time value"));
        }
        Ok(j8framework::rounding::trunc(t) + 0.0)
    }

    fn format_bound<'scope>(a: &mut Scope<'scope, '_>, f: JsObject<'scope>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let target = Hosted::slot(f, TARGET_SLOT).unwrap_or_default();
        let t = Self::time(a, args.at(0))?;
        let s = Self::with(a, target, "format", |d| d.format(t))?;
        Ok(a.string(&s).into())
    }

    pub(crate) fn format<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::with(a, this, "get Intl.DateTimeFormat.prototype.format", |_| ())?;
        Hosted::bound(a, this, Self::format_bound, 1).map(Value::from).ok_or_else(|| Hosted::incompatible(a, "format"))
    }

    pub(crate) fn format_to_parts<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::with(a, this, "Intl.DateTimeFormat.prototype.formatToParts", |_| ())?;
        let t = Self::time(a, args.at(0))?;
        let pieces = Self::with(a, this, "formatToParts", |d| d.pieces(t))?;
        pieces.array(a)
    }

    fn range<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>], method: &str) -> Result<RangePieces, Error> {
        Self::with(a, this, method, |_| ())?;
        if [args.at(0), args.at(1)].iter().any(|v| matches!(v.kind(), ValueKind::Undefined)) {
            return Err(a.throw(ErrorKind::Type, "Invalid time value"));
        }
        let start = a.to_number(args.at(0))?;
        let end = a.to_number(args.at(1))?;
        let (start, end) = (Self::clip(a, start)?, Self::clip(a, end)?);
        Self::with(a, this, method, |d| d.range(start, end))?.ok_or_else(|| a.throw(ErrorKind::Range, "Unsupported date-time format options"))
    }

    pub(crate) fn format_range<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let range = Self::range(a, this, args, "Intl.DateTimeFormat.prototype.formatRange")?;
        Ok(a.string(&range.text()).into())
    }

    pub(crate) fn format_range_to_parts<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::range(a, this, args, "Intl.DateTimeFormat.prototype.formatRangeToParts")?.array(a)
    }

    pub(crate) fn resolved_options<'scope>(a: &mut Scope<'scope, '_>, this: Value<'scope>, _: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let settings = Self::with(a, this, "Intl.DateTimeFormat.prototype.resolvedOptions", |d| d.settings.clone())?;
        settings.resolved(a)
    }

    pub(crate) fn supported_locales_of<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Tags::supported(a, args.at(0), args.at(1))
    }

    fn this_time<'scope>(a: &Scope<'scope, '_>, this: Value<'scope>) -> Result<f64, Error> {
        match this.as_object().map(|o| match o.borrow().kind {
            ObjectKind::Date(t) => Some(t),
            _ => None,
        }) {
            Some(Some(t)) => Ok(t),
            _ => Err(a.throw(ErrorKind::Type, "this is not a Date object.")),
        }
    }

    /// What `f`, one of the methods of a date, writes without options: it keeps the format it had last for that
    fn date_text<'scope>(a: &mut Scope<'scope, '_>, f: JsObject<'scope>, this: Value<'scope>, args: &[Value<'scope>], required: Required, defaults: Defaults) -> Result<Value<'scope>, Error> {
        let t = Self::this_time(a, this)?;
        if t.is_nan() {
            return Ok(a.string("Invalid Date").into());
        }
        let locale = match args.at(0).kind() {
            ValueKind::Undefined => Some(None),
            ValueKind::String(locale) => Some(Some(String::from(locale.as_str()))),
            _ => None,
        };
        let key = locale.filter(|_| matches!(args.at(1).kind(), ValueKind::Undefined)).map(|locale| [locale, a.platform.locale(), a.platform.time_zone()]);
        if let Some(key) = &key {
            let kept = Hosted::slot(f, KEPT_SLOT).unwrap_or_default();
            let text = Hosted::with(a, kept, |hosted| match &hosted.service {
                Service::DateTime(kept) if kept.key.as_ref() == Some(key) => Some(kept.format(t)),
                _ => None,
            });
            if let Some(text) = text {
                return Ok(a.string(&text).into());
            }
        }
        let mut made = DateTimeFormat::new(a, args.at(0), args.at(1), required, defaults)?;
        let text = a.string(&made.format(t));
        if key.is_some() {
            made.key = key;
            let made = Hosted::alloc(a, Service::DateTime(Box::new(made)), a.context.object_proto);
            if let ObjectKind::NativeClosure(closure) = &mut f.borrow_mut(a.mc).kind {
                closure.slots[KEPT_SLOT] = made.into();
            }
        }
        Ok(text.into())
    }

    pub(super) fn to_locale_string<'scope>(a: &mut Scope<'scope, '_>, f: JsObject<'scope>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::date_text(a, f, this, args, Required::Any, Defaults::All)
    }

    pub(super) fn to_locale_date_string<'scope>(a: &mut Scope<'scope, '_>, f: JsObject<'scope>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::date_text(a, f, this, args, Required::Date, Defaults::Date)
    }

    pub(super) fn to_locale_time_string<'scope>(a: &mut Scope<'scope, '_>, f: JsObject<'scope>, this: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Self::date_text(a, f, this, args, Required::Time, Defaults::Time)
    }
}

/// The digits of the numbering system of a locale
fn digits_of(prefs: DateTimeFormatterPreferences) -> [char; 10] {
    let formatter = DecimalFormatter::try_new(DecimalFormatterPreferences::from(&prefs), DecimalFormatterOptions::from(GroupingStrategy::Never)).ok();
    ['0', '1', '2', '3', '4', '5', '6', '7', '8', '9'].map(|latin| {
        let digit = Decimal::from(latin.to_digit(10).unwrap_or_default());
        formatter.as_ref().and_then(|f| f.format(&digit).write_to_string().chars().next()).unwrap_or(latin)
    })
}

impl Cycle {
    /// How the hours are counted where the language is spoken
    pub(crate) fn of(id: &LanguageIdentifier) -> Self {
        let mut full = id.clone();
        if full.region.is_none() {
            LocaleExpander::new_extended().maximize(&mut full);
        }
        let is_12 = full.region.is_some_and(|region| Cldr::is_12_hours(full.language.as_str(), region.as_str()));
        if is_12 { Self::H12 } else { Self::H23 }
    }
}
