use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, IsTerminal, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, SyncSender};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

mod view;
use view::{Direction, Transcript};

const PROTOCOL_VERSION: u64 = 1;
const SETUP_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_MESSAGE_BYTES: u64 = 4 * 1024 * 1024;

enum Event {
    Input(String),
    InputClosed,
    Message { value: Value, line: String },
    AdapterOutputClosed,
    Diagnostic(String),
    Error(io::Error),
}

struct Adapter(Child);

impl Drop for Adapter {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(super) fn run(argv: &[String]) -> io::Result<i32> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| io::Error::other("missing ACP adapter command"))?;
    let cwd = std::env::current_dir()?;
    let cwd = cwd
        .to_str()
        .ok_or_else(|| io::Error::other("ACP requires a UTF-8 working directory"))?;
    let mut adapter = Adapter(
        Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| io::Error::other(format!("Could not start {program}: {error}")))?,
    );
    let stdin = adapter
        .0
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("missing adapter stdin"))?;
    let stdout = adapter
        .0
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing adapter stdout"))?;
    let stderr = adapter
        .0
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("missing adapter stderr"))?;
    let (send, events) = mpsc::sync_channel(32);
    let messages = send.clone();
    std::thread::spawn(move || read_messages(BufReader::new(stdout), messages));
    let diagnostics = send.clone();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        loop {
            let mut line = Vec::new();
            match reader.by_ref().take(8192).read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&line);
                    if diagnostics
                        .send(Event::Diagnostic(line.trim_end().to_owned()))
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
    });
    let mut session = Session::new(stdin, cwd);
    if io::stdin().is_terminal() && io::stdout().is_terminal() {
        return view::run(session, events, program);
    }
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            let event = match line {
                Ok(line) => Event::Input(line),
                Err(error) => Event::Error(error),
            };
            if send.send(event).is_err() {
                return;
            }
        }
        let _ = send.send(Event::InputClosed);
    });

    println!("ACP · {program} · {}", Value::String(cwd.to_owned()));
    println!("Type a prompt and press Enter. /cancel interrupts a turn. /quit closes the session.");
    let mut deadline = Instant::now() + SETUP_TIMEOUT;
    session.initialize()?;
    loop {
        let event = if session.session_id.is_none() {
            events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .map_err(|error| match error {
                    mpsc::RecvTimeoutError::Timeout => {
                        io::Error::other("ACP session setup timed out")
                    }
                    mpsc::RecvTimeoutError::Disconnected => {
                        io::Error::other("ACP adapter disconnected")
                    }
                })?
        } else {
            events
                .recv()
                .map_err(|_| io::Error::other("ACP adapter disconnected"))?
        };
        if !session.handle_event(event, &mut deadline)? {
            return Ok(0);
        }
    }
}

fn read_messages(mut reader: impl BufRead, events: SyncSender<Event>) {
    loop {
        let mut line = Vec::new();
        let event = match reader
            .by_ref()
            .take(MAX_MESSAGE_BYTES + 1)
            .read_until(b'\n', &mut line)
        {
            Ok(0) => Event::AdapterOutputClosed,
            Ok(length) if length as u64 > MAX_MESSAGE_BYTES => {
                Event::Error(io::Error::other("ACP message exceeds 4 MiB"))
            }
            Ok(_) if line.iter().all(u8::is_ascii_whitespace) => continue,
            Ok(_) => match serde_json::from_slice(&line) {
                Ok(value) => match String::from_utf8(line) {
                    Ok(line) => Event::Message {
                        value,
                        line: line.trim_end_matches(['\r', '\n']).to_owned(),
                    },
                    Err(error) => Event::Error(io::Error::new(io::ErrorKind::InvalidData, error)),
                },
                Err(error) => Event::Error(io::Error::other(format!("Invalid ACP JSON: {error}"))),
            },
            Err(error) => Event::Error(error),
        };
        let stop = !matches!(event, Event::Message { .. });
        if events.send(event).is_err() || stop {
            return;
        }
    }
}

struct Permission {
    request_id: Value,
    options: Vec<String>,
}

struct Session<'a, W> {
    writer: W,
    cwd: &'a str,
    session_id: Option<String>,
    negotiated: bool,
    next_prompt_id: u64,
    pending_prompt: Option<u64>,
    next_permission: u64,
    permissions: BTreeMap<u64, Permission>,
    transcript: Transcript,
}

impl<'a, W: Write> Session<'a, W> {
    fn new(writer: W, cwd: &'a str) -> Self {
        Self {
            writer,
            cwd,
            session_id: None,
            negotiated: false,
            next_prompt_id: 3,
            pending_prompt: None,
            next_permission: 1,
            permissions: BTreeMap::new(),
            transcript: Transcript::default(),
        }
    }

