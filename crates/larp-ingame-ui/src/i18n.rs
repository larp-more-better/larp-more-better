//! Simplified Chinese translations for the in-game overlay UI.
//!
//! The overlay follows the engine's display language ([`larp_core::i18n`]).
//! English is the source language: the table maps English literals to Chinese
//! and misses fall back to the English source. Formatting writes into the
//! caller's stack buffer, so drawing stays allocation-free.

use std::collections::HashMap;
use std::sync::OnceLock;

const ZH_CN_TSV: &str = include_str!("../locales/zh-CN.tsv");

fn catalog() -> &'static HashMap<&'static str, &'static str> {
    static CATALOG: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let mut map = HashMap::new();
        for line in ZH_CN_TSV.lines() {
            let line = line.trim_end_matches('\r');
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((en, zh)) = line.split_once('\t') {
                map.insert(en, zh);
            }
        }
        map
    })
}

/// Whether the overlay should draw in Simplified Chinese.
pub fn active() -> bool {
    larp_core::i18n::language() == "zh-CN"
}

/// Translates a UI string; unknown strings and non-Chinese languages return it unchanged.
pub fn tr<'a>(s: &'a str) -> &'a str {
    if s.is_empty() || !active() {
        return s;
    }
    catalog().get(s).copied().unwrap_or(s)
}

/// Writes a translated template into `out`, filling `{0}`, `{1}`, ... with `args`.
pub fn write_tf(
    out: &mut impl core::fmt::Write,
    template: &str,
    args: &[&dyn core::fmt::Display],
) -> core::fmt::Result {
    let mut rest = tr(template);
    while let Some((before, after_open)) = rest.split_once('{') {
        out.write_str(before)?;
        if let Some((index, after)) = after_open.split_once('}')
            && let Ok(index) = index.parse::<usize>()
            && let Some(arg) = args.get(index)
        {
            write!(out, "{arg}")?;
            rest = after;
            continue;
        }
        out.write_str("{")?;
        rest = after_open;
    }
    out.write_str(rest)
}

/// Fills a translated template into a new `String` (for non-hot paths such as
/// the classic text menu).
pub fn tf(template: &str, args: &[&dyn core::fmt::Display]) -> String {
    let mut out = String::new();
    let _ = write_tf(&mut out, template, args);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placeholders(text: &str) -> Vec<String> {
        let mut found = Vec::new();
        let mut rest = text;
        while let Some((_, after_open)) = rest.split_once('{') {
            if let Some((index, after_close)) = after_open.split_once('}') {
                if !index.is_empty() && index.chars().all(|c| c.is_ascii_digit()) {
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
    fn catalog_is_well_formed_and_keeps_placeholders() {
        let catalog = catalog();
        assert!(catalog.len() > 100, "expected bundled translations");
        for (en, zh) in catalog {
            assert!(!en.trim().is_empty());
            assert!(!zh.trim().is_empty(), "{en:?} has no translation");
            assert_ne!(en, zh, "{en:?} was copied untranslated");
            assert_eq!(
                placeholders(en),
                placeholders(zh),
                "{en:?}: placeholder mismatch"
            );
        }
    }

    #[test]
    fn template_substitution_matches_english_source() {
        let mut out = crate::line::Line::<64>::new();
        write_tf(&mut out, "{0} settings need a game restart to apply", &[&3]).unwrap();
        assert_eq!(out.as_str(), "3 settings need a game restart to apply");
    }
}
