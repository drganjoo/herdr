use std::{
    fs::{self, OpenOptions},
    io,
    path::{Path, PathBuf},
};

use crossterm::event::{KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct TodoPane {
    // Pane IDs can be reused if a server starts with a fresh session.
    boot_id: String,
    pane_id: String,
}

impl TodoPane {
    fn focused(snapshot: &ClientShellSnapshot) -> Option<Self> {
        Some(Self {
            boot_id: snapshot.boot_id.clone(),
            pane_id: snapshot.focused_pane_id.clone()?,
        })
    }

    pub(super) fn available_in(&self, snapshot: &ClientShellSnapshot) -> bool {
        self.boot_id == snapshot.boot_id
            && snapshot
                .panes
                .iter()
                .any(|pane| pane.pane_id == self.pane_id)
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct TodoItem {
    id: u64,
    pub(super) text: String,
    pub(super) pane: Option<TodoPane>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct TodoList {
    next_id: u64,
    items: Vec<TodoItem>,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum TodoAction {
    Add,
    Save,
    Delete,
    Link,
    Go,
    Close,
    Select(usize),
}

#[derive(Debug, Default)]
pub(super) struct TodoHits {
    pub(super) area: Rect,
    pub(super) actions: Vec<(Rect, TodoAction)>,
}

#[derive(Debug)]
pub(super) struct ClientTodoOverlay {
    endpoint: ClientEndpointId,
    path: PathBuf,
    pub(super) folder: String,
    pub(super) focused_pane: Option<TodoPane>,
    pub(super) items: Vec<TodoItem>,
    pub(super) selected: usize,
    pub(super) draft: Option<TextEditor>,
    pub(super) error: Option<String>,
}

impl ClientTodoOverlay {
    pub(super) fn insert_text(&mut self, text: &str) -> bool {
        self.draft.as_mut().is_some_and(|draft| draft.insert(text))
    }

    pub(super) fn action_label(&self, action: TodoAction) -> &'static str {
        match action {
            TodoAction::Add => "a Add",
            TodoAction::Save => "↵ Save",
            TodoAction::Delete => "Del Delete",
            TodoAction::Link if self.linked_to_focused_pane() => "l Unlink",
            TodoAction::Link => "l Link pane",
            TodoAction::Go => "↵ Go to pane",
            TodoAction::Close if self.draft.is_some() => "Esc Cancel",
            TodoAction::Close => "Esc Close",
            TodoAction::Select(_) => "",
        }
    }

    fn linked_to_focused_pane(&self) -> bool {
        self.focused_pane.as_ref().is_some_and(|focused| {
            self.items
                .get(self.selected)
                .and_then(|item| item.pane.as_ref())
                == Some(focused)
        })
    }

    fn move_selection(&mut self, delta: isize) {
        self.selected = self
            .selected
            .saturating_add_signed(delta)
            .min(self.items.len().saturating_sub(1));
    }

    fn mutate(&mut self, operation: impl FnOnce(&mut TodoList) -> io::Result<Option<u64>>) -> bool {
        match update_list(&self.path, operation) {
            Ok((list, selected_id)) => {
                self.items = list.items;
                self.selected = selected_id
                    .and_then(|id| self.items.iter().position(|item| item.id == id))
                    .unwrap_or_else(|| self.selected.min(self.items.len().saturating_sub(1)));
                self.error = None;
                true
            }
            Err(error) => {
                self.error = Some(error.to_string());
                false
            }
        }
    }
}

fn load_list(path: &Path) -> io::Result<TodoList> {
    match fs::read(path) {
        Ok(data) => Ok(serde_json::from_slice(&data)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(TodoList::default()),
        Err(error) => Err(error),
    }
}

fn update_list(
    path: &Path,
    operation: impl FnOnce(&mut TodoList) -> io::Result<Option<u64>>,
) -> io::Result<(TodoList, Option<u64>)> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))?;
    lock.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => io::Error::other("List is busy. Try again."),
        std::fs::TryLockError::Error(error) => error,
    })?;
    let mut list = load_list(path)?;
    let selected_id = operation(&mut list)?;
    preferences::store_json(path, &list).map_err(io::Error::other)?;
    Ok((list, selected_id))
}

