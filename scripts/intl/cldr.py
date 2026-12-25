#!/usr/bin/env python3
"""Writes what Intl needs of CLDR and ICU4X has no data for: crates/j8builtins/src/intl/cldr.bin, and
dates.bin beside it with the patterns of dates and times.

usage: python3 -I scripts/intl/cldr.py <dir>

<dir> holds the `package` directories of the npm packages cldr-units-full, cldr-numbers-full,
cldr-localenames-full, cldr-dates-full and cldr-core, unpacked as units/package, numbers/package,
localenames/package, dates/package and core/package, and cldr-cal-<calendar>-full of the calendars below
as cal-<calendar>/package.

Both files (little-endian) are read by crates/j8builtins/src/intl/cldr.rs:

    u16 names, u16 locales, u16 values
    names    u16 end each, of the text further below: `short-acre`, `long-per`, `codes`, `names-pattern`,
             `names-separator`, and by numbering system
             `nan-latn`, `range-latn`, `approx-latn`, `percent-latn`, `exponent-latn`;
             in dates.bin see `dates`
    locales  sorted, 16 bytes of name padded with NUL, u32 end of its rows (they start where the last ended)
    rows     u16 name, u16 value; sorted by name within a locale
    values   u32 end each
    text     UTF-8, of all names and then of all values

A locale has a row only where it differs from the locale it falls back to. The value of a unit is its
patterns by plural category, separated by U+001F, each led by a letter: z o t f m x (other), p (per).
`codes` is the currencies the locale writes as their code although the root has a symbol for them:
ICU4X leaves such an entry out of its data, and then finds the symbol of the root.
dates.bin has the rows of the root, `und`, as well, and what a calendar has no row for is that of the one in `BASES`.
"""
import json
import pathlib
import re
import struct
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
OUT = ROOT / "crates/j8builtins/src/intl"
CLDR = pathlib.Path(sys.argv[1])
WIDTHS = ["short", "narrow", "long"]
PLURALS = {"zero": "z", "one": "o", "two": "t", "few": "f", "many": "m", "other": "x"}
DEFAULTS = {"nan": "NaN", "range": "{0}–{1}", "approx": "~", "percent": "{0}%", "exponent": "E", "codes": "", "names-pattern": "{0} ({1})", "names-separator": "{0}, {1}"}


def read(path):
    return json.loads((CLDR / path).read_text(encoding="utf-8"))


SUPPLEMENTAL = "core/package/supplemental/"
PARENTS = read(SUPPLEMENTAL + "parentLocales.json")["supplemental"]["parentLocales"]["parentLocale"]
LIKELY = read(SUPPLEMENTAL + "likelySubtags.json")["supplemental"]["likelySubtags"]


def split(locale):
    lang, *rest = locale.split("-")
    script = rest.pop(0) if rest and len(rest[0]) == 4 else None
    region = rest.pop(0) if rest and len(rest[0]) in (2, 3) and rest[0].upper() == rest[0] else None
    return lang, script, region, rest


def script_of(lang, region):
    for key in ([f"{lang}-{region}"] if region else []) + [lang]:
        if key in LIKELY:
            return split(LIKELY[key])[1]
    return None


def join(lang, script, region, rest=()):
    return "-".join([lang, *([script] if script else []), *([region] if region else []), *rest])


def normal(locale):
    """The name ICU4X gives the locale: without a script that goes without saying."""
    lang, script, region, rest = split(locale)
    return join(lang, None if script == script_of(lang, region) else script, region, rest)


def parent(locale):
    """What ICU4X falls back to. It knows the parents CLDR names by the name CLDR gives the locale: `zh-MO` is not `zh-Hant-MO`."""
    lang, script, region, rest = split(locale)
    if rest:
        return join(lang, script, region)
    if locale in PARENTS:
        return normal(PARENTS[locale]) if PARENTS[locale] != "root" else "und"
    if region:
        script = script or script_of(lang, region)
        return normal(join(lang, script, None))
    return "und"


def units(locale, sanctioned):
    data = read(f"units/package/main/{locale}/units.json")["main"][locale]["units"]
    out = {}
    for width in WIDTHS:
        for key, forms in data[width].items():
            category, _, unit = key.partition("-")
            if key == "per":
                out[f"{width}-per"] = "x" + forms["compoundUnitPattern"]
            numerator, per, denominator = unit.partition("-per-")
            if unit not in sanctioned and not (per and numerator in sanctioned and denominator in sanctioned):
                continue
            patterns = {letter: forms[f"unitPattern-count-{plural}"] for plural, letter in PLURALS.items() if f"unitPattern-count-{plural}" in forms}
            if "x" not in patterns:
                continue
            kept = ["x" + patterns["x"]] + [letter + text for letter, text in patterns.items() if letter != "x" and text != patterns["x"]]
            if "perUnitPattern" in forms:
                kept.append("p" + forms["perUnitPattern"])
            out[f"{width}-{unit}"] = "\x1f".join(kept)
    return out


