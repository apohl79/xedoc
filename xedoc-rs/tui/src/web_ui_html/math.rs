//! Protect LaTeX from Markdown escaping and emphasis before browser-side rendering.

use std::collections::HashMap;

use pulldown_cmark::Event;
use pulldown_cmark::Parser;
use pulldown_cmark::Tag;

pub(super) fn extract(source: &str) -> (String, HashMap<String, (bool, String)>) {
    let mut protected = Vec::new();
    let mut quotes = Vec::new();
    for (event, range) in Parser::new(source).into_offset_iter() {
        match event {
            Event::Start(Tag::BlockQuote) => quotes.push(range),
            Event::Code(_)
            | Event::Html(_)
            | Event::InlineHtml(_)
            | Event::Start(Tag::CodeBlock(_) | Tag::Link { .. } | Tag::Image { .. }) => {
                protected.push(range);
            }
            _ => {}
        }
    }
    let mut prefix = String::from("xedoc-math-");
    while source.contains(&prefix) {
        prefix.push('-');
    }
    let mut normalized = String::with_capacity(source.len());
    let mut formulas = HashMap::new();
    let mut copied = 0;
    let mut position = 0;
    let bytes = source.as_bytes();
    while position < bytes.len() {
        if let Some(range) = protected.iter().find(|range| range.contains(&position)) {
            position = range.end;
            continue;
        }
        let remaining = &bytes[position..];
        let (open, close, display) = if remaining.starts_with(b"\\(") {
            ("\\(", "\\)", false)
        } else if remaining.starts_with(b"\\[") {
            ("\\[", "\\]", true)
        } else if remaining.starts_with(b"$$") {
            ("$$", "$$", true)
        } else if remaining.starts_with(b"$") {
            ("$", "$", false)
        } else {
            position += 1;
            continue;
        };
        let escaped = bytes[..position]
            .iter()
            .rev()
            .take_while(|byte| **byte == b'\\')
            .count()
            % 2
            != 0;
        if escaped {
            position += open.len();
            continue;
        }
        let start = position + open.len();
        let mut end = start;
        while end < bytes.len() {
            if bytes[end..].starts_with(close.as_bytes()) {
                break;
            }
            if bytes[end] == b'\\' {
                end += 1;
            }
            end += 1;
        }
        if end >= bytes.len() {
            position = start;
            continue;
        }
        let after = end + close.len();
        let formula = &source[start..end];
        let single_dollar_invalid = open == "$"
            && (formula.is_empty()
                || formula.starts_with(char::is_whitespace)
                || formula.ends_with(char::is_whitespace)
                || formula.contains('\n')
                || bytes.get(after).is_some_and(u8::is_ascii_digit));
        if single_dollar_invalid
            || formula.len() > 16 * 1024
            || protected
                .iter()
                .any(|range| range.start < after && position < range.end)
        {
            position = start;
            continue;
        }
        let key = format!("{prefix}{}", formulas.len());
        normalized.push_str(&source[copied..position]);
        // Image tokens remain separate even beside another token or a code span.
        normalized.push_str(&format!("![{key}]({key})"));
        let quote_depth = quotes
            .iter()
            .filter(|range| range.contains(&position))
            .count();
        let mut content = String::with_capacity(formula.len());
        for (index, line) in formula.split_inclusive('\n').enumerate() {
            let mut line = line;
            if index > 0 {
                for _ in 0..quote_depth {
                    // Indentation includes enclosing lists, not just the quote container.
                    let Some(rest) = line.trim_start_matches([' ', '\t']).strip_prefix('>') else {
                        break;
                    };
                    line = rest.strip_prefix(' ').unwrap_or(rest);
                }
            }
            content.push_str(line);
        }
        formulas.insert(key, (display, content));
        copied = after;
        position = after;
    }
    normalized.push_str(&source[copied..]);
    (normalized, formulas)
}
