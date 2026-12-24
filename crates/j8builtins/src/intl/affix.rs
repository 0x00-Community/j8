//! What stands around the digits of a formatted number: the sign, the currency, the percent sign
//! and the unit.

use alloc::string::String;

use icu_experimental::dimension::currency::CurrencyType;
use icu_experimental::dimension::provider::currency::essentials::CurrencyEssentialsV1;
use icu_experimental::dimension::provider::currency::extended::CurrencyExtendedDataV1;
use icu_experimental::dimension::provider::currency::no_currency::CurrencyPatternsNoCurrencyV1;
use icu_experimental::dimension::provider::currency::patterns::CurrencyPatternsDataV1;
use icu_experimental::dimension::provider::currency::symbols::CurrencySymbolsV1;
use icu_experimental::provider::Baked;
use icu_locale_core::Locale;
use icu_plurals::{PluralCategory, PluralOperands, PluralRules, PluralRulesOptions, PluralRulesWithRanges};
use icu_provider::prelude::*;

use super::cldr::{Cldr, Forms};
use super::plural::Plurals;
use super::service::{LITERAL, Pieces};

/// Stands for the number in a pattern filled in
const NUMBER: char = '\u{0}';
const NUMBER_MARK: &str = "\u{0}";
/// Stands for the currency there
const OTHER: char = '\u{1}';
const OTHER_MARK: &str = "\u{1}";
const MINUS_SIGNS: [char; 2] = ['-', '−'];
const FIRST_SLOT: &str = "{0}";
const SECOND_SLOT: &str = "{1}";
const CURRENCY: &str = "currency";
const UNIT: &str = "unit";
const PERCENT_UNIT: &str = "percent";
const PERCENT_SIGN: &str = "percentSign";
const PER: &str = "per";
const SAMPLES: u8 = 21;

macro_rules! filled {
    ($pattern:expr) => {
        $pattern.interpolate_to_string((NUMBER_MARK, OTHER_MARK))
    };
}

/// The text before a number and the text after it. One hour is a word of its own in Arabic, and
/// `alone` says that it stands instead of the number
#[derive(Default, PartialEq, Eq)]
pub(super) struct Around {
    pub(super) before: Pieces,
    pub(super) after: Pieces,
    pub(super) alone: bool,
}

impl Around {
    fn read(pattern: &str, kind: &'static str, other: &Pieces, minus: Option<&Pieces>) -> Self {
        let mut out = Self::default();
        let mut side = &mut out.before;
        let mut rest = pattern;
        while let Some((at, c)) = rest.char_indices().find(|(_, c)| matches!(*c, NUMBER | OTHER) || (minus.is_some() && MINUS_SIGNS.contains(c))) {
            let mark = minus.filter(|_| MINUS_SIGNS.contains(&c));
            side.affix(kind, mark.map_or(&rest[..at], |m| Self::undirected(&rest[..at], m)));
            match c {
                NUMBER => side = &mut out.after,
                OTHER => side.extend(other),
                _ => side.extend(minus.unwrap_or(other)),
            }
            rest = &rest[at + c.len_utf8()..];
        }
        side.affix(kind, rest);
        out
    }

    /// The direction mark of a minus sign is there twice: in the pattern and in the sign itself
    fn undirected<'t>(text: &'t str, sign: &Pieces) -> &'t str {
        sign.0.iter().find(|(kind, _)| *kind == LITERAL).and_then(|(_, mark)| text.strip_suffix(mark.as_str())).unwrap_or(text)
    }

    fn unit(pattern: &str) -> Self {
        let mut out = Self { alone: !pattern.contains(FIRST_SLOT), ..Self::default() };
        let (before, after) = pattern.split_once(FIRST_SLOT).unwrap_or((pattern, ""));
        out.before.affix(UNIT, before);
        out.after.affix(UNIT, after);
        out
    }

    pub(super) fn around(&self, inner: &Self) -> Self {
        let mut out = Self::default();
        out.before.extend(&self.before);
        out.before.extend(&inner.before);
        out.after.extend(&inner.after);
        out.after.extend(&self.after);
        out
    }

    pub(super) fn wrap(&self, inside: &Pieces) -> Pieces {
        let mut out = Pieces::default();
        out.extend(&self.before);
        if !self.alone {
            out.extend(inside);
        }
        out.extend(&self.after);
        out
    }

    pub(super) fn chars(&self) -> usize {
        self.before.0.iter().chain(&self.after.0).map(|(_, t)| t.chars().count()).sum()
    }
}

