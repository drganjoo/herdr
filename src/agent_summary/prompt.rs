//! The summary request and the cleanup of the model's reply.

use super::transcript::AgentTurn;
use crate::llm::LlmPrompt;

/// Prefix of the reply line that says whether the agent waits on the user.
const AWAITING_LABEL: &str = "needs-input:";

/// What the model said about one turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanSummary {
    pub title: String,
    pub awaiting_input: bool,
}

/// Build the request for a one-line title of `turn`.
pub fn summary_prompt(turn: &AgentTurn, max_words: u16) -> LlmPrompt {
    let max_words = max_words.clamp(2, 20);
    let system = format!(
        "You label coding-agent sessions in a terminal sidebar so the user can \
         tell them apart at a glance. Reply with one short title of at most \
         {max_words} words that names the concrete task the agent is working \
         on (use the earlier prompts and session topic when the latest prompt \
         is only a follow-up like \"yes\" or \"go ahead\") and, if the reply \
         shows it, where it stands (for example \"Fix sidebar width - done\" \
         or \"Waiting: pick a migration\"). No quotes, no trailing period, no \
         preamble, no explanation. On a second line write `{AWAITING_LABEL} yes` \
         if the agent reply ends by asking the user a question or for a \
         decision, approval or more information before it can continue, \
         otherwise `{AWAITING_LABEL} no`. /no_think"
    );
    let mut user = String::new();
    if let Some(title) = turn.session_title.as_deref() {
        user.push_str("Session topic: ");
        user.push_str(title);
        user.push_str("\n\n");
    }
    if !turn.earlier_prompts.is_empty() {
        user.push_str("Earlier prompts, for context:\n");
        for prompt in &turn.earlier_prompts {
            user.push_str("- ");
            user.push_str(&prompt.replace('\n', " "));
            user.push('\n');
        }
        user.push('\n');
    }
    if let Some(prompt) = turn.prompt.as_deref() {
        user.push_str("User prompt:\n");
        user.push_str(prompt);
        user.push_str("\n\n");
    }
    if let Some(reply) = turn.reply.as_deref() {
        user.push_str("Agent reply:\n");
        user.push_str(reply);
        user.push_str("\n\n");
    }
    user.push_str("Title:");
    LlmPrompt {
        system,
        user,
        // Generous: reasoning models may spend tokens before the title.
        max_tokens: 256,
    }
}

/// Turn the model's reply into a single title of at most `max_chars`
/// characters, or `None` when nothing usable came back.
pub fn clean_summary(reply: &str, max_chars: u16) -> Option<CleanSummary> {
    let without_thinking = strip_thinking(reply);
    let awaiting_input = without_thinking
        .lines()
        .any(|line| awaiting_value(line).is_some_and(|value| value.starts_with("yes")));
    let title = without_thinking
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && awaiting_value(line).is_none())
        .and_then(|line| clean_title(line, max_chars))?;
    Some(CleanSummary {
        title,
        awaiting_input,
    })
}

/// The lowercased value after the `needs-input:` label, if `line` has one.
fn awaiting_value(line: &str) -> Option<String> {
    let line = line
        .trim()
        .trim_matches(|ch: char| matches!(ch, '`' | '*' | '"' | '\''))
        .to_ascii_lowercase();
    line.strip_prefix(AWAITING_LABEL).map(|value| {
        value
            .trim()
            .trim_matches(|ch: char| matches!(ch, '`' | '*'))
            .to_owned()
    })
}

fn clean_title(line: &str, max_chars: u16) -> Option<String> {
    let max_chars = usize::from(max_chars.max(8));
    let line = line
        .trim_start_matches(['#', '*', '-', '>', ' '])
        .trim_start_matches("Title:")
        .trim_start_matches("title:")
        .trim();
    let line = line
        .trim_matches(|ch: char| matches!(ch, '"' | '\'' | '`' | '*' | '“' | '”'))
        .trim()
        .trim_end_matches('.')
        .trim();
    let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    Some(truncate_words(&collapsed, max_chars))
}

/// Drop `<think>…</think>` blocks some local models emit inline.
fn strip_thinking(reply: &str) -> String {
    let mut rest = reply;
    let mut out = String::new();
    while let Some(start) = rest.find("<think>") {
        out.push_str(&rest[..start]);
        match rest[start..].find("</think>") {
            Some(end) => rest = &rest[start + end + "</think>".len()..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// Cut at a word boundary when one is reasonably close, else mid-word.
fn truncate_words(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let cut = text
        .char_indices()
        .nth(keep)
        .map_or(text.len(), |(index, _)| index);
    let head = &text[..cut];
    let head = match head.rfind(' ') {
        Some(space) if head[..space].chars().count() * 3 >= keep * 2 => &head[..space],
        _ => head,
    };
    format!("{}…", head.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_carries_the_turn_and_word_limit() {
        let prompt = summary_prompt(
            &AgentTurn {
                prompt: Some("widen the sidebar".into()),
                reply: Some("Done, now 40 columns.".into()),
                earlier_prompts: vec!["redo the cards".into()],
                session_title: Some("Sidebar redesign".into()),
            },
            6,
        );
        assert!(prompt.system.contains("at most 6 words"));
        assert!(prompt.user.contains("User prompt:\nwiden the sidebar"));
        assert!(prompt.user.contains("Agent reply:\nDone, now 40 columns."));
        assert!(prompt.user.contains("Session topic: Sidebar redesign"));
        assert!(prompt.user.contains("- redo the cards"));
    }

    fn title(reply: &str) -> Option<String> {
        clean_summary(reply, 60).map(|summary| summary.title)
    }

    #[test]
    fn the_needs_input_line_flags_questions_and_is_not_the_title() {
        let asks =
            clean_summary("Waiting: pick a migration\nneeds-input: yes", 60).expect("summary");
        assert_eq!(asks.title, "Waiting: pick a migration");
        assert!(asks.awaiting_input);
        let done =
            clean_summary("Fix sidebar width - done\n`Needs-Input: no`", 60).expect("summary");
        assert!(!done.awaiting_input);
        // A model that puts the flag first still yields the title.
        let swapped =
            clean_summary("**needs-input: YES**\nChoose a database", 60).expect("summary");
        assert_eq!(swapped.title, "Choose a database");
        assert!(swapped.awaiting_input);
        assert!(
            !clean_summary("Port parser", 60)
                .expect("summary")
                .awaiting_input
        );
        assert_eq!(clean_summary("needs-input: yes", 60), None);
    }

    #[test]
    fn summaries_lose_quotes_preambles_thinking_and_periods() {
        assert_eq!(
            title("<think>hmm\nlong</think>\n\n\"Fix sidebar width.\"").as_deref(),
            Some("Fix sidebar width")
        );
        assert_eq!(
            title("Title: **Port   parser**\nextra line").as_deref(),
            Some("Port parser")
        );
        assert_eq!(clean_summary("  \n<think>never closed", 60), None);
    }

    #[test]
    fn long_summaries_are_hard_limited_at_a_word_boundary() {
        let summary = clean_summary(
            "Refactor the navigator rows to show agent titles and waiting time",
            30,
        )
        .expect("summary")
        .title;
        assert!(summary.chars().count() <= 30, "{summary}");
        assert!(summary.ends_with('…'));
        assert_eq!(summary, "Refactor the navigator rows…");
    }
}
