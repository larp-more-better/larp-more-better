//! Display language for the launcher UI.
//!
//! English is the source language: the code keeps writing English literals and
//! the embedded locale table maps them to the active language. A lookup miss
//! (or English itself) returns the source string unchanged.

use std::{
    collections::HashMap,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

const ZH_CN_JSON: &str = include_str!("../../../locales/zh-CN.json");

/// `true` when the active display language is Simplified Chinese.
static ZH_CN: AtomicBool = AtomicBool::new(false);

fn catalog() -> &'static HashMap<String, String> {
    static CATALOG: OnceLock<HashMap<String, String>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let value: serde_json::Value =
            serde_json::from_str(ZH_CN_JSON).expect("embedded zh-CN locale parses");
        value["messages"]
            .as_object()
            .expect("embedded zh-CN locale has messages")
            .iter()
            .map(|(key, text)| {
                (
                    key.clone(),
                    text.as_str()
                        .expect("embedded zh-CN translation is a string")
                        .to_string(),
                )
            })
            .collect()
    })
}

/// Maps a system or user language tag to a bundled display language.
/// Only Simplified Chinese is bundled; Traditional Chinese falls back to English.
fn normalize(tag: &str) -> Option<&'static str> {
    let tag = tag.trim().split(['.', '@']).next().unwrap_or_default();
    let tag = if tag.contains('_') {
        tag.replace('_', "-")
    } else {
        tag.to_string()
    };
    let tag = tag.to_ascii_lowercase();
    if tag == "zh"
        || tag == "zh-cn"
        || tag == "zh-hans"
        || tag.starts_with("zh-hans-")
        || tag == "zh-sg"
    {
        Some("zh-CN")
    } else if tag == "en" || tag.starts_with("en-") {
        Some("en")
    } else {
        None
    }
}

#[cfg(windows)]
fn system_languages() -> Vec<String> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserPreferredUILanguages(
            flags: u32,
            count: *mut u32,
            names: *mut u16,
            size: *mut u32,
        ) -> i32;
    }

    const MUI_LANGUAGE_NAME: u32 = 8;
    let (mut count, mut size) = (0, 0);
    // SAFETY: a null buffer queries the required count of UTF-16 units.
    if unsafe {
        GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &mut count,
            std::ptr::null_mut(),
            &mut size,
        )
    } == 0
    {
        return Vec::new();
    }
    let mut names = vec![0; size as usize];
    // SAFETY: the UTF-16 output buffer contains size units.
    if unsafe {
        GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, names.as_mut_ptr(), &mut size)
    } == 0
    {
        return Vec::new();
    }
    names
        .split(|&unit| unit == 0)
        .take_while(|tag| !tag.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

#[cfg(not(windows))]
fn system_languages() -> Vec<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .find_map(|key| std::env::var(key).ok().filter(|tag| !tag.is_empty()))
        .into_iter()
        .collect()
}

/// Selects the display language. Precedence: an explicit tag (`--lang`), the
/// `LARP_LANGUAGE` environment variable, the Windows UI language, then English.
/// `None`, `"auto"` and `"system"` skip to the system language.
pub fn init(explicit: Option<&str>) -> &'static str {
    let specified = explicit.map(str::trim).filter(|tag| !tag.is_empty());
    let env = specified
        .is_none()
        .then(|| std::env::var("LARP_LANGUAGE").ok())
        .flatten();
    let chosen = match specified.or(env.as_deref()) {
        Some(tag) if !tag.eq_ignore_ascii_case("auto") && !tag.eq_ignore_ascii_case("system") => {
            normalize(tag).unwrap_or("en")
        }
        _ => system_languages()
            .iter()
            .find_map(|tag| normalize(tag))
            .unwrap_or("en"),
    };
    set_language(chosen)
}

/// Switches the active language at runtime and returns the normalised tag.
pub fn set_language(tag: &str) -> &'static str {
    let tag = normalize(tag).unwrap_or("en");
    ZH_CN.store(tag == "zh-CN", Ordering::Release);
    language()
}

pub fn language() -> &'static str {
    if ZH_CN.load(Ordering::Acquire) {
        "zh-CN"
    } else {
        "en"
    }
}

/// A catalog entry that contains `{0}`, `{1}`, ... or named `{name}`
/// placeholders. Many UI strings are built with `format!` at the call site;
/// matching them against these templates keeps those messages translated
/// without rewriting every call.
struct Template {
    /// Literal text between the placeholders, `tokens.len() + 1` parts.
    literals: Vec<String>,
    /// Placeholder names in order of appearance.
    tokens: Vec<String>,
    target: String,
    literal_len: usize,
}

