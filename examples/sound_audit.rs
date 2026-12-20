use arad_forge::core::archive::{DecompileMode, Rendered, Source};
use arad_forge::core::script::syntax::{TokenKind, tokenize_line};
use arad_forge::core::text::EncodingChoice;
use std::{collections::BTreeMap, path::Path};
fn main() {
    let arg = std::env::args().nth(1).unwrap();
    let source = Source::open(Path::new(&arg), EncodingChoice::Auto).unwrap();
    let mut found: BTreeMap<String, (usize, Vec<String>)> = BTreeMap::new();
    for path in source.paths() {
        let rendered = source.render(&path, DecompileMode::Structured, false);
        let text = match rendered {
            Rendered::Script { text, .. } | Rendered::Text { text, .. } => text,
            _ => continue,
        };
        let mut tag = String::new();
        let mut in_str = false;
        for line in text.lines() {
            let (tokens, state) = tokenize_line(line, in_str);
            in_str = state;
            for token in tokens {
                let value = &line[token.range];
                if token.kind == TokenKind::Tag {
                    tag = value.to_ascii_lowercase();
                }
                if token.kind == TokenKind::CloseTag {
                    tag.clear();
                }
                if !tag.is_empty()
                    && ["sound", "wav", "bgm", "music"]
                        .iter()
                        .any(|s| tag.contains(s))
                    && !matches!(
                        token.kind,
                        TokenKind::Text | TokenKind::Comment | TokenKind::Tag
                    )
                {
                    let e = found.entry(tag.clone()).or_default();
                    e.0 += 1;
                    let sample = format!("{path}: {line}");
                    if e.1.len() < 4 && !e.1.contains(&sample) {
                        e.1.push(sample);
                    }
                }
            }
        }
    }
    for (tag, (count, examples)) in found {
        println!("{tag} ({count})");
        for s in examples {
            println!("  {s}");
        }
    }
}
