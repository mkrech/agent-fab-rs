//! The part of DOT that agent-fab reads (src/dot/parse.ts), with its messages: unlike Graphviz, a
//! value without quotes may have hyphens, dots and units (gpt-5.4, 900s). The result is flat: the
//! graph's attributes, the nodes with the defaults of their subgraphs, and every edge of a chain.

use indexmap::IndexMap;

/// A value without its quotes, its escapes resolved
#[derive(Clone, Debug, PartialEq)]
pub struct Value {
    pub text: String,
    pub quoted: bool,
}

pub type Attrs = IndexMap<String, Value>;

pub struct Node {
    pub attrs: Attrs,
    /// Of the labels of its subgraphs, besides a class attribute
    pub subgraph_classes: Vec<String>,
    pub line: usize,
}

pub struct Edge {
    pub from: String,
    pub to: String,
    pub attrs: Attrs,
    pub line: usize,
}

pub struct Graph {
    pub name: String,
    pub attrs: Attrs,
    pub nodes: IndexMap<String, Node>,
    pub edges: Vec<Edge>,
    /// Nodes that only edges name, with the line of the first
    pub undeclared: IndexMap<String, usize>,
}

/// Why a file is no workflow, where
#[derive(Debug)]
pub struct ParseError {
    pub message: String,
    pub line: usize,
}

fn error(message: &str, line: usize, column: usize) -> ParseError {
    ParseError { message: format!("{message} (line {line}, column {column})"), line }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Word,
    String,
    Punct,
    Arrow,
    Eof,
}

#[derive(Clone)]
struct Token {
    kind: Kind,
    text: String,
    line: usize,
    column: usize,
}

const PUNCT: [char; 7] = ['{', '}', '[', ']', '=', ',', ';'];

fn word_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-' | '+')
}

/// Where the reading is in the text
struct Cursor {
    chars: Vec<char>,
    i: usize,
    line: usize,
    column: usize,
}

impl Cursor {
    fn at(&self, offset: usize) -> Option<char> {
        self.chars.get(self.i + offset).copied()
    }

    fn advance(&mut self, n: usize) {
        for _ in 0..n {
            match self.at(0) {
                Some('\n') => {
                    self.line += 1;
                    self.column = 1;
                }
                // in UTF-16 units, as agent-fab counts: an emoji is two
                Some(ch) => self.column += ch.len_utf16(),
                None => self.column += 1,
            }
            self.i += 1;
        }
    }
}

fn tokens(source: &str) -> Result<Vec<Token>, ParseError> {
    let mut at = Cursor { chars: source.chars().collect(), i: 0, line: 1, column: 1 };
    let mut out = vec![];
    while let Some(ch) = at.at(0) {
        if super::space(ch) {
            at.advance(1);
            continue;
        }
        if ch == '/' && at.at(1) == Some('/') {
            while at.at(0).is_some_and(|ch| ch != '\n') {
                at.advance(1);
            }
            continue;
        }
        let (line, column) = (at.line, at.column);
        if ch == '/' && at.at(1) == Some('*') {
            at.advance(2);
            while at.at(0).is_some() && !(at.at(0) == Some('*') && at.at(1) == Some('/')) {
                at.advance(1);
            }
            if at.at(0).is_none() {
                return Err(error("Unclosed block comment", line, column));
            }
            at.advance(2);
            continue;
        }
        let token = |kind, text: String| Token { kind, text, line, column };
        if ch == '-' && at.at(1) == Some('>') {
            out.push(token(Kind::Arrow, "->".into()));
            at.advance(2);
        } else if PUNCT.contains(&ch) {
            out.push(token(Kind::Punct, ch.into()));
            at.advance(1);
        } else if ch == '"' {
            at.advance(1);
            let mut text = String::new();
            while let Some(ch) = at.at(0).filter(|ch| *ch != '"') {
                if ch == '\\'
                    && let Some(next) = at.at(1)
                {
                    match next {
                        'n' => text.push('\n'),
                        't' => text.push('\t'),
                        '"' | '\\' => text.push(next),
                        // kept, as \d in the pattern of a condition
                        _ => text.extend(['\\', next]),
                    }
                    at.advance(2);
                    continue;
                }
                text.push(ch);
                at.advance(1);
            }
            if at.at(0).is_none() {
                return Err(error("Unclosed string", line, column));
            }
            at.advance(1);
            out.push(token(Kind::String, text));
        } else if word_char(ch) {
            let mut text = String::new();
            while let Some(ch) = at.at(0).filter(|ch| word_char(*ch) && !(*ch == '-' && at.at(1) == Some('>'))) {
                text.push(ch);
                at.advance(1);
            }
            out.push(token(Kind::Word, text));
        } else {
            return Err(error(&format!("Unexpected character '{ch}'"), line, column));
        }
    }
    out.push(Token { kind: Kind::Eof, text: String::new(), line: at.line, column: at.column });
    Ok(out)
}

