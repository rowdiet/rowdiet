//! Tolerant statement splitter. Never fails: understands PG quoting (dollar quotes, E-strings,
//! doubled quotes, nested block comments) just enough to find top-level semicolons and 1-based
//! line numbers.
//!
//! Three things in a file are no statements that a migration runs: `psql` commands, the rows of a
//! `COPY … FROM stdin`, and the half that undoes the migration.

/// One top-level statement found by [`split`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawStatement {
    /// The statement text, whitespace-trimmed, terminating semicolon excluded. Comments before
    /// the first content byte are dropped; interior comments stay.
    pub text: String,
    /// Where `text` begins in the source, bytes.
    pub start: usize,
    /// 1-based line where the statement's content begins.
    pub line: u32,
    /// A `rowdiet:ignore` comment stands in the statement, above it, or on the line where it ends.
    pub ignored: bool,
}

/// Byte cursor with 1-based line tracking. The `skip_*` helpers each consume one lexical
/// construct and leave the cursor just past it. All scanners below walk through this one impl, so
/// their quoting rules cannot drift apart.
struct Cursor<'a> {
    b: &'a [u8],
    i: usize,
    line: u32,
}

impl<'a> Cursor<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            b: text.as_bytes(),
            i: 0,
            line: 1,
        }
    }

    fn done(&self) -> bool {
        self.i >= self.b.len()
    }

    fn at(&self) -> u8 {
        self.b[self.i]
    }

    fn starts(&self, pair: &[u8]) -> bool {
        self.b[self.i..].starts_with(pair)
    }

    /// Advance one byte, counting newlines. Saturates at the end of input.
    fn bump(&mut self) {
        if let Some(&c) = self.b.get(self.i) {
            if c == b'\n' {
                self.line += 1;
            }
            self.i += 1;
        }
    }

    /// Stops at the newline (counted by the caller's next bump) or at end of input. For Postgres a line also ends
    /// at a carriage return.
    fn skip_line(&mut self) {
        while !self.done() && !matches!(self.at(), b'\n' | b'\r') {
            self.i += 1;
        }
    }

    /// The rows behind a `COPY … FROM stdin;`, with the line `\.` that ends them.
    fn skip_copied_rows(&mut self) {
        let end = self.b[self.i..].windows(3).position(|bytes| bytes == b"\n\\.");
        for _ in 0..end.map_or(0, |start| start + 3) {
            self.bump();
        }
    }

    /// `{{ schema }}` in a template, or the rest of the line when no brace closes it there.
    fn skip_braces(&mut self) {
        let mut depth = 0;
        while !self.done() && self.at() != b'\n' {
            match self.at() {
                b'{' => depth += 1,
                b'}' => depth -= 1,
                _ => {}
            }
            self.i += 1;
            if depth == 0 {
                return;
            }
        }
    }

    /// PG block comments nest, unlike C.
    fn skip_block_comment(&mut self) {
        let mut depth = 1u32;
        self.i += 2;
        while !self.done() && depth > 0 {
            if self.starts(b"/*") {
                depth += 1;
                self.i += 2;
            } else if self.starts(b"*/") {
                depth -= 1;
                self.i += 2;
            } else {
                self.bump();
            }
        }
    }

    /// Cursor sits on the opening quote. Backslash escapes only in E'..' strings
    /// (standard_conforming_strings default); doubled '' always.
    fn skip_single_quoted(&mut self) {
        let estring =
            self.i > 0 && matches!(self.b[self.i - 1], b'e' | b'E') && (self.i < 2 || !ident_byte(self.b[self.i - 2]));
        self.bump();
        while !self.done() {
            match self.at() {
                b'\\' if estring => {
                    self.bump();
                    self.bump();
                }
                b'\'' if self.starts(b"''") => {
                    self.bump();
                    self.bump();
                }
                b'\'' => {
                    self.bump();
                    return;
                }
                _ => self.bump(),
            }
        }
    }

    /// A doubled quote ends one name and begins another, which comes to the same here.
    fn skip_double_quoted(&mut self) {
        self.bump();
        while !self.done() && self.at() != b'"' {
            self.bump();
        }
        self.bump();
    }

    /// False when the cursor sits on neither a comment nor a quote.
    fn skip_comment_or_quoted(&mut self) -> bool {
        match self.at() {
            b'-' if self.starts(b"--") => self.skip_line(),
            b'/' if self.starts(b"/*") => self.skip_block_comment(),
            b'\'' => self.skip_single_quoted(),
            b'"' => self.skip_double_quoted(),
            b'$' => return self.skip_dollar_quoted(),
            _ => return false,
        }
        true
    }

    /// Cursor sits on a `$`. False when it opens no tag (`$1` stays a parameter) — the caller
    /// bumps past it as plain content. An unterminated body swallows the rest of the input.
    fn skip_dollar_quoted(&mut self) -> bool {
        let Some(tag_end) = dollar_tag_end(self.b, self.i) else {
            return false;
        };
        let tag = &self.b[self.i..tag_end];
        self.i = tag_end;
        while !self.done() {
            if self.b[self.i..].starts_with(tag) {
                self.i += tag.len();
                return true;
            }
            self.bump();
        }
        true
    }
}

