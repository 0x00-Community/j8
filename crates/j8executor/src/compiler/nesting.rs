//! How deeply source text nests, found before it is parsed: the parser, the passes over its tree and the compiler recurse, and would overflow the native
//! stack on text that nests deeply enough. A tree is never deeper than [`Nesting::of`] says, but may well be flatter.

/// The nesting of a text, in levels of recursion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Nesting {
    /// At most this.
    Known(usize),
    /// At most this, which may be far more than it is: what a `/` begins could not be told without parsing, so nothing behind it was taken to end.
    Loose(usize),
}

impl Nesting {
    pub(crate) fn of(text: &str) -> Self {
        Scan::new(text).run()
    }
}

/// What the grammar allows at a place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Next {
    /// A statement.
    Statement,
    /// The start of an expression.
    Expression,
    /// The start of an expression or of a statement.
    Either,
    /// What follows a whole expression: an operator, or its end.
    Operator,
    /// Any of these.
    Unknown,
}

/// The token before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Last {
    /// The end of an expression, that a statement on the next line may follow.
    Operand,
    Brace,
    Dot,
    Arrow,
    /// `if`, `while`, `for`, `with`, `switch` or `catch`: a `(` belongs to it.
    Control,
    /// The `while` of a `do`: the statement ends with its condition.
    Tail,
    For,
    Extends,
    /// `return` or `yield`, that the end of the line ends.
    Alone,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Block,
    Object,
    /// Braces that are a block or an object.
    Brace,
    Paren,
    Square,
    Template,
}

/// What is open: the text itself, or a bracket.
struct Level {
    kind: Kind,
    /// What the grammar allows after its end.
    after: Next,
    /// The depth of what holds it.
    outer: usize,
    /// Operators and prefixes since the last end of a statement, each of which may hold the next.
    chain: usize,
    /// The part of `chain` a comma leaves standing.
    prefix: usize,
    /// `chain` before the last end of a statement, which `else` and the `while` of a `do` go on with.
    ended: usize,
    ternaries: usize,
    /// The `do` whose `while` is still to come.
    dos: usize,
    /// `function` without its body so far: what the grammar allows after it.
    function: Option<Next>,
    class: Option<Next>,
}

impl Level {
    fn new(kind: Kind, after: Next, outer: usize) -> Self {
        Self { kind, after, outer, chain: 0, prefix: 0, ended: 0, ternaries: 0, dos: 0, function: None, class: None }
    }

    fn end_statement(&mut self) {
        self.ended = self.chain;
        self.chain = 0;
        self.prefix = 0;
        self.ternaries = 0;
    }
}

struct Scan<'t> {
    text: &'t [u8],
    at: usize,
    levels: Vec<Level>,
    next: Next,
    last: Last,
    /// Whether a line ended since the last token.
    line: bool,
    max: usize,
    /// Where regular expressions begin.
    #[cfg(test)]
    patterns: Vec<usize>,
}

impl<'t> Scan<'t> {
    fn new(text: &'t str) -> Self {
        let mut s = Self {
            text: text.as_bytes(),
            at: 0,
            levels: vec![Level::new(Kind::Block, Next::Statement, 0)],
            next: Next::Statement,
            last: Last::Other,
            line: true,
            max: 0,
            #[cfg(test)]
            patterns: Vec::new(),
        };
        if text.starts_with("#!") {
            s.skip_line();
        }
        s
    }

    fn run(&mut self) -> Nesting {
        while let Some(&b) = self.text.get(self.at) {
            if self.token(b).is_none() {
                return Nesting::Loose(self.max.max(self.depth() + self.rest()));
            }
        }
        Nesting::Known(self.max)
    }
}

