//! An append-only record of agent summaries.
//!
//! Each line is one finished turn. herdr reads it back to restore an agent's
//! title after a restart, and it doubles as a log of what every agent did.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const JOURNAL_ROTATE_BYTES: u64 = 4 * 1024 * 1024;
/// Includes the active file.
const JOURNAL_MAX_FILES: usize = 10;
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

pub fn append(path: &Path, entry: &JournalEntry) -> io::Result<()> {
    let mut line = serde_json::to_string(entry).map_err(io::Error::other)?;
    line.push('\n');
    append_line(path, line.as_bytes(), JOURNAL_ROTATE_BYTES)
}

fn append_line(path: &Path, line: &[u8], max_bytes: u64) -> io::Result<()> {
    fs::create_dir_all(journal_directory(path))?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))?;
    lock.lock()?;

    let legacy = legacy_archive(path);
    if let Some(metadata) = file_metadata(&legacy)? {
        fs::rename(
            &legacy,
            available_archive(path, metadata.modified()?.into())?,
        )?;
    }

    let rotate = file_metadata(path)?.is_some_and(|file| {
        file.len() > 0 && file.len().saturating_add(line.len() as u64) > max_bytes
    });
    if rotate {
        let archives = dated_archives(path)?;
        // Leave room for the file being rotated and the new active file.
        for old in archives.iter().rev().skip(JOURNAL_MAX_FILES - 2) {
            fs::remove_file(old)?;
        }
        fs::rename(
            path,
            available_archive(path, time::OffsetDateTime::now_utc())?,
        )?;
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(line)
}

fn journal_directory(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn file_metadata(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn legacy_archive(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".1");
    name.into()
}

fn archive_stem(path: &Path) -> io::Result<&str> {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or_else(|| io::Error::other("Invalid journal filename"))
}

fn available_archive(path: &Path, mut date: time::OffsetDateTime) -> io::Result<PathBuf> {
    let stem = archive_stem(path)?;
    loop {
        let name = format!(
            "{stem}-{:04}-{:02}-{:02}T{:02}-{:02}-{:02}.{:09}Z.jsonl",
            date.year(),
            u8::from(date.month()),
            date.day(),
            date.hour(),
            date.minute(),
            date.second(),
            date.nanosecond(),
        );
        let archive = path.with_file_name(name);
        if file_metadata(&archive)?.is_none() {
            return Ok(archive);
        }
        date += time::Duration::NANOSECOND;
    }
}

fn dated_archives(path: &Path) -> io::Result<Vec<PathBuf>> {
    const TIMESTAMP_PATTERN: &[u8] = b"0000-00-00T00-00-00.000000000Z";
    let prefix = format!("{}-", archive_stem(path)?);
    let mut archives = Vec::new();
    for entry in fs::read_dir(journal_directory(path))? {
        let entry = entry?;
        let name = entry.file_name();
        let is_archive = name
            .to_str()
            .and_then(|name| name.strip_prefix(&prefix)?.strip_suffix(".jsonl"))
            .is_some_and(|stamp| {
                stamp.len() == TIMESTAMP_PATTERN.len()
                    && stamp
                        .bytes()
                        .zip(TIMESTAMP_PATTERN)
                        .all(|(found, pattern)| {
                            if *pattern == b'0' {
                                found.is_ascii_digit()
                            } else {
                                found == *pattern
                            }
                        })
            });
        if is_archive && entry.file_type()?.is_file() {
            archives.push(entry.path());
        }
    }
    archives.sort_unstable();
    Ok(archives)
}

/// The newest summary recorded for `session_id`.
pub fn last_summary_for_session(path: &Path, session_id: &str) -> Option<String> {
    find_summary(path, session_id)
        .or_else(|| {
            dated_archives(path)
                .unwrap_or_default()
                .iter()
                .rev()
                .find_map(|archive| find_summary(archive, session_id))
        })
        .or_else(|| find_summary(&legacy_archive(path), session_id))
}

fn find_summary(path: &Path, session_id: &str) -> Option<String> {
    BufReader::new(File::open(path).ok()?)
        .lines()
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_str::<JournalEntry>(&line).ok())
        .filter(|entry| entry.session_id == session_id)
        .last()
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
        let _ = std::fs::remove_file(path.with_extension("lock"));
    }

    #[test]
    fn journal_retains_ten_files_and_restores_titles_from_dated_archives() {
        let directory =
            std::env::temp_dir().join(format!("herdr-journal-rotate-{}", std::process::id()));
        fs::create_dir(&directory).expect("test directory");
        let path = directory.join("agent-journal.jsonl");
        let legacy = legacy_archive(&path);
        fs::write(
            &legacy,
            format!(
                "{}\n",
                serde_json::to_string(&entry("legacy", "old title")).unwrap()
            ),
        )
        .unwrap();
        let unrelated = directory.join("agent-journal-not-an-archive.jsonl");
        fs::write(&unrelated, "unrelated log").unwrap();

        for index in 0..12 {
            let line = format!(
                "{}\n",
                serde_json::to_string(&entry(&index.to_string(), "title")).unwrap()
            );
            append_line(&path, line.as_bytes(), 1).expect("rotate journal");
            if index == 0 {
                assert!(!legacy.exists());
                assert_eq!(
                    last_summary_for_session(&path, "legacy").as_deref(),
                    Some("old title")
                );
            }
        }
        let archives = dated_archives(&path).expect("list dated archives");
        assert_eq!(archives.len(), 9);
        assert!(path.is_file());
        assert_eq!(last_summary_for_session(&path, "1"), None);
        assert_eq!(
            last_summary_for_session(&path, "2").as_deref(),
            Some("title")
        );
        assert_eq!(
            last_summary_for_session(&path, "11").as_deref(),
            Some("title")
        );
        assert_eq!(fs::read_to_string(&unrelated).unwrap(), "unrelated log");

        for file in archives
            .into_iter()
            .chain([path.with_extension("lock"), path, unrelated])
        {
            fs::remove_file(file).unwrap();
        }
        fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn journal_prompts_are_shortened() {
        let entry = entry("a", "s").with_prompt(Some(&"x".repeat(1000)));
        assert_eq!(entry.prompt.expect("prompt").chars().count(), 401);
    }
}
