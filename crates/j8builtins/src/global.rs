use alloc::string::String;
use alloc::vec::Vec;
use j8framework::ValueKind;

use j8framework::{Error, Hint, Scope, Value};

use crate::string::Strings;
use crate::{Args, Installer};

struct Global;

impl Global {
    fn log<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let parts = args.iter().map(|&v| a.to_string(v).map(|s| String::from(&**s))).collect::<Result<Vec<_>, _>>()?;
        a.platform.print(&parts.join(" "));
        Ok(Value::Undefined)
    }

    fn is_nan<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Ok(a.to_number_safe(args.at(0))?.is_nan().into())
    }

    fn is_finite<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        Ok(a.to_number_safe(args.at(0))?.is_finite().into())
    }

    fn parse_int<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let primed = a.primed(Value::Undefined, args, None, &[Hint::String, Hint::Number])?;
        let args = &*primed.args;
        const DECIMAL: u32 = 10;
        const HEX: u32 = 16;
        let s = a.to_string(args.at(0))?;
        let mut t = s.trim_start_matches(Strings::is_space);
        let negative = t.starts_with('-');
        if t.starts_with(['-', '+']) {
            t = &t[1..];
        }
        let mut radix = match args.at(1).kind() {
            ValueKind::Undefined => 0,
            r => a.to_int32(Value::from(r))?.cast_unsigned(),
        };
        if (radix == 0 || radix == HEX) && (t.starts_with("0x") || t.starts_with("0X")) {
            t = &t[2..];
            radix = HEX;
        }
        if radix == 0 {
            radix = DECIMAL;
        }
        if !(2..=36).contains(&radix) {
            return Ok(f64::NAN.into());
        }
        let digits: Vec<u32> = t.chars().map_while(|c| c.to_digit(radix)).collect();
        if digits.is_empty() {
            return Ok(f64::NAN.into());
        }
        if radix == DECIMAL {
            let n = t[..digits.len()].parse().unwrap_or(f64::INFINITY);
            return Ok((if negative { -n } else { n }).into());
        }
        let n = digits.iter().fold(0.0, |acc, &d| acc * f64::from(radix) + f64::from(d));
        Ok((if negative { -n } else { n }).into())
    }

    /// How long the decimal number is that `b` begins with.
    fn decimal(b: &[u8]) -> usize {
        let digits = |from: usize| b.iter().skip(from).take_while(|c| c.is_ascii_digit()).count();
        let sign = |at: usize| usize::from(matches!(b.get(at), Some(b'+' | b'-')));
        let start = sign(0);
        let whole = digits(start);
        let mut end = start + whole;
        if b.get(end) == Some(&b'.') {
            let fraction = digits(end + 1);
            if whole + fraction == 0 {
                return 0;
            }
            end += 1 + fraction;
        } else if whole == 0 {
            return 0;
        }
        if matches!(b.get(end), Some(b'e' | b'E')) {
            let from = end + 1 + sign(end + 1);
            let exponent = digits(from);
            if exponent > 0 {
                end = from + exponent;
            }
        }
        end
    }

    fn parse_float<'scope>(a: &mut Scope<'scope, '_>, _: Value<'scope>, args: &[Value<'scope>]) -> Result<Value<'scope>, Error> {
        let s = a.to_string_safe(args.at(0))?;
        let t = s.trim_start_matches(Strings::is_space);
        for (inf, x) in [("Infinity", f64::INFINITY), ("+Infinity", f64::INFINITY), ("-Infinity", f64::NEG_INFINITY)] {
            if t.starts_with(inf) {
                return Ok(x.into());
            }
        }
        Ok(t[..Self::decimal(t.as_bytes())].parse().unwrap_or(f64::NAN).into())
    }
}

impl Installer<'_, '_> {
    pub(crate) fn global(&mut self) {
        let g = self.context.global;
        self.set(g, "globalThis", g.into());
        for (name, v) in [("undefined", Value::Undefined), ("NaN", f64::NAN.into()), ("Infinity", f64::INFINITY.into())] {
            g.define(self.mc, name, j8framework::Property::fixed(v));
        }
        let console = self.plain();
        self.method(console, "log", Global::log, 0);
        self.set(g, "console", console.into());
        self.method(g, "isNaN", Global::is_nan, 1);
        self.method(g, "isFinite", Global::is_finite, 1);
        self.method(g, "parseInt", Global::parse_int, 2);
        self.method(g, "parseFloat", Global::parse_float, 1);
    }
}
