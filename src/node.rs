//! Node's words for what goes wrong with a file or a program, as agent-fab ends with them: its code and
//! libuv's description, then what it did and with which file

use std::io::{Error, ErrorKind};
use std::path::Path;

/// Node's code of an error and libuv's description of it
fn code(why: &Error) -> Option<(&'static str, &'static str)> {
    // the numbers that Linux and macOS share
    let by_number = match why.raw_os_error() {
        Some(1) => Some(("EPERM", "operation not permitted")),
        Some(13) => Some(("EACCES", "permission denied")),
        _ => None,
    };
    by_number.or(match why.kind() {
        ErrorKind::NotFound => Some(("ENOENT", "no such file or directory")),
        ErrorKind::PermissionDenied => Some(("EACCES", "permission denied")),
        ErrorKind::AlreadyExists => Some(("EEXIST", "file already exists")),
        ErrorKind::IsADirectory => Some(("EISDIR", "illegal operation on a directory")),
        ErrorKind::NotADirectory => Some(("ENOTDIR", "not a directory")),
        ErrorKind::DirectoryNotEmpty => Some(("ENOTEMPTY", "directory not empty")),
        ErrorKind::ReadOnlyFilesystem => Some(("EROFS", "read-only file system")),
        ErrorKind::StorageFull => Some(("ENOSPC", "no space left on device")),
        ErrorKind::InvalidFilename => Some(("ENAMETOOLONG", "name too long")),
        ErrorKind::ResourceBusy => Some(("EBUSY", "resource busy or locked")),
        _ => None,
    })
}

/// A call on a file that failed, e.g. "EACCES: permission denied, open '<file>'"
pub fn file_error(why: &Error, syscall: &str, path: &Path) -> String {
    match code(why) {
        Some((code, text)) => format!("{code}: {text}, {syscall} '{}'", path.display()),
        None => format!("{}: {why}", path.display()),
    }
}

/// A file that could not be read with readFileSync: a directory opens, and only reading it fails
pub fn unreadable(path: &Path, why: &Error) -> String {
    match why.kind() {
        ErrorKind::IsADirectory => "EISDIR: illegal operation on a directory, read".into(),
        _ => file_error(why, "open", path),
    }
}

/// A program that did not start: with execFile ("spawn"), Node names it only for the errors it reports
/// once the process has failed, and throws the others at once; spawnSync always names it
pub fn spawn_error(why: &Error, syscall: &str, program: &str) -> String {
    let code = code(why).map_or("UNKNOWN", |(code, _)| code);
    let reported = matches!(code, "EACCES" | "EAGAIN" | "EMFILE" | "ENFILE" | "ENOENT");
    if syscall == "spawn" && !reported { format!("spawn {code}") } else { format!("{syscall} {program} {code}") }
}

/// What JSON.parse makes of a text: the value, or V8's message for where it stops. V8 reads the text in
/// UTF-16 units, which its positions count; it shows the text in a message, whole when it is short, else
/// 10 units around the place. Arrays and objects deeper than KEPT come empty: a value as deep as any
/// text can be, which V8 reads, would take more stack than there is to drop
pub fn json_parse(text: &str) -> Result<serde_json::Value, String> {
    let units: Vec<u16> = text.encode_utf16().collect();
    Json { text: &units, at: 0 }.parse()
}

#[derive(Clone, Copy, PartialEq)]
enum Token {
    End,
    String,
    Number,
    True,
    False,
    Null,
    Space,
    Colon,
    Comma,
    OpenArray,
    CloseArray,
    OpenObject,
    CloseObject,
    Illegal,
}

/// The token that a unit begins, as V8 has them
fn token(unit: u16) -> Token {
    match u8::try_from(unit).map(char::from) {
        Ok('"') => Token::String,
        Ok('0'..='9' | '-') => Token::Number,
        Ok('t') => Token::True,
        Ok('f') => Token::False,
        Ok('n') => Token::Null,
        Ok(' ' | '\t' | '\r' | '\n') => Token::Space,
        Ok(':') => Token::Colon,
        Ok(',') => Token::Comma,
        Ok('[') => Token::OpenArray,
        Ok(']') => Token::CloseArray,
        Ok('{') => Token::OpenObject,
        Ok('}') => Token::CloseObject,
        _ => Token::Illegal,
    }
}

