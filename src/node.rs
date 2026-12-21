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
        ErrorKind::AddrInUse => Some(("EADDRINUSE", "address already in use")),
        _ => None,
    })
}

/// A socket that could not be listened on, e.g. "listen EADDRINUSE: address already in use <path>"
pub fn listen_error(why: &Error, path: &Path) -> String {
    match code(why) {
        Some((code, description)) => format!("listen {code}: {description} {}", path.display()),
        None => format!("{}: {why}", path.display()),
    }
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
    json_read(text).map(|(value, _)| value)
}

/// As json_parse, and whether the value is whole: false when something in it was deeper than KEPT
pub fn json_read(text: &str) -> Result<(serde_json::Value, bool), String> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut json = Json { text: &units, at: 0, cut: false };
    let value = json.parse()?;
    Ok((value, !json.cut))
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
    /// whether something deeper than KEPT was left out
    cut: bool,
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

    fn parse(&mut self) -> Result<serde_json::Value, String> {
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
                            self.cut = true;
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
                        open.push(if open.len() < KEPT {
                            Open::Array(vec![])
                        } else {
                            self.cut = true;
                            Open::Deeper(false)
                        });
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
                    Some(Open::Object(fields, _)) => Value::Object(js_order(fields)),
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
                    return Ok(from_units(&units));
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
        Ok(number_value(number))
    }
}

/// Where half a character stands for itself: JS keeps a surrogate without its pair in a text, which Rust
/// cannot. A text read here has each as a character of its own, the one of the last 2048 of Unicode that
/// is this far above U+10F800 as the half is above U+D800, and JSON written here has the half again. A
/// text that has one of these characters itself loses it so: they are private, and left to programs
const HALF: u32 = 0x10F800;

/// A text from its UTF-16 units, as JS has it
pub fn from_units(units: &[u16]) -> String {
    char::decode_utf16(units.iter().copied())
        .map(|c| {
            c.unwrap_or_else(|half| {
                char::from_u32(HALF + u32::from(half.unpaired_surrogate()) - 0xD800).unwrap_or('\u{fffd}')
            })
        })
        .collect()
}

/// The UTF-16 units of a text, as JS counts and cuts them
pub fn units(text: &str) -> Vec<u16> {
    let mut units = Vec::with_capacity(text.len());
    for c in text.chars() {
        match u32::from(c).checked_sub(HALF) {
            Some(half) => units.push(0xD800 + half as u16),
            None => units.extend_from_slice(c.encode_utf16(&mut [0; 2])),
        }
    }
    units
}

/// JSON as JSON.stringify writes it, with each half character as \udxxx
pub fn stringify(value: &serde_json::Value) -> String {
    halves(value.to_string())
}

/// JSON as JSON.stringify(value, null, 2) writes it
pub fn stringify_pretty(value: &serde_json::Value) -> String {
    halves(serde_json::to_string_pretty(value).unwrap_or_default())
}

/// A half character is only ever in a text, so in the JSON it is written in a text
fn halves(json: String) -> String {
    if !json.chars().any(|c| u32::from(c) >= HALF) {
        return json;
    }
    json.chars().fold(String::with_capacity(json.len()), |mut out, c| {
        match u32::from(c).checked_sub(HALF) {
            Some(half) => out.push_str(&format!("\\u{:04x}", 0xD800 + half)),
            None => out.push(c),
        }
        out
    })
}

/// The fields of an object in the order JS keeps them: those named by an array index first, by number
fn js_order(fields: serde_json::Map<String, serde_json::Value>) -> serde_json::Map<String, serde_json::Value> {
    let index = |key: &str| {
        let canonical = key == "0" || (!key.starts_with('0') && key.bytes().all(|b| b.is_ascii_digit()));
        key.parse::<u64>().ok().filter(|n| canonical && *n < u64::from(u32::MAX))
    };
    if !fields.keys().any(|key| index(key).is_some()) {
        return fields;
    }
    let (mut indices, others): (Vec<_>, Vec<_>) = fields.into_iter().partition(|(key, _)| index(key).is_some());
    indices.sort_by_key(|(key, _)| index(key));
    indices.into_iter().chain(others).collect()
}

