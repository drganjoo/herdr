//! Read the latest turn from an agent's own transcript file.
//!
//! Claude Code and Codex write every prompt and reply to a JSONL transcript
//! named after the session id herdr already receives from their hooks, so the
//! summarizer needs no extra hook plumbing.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Only the end of a transcript is read; one turn always fits.
const TRANSCRIPT_TAIL_BYTES: u64 = 768 * 1024;
const MAX_PROMPT_CHARS: usize = 1500;
const MAX_REPLY_CHARS: usize = 1500;
const MAX_EARLIER_PROMPT_CHARS: usize = 300;
/// Earlier prompts give a short follow-up ("yes go ahead") its subject.
const EARLIER_PROMPTS: usize = 2;

/// The user's latest prompt and the agent's latest reply to it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentTurn {
    pub prompt: Option<String>,
    pub reply: Option<String>,
    /// Up to two prompts before `prompt`, oldest first.
    pub earlier_prompts: Vec<String>,
    /// The agent's own session title, when it writes one (Claude Code).
    pub session_title: Option<String>,
}

impl AgentTurn {
    pub fn is_empty(&self) -> bool {
        self.prompt.is_none() && self.reply.is_none()
    }
}

/// Transcript formats herdr understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptKind {
    Claude,
    Codex,
}

impl TranscriptKind {
    pub fn for_agent(agent: &str) -> Option<Self> {
        match agent {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            _ => None,
        }
    }
}

/// Find the transcript for `session_id` under the user's home directory.
pub fn locate_transcript(kind: TranscriptKind, session_id: &str, home: &Path) -> Option<PathBuf> {
    if session_id.is_empty()
        || !session_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
    {
        return None;
    }
    match kind {
        TranscriptKind::Claude => {
            let file_name = format!("{session_id}.jsonl");
            std::fs::read_dir(home.join(".claude").join("projects"))
                .ok()?
                .filter_map(Result::ok)
                .map(|project| project.path().join(&file_name))
                .find(|path| path.is_file())
        }
        TranscriptKind::Codex => {
            let suffix = format!("-{session_id}.jsonl");
            find_codex_rollout(&home.join(".codex").join("sessions"), &suffix, 0)
        }
    }
}

/// Codex stores rollouts as `sessions/YYYY/MM/DD/rollout-...-<id>.jsonl`.
/// Walk newest directories first so a live session is found quickly.
fn find_codex_rollout(dir: &Path, suffix: &str, depth: usize) -> Option<PathBuf> {
    let mut entries = std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect::<Vec<_>>();
    entries.sort();
    entries.reverse();
    for path in entries {
        if depth < 3 && path.is_dir() {
            if let Some(found) = find_codex_rollout(&path, suffix, depth + 1) {
                return Some(found);
            }
        } else if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(suffix))
        {
            return Some(path);
        }
    }
    None
}

