#!/usr/bin/env python3
"""Writes crates/j8builtins/src/intl/cldr.bin: what Intl needs of CLDR and ICU4X has no data for.

usage: python3 -I scripts/intl/cldr.py <dir>

<dir> holds the `package` directories of the npm packages cldr-units-full, cldr-numbers-full,
cldr-localenames-full and cldr-core, unpacked as units/package, numbers/package, localenames/package and
core/package.

The file (little-endian), read by crates/j8builtins/src/intl/cldr.rs:

    u16 names, u16 locales, u16 values
    names    NUL-terminated strings: `short-acre`, `long-per`, `codes`, `names-pattern`,
             `names-separator`, and by numbering system
             `nan-latn`, `range-latn`, `approx-latn`, `percent-latn`, `exponent-latn`
    locales  sorted, 16 bytes of name padded with NUL, u32 end of its rows (they start where the last ended)
    rows     u8 name, u16 value; sorted by name within a locale
    values   u32 end each, then the UTF-8 text of all

A locale has a row only where it differs from the locale it falls back to. The value of a unit is its
patterns by plural category, separated by U+001F, each led by a letter: z o t f m x (other), p (per).
`codes` is the currencies the locale writes as their code although the root has a symbol for them:
ICU4X leaves such an entry out of its data, and then finds the symbol of the root.
"""
import json
import pathlib
import re
import struct
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
OUT = ROOT / "crates/j8builtins/src/intl/cldr.bin"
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
    lang, script, region, rest = split(locale)
    if rest:
        return join(lang, script, region)
    for name in (locale, join(lang, script or script_of(lang, region), region)):
        if name in PARENTS:
            return normal(PARENTS[name]) if PARENTS[name] != "root" else "und"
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


def main():
    source = (ROOT / "crates/j8builtins/src/intl/number.rs").read_text(encoding="utf-8")
    sanctioned = set(re.findall(r'"([a-z-]+)"', source.split("const SANCTIONED_UNITS")[1].split("];")[0]))
    root = symbols("und")
    full = {}
    for path in sorted((CLDR / "units/package/main").iterdir()):
        name = normal(path.name)
        if path.name != "und" and (name == path.name or name not in full):
            full[name] = {**units(path.name, sanctioned), **numbers(path.name), **display_names(path.name)}
            full[name]["codes"] = " ".join(code for code, symbol in sorted(symbols(path.name).items()) if symbol == code != root.get(code, code))

    def inherited(locale, name):
        at = parent(locale)
        while at != "und":
            if name in full.get(at, {}):
                return full[at][name]
            at = parent(at)
        return DEFAULTS.get(name, DEFAULTS.get(name.partition("-")[0]))

    names = sorted({name for rows in full.values() for name in rows})
    rows = {locale: {n: v for n, v in table.items() if inherited(locale, n) != v} for locale, table in full.items()}
    rows = {locale: table for locale, table in sorted(rows.items()) if table}
    used = [n for n in names if any(n in table for table in rows.values())]
    assert len(used) < 256
    values = sorted({v for table in rows.values() for v in table.values()})
    index = {v: i for i, v in enumerate(values)}
    out = bytearray(struct.pack("<HHH", len(used), len(rows), len(values)))
    out += b"".join(n.encode() + b"\0" for n in used)
    end = 0
    for locale, table in rows.items():
        end += len(table)
        name = locale.encode()
        assert len(name) <= 16, locale
        out += name.ljust(16, b"\0") + struct.pack("<I", end)
    for table in rows.values():
        out += b"".join(struct.pack("<BH", used.index(n), index[table[n]]) for n in used if n in table)
    text = bytearray()
    for v in values:
        text += v.encode()
        out += struct.pack("<I", len(text))
    OUT.write_bytes(out + text)
    print(f"{len(rows)} locales, {end} rows, {len(values)} values, {len(out) + len(text)} bytes")


main()
