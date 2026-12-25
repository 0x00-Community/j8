//! What `Intl` needs of CLDR and ICU4X has no data for: the names of units, and how a locale
//! writes `NaN`, a range, "approximately", a percentage, an exponent and a qualified name, and the
//! patterns of its dates. `scripts/intl/cldr.py` writes the files and documents their layout.

use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

use icu_locale::fallback::LocaleFallbacker;
use icu_provider::DataLocale;

const HEADER: usize = 6;
const NAME: usize = 2;
const LOCALE_NAME: usize = 16;
const LOCALE: usize = LOCALE_NAME + 4;
const ROW: usize = 4;
const VALUE: usize = 4;
const LATIN: &str = "latn";
const ROOT: &str = "und";
const FORM_SEPARATOR: char = '\u{1f}';

/// One of the files, and where the parts of it are
struct Table {
    bytes: &'static [u8],
    names: usize,
    locales: usize,
    locale_count: usize,
    rows: usize,
    values: usize,
    name_texts: usize,
    texts: usize,
}

impl Table {
    fn units() -> Self {
        Self::read(include_bytes!("cldr.bin"))
    }

    fn dates() -> Self {
        Self::read(include_bytes!("dates.bin"))
    }

    fn read(bytes: &'static [u8]) -> Self {
        let mut table = Self { bytes, names: 0, locales: 0, locale_count: 0, rows: 0, values: 0, name_texts: 0, texts: 0 };
        (table.names, table.locale_count) = (table.short(0), table.short(2));
        table.locales = HEADER + table.names * NAME;
        table.rows = table.locales + table.locale_count * LOCALE;
        table.values = table.rows + table.long(table.rows - VALUE) * ROW;
        table.name_texts = table.values + table.short(4) * VALUE;
        table.texts = table.name_texts + table.short(table.locales - NAME);
        table
    }

    fn short(&self, at: usize) -> usize {
        usize::from(u16::from_le_bytes([self.bytes[at], self.bytes[at + 1]]))
    }

    fn long(&self, at: usize) -> usize {
        self.short(at) | self.short(at + 2) << 16
    }

    fn name_bytes(&self, i: usize) -> &'static [u8] {
        let start = if i == 0 { 0 } else { self.short(HEADER + (i - 1) * NAME) };
        &self.bytes[self.name_texts + start..self.name_texts + self.short(HEADER + i * NAME)]
    }

    fn name(&self, i: usize) -> &'static str {
        core::str::from_utf8(self.name_bytes(i)).unwrap_or_default()
    }

    /// Where a name is, that of `parts` one after the other
    fn named(&self, parts: &[&str]) -> Option<usize> {
        Self::search(0, self.names, |i| self.name_bytes(i).iter().cmp(parts.iter().flat_map(|part| part.as_bytes())))
    }

    /// The names that start with `prefix`
    fn starting(&self, prefix: &str) -> Range<usize> {
        let first = |is_past: fn(core::cmp::Ordering) -> bool| {
            let (mut low, mut high) = (0, self.names);
            while low < high {
                let middle = low.midpoint(high);
                let name = self.name_bytes(middle);
                if is_past(name[..name.len().min(prefix.len())].cmp(prefix.as_bytes())) { high = middle } else { low = middle + 1 }
            }
            low
        };
        first(core::cmp::Ordering::is_ge)..first(core::cmp::Ordering::is_gt)
    }

    fn locale(&self, i: usize) -> &'static [u8] {
        let at = self.locales + i * LOCALE;
        let name = &self.bytes[at..at + LOCALE_NAME];
        &name[..name.iter().position(|b| *b == 0).unwrap_or(LOCALE_NAME)]
    }

    fn end(&self, i: usize) -> usize {
        self.long(self.locales + i * LOCALE + LOCALE_NAME)
    }

    /// The rows of a locale
    fn rows_of(&self, locale: &str) -> Option<Range<usize>> {
        let i = Self::search(0, self.locale_count, |i| self.locale(i).cmp(locale.as_bytes()))?;
        Some(if i == 0 { 0 } else { self.end(i - 1) }..self.end(i))
    }

    /// The value of the name in `rows`
    fn row(&self, rows: &Range<usize>, name: usize) -> Option<&'static str> {
        let row = Self::search(rows.start, rows.end, |row| self.short(self.rows + row * ROW).cmp(&name))?;
        Some(self.value(self.short(self.rows + row * ROW + 2)))
    }

    /// The rows of the names in `names`, among `rows`
    fn rows_within(&self, rows: &Range<usize>, names: &Range<usize>) -> impl Iterator<Item = (usize, usize)> {
        let (mut low, mut high) = (rows.start, rows.end);
        while low < high {
            let middle = low.midpoint(high);
            if self.short(self.rows + middle * ROW) < names.start { low = middle + 1 } else { high = middle }
        }
        (low..rows.end).map(|row| (self.short(self.rows + row * ROW), self.short(self.rows + row * ROW + 2))).take_while(|(name, _)| *name < names.end)
    }

    fn value(&self, i: usize) -> &'static str {
        let start = if i == 0 { 0 } else { self.long(self.values + (i - 1) * VALUE) };
        let text = &self.bytes[self.texts + start..self.texts + self.long(self.values + i * VALUE)];
        core::str::from_utf8(text).unwrap_or_default()
    }

    fn search(mut low: usize, mut high: usize, order: impl Fn(usize) -> core::cmp::Ordering) -> Option<usize> {
        while low < high {
            let middle = low.midpoint(high);
            match order(middle) {
                core::cmp::Ordering::Less => low = middle + 1,
                core::cmp::Ordering::Greater => high = middle,
                core::cmp::Ordering::Equal => return Some(middle),
            }
        }
        None
    }
}

