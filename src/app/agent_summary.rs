//! Server glue for LLM agent summaries (see [`crate::agent_summary`]).
//!
//! When a Claude Code or Codex agent finishes a turn, a background task reads
//! its transcript, asks the configured model for a title, and the result is
//! applied through the public `pane.report_metadata` path as the agent's
//! title and a `summary` token. No wire protocol changes are involved.

use std::collections::{HashMap, HashSet};

use crate::agent_summary::{transcript::TranscriptKind, SummaryJob, SummaryOutcome};
use crate::detect::AgentState;
use crate::events::AppEvent;
use crate::llm::LlmClient;
use crate::terminal::TerminalId;

use super::App;

/// Metadata source for summaries; any agent's own reports keep priority.
pub(crate) const SUMMARY_SOURCE: &str = "herdr:summary";
/// The pane token that carries the summary, for `$summary` sidebar layouts.
pub(crate) const SUMMARY_TOKEN: &str = "summary";
/// Set while the agent's last turn ended asking the user something; cleared
/// when it starts working again. Clients treat it like a blocked agent.
pub(crate) const AWAITING_INPUT_TOKEN: &str = "awaiting_input";

#[derive(Debug, Default)]
pub(crate) struct AgentSummaries {
    settings: Option<SummarySettings>,
    terminals: HashMap<TerminalId, TerminalSummary>,
    /// Failure messages already logged, so a down server logs once.
    reported_failures: HashSet<String>,
}

#[derive(Debug, Clone)]
struct SummarySettings {
    client: Option<LlmClient>,
    max_words: u16,
    max_chars: u16,
    journal: bool,
}

#[derive(Debug, Default)]
struct TerminalSummary {
    session_id: String,
    in_flight: bool,
    /// Another turn ended while a request was running.
    rerun: bool,
    last_turn: Option<u64>,
    /// The awaiting-input token is currently set on the pane.
    awaiting_input: bool,
}

impl App {
    pub(crate) fn configure_agent_summaries(&mut self, config: &crate::config::LlmConfig) {
        let summaries = &config.summaries;
        let client = LlmClient::from_config(config);
        // Restoring titles from the journal works without a model.
        self.agent_summaries.settings = (summaries.enabled
            && (client.is_some() || summaries.journal))
            .then(|| SummarySettings {
                client,
                max_words: summaries.max_words,
                max_chars: summaries.max_chars,
                journal: summaries.journal,
            });
        self.agent_summaries.reported_failures.clear();
    }

    /// Start a summary when an agent's turn ends, or restore the last one
    /// when a new session appears on a terminal.
    pub(crate) fn note_agent_turn_for_summary(
        &mut self,
        update: &crate::app::actions::PaneStateUpdate,
    ) {
        if self.agent_summaries.settings.is_none() {
            return;
        }
        let turn_ended =
            update.previous_state == AgentState::Working && update.state != AgentState::Working;
        let Some(terminal_id) = self
            .state
            .workspaces
            .get(update.ws_idx)
            .and_then(|workspace| workspace.pane_state(update.pane_id))
            .map(|pane| pane.attached_terminal_id.clone())
        else {
            return;
        };
        let Some(info) = self.pane_metadata(update.ws_idx, update.pane_id) else {
            return;
        };
        let Some(session) = info
            .agent_session
            .filter(|session| session.kind == crate::agent_resume::AgentSessionRefKind::Id)
        else {
            return;
        };
        if TranscriptKind::for_agent(&session.agent).is_none() {
            return;
        }

        let entry = self
            .agent_summaries
            .terminals
            .entry(terminal_id.clone())
            .or_default();
        let new_session = entry.session_id != session.value;
        // Any new work, or a different session, answers the last question.
        let clear_awaiting =
            entry.awaiting_input && (new_session || update.state == AgentState::Working);
        entry.awaiting_input &= !clear_awaiting;
        if new_session {
            *entry = TerminalSummary {
                session_id: session.value.clone(),
                ..TerminalSummary::default()
            };
        }
        let rerun_pending = turn_ended && entry.in_flight;
        if rerun_pending {
            entry.rerun = true;
        }
        if clear_awaiting {
            self.report_awaiting_input(&terminal_id, &session.agent, false);
        }
        if rerun_pending {
            return;
        }
        if turn_ended {
            self.spawn_agent_summary(terminal_id, update.ws_idx, update.pane_id, false);
        } else if new_session {
            self.spawn_agent_summary(terminal_id, update.ws_idx, update.pane_id, true);
        }
    }

