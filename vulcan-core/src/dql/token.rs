use crate::resource_limits::WikilinkEndIndex;

#[derive(Debug, Clone, PartialEq)]
pub enum DqlToken {
    Table,
    List,
    Task,
    Calendar,
    From,
    Where,
    Sort,
    Group,
    By,
    Flatten,
    Limit,
    Asc,
    Desc,
    Ascending,
    Descending,
    And,
    Or,
    Not,
    Without,
    Id,
    As,
    Null,
    True,
    False,
    Number(f64),
    Str(String),
    Ident(String),
    Tag(String),
    Wikilink(String),
    DateLiteral(String),
    DurationLiteral(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    FatArrow,
    Eq,
    EqEq,
    Ne,
    Gt,
    Lt,
    Ge,
    Le,
    Bang,
    Dot,
    Comma,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Colon,
    Eof,
}

#[derive(Clone)]
pub struct DqlTokenizer<'a> {
    source: &'a str,
    bytes: &'a [u8],
    pos: usize,
    wikilink_ends: WikilinkEndIndex,
    /// The last token was `AS`: as in Dataview, the name after it is an
    /// identifier even when it spells a keyword, and keeps its case.
    after_as: bool,
}

impl<'a> DqlTokenizer<'a> {
    #[must_use]
    pub fn new(source: &'a str) -> Self {
        Self {
            source,
            bytes: source.as_bytes(),
            pos: 0,
            wikilink_ends: WikilinkEndIndex::new(source.as_bytes()),
            after_as: false,
        }
    }

    #[allow(clippy::too_many_lines)]
    pub fn next_token(&mut self) -> Result<DqlToken, String> {
        self.skip_whitespace();

        if self.pos >= self.bytes.len() {
            return Ok(DqlToken::Eof);
        }

        let ch = self.bytes[self.pos];
        let token = match ch {
            b'!' if self.peek_next() == Some(b'[')
                && self.bytes.get(self.pos + 2) == Some(&b'[')
                && self.wikilink_ends.end(self.bytes, self.pos).is_some() =>
            {
                self.read_wikilink()?
            }
            b'(' => {
                self.pos += 1;
                DqlToken::LParen
            }
            b')' => {
                self.pos += 1;
                DqlToken::RParen
            }
            b'[' if self.peek_next() == Some(b'[')
                && self.wikilink_ends.end(self.bytes, self.pos).is_some() =>
            {
                self.read_wikilink()?
            }
            b'[' => {
                self.pos += 1;
                DqlToken::LBracket
            }
            b']' => {
                self.pos += 1;
                DqlToken::RBracket
            }
            b'.' => {
                self.pos += 1;
                DqlToken::Dot
            }
            b'{' => {
                self.pos += 1;
                DqlToken::LBrace
            }
            b'}' => {
                self.pos += 1;
                DqlToken::RBrace
            }
            b':' => {
                self.pos += 1;
                DqlToken::Colon
            }
            // Dataview spells `and` and `or` as `&` and `|` too.
            b'&' => {
                self.pos += 1;
                DqlToken::And
            }
            b'|' => {
                self.pos += 1;
                DqlToken::Or
            }
            b',' => {
                self.pos += 1;
                DqlToken::Comma
            }
            b'+' => {
                self.pos += 1;
                DqlToken::Plus
            }
            b'-' => {
                self.pos += 1;
                DqlToken::Minus
            }
            b'*' => {
                self.pos += 1;
                DqlToken::Star
            }
            b'/' => {
                self.pos += 1;
                DqlToken::Slash
            }
            b'%' => {
                self.pos += 1;
                DqlToken::Percent
            }
            b'=' if self.peek_next() == Some(b'>') => {
                self.pos += 2;
                DqlToken::FatArrow
            }
            b'=' if self.peek_next() == Some(b'=') => {
                self.pos += 2;
                DqlToken::EqEq
            }
            b'=' => {
                self.pos += 1;
                DqlToken::Eq
            }
            b'!' if self.peek_next() == Some(b'=') => {
                self.pos += 2;
                DqlToken::Ne
            }
            b'!' => {
                self.pos += 1;
                DqlToken::Bang
            }
            b'>' if self.peek_next() == Some(b'=') => {
                self.pos += 2;
                DqlToken::Ge
            }
            b'>' => {
                self.pos += 1;
                DqlToken::Gt
            }
            b'<' if self.peek_next() == Some(b'=') => {
                self.pos += 2;
                DqlToken::Le
            }
            b'<' => {
                self.pos += 1;
                DqlToken::Lt
            }
            b'"' | b'\'' => self.read_string(ch)?,
            b'#' => self.read_tag()?,
            b'0'..=b'9' => self
                .read_date_literal()
                .or_else(|| self.read_duration_literal())
                .unwrap_or_else(|| self.read_number()),
            _ if is_ident_start(ch)
                || (!ch.is_ascii()
                    && crate::expression::token::identifier_end(self.source, self.pos)
                        .is_some()) =>
            {
                self.read_identifier()
            }
            _ => {
                return Err(format!(
                    "unexpected character '{}' at position {}",
                    self.source[self.pos..]
                        .chars()
                        .next()
                        .unwrap_or(char::from(ch)),
                    self.pos
                ));
            }
        };

        self.after_as = token == DqlToken::As;
        Ok(token)
    }