/// What a calendar of a locale has of the patterns of dates and times (see `scripts/intl/cldr.py`)
pub(super) struct Dates {
    table: Table,
    /// The rows of the locale and of those it falls back to
    chain: Vec<Range<usize>>,
    calendar: &'static str,
    /// The calendar it takes what it has none of its own of from
    base: Option<&'static str>,
}

impl Dates {
    pub(super) fn load(locale: &DataLocale, calendar: &'static str) -> Self {
        let table = Table::dates();
        let mut chain: Vec<Range<usize>> = Cldr::chain(locale).iter().filter_map(|name| table.rows_of(name)).collect();
        chain.extend(table.rows_of(ROOT));
        let calendar = if calendar.starts_with("islamic") {
            "islamic"
        } else if calendar == "iso8601" {
            "gregory"
        } else {
            calendar
        };
        let base = match calendar {
            "gregory" | "chinese" => None,
            "dangi" => Some("chinese"),
            _ => Some("generic"),
        };
        Self { table, chain, calendar, base }
    }

    fn value(&self, name: &[&str]) -> Option<&'static str> {
        let name = self.table.named(name)?;
        self.chain.iter().find_map(|rows| self.table.row(rows, name))
    }

    /// Without regard to the calendar: `append Day`, `field day`
    pub(super) fn common(&self, name: &str) -> &'static str {
        self.value(&[name]).unwrap_or_default()
    }

    pub(super) fn get(&self, name: &str) -> Option<&'static str> {
        self.value(&[self.calendar, " ", name]).or_else(|| self.value(&[self.base?, " ", name]))
    }

    /// The names of the calendar's rows that `is_wanted`, sorted, with their values
    pub(super) fn all(&self, is_wanted: impl Fn(&str) -> bool) -> Vec<(&'static str, &'static str)> {
        let mut out: Vec<(&'static str, &'static str)> = Vec::new();
        for calendar in [Some(self.calendar), self.base].into_iter().flatten() {
            let prefix = alloc::format!("{calendar} ");
            let names = self.table.starting(&prefix);
            let mut values = alloc::vec![None; names.len()];
            for (name, value) in self.chain.iter().flat_map(|rows| self.table.rows_within(rows, &names)) {
                values[name - names.start].get_or_insert(value);
            }
            let own = out.len();
            for (name, value) in names.zip(values) {
                let name = &self.table.name(name)[prefix.len()..];
                if let Some(value) = value.filter(|_| is_wanted(name) && out[..own].binary_search_by_key(&name, |(there, _)| there).is_err()) {
                    out.push((name, self.table.value(value)));
                }
            }
        }
        if self.base.is_some() {
            out.sort_unstable();
        }
        out
    }
}