    fn spawn_agent_summary(
        &mut self,
        terminal_id: TerminalId,
        ws_idx: usize,
        pane_id: crate::layout::PaneId,
        restore_only: bool,
    ) {
        let Some(settings) = self.agent_summaries.settings.clone() else {
            return;
        };
        if restore_only && !settings.journal {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let Some(info) = self.pane_metadata(ws_idx, pane_id) else {
            return;
        };
        let Some(session) = info.agent_session else {
            return;
        };
        let Some(kind) = TranscriptKind::for_agent(&session.agent) else {
            return;
        };
        let Some(home) = crate::agent_summary::home_dir() else {
            return;
        };
        let Some(entry) = self.agent_summaries.terminals.get_mut(&terminal_id) else {
            return;
        };
        entry.in_flight = true;
        let job = SummaryJob {
            kind,
            agent: session.agent.clone(),
            session_id: session.value.clone(),
            home,
            client: settings.client,
            max_words: settings.max_words,
            max_chars: settings.max_chars,
            journal: settings
                .journal
                .then(|| crate::session::data_dir().join("agent-journal.jsonl")),
            restore_only,
            previous_turn: entry.last_turn,
            pane_id: Some(info.pane_id),
            workspace: self
                .state
                .workspaces
                .get(ws_idx)
                .and_then(|workspace| workspace.custom_name.clone()),
            cwd: info.foreground_cwd.or(info.cwd),
        };
        let event_tx = self.event_tx.clone();
        let session_id = session.value;
        let agent = session.agent;
        runtime.spawn(async move {
            let outcome = crate::agent_summary::run(job).await;
            let _ = event_tx
                .send(AppEvent::AgentSummaryFinished {
                    terminal_id,
                    session_id,
                    agent,
                    outcome,
                })
                .await;
        });
    }

    /// Apply a finished summary. Returns true when the agent's title changed.
    pub(crate) fn handle_agent_summary_finished(
        &mut self,
        terminal_id: TerminalId,
        session_id: String,
        agent: String,
        outcome: SummaryOutcome,
    ) -> bool {
        let Some(entry) = self.agent_summaries.terminals.get_mut(&terminal_id) else {
            return false;
        };
        if entry.session_id != session_id {
            return false;
        }
        entry.in_flight = false;
        let rerun = std::mem::take(&mut entry.rerun);
        let applied = match outcome {
            SummaryOutcome::Title {
                title,
                turn,
                awaiting_input,
            } => {
                if turn.is_some() {
                    entry.last_turn = turn;
                }
                // Restored titles carry no verdict; leave the flag alone.
                let awaiting_input = turn.is_some().then_some(awaiting_input);
                if let Some(awaiting_input) = awaiting_input {
                    entry.awaiting_input = awaiting_input;
                }
                self.apply_agent_summary(&terminal_id, &agent, title, awaiting_input)
            }
            SummaryOutcome::Unchanged => false,
            SummaryOutcome::Failed(message) => {
                if self
                    .agent_summaries
                    .reported_failures
                    .insert(message.clone())
                {
                    tracing::warn!(%message, "agent summary failed");
                }
                false
            }
        };
        if rerun {
            if let Some((ws_idx, pane_id)) = self.pane_for_terminal(&terminal_id) {
                self.spawn_agent_summary(terminal_id, ws_idx, pane_id, false);
            }
        }
        applied
    }

    fn apply_agent_summary(
        &mut self,
        terminal_id: &TerminalId,
        agent: &str,
        title: String,
        awaiting_input: Option<bool>,
    ) -> bool {
        let mut tokens = HashMap::from([(SUMMARY_TOKEN.to_owned(), Some(title.clone()))]);
        if let Some(awaiting_input) = awaiting_input {
            tokens.insert(
                AWAITING_INPUT_TOKEN.to_owned(),
                awaiting_input.then(|| "1".to_owned()),
            );
        }
        self.report_summary_metadata(terminal_id, agent, Some(title), tokens)
    }

    fn report_awaiting_input(&mut self, terminal_id: &TerminalId, agent: &str, awaiting: bool) {
        let tokens = HashMap::from([(
            AWAITING_INPUT_TOKEN.to_owned(),
            awaiting.then(|| "1".to_owned()),
        )]);
        self.report_summary_metadata(terminal_id, agent, None, tokens);
    }

    fn report_summary_metadata(
        &mut self,
        terminal_id: &TerminalId,
        agent: &str,
        title: Option<String>,
        tokens: HashMap<String, Option<String>>,
    ) -> bool {
        let Some((ws_idx, pane_id)) = self.pane_for_terminal(terminal_id) else {
            return false;
        };
        let Some(public_pane_id) = self.public_pane_id(ws_idx, pane_id) else {
            return false;
        };
        let request = crate::api::schema::Request {
            id: "herdr-summary".into(),
            method: crate::api::schema::Method::PaneReportMetadata(
                crate::api::schema::PaneReportMetadataParams {
                    pane_id: public_pane_id,
                    source: SUMMARY_SOURCE.into(),
                    agent: Some(agent.to_owned()),
                    applies_to_source: None,
                    title,
                    display_agent: None,
                    state_labels: HashMap::new(),
                    tokens,
                    clear_title: false,
                    clear_display_agent: false,
                    clear_state_labels: false,
                    seq: None,
                    ttl_ms: None,
                },
            ),
        };
        let response = self.handle_api_request_after_internal_events_drained(request);
        let applied = !response.contains("\"error\"");
        if !applied {
            tracing::debug!(%response, "agent summary was not applied");
        }
        applied
    }

    fn pane_for_terminal(
        &self,
        terminal_id: &TerminalId,
    ) -> Option<(usize, crate::layout::PaneId)> {
        self.state
            .workspaces
            .iter()
            .enumerate()
            .find_map(|(ws_idx, workspace)| {
                workspace.tabs.iter().find_map(|tab| {
                    tab.panes
                        .iter()
                        .find(|(_, pane)| pane.attached_terminal_id == *terminal_id)
                        .map(|(pane_id, _)| (ws_idx, *pane_id))
                })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::Agent;

    fn summarized_app() -> (App, TerminalId, crate::layout::PaneId) {
        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut config = crate::config::Config::default();
        config.llm.summaries.journal = true;
        let mut app = App::new(
            &config,
            crate::app::AppPolicy::TEST,
            None,
            api_rx,
            crate::api::EventHub::default(),
        );
        app.state.workspaces = vec![crate::workspace::Workspace::test_new("summary")];
        app.state.ensure_test_terminals();
        let pane_id = app.state.workspaces[0].tabs[0].root_pane;
        let terminal_id = app.state.workspaces[0]
            .pane_state(pane_id)
            .expect("pane")
            .attached_terminal_id
            .clone();
        app.state
            .terminals
            .get_mut(&terminal_id)
            .expect("terminal")
            .set_detected_state(Some(Agent::Claude), AgentState::Idle);
        (app, terminal_id, pane_id)
    }

    #[test]
    fn journal_only_summaries_are_configured_without_a_model() {
        let (app, _, _) = summarized_app();
        let settings = app.agent_summaries.settings.as_ref().expect("settings");
        assert!(settings.client.is_none());
        assert!(settings.journal);
    }

    #[test]
    fn finished_summary_becomes_the_agent_title_and_summary_token() {
        let (mut app, terminal_id, pane_id) = summarized_app();
        app.agent_summaries.terminals.insert(
            terminal_id.clone(),
            TerminalSummary {
                session_id: "sess-1".into(),
                in_flight: true,
                ..TerminalSummary::default()
            },
        );

        assert!(app.handle_agent_summary_finished(
            terminal_id.clone(),
            "sess-1".into(),
            "claude".into(),
            SummaryOutcome::Title {
                title: "Port the parser".into(),
                turn: Some(7),
                awaiting_input: true,
            },
        ));
        let info = app.pane_metadata(0, pane_id).expect("pane info");
        assert_eq!(info.title.as_deref(), Some("Port the parser"));
        assert_eq!(
            info.tokens.get(SUMMARY_TOKEN).map(String::as_str),
            Some("Port the parser")
        );
        assert_eq!(
            info.tokens.get(AWAITING_INPUT_TOKEN).map(String::as_str),
            Some("1")
        );
        let entry = &app.agent_summaries.terminals[&terminal_id];
        assert!(!entry.in_flight);
        assert_eq!(entry.last_turn, Some(7));
        assert!(entry.awaiting_input);
    }

    #[test]
    fn summaries_for_a_replaced_session_are_dropped() {
        let (mut app, terminal_id, pane_id) = summarized_app();
        app.agent_summaries.terminals.insert(
            terminal_id.clone(),
            TerminalSummary {
                session_id: "new-session".into(),
                ..TerminalSummary::default()
            },
        );
        assert!(!app.handle_agent_summary_finished(
            terminal_id,
            "old-session".into(),
            "claude".into(),
            SummaryOutcome::Title {
                title: "Stale".into(),
                turn: None,
                awaiting_input: false,
            },
        ));
        assert_eq!(app.pane_metadata(0, pane_id).expect("pane").title, None);
    }
}