impl Scan<'_> {
    fn top(&mut self) -> &mut Level {
        self.levels.last_mut().expect("the text itself is never closed")
    }

    fn depth(&self) -> usize {
        self.levels.last().map_or(0, |l| l.outer + l.chain)
    }

    fn deeper(&mut self, by: usize) {
        self.top().chain += by;
        self.max = self.max.max(self.depth());
    }

    fn peek(&self, ahead: usize) -> u8 {
        self.text.get(self.at + ahead).copied().unwrap_or(0)
    }

    /// Whether a line ends at `at`, with the bytes that takes.
    fn line_end(&self, at: usize) -> Option<usize> {
        match self.text.get(at..)? {
            [b'\r', b'\n', ..] => Some(2),
            [b'\n' | b'\r', ..] => Some(1),
            [0xE2, 0x80, 0xA8 | 0xA9, ..] => Some(3),
            _ => None,
        }
    }

    fn skip_line(&mut self) {
        while self.at < self.text.len() && self.line_end(self.at).is_none() {
            self.at += 1;
        }
    }

    fn found(&mut self, next: Next, last: Last) {
        self.next = next;
        self.last = last;
        self.line = false;
    }

    /// Goes over one token; None when it cannot be told what it is, or no program has it here.
    fn token(&mut self, b: u8) -> Option<()> {
        if let Some(n) = self.line_end(self.at) {
            self.at += n;
            self.line = true;
            return Some(());
        }
        match b {
            b' ' | b'\t' | 0x0B | 0x0C => self.at += 1,
            b'/' if self.peek(1) == b'/' => self.skip_line(),
            b'/' if self.peek(1) == b'*' => self.comment()?,
            b'/' => self.slash()?,
            b'"' | b'\'' => {
                self.operand_starts();
                self.string(b)?;
                self.found(Next::Operator, Last::Operand);
            }
            b'`' => {
                self.at += 1;
                self.statement_starts();
                self.deeper(1);
                self.template()?;
            }
            b'0'..=b'9' => self.number(),
            b'.' if self.peek(1).is_ascii_digit() => self.number(),
            b'.' if self.peek(1) == b'.' => {
                self.at += 3;
                self.found(Next::Expression, Last::Other);
            }
            b'.' => {
                self.at += 1;
                self.deeper(1);
                self.found(Next::Operator, Last::Dot);
            }
            b'?' if self.peek(1) == b'.' && !self.peek(2).is_ascii_digit() => {
                self.at += 2;
                self.deeper(1);
                self.found(Next::Operator, Last::Dot);
            }
            b'(' | b'[' | b'{' => self.open(b),
            b')' | b']' | b'}' => self.close(b)?,
            b';' => {
                self.at += 1;
                self.top().end_statement();
                self.found(Next::Statement, Last::Other);
            }
            b',' => {
                self.at += 1;
                let l = self.top();
                l.chain = l.prefix;
                l.ternaries = 0;
                self.found(Next::Expression, Last::Other);
            }
            // The comments of the web, in scripts only; in a module these are operators
            b'<' if self.text[self.at..].starts_with(b"<!--") => return None,
            b'-' if self.line && self.text[self.at..].starts_with(b"-->") => return None,
            b'a'..=b'z' | b'A'..=b'Z' | b'_' | b'$' | b'#' | b'\\' | 0x80.. => self.word()?,
            b'@' => return None,
            _ => self.operator(b),
        }
        Some(())
    }

    fn comment(&mut self) -> Option<()> {
        self.at += 2;
        while self.at < self.text.len() {
            if self.text[self.at] == b'*' && self.peek(1) == b'/' {
                self.at += 2;
                return Some(());
            }
            self.line |= self.line_end(self.at).is_some();
            self.at += 1;
        }
        None
    }

    fn slash(&mut self) -> Option<()> {
        match self.next {
            Next::Unknown => return None,
            Next::Operator => {
                self.at += 1;
                self.deeper(1);
                self.found(Next::Expression, Last::Other);
                return Some(());
            }
            Next::Statement | Next::Expression | Next::Either => {}
        }
        self.statement_starts();
        #[cfg(test)]
        self.patterns.push(self.at);
        self.at += 1;
        let (mut class, mut groups) = (false, 0);
        loop {
            if self.line_end(self.at).is_some() {
                return None;
            }
            match *self.text.get(self.at)? {
                b'\\' => {
                    self.at += 1;
                    if self.line_end(self.at).is_some() {
                        return None;
                    }
                }
                b'[' => {
                    class = true;
                    groups += 1;
                }
                b'(' => groups += 1,
                b']' => class = false,
                b'/' if !class => break,
                _ => {}
            }
            self.at += 1;
        }
        self.at += 1;
        while self.peek(0).is_ascii_alphanumeric() {
            self.at += 1;
        }
        self.max = self.max.max(self.depth() + groups);
        self.found(Next::Operator, Last::Operand);
        Some(())
    }

    fn string(&mut self, quote: u8) -> Option<()> {
        self.at += 1;
        loop {
            match *self.text.get(self.at)? {
                b'\\' => self.at += 1 + self.line_end(self.at + 1).unwrap_or(1),
                b'\n' | b'\r' => return None,
                b => {
                    self.at += 1;
                    if b == quote {
                        return Some(());
                    }
                }
            }
        }
    }

    /// The characters of a template, to its end or to an expression in it.
    fn template(&mut self) -> Option<()> {
        loop {
            match *self.text.get(self.at)? {
                b'\\' => self.at += 2,
                b'`' => {
                    self.at += 1;
                    self.found(Next::Operator, Last::Operand);
                    return Some(());
                }
                b'$' if self.peek(1) == b'{' => {
                    self.at += 2;
                    self.push(Kind::Template, Next::Operator);
                    self.found(Next::Expression, Last::Other);
                    return Some(());
                }
                _ => self.at += 1,
            }
        }
    }

    fn number(&mut self) {
        self.operand_starts();
        while matches!(self.peek(0), b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' | b'_') {
            self.at += 1;
        }
        // Only a decimal number has a fraction, and only one
        if self.peek(0) == b'.' {
            self.at += 1;
            while matches!(self.peek(0), b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' | b'_') {
                self.at += 1;
            }
        }
        self.found(Next::Operator, Last::Operand);
    }

    /// An operand after another, on a line of its own or behind a brace, begins a statement.
    fn operand_starts(&mut self) {
        if (matches!(self.last, Last::Operand | Last::Alone) && self.line) || self.last == Last::Brace {
            self.top().end_statement();
            self.next = Next::Statement;
        }
    }

    /// A token that is not a word, behind the braces that end a statement, begins the next one.
    fn statement_starts(&mut self) {
        if self.last == Last::Brace && self.next == Next::Statement {
            self.top().end_statement();
        }
    }

    fn push(&mut self, kind: Kind, after: Next) {
        let outer = self.depth() + 1;
        self.levels.push(Level::new(kind, after, outer));
        self.max = self.max.max(outer);
    }

    fn open(&mut self, b: u8) {
        self.at += 1;
        // Braces behind braces are the body of a class, or a statement of their own
        if b == b'{' && self.last == Last::Brace && self.top().class.is_none() {
            self.next = Next::Statement;
        }
        self.statement_starts();
        let (next, last) = (self.next, self.last);
        // What the call, the element or the body is of is inside it in the tree
        self.deeper(1);
        match b {
            b'(' if last == Last::Control || last == Last::For => {
                self.push(Kind::Paren, Next::Statement);
                self.found(Next::Expression, Last::Other);
            }
            b'(' if last == Last::Tail => {
                self.push(Kind::Paren, Next::Either);
                self.found(Next::Expression, Last::Other);
            }
            b'(' => {
                self.push(Kind::Paren, Next::Operator);
                self.found(Next::Expression, Last::Other);
            }
            b'[' => {
                self.push(Kind::Square, Next::Operator);
                self.found(Next::Expression, Last::Other);
            }
            _ => {
                let of = if last == Last::Extends { None } else { self.top().class.take() }.or_else(|| self.top().function.take());
                let (kind, after) = match (of, next) {
                    (Some(after), _) => (Kind::Block, after),
                    (None, _) if last == Last::Arrow => (Kind::Block, Next::Unknown),
                    (None, Next::Statement) => (Kind::Block, Next::Statement),
                    (None, Next::Expression) => (Kind::Object, Next::Operator),
                    (None, _) => (Kind::Brace, Next::Unknown),
                };
                self.push(kind, after);
                self.found(if kind == Kind::Block { Next::Statement } else { Next::Either }, Last::Other);
            }
        }
    }

    fn close(&mut self, b: u8) -> Option<()> {
        let l = self.levels.last()?;
        let pairs = match l.kind {
            Kind::Block | Kind::Object | Kind::Brace | Kind::Template => b == b'}',
            Kind::Paren => b == b')',
            Kind::Square => b == b']',
        };
        if !pairs || self.levels.len() == 1 {
            return None;
        }
        let (kind, after) = (l.kind, l.after);
        self.levels.pop();
        self.at += 1;
        match kind {
            Kind::Template => return self.template(),
            Kind::Paren if after == Next::Statement => self.prefix(),
            Kind::Paren if after == Next::Either => {
                self.top().end_statement();
                self.found(Next::Statement, Last::Other);
            }
            Kind::Paren | Kind::Square => self.found(Next::Operator, Last::Operand),
            Kind::Block | Kind::Object | Kind::Brace => self.found(after, Last::Brace),
        }
        Some(())
    }

    /// The statement that follows is inside the one that has begun.
    fn prefix(&mut self) {
        let l = self.top();
        l.prefix = l.chain;
        self.found(Next::Statement, Last::Other);
    }

    fn operator(&mut self, b: u8) {
        self.statement_starts();
        let doubled = matches!(b, b'+' | b'-') && self.peek(1) == b;
        self.at += if doubled { 2 } else { 1 };
        if doubled && self.next == Next::Operator && !self.line {
            self.deeper(1);
            return;
        }
        if b == b'=' && self.peek(0) == b'>' {
            self.at += 1;
            self.deeper(1);
            self.found(Next::Expression, Last::Arrow);
            return;
        }
        self.deeper(1);
        let coalesces = self.peek(0) == b'?';
        let l = self.top();
        match b {
            b'?' if coalesces => {
                self.at += 1;
                self.found(Next::Expression, Last::Other);
            }
            b'?' => {
                l.ternaries += 1;
                self.found(Next::Expression, Last::Other);
            }
            b':' if l.ternaries > 0 => {
                l.ternaries -= 1;
                self.found(Next::Expression, Last::Other);
            }
            b':' if matches!(l.kind, Kind::Block | Kind::Brace) => {
                l.prefix = l.chain;
                self.found(Next::Either, Last::Other);
            }
            _ => self.found(Next::Expression, Last::Other),
        }
    }

    /// An escaped letter of a name. One of a keyword is an error that the parser reports and reads on
    /// from, and what it reads then is not known. All letters of keywords are small ones of ASCII.
    fn escape(&mut self) -> Option<()> {
        let rest = self.text[self.at..].strip_prefix(b"\\u")?;
        let (digits, len) = match rest.strip_prefix(b"{") {
            Some(r) => {
                let n = r.iter().take(7).position(|&b| b == b'}')?;
                (&r[..n], n + 4)
            }
            None => (rest.get(..4)?, 6),
        };
        let mut code = 0;
        for &d in digits {
            code = code * 16 + char::from(d).to_digit(16)?;
        }
        let c = char::from_u32(code)?;
        if c.is_ascii_lowercase() || !(c.is_alphanumeric() || matches!(c, '_' | '$')) {
            return None;
        }
        self.at += len;
        Some(())
    }

    fn word(&mut self) -> Option<()> {
        let start = self.at;
        while let Some(&b) = self.text.get(self.at) {
            match b {
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'$' | b'#' => self.at += 1,
                b'\\' => self.escape()?,
                0x80.. => match self.blank() {
                    Some(n) if self.at == start => {
                        self.at += n;
                        return Some(());
                    }
                    Some(_) => break,
                    None => self.at += 1,
                },
                _ => break,
            }
        }
        let word = &self.text[start..self.at];
        if self.last == Last::Dot {
            self.found(Next::Operator, Last::Operand);
            return Some(());
        }
        match word {
            b"in" | b"instanceof" => {
                self.deeper(1);
                self.found(Next::Expression, Last::Other);
            }
            b"else" => {
                self.go_on();
                self.prefix();
            }
            b"while" => {
                if self.ends_do() {
                    self.go_on();
                    self.found(Next::Operator, Last::Tail);
                } else {
                    self.operand_starts();
                    self.deeper(1);
                    self.found(Next::Operator, Last::Control);
                }
            }
            b"catch" => {
                self.deeper(1);
                self.found(Next::Statement, Last::Control);
            }
            b"finally" => {
                self.deeper(1);
                self.prefix();
            }
            // A name where an expression or a statement begins
            b"of" if matches!(self.next, Next::Operator | Next::Unknown) => self.found(Next::Unknown, Last::Operand),
            b"extends" => {
                self.deeper(1);
                self.found(Next::Expression, Last::Extends);
            }
            _ => {
                self.operand_starts();
                self.begins(word);
            }
        }
        Some(())
    }

    /// `else`, and the `while` of a `do`, belong to a statement whose first part has ended.
    fn go_on(&mut self) {
        if self.next == Next::Statement && self.last == Last::Other {
            let l = self.top();
            l.chain = l.chain.max(l.ended);
        }
        self.deeper(1);
    }

    /// Whether a `while` here belongs to a `do`: one may be open, and its statement has ended.
    fn ends_do(&mut self) -> bool {
        let inside = self.next == Next::Statement && self.last == Last::Other;
        let l = self.top();
        let ends = l.dos > 0 && !(inside && l.chain > 0);
        l.dos -= usize::from(ends);
        ends
    }

    /// A word that is not an operator behind an operand.
    fn begins(&mut self, word: &[u8]) {
        let next = self.next;
        // `async` does not decide what the `function` behind it is
        let place = match next {
            Next::Statement | Next::Expression => next,
            _ => Next::Unknown,
        };
        let after = match place {
            Next::Statement => Next::Statement,
            Next::Expression => Next::Operator,
            _ => Next::Unknown,
        };
        match word {
            b"function" => {
                self.deeper(1);
                self.top().function = Some(after);
                self.found(Next::Operator, Last::Other);
            }
            b"class" => {
                self.deeper(1);
                self.top().class = Some(after);
                self.found(Next::Operator, Last::Other);
            }
            b"if" | b"with" | b"switch" => {
                self.deeper(1);
                self.found(Next::Operator, Last::Control);
            }
            b"for" => {
                self.deeper(1);
                self.found(Next::Operator, Last::For);
            }
            b"await" if self.last == Last::For => self.found(Next::Operator, Last::For),
            b"do" | b"try" => {
                self.deeper(1);
                self.top().dos += usize::from(word == b"do");
                self.prefix();
            }
            b"throw" | b"case" | b"typeof" | b"void" | b"delete" | b"new" => {
                self.deeper(1);
                self.found(Next::Expression, Last::Other);
            }
            b"return" => {
                self.deeper(1);
                self.found(Next::Expression, Last::Alone);
            }
            b"default" | b"export" | b"import" => {
                self.deeper(1);
                self.found(Next::Either, Last::Other);
            }
            b"var" | b"const" => self.found(Next::Operator, Last::Other),
            b"await" | b"yield" => {
                self.deeper(1);
                self.found(Next::Unknown, if word == b"yield" { Last::Alone } else { Last::Other });
            }
            _ => self.found(Next::Operator, Last::Operand),
        }
    }

    /// The bytes of the blank that is not ASCII at `at`.
    fn blank(&self) -> Option<usize> {
        let rest = &self.text[self.at..];
        let n = match rest[0] {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            _ => return None,
        };
        let c = core::str::from_utf8(rest.get(..n)?).ok()?.chars().next()?;
        (c.is_whitespace() || c == '\u{FEFF}').then_some(n)
    }

    /// What may nest in the text from `at` on, wherever its strings, comments and brackets end.
    fn rest(&self) -> usize {
        const WORDS: [&[u8]; 24] = [
            b"if",
            b"else",
            b"for",
            b"while",
            b"do",
            b"with",
            b"try",
            b"switch",
            b"case",
            b"default",
            b"function",
            b"class",
            b"extends",
            b"new",
            b"typeof",
            b"void",
            b"delete",
            b"await",
            b"yield",
            b"in",
            b"instanceof",
            b"return",
            b"throw",
            b"async",
        ];
        let is_word = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | 0x80..);
        // An escape that the text ends in was taken to be longer than it is
        let rest = self.text.get(self.at..).unwrap_or_default();
        rest.chunk_by(|a, b| is_word(a) && is_word(b))
            .filter(|t| match t[0] {
                b')' | b']' | b'}' | b';' | b',' | b'"' | b'\'' | b'\\' | b'#' | b'@' | b' ' | b'\t' | b'\r' | b'\n' => false,
                b if is_word(&b) => WORDS.contains(t),
                _ => true,
            })
            .count()
    }
}

#[cfg(test)]
#[path = "../../tests/unit/nesting.rs"]
mod tests;