/// Split `sql` at top-level semicolons, and return the statements that run when the migration does.
/// Never fails: comment-only stretches yield nothing, and a trailing statement without a semicolon
/// is still returned.
pub fn split(sql: &str) -> Vec<RawStatement> {
    let byte_order_mark = '\u{feff}';
    let mut c = Cursor::new(sql);
    c.i = sql.len() - sql.strip_prefix(byte_order_mark).unwrap_or(sql).len();
    let mut out = Splitter::new(sql);
    let last_rows = sql.rfind("\n\\.");
    while !c.done() {
        match c.at() {
            b'-' if c.starts(b"--") => {
                let (start, line) = (c.i, c.line);
                c.skip_line();
                let comment = &sql[start..c.i];
                if is_ignore(comment) {
                    out.ignore(line);
                } else {
                    out.mark(comment, start, line);
                }
            }
            b'/' if c.starts(b"/*") => {
                let (start, line) = (c.i, c.line);
                c.skip_block_comment();
                if is_ignore(&sql[start..c.i]) {
                    out.ignore(line);
                }
            }
            b';' => {
                let reads_rows = out.open.is_some_and(|(start, _)| copies_from_stdin(&sql[start..c.i]));
                out.end_statement(c.i, c.line);
                c.bump();
                if reads_rows && last_rows.is_some_and(|end| c.i <= end) {
                    c.skip_copied_rows();
                }
            }
            // `\connect app`: SQL has no backslash outside of quotes.
            b'\\' => {
                out.end_statement(c.i, c.line);
                c.skip_line();
            }
            w if w.is_ascii_whitespace() => c.bump(),
            _ => {
                out.open.get_or_insert((c.i, c.line));
                if !c.skip_comment_or_quoted() {
                    c.bump();
                }
            }
        }
    }
    out.end_statement(sql.len(), c.line);
    out.statements
}

/// Collects the statements, and finds the one that each `rowdiet:ignore` is about.
struct Splitter<'a> {
    sql: &'a str,
    statements: Vec<RawStatement>,
    /// Start and line of the statement being read.
    open: Option<(usize, u32)>,
    /// The line of the last semicolon.
    ended_on: u32,
    /// An ignore comment was seen for the statement being read, or for the next one.
    ignored: bool,
    /// What follows undoes the migration.
    undoes: bool,
}

impl<'a> Splitter<'a> {
    fn new(sql: &'a str) -> Self {
        Self {
            sql,
            statements: Vec::new(),
            open: None,
            ended_on: 0,
            ignored: false,
            undoes: false,
        }
    }

    /// An ignore comment that begins on `line`.
    fn ignore(&mut self, line: u32) {
        if self.undoes {
            return;
        }
        match self.statements.last_mut() {
            Some(ended) if self.open.is_none() && self.ended_on == line => ended.ignored = true,
            _ => self.ignored = true,
        }
    }

