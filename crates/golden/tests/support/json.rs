//! Just enough JSON for the tests of `typhoon lsp`: a reader that accepts
//! nothing else, so that it also checks what the server writes, and the quoting
//! of strings.

use std::fmt::Write as _;

/// A JSON value. The server writes no fractions, so there are none.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    /// The value that `text` is, which has to be the whole of it.
    pub(super) fn parse(text: &str) -> Result<Json, String> {
        let mut reader = Reader { text, at: 0 };
        let value = reader.value()?;
        reader.space();
        if reader.at == text.len() {
            Ok(value)
        } else {
            Err(reader.wrong("the end"))
        }
    }

    /// The field `name`, if there is one.
    pub(super) fn find(&self, name: &str) -> Option<&Json> {
        match self {
            Json::Object(fields) => fields
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    /// The field `name`, or `Null` when there is none.
    pub(super) fn get(&self, name: &str) -> &Json {
        self.find(name).unwrap_or(&Json::Null)
    }

    /// The field at the end of `path`, whose names have dots between them.
    pub(super) fn at(&self, path: &str) -> &Json {
        path.split('.').fold(self, Json::get)
    }

    pub(super) fn int(&self) -> Option<i64> {
        match self {
            Json::Int(value) => Some(*value),
            _ => None,
        }
    }

    pub(super) fn str(&self) -> &str {
        match self {
            Json::Str(value) => value,
            other => panic!("not a string: {other:?}"),
        }
    }

    pub(super) fn items(&self) -> &[Json] {
        match self {
            Json::Array(items) => items,
            other => panic!("not an array: {other:?}"),
        }
    }
}

/// `text` as a JSON string.
pub(super) fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c < ' ' => write!(out, "\\u{:04x}", u32::from(c)).expect("write to a string"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

struct Reader<'a> {
    text: &'a str,
    at: usize,
}

impl Reader<'_> {
    fn wrong(&self, expected: &str) -> String {
        format!("expected {expected} at byte {}", self.at)
    }

    fn peek(&self) -> Option<char> {
        self.text[self.at..].chars().next()
    }

    fn space(&mut self) {
        let rest = &self.text[self.at..];
        self.at += rest.len() - rest.trim_start_matches([' ', '\t', '\r', '\n']).len();
    }

    fn eat(&mut self, part: &str) -> bool {
        let found = self.text[self.at..].starts_with(part);
        if found {
            self.at += part.len();
        }
        found
    }

    fn value(&mut self) -> Result<Json, String> {
        self.space();
        for (word, value) in [
            ("null", Json::Null),
            ("true", Json::Bool(true)),
            ("false", Json::Bool(false)),
        ] {
            if self.eat(word) {
                return Ok(value);
            }
        }
        match self.peek() {
            Some('"') => Ok(Json::Str(self.string()?)),
            Some('[') => {
                let items = self.list(']', Self::value)?;
                Ok(Json::Array(items))
            }
            Some('{') => {
                let fields = self.list('}', |reader| {
                    reader.space();
                    let name = reader.string()?;
                    reader.space();
                    if !reader.eat(":") {
                        return Err(reader.wrong("`:`"));
                    }
                    Ok((name, reader.value()?))
                })?;
                Ok(Json::Object(fields))
            }
            _ => self.int(),
        }
    }

    /// The items up to `end`, each read by `item`, after the bracket here.
    fn list<T>(
        &mut self,
        end: char,
        item: impl Fn(&mut Self) -> Result<T, String>,
    ) -> Result<Vec<T>, String> {
        self.at += 1;
        let mut items = Vec::new();
        self.space();
        while !self.eat(end.encode_utf8(&mut [0; 4])) {
            if !items.is_empty() && !self.eat(",") {
                return Err(self.wrong("`,`"));
            }
            items.push(item(self)?);
            self.space();
        }
        Ok(items)
    }

    fn int(&mut self) -> Result<Json, String> {
        let rest = &self.text[self.at..];
        let end = rest
            .find(|c: char| !matches!(c, '-' | '0'..='9'))
            .unwrap_or(rest.len());
        let value = rest[..end].parse().map_err(|_| self.wrong("a value"))?;
        self.at += end;
        Ok(Json::Int(value))
    }

    fn string(&mut self) -> Result<String, String> {
        if !self.eat("\"") {
            return Err(self.wrong("`\"`"));
        }
        let mut out = String::new();
        loop {
            let c = self
                .peek()
                .filter(|&c| c >= ' ')
                .ok_or_else(|| self.wrong("a character of a string"))?;
            self.at += c.len_utf8();
            match c {
                '"' => return Ok(out),
                '\\' => out.push(self.escape()?),
                c => out.push(c),
            }
        }
    }

    /// What the escape stands for that a backslash has begun. The server uses
    /// `\u` for control characters alone, so there are no surrogates.
    fn escape(&mut self) -> Result<char, String> {
        let c = self.peek().ok_or_else(|| self.wrong("an escape"))?;
        self.at += c.len_utf8();
        Ok(match c {
            '"' | '\\' | '/' => c,
            'b' => '\u{8}',
            'f' => '\u{c}',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'u' => {
                let hex = self.text.get(self.at..self.at + 4);
                let code = hex.and_then(|hex| u32::from_str_radix(hex, 16).ok());
                self.at += 4;
                code.and_then(char::from_u32)
                    .ok_or_else(|| self.wrong("a character after `\\u`"))?
            }
            _ => return Err(self.wrong("an escape")),
        })
    }
}