/// Read the latest turn from the end of a transcript file.
pub fn read_last_turn(kind: TranscriptKind, path: &Path) -> Option<AgentTurn> {
    let mut file = std::fs::File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    let start = length.saturating_sub(TRANSCRIPT_TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    // A tail read can start mid-line; drop the partial first line.
    let text = if start > 0 {
        text.split_once('\n').map_or("", |(_, rest)| rest)
    } else {
        &text
    };
    let turn = last_turn(kind, text);
    (!turn.is_empty()).then_some(turn)
}

/// Extract the latest prompt and the last reply that followed it.
pub fn last_turn(kind: TranscriptKind, jsonl: &str) -> AgentTurn {
    let mut turn = AgentTurn::default();
    for line in jsonl.lines() {
        let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let message = match kind {
            TranscriptKind::Claude => claude_message(&entry),
            TranscriptKind::Codex => codex_message(&entry),
        };
        match message {
            Some(Message::Prompt(text)) => {
                if let Some(previous) = turn.prompt.take() {
                    turn.earlier_prompts
                        .push(clip(&previous, MAX_EARLIER_PROMPT_CHARS));
                    if turn.earlier_prompts.len() > EARLIER_PROMPTS {
                        turn.earlier_prompts.remove(0);
                    }
                }
                turn.prompt = Some(clip(&text, MAX_PROMPT_CHARS));
                turn.reply = None;
            }
            Some(Message::Reply(text)) => turn.reply = Some(clip(&text, MAX_REPLY_CHARS)),
            Some(Message::SessionTitle(text)) => turn.session_title = Some(text),
            None => {}
        }
    }
    turn
}

enum Message {
    Prompt(String),
    Reply(String),
    SessionTitle(String),
}

fn claude_message(entry: &serde_json::Value) -> Option<Message> {
    let kind = entry.get("type")?.as_str()?;
    if kind == "ai-title" {
        let title = entry.get("aiTitle")?.as_str()?;
        return non_empty(&clip(title, 120)).map(Message::SessionTitle);
    }
    if entry.get("isMeta").and_then(|value| value.as_bool()) == Some(true)
        || entry.get("isSidechain").and_then(|value| value.as_bool()) == Some(true)
    {
        return None;
    }
    let content = entry.get("message")?.get("content")?;
    match kind {
        "user" => {
            let text = match content {
                serde_json::Value::String(text) => text.clone(),
                serde_json::Value::Array(blocks) => {
                    // Tool results are also "user" entries; they are not prompts.
                    if blocks.iter().any(|block| {
                        block.get("type").and_then(|t| t.as_str()) == Some("tool_result")
                    }) {
                        return None;
                    }
                    text_blocks(blocks, "text")
                }
                _ => return None,
            };
            user_text(&text).map(Message::Prompt)
        }
        "assistant" => {
            let text = text_blocks(content.as_array()?, "text");
            non_empty(&text).map(Message::Reply)
        }
        _ => None,
    }
}

fn codex_message(entry: &serde_json::Value) -> Option<Message> {
    if entry.get("type")?.as_str()? != "response_item" {
        return None;
    }
    let payload = entry.get("payload")?;
    if payload.get("type")?.as_str()? != "message" {
        return None;
    }
    let blocks = payload.get("content")?.as_array()?;
    match payload.get("role")?.as_str()? {
        "user" => user_text(&text_blocks(blocks, "input_text")).map(Message::Prompt),
        "assistant" => non_empty(&text_blocks(blocks, "output_text")).map(Message::Reply),
        _ => None,
    }
}

fn text_blocks(blocks: &[serde_json::Value], block_type: &str) -> String {
    blocks
        .iter()
        .filter(|block| block.get("type").and_then(|t| t.as_str()) == Some(block_type))
        .filter_map(|block| block.get("text").and_then(|text| text.as_str()))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Prompts the user typed. Harness-injected context (environment blocks,
/// slash-command wrappers, reminders) starts with a tag and is skipped.
fn user_text(text: &str) -> Option<String> {
    let text = text.trim();
    if text.starts_with('<') {
        return None;
    }
    non_empty(text)
}

fn non_empty(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn clip(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((index, _)) => format!("{}…", &text[..index]),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_turn_skips_tool_results_meta_and_injected_context() {
        let jsonl = [
            r#"{"type":"user","message":{"role":"user","content":"first task"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"old reply"}]}}"#,
            r#"{"type":"user","message":{"role":"user","content":"fix the sidebar width"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read"}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"file"}]}}"#,
            r#"{"type":"user","isMeta":true,"message":{"content":"caveat"}}"#,
            r#"{"type":"user","message":{"content":"<command-name>/clear</command-name>"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Widened it to 40."}]}}"#,
            "not json",
        ]
        .join("\n");
        assert_eq!(
            last_turn(TranscriptKind::Claude, &jsonl),
            AgentTurn {
                prompt: Some("fix the sidebar width".into()),
                reply: Some("Widened it to 40.".into()),
                earlier_prompts: vec!["first task".into()],
                session_title: None,
            }
        );
    }

    #[test]
    fn a_new_prompt_clears_the_previous_reply() {
        let jsonl = [
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"done"}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"text","text":"now add tests"}]}}"#,
        ]
        .join("\n");
        let turn = last_turn(TranscriptKind::Claude, &jsonl);
        assert_eq!(turn.prompt.as_deref(), Some("now add tests"));
        assert_eq!(turn.reply, None);
    }

    #[test]
    fn codex_turn_reads_response_items_and_skips_environment_context() {
        let jsonl = [
            r#"{"type":"session_meta","payload":{"id":"x"}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"rules"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>cwd</environment_context>"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"port the parser"}]}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Ported."}]}}"#,
        ]
        .join("\n");
        assert_eq!(
            last_turn(TranscriptKind::Codex, &jsonl),
            AgentTurn {
                prompt: Some("port the parser".into()),
                reply: Some("Ported.".into()),
                ..AgentTurn::default()
            }
        );
    }

    #[test]
    fn claude_turn_keeps_two_earlier_prompts_and_the_session_title() {
        let jsonl = [
            r#"{"type":"user","message":{"content":"one"}}"#,
            r#"{"type":"user","message":{"content":"two"}}"#,
            r#"{"type":"ai-title","aiTitle":"Sidebar redesign"}"#,
            r#"{"type":"user","message":{"content":"three"}}"#,
            r#"{"type":"user","message":{"content":"yes go ahead"}}"#,
        ]
        .join(
            "
",
        );
        let turn = last_turn(TranscriptKind::Claude, &jsonl);
        assert_eq!(turn.prompt.as_deref(), Some("yes go ahead"));
        assert_eq!(turn.earlier_prompts, ["two", "three"]);
        assert_eq!(turn.session_title.as_deref(), Some("Sidebar redesign"));
    }

    #[test]
    fn long_text_is_clipped_on_a_char_boundary() {
        let clipped = clip(&"é".repeat(2000), 10);
        assert_eq!(clipped.chars().count(), 11);
        assert!(clipped.ends_with('…'));
    }

    #[test]
    fn transcripts_are_found_by_session_id() {
        let home =
            std::env::temp_dir().join(format!("herdr-transcript-test-{}", std::process::id()));
        let claude = home.join(".claude").join("projects").join("D--work");
        let codex = home
            .join(".codex")
            .join("sessions")
            .join("2026")
            .join("11")
            .join("19");
        std::fs::create_dir_all(&claude).expect("claude dir");
        std::fs::create_dir_all(&codex).expect("codex dir");
        std::fs::write(claude.join("abc-123.jsonl"), "").expect("claude file");
        std::fs::write(codex.join("rollout-2026-11-19T10-00-00-def-456.jsonl"), "")
            .expect("codex file");

        assert_eq!(
            locate_transcript(TranscriptKind::Claude, "abc-123", &home),
            Some(claude.join("abc-123.jsonl"))
        );
        assert_eq!(
            locate_transcript(TranscriptKind::Codex, "def-456", &home),
            Some(codex.join("rollout-2026-11-19T10-00-00-def-456.jsonl"))
        );
        assert_eq!(
            locate_transcript(TranscriptKind::Claude, "../x", &home),
            None
        );
        let _ = std::fs::remove_dir_all(&home);
    }
}
