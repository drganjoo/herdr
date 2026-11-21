//! An append-only record of agent summaries.
//!
//! Each line is one finished turn. herdr reads it back to restore an agent's
//! title after a restart, and it doubles as a log of what every agent did.

use std::io::{BufRead, Read, Seek, SeekFrom, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Rotate to `<name>.1` beyond this size so the journal stays cheap to scan.
const JOURNAL_ROTATE_BYTES: u64 = 4 * 1024 * 1024;
/// Restores scan only the newest part of the journal.
const JOURNAL_SCAN_BYTES: u64 = 1024 * 1024;
const JOURNAL_PROMPT_CHARS: usize = 400;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalEntry {
    pub at_unix_ms: u64,
    pub agent: String,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    pub summary: String,
    /// The agent ended the turn waiting on the user (a question or decision).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub awaiting_input: bool,
}

impl JournalEntry {
    /// Shorten the stored prompt; the journal is an index, not a transcript.
    pub fn with_prompt(mut self, prompt: Option<&str>) -> Self {
        self.prompt = prompt.map(
            |prompt| match prompt.char_indices().nth(JOURNAL_PROMPT_CHARS) {
                Some((index, _)) => format!("{}…", &prompt[..index]),
                None => prompt.to_owned(),
            },
        );
        self
    }
}

pub fn append(path: &Path, entry: &JournalEntry) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::metadata(path).is_ok_and(|meta| meta.len() > JOURNAL_ROTATE_BYTES) {
        let mut rotated = path.as_os_str().to_owned();
        rotated.push(".1");
        std::fs::rename(path, rotated)?;
    }
    let mut line = serde_json::to_string(entry).map_err(std::io::Error::other)?;
    line.push('\n');
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(line.as_bytes())
}

/// The newest summary recorded for `session_id`.
pub fn last_summary_for_session(path: &Path, session_id: &str) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    let start = length.saturating_sub(JOURNAL_SCAN_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut reader = std::io::BufReader::new(file);
    if start > 0 {
        // Skip the partial line a tail read lands in.
        let mut partial = Vec::new();
        reader.read_until(b'\n', &mut partial).ok()?;
    }
    let mut text = String::new();
    reader.read_to_string(&mut text).ok()?;
    text.lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<JournalEntry>(line).ok())
        .find(|entry| entry.session_id == session_id)
        .map(|entry| entry.summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(session_id: &str, summary: &str) -> JournalEntry {
        JournalEntry {
            at_unix_ms: 1,
            agent: "claude".into(),
            session_id: session_id.into(),
            pane_id: Some("w1:p1".into()),
            workspace: None,
            cwd: None,
            prompt: None,
            summary: summary.into(),
            awaiting_input: false,
        }
    }

    #[test]
    fn journal_returns_the_newest_summary_for_a_session() {
        let path =
            std::env::temp_dir().join(format!("herdr-journal-test-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&path);
        append(&path, &entry("a", "first")).expect("append");
        append(&path, &entry("b", "other")).expect("append");
        append(&path, &entry("a", "second")).expect("append");

        assert_eq!(
            last_summary_for_session(&path, "a").as_deref(),
            Some("second")
        );
        assert_eq!(
            last_summary_for_session(&path, "b").as_deref(),
            Some("other")
        );
        assert_eq!(last_summary_for_session(&path, "c"), None);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn journal_prompts_are_shortened() {
        let entry = entry("a", "s").with_prompt(Some(&"x".repeat(1000)));
        assert_eq!(entry.prompt.expect("prompt").chars().count(), 401);
    }
}
