use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::api::schema::AgentStatus;
use crate::protocol::{ClientShellAgent, ClientShellSnapshot, PaneSurfaceFrame};

pub(super) const COMPLETION_HIGHLIGHT_MS: u64 = 10_000;
const BLOCKED_VIEW_DISMISS: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, Default)]
pub(super) struct EndpointAgentPresentation {
    boot_id: Option<String>,
    acknowledged: HashMap<String, u64>,
    completed: HashMap<String, u64>,
    completed_at_unix_ms: HashMap<String, u64>,
    working: HashSet<String>,
    /// Blocked pane being viewed, its state sequence, and when viewing began.
    blocked_view: Option<(String, u64, Instant)>,
    /// Blocked state sequences this client has viewed long enough to dismiss.
    dismissed: HashMap<String, u64>,
    /// Mirror of the user-owned stash for this machine; survives server restarts.
    stashed: HashSet<String>,
    pending_completions: Option<(
        Option<u64>,
        crate::protocol::endpoint::EndpointAgentCompletions,
    )>,
}

impl EndpointAgentPresentation {
    pub(super) fn receive_completions(
        &mut self,
        generation: Option<u64>,
        completions: crate::protocol::endpoint::EndpointAgentCompletions,
    ) {
        if self
            .pending_completions
            .as_ref()
            .is_some_and(|(current_generation, current)| {
                *current_generation == generation
                    && current.boot_id == completions.boot_id
                    && current.revision >= completions.revision
            })
        {
            return;
        }
        self.pending_completions = Some((generation, completions));
    }

    #[cfg(test)]
    pub(super) fn project_snapshot(&mut self, snapshot: &mut ClientShellSnapshot) {
        self.project_snapshot_for_generation(snapshot, None);
    }

    pub(super) fn project_snapshot_for_generation(
        &mut self,
        snapshot: &mut ClientShellSnapshot,
        generation: Option<u64>,
    ) {
        if self.boot_id.as_deref() != Some(snapshot.boot_id.as_str()) {
            self.boot_id = Some(snapshot.boot_id.clone());
            self.acknowledged.clear();
            self.completed.clear();
            self.completed_at_unix_ms.clear();
            self.working.clear();
            self.blocked_view = None;
            self.dismissed.clear();
            self.acknowledged.extend(
                snapshot
                    .agents
                    .iter()
                    .map(|agent| (agent.pane_id.clone(), agent.state_change_seq)),
            );
        }
        let pane_ids: HashSet<&str> = snapshot
            .agents
            .iter()
            .map(|agent| agent.pane_id.as_str())
            .collect();
        self.acknowledged
            .retain(|pane_id, _| pane_ids.contains(pane_id.as_str()));
        self.dismissed
            .retain(|pane_id, _| pane_ids.contains(pane_id.as_str()));
        self.completed
            .retain(|pane_id, _| pane_ids.contains(pane_id.as_str()));
        self.working
            .retain(|pane_id| pane_ids.contains(pane_id.as_str()));
        self.completed_at_unix_ms
            .retain(|pane_id, _| pane_ids.contains(pane_id.as_str()));
        let completions = self
            .pending_completions
            .take()
            .filter(|(received_generation, projection)| {
                *received_generation == generation
                    && projection.boot_id == snapshot.boot_id
                    && projection.revision == snapshot.revision
            })
            .map(|(_, projection)| {
                self.completed_at_unix_ms = projection.completed_at_unix_ms.into_iter().collect();
                projection.completions
            });
        for agent in &mut snapshot.agents {
            match agent.agent_status {
                AgentStatus::Working => {
                    self.working.insert(agent.pane_id.clone());
                    self.completed.remove(&agent.pane_id);
                }
                AgentStatus::Blocked => {
                    self.completed.remove(&agent.pane_id);
                }
                AgentStatus::Idle | AgentStatus::Done => {
                    let observed_work = self.working.remove(&agent.pane_id);
                    let completed = completions.as_ref().map_or_else(
                        || {
                            observed_work
                                || self.completed.get(&agent.pane_id)
                                    == Some(&agent.state_change_seq)
                        },
                        |completions| {
                            completions.get(&agent.pane_id) == Some(&agent.state_change_seq)
                        },
                    );
                    if completed {
                        self.completed
                            .insert(agent.pane_id.clone(), agent.state_change_seq);
                    } else {
                        self.completed.remove(&agent.pane_id);
                    }
                }
                _ => {
                    self.working.remove(&agent.pane_id);
                    self.completed.remove(&agent.pane_id);
                }
            }
            if !self.completed.contains_key(&agent.pane_id) {
                self.completed_at_unix_ms.remove(&agent.pane_id);
            }
            agent.agent_status = self.projected_status(agent);
        }
        project_aggregate_status(snapshot);
    }