/// "Loop A" as a class: "loop-a"
pub fn label_to_class(label: &str) -> String {
    let mut out = String::new();
    for ch in super::trim(label).to_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            out.push(ch);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}

fn node_id(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

#[derive(Default)]
struct Scope {
    node_defaults: Attrs,
    edge_defaults: Attrs,
    /// The nodes declared in it, or deeper
    members: Vec<String>,
    attrs: Attrs,
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    graph: Graph,
    scopes: Vec<Scope>,
}

type Parsed<T> = Result<T, ParseError>;

impl Parser {
    fn peek(&self, offset: usize) -> &Token {
        &self.tokens[(self.pos + offset).min(self.tokens.len() - 1)]
    }

    fn next(&mut self) -> Token {
        let token = self.peek(0).clone();
        self.pos += 1;
        token
    }

    fn fail<T>(&self, message: &str, token: Option<&Token>) -> Parsed<T> {
        let token = token.unwrap_or_else(|| self.peek(0));
        Err(error(message, token.line, token.column))
    }

    fn found(token: &Token) -> &str {
        if token.text.is_empty() { "end of file" } else { &token.text }
    }

    fn expect(&mut self, punct: &str) -> Parsed<()> {
        let token = self.next();
        if token.kind != Kind::Punct || token.text != punct {
            return self.fail(&format!("'{punct}' expected, found '{}'", Self::found(&token)), Some(&token));
        }
        Ok(())
    }

    fn is_punct(&self, punct: &str, offset: usize) -> bool {
        let token = self.peek(offset);
        token.kind == Kind::Punct && token.text == punct
    }

    fn is_word(&self, word: &str) -> bool {
        let token = self.peek(0);
        token.kind == Kind::Word && token.text.to_lowercase() == word
    }

    fn named(&self, offset: usize) -> bool {
        matches!(self.peek(offset).kind, Kind::Word | Kind::String)
    }

    fn value(&mut self) -> Parsed<Value> {
        let token = self.next();
        match token.kind {
            Kind::String => Ok(Value { text: token.text, quoted: true }),
            Kind::Word => Ok(Value { text: token.text, quoted: false }),
            _ => self.fail(&format!("Value expected, found '{}'", Self::found(&token)), Some(&token)),
        }
    }

    fn attr_list(&mut self) -> Parsed<Attrs> {
        let mut attrs = Attrs::new();
        while self.is_punct("[", 0) {
            self.next();
            while !self.is_punct("]", 0) {
                let key = self.next();
                if !matches!(key.kind, Kind::Word | Kind::String) {
                    return self.fail("Attribute name expected", Some(&key));
                }
                self.expect("=")?;
                let value = self.value()?;
                attrs.insert(key.text, value);
                if self.is_punct(",", 0) || self.is_punct(";", 0) {
                    self.next();
                }
                if self.peek(0).kind == Kind::Eof {
                    return self.fail("']' expected", None);
                }
            }
            self.next();
        }
        Ok(attrs)
    }

    fn node_id(&mut self) -> Parsed<Token> {
        let token = self.next();
        if !matches!(token.kind, Kind::Word | Kind::String) {
            return self.fail("Node ID expected", Some(&token));
        }
        if !node_id(&token.text) {
            let message = format!("Invalid node ID '{}' (letter or _ first, then letters, digits, _)", token.text);
            return self.fail(&message, Some(&token));
        }
        Ok(token)
    }

    fn declare(&mut self, id: &str, attrs: Attrs, line: usize) {
        if let Some(node) = self.graph.nodes.get_mut(id) {
            node.attrs.extend(attrs);
        } else {
            // the defaults of every scope it is in, the inner ones last
            let mut merged = Attrs::new();
            for scope in &self.scopes {
                merged.extend(scope.node_defaults.clone());
            }
            merged.extend(attrs);
            let node = Node { attrs: merged, subgraph_classes: vec![], line };
            self.graph.nodes.insert(id.into(), node);
            self.graph.undeclared.shift_remove(id);
        }
        for scope in &mut self.scopes {
            if !scope.members.iter().any(|member| member == id) {
                scope.members.push(id.into());
            }
        }
    }

    fn statements(&mut self) -> Parsed<()> {
        while !self.is_punct("}", 0) {
            if self.peek(0).kind == Kind::Eof {
                return self.fail("'}' expected", None);
            }
            if self.is_punct(";", 0) {
                self.next();
                continue;
            }
            if self.is_word("subgraph") || self.is_punct("{", 0) {
                if self.is_word("subgraph") {
                    self.next();
                    // its name may be left out
                    if self.named(0) {
                        self.next();
                    }
                }
                self.expect("{")?;
                self.scopes.push(Scope::default());
                self.statements()?;
                self.expect("}")?;
                let scope = self.scopes.pop().unwrap_or_default();
                let class = scope.attrs.get("label").map(|label| label_to_class(&label.text)).unwrap_or_default();
                if !class.is_empty() {
                    for id in &scope.members {
                        if let Some(node) = self.graph.nodes.get_mut(id)
                            && !node.subgraph_classes.contains(&class)
                        {
                            node.subgraph_classes.push(class.clone());
                        }
                    }
                }
                continue;
            }
            if (self.is_word("graph") || self.is_word("node") || self.is_word("edge")) && self.is_punct("[", 1) {
                let kind = self.next().text.to_lowercase();
                let attrs = self.attr_list()?;
                let scope = self.scopes.last_mut().expect("the graph's scope");
                match kind.as_str() {
                    "graph" => scope.attrs.extend(attrs),
                    "node" => scope.node_defaults.extend(attrs),
                    _ => scope.edge_defaults.extend(attrs),
                }
                continue;
            }
            // key = value, of the graph or a subgraph
            if self.named(0) && self.is_punct("=", 1) {
                let key = self.next().text;
                self.next();
                let value = self.value()?;
                self.scopes.last_mut().expect("the graph's scope").attrs.insert(key, value);
                continue;
            }
            let first = self.node_id()?;
            if self.peek(0).kind != Kind::Arrow {
                let attrs = self.attr_list()?;
                self.declare(&first.text, attrs, first.line);
                continue;
            }
            let mut chain = vec![first];
            while self.peek(0).kind == Kind::Arrow {
                self.next();
                if self.is_punct("{", 0) || self.is_word("subgraph") {
                    return self.fail("Subgraphs as edge targets are not supported", None);
                }
                chain.push(self.node_id()?);
            }
            let explicit = self.attr_list()?;
            let mut attrs = Attrs::new();
            for scope in &self.scopes {
                attrs.extend(scope.edge_defaults.clone());
            }
            attrs.extend(explicit);
            for token in &chain {
                if !self.graph.nodes.contains_key(&token.text) && !self.graph.undeclared.contains_key(&token.text) {
                    self.graph.undeclared.insert(token.text.clone(), token.line);
                }
            }
            for pair in chain.windows(2) {
                let edge = Edge {
                    from: pair[0].text.clone(),
                    to: pair[1].text.clone(),
                    attrs: attrs.clone(),
                    line: pair[0].line,
                };
                self.graph.edges.push(edge);
            }
        }
        Ok(())
    }
}

pub fn parse(source: &str) -> Result<Graph, ParseError> {
    let graph = Graph {
        name: String::new(),
        attrs: Attrs::new(),
        nodes: IndexMap::new(),
        edges: vec![],
        undeclared: IndexMap::new(),
    };
    let mut parser = Parser { tokens: tokens(source)?, pos: 0, graph, scopes: vec![Scope::default()] };
    if parser.is_word("strict") {
        return parser.fail("'strict' is not supported", None);
    }
    if parser.is_word("graph") {
        return parser.fail("Only 'digraph' is supported, not 'graph'", None);
    }
    if !parser.is_word("digraph") {
        return parser.fail("'digraph' expected", None);
    }
    parser.next();
    if !parser.named(0) {
        return parser.fail("Graph name missing", None);
    }
    parser.graph.name = parser.next().text;
    parser.expect("{")?;
    parser.statements()?;
    parser.expect("}")?;
    if parser.peek(0).kind != Kind::Eof {
        return parser.fail("Nothing may follow the graph", None);
    }
    let mut graph = parser.graph;
    graph.attrs = parser.scopes.swap_remove(0).attrs;
    // a node declared after an edge names it is declared
    let Graph { nodes, undeclared, .. } = &mut graph;
    undeclared.retain(|id, _| !nodes.contains_key(id));
    Ok(graph)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_nodes_edges_and_defaults() {
        let graph = parse(
            "digraph G {\n  graph [goal=\"Go\"]\n  node [shape=box]\n  subgraph x { label=\"Loop A\"; a [model=gpt-5.4] }\n  \
             a -> b -> exit [label=\"Yes \\\"now\\\" \\d\"]\n  exit [shape=Msquare]\n}",
        )
        .unwrap();
        assert_eq!(graph.name, "G");
        assert_eq!(graph.attrs["goal"].text, "Go");
        let a = &graph.nodes["a"];
        assert_eq!((a.attrs["shape"].text.as_str(), a.attrs["model"].text.as_str(), a.line), ("box", "gpt-5.4", 4));
        assert_eq!(a.subgraph_classes, ["loop-a"]);
        assert_eq!(graph.edges.len(), 2);
        assert_eq!(graph.edges[1].attrs["label"].text, "Yes \"now\" \\d");
        assert_eq!(graph.undeclared.keys().collect::<Vec<_>>(), ["b"]);
    }

    #[test]
    fn says_where_it_cannot_read_on() {
        for (source, message) in [
            ("graph G {}", "Only 'digraph' is supported, not 'graph' (line 1, column 1)"),
            (
                "digraph G {\n  a -> 1b\n}",
                "Invalid node ID '1b' (letter or _ first, then letters, digits, _) (line 2, column 8)",
            ),
            ("digraph G {\n  a [x=\"y]\n}", "Unclosed string (line 2, column 8)"),
            ("digraph G {\n  a [x=]\n}", "Value expected, found ']' (line 2, column 8)"),
            ("digraph G {\n  a\n", "'}' expected (line 3, column 1)"),
            ("digraph G {} x", "Nothing may follow the graph (line 1, column 14)"),
            ("digraph G { a @ }", "Unexpected character '@' (line 1, column 15)"),
        ] {
            assert_eq!(parse(source).err().map(|e| e.message).as_deref(), Some(message), "{source}");
        }
    }
}