/// How many: a number, or a range of them. `None` is `NaN` or an infinity
#[derive(Clone, Copy)]
pub(super) enum Quantity {
    One(Option<PluralOperands>),
    Range(Option<PluralOperands>, Option<PluralOperands>),
}

pub(super) struct Plural(PluralRulesWithRanges<PluralRules>);

impl Plural {
    fn new(locale: &Locale) -> Option<Self> {
        PluralRulesWithRanges::try_new(Plurals::preferences(locale), PluralRulesOptions::default()).ok().map(Self)
    }

    fn category(&self, of: Quantity) -> PluralCategory {
        match of {
            Quantity::One(Some(x)) => self.0.rules().category_for(x),
            Quantity::Range(Some(x), Some(y)) => self.0.category_for_range(x, y),
            Quantity::One(None) | Quantity::Range(..) => PluralCategory::Other,
        }
    }

    /// ICU4X gives the name of a currency for a number, not for a category: a number that has the
    /// category
    fn sample(&self, of: Quantity) -> PluralOperands {
        if let Quantity::One(Some(x)) = of {
            return x;
        }
        let wanted = self.category(of);
        (0..SAMPLES).rev().map(PluralOperands::from).find(|x| self.0.rules().category_for(*x) == wanted).unwrap_or_else(|| PluralOperands::from(0u8))
    }
}

/// The sign as the locale writes it, after its "approximately" where that is asked for
pub(super) struct Mark {
    pub(super) negative: bool,
    pub(super) text: Pieces,
}

#[derive(Clone, Copy)]
pub(super) enum CurrencyName {
    Code,
    Symbol,
    Narrow,
}

pub(super) enum Affixes {
    None,
    /// `kind` is what the text of the patterns is
    Pattern {
        positive: String,
        negative: Option<String>,
        symbol: Pieces,
        kind: &'static str,
    },
    CurrencyName {
        names: Option<DataPayload<CurrencyExtendedDataV1>>,
        code: String,
        patterns: DataPayload<CurrencyPatternsDataV1>,
        plural: Plural,
    },
    Unit {
        forms: Forms,
        per: Option<String>,
        plural: Plural,
    },
}

impl Affixes {
    fn load<M: DataMarker>(attributes: &str, locale: &DataLocale) -> Option<DataPayload<M>>
    where
        Baked: DataProvider<M>,
    {
        let attributes = DataMarkerAttributes::try_from_str(attributes).ok()?;
        let mut metadata = DataRequestMetadata::default();
        metadata.silent = true;
        let request = DataRequest { id: DataIdentifierBorrowed::for_marker_attributes_and_locale(attributes, locale), metadata };
        DataProvider::<M>::load(&Baked, request).ok().map(|r| r.payload)
    }

    fn load_for<M: DataMarker>(numbering_system: &str, locale: &DataLocale) -> Option<DataPayload<M>>
    where
        Baked: DataProvider<M>,
    {
        Self::load(numbering_system, locale).or_else(|| Self::load("", locale))
    }

    fn percent_of(locale: &Locale, numbering_system: &str, kind: &'static str) -> Self {
        let mut patterns = Cldr::percent(&DataLocale::from(&locale.id), numbering_system).split(';').map(|p| p.replace(FIRST_SLOT, NUMBER_MARK));
        Self::Pattern { positive: patterns.next().unwrap_or_default(), negative: patterns.next(), symbol: Pieces::default(), kind }
    }

    pub(super) fn percent(locale: &Locale, numbering_system: &str) -> Self {
        Self::percent_of(locale, numbering_system, PERCENT_SIGN)
    }

