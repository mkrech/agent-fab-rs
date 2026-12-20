//! A connection to a board's control socket: one JSON object per line, in both directions.

use std::path::Path;
use std::time::Duration;

use serde_json::Value;

/// How long a board may take for an answer
const TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug)]
pub enum Error {
    /// Nobody listens on the socket
    NotListening,
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Error::NotListening => write!(f, "no board listens there"),
            Error::Other(message) => write!(f, "{message}"),
        }
    }
}

#[cfg(unix)]
pub struct Client {
    reader: std::io::BufReader<std::os::unix::net::UnixStream>,
    next_id: u64,
    /// Came while waiting for an answer
    events: std::collections::VecDeque<Value>,
}

#[cfg(unix)]
impl Client {
    pub fn connect(path: &Path) -> Result<Client, Error> {
        use std::io::ErrorKind::{ConnectionRefused, NotFound};
        let other = |e: std::io::Error| Error::Other(format!("{}: {e}", path.display()));
        let stream = std::os::unix::net::UnixStream::connect(path).map_err(|e| match e.kind() {
            NotFound | ConnectionRefused => Error::NotListening,
            _ => other(e),
        })?;
        stream.set_write_timeout(Some(TIMEOUT)).map_err(other)?;
        Ok(Client { reader: std::io::BufReader::new(stream), next_id: 1, events: Default::default() })
    }

    pub fn request(&mut self, method: &str) -> Result<Value, Error> {
        use std::io::Write;
        let id = self.next_id;
        self.next_id += 1;
        let line = format!("{}\n", serde_json::json!({ "id": id, "method": method }));
        self.reader.get_mut().write_all(line.as_bytes()).map_err(|e| failed(method, &e))?;
        let deadline = std::time::Instant::now() + TIMEOUT;
        loop {
            let line = self.read_line(method, Some(deadline))?;
            let Ok(Value::Object(mut message)) = serde_json::from_slice(&line) else { continue };
            if message.contains_key("event") {
                self.events.push_back(Value::Object(message));
                continue;
            }
            if message.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(error) = message.get("error") {
                return Err(Error::Other(error["message"].as_str().unwrap_or("Error from agent-fab").to_string()));
            }
            return Ok(message.shift_remove("result").unwrap_or(Value::Null));
        }
    }

    /// The next event, however long it takes
    pub fn event(&mut self) -> Result<Value, Error> {
        loop {
            if let Some(event) = self.events.pop_front() {
                return Ok(event);
            }
            let line = self.read_line("subscribe", None)?;
            if let Ok(message @ Value::Object(_)) = serde_json::from_slice(&line)
                && message.get("event").is_some()
            {
                return Ok(message);
            }
        }
    }

    /// The next line. The deadline is for all of it: a board that trickles bytes does not hold us up
    fn read_line(&mut self, method: &str, deadline: Option<std::time::Instant>) -> Result<Vec<u8>, Error> {
        use std::io::BufRead;
        let mut line = Vec::new();
        loop {
            let left = deadline.map(|d| d.saturating_duration_since(std::time::Instant::now()));
            if left.is_some_and(|left| left.is_zero()) {
                return Err(no_answer(method));
            }
            self.reader.get_ref().set_read_timeout(left).map_err(|e| failed(method, &e))?;
            let chunk = match self.reader.fill_buf() {
                Ok(chunk) => chunk,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(failed(method, &e)),
            };
            if chunk.is_empty() {
                return Err(Error::Other("agent-fab closed the connection".into()));
            }
            let end = chunk.iter().position(|b| *b == b'\n');
            let taken = end.map_or(chunk.len(), |at| at + 1);
            line.extend_from_slice(&chunk[..taken]);
            self.reader.consume(taken);
            if end.is_some() {
                return Ok(line);
            }
        }
    }
}

#[cfg(unix)]
fn no_answer(method: &str) -> Error {
    Error::Other(format!("agent-fab did not answer {method} in time"))
}

#[cfg(unix)]
fn failed(method: &str, e: &std::io::Error) -> Error {
    use std::io::ErrorKind::{TimedOut, WouldBlock};
    match e.kind() {
        TimedOut | WouldBlock => no_answer(method),
        _ => Error::Other(format!("{method}: {e}")),
    }
}

/// agent-fab has no daemon on Windows yet, so there is nothing to talk to
#[cfg(not(unix))]
pub struct Client;

#[cfg(not(unix))]
impl Client {
    pub fn connect(_path: &Path) -> Result<Client, Error> {
        Err(Error::Other("agent-fab does not run on this system yet".into()))
    }

    pub fn request(&mut self, _method: &str) -> Result<Value, Error> {
        Err(Error::NotListening)
    }

    pub fn event(&mut self) -> Result<Value, Error> {
        Err(Error::NotListening)
    }
}
