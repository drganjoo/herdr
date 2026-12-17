use crossterm::event::{KeyEventKind, MouseButton, MouseEventKind};

use super::*;
use crate::api::schema::{Method, PaneDirection, PaneMoveAdjacentParams};
use crate::protocol::ClientShellPane;

#[derive(Debug)]
pub(super) struct MovePaneChoice {
    pane_id: String,
    tab_id: String,
    pub(super) location: String,
    pub(super) title: String,
}

#[derive(Debug)]
pub(super) struct MovePaneOverlay {
    pub(super) source: MovePaneChoice,
    pub(super) targets: Vec<MovePaneChoice>,
    pub(super) selected: usize,
    pub(super) direction: PaneDirection,
}

#[derive(Debug, Default)]
pub(super) struct MovePaneHits {
    pub(super) targets: Vec<(Rect, usize)>,
    pub(super) directions: Vec<(Rect, PaneDirection)>,
    pub(super) submit: Rect,
    pub(super) cancel: Rect,
}

fn choice(
    snapshot: &ClientShellSnapshot,
    tab: &ClientShellTab,
    pane: &ClientShellPane,
    index: usize,
) -> MovePaneChoice {
    let location = snapshot
        .workspaces
        .iter()
        .find(|workspace| workspace.workspace_id == tab.workspace_id)
        .map_or_else(
            || tab.label.clone(),
            |ws| format!("{} · {}", tab.label, ws.label),
        );
    let title = pane.label.clone().or_else(|| {
        let agent = snapshot
            .agents
            .iter()
            .find(|agent| agent.pane_id == pane.pane_id)?;
        agent.title.clone().or_else(|| agent.terminal_title.clone())
    });
    let title = title.unwrap_or_else(
        || match pane.foreground_cwd.as_ref().or(pane.cwd.as_ref()) {
            Some(cwd) => format!("Pane {} - {cwd}", index + 1),
            None => format!("Pane {}", index + 1),
        },
    );
    MovePaneChoice {
        pane_id: pane.pane_id.clone(),
        tab_id: tab.tab_id.clone(),
        location,
        title,
    }
}

impl MovePaneOverlay {
    fn from_snapshot(snapshot: &ClientShellSnapshot) -> Option<Self> {
        let source_id = snapshot.focused_pane_id.as_deref()?;
        let source = snapshot
            .panes
            .iter()
            .find(|pane| pane.pane_id == source_id)?;
        let source_tab_index = snapshot
            .tabs
            .iter()
            .position(|tab| tab.tab_id == source.tab_id)?;
        let source_tab = &snapshot.tabs[source_tab_index];
        let source_index = snapshot
            .panes
            .iter()
            .filter(|pane| pane.tab_id == source.tab_id)
            .position(|pane| pane.pane_id == source_id)?;

        let mut tabs: Vec<_> = snapshot.tabs[source_tab_index + 1..]
            .iter()
            .chain(&snapshot.tabs[..source_tab_index])
            .filter(|tab| !tab.zoomed)
            .collect();
        tabs.sort_by_key(|tab| tab.workspace_id != source_tab.workspace_id);
        let targets = tabs
            .into_iter()
            .flat_map(|tab| {
                snapshot
                    .panes
                    .iter()
                    .filter(move |pane| pane.tab_id == tab.tab_id)
                    .enumerate()
                    .map(move |(index, pane)| choice(snapshot, tab, pane, index))
            })
            .collect();

        Some(Self {
            source: choice(snapshot, source_tab, source, source_index),
            targets,
            selected: 0,
            direction: PaneDirection::Right,
        })
    }
}

impl ClientShellState {
    pub(super) fn open_move_pane(&mut self, outcome: &mut ClientShellInput) {
        let Some(snapshot) = self.snapshot.as_deref() else {
            return;
        };
        if snapshot.tabs.iter().any(|tab| {
            tab.zoomed && Some(tab.tab_id.as_str()) == snapshot.focused_tab_id.as_deref()
        }) {
            self.set_endpoint_error("Unzoom the source tab before moving a pane");
        } else if let Some(picker) = MovePaneOverlay::from_snapshot(snapshot) {
            self.chrome_drag = None;
            self.overlay = Some(ClientShellOverlay::MovePane(picker));
        }
        outcome.repaint = true;
    }

    fn submit_move_pane(&mut self, outcome: &mut ClientShellInput) {
        let Some(ClientShellOverlay::MovePane(picker)) = self.overlay.as_ref() else {
            return;
        };
        let Some(target) = picker.targets.get(picker.selected) else {
            return;
        };
        let method = Method::PaneMoveAdjacent(PaneMoveAdjacentParams {
            pane_id: picker.source.pane_id.clone(),
            tab_id: target.tab_id.clone(),
            target_pane_id: Some(target.pane_id.clone()),
            direction: picker.direction,
            ratio: None,
            focus: true,
        });
        if self.push_endpoint_method_with_kind(method, PendingEndpointKind::MovePane, outcome) {
            self.overlay = None;
        }
        outcome.repaint = true;
    }

    pub(super) fn route_move_pane_key(
        &mut self,
        key: &crate::input::TerminalKey,
        outcome: &mut ClientShellInput,
    ) {
        if key.kind == KeyEventKind::Release || !key.modifiers.is_empty() {
            return;
        }
        if key.kind != KeyEventKind::Press && matches!(key.code, KeyCode::Enter | KeyCode::Esc) {
            return;
        }
        let Some(ClientShellOverlay::MovePane(picker)) = self.overlay.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Esc => self.overlay = None,
            KeyCode::Enter => self.submit_move_pane(outcome),
            KeyCode::Up => picker.selected = picker.selected.saturating_sub(1),
            KeyCode::Down => {
                picker.selected = (picker.selected + 1).min(picker.targets.len().saturating_sub(1))
            }
            KeyCode::Char('k') => picker.direction = PaneDirection::Up,
            KeyCode::Char('j') => picker.direction = PaneDirection::Down,
            KeyCode::Char('h') | KeyCode::Left => picker.direction = PaneDirection::Left,
            KeyCode::Char('l') | KeyCode::Right => picker.direction = PaneDirection::Right,
            _ => return,
        }
        outcome.repaint = true;
    }

    pub(super) fn route_move_pane_mouse(
        &mut self,
        kind: MouseEventKind,
        point: (u16, u16),
        outcome: &mut ClientShellInput,
    ) {
        let Some(ClientShellOverlay::MovePane(picker)) = self.overlay.as_mut() else {
            return;
        };
        let hits = &self.hits.move_pane;
        match kind {
            MouseEventKind::ScrollUp => picker.selected = picker.selected.saturating_sub(1),
            MouseEventKind::ScrollDown => {
                picker.selected = (picker.selected + 1).min(picker.targets.len().saturating_sub(1))
            }
            MouseEventKind::Down(MouseButton::Left) if contains(hits.cancel, point) => {
                self.overlay = None
            }
            MouseEventKind::Down(MouseButton::Left) if contains(hits.submit, point) => {
                self.submit_move_pane(outcome)
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some((_, index)) =
                    hits.targets.iter().find(|(area, _)| contains(*area, point))
                {
                    picker.selected = *index;
                } else if let Some((_, direction)) = hits
                    .directions
                    .iter()
                    .find(|(area, _)| contains(*area, point))
                {
                    picker.direction = *direction;
                }
            }
            _ => return,
        }
        outcome.repaint = true;
    }
}
