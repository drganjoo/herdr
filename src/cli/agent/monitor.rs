use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{json, Value};

use super::{agent_get_request, bindings::Monitor};
use crate::agent_resume::AgentSessionRefKind;
use crate::agent_summary::transcript::{locate_transcript, TranscriptKind};
use crate::api::schema::AgentSessionInfo;

pub(super) fn run(options: Monitor) -> io::Result<i32> {
    let response =
        crate::cli::send_request(&agent_get_request(&options.target, "cli:agent:monitor"))?;
    if response.get("error").is_some() {
        return crate::cli::print_response(&response);
    }
    let agent = &response["result"]["agent"];
    let session = agent
        .get("agent_session")
        .map(|value| serde_json::from_value::<AgentSessionInfo>(value.clone()))
        .transpose()
        .map_err(io::Error::other)?;
    let label = session
        .as_ref()
        .map(|session| session.agent.as_str())
        .or_else(|| agent["agent"].as_str())
        .unwrap_or_default();
    let kind = TranscriptKind::for_agent(label)
        .ok_or_else(|| io::Error::other("monitor supports Claude Code and Codex"))?;
    let path = if let Some(path) = &options.transcript {
        PathBuf::from(path)
    } else {
        let session = session.as_ref().ok_or_else(|| io::Error::other(
            "no agent session reported for this pane; supply --transcript PATH or install the agent integration",
        ))?;
        match session.kind {
            AgentSessionRefKind::Path => PathBuf::from(&session.value),
            AgentSessionRefKind::Id => {
                let home = crate::agent_summary::home_dir()
                    .ok_or_else(|| io::Error::other("could not find your home directory"))?;
                locate_transcript(kind, &session.value, &home).ok_or_else(|| {
                    io::Error::other("agent transcript not found; supply --transcript PATH")
                })?
            }
        }
    };
    if !std::fs::metadata(&path)?.is_file() {
        return Err(io::Error::other("agent transcript must be a regular file"));
    }
    if options.window {
        let mut command = std::process::Command::new(std::env::current_exe()?);
        command
            .args(["agent", "monitor", "--transcript"])
            .arg(&path);
        if let Some(log) = options.log {
            command.arg("--log").arg(log);
        }
        command.arg(options.target);
        crate::platform::spawn_monitor_window(&command)?;
        return Ok(0);
    }
    let mut log = options
        .log
        .as_ref()
        .map(|path| {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            options.open(path)
        })
        .transpose()?;
    eprintln!("Watching {label} activity in {}", path.display());
    let mut reader = BufReader::new(File::open(&path)?);
    let mut pending = Vec::new();
    let mut stdout = io::stdout().lock();
    loop {
        if reader.read_until(b'\n', &mut pending)? == 0 {
            let offset = reader.stream_position()?;
            if reader.get_ref().metadata()?.len() < offset {
                reader.seek(SeekFrom::Start(0))?;
                pending.clear();
            }
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }
        if pending.ends_with(b"\n") {
            if let Ok(entry) = serde_json::from_slice::<Value>(&pending) {
                for item in activity(kind, &entry) {
                    let line = json!({
                        "agent": label,
                        "timestamp": entry["timestamp"],
                        "event": item,
                    })
                    .to_string()
                        + "\n";
                    if let Some(log) = &mut log {
                        log.write_all(line.as_bytes())?;
                    }
                    stdout.write_all(line.as_bytes())?;
                    stdout.flush()?;
                }
            }
            pending.clear();
        }
    }
}

fn activity(kind: TranscriptKind, entry: &Value) -> Vec<&Value> {
    match kind {
        TranscriptKind::Claude if matches!(entry["type"].as_str(), Some("assistant" | "user")) => {
            entry["message"]["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|item| {
                    matches!(
                        item["type"].as_str(),
                        Some("text" | "tool_use" | "tool_result" | "server_tool_use")
                    )
                })
                .collect()
        }
        TranscriptKind::Codex if entry["type"] == "response_item" => {
            let item = &entry["payload"];
            match item["type"].as_str() {
                Some("message") if matches!(item["role"].as_str(), Some("assistant" | "user")) => {
                    vec![item]
                }
                Some(
                    "agent_message"
                    | "function_call"
                    | "function_call_output"
                    | "custom_tool_call"
                    | "custom_tool_call_output"
                    | "local_shell_call"
                    | "tool_search_call"
                    | "tool_search_output"
                    | "web_search_call"
                    | "image_generation_call",
                ) => vec![item],
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_tool_calls_and_results_without_reasoning() {
        let claude = json!({"type": "assistant", "message": {"content": [
            {"type": "thinking", "thinking": "private"},
            {"type": "tool_use", "id": "a", "name": "Read", "input": {"file_path": "README.md"}}
        ]}});
        assert_eq!(
            activity(TranscriptKind::Claude, &claude),
            vec![&claude["message"]["content"][1]]
        );
        let codex = json!({"type": "response_item", "payload": {
            "type": "function_call_output", "call_id": "a", "output": "contents"
        }});
        assert_eq!(
            activity(TranscriptKind::Codex, &codex),
            vec![&codex["payload"]]
        );
    }
}
