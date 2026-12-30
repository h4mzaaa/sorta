//! Build-time notices bundled into the executable and shown in About.
//!
//! * `SUPPORTERS.txt` - optional, offline list of people who explicitly agreed
//!   to be named (pseudonyms welcome). Blank lines and lines starting with `#`
//!   are ignored. Each entry is cleaned to plain text, stripped of control and
//!   direction-override characters, capped at [`MAX_SUPPORTER_CHARS`] characters
//!   and refused if it contains markup or looks like a link. At most
//!   [`MAX_SUPPORTER_ENTRIES`] entries are shown. An empty list (the default)
//!   hides the Supporters section in About.
//! * `THIRD_PARTY_NOTICES.txt` - generated from the locked dependency graph
//!   (see README.md) and shown in About together with the Cairo font license.
//!
//! All three files are embedded with `include_str!`, so About works offline.

/// Raw UTF-8 supporters file bundled at build time.
pub const SUPPORTERS_RAW: &str = include_str!("../SUPPORTERS.txt");
/// Generated third-party license notices bundled at build time.
pub const THIRD_PARTY_NOTICES: &str = include_str!("../THIRD_PARTY_NOTICES.txt");
/// Cairo font license (SIL Open Font License 1.1) bundled at build time.
pub const CAIRO_LICENSE: &str = include_str!("../ui/assets/fonts/OFL-Cairo.txt");

/// Longest supporter entry shown in About, in Unicode scalar values.
pub const MAX_SUPPORTER_CHARS: usize = 48;
/// Most supporter entries shown in About.
pub const MAX_SUPPORTER_ENTRIES: usize = 200;

/// Supporters parsed from the bundled `SUPPORTERS.txt`.
pub fn supporters() -> Vec<String> {
    parse_supporters(SUPPORTERS_RAW)
}

/// Parse and sanitize supporter lines. Pure so it can be tested exhaustively.
pub fn parse_supporters(raw: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in raw.lines() {
        if names.len() >= MAX_SUPPORTER_ENTRIES {
            break;
        }
        if let Some(name) = clean_supporter_line(line) {
            names.push(name);
        }
    }
    names
}

fn clean_supporter_line(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    // Plain text only: no HTML/XML markup or entities, and no links. Lines
    // that look like either are dropped instead of trying to repair them.
    if trimmed.contains(['<', '>', '&']) || looks_like_link(trimmed) {
        return None;
    }
    let cleaned: String = trimmed
        .chars()
        .filter(|ch| !ch.is_control() && !is_direction_override(*ch))
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        return None;
    }
    let name: String = cleaned.chars().take(MAX_SUPPORTER_CHARS).collect();
    Some(name.trim_end().to_string())
}

fn looks_like_link(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("://")
        || lower.contains("www.")
        || lower.starts_with("mailto:")
        || lower.contains("javascript:")
        || lower.contains("data:")
}

/// Bidi embedding/override and isolate controls that could visually reorder
/// surrounding text in the Supporters list.
fn is_direction_override(ch: char) -> bool {
    matches!(
        ch,
        '\u{200E}' | '\u{200F}' | '\u{061C}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_and_blank_lines_are_ignored() {
        let raw = "# Sorta supporters\n\n  # another comment\nLayla\n  Omar  \r\n";
        assert_eq!(parse_supporters(raw), vec!["Layla".to_string(), "Omar".to_string()]);
    }

    #[test]
    fn markup_links_and_control_characters_are_not_shown() {
        let raw = [
            "<b>Mallory</b>",
            "https://example.com",
            "www.example.com",
            "mailto:someone@example.com",
            "A & B",
            "Good\u{202E}Name",
            "Line\u{0007}Break",
            "   ",
            "سارة",
            "Alex",
        ]
        .join("\n");
        assert_eq!(
            parse_supporters(&raw),
            vec!["GoodName".to_string(), "LineBreak".to_string(), "سارة".to_string(), "Alex".to_string()]
        );
    }

    #[test]
    fn long_entries_are_capped_and_the_list_is_bounded() {
        let long = "a".repeat(MAX_SUPPORTER_CHARS + 20);
        let parsed = parse_supporters(&long);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].chars().count(), MAX_SUPPORTER_CHARS);

        let many = (0..MAX_SUPPORTER_ENTRIES + 25)
            .map(|index| format!("Friend {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let parsed = parse_supporters(&many);
        assert_eq!(parsed.len(), MAX_SUPPORTER_ENTRIES);
        assert_eq!(parsed[0], "Friend 0");
    }

    #[test]
    fn the_bundled_files_are_present_and_non_empty() {
        assert!(!THIRD_PARTY_NOTICES.trim().is_empty());
        assert!(CAIRO_LICENSE.contains("SIL OPEN FONT LICENSE"));
        // The shipped default list is comments only, so the UI hides the section.
        assert!(supporters().is_empty());
    }
}