    fn handle_event(&mut self, event: Event, deadline: &mut Instant) -> io::Result<bool> {
        match event {
            Event::InputClosed => return Ok(false),
            Event::Input(line) if line.trim() == "/quit" => return Ok(false),
            Event::Input(line) => self.input(&line)?,
            Event::Message { value, line } => {
                self.transcript.record(Direction::Agent, line);
                if self.receive(&value)? {
                    *deadline = Instant::now() + SETUP_TIMEOUT;
                }
            }
            Event::Diagnostic(line) => self
                .transcript
                .record(Direction::Diagnostic, Value::String(line).to_string()),
            Event::AdapterOutputClosed => {
                return Err(io::Error::other("ACP adapter closed its output"))
            }
            Event::Error(error) => return Err(error),
        }
        Ok(true)
    }

    fn status(&mut self, message: impl Into<String>) {
        self.transcript.record(Direction::Status, message.into());
    }

    fn send(&mut self, message: Value) -> io::Result<()> {
        let line = message.to_string();
        let result = writeln!(self.writer, "{line}").and_then(|()| self.writer.flush());
        self.transcript.record(Direction::Herdr, line);
        result
    }

    fn request(&mut self, id: u64, method: &str, params: Value) -> io::Result<()> {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
    }

    fn initialize(&mut self) -> io::Result<()> {
        self.request(
            1,
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "clientCapabilities": {},
                "clientInfo": {"name": "herdr", "version": env!("CARGO_PKG_VERSION")}
            }),
        )
    }

    fn receive(&mut self, message: &Value) -> io::Result<bool> {
        if message["jsonrpc"] != "2.0" {
            return Err(io::Error::other(
                "ACP adapter sent a message without JSON-RPC 2.0",
            ));
        }
        if let Some(method) = message["method"].as_str() {
            if let Some(id) = message.get("id") {
                if method == "session/request_permission" {
                    self.request_permission(id, &message["params"])?;
                } else {
                    self.send(json!({"jsonrpc": "2.0", "id": id, "error": {
                        "code": -32601, "message": "Method not supported by Herdr"
                    }}))?;
                }
            }
            // Notifications are displayed verbatim by the caller.
            return Ok(false);
        }
        let id = message["id"].as_u64();
        let result = &message["result"];
        match id {
            Some(1) if !self.negotiated => {
                if let Some(error) = message.get("error") {
                    return Err(io::Error::other(format!("ACP initialize failed: {error}")));
                }
                if result["protocolVersion"].as_u64() != Some(PROTOCOL_VERSION) {
                    return Err(io::Error::other(
                        "ACP adapter did not negotiate protocol version 1",
                    ));
                }
                self.request(2, "session/new", json!({"cwd": self.cwd, "mcpServers": []}))?;
                self.negotiated = true;
                return Ok(true);
            }
            Some(2) if self.negotiated && self.session_id.is_none() => {
                if let Some(error) = message.get("error") {
                    return Err(io::Error::other(format!("ACP session/new failed: {error}")));
                }
                self.session_id = Some(
                    result["sessionId"]
                        .as_str()
                        .filter(|session_id| !session_id.is_empty())
                        .ok_or_else(|| io::Error::other("ACP adapter did not return a session ID"))?
                        .to_owned(),
                );
                self.status("Ready for a prompt.");
            }
            Some(id) if self.pending_prompt == Some(id) => {
                self.pending_prompt = None;
                self.permissions.clear();
                self.status("Ready for a prompt.");
            }
            _ => {}
        }
        Ok(false)
    }

    fn request_permission(&mut self, id: &Value, params: &Value) -> io::Result<()> {
        if self.session_id.as_deref() != params["sessionId"].as_str()
            || self.pending_prompt.is_none()
        {
            return self.permission_response(id, None);
        }
        let number = self.next_permission;
        self.next_permission += 1;
        let options = params["options"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|option| {
                let option_id = option["optionId"].as_str()?;
                self.status(format!(
                    "  {}: {}",
                    Value::String(option_id.to_owned()),
                    option["name"]
                ));
                Some(option_id.to_owned())
            })
            .collect();
        self.permissions.insert(
            number,
            Permission {
                request_id: id.clone(),
                options,
            },
        );
        self.status(format!(
            "Permission {number} · /permission {number} OPTION · /deny {number}"
        ));
        Ok(())
    }

    fn permission_response(&mut self, id: &Value, choice: Option<&str>) -> io::Result<()> {
        let outcome = match choice {
            Some(option_id) => json!({"outcome": "selected", "optionId": option_id}),
            None => json!({"outcome": "cancelled"}),
        };
        self.send(json!({"jsonrpc": "2.0", "id": id, "result": {"outcome": outcome}}))
    }

    fn resolve_permission(&mut self, number: &str, choice: Option<&str>) -> io::Result<()> {
        let number = number.parse::<u64>().ok();
        let Some((number, pending)) = number.and_then(|number| {
            self.permissions
                .get(&number)
                .map(|pending| (number, pending))
        }) else {
            self.status("Permission request is no longer pending.");
            return Ok(());
        };
        if choice.is_some_and(|choice| !pending.options.iter().any(|option| option == choice)) {
            self.status(format!("Choose an option listed for permission {number}."));
            return Ok(());
        }
        let request_id = pending.request_id.clone();
        self.permission_response(&request_id, choice)?;
        self.permissions.remove(&number);
        Ok(())
    }

    fn input(&mut self, line: &str) -> io::Result<()> {
        let line = line.trim();
        if line.is_empty() {
            return Ok(());
        }
        let Some(session_id) = self.session_id.as_deref() else {
            self.status("Waiting for the ACP session to open.");
            return Ok(());
        };
        if line == "/cancel" {
            if self.pending_prompt.is_some() {
                self.send(json!({"jsonrpc": "2.0", "method": "session/cancel",
                    "params": {"sessionId": session_id}}))?;
                for (_, permission) in std::mem::take(&mut self.permissions) {
                    self.permission_response(&permission.request_id, None)?;
                }
            }
            return Ok(());
        }
        if let Some(args) = line.strip_prefix("/permission ") {
            if let Some((number, choice)) = args.split_once(' ') {
                return self.resolve_permission(number, Some(choice.trim()));
            }
            self.status("Use /permission REQUEST OPTION.");
            return Ok(());
        }
        if let Some(number) = line.strip_prefix("/deny ") {
            return self.resolve_permission(number.trim(), None);
        }
        if self.pending_prompt.is_some() {
            self.status("A turn is running. Use /cancel to interrupt it.");
            return Ok(());
        }
        let id = self.next_prompt_id;
        self.request(
            id,
            "session/prompt",
            json!({"sessionId": session_id,
            "prompt": [{"type": "text", "text": line}]}),
        )?;
        self.next_prompt_id += 1;
        self.pending_prompt = Some(id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acp_session_negotiates_and_routes_prompt_permissions_and_cancellation() {
        let mut session = Session::new(Vec::new(), "/test/worktree");
        session.initialize().expect("initialize");
        assert!(session
            .receive(&json!({
                "jsonrpc": "2.0", "id": 1, "result": {"protocolVersion": 1}
            }))
            .expect("negotiate"));
        session
            .receive(&json!({
                "jsonrpc": "2.0", "id": 2, "result": {"sessionId": "first"}
            }))
            .expect("new session");
        session.input("hello").expect("prompt");
        let ask = |id: &str| {
            json!({
                "jsonrpc": "2.0", "id": id, "method": "session/request_permission",
                "params": {"sessionId": "first", "options": [{"optionId": "once", "name": "Allow once"}]}
            })
        };
        session.receive(&ask("permission-1")).expect("permission");
        session
            .input("/permission 1 invented")
            .expect("invalid option");
        session.input("/permission 1 once").expect("select option");
        session.receive(&ask("permission-2")).expect("permission");
        session.input("/cancel").expect("cancel turn");
        session
            .receive(&json!({
                "jsonrpc": "2.0", "id": 3, "result": {"stopReason": "cancelled"}
            }))
            .expect("turn finished");
        session.input("again").expect("second prompt");

        let sent: Vec<Value> = BufReader::new(session.writer.as_slice())
            .lines()
            .map(|line| serde_json::from_str(&line.expect("wire line")).expect("wire JSON"))
            .collect();
        assert_eq!(sent.len(), 7);
        assert_eq!(sent[0]["params"]["protocolVersion"], 1);
        assert_eq!(sent[1]["params"]["cwd"], "/test/worktree");
        assert_eq!(
            sent[2]["params"],
            json!({"sessionId": "first",
            "prompt": [{"type": "text", "text": "hello"}]})
        );
        assert_eq!(
            sent[3]["result"]["outcome"],
            json!({"outcome": "selected", "optionId": "once"})
        );
        assert_eq!(sent[4]["method"], "session/cancel");
        assert_eq!(
            sent[5]["result"]["outcome"],
            json!({"outcome": "cancelled"})
        );
        assert_eq!(sent[6]["id"], 4);
    }
}
