//! Single-line, private recording labels. The same value object guards UI and storage.
pub const MAX_MEETING_TAGS: usize = 8;

#[derive(Clone, PartialEq, Eq)]
pub struct MeetingTag(String);

impl MeetingTag {
    pub fn parse(input: &str) -> Option<Self> {
        // Share the marker policy for controls, bidi formatting and multi-line input.
        let label = super::marker_label(input)??;
        (label.chars().count() <= 32).then(|| Self(label.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Matches SQLite's built-in NOCASE, which folds ASCII only.
    pub fn matches(&self, other: &Self) -> bool {
        self.0.eq_ignore_ascii_case(other.as_str())
    }
}

impl std::fmt::Debug for MeetingTag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MeetingTag(<redacted>)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_single_line_tags_are_trimmed_not_logged_or_fuzzy_matched() {
        for invalid in ["", "  ", "a\nb", "abc\u{202e}d", &"界".repeat(33)] {
            assert!(MeetingTag::parse(invalid).is_none());
        }
        let tag = MeetingTag::parse("  開発 Ui  ").unwrap();
        assert_eq!(tag.as_str(), "開発 Ui");
        assert!(tag.matches(&MeetingTag::parse("開発 UI").unwrap()));
        assert!(!tag.matches(&MeetingTag::parse("開発").unwrap()));
        assert!(!format!("{tag:?}").contains("開発"));
    }
}
