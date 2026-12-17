use std::collections::VecDeque;
use std::io::{self, Stdout, Write};
use std::sync::{mpsc, LazyLock};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event as TerminalEvent, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use crossterm::{cursor, event::DisableBracketedPaste, event::EnableBracketedPaste, execute};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::{Frame, Terminal};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::client::TextEditor;

use super::{Event, Session, SETUP_TIMEOUT};

const MAX_ROWS: usize = 10_000;
const MAX_TRANSCRIPT_BYTES: usize = 16 * 1024 * 1024;
const EVENT_POLL: Duration = Duration::from_millis(25);
const LABEL_WIDTH: u16 = 8;

#[derive(Clone, Copy)]
pub(super) enum Direction {
    Herdr,
    Agent,
    Diagnostic,
    Status,
}

impl Direction {
    fn label(self) -> &'static str {
        match self {
            Self::Herdr => "Herdr",
            Self::Agent => "Agent",
            Self::Diagnostic => "stderr",
            Self::Status => "",
        }
    }

    fn color(self) -> Color {
        match self {
            Self::Herdr => Color::LightCyan,
            Self::Agent => Color::LightMagenta,
            Self::Diagnostic => Color::LightRed,
            Self::Status => Color::Yellow,
        }
    }

    fn is_json(self) -> bool {
        matches!(self, Self::Herdr | Self::Agent)
    }
}

struct Row {
    direction: Direction,
    text: String,
}

#[derive(Default)]
pub(super) struct Transcript {
    rows: Option<VecDeque<Row>>,
    bytes: usize,
    removed: usize,
}

impl Transcript {
    pub(super) fn record(&mut self, direction: Direction, text: String) {
        let Some(rows) = &mut self.rows else {
            match direction {
                Direction::Status => println!("{text}"),
                _ => println!("{:<7}{text}", direction.label()),
            }
            return;
        };
        self.bytes += text.len();
        rows.push_back(Row { direction, text });
        while rows.len() > MAX_ROWS || self.bytes > MAX_TRANSCRIPT_BYTES {
            let Some(row) = rows.pop_front() else {
                break;
            };
            self.bytes -= row.text.len();
            self.removed += 1;
        }
    }

    fn rows(&self) -> &VecDeque<Row> {
        self.rows.as_ref().expect("interactive transcript enabled")
    }
}

struct Screen {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

impl Screen {
    fn open() -> io::Result<Self> {
        let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
        enable_raw_mode()?;
        if let Err(error) = execute!(
            terminal.backend_mut(),
            EnterAlternateScreen,
            EnableBracketedPaste
        ) {
            let _ = execute!(
                terminal.backend_mut(),
                LeaveAlternateScreen,
                DisableBracketedPaste
            );
            let _ = disable_raw_mode();
            return Err(error);
        }
        Ok(Self { terminal })
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(
            self.terminal.backend_mut(),
            DisableBracketedPaste,
            LeaveAlternateScreen,
            cursor::Show
        );
        let _ = disable_raw_mode();
    }
}

struct View {
    selected: usize,
    top: usize,
    column: usize,
    height: usize,
    follow: bool,
    editing: bool,
    prompt: TextEditor,
    notice: &'static str,
}

impl Default for View {
    fn default() -> Self {
        Self {
            selected: 0,
            top: 0,
            column: 0,
            height: 1,
            follow: true,
            editing: false,
            prompt: TextEditor::default(),
            notice: "",
        }
    }
}

enum Input {
    None,
    Redraw,
    Submit(String),
    Close,
}

impl View {
    fn input(
        &mut self,
        event: TerminalEvent,
        transcript: &Transcript,
        disconnected: bool,
    ) -> Input {
        let key = match event {
            TerminalEvent::Key(key) if key.kind != KeyEventKind::Release => key,
            TerminalEvent::Resize(..) => return Input::Redraw,
            TerminalEvent::Paste(text) if self.editing => {
                self.prompt.insert(&text);
                return Input::Redraw;
            }
            _ => return Input::None,
        };
        if key.code == KeyCode::Char('q') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return Input::Close;
        }
        self.notice = "";
        if self.editing {
            return match key.code {
                KeyCode::Esc => {
                    self.editing = false;
                    Input::Redraw
                }
                KeyCode::Enter => {
                    let prompt = self.prompt.as_str().to_owned();
                    self.prompt.clear();
                    self.editing = false;
                    self.follow = true;
                    self.column = 0;
                    Input::Submit(prompt)
                }
                _ => {
                    self.prompt.handle_key(&key.into());
                    Input::Redraw
                }
            };
        }

