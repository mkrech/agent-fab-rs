//! What agent-fab checks in the text of a stylesheet and a script

use std::sync::LazyLock;

use regex::Regex;

/// Whether a model_stylesheet is one that agent-fab reads (src/workflow/stylesheet.ts): rules of
/// selectors (*, a shape, .class, #id) with declarations, between comments
pub fn stylesheet(source: &str) -> Result<(), String> {
    parse_stylesheet(source).map(|_| ())
}

/// A rule of a stylesheet for one of its selectors (StyleRule in agent-fab's src/workflow/stylesheet.ts)
#[derive(Clone, Debug, PartialEq)]
pub struct StyleRule {
    pub selector: String,
    /// * 0, a shape 1, .class 2, #id 3
    pub specificity: u8,
    pub order: usize,
    pub props: Vec<(String, String)>,
}

/// The rules of a model_stylesheet, as parseStylesheet in agent-fab's src/workflow/stylesheet.ts reads them
pub fn parse_stylesheet(source: &str) -> Result<Vec<StyleRule>, String> {
    let fail = |message: String| Err(format!("model_stylesheet: {message}"));
    let mut text = String::new();
    let mut rest = source;
    while let Some(at) = rest.find("/*") {
        text.push_str(&rest[..at]);
        let Some(end) = rest[at + 2..].find("*/") else { return fail("Unclosed comment".into()) };
        rest = &rest[at + 2 + end + 2..];
    }
    text.push_str(rest);
    static RULE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([^{}]+)\{([^{}]*)\}").unwrap());
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new("^[A-Za-z_][A-Za-z0-9_]*$").unwrap());
    let mut rules = vec![];
    for rule in RULE.captures_iter(&text) {
        let selectors: Vec<&str> = rule[1].split(',').map(super::trim).filter(|s| !s.is_empty()).collect();
        if selectors.is_empty() {
            return fail("Selector missing".into());
        }
        let mut props: Vec<(String, String)> = vec![];
        for declaration in rule[2].split(';').map(super::trim).filter(|d| !d.is_empty()) {
            let Some(colon) = declaration.find(':').filter(|colon| *colon > 0) else {
                return fail(format!("Invalid declaration '{declaration}'"));
            };
            let (key, value) = (super::trim(&declaration[..colon]), super::trim(&declaration[colon + 1..]));
            // a later one of the same property wins, in its first place
            match props.iter_mut().find(|(k, _)| k == key) {
                Some(prop) => prop.1 = value.into(),
                None => props.push((key.into(), value.into())),
            }
        }
        for selector in selectors {
            let specificity = match selector {
                "*" => 0,
                _ if selector.starts_with('#') => 3,
                _ if selector.starts_with('.') => 2,
                _ if NAME.is_match(selector) => 1,
                _ => return fail(format!("Unknown selector '{selector}'")),
            };
            rules.push(StyleRule { selector: selector.into(), specificity, order: rules.len(), props: props.clone() });
        }
    }
    let left = RULE.replace_all(&text, "");
    let left = super::trim(&left);
    if !left.is_empty() {
        return fail(format!("Unreadable part '{}'", utf16_start(left, 40)));
    }
    Ok(rules)
}

/// What the rules give a node: per property the one of the highest specificity, and of two alike the later
/// (resolveStyle in agent-fab's src/workflow/stylesheet.ts)
pub fn resolve_style(rules: &[StyleRule], id: &str, shape: &str, classes: &[String]) -> Vec<(String, String)> {
    let matches = |selector: &str| match selector {
        "*" => true,
        _ => match (selector.strip_prefix('#'), selector.strip_prefix('.')) {
            (Some(of), _) => of == id,
            (_, Some(class)) => classes.iter().any(|c| c == class),
            _ => selector == shape,
        },
    };
    let mut best: Vec<(String, (u8, usize, String))> = vec![];
    for rule in rules.iter().filter(|rule| matches(&rule.selector)) {
        for (prop, value) in &rule.props {
            let won = (rule.specificity, rule.order, value.clone());
            match best.iter_mut().find(|(p, _)| p == prop) {
                Some((_, had)) if (rule.specificity, rule.order) > (had.0, had.1) => *had = won,
                Some(_) => {}
                None => best.push((prop.clone(), won)),
            }
        }
    }
    best.into_iter().map(|(prop, (_, _, value))| (prop, value)).collect()
}

