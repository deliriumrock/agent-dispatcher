//! Antigravity CLI (`agy`): its hook events in the shape the rest of the hook reads.
//!
//! agy runs the commands of `~/.gemini/config/hooks.json` at six points of its loop:
//! `SessionStart`, `PreInvocation` and `PostInvocation` around every model call,
//! `PreToolUse` and `PostToolUse` around every tool, and `Stop` at the end of a turn.
//! The payload is camelCase (`conversationId`, `hookEventName`, `lastUserInput`).
//!
//! The turn is read from these events:
//!
//! - the first model call of a turn (`PreInvocation` with `invocationNum` 0) starts it,
//!   and `lastUserInput` is the prompt;
//! - every other event means the agent is working;
//! - `Stop` ends it, and `terminationReason` says how: `USER_CANCELED` is an interrupt,
//!   `ERROR` a failure with the text in `error`. With `fullyIdle` false the agent still
//!   has background work (a subagent, a command), so the turn is held like a Claude Code
//!   turn that waits for its own background work.
//!
//! agy reports neither a permission request nor the end of the session, and an Esc in
//! the middle of a turn sends no `Stop`. A permission prompt therefore shows as work.
//!
//! A hook may not fail or print anything on `PreToolUse`: agy reads a failure or `{}` as
//! a refusal and does not run the tool. `disp install agy` leaves that event out and
//! writes a command that always succeeds and prints nothing.
//!
//! Subagents run as conversations of their own under `rootConversationId`. Their events
//! belong to the root session as the work of a child (`agent_id`), and their own turn
//! ends do not end the turn of the session.

use std::path::Path;

use serde_json::{Map, Value, json};

use crate::observe::tail_lines;
use crate::text::value_text;
use crate::tr;

/// The agent name the dispatcher uses for Antigravity CLI: its command.
pub const AGENT: &str = "agy";

/// How many bytes from the end of the transcript to read for the last answer.
const TRANSCRIPT_TAIL: u64 = 512 * 1024;

/// The event name and payload the hook reads, made from an event of agy. `None`: the
/// event means nothing to the dispatcher.
pub fn translate(raw: &Map<String, Value>) -> Option<(String, Map<String, Value>)> {
    let text = |key: &str| raw.get(key).map(value_text).unwrap_or_default();
    let conversation = text("conversationId");
    let root = match text("rootConversationId") {
        root if root.is_empty() => conversation.clone(),
        root => root,
    };
    let child = !conversation.is_empty() && conversation != root;
    let transcript = text("transcriptPath");

    let mut payload = Map::new();
    payload.insert("session_id".to_string(), json!(root));
    payload.insert("cwd".to_string(), json!(text("cwd")));
    if child {
        payload.insert("agent_id".to_string(), json!(conversation));
    } else if !transcript.is_empty() {
        payload.insert("transcript_path".to_string(), json!(transcript));
    }

    let event = text("hookEventName");
    let name = match event.as_str() {
        // A child agent that ends its turn is not the end of the session's turn.
        "Stop" if child => return None,
        "Stop" => match text("terminationReason").as_str() {
            "USER_CANCELED" => "Interrupt",
            "ERROR" => {
                payload.insert("error".to_string(), json!(readable_error(&text("error"))));
                "StopFailure"
            }
            _ => {
                if let Some(reply) = last_reply(Path::new(&transcript)) {
                    payload.insert("last_assistant_message".to_string(), json!(reply));
                }
                if raw.get("fullyIdle") == Some(&Value::Bool(false)) {
                    let work = tr!("background work", "фоновая работа", "фонова робота");
                    payload.insert(
                        "background_tasks".to_string(),
                        json!([{ "type": "background", "description": work }]),
                    );
                }
                "Stop"
            }
        },
        // protojson leaves a zero out, so a missing number is the first call.
        "PreInvocation" if !child && number(raw, "invocationNum") == 0 => {
            payload.insert("prompt".to_string(), json!(text("lastUserInput")));
            "UserPromptSubmit"
        }
        "SessionStart" if !child => "SessionStart",
        "SessionStart" | "PreInvocation" | "PostInvocation" | "PreToolUse" | "PostToolUse" => {
            "PostToolUse"
        }
        _ => return None,
    };
    Some((name.to_string(), payload))
}