/// A number as JS writes it (String(), JSON.stringify): 1, 0.000001, 1e-7, 1e+21; NaN and the
/// infinities as JS names them
pub fn number_text(number: f64) -> String {
    if number.is_nan() {
        return "NaN".into();
    }
    if number.is_infinite() {
        return if number > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if number == 0.0 {
        return "0".into();
    }
    let sign = if number < 0.0 { "-" } else { "" };
    // As many digits as the shortest that read back as the number, which Rust finds: of those as long,
    // JS takes the nearest, and the even one of two as near, which Rust rounds to when it is asked for
    // so many digits. Its own shortest may be another one
    let shortest = format!("{:e}", number.abs());
    let k = shortest.split_once('e').map_or(shortest.len(), |(mantissa, _)| mantissa.replace('.', "").len());
    let exponential = format!("{:.*e}", k - 1, number.abs());
    let (mantissa, exponent) = exponential.split_once('e').unwrap_or((&exponential, "0"));
    let digits = mantissa.replace('.', "");
    let k = digits.len() as i64;
    let n = exponent.parse::<i64>().unwrap_or(0) + 1;
    let text = if k <= n && n <= 21 {
        format!("{digits}{}", "0".repeat((n - k) as usize))
    } else if 0 < n && n <= 21 {
        format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
    } else if -6 < n && n <= 0 {
        format!("0.{}{digits}", "0".repeat((-n) as usize))
    } else {
        let rest = if k > 1 { format!(".{}", &digits[1..]) } else { String::new() };
        let e = n - 1;
        format!("{}{rest}e{}{}", &digits[..1], if e >= 0 { "+" } else { "-" }, e.abs())
    };
    format!("{sign}{text}")
}

/// A number for JSON, written as JS writes it; NaN and the infinities are null there
pub fn number_value(number: f64) -> serde_json::Value {
    if !number.is_finite() {
        return serde_json::Value::Null;
    }
    serde_json::from_str(&number_text(number)).map_or(serde_json::Value::Null, serde_json::Value::Number)
}

/// A text as JS Number() reads it: None for NaN
pub fn js_number(text: &str) -> Option<f64> {
    let text = crate::workflow::trim(text);
    if text.is_empty() {
        return Some(0.0);
    }
    let radix =
        |prefix: [&str; 2], radix| {
            let digits = text.strip_prefix(prefix[0]).or_else(|| text.strip_prefix(prefix[1]))?;
            let valid = !digits.is_empty() && digits.chars().all(|c| c.is_digit(radix));
            // as a float: many digits are no error for JS
            Some(valid.then(|| {
                digits.chars().fold(0.0, |n, c| n * f64::from(radix) + f64::from(c.to_digit(radix).unwrap_or(0)))
            }))
        };
    for (prefix, base) in [(["0x", "0X"], 16), (["0o", "0O"], 8), (["0b", "0B"], 2)] {
        if let Some(number) = radix(prefix, base) {
            return number;
        }
    }
    match text {
        "Infinity" | "+Infinity" => return Some(f64::INFINITY),
        "-Infinity" => return Some(f64::NEG_INFINITY),
        _ => {}
    }
    // Rust also takes inf and NaN, which JS does not
    let decimal = text.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-'));
    decimal.then(|| text.parse().ok()).flatten()
}

/// A value as JS Number() makes it of what JSON gives: None for NaN
pub fn to_number(value: Option<&serde_json::Value>) -> Option<f64> {
    use serde_json::Value;
    match value {
        None => None,
        Some(Value::Null) => Some(0.0),
        Some(Value::Bool(b)) => Some(f64::from(u8::from(*b))),
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => js_number(s),
        Some(Value::Array(items)) => match items.as_slice() {
            [] => Some(0.0),
            [one] if !one.is_array() && !one.is_object() => js_number(&js_string(Some(one))),
            _ => None,
        },
        Some(Value::Object(_)) => None,
    }
}

/// A value as JS String() and a template literal make it; None is undefined
pub fn js_string(value: Option<&serde_json::Value>) -> String {
    use serde_json::Value;
    match value {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| if item.is_null() { String::new() } else { js_string(Some(item)) })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// Is it true for JS (if, &&)? None is undefined
pub fn truthy(value: Option<&serde_json::Value>) -> bool {
    use serde_json::Value;
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_) | Value::Object(_)) => true,
    }
}

