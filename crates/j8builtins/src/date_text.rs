//! Reads the text of a date as V8 does: an ISO date, and what is none as the parts it has in whatever order, `5/6/2020, 3:30 PM`
//! or `05-May-2020`. Numbers followed by `:` are of the time, the others of the date; words before the first number are skipped.

/// What a text says: the month from 1, and the offset in minutes when one is given.
#[derive(Debug, PartialEq, Eq)]
pub struct DateText {
    pub year: i64,
    pub month: i64,
    pub day: i64,
    pub time: [i64; 4],
    pub offset: Option<i64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Token {
    /// The value and how many digits it is written with
    Number(i64, usize),
    Symbol(u8),
    Month(i64),
    /// How many hours a word for the half of the day adds
    Half(i64),
    /// The hours a named zone is away from UTC
    Zone(i64),
    Z,
    T,
    Word,
    Space,
    Other,
    End,
}

struct Tokens<'s> {
    text: core::iter::Peekable<core::str::Chars<'s>>,
    next: Token,
}

impl<'s> Tokens<'s> {
    const MONTHS: [&'static str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
    const ZONES: [(&'static str, i64); 11] = [("ut", 0), ("utc", 0), ("gmt", 0), ("cdt", -5), ("cst", -6), ("edt", -4), ("est", -5), ("mdt", -6), ("mst", -7), ("pdt", -7), ("pst", -8)];
    /// Digits after these do not count
    const DIGITS: usize = 9;

    fn new(s: &'s str) -> Self {
        let mut tokens = Self { text: s.chars().peekable(), next: Token::End };
        tokens.advance();
        tokens
    }

    fn advance(&mut self) -> Token {
        let next = self.read();
        core::mem::replace(&mut self.next, next)
    }

    fn skip(&mut self, symbol: u8) -> bool {
        let there = self.next == Token::Symbol(symbol);
        if there {
            self.advance();
        }
        there
    }

    /// The value of a number of `width` digits up to `most`, which is then behind.
    fn fixed(&mut self, width: usize, least: i64, most: i64) -> Option<i64> {
        match self.next {
            Token::Number(n, w) if w == width && (least..=most).contains(&n) => {
                self.advance();
                Some(n)
            }
            _ => None,
        }
    }

    fn read(&mut self) -> Token {
        let Some(&c) = self.text.peek() else { return Token::End };
        match c {
            '0'..='9' => self.number(),
            ':' | '-' | '+' | '.' | ')' => {
                self.text.next();
                Token::Symbol(c as u8)
            }
            '(' => {
                self.parenthesis();
                Token::Other
            }
            _ if Self::space(c) => {
                while self.text.next_if(|&c| Self::space(c)).is_some() {}
                Token::Space
            }
            _ if c >= 'A' => self.word(),
            _ => {
                self.text.next();
                Token::Other
            }
        }
    }

    fn space(c: char) -> bool {
        c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}')
    }

    fn number(&mut self) -> Token {
        let (mut value, mut width, mut counted) = (0, 0, 0);
        while let Some(d) = self.text.peek().and_then(|c| c.to_digit(10)) {
            self.text.next();
            width += 1;
            if (value, d) != (0, 0) || counted > 0 {
                counted += 1;
                if counted <= Self::DIGITS {
                    value = value * 10 + i64::from(d);
                }
            }
        }
        Token::Number(value, width)
    }

    fn parenthesis(&mut self) {
        let mut open = 0usize;
        while let Some(c) = self.text.next() {
            match c {
                '(' => open += 1,
                ')' => open -= 1,
                _ => {}
            }
            if open == 0 {
                return;
            }
        }
    }

    fn word(&mut self) -> Token {
        let (mut start, mut length) = (['\0'; 3], 0);
        while let Some(c) = self.text.next_if(|&c| c >= 'A' && !Self::space(c)) {
            if let Some(at) = start.get_mut(length) {
                *at = c.to_ascii_lowercase();
            }
            length += 1;
        }
        let is = |name: &str| name.chars().chain(core::iter::repeat('\0')).zip(start).all(|(a, b)| a == b);
        if let Some(m) = (1..).zip(Self::MONTHS).find(|(_, name)| is(name)) {
            return Token::Month(m.0);
        }
        if length > start.len() {
            return Token::Word;
        }
        if let Some(&(_, hours)) = Self::ZONES.iter().find(|(name, _)| is(name)) {
            return Token::Zone(hours);
        }
        match start {
            ['a', 'm', '\0'] => Token::Half(0),
            ['p', 'm', '\0'] => Token::Half(12),
            ['z', '\0', _] => Token::Z,
            ['t', '\0', _] => Token::T,
            _ => Token::Word,
        }
    }
}

/// The parts found so far.
#[derive(Default)]
struct Parts {
    date: [i64; 3],
    dates: usize,
    /// Which of `date` has more than two digits, and so says its century
    long: [bool; 3],
    month: Option<i64>,
    iso: bool,
    time: [i64; 4],
    times: usize,
    half: Option<i64>,
    sign: Option<i64>,
    hours: Option<i64>,
    minutes: Option<i64>,
}

impl Parts {
    /// The most that a time has in each place, but for the hour 24
    const MOST: [i64; 4] = [23, 59, 59, 999];

    fn add_date(&mut self, n: i64, width: usize) -> Option<()> {
        *self.date.get_mut(self.dates)? = n;
        self.long[self.dates] = width > 2;
        self.dates += 1;
        Some(())
    }

    fn add_time(&mut self, n: i64) -> Option<()> {
        *self.time.get_mut(self.times)? = n;
        self.times += 1;
        Some(())
    }

    /// The last part of a time: the rest is zero.
    fn end_time(&mut self, n: i64) -> Option<()> {
        self.add_time(n)?;
        self.times = self.time.len();
        Some(())
    }

    fn time_goes_on(&self, n: i64) -> bool {
        self.times > 0 && Self::MOST.get(self.times).is_some_and(|&most| n <= most)
    }

    fn utc(&self) -> bool {
        self.hours == Some(0) && self.minutes == Some(0)
    }

    fn zone(&mut self, hours: i64) {
        self.sign = Some(if hours < 0 { -1 } else { 1 });
        (self.hours, self.minutes) = (Some(hours.abs()), Some(0));
    }

    fn millis(n: i64, width: usize) -> i64 {
        match width {
            1 => n * 100,
            2 => n * 10,
            3 => n,
            _ => (3..width.min(Tokens::DIGITS)).fold(n, |n, _| n / 10),
        }
    }

    /// An ISO date with nothing after it, `None` when there is no such text, and what to go on with when it is no ISO date.
    fn iso(&mut self, tokens: &mut Tokens<'_>) -> Option<Token> {
        match tokens.next {
            sign @ Token::Symbol(b'+' | b'-') => {
                tokens.advance();
                let Token::Number(year, 6) = tokens.next else { return Some(sign) };
                tokens.advance();
                let minus = sign == Token::Symbol(b'-');
                if minus && year == 0 {
                    return Some(sign);
                }
                self.add_date(if minus { -year } else { year }, 6)?;
            }
            Token::Number(year, 4) => {
                tokens.advance();
                self.add_date(year, 4)?;
            }
            _ => return Some(tokens.advance()),
        }
        for most in [12, 31] {
            if !tokens.skip(b'-') {
                break;
            }
            match tokens.fixed(2, 1, most) {
                Some(n) => self.add_date(n, 2)?,
                None => return Some(tokens.advance()),
            }
        }
        if tokens.next == Token::T {
            tokens.advance();
            self.iso_time(tokens)?;
        } else if tokens.next != Token::End {
            return Some(tokens.advance());
        } else {
            self.zone(0);
        }
        self.iso = true;
        Some(Token::End)
    }

    /// `10:20[:30[.123]][Z|+01:00]`, to the end of the text.
    fn iso_time(&mut self, tokens: &mut Tokens<'_>) -> Option<()> {
        let hour = tokens.fixed(2, 0, 24)?;
        let most = if hour == 24 { 0 } else { 59 };
        self.add_time(hour)?;
        tokens.skip(b':').then_some(())?;
        self.add_time(tokens.fixed(2, 0, most)?)?;
        if tokens.skip(b':') {
            self.add_time(tokens.fixed(2, 0, most)?)?;
            if tokens.skip(b'.') {
                let Token::Number(n, width) = tokens.advance() else { return None };
                if hour == 24 && n > 0 {
                    return None;
                }
                self.add_time(Self::millis(n, width))?;
            }
        }
        match tokens.next {
            Token::Z => {
                tokens.advance();
                self.zone(0);
            }
            Token::Symbol(sign @ (b'+' | b'-')) => {
                tokens.advance();
                self.sign = Some(if sign == b'-' { -1 } else { 1 });
                let (hours, minutes) = if let Token::Number(n, 4) = tokens.next {
                    tokens.advance();
                    (n / 100, n % 100)
                } else {
                    let hours = tokens.fixed(2, 0, 23)?;
                    tokens.skip(b':').then_some(())?;
                    (hours, tokens.fixed(2, 0, 59)?)
                };
                if hours > 23 || minutes > 59 {
                    return None;
                }
                (self.hours, self.minutes) = (Some(hours), Some(minutes));
            }
            _ => {}
        }
        (tokens.next == Token::End).then_some(())
    }

    /// A number that is no part of an ISO date.
    fn number(&mut self, tokens: &mut Tokens<'_>, n: i64, width: usize) -> Option<()> {
        if tokens.skip(b':') {
            if tokens.skip(b':') {
                if self.times > 0 {
                    return None;
                }
                self.add_time(n)?;
                return self.add_time(0);
            }
            self.add_time(n)?;
            tokens.skip(b'.');
            return Some(());
        }
        if tokens.next == Token::Symbol(b'.') && self.time_goes_on(n) {
            tokens.advance();
            self.add_time(n)?;
            let Token::Number(n, width) = tokens.advance() else { return None };
            return self.end_time(Self::millis(n, width));
        }
        if self.hours.is_some() && self.minutes.is_none() && n <= 59 {
            self.minutes = Some(n);
            return Some(());
        }
        if self.time_goes_on(n) {
            self.end_time(n)?;
            return matches!(tokens.next, Token::End | Token::Space | Token::Z | Token::Symbol(b'+' | b'-')).then_some(());
        }
        self.add_date(n, width)?;
        tokens.skip(b'-');
        Some(())
    }

    /// What follows the sign of an offset; nothing at all is no offset.
    fn offset(&mut self, tokens: &mut Tokens<'_>, sign: i64) -> Option<()> {
        self.sign = Some(sign);
        let (n, width) = match tokens.next {
            Token::Number(n, width) => {
                tokens.advance();
                (n, width)
            }
            _ => (0, 0),
        };
        (self.hours, self.minutes) = match width {
            _ if tokens.next == Token::Symbol(b':') => (Some(n), None),
            1 | 2 => (Some(n), Some(0)),
            3 | 4 => (Some(n / 100), Some(n % 100)),
            _ => return None,
        };
        Some(())
    }

    fn rest(&mut self, tokens: &mut Tokens<'_>, mut token: Token) -> Option<()> {
        let mut numbers = self.dates > 0;
        while token != Token::End {
            match token {
                Token::Number(n, width) => {
                    numbers = true;
                    self.number(tokens, n, width)?;
                }
                Token::Half(hours) if self.times > 0 => self.half = Some(hours),
                Token::Month(m) => {
                    self.month = Some(m);
                    tokens.skip(b'-');
                }
                Token::Zone(hours) if numbers => self.zone(hours),
                Token::Z if numbers => self.zone(0),
                Token::Half(_) | Token::Zone(_) | Token::Z | Token::T | Token::Word => {
                    if numbers || matches!(tokens.next, Token::Number(..)) {
                        return None;
                    }
                }
                Token::Symbol(sign @ (b'+' | b'-')) if self.utc() || self.times > 0 => {
                    self.offset(tokens, if sign == b'-' { -1 } else { 1 })?;
                    numbers = true;
                }
                // `06 May -0001`, as `toString` writes it
                Token::Symbol(b'-') if self.month.is_some() && self.dates == 1 && matches!(tokens.next, Token::Number(_, 4..)) => {
                    let Token::Number(year, width) = tokens.advance() else { return None };
                    self.add_date(-year, width)?;
                }
                Token::Symbol(b'+' | b'-' | b')') if numbers => return None,
                _ => {}
            }
            token = tokens.advance();
        }
        Some(())
    }

    fn whole(self) -> Option<DateText> {
        let is_day = |n: i64| (1..=31).contains(&n);
        let [a, b, c] = core::array::from_fn(|i| if i < self.dates { self.date[i] } else { 1 });
        let (year_at, month, day) = match self.month {
            _ if self.dates == 0 => return None,
            None if self.iso || !is_day(a) => (0, b, c),
            None => (2, a, b),
            Some(m) if !is_day(a) => (0, m, b),
            Some(m) => (1, m, a),
        };
        let year = match [a, b, c][year_at] {
            year if self.iso || self.long[year_at] => year,
            year @ 0..=49 => year + 2000,
            year @ 50..=99 => year + 1900,
            year => year,
        };
        let mut time = self.time;
        if let Some(half) = self.half {
            if time[0] > 12 {
                return None;
            }
            time[0] = time[0] % 12 + half;
        }
        let in_range = time.iter().zip(Self::MOST).all(|(n, most)| *n <= most) || time == [24, 0, 0, 0];
        if !(1..=12).contains(&month) || !is_day(day) || !in_range {
            return None;
        }
        let offset = self.sign.map(|sign| sign * (self.hours.unwrap_or(0) * 60 + self.minutes.unwrap_or(0)));
        Some(DateText { year, month, day, time, offset })
    }
}

impl DateText {
    pub fn read(s: &str) -> Option<Self> {
        let mut tokens = Tokens::new(s);
        let mut parts = Parts::default();
        let next = parts.iso(&mut tokens)?;
        parts.rest(&mut tokens, next)?;
        parts.whole()
    }
}