/// The first `units` UTF-16 units of the text, as JavaScript's slice gives them: half of an emoji at
/// the end is written as U+FFFD
fn utf16_start(text: &str, units: usize) -> String {
    let mut out = String::new();
    let mut taken = 0;
    for ch in text.chars() {
        if taken >= units {
            break;
        }
        taken += ch.len_utf16();
        out.push(if taken > units { '\u{fffd}' } else { ch });
    }
    out
}

/// The placeholders that stand inside '…' or "…" in a shell script, where agent-fab's own quotes of
/// their values no longer protect (src/workflow/template.ts)
pub fn placeholders_in_shell_quotes(script: &str) -> Vec<String> {
    static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| {
        // \s of JavaScript
        let s = r"[\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]";
        Regex::new(&format!(r"^\{{\{{{s}*([A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_\-]*)?){s}*\}}\}}")).unwrap()
    });
    let mut found: Vec<String> = vec![];
    let mut quote = None;
    let mut word_start = true;
    let mut i = 0;
    while let Some(ch) = script[i..].chars().next() {
        if script[i..].starts_with("{{")
            && let Some(m) = PLACEHOLDER.captures(&script[i..])
        {
            if quote.is_some() && !found.iter().any(|name| name == &m[1]) {
                found.push(m[1].to_string());
            }
            i += m[0].len();
            word_start = false;
            continue;
        }
        let next = i + ch.len_utf8();
        if quote == Some('\'') {
            if ch == '\'' {
                quote = None;
            }
            i = next;
            continue;
        }
        if ch == '\\' {
            i = script[next..].chars().next().map_or(script.len(), |after| next + after.len_utf8());
            word_start = false;
            continue;
        }
        if quote == Some('"') {
            if ch == '"' {
                quote = None;
            }
            i = next;
            continue;
        }
        if ch == '\'' || ch == '"' {
            quote = Some(ch);
            word_start = false;
            i = next;
            continue;
        }
        if ch == '#' && word_start {
            i = script[i..].find('\n').map_or(script.len(), |nl| i + nl);
            continue;
        }
        word_start = super::space(ch) || ";&|()<>".contains(ch);
        i = next;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gives_a_node_what_its_style_says() {
        let rules = parse_stylesheet(
            "* { model: a; provider: p } box { model: b } .fast { model: c } #x { model: d } \
                                      * { model: e; model: f }",
        )
        .unwrap();
        let style = |id: &str, shape: &str, classes: &[&str]| {
            let classes: Vec<String> = classes.iter().map(|c| c.to_string()).collect();
            resolve_style(&rules, id, shape, &classes)
        };
        let pair = |k: &str, v: &str| (k.to_string(), v.to_string());
        // the later * wins over the earlier one, and is beaten by shape, class and id
        assert_eq!(style("y", "tab", &[]), vec![pair("model", "f"), pair("provider", "p")]);
        assert_eq!(style("y", "box", &[]), vec![pair("model", "b"), pair("provider", "p")]);
        assert_eq!(style("y", "box", &["fast"]), vec![pair("model", "c"), pair("provider", "p")]);
        assert_eq!(style("x", "box", &["fast"]), vec![pair("model", "d"), pair("provider", "p")]);
    }

    #[test]
    fn reads_stylesheets_as_agent_fab() {
        assert_eq!(stylesheet("/* a */ * { model: x; } .fast, #a { provider: y }"), Ok(()));
        for (sheet, message) in [
            ("* { model: x } /* open", "Unclosed comment"),
            ("* { model }", "Invalid declaration 'model'"),
            ("a-b { model: x }", "Unknown selector 'a-b'"),
            (" , { model: x }", "Selector missing"),
            ("* { model: x } junk", "Unreadable part 'junk'"),
        ] {
            assert_eq!(stylesheet(sheet), Err(format!("model_stylesheet: {message}")), "{sheet}");
        }
    }

    #[test]
    fn finds_placeholders_inside_quotes() {
        let script = "echo {{ inputs.a }} \"x {{ inputs.b }}\" 'y {{inputs.c}}' \\\"{{ d }}\n# '{{ e }}'\necho \"{{ inputs.b }}\"";
        assert_eq!(placeholders_in_shell_quotes(script), ["inputs.b", "inputs.c"]);
    }
}