        let last = transcript.removed + transcript.rows().len().saturating_sub(1);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return Input::Close,
            KeyCode::Enter | KeyCode::Char('i') if !disconnected => self.editing = true,
            KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown => {
                self.follow = false;
                let step = match key.code {
                    KeyCode::Up => -1,
                    KeyCode::Down => 1,
                    KeyCode::PageUp => -(self.height as isize),
                    _ => self.height as isize,
                };
                self.selected = self
                    .selected
                    .saturating_add_signed(step)
                    .clamp(transcript.removed, last);
            }
            KeyCode::Home => {
                self.selected = transcript.removed;
                self.follow = false;
                self.column = 0;
            }
            KeyCode::End => {
                self.selected = last;
                self.follow = true;
                self.column = 0;
            }
            KeyCode::Left | KeyCode::Right => {
                self.follow = false;
                self.column = if key.code == KeyCode::Left {
                    self.column.saturating_sub(8)
                } else {
                    (self.column + 8).min(super::MAX_MESSAGE_BYTES as usize)
                };
            }
            KeyCode::Char('c') => {
                if let Some(row) = transcript
                    .rows()
                    .get(self.selected.saturating_sub(transcript.removed))
                {
                    self.notice = copy_line(&row.text);
                }
            }
            _ => return Input::None,
        }
        Input::Redraw
    }

    fn draw(&mut self, frame: &mut Frame<'_>, transcript: &Transcript, program: &str) {
        let area = frame.area();
        if area.height < 3 || area.width == 0 {
            return;
        }
        self.height = usize::from(area.height - 2);
        let last = transcript.removed + transcript.rows().len().saturating_sub(1);
        self.selected = if self.follow {
            last
        } else {
            self.selected.clamp(transcript.removed, last)
        };
        self.top = self.top.max(transcript.removed).min(self.selected);
        if self.selected >= self.top + self.height {
            self.top = self.selected + 1 - self.height;
        }
        frame.render_widget(
            Line::styled(
                format!(
                    "ACP · {program}  {} / {}  column {}",
                    self.selected + 1,
                    last + 1,
                    self.column + 1
                ),
                Style::default().fg(Color::LightCyan),
            ),
            Rect::new(area.x, area.y, area.width, 1),
        );
        for (offset, row) in transcript
            .rows()
            .iter()
            .skip(self.top - transcript.removed)
            .take(self.height)
            .enumerate()
        {
            let y = area.y + 1 + offset as u16;
            let selected = self.top + offset == self.selected;
            let style = if selected {
                Style::default().bg(Color::DarkGray).fg(Color::White)
            } else {
                Style::default()
            };
            frame
                .buffer_mut()
                .set_style(Rect::new(area.x, y, area.width, 1), style);
            frame.render_widget(
                Line::styled(
                    format!(
                        "{}{:<7}",
                        if selected { ">" } else { " " },
                        row.direction.label()
                    ),
                    style.fg(row.direction.color()),
                ),
                Rect::new(area.x, y, LABEL_WIDTH.min(area.width), 1),
            );
            if area.width > LABEL_WIDTH {
                let width = area.width - LABEL_WIDTH;
                let spans = visible_spans(row, self.column, usize::from(width), style);
                frame.render_widget(
                    Line::from(spans),
                    Rect::new(area.x + LABEL_WIDTH, y, width, 1),
                );
            }
        }
        let y = area.bottom() - 1;
        if self.editing {
            let (text, cursor) = self.prompt.viewport(area.width.saturating_sub(3).max(1));
            frame.render_widget(
                Line::from(format!("> {text}")),
                Rect::new(area.x, y, area.width, 1),
            );
            frame.set_cursor_position((area.x + (2 + cursor).min(area.width - 1), y));
        } else {
            let footer = if self.notice.is_empty() {
                "↑↓ Select  ←→ Scroll  c Copy  Enter Prompt  q Close"
            } else {
                self.notice
            };
            frame.render_widget(Line::from(footer), Rect::new(area.x, y, area.width, 1));
        }
    }
}

fn copy_line(text: &str) -> &'static str {
    let in_herdr = std::env::var_os("HERDR_ACTIVE_PANE_ID").is_some()
        || std::env::var_os("HERDR_ENV").is_some();
    let dispatched = if in_herdr {
        if text.len() > ghostty_vt::MAX_CLIPBOARD_BYTES {
            return "Line exceeds the popup clipboard limit (192 KiB)";
        }
        let mut stdout = io::stdout().lock();
        let sequence = crate::selection::osc52_sequence(text.as_bytes());
        stdout
            .write_all(sequence.as_bytes())
            .and_then(|()| stdout.flush())
            .is_ok()
    } else {
        crate::selection::write_osc52_bytes(text.as_bytes())
    };
    if dispatched {
        "Line copied"
    } else {
        "Clipboard write failed"
    }
}

