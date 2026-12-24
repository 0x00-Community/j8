//! What `Intl` needs of CLDR and ICU4X has no data for: the names of units, and how a locale
//! writes `NaN`, a range, "approximately", a percentage, an exponent and a qualified name. `scripts/intl/cldr.py` writes the file and
//! documents its layout.

use icu_locale::fallback::LocaleFallbacker;
use icu_provider::DataLocale;

const TABLE: &[u8] = include_bytes!("cldr.bin");
const HEADER: usize = 6;
const LOCALE_NAME: usize = 16;
const LOCALE: usize = LOCALE_NAME + 4;
const ROW: usize = 3;
const VALUE: usize = 4;
const LATIN: &str = "latn";
const FORM_SEPARATOR: char = '\u{1f}';

fn short(at: usize) -> usize {
    usize::from(u16::from_le_bytes([TABLE[at], TABLE[at + 1]]))
}

fn long(at: usize) -> usize {
    short(at) | short(at + 2) << 16
}

struct Layout {
    names: usize,
    locales: usize,
    locale_count: usize,
    rows: usize,
    values: usize,
    texts: usize,
}

impl Layout {
    fn read() -> Self {
        let (names, locale_count, value_count) = (short(0), short(2), short(4));
        let locales = HEADER + TABLE[HEADER..].iter().enumerate().filter(|(_, b)| **b == 0).nth(names - 1).map_or(0, |(i, _)| i + 1);
        let rows = locales + locale_count * LOCALE;
        let values = rows + long(rows - VALUE) * ROW;
        Self { names, locales, locale_count, rows, values, texts: values + value_count * VALUE }
    }

    fn name(&self, name: &str) -> Option<u8> {
        TABLE[HEADER..self.locales].split(|b| *b == 0).take(self.names).position(|n| n == name.as_bytes()).and_then(|i| u8::try_from(i).ok())
    }

    fn locale(&self, i: usize) -> &'static [u8] {
        let at = self.locales + i * LOCALE;
        let name = &TABLE[at..at + LOCALE_NAME];
        &name[..name.iter().position(|b| *b == 0).unwrap_or(LOCALE_NAME)]
    }

    fn end(&self, i: usize) -> usize {
        long(self.locales + i * LOCALE + LOCALE_NAME)
    }

    fn row(&self, locale: &str, name: u8) -> Option<&'static str> {
        let i = Self::search(0, self.locale_count, |i| self.locale(i).cmp(locale.as_bytes()))?;
        let start = if i == 0 { 0 } else { self.end(i - 1) };
        let row = Self::search(start, self.end(i), |r| TABLE[self.rows + r * ROW].cmp(&name))?;
        Some(self.value(short(self.rows + row * ROW + 1)))
    }

    fn value(&self, i: usize) -> &'static str {
        let start = if i == 0 { 0 } else { long(self.values + (i - 1) * VALUE) };
        let text = &TABLE[self.texts + start..self.texts + long(self.values + i * VALUE)];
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
    fn find(locale: &DataLocale, name: &str) -> Option<&'static str> {
        let table = Layout::read();
        let name = table.name(name)?;
        let fallbacker = LocaleFallbacker::new();
        let mut chain = fallbacker.for_config(icu_locale::fallback::LocaleFallbackConfig::default()).fallback_for(*locale);
        while !chain.get().is_unknown() {
            let at = alloc::string::ToString::to_string(chain.get());
            if let Some(found) = table.row(&at, name) {
                return Some(found);
            }
            chain.step();
        }
        None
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
