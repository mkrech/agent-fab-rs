//! The conditions of edges as agent-fab reads them (src/workflow/condition.ts), Fabro's grammar:
//!   Expr ::= And ('||' And)*    And ::= Unary ('&&' Unary)*    Unary ::= '!' Unary | Clause
//!   Clause ::= Key Op Value | Key    Op ::= = != > < >= <= contains matches

#[derive(Clone, Debug, PartialEq)]
pub enum Condition {
    Or(Vec<Condition>),
    And(Vec<Condition>),
    Not(Box<Condition>),
    /// A key alone: whether its value is something
    Truthy(String),
    Compare {
        key: String,
        op: &'static str,
        value: String,
    },
}

const SYMBOLS: [&str; 6] = ["!=", ">=", "<=", "=", ">", "<"];

struct Reader<'a> {
    expression: &'a str,
    chars: Vec<char>,
    i: usize,
}

impl Reader<'_> {
    fn fail<T>(&self, message: &str) -> Result<T, String> {
        // in UTF-16 units, as agent-fab counts: an emoji is two
        let at: usize = self.chars[..self.i.min(self.chars.len())].iter().map(|ch| ch.len_utf16()).sum();
        Err(format!("{message} at position {} in condition \"{}\"", at + 1, self.expression))
    }

    fn at(&self, i: usize) -> Option<char> {
        self.chars.get(i).copied()
    }

    fn skip_space(&mut self) {
        while self.at(self.i).is_some_and(super::space) {
            self.i += 1;
        }
    }

    fn starts_with(&self, text: &str) -> bool {
        text.chars().enumerate().all(|(k, ch)| self.at(self.i + k) == Some(ch))
    }

    fn value(&mut self) -> Result<String, String> {
        self.skip_space();
        let mut out = String::new();
        if self.at(self.i) == Some('"') {
            self.i += 1;
            while let Some(ch) = self.at(self.i).filter(|ch| *ch != '"') {
                if ch == '\\'
                    && let Some(next) = self.at(self.i + 1)
                {
                    out.push(next);
                    self.i += 2;
                    continue;
                }
                out.push(ch);
                self.i += 1;
            }
            if self.at(self.i).is_none() {
                return self.fail("Unclosed string");
            }
            self.i += 1;
            return Ok(out);
        }
        while let Some(ch) = self.at(self.i) {
            if super::space(ch) || self.starts_with("&&") || self.starts_with("||") {
                break;
            }
            out.push(ch);
            self.i += 1;
        }
        if out.is_empty() {
            return self.fail("Value expected");
        }
        Ok(out)
    }

    fn clause(&mut self) -> Result<Condition, String> {
        self.skip_space();
        let first = |ch: char| ch.is_ascii_alphabetic() || ch == '_';
        let rest = |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-');
        if !self.at(self.i).is_some_and(first) {
            return self.fail("Key expected");
        }
        let start = self.i;
        self.i += 1;
        while self.at(self.i).is_some_and(rest) {
            self.i += 1;
        }
        let key: String = self.chars[start..self.i].iter().collect();
        self.skip_space();
        for op in SYMBOLS {
            if self.starts_with(op) {
                self.i += op.len();
                return Ok(Condition::Compare { key, op, value: self.value()? });
            }
        }
        for op in ["contains", "matches"] {
            let after = self.at(self.i + op.len());
            if self.starts_with(op) && after.is_none_or(super::space) {
                self.i += op.len();
                return Ok(Condition::Compare { key, op, value: self.value()? });
            }
        }
        Ok(Condition::Truthy(key))
    }

    fn unary(&mut self) -> Result<Condition, String> {
        self.skip_space();
        if self.at(self.i) == Some('!') && self.at(self.i + 1) != Some('=') {
            self.i += 1;
            return Ok(Condition::Not(Box::new(self.unary()?)));
        }
        self.clause()
    }

    fn list(&mut self, by: &str, item: fn(&mut Self) -> Result<Condition, String>) -> Result<Vec<Condition>, String> {
        let mut items = vec![item(self)?];
        self.skip_space();
        while self.starts_with(by) {
            self.i += 2;
            items.push(item(self)?);
            self.skip_space();
        }
        Ok(items)
    }

    fn and(&mut self) -> Result<Condition, String> {
        let mut items = self.list("&&", Self::unary)?;
        Ok(if items.len() == 1 { items.remove(0) } else { Condition::And(items) })
    }

    fn or(&mut self) -> Result<Condition, String> {
        let mut items = self.list("||", Self::and)?;
        Ok(if items.len() == 1 { items.remove(0) } else { Condition::Or(items) })
    }
}