def numbers(locale):
    data = read(f"numbers/package/main/{locale}/numbers.json")["main"][locale]["numbers"]
    out = {}
    for key, symbols in data.items():
        if key.startswith("symbols-numberSystem-"):
            system = key.rpartition("-")[2]
            found = {"nan": symbols["nan"], "range": data[f"miscPatterns-numberSystem-{system}"]["range"], "approx": symbols["approximatelySign"]}
            percent = data.get(f"percentFormats-numberSystem-{system}", data["percentFormats-numberSystem-latn"])["standard"]
            found["percent"] = re.sub("[#0,.]+", "{0}", percent).replace("%", symbols["percentSign"])
            found["exponent"] = symbols["exponential"]
            for name, text in found.items():
                out[f"{name}-{system}"] = text
    return out


def display_names(locale):
    data = read(f"localenames/package/main/{locale}/localeDisplayNames.json")["main"][locale]["localeDisplayNames"]["localeDisplayPattern"]
    return {"names-pattern": data["localePattern"], "names-separator": data["localeSeparator"]}


def symbols(locale):
    data = read(f"numbers/package/main/{locale}/currencies.json")["main"][locale]["numbers"]["currencies"]
    return {code: names.get("symbol", code) for code, names in data.items()}


CALENDARS = {
    "generic": ("dates", "generic"),
    "gregory": ("dates", "gregorian"),
    **{name: (f"cal-{name}", name) for name in ("buddhist", "chinese", "coptic", "dangi", "ethiopic", "hebrew", "indian", "islamic", "japanese", "persian", "roc")},
    "ethioaa": ("cal-ethiopic", "ethiopic-amete-alem"),
}
STYLES = ("full", "long", "medium", "short")
# Where a calendar takes what it has none of its own of
BASES = {name: "generic" for name in CALENDARS if name not in ("generic", "gregory", "chinese")} | {"dangi": "chinese"}


def dates(locale):
    """By calendar: the patterns by skeleton as `gregory yMMMd`; those of an interval, with the largest field
    that differs, as `gregory yMMMd/M`, and `gregory interval` for any two; those of the styles as `gregory date
    full` and `gregory time full`, with `chinese numbers full` for numerals that are not the locale's. ICU joins a
    date and a time as in the Gregorian calendar whatever the calendar: `glue full`, and `glue interval` a date and
    two times. What appends a field that no
    pattern has is `append Day`, and the name of the field for it `field day`. `offset` is how far a time zone is from
    Greenwich, ahead of it and behind. The root has `hours` as well."""
    out = {}
    for name, (package, calendar) in CALENDARS.items():
        data = read(f"{package}/package/main/{locale}/ca-{calendar}.json")["main"][locale]["dates"]["calendars"][calendar]
        joined = data["dateTimeFormats"]
        kept = lambda skeleton: "-" not in skeleton and "ddd" not in skeleton and not set(skeleton) & set("QwW")
        for skeleton, pattern in joined["availableFormats"].items():
            if kept(skeleton):
                out[f"{name} {skeleton}"] = pattern
        for skeleton, patterns in joined["intervalFormats"].items():
            if isinstance(patterns, dict) and kept(skeleton) and skeleton != "intervalFormatRanges":
                for field, pattern in patterns.items():
                    if "-" not in field:
                        out[f"{name} {skeleton}/{field}"] = pattern
        out[f"{name} interval"] = joined["intervalFormats"]["intervalFormatFallback"]
        for style in STYLES:
            out[f"{name} date {style}"] = plain(data["dateFormats"][style])
            if "_numbers" in data["dateFormats"][style]:
                out[f"{name} numbers {style}"] = data["dateFormats"][style]["_numbers"]
            out[f"{name} time {style}"] = plain(data["timeFormats"][style])
        if name == "gregory":
            out |= periods(locale, data["dayPeriods"]["format"])
            out["glue interval"] = plain(joined["medium"])
            for style in STYLES:
                out[f"glue {style}"] = plain(data["dateTimeFormats-atTime"]["standard"][style])
            for field in ("Era", "Year", "Month", "Day-Of-Week", "Day", "Hour", "Minute", "Second", "Timezone"):
                out[f"append {field}"] = joined["appendItems"][field]
    out["offset"] = read(f"dates/package/main/{locale}/timeZoneNames.json")["main"][locale]["dates"]["timeZoneNames"]["hourFormat"]
    fields = read(f"dates/package/main/{locale}/dateFields.json")["main"][locale]["dates"]["fields"]
    for field in ("month", "day", "hour", "minute", "second"):
        out[f"field {field}"] = fields[field]["displayName"]
    return out