fn visible_spans(row: &Row, left: usize, width: usize, style: Style) -> Vec<Span<'_>> {
    static TOKENS: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#""(?:[^"\\]|\\.)*"|-?[0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?|true|false|null"#,
        )
        .expect("JSON token pattern")
    });
    let mut column = 0;
    let mut spans = Vec::new();
    let right = left + width;
    let mut part = |text: &str, color: Color| {
        for grapheme in text.graphemes(true) {
            if column >= right {
                return false;
            }
            let end = column + grapheme.width();
            if column >= left && end <= right && !grapheme.chars().any(char::is_control) {
                spans.push(Span::styled(grapheme.to_owned(), style.fg(color)));
            } else if column < left && end > left {
                spans.push(Span::styled(" ".repeat((end - left).min(width)), style));
            }
            column = end;
        }
        column < right
    };
    if row.direction.is_json() {
        let mut previous_end = 0;
        for token in TOKENS.find_iter(&row.text) {
            if !part(&row.text[previous_end..token.start()], Color::Gray) {
                return spans;
            }
            let color = match token.as_str().as_bytes().first() {
                Some(b'"') if row.text[token.end()..].trim_start().starts_with(':') => {
                    Color::LightCyan
                }
                Some(b'"') => Color::LightGreen,
                Some(b't' | b'f' | b'n') => Color::LightMagenta,
                _ => Color::LightYellow,
            };
            if !part(token.as_str(), color) {
                return spans;
            }
            previous_end = token.end();
        }
        part(&row.text[previous_end..], Color::Gray);
    } else {
        part(&row.text, row.direction.color());
    }
    spans
}

pub(super) fn run<W: Write>(
    mut session: Session<'_, W>,
    events: mpsc::Receiver<Event>,
    program: &str,
) -> io::Result<i32> {
    let mut screen = Screen::open()?;
    let mut view = View::default();
    session.transcript.rows = Some(VecDeque::new());
    let mut deadline = Instant::now() + SETUP_TIMEOUT;
    let mut failure = session.initialize().err();
    if let Some(error) = &failure {
        session.status(error.to_string());
    }
    loop {
        screen
            .terminal
            .draw(|frame| view.draw(frame, &session.transcript, program))?;
        loop {
            if event::poll(EVENT_POLL)? {
                match view.input(event::read()?, &session.transcript, failure.is_some()) {
                    Input::None => {}
                    Input::Redraw => break,
                    Input::Close => {
                        return match failure {
                            Some(error) => Err(error),
                            None => Ok(0),
                        }
                    }
                    Input::Submit(line) => {
                        match session.handle_event(Event::Input(line), &mut deadline) {
                            Ok(false) => return Ok(0),
                            Ok(true) => break,
                            Err(error) => {
                                session.status(error.to_string());
                                failure = Some(error);
                                view.notice = "ACP disconnected · q Close";
                                break;
                            }
                        }
                    }
                }
            }
            if failure.is_some() {
                continue;
            }
            if session.session_id.is_none() && Instant::now() >= deadline {
                failure = Some(io::Error::other("ACP session setup timed out"));
            }
            let mut updated = false;
            if failure.is_none() {
                for event in events.try_iter().take(32) {
                    updated = true;
                    if let Err(error) = session.handle_event(event, &mut deadline) {
                        failure = Some(error);
                        break;
                    }
                }
            }
            if let Some(error) = &failure {
                session.status(error.to_string());
                view.notice = "ACP disconnected · q Close";
                view.editing = false;
                break;
            }
            if updated {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;
    use ratatui::backend::TestBackend;

    #[test]
    fn transcript_renders_one_row_preserves_wire_text_and_scrolls_horizontally() {
        let mut transcript = Transcript {
            rows: Some(VecDeque::new()),
            ..Transcript::default()
        };
        let first = r#"{"jsonrpc":"2.0","text":"abcdefghijklmnopqrstuvwxyz","ok":true}"#;
        transcript.record(Direction::Agent, first.to_owned());
        transcript.record(Direction::Herdr, r#"{"id":42}"#.to_owned());
        let mut view = View::default();
        let mut terminal = Terminal::new(TestBackend::new(24, 5)).expect("terminal");
        terminal
            .draw(|frame| view.draw(frame, &transcript, "mock"))
            .expect("draw");
        assert_eq!(terminal.backend().buffer()[(0, 2)].symbol(), ">");
        assert_eq!(terminal.backend().buffer()[(8, 1)].symbol(), "{");
        assert_eq!(terminal.backend().buffer()[(9, 1)].fg, Color::LightCyan);
        assert_eq!(terminal.backend().buffer()[(8, 2)].symbol(), "{");
        let press = |code| TerminalEvent::Key(KeyEvent::new(code, KeyModifiers::NONE));
        view.input(press(KeyCode::Up), &transcript, false);
        view.input(press(KeyCode::Right), &transcript, false);
        terminal
            .draw(|frame| view.draw(frame, &transcript, "mock"))
            .expect("draw");
        assert_eq!(terminal.backend().buffer()[(0, 1)].symbol(), ">");
        assert_eq!(terminal.backend().buffer()[(8, 1)].symbol(), "c");
        assert_eq!(transcript.rows()[view.selected].text, first);
        assert!(matches!(
            view.input(press(KeyCode::Char('q')), &transcript, false),
            Input::Close
        ));
    }
}