pub fn parse(expression: &str) -> Result<Condition, String> {
    let mut reader = Reader { expression, chars: expression.chars().collect(), i: 0 };
    reader.skip_space();
    if reader.i >= reader.chars.len() {
        return reader.fail("Empty condition");
    }
    let condition = reader.or()?;
    reader.skip_space();
    if reader.i < reader.chars.len() {
        let rest: String = reader.chars[reader.i..].iter().collect();
        return reader.fail(&format!("Unexpected '{rest}'"));
    }
    Ok(condition)
}

/// The part of a key before the node in internal.label.NODE
fn label_prefix(key: &str) -> Option<usize> {
    let after = |prefix: &str| key.strip_prefix(prefix).filter(|rest| !rest.is_empty()).map(|_| prefix.len());
    after("context.internal.label.").or_else(|| after("internal.label."))
}

impl Condition {
    /// The nodes whose last label it asks for (internal.label.NODE)
    pub fn label_nodes(&self) -> Vec<String> {
        match self {
            Condition::Or(items) | Condition::And(items) => items.iter().flat_map(Condition::label_nodes).collect(),
            Condition::Not(item) => item.label_nodes(),
            Condition::Truthy(key) | Condition::Compare { key, .. } => {
                label_prefix(key).map(|at| key[at..].to_string()).into_iter().collect()
            }
        }
    }

    /// With the nodes of internal.label.NODE renamed, for a workflow copied into another one
    pub fn renamed(&self, rename: &dyn Fn(&str) -> String) -> Condition {
        let key_renamed = |key: &String| match label_prefix(key) {
            Some(at) => format!("{}{}", &key[..at], rename(&key[at..])),
            None => key.clone(),
        };
        match self {
            Condition::Or(items) => Condition::Or(items.iter().map(|item| item.renamed(rename)).collect()),
            Condition::And(items) => Condition::And(items.iter().map(|item| item.renamed(rename)).collect()),
            Condition::Not(item) => Condition::Not(Box::new(item.renamed(rename))),
            Condition::Truthy(key) => Condition::Truthy(key_renamed(key)),
            Condition::Compare { key, op, value } => {
                Condition::Compare { key: key_renamed(key), op, value: value.clone() }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_agent_fab_reads() {
        let condition = parse("outcome=failed && !context.internal.label.review=Ja || x contains \"a b\"").unwrap();
        assert_eq!(condition.label_nodes(), ["review"]);
        let Condition::Or(items) = &condition else { panic!("{condition:?}") };
        assert_eq!(items[1], Condition::Compare { key: "x".into(), op: "contains", value: "a b".into() });
        let renamed = condition.renamed(&|id| format!("check.{id}"));
        assert_eq!(renamed.label_nodes(), ["check.review"]);
        assert_eq!(parse("ready").unwrap(), Condition::Truthy("ready".into()));
    }

    #[test]
    fn says_what_it_cannot_read() {
        for (expression, message) in [
            ("  ", "Empty condition at position 3 in condition \"  \""),
            ("outcome= ", "Value expected at position 10 in condition \"outcome= \""),
            ("a=\"b", "Unclosed string at position 5 in condition \"a=\"b\""),
            ("=x", "Key expected at position 1 in condition \"=x\""),
            ("a b", "Unexpected 'b' at position 3 in condition \"a b\""),
        ] {
            assert_eq!(parse(expression).unwrap_err(), message, "{expression}");
        }
    }
}