    /// Skips whitespace and `//` comments, which as in Dataview run to the
    /// end of the line and start a line or follow whitespace.
    fn skip_whitespace(&mut self) {
        loop {
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
                self.pos += 1;
            }
            let after_space = self.pos == 0 || self.bytes[self.pos - 1].is_ascii_whitespace();
            if after_space && self.bytes[self.pos..].starts_with(b"//") {
                while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\n' {
                    self.pos += 1;
                }
            } else {
                return;
            }
        }
    }

    fn peek_next(&self) -> Option<u8> {
        self.bytes.get(self.pos + 1).copied()
    }

    fn read_string(&mut self, quote: u8) -> Result<DqlToken, String> {
        self.pos += 1;
        // Quotes and escapes are ASCII, so collecting raw bytes never splits
        // a multi-byte character and the result stays valid UTF-8.
        let mut bytes = Vec::new();
        while self.pos < self.bytes.len() {
            let ch = self.bytes[self.pos];
            if ch == quote {
                self.pos += 1;
                return Ok(DqlToken::Str(String::from_utf8(bytes).unwrap_or_else(
                    |error| String::from_utf8_lossy(error.as_bytes()).into_owned(),
                )));
            }
            if ch == b'\\' && self.pos + 1 < self.bytes.len() {
                self.pos += 1;
                let escaped = self.bytes[self.pos];
                match escaped {
                    b'n' => bytes.push(b'\n'),
                    b't' => bytes.push(b'\t'),
                    b'r' => bytes.push(b'\r'),
                    b'\\' => bytes.push(b'\\'),
                    _ if escaped == quote => bytes.push(quote),
                    _ => {
                        bytes.push(b'\\');
                        bytes.push(escaped);
                    }
                }
            } else {
                bytes.push(ch);
            }
            self.pos += 1;
        }
        Err("unterminated string literal".to_string())
    }

    /// A tag as Dataview reads one: `#`, then anything but whitespace,
    /// ASCII punctuation other than `-`, `_`, and `/`, and the general and
    /// supplemental punctuation blocks.
    fn read_tag(&mut self) -> Result<DqlToken, String> {
        let start = self.pos;
        self.pos += 1;
        for ch in self.source[self.pos..].chars() {
            let excluded = ch.is_whitespace()
                || ('\u{2000}'..='\u{206f}').contains(&ch)
                || ('\u{2e00}'..='\u{2e7f}').contains(&ch)
                || "'!\"#$%&()*+,.:;<=>?@^`{|}~[]\\".contains(ch);
            if excluded {
                break;
            }
            self.pos += ch.len_utf8();
        }

        if self.pos == start + 1 {
            return Err(format!("invalid tag at position {start}"));
        }

        Ok(DqlToken::Tag(self.source[start..self.pos].to_string()))
    }

    fn read_wikilink(&mut self) -> Result<DqlToken, String> {
        let start = self.pos;
        let end = self
            .wikilink_ends
            .end(self.bytes, start)
            .ok_or_else(|| format!("invalid wikilink at position {start}"))?;
        self.pos = end;
        Ok(DqlToken::Wikilink(self.source[start..end].to_string()))
    }

    fn read_number(&mut self) -> DqlToken {
        let start = self.pos;
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        if self.pos < self.bytes.len()
            && self.bytes[self.pos] == b'.'
            && self.pos + 1 < self.bytes.len()
            && self.bytes[self.pos + 1].is_ascii_digit()
        {
            self.pos += 1;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
        }

        DqlToken::Number(self.source[start..self.pos].parse().unwrap_or(0.0))
    }

    fn read_date_literal(&mut self) -> Option<DqlToken> {
        let start = self.pos;
        let bytes = &self.bytes[start..];

        if bytes.len() < 7
            || !bytes[0..4].iter().all(u8::is_ascii_digit)
            || bytes[4] != b'-'
            || !bytes[5].is_ascii_digit()
            || !bytes[6].is_ascii_digit()
        {
            return None;
        }

        let mut end = 7;
        if bytes.len() >= 10
            && bytes[7] == b'-'
            && bytes[8].is_ascii_digit()
            && bytes[9].is_ascii_digit()
        {
            end = 10;
        }

        if matches!(bytes.get(end), Some(b'T')) {
            let mut time_end = end + 1;
            let mut saw_digit = false;
            while time_end < bytes.len()
                && (bytes[time_end].is_ascii_digit()
                    || matches!(bytes[time_end], b':' | b'.' | b'Z' | b'+' | b'-'))
            {
                saw_digit |= bytes[time_end].is_ascii_digit();
                time_end += 1;
            }
            if saw_digit {
                end = crate::expression::token::bracketed_zone_end(bytes, time_end);
            }
        }

        if bytes
            .get(end)
            .is_some_and(|ch| is_ident_continue(*ch) || matches!(ch, b'.' | b':' | b'/'))
        {
            return None;
        }

        self.pos = start + end;
        Some(DqlToken::DateLiteral(
            self.source[start..self.pos].to_string(),
        ))
    }

    fn read_duration_literal(&mut self) -> Option<DqlToken> {
        let start = self.pos;
        let mut scan = start;
        let end = loop {
            let number_start = scan;
            while scan < self.bytes.len()
                && (self.bytes[scan].is_ascii_digit() || self.bytes[scan] == b'.')
            {
                scan += 1;
            }
            if number_start == scan {
                return None;
            }

            while scan < self.bytes.len() && self.bytes[scan].is_ascii_whitespace() {
                scan += 1;
            }

            let unit_start = scan;
            while scan < self.bytes.len() && self.bytes[scan].is_ascii_alphabetic() {
                scan += 1;
            }
            if unit_start == scan || !is_duration_unit(&self.source[unit_start..scan]) {
                return None;
            }
            let unit_end = scan;

            let mut separator_scan = scan;
            while separator_scan < self.bytes.len()
                && self.bytes[separator_scan].is_ascii_whitespace()
            {
                separator_scan += 1;
            }
            if separator_scan < self.bytes.len() && self.bytes[separator_scan] == b',' {
                separator_scan += 1;
                while separator_scan < self.bytes.len()
                    && self.bytes[separator_scan].is_ascii_whitespace()
                {
                    separator_scan += 1;
                }
            }

            if separator_scan < self.bytes.len() && self.bytes[separator_scan].is_ascii_digit() {
                scan = separator_scan;
                continue;
            }

            break unit_end;
        };

        if self
            .bytes
            .get(end)
            .is_some_and(|ch| is_ident_continue(*ch) || matches!(ch, b'.' | b':' | b'/'))
        {
            return None;
        }

        self.pos = end;
        Some(DqlToken::DurationLiteral(
            self.source[start..self.pos].to_string(),
        ))
    }

    fn read_identifier(&mut self) -> DqlToken {
        let start = self.pos;
        self.pos =
            crate::expression::token::identifier_end(self.source, start).unwrap_or(start + 1);

        let text = &self.source[start..self.pos];
        if self.after_as {
            return DqlToken::Ident(text.to_string());
        }
        match text.to_ascii_uppercase().as_str() {
            "TABLE" => DqlToken::Table,
            "LIST" => DqlToken::List,
            "TASK" => DqlToken::Task,
            "CALENDAR" => DqlToken::Calendar,
            "FROM" => DqlToken::From,
            "WHERE" => DqlToken::Where,
            "SORT" => DqlToken::Sort,
            "GROUP" => DqlToken::Group,
            "BY" => DqlToken::By,
            "FLATTEN" => DqlToken::Flatten,
            "LIMIT" => DqlToken::Limit,
            "ASC" => DqlToken::Asc,
            "DESC" => DqlToken::Desc,
            "ASCENDING" => DqlToken::Ascending,
            "DESCENDING" => DqlToken::Descending,
            "AND" => DqlToken::And,
            "OR" => DqlToken::Or,
            "NOT" => DqlToken::Not,
            "WITHOUT" => DqlToken::Without,
            "ID" => DqlToken::Id,
            "AS" => DqlToken::As,
            "NULL" => DqlToken::Null,
            "TRUE" => DqlToken::True,
            "FALSE" => DqlToken::False,
            _ => DqlToken::Ident(text.to_string()),
        }
    }
}

