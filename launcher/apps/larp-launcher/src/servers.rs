//! The public servers of AmericasM (<https://americasm.tech>), a separate multiplayer program: their list, read only
//! while the Servers page is open, and the link that opens one of them in the AmericasM already installed.
//!
//! What a server says about itself is written by its owner. It is shortened, cleaned and shown as plain text, and only
//! an id of the exact shape goes into the link.

use crate::updater::HttpClient;
use std::{collections::HashSet, path::PathBuf};

pub const LIST_URL: &str = "https://americasm.tech/v1/directory";
pub const SITE_URL: &str = "https://americasm.tech";
const LIST_BYTES: usize = 4 << 20;
pub const LIST_MAX: usize = 500;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Server {
    pub id: String,
    pub name: String,
    pub about: String,
    pub tags: Vec<String>,
    pub players: u32,
    pub places: u32,
    /// Only players its owner let in may join.
    pub whitelist: bool,
}

impl Server {
    pub fn full(&self) -> bool {
        self.places > 0 && self.players >= self.places
    }

    /// Every word of `query` is in the name, a tag or the description.
    pub fn matches(&self, query: &str) -> bool {
        let text = format!("{} {} {}", self.name, self.tags.join(" "), self.about).to_lowercase();
        query
            .to_lowercase()
            .split_whitespace()
            .all(|word| text.contains(word))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListError {
    /// No list came back. The reason is for the log.
    Unreachable(String),
    /// Something came back that is not the list.
    Unreadable,
}

/// `cta:` and 32 lowercase hexadecimal digits.
fn is_id(id: &str) -> bool {
    id.strip_prefix("cta:").is_some_and(|hex| {
        hex.len() == 32 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// The link that opens AmericasM on this server.
pub fn join_link(id: &str) -> Option<String> {
    is_id(id).then(|| format!("americasm://connect/{id}"))
}

/// One line of at most `max` characters, without control characters or those that turn the direction of the text.
fn clean(text: &str, max: usize) -> String {
    let plain: String = text
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                c
            }
        })
        .filter(|c| {
            !matches!(
                c,
                '\u{61c}'
                    | '\u{200b}'..='\u{200f}'
                    | '\u{202a}'..='\u{202e}'
                    | '\u{2060}'..='\u{206f}'
                    | '\u{feff}'
            )
        })
        .collect();
    let line = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= max {
        return line;
    }
    let cut: String = line.chars().take(max).collect();
    format!("{}…", cut.trim_end())
}

fn server(entry: &serde_json::Value) -> Option<Server> {
    let id = entry["server_id"].as_str().filter(|id| is_id(id))?;
    let name = clean(entry["name"].as_str()?, 80);
    if name.is_empty() {
        return None;
    }
    let count = |key: &str| {
        entry[key]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n <= 100_000)
            .unwrap_or(0)
    };
    Some(Server {
        id: id.into(),
        name,
        about: clean(entry["description"].as_str().unwrap_or_default(), 300),
        tags: entry["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|tag| tag.as_str())
            .map(|tag| clean(tag, 24))
            .filter(|tag| !tag.is_empty())
            .take(6)
            .collect(),
        players: count("players"),
        places: count("max_players"),
        whitelist: entry["whitelisted"].as_bool().unwrap_or(false),
    })
}

/// The list with the fullest servers first. An entry that is not well formed is left out.
fn read(answer: &[u8]) -> Result<Vec<Server>, ListError> {
    let entries: Vec<serde_json::Value> =
        serde_json::from_slice(answer).map_err(|_| ListError::Unreadable)?;
    let mut seen = HashSet::new();
    let mut servers: Vec<Server> = entries
        .iter()
        .filter_map(server)
        .filter(|s| seen.insert(s.id.clone()))
        .collect();
    servers.sort_by_key(|s| std::cmp::Reverse(s.players));
    servers.truncate(LIST_MAX);
    Ok(servers)
}

/// Nothing about the player or the PC is sent.
pub fn fetch(http: &dyn HttpClient) -> Result<Vec<Server>, ListError> {
    let answer = http
        .get_bytes_with_headers(LIST_URL, LIST_BYTES, &[("Accept", "application/json")])
        .map_err(|e| ListError::Unreachable(format!("{e:#}")))?;
    read(&answer)
}

/// The program in the command Windows keeps for a kind of link: `"C:\...\AmericasM.exe" --connect-uri "%1"`.
#[cfg(any(windows, test))]
fn program_of(command: &str) -> Option<PathBuf> {
    let command = command.trim();
    let program = match command.strip_prefix('"') {
        Some(rest) => rest.split_once('"')?.0,
        None => command.split_whitespace().next()?,
    };
    (!program.is_empty()).then(|| PathBuf::from(program))
}

/// Windows has a program for AmericasM's links and that program is still in place.
#[cfg(windows)]
pub fn americasm_installed() -> bool {
    use windows::{
        Win32::System::Registry::{HKEY_CLASSES_ROOT, RRF_RT_REG_SZ, RegGetValueW},
        core::{PCWSTR, w},
    };
    let mut buf = [0u16; 2048];
    let mut size = size_of_val(&buf) as u32;
    let found = unsafe {
        RegGetValueW(
            HKEY_CLASSES_ROOT,
            w!("americasm\\shell\\open\\command"),
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
        .is_ok()
    };
    let command =
        String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1).min(buf.len())]);
    found && program_of(&command).is_some_and(|exe| exe.is_file())
}