    /// A comment that begins one half of the file: the one that runs, or the one that undoes it. The marks
    /// are those of goose, sql-migrate, micrate, dbmate, Play, rambler, shmig, node-pg-migrate, MyBatis
    /// Migrations, tern and Atlas, and a handwritten `-- Up` and `-- Down`.
    fn mark(&mut self, comment: &str, start: usize, line: u32) {
        const UP: [&str; 6] = [
            "+goose up",
            "+migrate up",
            "+micrate up",
            "migrate:up",
            "!ups",
            "rambler up",
        ];
        const DOWN: [&str; 8] = [
            "+goose down",
            "+migrate down",
            "+micrate down",
            "migrate:down",
            "!downs",
            "rambler down",
            "//@undo",
            "create above / drop below",
        ];
        let text = comment.split('(').next().unwrap_or_default();
        let text = text.trim_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '=' | ':'));
        let text = text.to_ascii_lowercase();
        let begins = |marks: &[&str]| marks.iter().any(|mark| text.starts_with(mark));
        let on_its_own = self.open.is_none() && self.ended_on != line;
        // Above all statements it is a heading, with the way back as a comment.
        let behind_statements = self.open.is_some() || !self.statements.is_empty();
        let names_a_part = comment.trim_end().ends_with("--");
        let undoes = match text.as_str() {
            "up migration" => false,
            "migration.sql" if names_a_part => false,
            "up" if on_its_own => false,
            "down.sql" if names_a_part => true,
            "down migration" if behind_statements => true,
            "down" if behind_statements && on_its_own => true,
            _ if begins(&UP) => false,
            _ if begins(&DOWN) => true,
            _ => return,
        };
        self.end_statement(start, line);
        self.undoes = undoes;
    }

    fn end_statement(&mut self, end: usize, line: u32) {
        let Some((start, first_line)) = self.open.take() else {
            return;
        };
        self.ended_on = line;
        let ignored = std::mem::take(&mut self.ignored);
        if self.undoes {
            return;
        }
        let text = self.sql[start..end].trim_start();
        self.statements.push(RawStatement {
            text: text.trim_end().to_string(),
            start: end - text.len(),
            line: first_line,
            ignored,
        });
    }
}

/// Whether a comment says `rowdiet:ignore`, alone or next to a reason. Any case and separator will do,
/// because a mistake in it would go unnoticed.
fn is_ignore(comment: &str) -> bool {
    comment.to_ascii_lowercase().split("rowdiet").skip(1).any(|rest| {
        rest.trim_start_matches([':', '-', '_', ' '])
            .strip_prefix("ignore")
            .is_some_and(|rest| !rest.bytes().next().is_some_and(ident_byte))
    })
}

fn copies_from_stdin(statement: &str) -> bool {
    let mut words = words(statement);
    words.next().is_some_and(|word| word.eq_ignore_ascii_case("copy"))
        && words.any(|word| word.eq_ignore_ascii_case("stdin"))
}

fn ident_byte(c: u8) -> bool {
    c == b'_' || c.is_ascii_alphanumeric() || c >= 0x80
}

/// The words of a statement, without the comments and the punctuation between them.
pub(crate) fn words(text: &str) -> impl Iterator<Item = &str> {
    let words = tokens(text).map(|(_, token)| token);
    words.filter(|token| !matches!(*token, "(" | ")" | "," | ";" | "*"))
}

/// The words of a text and the punctuation that parts them, each with its line. A name keeps its double quotes, a
/// template its braces, and a text in quotes is one token.
pub(crate) fn tokens(text: &str) -> impl Iterator<Item = (u32, &str)> {
    let mut c = Cursor::new(text);
    std::iter::from_fn(move || {
        while !c.done() {
            match c.at() {
                b'-' if c.starts(b"--") => c.skip_line(),
                b'/' if c.starts(b"/*") => c.skip_block_comment(),
                byte if byte.is_ascii_whitespace() => c.bump(),
                _ => break,
            }
        }
        let (start, line) = (c.i, c.line);
        while !c.done() && !c.at().is_ascii_whitespace() && !c.starts(b"--") && !c.starts(b"/*") {
            let opens_text = c.at() == b'\'' || dollar_tag_end(c.b, c.i).is_some();
            if opens_text || b"(),;*".contains(&c.at()) {
                if c.i == start && !c.skip_comment_or_quoted() {
                    c.bump();
                }
                break;
            }
            match c.at() {
                b'"' => c.skip_double_quoted(),
                b'{' => c.skip_braces(),
                _ => c.bump(),
            }
        }
        (start < c.i).then(|| (line, &text[start..c.i]))
    })
}