/// The app that runs the session when it is not Antigravity CLI in a terminal: the
/// transcript of the Antigravity app and of its editor lies in a folder of their own
/// (`antigravity/`, `antigravity-ide/`) instead of `antigravity-cli/`.
pub fn app_place(transcript: &str) -> Option<&'static str> {
    let product = transcript.split("/.gemini/").nth(1)?.split('/').next()?;
    (product.starts_with("antigravity") && product != "antigravity-cli").then_some("antigravity")
}

/// The last answer of the agent in this turn: the text of the last model response after
/// the last user input of the transcript.
fn last_reply(transcript: &Path) -> Option<String> {
    let (lines, _) = tail_lines(transcript, TRANSCRIPT_TAIL);
    for line in lines.iter().rev() {
        let Ok(step) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match step.get("type").and_then(Value::as_str) {
            Some("USER_INPUT") => return None,
            Some("PLANNER_RESPONSE") => {
                let content = step.get("content").and_then(Value::as_str).unwrap_or("");
                if !content.trim().is_empty() {
                    return Some(content.trim().to_string());
                }
            }
            _ => {}
        }
    }
    None
}

/// The readable part of an error that agy wraps the Go way, `outer: inner: cause`: the
/// first part written as a sentence. For a spent quota that is the message of the
/// service, not the steps and the transport that carried it. Without such a part the
/// error stays whole.
fn readable_error(error: &str) -> String {
    error
        .split(": ")
        .map(str::trim)
        .find(|part| part.ends_with('.') && part.contains(' '))
        .unwrap_or(error.trim())
        .to_string()
}