/// Returns `true` for a placeholder token: digits (`{0}`) or a Rust-style
/// identifier (`{ver}`, `{MIN_NV_HEAP_MIB}`).
fn is_placeholder(token: &str) -> bool {
    let bytes = token.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    if bytes.iter().all(|b| b.is_ascii_digit()) {
        return true;
    }
    bytes.iter().enumerate().all(|(i, b)| {
        b.is_ascii_alphanumeric() || (*b == b'_' && i > 0) || (i == 0 && b.is_ascii_alphabetic())
    })
}

/// Splits a template into literal parts and placeholder names. Returns `None`
/// when the string has no placeholder.
fn split_template(key: &str) -> Option<(Vec<String>, Vec<String>)> {
    let mut literals = Vec::new();
    let mut tokens: Vec<String> = Vec::new();
    let mut rest = key;
    let mut literal = String::new();
    while let Some((before, after_open)) = rest.split_once('{') {
        if let Some((token, after)) = after_open.split_once('}')
            && is_placeholder(token)
        {
            literal.push_str(before);
            literals.push(std::mem::take(&mut literal));
            tokens.push(token.to_string());
            rest = after;
            continue;
        }
        literal.push_str(before);
        literal.push('{');
        rest = after_open;
    }
    if tokens.is_empty() {
        return None;
    }
    literal.push_str(rest);
    literals.push(literal);
    Some((literals, tokens))
}

fn templates() -> &'static [Template] {
    static TEMPLATES: OnceLock<Vec<Template>> = OnceLock::new();
    TEMPLATES.get_or_init(|| {
        let mut list: Vec<Template> = catalog()
            .iter()
            .filter_map(|(key, target)| {
                let (literals, tokens) = split_template(key)?;
                let literal_len: usize = literals.iter().map(String::len).sum();
                // A template made only of placeholders would match everything.
                if literal_len == 0 {
                    return None;
                }
                Some(Template {
                    literals,
                    tokens,
                    target: target.clone(),
                    literal_len,
                })
            })
            .collect();
        // Most specific (longest literal skeleton) wins.
        list.sort_by(|a, b| b.literal_len.cmp(&a.literal_len));
        list
    })
}

impl Template {
    /// Matches `input` against the literal skeleton and returns the captured
    /// value for every placeholder name.
    fn captures(&self, input: &str) -> Option<Vec<Option<String>>> {
        let first = &self.literals[0];
        let rest = input.strip_prefix(first.as_str())?;
        let last = self.literals.last().unwrap();
        let middle = &self.literals[1..self.literals.len() - 1];
        let mut args: Vec<Option<String>> = vec![None; self.tokens.len()];
        let mut pos = 0usize;
        for (i, part) in middle.iter().enumerate() {
            let found = rest[pos..].find(part.as_str())?;
            args[i] = Some(rest[pos..pos + found].to_string());
            pos += found + part.len();
        }
        if !rest[pos..].ends_with(last.as_str()) {
            return None;
        }
        let end = rest.len() - last.len();
        if end < pos {
            return None;
        }
        let slot = self.tokens.len() - 1;
        args[slot] = Some(rest[pos..end].to_string());
        Some(args)
    }

    fn render(&self, args: &[Option<String>]) -> String {
        let mut out = String::new();
        let mut rest = self.target.as_str();
        while let Some((before, after_open)) = rest.split_once('{') {
            out.push_str(before);
            if let Some((token, after)) = after_open.split_once('}')
                && let Some(slot) = self.tokens.iter().position(|t| t == token)
                && let Some(arg) = args.get(slot).and_then(Option::as_deref)
            {
                out.push_str(arg);
                rest = after;
                continue;
            }
            out.push('{');
            rest = after_open;
        }
        out.push_str(rest);
        out
    }
}

/// Translates a `format!`-built message using the template catalog. Captured
/// arguments are translated themselves when they match a catalog entry, so
/// `"High-End PC applied"` becomes `"已应用 高端 PC"`.
fn translate_template(input: &str) -> Option<String> {
    for template in templates() {
        let Some(mut args) = template.captures(input) else {
            continue;
        };
        for arg in args.iter_mut().flatten() {
            if let Some(hit) = catalog().get(arg.as_str()) {
                *arg = hit.clone();
            }
        }
        return Some(template.render(&args));
    }
    None
}

/// Translates messages that join independent pieces with the UI separator
/// (`"Folder · status · size"`), translating each piece on its own.
fn translate_segments(input: &str) -> Option<String> {
    if !input.contains(" · ") {
        return None;
    }
    let mut out = String::new();
    let mut changed = false;
    for (i, part) in input.split(" · ").enumerate() {
        if i > 0 {
            out.push_str(" · ");
        }
        match catalog().get(part).or_else(|| catalog().get(part.trim())) {
            Some(hit) => {
                changed = true;
                out.push_str(hit);
            }
            None => out.push_str(part),
        }
    }
    changed.then_some(out)
}