    pub(super) fn acknowledge_surface(
        &mut self,
        snapshot: &mut ClientShellSnapshot,
        surface: &PaneSurfaceFrame,
        outer_focused: Option<bool>,
    ) -> bool {
        if outer_focused == Some(false)
            || self.boot_id.as_deref() != Some(surface.boot_id.as_str())
            || snapshot.boot_id != surface.boot_id
            || snapshot.revision != surface.projection_revision
        {
            return false;
        }

        let mut changed = false;
        for pane in &surface.panes {
            let Some(agent) = snapshot
                .agents
                .iter()
                .find(|agent| agent.pane_id == pane.pane_id)
            else {
                continue;
            };
            let acknowledged = self.acknowledged.entry(agent.pane_id.clone()).or_default();
            if *acknowledged < agent.state_change_seq {
                *acknowledged = agent.state_change_seq;
                changed = true;
            }
        }
        if changed {
            for agent in &mut snapshot.agents {
                agent.agent_status = self.projected_status(agent);
            }
            project_aggregate_status(snapshot);
        }
        changed
    }

    /// Dismiss a blocked highlight after uninterrupted viewing. Only this
    /// client's presentation changes; the server still reports the real state.
    pub(super) fn dismiss_viewed_blocked(
        &mut self,
        snapshot: &mut ClientShellSnapshot,
        viewed_pane: Option<&str>,
        now: Instant,
    ) -> bool {
        let Some(agent) = snapshot.agents.iter_mut().find(|agent| {
            Some(agent.pane_id.as_str()) == viewed_pane
                && agent.agent_status == AgentStatus::Blocked
        }) else {
            self.blocked_view = None;
            return false;
        };
        let since = match &self.blocked_view {
            Some((pane_id, seq, since))
                if *pane_id == agent.pane_id && *seq == agent.state_change_seq =>
            {
                *since
            }
            _ => {
                self.blocked_view = Some((agent.pane_id.clone(), agent.state_change_seq, now));
                return false;
            }
        };
        if now.saturating_duration_since(since) < BLOCKED_VIEW_DISMISS {
            return false;
        }
        self.blocked_view = None;
        self.dismissed
            .insert(agent.pane_id.clone(), agent.state_change_seq);
        agent.agent_status = AgentStatus::Idle;
        project_aggregate_status(snapshot);
        true
    }

    pub(super) fn completed_at(&self, pane_id: &str) -> Option<u64> {
        self.completed_at_unix_ms.get(pane_id).copied()
    }

    pub(super) fn has_completion_times(&self) -> bool {
        !self.completed_at_unix_ms.is_empty()
    }

    pub(super) fn set_stashed(&mut self, stashed: Option<&HashSet<String>>) {
        self.stashed = stashed.cloned().unwrap_or_default();
    }

    pub(super) fn is_stashed(&self, pane_id: &str) -> bool {
        self.stashed.contains(pane_id)
    }

    /// Whether any completion is still inside its pulse window.
    pub(super) fn completion_flash_active(&self, now_ms: u64, flash_ms: u64) -> bool {
        self.completed_at_unix_ms
            .values()
            .any(|completed| now_ms.saturating_sub(*completed) < flash_ms)
    }

