//! What a part of the day is called: "in the morning", "晚上"

use super::cldr::Dates;

const HOURS: usize = 24;
const NOON: usize = 12;

/// The names of the parts of the day by hour, in one width
pub(super) struct DayPeriods {
    hours: [Option<&'static str>; HOURS],
    noon: Option<&'static str>,
}

impl DayPeriods {
    /// `None` for a locale that has only the two halves of the day
    pub(super) fn new(dates: &Dates, width: usize) -> Option<Self> {
        let width = match width {
            4 => "wide",
            5 => "narrow",
            _ => "abbreviated",
        };
        let name = |period: &str| Some(dates.common(&alloc::format!("period {width} {period}"))).filter(|name| !name.is_empty());
        let mut out = Self { hours: [None; HOURS], noon: None };
        let rules = dates.common("period rules");
        for rule in rules.split_whitespace() {
            let Some((period, hours)) = rule.split_once('=') else { continue };
            match hours.split_once('-').and_then(|(from, before)| Some((from.parse::<usize>().ok()?, before.parse::<usize>().ok()?))) {
                Some((from, before)) => {
                    let length = if from < before { before - from } else { before + HOURS - from };
                    for hour in from..from + length {
                        if let Some(slot) = out.hours.get_mut(hour % HOURS) {
                            *slot = name(period);
                        }
                    }
                }
                None => out.noon = name(period),
            }
        }
        (!rules.is_empty()).then_some(out)
    }

    /// The name at an hour; `is_sharp` if what is shown of the time below the hour is zero
    pub(super) fn name(&self, hour: usize, is_sharp: bool) -> Option<&'static str> {
        self.noon.filter(|_| hour == NOON && is_sharp).or_else(|| self.hours.get(hour).copied().flatten())
    }
}