    pub(super) fn currency(locale: &Locale, numbering_system: &str, code: &str, name: CurrencyName, accounting: bool) -> Option<Self> {
        let data = DataLocale::from(&locale.id);
        let currency = CurrencyType::try_from_str(code).ok()?;
        let symbol = |width| {
            let mut name = currency.iso_code().resize();
            Self::load::<CurrencySymbolsV1>(CurrencySymbolsV1::make_attributes(currency, width, &mut name).as_str(), &data)
        };
        let short = || symbol(CurrencySymbolsV1::SHORT).filter(|_| !Cldr::is_code(&data, code));
        let found = match name {
            CurrencyName::Code => None,
            CurrencyName::Symbol => short(),
            CurrencyName::Narrow => symbol(CurrencySymbolsV1::NARROW).or_else(short),
        };
        let (text, starts, ends) = found.as_ref().map_or((code, true, true), |s| (s.get().as_str(), s.get().starts_with_letter(), s.get().ends_with_letter()));
        let mut pieces = Pieces::default();
        pieces.affix(CURRENCY, text);
        let (positive, negative) = if text.is_empty() {
            let p = Self::load_for::<CurrencyPatternsNoCurrencyV1>(numbering_system, &data)?;
            let p = p.get();
            if accounting { (filled!(p.get_positive_accounting()), p.get_negative_accounting().map(|n| filled!(n))) } else { (filled!(p.get_positive()), p.get_negative().map(|n| filled!(n))) }
        } else {
            let p = Self::load_for::<CurrencyEssentialsV1>(numbering_system, &data)?;
            let p = p.get();
            if accounting {
                (filled!(p.get_positive_accounting(starts, ends)), p.get_negative_accounting(starts, ends).map(|n| filled!(n)))
            } else {
                (filled!(p.get_positive(starts, ends)), p.get_negative(starts, ends).map(|n| filled!(n)))
            }
        };
        Some(Self::Pattern { positive, negative, symbol: pieces, kind: LITERAL })
    }

    pub(super) fn currency_name(locale: &Locale, code: &str) -> Option<Self> {
        let data = DataLocale::from(&locale.id);
        Some(Self::CurrencyName { names: Self::load(code, &data), code: String::from(code), patterns: Self::load("", &data)?, plural: Plural::new(locale)? })
    }

    pub(super) fn unit(locale: &Locale, numbering_system: &str, unit: &str, width: &str, long: bool) -> Option<Self> {
        if unit == PERCENT_UNIT && !long {
            return Some(Self::percent_of(locale, numbering_system, UNIT));
        }
        let data = DataLocale::from(&locale.id);
        let plural = Plural::new(locale)?;
        if let Some(forms) = Cldr::unit(&data, width, unit) {
            return Some(Self::Unit { forms, per: None, plural });
        }
        let (unit, by) = unit.split_once("-per-")?;
        let (forms, by) = (Cldr::unit(&data, width, unit)?, Cldr::unit(&data, width, by)?);
        let per = match by.per() {
            Some(phrase) => String::from(phrase),
            None => {
                let name = by.plural(PluralCategory::One).replace(FIRST_SLOT, "");
                Cldr::unit(&data, width, PER)?.plural(PluralCategory::Other).replace(SECOND_SLOT, name.trim())
            }
        };
        Some(Self::Unit { forms, per: Some(per), plural })
    }

    /// The part around a number that goes with its sign
    pub(super) fn near(&self, mark: &Mark) -> Around {
        let signed = |mut a: Around| {
            let mut before = Pieces::default();
            before.extend(&mark.text);
            before.extend(&a.before);
            a.before = before;
            a
        };
        match self {
            Self::Pattern { positive, negative, symbol, kind } => match negative {
                Some(n) if mark.negative || (!mark.text.0.is_empty() && n.contains(MINUS_SIGNS)) => Around::read(n, kind, symbol, Some(&mark.text)),
                _ => signed(Around::read(positive, kind, symbol, None)),
            },
            Self::None | Self::CurrencyName { .. } | Self::Unit { .. } => signed(Around::default()),
        }
    }

    /// The name that depends on how many there are
    pub(super) fn far(&self, of: Quantity) -> Around {
        match self {
            Self::None | Self::Pattern { .. } => Around::default(),
            Self::CurrencyName { names, code, patterns, plural } => {
                let sample = plural.sample(of);
                let mut name = Pieces::default();
                name.affix(CURRENCY, names.as_ref().map_or(code, |n| n.get().get(sample, plural.0.rules())));
                Around::read(&filled!(patterns.get().get(sample, plural.0.rules())), LITERAL, &name, None)
            }
            Self::Unit { forms, per, plural } => {
                let pattern = forms.plural(plural.category(of));
                match per {
                    Some(per) => Around::unit(&per.replace(FIRST_SLOT, pattern)),
                    None => Around::unit(pattern),
                }
            }
        }
    }
}