    pub(super) fn completion_highlight_expired(&self, now_ms: u64, elapsed_ms: u64) -> bool {
        let previous_ms = now_ms.saturating_sub(elapsed_ms);
        self.completed_at_unix_ms.values().any(|completed| {
            let deadline = completed.saturating_add(COMPLETION_HIGHLIGHT_MS);
            previous_ms < deadline && deadline <= now_ms
        })
    }

    pub(super) fn seen(&self, agent: &ClientShellAgent) -> bool {
        self.completed.get(&agent.pane_id).is_none_or(|completion| {
            self.acknowledged
                .get(&agent.pane_id)
                .is_some_and(|sequence| sequence >= completion)
        })
    }

    fn projected_status(&self, agent: &ClientShellAgent) -> AgentStatus {
        let dismissed = self.dismissed.get(&agent.pane_id) == Some(&agent.state_change_seq);
        match agent.agent_status {
            AgentStatus::Blocked if dismissed => AgentStatus::Idle,
            // The summarizer saw the turn end on a question: it waits on the
            // user exactly like a blocked prompt until answered or dismissed.
            AgentStatus::Idle | AgentStatus::Done if !dismissed && asks_question(agent) => {
                AgentStatus::Blocked
            }
            AgentStatus::Idle | AgentStatus::Done => {
                if self.seen(agent) {
                    AgentStatus::Idle
                } else {
                    AgentStatus::Done
                }
            }
            status => status,
        }
    }
}

/// Pane token the server's summarizer sets while a finished turn ended on a
/// question to the user (see `app::agent_summary`).
const AWAITING_INPUT_TOKEN: &str = "awaiting_input";

fn asks_question(agent: &ClientShellAgent) -> bool {
    agent
        .tokens
        .iter()
        .any(|(key, value)| key == AWAITING_INPUT_TOKEN && !value.trim().is_empty())
}

