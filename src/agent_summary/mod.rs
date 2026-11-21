//! One-line agent summaries written by a language model.
//!
//! After an agent finishes a turn, herdr reads the user's prompt and the
//! agent's reply from the agent's own transcript, asks the configured model
//! (see [`crate::llm`]) for a short title, and records it in a journal.
//! Everything here runs off the server's event loop.

pub mod journal;
pub mod prompt;
pub mod transcript;

use std::hash::{Hash, Hasher};
use std::path::PathBuf;

use crate::llm::LlmClient;
use transcript::TranscriptKind;

/// Work for one agent turn, built on the event loop and run in a task.
#[derive(Debug, Clone)]
pub struct SummaryJob {
    pub kind: TranscriptKind,
    pub agent: String,
    pub session_id: String,
    pub home: PathBuf,
    pub client: Option<LlmClient>,
    pub max_words: u16,
    pub max_chars: u16,
    pub journal: Option<PathBuf>,
    /// Only look the title up in the journal (after a restart or resume).
    pub restore_only: bool,
    /// Fingerprint of the last summarized turn, to skip unchanged turns.
    pub previous_turn: Option<u64>,
    pub pane_id: Option<String>,
    pub workspace: Option<String>,
    pub cwd: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SummaryOutcome {
    Title {
        title: String,
        turn: Option<u64>,
        /// The agent ended the turn waiting on the user.
        awaiting_input: bool,
    },
    /// The transcript holds the same turn as last time, or nothing usable.
    Unchanged,
    Failed(String),
}

pub async fn run(job: SummaryJob) -> SummaryOutcome {
    if job.restore_only {
        let Some(path) = job.journal.clone() else {
            return SummaryOutcome::Unchanged;
        };
        let session_id = job.session_id.clone();
        let restored = tokio::task::spawn_blocking(move || {
            journal::last_summary_for_session(&path, &session_id)
        })
        .await
        .ok()
        .flatten();
        // A restored question may be long answered, so only the title returns.
        return restored.map_or(SummaryOutcome::Unchanged, |title| SummaryOutcome::Title {
            title,
            turn: None,
            awaiting_input: false,
        });
    }

    let (kind, session_id, home) = (job.kind, job.session_id.clone(), job.home.clone());
    let turn = tokio::task::spawn_blocking(move || {
        let path = transcript::locate_transcript(kind, &session_id, &home)?;
        transcript::read_last_turn(kind, &path)
    })
    .await
    .ok()
    .flatten();
    let Some(turn) = turn else {
        return SummaryOutcome::Unchanged;
    };
    let fingerprint = turn_fingerprint(&turn);
    if job.previous_turn == Some(fingerprint) {
        return SummaryOutcome::Unchanged;
    }
    let Some(client) = job.client.as_ref() else {
        return SummaryOutcome::Failed(crate::llm::LlmError::Unavailable.to_string());
    };
    let reply = match client
        .complete(prompt::summary_prompt(&turn, job.max_words))
        .await
    {
        Ok(reply) => reply,
        Err(error) => return SummaryOutcome::Failed(error.to_string()),
    };
    let Some(prompt::CleanSummary {
        title,
        awaiting_input,
    }) = prompt::clean_summary(&reply, job.max_chars)
    else {
        return SummaryOutcome::Failed("the model returned an empty summary".into());
    };

    if let Some(path) = job.journal.clone() {
        let entry = journal::JournalEntry {
            at_unix_ms: unix_now_ms(),
            agent: job.agent.clone(),
            session_id: job.session_id.clone(),
            pane_id: job.pane_id.clone(),
            workspace: job.workspace.clone(),
            cwd: job.cwd.clone(),
            prompt: None,
            summary: title.clone(),
            awaiting_input,
        }
        .with_prompt(turn.prompt.as_deref());
        let _ = tokio::task::spawn_blocking(move || {
            if let Err(error) = journal::append(&path, &entry) {
                tracing::warn!(%error, "failed to append agent journal");
            }
        })
        .await;
    }
    SummaryOutcome::Title {
        title,
        turn: Some(fingerprint),
        awaiting_input,
    }
}

fn turn_fingerprint(turn: &transcript::AgentTurn) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    turn.prompt.hash(&mut hasher);
    turn.reply.hash(&mut hasher);
    hasher.finish()
}

fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_millis()).ok())
        .unwrap_or(0)
}

/// The user's home directory, where agents keep their transcripts.
pub fn home_dir() -> Option<PathBuf> {
    ["HOME", "USERPROFILE"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .find(|path| path.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(home: PathBuf, journal: Option<PathBuf>) -> SummaryJob {
        SummaryJob {
            kind: TranscriptKind::Claude,
            agent: "claude".into(),
            session_id: "sess-1".into(),
            home,
            client: None,
            max_words: 8,
            max_chars: 60,
            journal,
            restore_only: false,
            previous_turn: None,
            pane_id: None,
            workspace: None,
            cwd: None,
        }
    }

    #[tokio::test]
    async fn summaries_restore_from_the_journal_without_a_model() {
        let dir =
            std::env::temp_dir().join(format!("herdr-summary-restore-{}", std::process::id()));
        let journal_path = dir.join("journal.jsonl");
        let _ = std::fs::remove_dir_all(&dir);
        journal::append(
            &journal_path,
            &journal::JournalEntry {
                at_unix_ms: 1,
                agent: "claude".into(),
                session_id: "sess-1".into(),
                pane_id: None,
                workspace: None,
                cwd: None,
                prompt: None,
                summary: "Port the parser".into(),
                awaiting_input: false,
            },
        )
        .expect("journal");
        let mut restore = job(dir.clone(), Some(journal_path));
        restore.restore_only = true;
        assert_eq!(
            run(restore).await,
            SummaryOutcome::Title {
                title: "Port the parser".into(),
                turn: None,
                awaiting_input: false,
            }
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn unchanged_turns_skip_the_model() {
        let home = std::env::temp_dir().join(format!("herdr-summary-turn-{}", std::process::id()));
        let project = home.join(".claude").join("projects").join("p");
        std::fs::create_dir_all(&project).expect("project");
        std::fs::write(
            project.join("sess-1.jsonl"),
            r#"{"type":"user","message":{"content":"add tests"}}"#,
        )
        .expect("transcript");

        // No model configured: a new turn reports the failure ...
        let first = run(job(home.clone(), None)).await;
        assert!(matches!(first, SummaryOutcome::Failed(_)), "{first:?}");
        // ... and the same turn again is skipped before any request.
        let mut again = job(home.clone(), None);
        again.previous_turn = Some(turn_fingerprint(&transcript::AgentTurn {
            prompt: Some("add tests".into()),
            ..transcript::AgentTurn::default()
        }));
        assert_eq!(run(again).await, SummaryOutcome::Unchanged);
        let _ = std::fs::remove_dir_all(&home);
    }
}

/// Live check against a real server and transcript; run by hand with
/// `HERDR_TEST_LLM_URL`, `HERDR_TEST_LLM_MODEL` and `HERDR_TEST_SESSION`.
#[cfg(test)]
mod live_tests {
    use super::*;

    #[tokio::test]
    #[ignore = "needs a model server"]
    async fn live_summary_of_a_real_claude_session() {
        let (Ok(base_url), Ok(model), Ok(session_id)) = (
            std::env::var("HERDR_TEST_LLM_URL"),
            std::env::var("HERDR_TEST_LLM_MODEL"),
            std::env::var("HERDR_TEST_SESSION"),
        ) else {
            return;
        };
        let config = crate::config::LlmConfig {
            base_url,
            model,
            ..crate::config::LlmConfig::default()
        };
        let outcome = run(SummaryJob {
            kind: TranscriptKind::Claude,
            agent: "claude".into(),
            session_id,
            home: home_dir().expect("home"),
            client: LlmClient::from_config(&config),
            max_words: 8,
            max_chars: 60,
            journal: None,
            restore_only: false,
            previous_turn: None,
            pane_id: None,
            workspace: None,
            cwd: None,
        })
        .await;
        println!("live summary: {outcome:?}");
        assert!(
            matches!(outcome, SummaryOutcome::Title { .. }),
            "{outcome:?}"
        );
    }
}