def hours():
    """Where the hours are counted to 12, `hours 12`: regions, and languages in a region of which that is not so
    otherwise; and the languages, `hours 24`, that do not in a region that does."""
    prefers = {place.replace("_", "-"): found["_preferred"] == "h" for place, found in read(SUPPLEMENTAL + "timeData.json")["supplemental"]["timeData"].items()}
    return {
        "hours 12": " ".join(sorted(place for place, is_12 in prefers.items() if is_12)),
        "hours 24": " ".join(sorted(place for place, is_12 in prefers.items() if not is_12 and "-" in place)),
    }


def periods(locale, names):
    """The names of the parts of the day, as `period wide morning1`, and the hours of each, as `period rules`. ICU has no name of midnight alone."""
    out = {f"period {width} {period}": name for width in names for period, name in names[width].items() if period not in ("am", "pm", "midnight") and "-alt-" not in period}
    rules = read("core/package/supplemental/dayPeriods.json")["supplemental"]["dayPeriodRuleSet"]
    at = locale
    while at not in rules and "-" in at:
        at = at.rpartition("-")[0]
    hour = lambda time: str(int(time.partition(":")[0]))
    out["period rules"] = " ".join(f"{period}={hour(rule['_at'])}" if "_at" in rule else f"{period}={hour(rule['_from'])}-{hour(rule['_before'])}" for period, rule in sorted(rules.get(at, {}).items()) if period != "midnight")
    return out


def plain(pattern):
    return pattern if isinstance(pattern, str) else pattern["_value"]


def locales(package):
    """The locales of a package, by the name ICU4X gives them."""
    found = {}
    for path in sorted((CLDR / package / "package/main").iterdir()):
        name = normal(path.name)
        if name == path.name or name not in found:
            found[name] = path.name
    return found


def main():
    source = (ROOT / "crates/j8builtins/src/intl/number.rs").read_text(encoding="utf-8")
    sanctioned = set(re.findall(r'"([a-z-]+)"', source.split("const SANCTIONED_UNITS")[1].split("];")[0]))
    root = symbols("und")
    full = {}
    for name, locale in locales("units").items():
        if locale != "und":
            full[name] = {**units(locale, sanctioned), **numbers(locale), **display_names(locale)}
            full[name]["codes"] = " ".join(code for code, symbol in sorted(symbols(locale).items()) if symbol == code != root.get(code, code))
    write("cldr.bin", full)
    write("dates.bin", {name: {**dates(locale), **(hours() if locale == "und" else {})} for name, locale in locales("dates").items()})


def write(file, full):
    names = sorted({name for rows in full.values() for name in rows})
    kept = {}

    def found(locale, name):
        """What is read for the name in what is kept so far: a locale's parents come before it."""
        at = locale
        while at != "und":
            if name in kept.get(at, {}):
                return kept[at][name]
            at = parent(at)
        calendar, _, rest = name.partition(" ")
        other = found(locale, f"{BASES[calendar]} {rest}") if calendar in BASES else None
        return kept.get("und", {}).get(name, other or DEFAULTS.get(name, DEFAULTS.get(name.partition("-")[0])))

    def depth(locale):
        return 0 if locale == "und" else 1 + depth(parent(locale))

    for locale in sorted(full, key=lambda name: (depth(name), name)):
        rows = kept[locale] = {}
        for name in sorted(full[locale], key=lambda name: (name.partition(" ")[0] in BASES, name)):
            if found(locale, name) != full[locale][name]:
                rows[name] = full[locale][name]
    rows = {locale: table for locale, table in sorted(kept.items()) if table}
    used = [n for n in names if any(n in table for table in rows.values())]
    values = sorted({v for table in rows.values() for v in table.values()})
    index = {v: i for i, v in enumerate(values)}
    place = {n: i for i, n in enumerate(used)}
    out = bytearray(struct.pack("<HHH", len(used), len(rows), len(values)))
    names = b""
    for n in used:
        names += n.encode()
        out += struct.pack("<H", len(names))
    end = 0
    for locale, table in rows.items():
        end += len(table)
        name = locale.encode()
        assert len(name) <= 16, locale
        out += name.ljust(16, b"\0") + struct.pack("<I", end)
    for table in rows.values():
        out += b"".join(struct.pack("<HH", place[n], index[table[n]]) for n in sorted(table))
    text = bytearray()
    for v in values:
        text += v.encode()
        out += struct.pack("<I", len(text))
    text = names + text
    (OUT / file).write_bytes(out + text)
    print(f"{file}: {len(rows)} locales, {end} rows, {len(used)} names, {len(values)} values, {len(out) + len(text)} bytes")


main()