fn is_ident_start(ch: u8) -> bool {
    ch.is_ascii_alphabetic() || ch == b'_'
}

fn is_ident_continue(ch: u8) -> bool {
    ch.is_ascii_alphanumeric() || ch == b'_' || ch == b'-'
}

fn is_duration_unit(unit: &str) -> bool {
    matches!(
        unit.to_ascii_lowercase().as_str(),
        "ms" | "msec"
            | "msecs"
            | "millisecond"
            | "milliseconds"
            | "s"
            | "sec"
            | "secs"
            | "second"
            | "seconds"
            | "m"
            | "min"
            | "mins"
            | "minute"
            | "minutes"
            | "h"
            | "hr"
            | "hrs"
            | "hour"
            | "hours"
            | "d"
            | "day"
            | "days"
            | "w"
            | "wk"
            | "wks"
            | "week"
            | "weeks"
            | "mo"
            | "mos"
            | "month"
            | "months"
            | "y"
            | "yr"
            | "yrs"
            | "year"
            | "years"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokenize(input: &str) -> Vec<DqlToken> {
        let mut tokenizer = DqlTokenizer::new(input);
        let mut tokens = Vec::new();
        loop {
            let token = tokenizer.next_token().unwrap();
            if token == DqlToken::Eof {
                break;
            }
            tokens.push(token);
        }
        tokens
    }

    #[test]
    fn tokenizes_query_keywords_case_insensitively() {
        assert_eq!(
            tokenize("table without id from #project sort file.name ascending limit 10"),
            vec![
                DqlToken::Table,
                DqlToken::Without,
                DqlToken::Id,
                DqlToken::From,
                DqlToken::Tag("#project".to_string()),
                DqlToken::Sort,
                DqlToken::Ident("file".to_string()),
                DqlToken::Dot,
                DqlToken::Ident("name".to_string()),
                DqlToken::Ascending,
                DqlToken::Limit,
                DqlToken::Number(10.0),
            ]
        );
    }

    #[test]
    fn tokenizes_group_by_flatten_and_aliases() {
        assert_eq!(
            tokenize("GROUP BY (status) AS \"State\" FLATTEN file.tasks AS task"),
            vec![
                DqlToken::Group,
                DqlToken::By,
                DqlToken::LParen,
                DqlToken::Ident("status".to_string()),
                DqlToken::RParen,
                DqlToken::As,
                DqlToken::Str("State".to_string()),
                DqlToken::Flatten,
                DqlToken::Ident("file".to_string()),
                DqlToken::Dot,
                DqlToken::Ident("tasks".to_string()),
                DqlToken::As,
                DqlToken::Ident("task".to_string()),
            ]
        );
    }

    #[test]
    fn tokenizes_sources_with_tags_links_and_functions() {
        assert_eq!(
            tokenize("FROM (#project/sub OR [[]]) AND outgoing([[Alpha]])"),
            vec![
                DqlToken::From,
                DqlToken::LParen,
                DqlToken::Tag("#project/sub".to_string()),
                DqlToken::Or,
                DqlToken::Wikilink("[[]]".to_string()),
                DqlToken::RParen,
                DqlToken::And,
                DqlToken::Ident("outgoing".to_string()),
                DqlToken::LParen,
                DqlToken::Wikilink("[[Alpha]]".to_string()),
                DqlToken::RParen,
            ]
        );
    }

    #[test]
    fn tokenizes_where_expressions_and_literals() {
        assert_eq!(
            tokenize("WHERE due <= date(2026-04-18) AND effort > dur(1d 3h)"),
            vec![
                DqlToken::Where,
                DqlToken::Ident("due".to_string()),
                DqlToken::Le,
                DqlToken::Ident("date".to_string()),
                DqlToken::LParen,
                DqlToken::DateLiteral("2026-04-18".to_string()),
                DqlToken::RParen,
                DqlToken::And,
                DqlToken::Ident("effort".to_string()),
                DqlToken::Gt,
                DqlToken::Ident("dur".to_string()),
                DqlToken::LParen,
                DqlToken::DurationLiteral("1d 3h".to_string()),
                DqlToken::RParen,
            ]
        );
    }

    #[test]
    fn tokenizes_lambda_expressions_in_where_clauses() {
        assert_eq!(
            tokenize("WHERE length(filter(file.tasks, (task) => task.completed)) > 0"),
            vec![
                DqlToken::Where,
                DqlToken::Ident("length".to_string()),
                DqlToken::LParen,
                DqlToken::Ident("filter".to_string()),
                DqlToken::LParen,
                DqlToken::Ident("file".to_string()),
                DqlToken::Dot,
                DqlToken::Ident("tasks".to_string()),
                DqlToken::Comma,
                DqlToken::LParen,
                DqlToken::Task,
                DqlToken::RParen,
                DqlToken::FatArrow,
                DqlToken::Task,
                DqlToken::Dot,
                DqlToken::Ident("completed".to_string()),
                DqlToken::RParen,
                DqlToken::RParen,
                DqlToken::Gt,
                DqlToken::Number(0.0),
            ]
        );
    }

    #[test]
    fn string_literals_keep_non_ascii_text() {
        assert_eq!(
            tokenize(r#"LIST FROM "Café/é" WHERE x = '雪\'s'"#)
                .into_iter()
                .filter(|token| matches!(token, DqlToken::Str(_)))
                .collect::<Vec<_>>(),
            vec![
                DqlToken::Str("Café/é".to_string()),
                DqlToken::Str("雪's".to_string()),
            ]
        );
    }

    #[test]
    fn tokenizes_strings_numbers_and_operators() {
        assert_eq!(
            tokenize(r#"WHERE score != 3.5 AND name = "Alpha" OR !done"#),
            vec![
                DqlToken::Where,
                DqlToken::Ident("score".to_string()),
                DqlToken::Ne,
                DqlToken::Number(3.5),
                DqlToken::And,
                DqlToken::Ident("name".to_string()),
                DqlToken::Eq,
                DqlToken::Str("Alpha".to_string()),
                DqlToken::Or,
                DqlToken::Bang,
                DqlToken::Ident("done".to_string()),
            ]
        );
    }

    #[test]
    fn tokenizes_embedded_wikilinks_and_special_identifiers() {
        assert_eq!(
            tokenize("LIST meta(![[alpha#^bio|Bio]]).path, file.name"),
            vec![
                DqlToken::List,
                DqlToken::Ident("meta".to_string()),
                DqlToken::LParen,
                DqlToken::Wikilink("![[alpha#^bio|Bio]]".to_string()),
                DqlToken::RParen,
                DqlToken::Dot,
                DqlToken::Ident("path".to_string()),
                DqlToken::Comma,
                DqlToken::Ident("file".to_string()),
                DqlToken::Dot,
                DqlToken::Ident("name".to_string()),
            ]
        );
    }

    #[test]
    fn unterminated_wikilink_prefixes_tokenize_in_linear_space() {
        let input = "[".repeat(100_000);
        let mut tokenizer = DqlTokenizer::new(&input);
        let mut count = 0;
        while tokenizer.next_token().expect("tokenization should finish") != DqlToken::Eof {
            count += 1;
        }
        assert_eq!(count, input.len());
    }
}