/// A whole number field; 0 when it is missing or not a number.
fn number(raw: &Map<String, Value>, key: &str) -> i64 {
    raw.get(key).and_then(Value::as_i64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn event(fields: Value) -> Map<String, Value> {
        let mut base = json!({
            "conversationId": "c1",
            "rootConversationId": "c1",
            "cwd": "/w",
            "transcriptPath": "/h/.gemini/antigravity-cli/brain/c1/.system_generated/logs/transcript_full.jsonl",
            "lastUserInput": "fix the test",
        });
        if let (Some(base), Some(extra)) = (base.as_object_mut(), fields.as_object()) {
            base.extend(extra.clone());
        }
        base.as_object().cloned().unwrap_or_default()
    }

    fn event_name(fields: Value) -> Option<String> {
        translate(&event(fields)).map(|(name, _)| name)
    }

    #[test]
    fn first_model_call_starts_the_turn() {
        let (name, payload) = translate(&event(
            json!({"hookEventName": "PreInvocation", "invocationNum": 0}),
        ))
        .unwrap_or_default();
        assert_eq!(name, "UserPromptSubmit");
        assert_eq!(payload.get("prompt"), Some(&json!("fix the test")));
        assert_eq!(payload.get("session_id"), Some(&json!("c1")));
        assert_eq!(payload.get("cwd"), Some(&json!("/w")));
        assert_eq!(
            event_name(json!({"hookEventName": "PreInvocation"})),
            Some("UserPromptSubmit".to_string())
        );
    }

    #[test]
    fn later_calls_and_tools_are_work() {
        for fields in [
            json!({"hookEventName": "PreInvocation", "invocationNum": 2}),
            json!({"hookEventName": "PostInvocation", "invocationNum": 0}),
            json!({"hookEventName": "PreToolUse"}),
            json!({"hookEventName": "PostToolUse"}),
        ] {
            assert_eq!(event_name(fields), Some("PostToolUse".to_string()));
        }
        assert_eq!(
            event_name(json!({"hookEventName": "SessionStart"})),
            Some("SessionStart".to_string())
        );
        assert_eq!(event_name(json!({"hookEventName": "Whatever"})), None);
    }

    #[test]
    fn turn_end_says_how_it_ended() {
        assert_eq!(
            event_name(json!({"hookEventName": "Stop", "terminationReason": "NO_TOOL_CALL"})),
            Some("Stop".to_string())
        );
        assert_eq!(
            event_name(json!({"hookEventName": "Stop", "terminationReason": "USER_CANCELED"})),
            Some("Interrupt".to_string())
        );
        let (name, payload) = translate(&event(json!({
            "hookEventName": "Stop",
            "terminationReason": "ERROR",
            "error": "generating and executing: transport error (ResourceExhausted, HTTP 429): \
                      Individual quota reached. Resets in 4h44m3s.: RESOURCE_EXHAUSTED (code 429)",
        })))
        .unwrap_or_default();
        assert_eq!(name, "StopFailure");
        assert_eq!(
            payload.get("error"),
            Some(&json!("Individual quota reached. Resets in 4h44m3s."))
        );
        assert_eq!(
            readable_error("dial tcp: connection refused"),
            "dial tcp: connection refused"
        );
    }

    #[test]
    fn background_work_holds_the_turn() {
        let held = |idle: bool| {
            translate(&event(json!({"hookEventName": "Stop", "fullyIdle": idle})))
                .and_then(|(_, payload)| payload.get("background_tasks").cloned())
        };
        assert!(held(false).is_some());
        assert_eq!(held(true), None);
    }

    #[test]
    fn child_conversation_is_work_of_the_root_session() {
        let child = |fields: Value| {
            let mut fields = fields;
            fields["conversationId"] = json!("k2");
            translate(&event(fields))
        };
        let (name, payload) = child(json!({"hookEventName": "PreInvocation", "invocationNum": 0}))
            .unwrap_or_default();
        assert_eq!(name, "PostToolUse");
        assert_eq!(payload.get("session_id"), Some(&json!("c1")));
        assert_eq!(payload.get("agent_id"), Some(&json!("k2")));
        assert_eq!(payload.get("transcript_path"), None);
        assert!(child(json!({"hookEventName": "Stop"})).is_none());
    }

    #[test]
    fn last_reply_is_from_this_turn() {
        let dir = std::env::temp_dir().join(format!("disp-agy-{}", std::process::id()));
        assert!(fs::create_dir_all(&dir).is_ok());
        let path = dir.join("transcript_full.jsonl");
        let lines = [
            r#"{"step_index":0,"type":"USER_INPUT","content":"one"}"#,
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","content":"first answer"}"#,
            r#"{"step_index":2,"type":"USER_INPUT","content":"two"}"#,
            r#"{"step_index":3,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"run_command"}]}"#,
            r#"{"step_index":4,"type":"GENERIC","content":"Command exited with code 0."}"#,
            r#"{"step_index":5,"type":"PLANNER_RESPONSE","content":"done\n"}"#,
        ];
        assert!(fs::write(&path, lines.join("\n") + "\n").is_ok());
        assert_eq!(last_reply(&path), Some("done".to_string()));
        assert!(fs::write(&path, lines[..4].join("\n") + "\n").is_ok());
        assert_eq!(last_reply(&path), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_is_known_by_its_transcript_folder() {
        assert_eq!(
            app_place("/h/.gemini/antigravity-cli/brain/c1/t.jsonl"),
            None
        );
        assert_eq!(
            app_place("/h/.gemini/antigravity/brain/c1/t.jsonl"),
            Some("antigravity")
        );
        assert_eq!(
            app_place("/h/.gemini/antigravity-ide/brain/c1/t.jsonl"),
            Some("antigravity")
        );
        assert_eq!(app_place(""), None);
    }
}