/// The text between the quotes of a token: a string, or the body of a function.
pub(crate) fn unquoted(token: &str) -> Option<&str> {
    let open = match token.starts_with('\'') {
        true => 1,
        false => dollar_tag_end(token.as_bytes(), 0)?,
    };
    let (quote, text) = token.split_at(open);
    Some(text.strip_suffix(quote).unwrap_or(text))
}

/// Where each of the `words` in `text` begins. Comments and quotes are left out.
pub(crate) fn find_words<'a>(text: &'a str, words: &'a [&str]) -> impl Iterator<Item = usize> + 'a {
    let mut c = Cursor::new(text);
    std::iter::from_fn(move || {
        while !c.done() {
            let start = c.i;
            while !c.done() && ident_byte(c.at()) {
                c.i += 1;
            }
            let word = &text[start..c.i];
            if words.iter().any(|wanted| wanted.eq_ignore_ascii_case(word)) {
                return Some(start);
            }
            if word.is_empty() && !c.skip_comment_or_quoted() {
                c.bump();
            }
        }
        None
    })
}

/// Stands for each byte of a comment in a [`mask`]. Postgres takes no source with a NUL character.
pub(crate) const COMMENT: char = '\0';

/// `text` up to the first statement behind byte `end`, byte for byte, with [`COMMENT`]s for the comments and other
/// characters for what is in quotes. So each comma, parenthesis and line end that is left stands between two parts of
/// the statement.
pub(crate) fn mask(text: &str, end: usize) -> String {
    let mut c = Cursor::new(text);
    let mut mask = String::new();
    while !c.done() {
        let (start, first) = (c.i, char::from(c.at()));
        let shown = if c.skip_comment_or_quoted() {
            if matches!(first, '-' | '/') { COMMENT } else { '"' }
        } else {
            c.bump();
            if first.is_ascii() { first } else { '"' }
        };
        if start >= end && shown != COMMENT && shown != ';' && !shown.is_ascii_whitespace() {
            break;
        }
        mask.extend(std::iter::repeat_n(shown, c.i - start));
    }
    mask
}

/// The statements in the first dollar-quoted body of `text` (`$tag$ … $tag$`), with lines that count
/// from the start of `text`. Used to look inside `DO` blocks; None when the body is absent or
/// unterminated.
pub fn split_dollar_body(text: &str) -> Option<Vec<RawStatement>> {
    let (body, line) = dollar_quoted_body(text)?;
    let mut statements = split(body);
    for statement in &mut statements {
        statement.line += line - 1;
    }
    Some(statements)
}

/// The body and the line on which it begins. Comment/string-aware up to the opening tag.
fn dollar_quoted_body(text: &str) -> Option<(&str, u32)> {
    let mut c = Cursor::new(text);
    while !c.done() {
        if let Some(tag_end) = dollar_tag_end(c.b, c.i) {
            let close = text[tag_end..].find(&text[c.i..tag_end])?;
            return Some((&text[tag_end..tag_end + close], c.line));
        }
        if !c.skip_comment_or_quoted() {
            c.bump();
        }
    }
    None
}

/// `$tag$`, where the tag can be empty and never starts with a digit (`$1` is a parameter, and the name
/// `a$b$c` has none). Returns the index just past the closing `$` of the opening tag.
fn dollar_tag_end(b: &[u8], start: usize) -> Option<usize> {
    let in_a_name = start > 0 && ident_byte(b[start - 1]);
    let tag = b[start..].strip_prefix(b"$").filter(|_| !in_a_name)?;
    let name = tag.split(|&c| !ident_byte(c)).next()?;
    let closed = tag.get(name.len()) == Some(&b'$') && !name.first().is_some_and(u8::is_ascii_digit);
    closed.then_some(start + name.len() + 2)
}

#[cfg(test)]
mod tests;
