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

/// Translates a UI string. Unknown strings and the English language return the
/// input unchanged.
pub fn tr(s: &str) -> &str {
    if s.is_empty() || !ZH_CN.load(Ordering::Acquire) {
        return s;
    }
    catalog().get(s).map(String::as_str).unwrap_or(s)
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