/// How deep json_parse keeps what arrays and objects hold
const KEPT: usize = 64;

/// An array or object that is not closed yet; an object with the name of the value that comes. One deeper
/// than KEPT keeps nothing: whether it is an object
enum Open {
    Array(Vec<serde_json::Value>),
    Object(serde_json::Map<String, serde_json::Value>, String),
    Deeper(bool),
}

struct Json<'a> {
    text: &'a [u16],
    at: usize,
}

impl Json<'_> {
    fn unit(&self) -> Option<u16> {
        self.text.get(self.at).copied()
    }

    fn is(&self, ascii: u8) -> bool {
        self.unit() == Some(u16::from(ascii))
    }

    fn digit(&self) -> bool {
        self.unit().is_some_and(|unit| (u16::from(b'0')..=u16::from(b'9')).contains(&unit))
    }

    /// The next token after spaces, which it skips
    fn peek(&mut self) -> Token {
        while self.unit().map(token) == Some(Token::Space) {
            self.at += 1;
        }
        self.unit().map_or(Token::End, token)
    }

    fn check(&mut self, wanted: Token) -> bool {
        let found = self.peek() == wanted;
        self.at += usize::from(found);
        found
    }

    fn expect(&mut self, wanted: Token, message: &str) -> Result<(), String> {
        match self.peek() {
            found if found == wanted => {
                self.at += 1;
                Ok(())
            }
            found => Err(self.error(found, Some(message))),
        }
    }

    /// Line and column of the place, as V8 counts them: \r\n is one line break
    fn location(&self) -> (usize, usize) {
        let (mut line, mut start, mut i) = (1, 0, 0);
        let breaks = [u16::from(b'\r'), u16::from(b'\n')];
        while i < self.at {
            if self.text[i] == breaks[0] && i + 1 < self.at && self.text[i + 1] == breaks[1] {
                i += 1;
            }
            if breaks.contains(&self.text[i]) {
                line += 1;
                start = i + 1;
            }
            i += 1;
        }
        (line, 1 + self.at - start)
    }

    /// V8's message for the token at the place, its own one where it has one
    fn error(&self, found: Token, message: Option<&str>) -> String {
        const CONTEXT: usize = 10;
        let (line, column) = self.location();
        // V8's words end with "in JSON", but for what comes after JSON
        let at = |what: &str| {
            let place = if what.ends_with("after JSON") { "" } else { " in JSON" };
            format!("{what}{place} at position {} (line {line} column {column})", self.at)
        };
        match (message, found) {
            (Some(message), _) => at(message),
            (None, Token::End) => "Unexpected end of JSON input".into(),
            (None, Token::Number) => at("Unexpected number"),
            (None, Token::String) => at("Unexpected string"),
            (None, _) => {
                let text = |from: usize, to: usize| String::from_utf16_lossy(&self.text[from..to.min(self.text.len())]);
                let all = text(0, self.text.len());
                if ["[object Object]", "undefined", "Infinity", "NaN"].contains(&all.as_str()) {
                    return format!("\"{all}\" is not valid JSON");
                }
                let unexpected = format!("Unexpected token '{}', ", text(self.at, self.at + 1));
                let (pos, len) = (self.at, self.text.len());
                if len < 2 * CONTEXT + 1 {
                    format!("{unexpected}\"{all}\" is not valid JSON")
                } else if pos < CONTEXT {
                    format!("{unexpected}\"{}\"... is not valid JSON", text(0, pos + CONTEXT))
                } else if pos < len - CONTEXT {
                    format!("{unexpected}...\"{}\"... is not valid JSON", text(pos - CONTEXT, pos + CONTEXT))
                } else {
                    format!("{unexpected}...\"{}\" is not valid JSON", text(pos - CONTEXT, len))
                }
            }
        }
    }

    /// A character where V8 wanted another: what token it is, if it is one
    fn unexpected_unit(&self) -> String {
        self.error(self.unit().map_or(Token::End, token), None)
    }

    fn parse(mut self) -> Result<serde_json::Value, String> {
        let value = self.value()?;
        match self.peek() {
            Token::End => Ok(value),
            found => Err(self.error(found, Some("Unexpected non-whitespace character after JSON"))),
        }
    }

    /// A value, with all that it holds: without recursion, as V8, so that no depth is too deep
    fn value(&mut self) -> Result<serde_json::Value, String> {
        use serde_json::Value;
        let mut open: Vec<Open> = vec![];
        'value: loop {
            let mut value = match self.peek() {
                Token::String => Value::String(self.string()?),
                Token::Number => self.number()?,
                Token::OpenObject => {
                    self.at += 1;
                    if self.check(Token::CloseObject) {
                        Value::Object(serde_json::Map::new())
                    } else {
                        let name = self.name("Expected property name or '}'")?;
                        open.push(if open.len() < KEPT {
                            Open::Object(serde_json::Map::new(), name)
                        } else {
                            Open::Deeper(true)
                        });
                        continue 'value;
                    }
                }
                Token::OpenArray => {
                    self.at += 1;
                    if self.check(Token::CloseArray) {
                        Value::Array(vec![])
                    } else {
                        open.push(if open.len() < KEPT { Open::Array(vec![]) } else { Open::Deeper(false) });
                        continue 'value;
                    }
                }
                Token::True => self.literal("true", Value::Bool(true))?,
                Token::False => self.literal("false", Value::Bool(false))?,
                Token::Null => self.literal("null", Value::Null)?,
                found => return Err(self.error(found, None)),
            };
            loop {
                match open.last_mut() {
                    None => return Ok(value),
                    Some(Open::Array(items)) => {
                        items.push(value);
                        if self.check(Token::Comma) {
                            continue 'value;
                        }
                        self.expect(Token::CloseArray, "Expected ',' or ']' after array element")?;
                    }
                    Some(Open::Object(fields, name)) => {
                        // the last one of a name counts
                        fields.insert(std::mem::take(name), value);
                        if self.check(Token::Comma) {
                            *name = self.name("Expected double-quoted property name")?;
                            continue 'value;
                        }
                        self.expect(Token::CloseObject, "Expected ',' or '}' after property value")?;
                    }
                    Some(Open::Deeper(true)) => {
                        if self.check(Token::Comma) {
                            self.name("Expected double-quoted property name")?;
                            continue 'value;
                        }
                        self.expect(Token::CloseObject, "Expected ',' or '}' after property value")?;
                    }
                    Some(Open::Deeper(false)) => {
                        if self.check(Token::Comma) {
                            continue 'value;
                        }
                        self.expect(Token::CloseArray, "Expected ',' or ']' after array element")?;
                    }
                }
                value = match open.pop() {
                    Some(Open::Array(items)) => Value::Array(items),
                    Some(Open::Object(fields, _)) => Value::Object(fields),
                    Some(Open::Deeper(true)) => Value::Object(serde_json::Map::new()),
                    Some(Open::Deeper(false)) | None => Value::Array(vec![]),
                };
            }
        }
    }

    /// The name of a field and its colon
    fn name(&mut self, message: &str) -> Result<String, String> {
        match self.peek() {
            Token::String => {}
            found => return Err(self.error(found, Some(message))),
        }
        let name = self.string()?;
        self.expect(Token::Colon, "Expected ':' after property name")?;
        Ok(name)
    }

    /// The rest of true, false or null, whose first letter is there
    fn literal(&mut self, word: &str, value: serde_json::Value) -> Result<serde_json::Value, String> {
        let word: Vec<u16> = word.encode_utf16().collect();
        if self.text[self.at..].starts_with(&word) {
            self.at += word.len();
            return Ok(value);
        }
        // V8 looks at it letter by letter, to the first that differs or the end of the text
        for &wanted in &word[1..] {
            self.at += 1;
            match self.unit() {
                None => break,
                Some(unit) if unit != wanted => return Err(self.unexpected_unit()),
                Some(_) => {}
            }
        }
        Err(self.error(Token::End, None))
    }

    fn string(&mut self) -> Result<String, String> {
        let mut units = vec![];
        self.at += 1;
        loop {
            let Some(unit) = self.unit() else { return Err(self.error(Token::End, Some("Unterminated string"))) };
            match unit {
                0x22 => {
                    self.at += 1;
                    return Ok(String::from_utf16_lossy(&units));
                }
                0x5C => {
                    self.at += 1;
                    let escaped = match self.unit().map(|unit| u8::try_from(unit).map(char::from)) {
                        None => return Err(self.error(Token::End, None)),
                        Some(Err(_)) => return Err(self.error(Token::Illegal, None)),
                        Some(Ok(escaped)) => escaped,
                    };
                    let unit = match escaped {
                        '"' | '\\' | '/' => u16::from(escaped as u8),
                        'b' => 0x08,
                        'f' => 0x0C,
                        'n' => 0x0A,
                        'r' => 0x0D,
                        't' => 0x09,
                        'u' => {
                            let mut code = 0;
                            for _ in 0..4 {
                                self.at += 1;
                                let digit = self.unit().and_then(|unit| char::from_u32(unit.into())?.to_digit(16));
                                let Some(digit) = digit else {
                                    return Err(self.error(Token::Illegal, Some("Bad Unicode escape")));
                                };
                                code = code * 16 + digit as u16;
                            }
                            code
                        }
                        _ => return Err(self.error(Token::Illegal, Some("Bad escaped character"))),
                    };
                    units.push(unit);
                    self.at += 1;
                }
                0..0x20 => return Err(self.error(Token::Illegal, Some("Bad control character in string literal"))),
                _ => {
                    units.push(unit);
                    self.at += 1;
                }
            }
        }
    }

    fn number(&mut self) -> Result<serde_json::Value, String> {
        let start = self.at;
        if self.is(b'-') {
            self.at += 1;
        }
        if self.is(b'0') {
            self.at += 1;
            if self.digit() {
                return Err(self.error(Token::Number, None));
            }
        } else {
            let digits = self.at;
            while self.digit() {
                self.at += 1;
            }
            if self.at == digits {
                return Err(self.error(Token::Illegal, Some("No number after minus sign")));
            }
        }
        if self.is(b'.') {
            self.at += 1;
            if !self.digit() {
                return Err(self.error(Token::Illegal, Some("Unterminated fractional number")));
            }
            while self.digit() {
                self.at += 1;
            }
        }
        if self.is(b'e') || self.is(b'E') {
            self.at += 1;
            if self.is(b'-') || self.is(b'+') {
                self.at += 1;
            }
            if !self.digit() {
                return Err(self.error(Token::Illegal, Some("Exponent part is missing a number")));
            }
            while self.digit() {
                self.at += 1;
            }
        }
        let number: f64 = String::from_utf16_lossy(&self.text[start..self.at]).parse().unwrap_or(f64::NAN);
        // too big for a number of JSON, as Infinity is for JS
        Ok(serde_json::Number::from_f64(number).map_or(serde_json::Value::Null, serde_json::Value::Number))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What JSON.parse says of thousands of broken texts, recorded with scripts/record-json.mjs
    #[test]
    fn says_what_json_parse_says() {
        let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/json-parse.json");
        let parsed: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        let wrong: Vec<String> = parsed
            .iter()
            .filter_map(|case| {
                let text = case["text"].as_str().unwrap();
                let got = json_parse(text).err();
                (got.as_deref() != case["message"].as_str())
                    .then(|| format!("{text:?}\n  node: {}\n  here: {got:?}", case["message"]))
            })
            .collect();
        let shown: Vec<&String> = wrong.iter().take(15).collect();
        assert!(wrong.is_empty(), "{} of {} differ:\n{shown:#?}", wrong.len(), parsed.len());
    }

    #[test]
    fn reads_values_as_json_parse_does() {
        let value = json_parse("{\"a\": 1, \"a\": [true, null, \"\\u00e9\\ud83d\\ude00\"], \"b\": {}}").unwrap();
        assert_eq!(value, serde_json::json!({ "a": [true, null, "é😀"], "b": {} }));
        let deep = format!("{{\"a\": {}1{}}}", "[{\"b\": ".repeat(100_000), "}]".repeat(100_000));
        let Ok(serde_json::Value::Object(deep)) = json_parse(&deep) else { panic!("not read") };
        assert!(deep["a"].is_array());
    }
}