/// Node's path.resolve: path against base, its . and .. taken out as text, without looking at the disk
pub fn resolve(base: &Path, path: &str) -> std::path::PathBuf {
    let whole = if path.starts_with('/') { path.to_string() } else { format!("{}/{path}", base.display()) };
    let mut parts: Vec<&str> = vec![];
    for part in whole.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    format!("/{}", parts.join("/")).into()
}

/// Node's path.relative between two resolved paths
pub fn relative(from: &Path, to: &Path) -> String {
    let parts =
        |path: &Path| path.to_string_lossy().split('/').filter(|p| !p.is_empty()).map(String::from).collect::<Vec<_>>();
    let (from, to) = (parts(from), parts(to));
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let up = std::iter::repeat_n("..".to_string(), from.len() - common);
    up.chain(to[common..].iter().cloned()).collect::<Vec<_>>().join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_numbers_as_js_does() {
        // String() of each, from node
        let numbers = [
            (1.0, "1"),
            (0.1, "0.1"),
            (1e-7, "1e-7"),
            (1.5e-7, "1.5e-7"),
            (0.000001, "0.000001"),
            (0.0000015, "0.0000015"),
            (1e21, "1e+21"),
            (1.5e21, "1.5e+21"),
            (123456789012345680000.0, "123456789012345680000"),
            (-0.0, "0"),
            (-2.5, "-2.5"),
            (5e-324, "5e-324"),
            (1.7976931348623157e308, "1.7976931348623157e+308"),
            (0.30000000000000004, "0.30000000000000004"),
            (100.0, "100"),
            (1e20, "100000000000000000000"),
            (123e-20, "1.23e-18"),
            (9007199254740994.0, "9007199254740994"),
            (0.5e-6, "5e-7"),
            (1234.5678, "1234.5678"),
        ];
        for (number, text) in numbers {
            assert_eq!(number_text(number), text);
        }
        // as JSON.parse and JSON.stringify give them back
        let read = json_parse(r#"{"b":1.0E3,"2":-0,"a":1e-7,"10":[0.10,1E21]}"#).unwrap();
        assert_eq!(read.to_string(), r#"{"2":0,"10":[0.1,1e+21],"b":1000,"a":1e-7}"#);
    }

    #[test]
    fn keeps_half_characters_as_js_does() {
        // as JSON.stringify(JSON.parse(text)) gives them back
        let text = r#"{"\udc00k":["\ud83d","x\ude00\ud83d\ude00\ud83dy",{"a":"\uDBFF"}]}"#;
        let read = json_parse(text).unwrap();
        assert_eq!(stringify(&read), r#"{"\udc00k":["\ud83d","x\ude00😀\ud83dy",{"a":"\udbff"}]}"#);
        assert!(stringify_pretty(&read).contains(r#""\udc00k": ["#));
        let half = read["\u{10fc00}k"][1].as_str().unwrap();
        assert_eq!(units(half), [0x78, 0xDE00, 0xD83D, 0xDE00, 0xD83D, 0x79]);
        assert_eq!(from_units(&units(half)), half);
        // a cut in the middle of a character, as JS slices
        assert_eq!(stringify(&serde_json::json!(from_units(&units("😀😀")[1..3]))), r#""\ude00\ud83d""#);
    }

    /// How JS writes thousands of numbers, recorded with scripts/record-numbers.mjs
    #[test]
    fn writes_numbers_as_string_does() {
        let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/numbers.tsv");
        let text = std::fs::read_to_string(file).unwrap();
        let wrong: Vec<String> = text
            .lines()
            .filter_map(|line| {
                let (bits, js) = line.split_once('\t').unwrap();
                let here = number_text(f64::from_bits(u64::from_str_radix(bits, 16).unwrap()));
                (here != js).then(|| format!("{bits}: node {js}, here {here}"))
            })
            .collect();
        assert!(
            wrong.is_empty(),
            "{} of {} differ:\n{:#?}",
            wrong.len(),
            text.lines().count(),
            &wrong[..wrong.len().min(15)]
        );
    }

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
        let Ok((serde_json::Value::Object(deep), false)) = json_read(&deep) else { panic!("not read as cut") };
        assert!(deep["a"].is_array());
        assert!(matches!(json_read(&format!("{}{}{}", "[".repeat(KEPT), "1", "]".repeat(KEPT))), Ok((_, true))));
        assert!(matches!(
            json_read(&format!("{}{}{}", "[".repeat(KEPT + 1), "1", "]".repeat(KEPT + 1))),
            Ok((_, false))
        ));
    }
}