#[cfg(not(windows))]
pub fn americasm_installed() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn id(n: u32) -> String {
        format!("cta:{n:032x}")
    }

    fn list(entries: serde_json::Value) -> Vec<Server> {
        read(entries.to_string().as_bytes()).unwrap()
    }

    #[test]
    fn list_is_read_with_the_fullest_server_first() {
        let servers = list(json!([
            { "server_id": id(1), "name": "Quiet", "players": 0, "max_players": 64, "server_version": "6.4.2" },
            { "server_id": id(2), "name": "Busy", "description": "Serious RP", "players": 6, "max_players": 6,
              "tags": ["rp", 7, "", "eu"], "whitelisted": true },
        ]));
        assert_eq!(
            servers[0],
            Server {
                id: id(2),
                name: "Busy".into(),
                about: "Serious RP".into(),
                tags: vec!["rp".into(), "eu".into()],
                players: 6,
                places: 6,
                whitelist: true,
            }
        );
        assert!(servers[0].full() && !servers[1].full());
        assert_eq!(servers[1].name, "Quiet");
    }

    #[test]
    fn malformed_entries_do_not_spoil_the_others() {
        let servers = list(json!([
            null, "text", {},
            { "server_id": "cta:../../x", "name": "Path" },
            { "server_id": id(1) },
            { "server_id": id(2), "name": " \u{202e}\n" },
            { "server_id": id(3), "name": "Kept", "players": -4, "max_players": "64", "tags": "rp",
              "description": 7, "whitelisted": "yes" },
            { "server_id": id(3), "name": "Again" },
        ]));
        assert_eq!(servers.len(), 1);
        let kept = &servers[0];
        assert_eq!(kept.name, "Kept");
        assert!(kept.players == 0 && kept.places == 0 && kept.tags.is_empty());
        assert!(kept.about.is_empty() && !kept.whitelist && !kept.full());
        for answer in ["", "{\"error\":1}", "<html>"] {
            assert_eq!(
                read(answer.as_bytes()),
                Err(ListError::Unreadable),
                "{answer}"
            );
        }
    }

    #[test]
    fn texts_become_one_short_plain_line() {
        assert_eq!(clean("a\u{0}b\r\n\t c\u{202e}d\u{200b}", 80), "a b cd");
        assert_eq!(clean("ééééé", 3), "ééé…");
        assert_eq!(clean("ab cd", 3), "ab…");
    }

    #[test]
    fn search_needs_every_word() {
        let server = &list(json!([
            { "server_id": id(1), "name": "Vice Nights", "tags": ["RP"], "description": "Português" }
        ]))[0];
        for query in ["", "vice rp", "PORTUGUÊS", "  night "] {
            assert!(server.matches(query), "{query}");
        }
        assert!(!server.matches("vice drift"));
    }

    #[test]
    fn only_an_exact_id_goes_into_the_link() {
        assert_eq!(
            join_link(&id(10)),
            Some(format!("americasm://connect/{}", id(10)))
        );
        for bad in [
            String::new(),
            "cta:1".into(),
            id(10).to_uppercase(),
            format!("{} ", id(1)),
            format!("{}&x=1", id(1)),
            format!("{}\" --x", id(1)),
        ] {
            assert_eq!(join_link(&bad), None, "{bad}");
        }
    }

    #[test]
    fn program_is_taken_from_the_windows_command() {
        assert_eq!(
            program_of(r#""C:\A b\AmericasM.exe" --connect-uri "%1""#),
            Some(PathBuf::from(r"C:\A b\AmericasM.exe"))
        );
        assert_eq!(
            program_of(r"C:\AmericasM.exe %1"),
            Some(PathBuf::from(r"C:\AmericasM.exe"))
        );
        for bad in ["", "  ", "\"", "\"\" %1"] {
            assert_eq!(program_of(bad), None, "{bad}");
        }
    }
}