fn todo_path(preferences: Option<&Path>, endpoint: &ClientEndpointId, folder: &str) -> PathBuf {
    let endpoint = endpoint.storage_key();
    let mut digest = Sha256::new();
    digest.update((endpoint.len() as u64).to_le_bytes());
    digest.update(endpoint);
    digest.update(folder);
    let directory = preferences
        .map(|path| path.with_extension("todos"))
        .unwrap_or_else(|| crate::config::state_dir().join("todos"));
    directory.join(format!("{:x}.json", digest.finalize()))
}

impl ClientShellState {
    pub(super) fn open_todo_overlay(&mut self) {
        let Some(snapshot) = self.snapshot.as_deref() else {
            return;
        };
        let focused_pane = snapshot
            .panes
            .iter()
            .find(|pane| Some(pane.pane_id.as_str()) == snapshot.focused_pane_id.as_deref());
        let folder = focused_pane
            .and_then(|pane| pane.foreground_cwd.as_deref().or(pane.cwd.as_deref()))
            .or_else(|| {
                snapshot
                    .workspaces
                    .iter()
                    .find(|ws| {
                        Some(ws.workspace_id.as_str()) == snapshot.focused_workspace_id.as_deref()
                    })
                    .map(|ws| ws.new_workspace_cwd.as_str())
            });
        let Some(folder) = folder.filter(|folder| !folder.is_empty()) else {
            self.receive_endpoint_unavailable("Open a pane to choose a to-do list folder".into());
            return;
        };
        let path = todo_path(
            self.config.preferences_path.as_deref(),
            &self.active_endpoint_id,
            folder,
        );
        let (items, error) = match load_list(&path) {
            Ok(list) => (list.items, None),
            Err(error) => (Vec::new(), Some(format!("Could not read list: {error}"))),
        };
        self.overlay = Some(ClientShellOverlay::Todo(ClientTodoOverlay {
            endpoint: self.active_endpoint_id.clone(),
            path,
            folder: folder.to_owned(),
            focused_pane: TodoPane::focused(snapshot),
            items,
            selected: 0,
            draft: None,
            error,
        }));
    }