/// Translates a UI string. Unknown strings and the English language return the
/// input unchanged. Strings built with `format!` are matched against catalog
/// templates (`"{0} saved"` and the like), and joined messages against their
/// individual pieces.
pub fn tr(s: &str) -> &str {
    if s.is_empty() || !ZH_CN.load(Ordering::Acquire) {
        return s;
    }
    if let Some(hit) = catalog().get(s) {
        return hit.as_str();
    }
    static CACHE: OnceLock<std::sync::Mutex<HashMap<String, &'static str>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    if let Ok(hit) = cache.lock()
        && let Some(found) = hit.get(s)
    {
        return found;
    }
    let Some(translated) = translate_template(s).or_else(|| translate_segments(s)) else {
        return s;
    };
    let leaked: &'static str = Box::leak(translated.into_boxed_str());
    if let Ok(mut guard) = cache.lock() {
        guard.insert(s.to_string(), leaked);
    }
    leaked
}

/// Translates a template and fills `{0}`, `{1}`, ... with `args`.
pub fn tf(template: &str, args: &[&str]) -> String {
    let mut out = String::new();
    let mut rest = tr(template);
    while let Some((before, after_open)) = rest.split_once('{') {
        out.push_str(before);
        if let Some((index, after)) = after_open.split_once('}')
            && let Ok(index) = index.parse::<usize>()
            && let Some(arg) = args.get(index)
        {
            out.push_str(arg);
            rest = after;
        } else {
            out.push('{');
            rest = after_open;
        }
    }
    out.push_str(rest);
    out
}

/// Terminal column width of a Unicode scalar value: 2 for CJK / full-width
/// characters, 1 for ASCII and European Latin.
pub fn char_width(c: char) -> usize {
    if matches!(
        c as u32,
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3040..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x20000..=0x2FFFD
    ) {
        2
    } else {
        1
    }
}

/// Whether a character can be drawn as a standalone line-break unit (CJK and
/// full-width punctuation).
pub fn is_wide(c: char) -> bool {
    char_width(c) > 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placeholders(text: &str) -> Vec<String> {
        let mut found = Vec::new();
        let mut rest = text;
        while let Some((_, after_open)) = rest.split_once('{') {
            if let Some((index, after_close)) = after_open.split_once('}') {
                if index.chars().all(|c| c.is_ascii_digit()) && !index.is_empty() {
                    found.push(index.to_string());
                }
                rest = after_close;
            } else {
                break;
            }
        }
        found.sort();
        found
    }

    #[test]
    fn tags_normalise_to_supported_languages() {
        assert_eq!(normalize("zh"), Some("zh-CN"));
        assert_eq!(normalize("zh-CN"), Some("zh-CN"));
        assert_eq!(normalize("ZH_cn.UTF-8"), Some("zh-CN"));
        assert_eq!(normalize("zh-Hans"), Some("zh-CN"));
        assert_eq!(normalize("zh-Hans-CN"), Some("zh-CN"));
        assert_eq!(normalize("zh-SG"), Some("zh-CN"));
        assert_eq!(normalize("zh-TW"), None);
        assert_eq!(normalize("zh-Hant"), None);
        assert_eq!(normalize("en"), Some("en"));
        assert_eq!(normalize("en-GB"), Some("en"));
        assert_eq!(normalize("de-DE"), None);
        assert_eq!(normalize(""), None);
    }

    #[test]
    fn embedded_catalog_is_complete_and_keeps_placeholders() {
        let catalog = catalog();
        assert!(catalog.len() > 100, "expected bundled translations");
        for (source, translated) in catalog {
            assert!(!source.trim().is_empty(), "empty source key");
            assert!(
                !translated.trim().is_empty(),
                "{source:?} has no translation"
            );
            assert_ne!(source, translated, "{source:?} was copied untranslated");
            assert_eq!(
                placeholders(source),
                placeholders(translated),
                "{source:?}: placeholder mismatch"
            );
        }
    }

    #[test]
    fn template_fills_numbered_arguments_and_keeps_other_braces() {
        assert_eq!(
            tf("{0} of {1} ({0} again)", &["two", "3"]),
            "two of 3 (two again)"
        );
        assert_eq!(
            tf("missing {2}, named {name}, trailing {", &["a"]),
            "missing {2}, named {name}, trailing {"
        );
    }
}