fn project_aggregate_status(snapshot: &mut ClientShellSnapshot) {
    for tab in &mut snapshot.tabs {
        if let Some(status) = snapshot
            .agents
            .iter()
            .filter(|agent| agent.tab_id == tab.tab_id)
            .map(|agent| agent.agent_status)
            .max_by_key(|status| super::status_priority(*status))
        {
            tab.agent_status = status;
        }
    }
    for workspace in &mut snapshot.workspaces {
        if let Some(status) = snapshot
            .agents
            .iter()
            .filter(|agent| agent.workspace_id == workspace.workspace_id)
            .map(|agent| agent.agent_status)
            .max_by_key(|status| super::status_priority(*status))
        {
            workspace.agent_status = status;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completion_highlight_repaints_once_when_deadline_passes() {
        let mut presentation = EndpointAgentPresentation::default();
        presentation
            .completed_at_unix_ms
            .insert("pane".into(), 100_000);
        assert!(!presentation.completion_highlight_expired(109_999, 100));
        assert!(presentation.completion_highlight_expired(110_000, 100));
        assert!(presentation.completion_highlight_expired(110_050, 100));
        assert!(!presentation.completion_highlight_expired(110_100, 100));
    }
    use crate::protocol::{
        endpoint::EndpointAgentCompletions, FrameData, PaneSurfacePane, SurfaceRect,
    };

    fn agent(status: AgentStatus, sequence: u64) -> ClientShellAgent {
        ClientShellAgent {
            pane_id: "agent-pane".into(),
            workspace_id: "workspace".into(),
            tab_id: "tab".into(),
            name: None,
            display_agent: None,
            agent: None,
            title: None,
            terminal_title: None,
            terminal_title_stripped: None,
            agent_status: status,
            state_change_seq: sequence,
            state_labels: Vec::new(),
            tokens: Vec::new(),
            focused: true,
        }
    }

    fn snapshot(status: AgentStatus, sequence: u64, revision: u64) -> ClientShellSnapshot {
        let mut snapshot = crate::client::shell::tests::snapshot();
        snapshot.boot_id = "endpoint-boot".into();
        snapshot.revision = revision;
        snapshot.agents = vec![agent(status, sequence)];
        snapshot
    }

    fn surface(revision: u64) -> PaneSurfaceFrame {
        let rect = SurfaceRect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        };
        PaneSurfaceFrame {
            boot_id: "endpoint-boot".into(),
            projection_revision: revision,
            surface_revision: 1,
            frame: FrameData {
                cells: Vec::new(),
                width: 0,
                height: 0,
                cursor: None,
                hyperlinks: Vec::new(),
                graphics: Vec::new(),
            },
            panes: vec![PaneSurfacePane {
                pane_id: "agent-pane".into(),
                content_revision: 1,
                rect,
                inner_rect: rect,
                scrollbar_rect: None,
                scroll: None,
                focused: true,
                mouse_reporting: false,
                sgr_pixel_mouse: false,
                alternate_screen_active: false,
                pixel_width: 0,
                pixel_height: 0,
            }],
            splits: Vec::new(),
            popup: None,
            graphics: Default::default(),
        }
    }

    #[test]
    fn a_turn_ending_on_a_question_stays_blocked_after_it_is_seen() {
        let mut presentation = EndpointAgentPresentation::default();
        presentation.project_snapshot(&mut snapshot(AgentStatus::Working, 1, 1));
        let mut asked = snapshot(AgentStatus::Done, 2, 2);
        asked.agents[0].tokens = vec![(AWAITING_INPUT_TOKEN.into(), "1".into())];
        presentation.project_snapshot(&mut asked);
        assert_eq!(asked.agents[0].agent_status, AgentStatus::Blocked);
        presentation.acknowledge_surface(&mut asked, &surface(2), Some(true));
        assert_eq!(asked.agents[0].agent_status, AgentStatus::Blocked);

        let mut answered = snapshot(AgentStatus::Idle, 2, 3);
        presentation.project_snapshot(&mut answered);
        assert_ne!(answered.agents[0].agent_status, AgentStatus::Blocked);
    }

    #[test]
    fn continuous_viewing_dismisses_only_the_current_blocked_state() {
        let start = Instant::now();
        let at = |secs| start + Duration::from_secs(secs);
        let pane = Some("agent-pane");
        for (status, tokens) in [
            (AgentStatus::Blocked, Vec::new()),
            (
                AgentStatus::Idle,
                vec![(AWAITING_INPUT_TOKEN.into(), "1".into())],
            ),
        ] {
            let asked = |seq, revision| {
                let mut snapshot = snapshot(status, seq, revision);
                snapshot.agents[0].tokens = tokens.clone();
                snapshot
            };
            let mut presentation = EndpointAgentPresentation::default();
            let mut current = asked(2, 1);
            presentation.project_snapshot(&mut current);
            assert!(!presentation.dismiss_viewed_blocked(&mut current, pane, at(0)));
            // Looking away restarts the countdown.
            assert!(!presentation.dismiss_viewed_blocked(&mut current, None, at(9)));
            assert!(!presentation.dismiss_viewed_blocked(&mut current, pane, at(11)));
            assert!(!presentation.dismiss_viewed_blocked(&mut current, pane, at(20)));
            assert!(presentation.dismiss_viewed_blocked(&mut current, pane, at(21)));
            assert_eq!(current.agents[0].agent_status, AgentStatus::Idle);

            let mut refreshed = asked(2, 2);
            presentation.project_snapshot(&mut refreshed);
            assert_eq!(refreshed.agents[0].agent_status, AgentStatus::Idle);

            let mut asked_again = asked(4, 3);
            presentation.project_snapshot(&mut asked_again);
            assert_eq!(asked_again.agents[0].agent_status, AgentStatus::Blocked);
        }
    }

    #[test]
    fn first_snapshot_establishes_an_idle_baseline_without_server_seen_authority() {
        let mut presentation = EndpointAgentPresentation::default();
        let mut snapshot = snapshot(AgentStatus::Done, 4, 1);

        presentation.project_snapshot(&mut snapshot);

        assert_eq!(snapshot.agents[0].agent_status, AgentStatus::Idle);
    }

    fn assert_idle_sequence(states: &[(AgentStatus, u64)]) {
        let mut presentation = EndpointAgentPresentation::default();
        let mut projected = AgentStatus::Unknown;
        for (revision, &(status, seq)) in states.iter().enumerate() {
            let mut snapshot = snapshot(status, seq, revision as u64 + 1);
            presentation.project_snapshot(&mut snapshot);
            projected = snapshot.agents[0].agent_status;
        }
        assert_eq!(projected, AgentStatus::Idle, "{states:?}");
    }

    fn completions(boot: &str, revision: u64, seq: Option<u64>) -> EndpointAgentCompletions {
        EndpointAgentCompletions {
            boot_id: boot.into(),
            completed_at_unix_ms: Default::default(),
            revision,
            completions: seq
                .map(|seq| ("agent-pane".into(), seq))
                .into_iter()
                .collect(),
        }
    }

    #[test]
    fn completion_guard_initial_unknown_to_idle_does_not_project_done() {
        assert_idle_sequence(&[(AgentStatus::Unknown, 0), (AgentStatus::Idle, 1)]);
    }

    #[test]
    fn completion_guard_new_idle_agent_is_not_completed_work() {
        let mut presentation = EndpointAgentPresentation::default();
        let mut baseline = snapshot(AgentStatus::Idle, 0, 1);
        baseline.agents.clear();
        presentation.project_snapshot(&mut baseline);
        let mut ready = snapshot(AgentStatus::Idle, 1, 2);

        presentation.project_snapshot(&mut ready);

        assert_eq!(ready.agents[0].agent_status, AgentStatus::Idle);
    }

    #[test]
    fn completion_guard_session_rebind_does_not_project_done() {
        assert_idle_sequence(&[
            (AgentStatus::Idle, 4),
            (AgentStatus::Unknown, 5),
            (AgentStatus::Idle, 6),
        ]);
    }

    #[test]
    fn completion_guard_startup_blocker_does_not_project_done() {
        assert_idle_sequence(&[
            (AgentStatus::Unknown, 0),
            (AgentStatus::Blocked, 1),
            (AgentStatus::Idle, 2),
        ]);
    }

    #[test]
    fn completion_guard_distinguishes_coalesced_work_from_rebind() {
        for completion in [None, Some(6)] {
            let mut presentation = EndpointAgentPresentation::default();
            let mut baseline = snapshot(AgentStatus::Idle, 4, 1);
            presentation.project_snapshot(&mut baseline);
            presentation.receive_completions(None, completions(&baseline.boot_id, 2, completion));
            let mut settled = snapshot(AgentStatus::Idle, 6, 2);

            presentation.project_snapshot(&mut settled);

            let expected = if completion.is_some() {
                AgentStatus::Done
            } else {
                AgentStatus::Idle
            };
            assert_eq!(settled.agents[0].agent_status, expected);
            presentation.project_snapshot(&mut settled);
            assert_eq!(settled.agents[0].agent_status, expected);
        }
    }

    #[test]
    fn completion_guard_server_suppression_overrides_client_observed_work() {
        let mut presentation = EndpointAgentPresentation::default();
        let mut baseline = snapshot(AgentStatus::Working, 1, 1);
        presentation.project_snapshot(&mut baseline);
        presentation.receive_completions(None, completions(&baseline.boot_id, 2, None));
        let mut settled = snapshot(AgentStatus::Idle, 2, 2);

        presentation.project_snapshot(&mut settled);

        assert_eq!(settled.agents[0].agent_status, AgentStatus::Idle);
    }

    #[test]
    fn completion_guard_companion_is_scoped_to_boot_revision_and_connection() {
        for (boot, revision, generation, seq) in [
            ("old-boot", 2, Some(1), 6),
            ("endpoint-boot", 1, Some(1), 6),
            ("endpoint-boot", 2, Some(0), 6),
            ("endpoint-boot", 2, Some(1), 5),
        ] {
            let mut presentation = EndpointAgentPresentation::default();
            let mut baseline = snapshot(AgentStatus::Idle, 4, 1);
            presentation.project_snapshot_for_generation(&mut baseline, Some(1));
            presentation.receive_completions(generation, completions(boot, revision, Some(seq)));
            let mut settled = snapshot(AgentStatus::Idle, 6, 2);

            presentation.project_snapshot_for_generation(&mut settled, Some(1));

            assert_eq!(settled.agents[0].agent_status, AgentStatus::Idle);
        }
    }

    #[test]
    fn completion_guard_new_boot_baselines_existing_completions() {
        let mut presentation = EndpointAgentPresentation::default();
        let mut old = snapshot(AgentStatus::Working, 1, 1);
        old.boot_id = "old-boot".into();
        presentation.project_snapshot(&mut old);
        presentation.receive_completions(None, completions("endpoint-boot", 1, Some(6)));
        let mut restored = snapshot(AgentStatus::Idle, 6, 1);

        presentation.project_snapshot(&mut restored);

        assert_eq!(restored.agents[0].agent_status, AgentStatus::Idle);
    }

    #[test]
    fn unpresented_working_completion_projects_done() {
        let mut presentation = EndpointAgentPresentation::default();
        let mut initial = snapshot(AgentStatus::Working, 4, 1);
        presentation.project_snapshot(&mut initial);
        let mut completed = snapshot(AgentStatus::Idle, 5, 2);

        presentation.project_snapshot(&mut completed);

        assert_eq!(completed.agents[0].agent_status, AgentStatus::Done);
    }

    #[test]
    fn coherent_presented_surface_acknowledges_completion() {
        let mut presentation = EndpointAgentPresentation::default();
        let mut initial = snapshot(AgentStatus::Working, 4, 1);
        presentation.project_snapshot(&mut initial);
        let mut completed = snapshot(AgentStatus::Idle, 5, 2);
        let mut projection = completions("endpoint-boot", 2, Some(5));
        projection
            .completed_at_unix_ms
            .insert("agent-pane".into(), 123_000);
        presentation.receive_completions(None, projection);
        presentation.project_snapshot(&mut completed);

        assert!(presentation.acknowledge_surface(&mut completed, &surface(2), Some(true)));
        assert_eq!(completed.agents[0].agent_status, AgentStatus::Idle);
        assert_eq!(presentation.completed_at("agent-pane"), Some(123_000));
        let mut working = snapshot(AgentStatus::Working, 6, 3);
        presentation.project_snapshot(&mut working);
        assert_eq!(presentation.completed_at("agent-pane"), None);
    }

    #[test]
    fn clients_acknowledge_the_same_endpoint_completion_independently() {
        let mut viewing_client = EndpointAgentPresentation::default();
        let mut background_client = EndpointAgentPresentation::default();
        let mut initial_for_viewer = snapshot(AgentStatus::Working, 4, 1);
        let mut initial_for_background = initial_for_viewer.clone();
        viewing_client.project_snapshot(&mut initial_for_viewer);
        background_client.project_snapshot(&mut initial_for_background);
        let mut completed_for_viewer = snapshot(AgentStatus::Idle, 5, 2);
        let mut completed_for_background = completed_for_viewer.clone();
        viewing_client.project_snapshot(&mut completed_for_viewer);
        background_client.project_snapshot(&mut completed_for_background);

        assert!(viewing_client.acknowledge_surface(
            &mut completed_for_viewer,
            &surface(2),
            Some(true)
        ));

        assert_eq!(
            completed_for_viewer.agents[0].agent_status,
            AgentStatus::Idle
        );
        assert_eq!(
            completed_for_background.agents[0].agent_status,
            AgentStatus::Done
        );
    }

    #[test]
    fn stale_or_unfocused_surface_does_not_acknowledge_completion() {
        let mut presentation = EndpointAgentPresentation::default();
        let mut initial = snapshot(AgentStatus::Working, 4, 1);
        presentation.project_snapshot(&mut initial);
        let mut completed = snapshot(AgentStatus::Idle, 5, 2);
        presentation.project_snapshot(&mut completed);

        assert!(!presentation.acknowledge_surface(&mut completed, &surface(1), Some(true)));
        assert!(!presentation.acknowledge_surface(&mut completed, &surface(2), Some(false)));
        assert_eq!(completed.agents[0].agent_status, AgentStatus::Done);
    }
}