/// The patterns of a unit by plural category; `{0}` is the number.
#[derive(Clone, Copy)]
pub(super) struct Forms(&'static str);

impl Forms {
    const OTHER: char = 'x';
    const PER: char = 'p';

    fn form(self, letter: char) -> Option<&'static str> {
        self.0.split(FORM_SEPARATOR).find_map(|f| f.strip_prefix(letter))
    }

    pub(super) fn plural(self, category: icu_plurals::PluralCategory) -> &'static str {
        use icu_plurals::PluralCategory as P;
        let letter = match category {
            P::Zero => 'z',
            P::One => 'o',
            P::Two => 't',
            P::Few => 'f',
            P::Many => 'm',
            P::Other => Self::OTHER,
        };
        self.form(letter).or_else(|| self.form(Self::OTHER)).unwrap_or_default()
    }

    /// "{0} per hour", where the locale has a phrase for it
    pub(super) fn per(self) -> Option<&'static str> {
        self.form(Self::PER)
    }
}

pub(super) struct Cldr;

impl Cldr {
    /// The locale and those it falls back to, without the root
    fn chain(locale: &DataLocale) -> Vec<String> {
        let fallbacker = LocaleFallbacker::new();
        let mut chain = fallbacker.for_config(icu_locale::fallback::LocaleFallbackConfig::default()).fallback_for(*locale);
        let mut out = Vec::new();
        while !chain.get().is_unknown() {
            out.push(alloc::string::ToString::to_string(chain.get()));
            chain.step();
        }
        out
    }

    /// Whether the hours are counted to 12 in the region by those who speak the language
    pub(super) fn is_12_hours(language: &str, region: &str) -> bool {
        let table = Table::dates();
        let Some(rows) = table.rows_of(ROOT) else { return false };
        let has = |name: &str, place: &str| table.named(&[name]).and_then(|name| table.row(&rows, name)).is_some_and(|places| places.split(' ').any(|there| there == place));
        let both = alloc::format!("{language}-{region}");
        has("hours 12", &both) || (has("hours 12", region) && !has("hours 24", &both))
    }

    fn find(locale: &DataLocale, name: &str) -> Option<&'static str> {
        let table = Table::units();
        let name = table.named(&[name])?;
        Self::chain(locale).iter().filter_map(|at| table.rows_of(at)).find_map(|rows| table.row(&rows, name))
    }

    pub(super) fn unit(locale: &DataLocale, width: &str, unit: &str) -> Option<Forms> {
        Self::find(locale, &alloc::format!("{width}-{unit}")).map(Forms)
    }

    fn symbol(locale: &DataLocale, name: &str, numbering_system: &str) -> Option<&'static str> {
        Self::find(locale, &alloc::format!("{name}-{numbering_system}")).or_else(|| Self::find(locale, &alloc::format!("{name}-{LATIN}")))
    }

    pub(super) fn nan(locale: &DataLocale, numbering_system: &str) -> &'static str {
        Self::symbol(locale, "nan", numbering_system).unwrap_or("NaN")
    }

    pub(super) fn range(locale: &DataLocale, numbering_system: &str) -> &'static str {
        Self::symbol(locale, "range", numbering_system).unwrap_or("{0}–{1}")
    }

    pub(super) fn approximately(locale: &DataLocale, numbering_system: &str) -> &'static str {
        Self::symbol(locale, "approx", numbering_system).unwrap_or("~")
    }

    /// The pattern of a percentage, and the one of a negative percentage after a `;`
    pub(super) fn percent(locale: &DataLocale, numbering_system: &str) -> &'static str {
        Self::symbol(locale, "percent", numbering_system).unwrap_or("{0}%")
    }

    pub(super) fn exponent(locale: &DataLocale, numbering_system: &str) -> &'static str {
        Self::symbol(locale, "exponent", numbering_system).unwrap_or("E")
    }

    /// Whether the symbol of a currency is its code in this locale
    pub(super) fn is_code(locale: &DataLocale, currency: &str) -> bool {
        Self::find(locale, "codes").is_some_and(|codes| codes.split(' ').any(|c| c == currency))
    }

    /// "Chinese (Traditional, Taiwan)": the pattern of the whole and the one between two qualifiers
    pub(super) fn qualified(locale: &DataLocale) -> (&'static str, &'static str) {
        (Self::find(locale, "names-pattern").unwrap_or("{0} ({1})"), Self::find(locale, "names-separator").unwrap_or("{0}, {1}"))
    }
}