    fn apply_todo_action(&mut self, action: TodoAction, outcome: &mut ClientShellInput) {
        let Some(ClientShellOverlay::Todo(todo)) = self.overlay.as_mut() else {
            return;
        };
        outcome.repaint = true;
        if todo.draft.is_some() {
            match action {
                TodoAction::Save => {
                    let Some(text) = todo.draft.as_ref().map(|draft| draft.trim().to_owned())
                    else {
                        return;
                    };
                    if !text.is_empty()
                        && todo.mutate(|list| {
                            let id = list.next_id;
                            list.next_id = id
                                .checked_add(1)
                                .ok_or_else(|| io::Error::other("List has no free item IDs"))?;
                            list.items.push(TodoItem {
                                id,
                                text,
                                pane: None,
                            });
                            Ok(Some(id))
                        })
                    {
                        todo.draft = None;
                    }
                }
                TodoAction::Close => todo.draft = None,
                _ => {}
            }
            return;
        }
        let selected = todo.items.get(todo.selected);
        match action {
            TodoAction::Add => todo.draft = Some(TextEditor::default()),
            TodoAction::Select(index) if index < todo.items.len() => todo.selected = index,
            TodoAction::Delete => {
                if let Some(id) = selected.map(|item| item.id) {
                    todo.mutate(|list| {
                        list.items.retain(|item| item.id != id);
                        Ok(None)
                    });
                }
            }
            TodoAction::Link => {
                let Some(id) = selected.map(|item| item.id) else {
                    return;
                };
                let Some(pane) = todo.focused_pane.clone().filter(|pane| {
                    self.active_endpoint_id == todo.endpoint
                        && self
                            .snapshot
                            .as_deref()
                            .is_some_and(|snapshot| pane.available_in(snapshot))
                }) else {
                    todo.error = Some("The focused pane is unavailable".into());
                    return;
                };
                let link = !todo.linked_to_focused_pane();
                todo.mutate(|list| {
                    if let Some(item) = list.items.iter_mut().find(|item| item.id == id) {
                        if link || item.pane.as_ref() == Some(&pane) {
                            item.pane = link.then_some(pane);
                        }
                    }
                    Ok(Some(id))
                });
            }
            TodoAction::Go => {
                let Some(pane) = selected.and_then(|item| item.pane.as_ref()) else {
                    return;
                };
                let endpoint = todo.endpoint.clone();
                if self.active_endpoint_id != endpoint
                    || !self
                        .snapshot
                        .as_deref()
                        .is_some_and(|snapshot| pane.available_in(snapshot))
                {
                    todo.error = Some("Linked pane is unavailable".into());
                    return;
                }
                let target = ClientEndpointFocusTarget::Pane(pane.pane_id.clone());
                if self.focus_or_activate(endpoint, target, outcome) {
                    self.overlay = None;
                    self.mode = ClientShellMode::Terminal;
                    self.navigate_workspace_id = None;
                }
            }
            TodoAction::Close => self.overlay = None,
            _ => {}
        }
    }

    pub(super) fn route_todo_key(
        &mut self,
        key: &crate::input::TerminalKey,
        outcome: &mut ClientShellInput,
    ) {
        let Some(ClientShellOverlay::Todo(todo)) = self.overlay.as_mut() else {
            return;
        };
        let (code, modifiers) = crate::config::normalize_key_combo((key.code, key.modifiers));
        let pressed = key.kind == KeyEventKind::Press;
        let action = if code == KeyCode::Esc && pressed {
            TodoAction::Close
        } else if let Some(draft) = todo.draft.as_mut() {
            if code == KeyCode::Enter && pressed {
                TodoAction::Save
            } else {
                outcome.repaint |= draft.handle_key(key).is_some();
                return;
            }
        } else if modifiers != KeyModifiers::NONE || key.kind == KeyEventKind::Release {
            return;
        } else {
            match code {
                KeyCode::Char('a') if pressed => TodoAction::Add,
                KeyCode::Delete if pressed => TodoAction::Delete,
                KeyCode::Char('l') if pressed => TodoAction::Link,
                KeyCode::Enter if pressed => TodoAction::Go,
                KeyCode::Up | KeyCode::Char('k') => {
                    todo.move_selection(-1);
                    outcome.repaint = true;
                    return;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    todo.move_selection(1);
                    outcome.repaint = true;
                    return;
                }
                _ => return,
            }
        };
        self.apply_todo_action(action, outcome);
    }

    pub(super) fn route_todo_mouse(
        &mut self,
        kind: MouseEventKind,
        point: (u16, u16),
        outcome: &mut ClientShellInput,
    ) {
        match kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let hits = &self.hits.todo;
                let action = hits
                    .actions
                    .iter()
                    .find(|(area, _)| super::contains(*area, point))
                    .map(|(_, action)| *action)
                    .or_else(|| (!super::contains(hits.area, point)).then_some(TodoAction::Close));
                if let Some(action) = action {
                    self.apply_todo_action(action, outcome);
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                if let Some(ClientShellOverlay::Todo(todo)) = self.overlay.as_mut() {
                    if todo.draft.is_none() {
                        todo.move_selection(if kind == MouseEventKind::ScrollUp {
                            -3
                        } else {
                            3
                        });
                        outcome.repaint = true;
                    }
                }
            }
            _ => {}
        }
    }
}
