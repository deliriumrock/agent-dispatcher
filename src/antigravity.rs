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
//! - `Stop` ends it, and `terminationReason` says how: `USER_CANCELED` is an interrupt;
//!   `ERROR` and the limits (`MAX_INVOCATIONS`, `MAX_FORCED_INVOCATIONS`,
//!   `MAX_TOKEN_BUDGET_EXCEEDED`) are a failure with the reason. With `fullyIdle` false
//!   the agent still has background work (a subagent, a command), so the turn is held
//!   like a Claude Code turn that waits for its own background work; the sweep ends the
//!   hold when the session stays silent (`crate::agents`).
//!
//! agy reports neither a permission request nor the end of the session, and an Esc in
//! the middle of a turn sends no `Stop`. The sweep reads the pane of a working session
//! instead: a question with numbered answers at its bottom ([`choice`]) means agy waits
//! for you. The hook records the `agy` process, and the sweep closes the session once
//! that process is gone.
//!
//! A hook may not fail or print anything on `PreToolUse`: agy reads a failure or `{}` as
//! a refusal and does not run the tool. `disp install agy` leaves that event out and
//! writes a command that always succeeds and prints nothing.
//!
//! Subagents run as conversations of their own under `rootConversationId`. Their events
//! belong to the root session as the work of a child (`agent_id`), and their own turn
//! ends do not end the turn of the session. The session lists them among its agents
//! ([`note_agents`]), so their work is seen under its row and keeps a held turn going.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::model::{Session, SubAgent};
use crate::observe::tail_lines;
use crate::text::{clip, oneline, value_text};
use crate::tr;

/// The agent name the dispatcher uses for Antigravity CLI: its command.
pub const AGENT: &str = "agy";

/// How many bytes from the end of the transcript to read for the last answer.
const TRANSCRIPT_TAIL: u64 = 512 * 1024;
/// How many finished subagents of a session to remember.
const KEEP_CHILDREN: usize = 20;

/// An event of agy in the shape the hook reads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Event {
    /// The event name of the other agents: `UserPromptSubmit`, `PostToolUse`, `Stop`, ….
    pub name: String,
    /// The payload with the field names of the other agents.
    pub payload: Map<String, Value>,
    /// The app that runs the session, by the folder of the transcript ([`app_place`]).
    /// A subagent writes its transcript next to the one of its root, so its event tells
    /// the app as well.
    pub app: Option<&'static str>,
    /// Whether the event comes from a subagent rather than the session itself.
    pub child: bool,
    /// The conversation of the subagent; empty for an event of the session itself.
    pub child_id: String,
    /// What the subagent was asked: its `lastUserInput`.
    pub child_task: String,
    /// The transcript of the subagent, as its event names it.
    pub child_transcript: String,
    /// Whether the event starts a new turn of the subagent: its first model call.
    pub child_turn: bool,
}

/// The event the hook reads, made from an event of agy. `None`: the event means
/// nothing to the dispatcher.
pub fn translate(raw: &Map<String, Value>) -> Option<Event> {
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
        // A subagent that leaves work in the background is still at work.
        "Stop" if child && raw.get("fullyIdle") == Some(&Value::Bool(false)) => "PostToolUse",
        "Stop" if child => "SubagentStop",
        "Stop" => match text("terminationReason").as_str() {
            "USER_CANCELED" => "Interrupt",
            reason if failure(reason, &text("error")).is_some() => {
                let error = failure(reason, &text("error")).unwrap_or_default();
                payload.insert("error".to_string(), json!(error));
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
    Some(Event {
        name: name.to_string(),
        payload,
        app: app_place(&transcript),
        child,
        child_id: if child { conversation } else { String::new() },
        child_task: if child {
            text("lastUserInput")
        } else {
            String::new()
        },
        child_transcript: if child { transcript } else { String::new() },
        child_turn: child && event == "PreInvocation" && number(raw, "invocationNum") == 0,
    })
}

/// Keeps the agents of the session up to date with `event`.
///
/// A subagent is listed as working until its own `Stop`, with the time of its last event.
/// A turn of the session that ends with nothing left in the background (`fullyIdle`), fails
/// or is cancelled ends the work of its subagents: agy may not report each of them. A
/// subagent that still sends events is working again. A new turn starts the list afresh,
/// keeping only the subagents still at work, as the other agents list those of the
/// current turn; past `KEEP_CHILDREN` finished ones, the earliest go.
pub fn note_agents(state: &mut Session, event: &Event, now: i64) {
    if !event.child {
        let idle = match event.name.as_str() {
            "Stop" => !event.payload.contains_key("background_tasks"),
            "StopFailure" | "Interrupt" => true,
            "UserPromptSubmit" => {
                state.agents.retain(|agent| agent.running);
                false
            }
            _ => false,
        };
        if idle {
            children_ended(state);
        }
        return;
    }
    if event.child_id.is_empty() {
        return;
    }
    let running = event.name != "SubagentStop";
    let task = clip(&oneline(&event.child_task), 80);
    let transcript = Some(event.child_transcript.clone()).filter(|path| !path.is_empty());
    match state
        .agents
        .iter_mut()
        .find(|agent| agent.id == event.child_id)
    {
        Some(agent) => {
            if event.child_turn || (running && !agent.running) {
                // A new turn of the subagent, or a finished one at work again, has a new
                // task: its time starts anew.
                agent.started = now;
                if !task.is_empty() {
                    agent.what = task;
                }
            } else if agent.what.is_empty() {
                agent.what = task;
            }
            agent.running = running;
            agent.updated = now;
            if transcript.is_some() {
                agent.transcript = transcript;
            }
        }
        None => state.agents.push(SubAgent {
            id: event.child_id.clone(),
            what: task,
            background: true,
            running,
            started: now,
            updated: now,
            transcript,
            ..SubAgent::default()
        }),
    }
    let finished = state.agents.iter().filter(|agent| !agent.running).count();
    let mut extra = finished.saturating_sub(KEEP_CHILDREN);
    state.agents.retain(|agent| {
        let drop = !agent.running && extra > 0;
        if drop {
            extra -= 1;
        }
        !drop
    });
}

/// Marks every subagent of the session as no longer working: the session is idle, its
/// held turn is over or it has ended.
pub fn children_ended(state: &mut Session) {
    for agent in state.agents.iter_mut().filter(|agent| agent.running) {
        agent.running = false;
    }
}

/// The transcript of subagent `child` of the session `root` whose transcript is
/// `transcript`, for a subagent whose events have not named its own. agy keeps every
/// conversation in a folder named after it (`brain/<conversation>/…`), the subagents'
/// next to the root's.
pub fn sibling_transcript(transcript: &str, root: &str, child: &str) -> Option<PathBuf> {
    let marker = format!("/{root}/");
    let at = transcript.find(&marker)?;
    let mut path = transcript[..at].to_string();
    path.push('/');
    path.push_str(child);
    path.push('/');
    path.push_str(&transcript[at + marker.len()..]);
    Some(PathBuf::from(path))
}

/// Why a turn that ended with `reason` failed; `None` when it did not. An error text
/// makes any end but a cancel a failure; a limit is one even without a text.
fn failure(reason: &str, error: &str) -> Option<String> {
    if !error.trim().is_empty() {
        return Some(readable_error(error));
    }
    Some(match reason {
        "ERROR" => tr!("error", "ошибка", "помилка"),
        "MAX_INVOCATIONS" => tr!(
            "model call limit reached",
            "достигнут предел вызовов модели",
            "досягнуто межі викликів моделі"
        ),
        "MAX_FORCED_INVOCATIONS" => tr!(
            "limit of forced continuations reached",
            "достигнут предел принудительных продолжений",
            "досягнуто межі примусових продовжень"
        ),
        "MAX_TOKEN_BUDGET_EXCEEDED" => tr!(
            "token budget exceeded",
            "превышен бюджет токенов",
            "перевищено бюджет токенів"
        ),
        _ => return None,
    })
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

/// A question with numbered answers that a program shows at the bottom of its pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    /// The line above the answers, such as "Allow creation of this file?"; empty if the
    /// answers start the screen.
    pub question: String,
    /// The first line of every answer, without its number: "Yes, allow creation". Two
    /// or more.
    pub answers: Vec<String>,
    /// The number of the selected answer, the one Enter gives.
    pub selected: usize,
    /// What tells this question from another with the same words: a digest of the block
    /// the question stands in, from the heading above the nearest horizontal rule down to
    /// the last answer and the lines it wraps onto, so the file it asks about and its
    /// preview too. Lines are taken as drawn, spaces inside them included: they can
    /// matter, as the indent of a line in a diff or two spaces in a file name do. The
    /// mark of the selected answer is left out, so a cursor moved to another answer
    /// leaves the key as it is. A pane drawn anew at another width gives another key:
    /// the question is taken anew, and a "yes" to it as shown before is refused.
    pub key: String,
}

impl Choice {
    /// What a session shows while it waits on this question: the question, or its
    /// answers when there is no question line, on one line of at most 80 characters.
    /// Only the agent's own words go into it, so processes that speak different
    /// languages (`DISP_LANG`) agree on it.
    pub fn detail(&self) -> String {
        let text = if self.question.is_empty() {
            self.answers.join(" / ")
        } else {
            self.question.clone()
        };
        clip(&oneline(&text), 80)
    }
}

/// Marks that terminal programs draw before the selected answer of a menu.
const CURSORS: [char; 7] = ['>', '❯', '›', '▶', '▸', '→', '➜'];
/// Borders a program may draw at the sides of a menu.
const BORDERS: [char; 3] = ['│', '┃', '║'];
/// Characters a horizontal rule is drawn with, as around the prompt box of agy.
const RULES: [char; 3] = ['─', '━', '═'];
/// How many lines with text may follow the last answer: hints on the keys, a status
/// line, the bottom of a box. Blank lines between them do not count.
const AFTER_ANSWERS: usize = 4;
/// How many more lines a long answer may wrap onto.
const ANSWER_LINES: usize = 3;

/// A line of a pane without the borders at its sides: its text and how far that text is
/// indented.
struct Line<'a> {
    text: &'a str,
    indent: usize,
}

/// An answer line of a menu: `1. Yes`, `> 2) No`.
struct Answer<'a> {
    number: usize,
    selected: bool,
    /// The column of its number: a line indented further is the answer wrapped.
    column: usize,
    text: &'a str,
}

/// Finds a question with numbered answers at the bottom of `screen`, the text of a pane.
///
/// The answers are numbered from 1 with no gap, there are two or more of them, and
/// exactly one is marked as selected (`> 1. Yes`). An answer may wrap onto lines
/// indented past its number. Below the last one only a few lines of hints may follow,
/// and no part of the prompt box, which agy hides while it asks. A numbered list in a
/// reply has no selected item, and your own request is echoed as `> 1. …` above the
/// prompt box, so neither is taken for a question.
pub fn choice(screen: &str) -> Option<Choice> {
    let lines: Vec<Line> = screen.lines().map(unboxed).collect();
    let end = lines.iter().rposition(|line| !line.text.is_empty())? + 1;
    let lines = &lines[..end];
    let last = lines.iter().rposition(|line| answer(line).is_some())?;
    let tail = answer(&lines[last])?;
    if tail.number < 2 {
        return None;
    }
    let wrapped = lines[last + 1..]
        .iter()
        .take_while(|line| !line.text.is_empty() && line.indent > tail.column)
        .count();
    let footer: Vec<&str> = lines[last + 1 + wrapped..]
        .iter()
        .map(|line| line.text)
        .filter(|text| !text.is_empty())
        .collect();
    if wrapped > ANSWER_LINES
        || footer.len() > AFTER_ANSWERS
        || footer.iter().any(|text| prompt_box(text))
    {
        return None;
    }
    let mut answers = vec![tail.text.to_string()];
    let mut selected = usize::from(tail.selected);
    let mut chosen = if tail.selected { tail.number } else { 0 };
    let mut expected = tail.number;
    // Lines an answer above the last wraps onto.
    let mut between = 0;
    let mut first = last;
    while expected > 1 {
        first = first.checked_sub(1)?;
        let line = &lines[first];
        match answer(line) {
            Some(above) if above.number + 1 == expected => {
                selected += usize::from(above.selected);
                if above.selected {
                    chosen = above.number;
                }
                expected = above.number;
                between = 0;
                answers.push(above.text.to_string());
            }
            Some(_) => return None,
            None if line.text.is_empty() || between == ANSWER_LINES => return None,
            None => between += 1,
        }
    }
    if selected != 1 {
        return None;
    }
    answers.reverse();
    let question = lines[..first]
        .iter()
        .rev()
        .find(|line| !line.text.is_empty())
        .map_or_else(String::new, |line| line.text.to_string());
    // The block ends with the last answer and the lines it wraps onto.
    let key = block_key(&lines[..last + 1 + wrapped], first);
    Some(Choice {
        question,
        answers,
        selected: chosen,
        key,
    })
}

/// The digest of the question block that ends `lines` and whose first answer is at
/// `first` (see `Choice::key`): from the line above the nearest horizontal rule above
/// the answers, or from the top of the screen without one. Every line is taken as drawn,
/// its indent and the spaces inside it included. Left out are blank lines and rules,
/// which only lay the block out, and on an answer line the mark of the selected answer
/// with the indent it shifts.
fn block_key(lines: &[Line], first: usize) -> String {
    let rule = lines[..first].iter().rposition(|line| is_rule(line.text));
    let start = rule.map_or(0, |at| at.saturating_sub(1));
    let drawn: Vec<String> = lines[start..]
        .iter()
        .filter(|line| !line.text.is_empty() && !is_rule(line.text))
        .map(|line| match answer(line) {
            Some(answer) => {
                let at = line.text.len() - answer.text.len();
                let number = line.text[..at]
                    .trim_start_matches(|ch: char| CURSORS.contains(&ch))
                    .trim();
                format!("{number} {}", answer.text)
            }
            None => format!("{}{}", " ".repeat(line.indent), line.text),
        })
        .collect();
    // FNV-1a: the same in every build, unlike the hasher of the standard library.
    let digest = drawn
        .join("\n")
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
    format!("{digest:016x}")
}

/// A horizontal rule: three or more rule characters and nothing else.
fn is_rule(text: &str) -> bool {
    text.chars().count() >= 3 && text.chars().all(|ch| RULES.contains(&ch))
}

/// A line of a pane without the borders of a box at its sides and without trailing
/// spaces; the indent is counted after the left border.
fn unboxed(raw: &str) -> Line<'_> {
    let trimmed = raw
        .trim_end()
        .trim_end_matches(|ch: char| BORDERS.contains(&ch))
        .trim_end();
    let inner = trimmed
        .trim_start()
        .strip_prefix(|ch: char| BORDERS.contains(&ch))
        .unwrap_or(trimmed);
    let text = inner.trim_start();
    Line {
        text,
        indent: inner.chars().count() - text.chars().count(),
    }
}

/// A line of the prompt box: a horizontal rule, or the prompt mark alone.
fn prompt_box(text: &str) -> bool {
    let prompt = text.chars().count() == 1 && text.chars().all(|ch| CURSORS.contains(&ch));
    is_rule(text) || prompt
}

/// The answer on `line`; `None` for any other line.
fn answer<'a>(line: &Line<'a>) -> Option<Answer<'a>> {
    let (selected, rest) = match line.text.chars().next() {
        Some(mark) if CURSORS.contains(&mark) => (true, line.text[mark.len_utf8()..].trim_start()),
        _ => (false, line.text),
    };
    let column = line.indent + line.text.chars().count() - rest.chars().count();
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 || digits > 2 {
        return None;
    }
    let number: usize = rest[..digits].parse().ok()?;
    let after = &rest[digits..];
    let text = after
        .strip_prefix('.')
        .or_else(|| after.strip_prefix(')'))?;
    let starts_with_space = text.starts_with(' ');
    let text = text.trim();
    (number > 0 && starts_with_space && !text.is_empty()).then_some(Answer {
        number,
        selected,
        column,
        text,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// The bottom of the pane of agy asking whether it may create a file.
    const ASKS: &str = "\
Create file
───────────────────────────────────────────────────
/home/user/project/_docs/review.md
    1  +  # Review
  … 124 more lines (f for full diff)

Allow creation of this file?
> 1. Yes, allow creation
  2. No, deny creation



  ↑/↓ Navigate · f full diff


esc to cancel                             Orchestrator · Gemini 4 Carbon · high


";

    #[test]
    fn a_question_with_a_selected_answer_is_a_choice() {
        assert_eq!(
            choice_parts(choice(ASKS)),
            Some((
                "Allow creation of this file?".to_string(),
                texts(&["Yes, allow creation", "No, deny creation"]),
                1
            ))
        );
        // The cursor may be on another answer, a long answer may wrap, and a box may
        // frame the menu.
        let wrapped = "\
│ Run this command?                                  │
│   1. Yes                                           │
│ ❯ 2. Yes, and do not ask again for commands that   │
│      start with `cargo test`                       │
│   3) No, and tell agy what to do differently        │
╰────────────────────────────────────────────────────╯
";
        assert_eq!(
            choice_parts(choice(wrapped)),
            Some((
                "Run this command?".to_string(),
                texts(&[
                    "Yes",
                    "Yes, and do not ask again for commands that",
                    "No, and tell agy what to do differently",
                ]),
                2
            ))
        );
        // The last answer wraps too, in a narrow pane, above the bottom of the box and
        // two hints.
        let narrow = "\
╭──────────────────────╮
│ Run `make release`?  │
│ ❯ 1. Yes             │
│   2. No, and tell    │
│      agy what to do  │
│      differently     │
╰──────────────────────╯
  ↑/↓ to navigate
  esc to cancel
";
        assert_eq!(
            choice(narrow).map(|choice| choice.answers),
            Some(texts(&["Yes", "No, and tell"]))
        );
        // Without a question line the answers stand for it.
        let bare = Choice {
            question: String::new(),
            answers: texts(&["Yes", "No"]),
            selected: 1,
            key: String::new(),
        };
        assert_eq!(bare.detail(), "Yes / No");
    }

    fn texts(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|line| (*line).to_string()).collect()
    }

    /// The question line, the answers and the number of the selected one.
    fn choice_parts(choice: Option<Choice>) -> Option<(String, Vec<String>, usize)> {
        choice.map(|choice| (choice.question, choice.answers, choice.selected))
    }

    #[test]
    fn the_key_tells_requests_with_the_same_words_apart() {
        let key = |screen: &str| choice(screen).map(|choice| choice.key);
        let asks = key(ASKS);
        assert!(asks.as_ref().is_some_and(|key| key.len() == 16));
        // Another file under the same heading and question: another request.
        let other = ASKS.replace("_docs/review.md", "config/release.toml");
        assert_ne!(key(&other), asks);
        assert_eq!(
            choice(&other).map(|choice| choice.detail()),
            choice(ASKS).map(|choice| choice.detail())
        );
        // Other answers make another request too.
        assert_ne!(key(&ASKS.replace("deny creation", "deny it")), asks);
        // The cursor moved to another answer, a rule drawn shorter, the conversation
        // above the heading: the same request.
        let moved = ASKS
            .replace("> 1. Yes, allow creation", "  1. Yes, allow creation")
            .replace("  2. No, deny creation", "> 2. No, deny creation");
        assert_eq!(choice(&moved).map(|choice| choice.selected), Some(2));
        assert_eq!(key(&moved), asks);
        assert_eq!(key(&ASKS.replace(&"─".repeat(51), &"─".repeat(20))), asks);
        // Spaces inside a line can change what is done: the indent of a line in a diff,
        // two spaces in a file name.
        assert_ne!(
            key(&ASKS.replace("    1  +  # Review", "    1  +      # Review")),
            asks
        );
        assert_ne!(
            key(&ASKS.replace("_docs/review.md", "_docs/review  .md")),
            asks
        );
        // A preview wrapped anew may say something else: another request.
        assert_ne!(
            key(&ASKS.replace(
                "  … 124 more lines (f for full diff)",
                "  … 124 more lines (f\n  for full diff)"
            )),
            asks
        );
        // Every line the last answer wraps onto counts.
        let wrapping = |rest: &str| {
            key(&format!(
                "Run `make release`?\n❯ 1. Yes\n  2. No, and tell\n     agy what to do\n     {rest}\n  esc to cancel\n"
            ))
        };
        assert_ne!(wrapping("differently"), wrapping("otherwise"));
        assert_eq!(key(&format!("Earlier reply\n\n{ASKS}")), asks);
    }

    #[test]
    fn the_language_of_the_question_does_not_matter() {
        // Only the numbers and the mark of the selected answer are read, never the words.
        let russian = "Разрешить создать этот файл?\n› 1. Да, создать\n  2. Нет, отказать\n";
        let ukrainian = "Дозволити запуск команди?\n  1. Так\n▶ 2. Ні, і поясню чому\n";
        let japanese = "このファイルを作成しますか？\n❯ 1. はい\n  2. いいえ\n  3. 常に許可\n";
        assert_eq!(
            [russian, ukrainian, japanese].map(|screen| choice_parts(choice(screen))),
            [
                Some((
                    "Разрешить создать этот файл?".to_string(),
                    texts(&["Да, создать", "Нет, отказать"]),
                    1
                )),
                Some((
                    "Дозволити запуск команди?".to_string(),
                    texts(&["Так", "Ні, і поясню чому"]),
                    2
                )),
                Some((
                    "このファイルを作成しますか？".to_string(),
                    texts(&["はい", "いいえ", "常に許可"]),
                    1
                )),
            ]
        );
    }

    #[test]
    fn lists_that_are_not_questions_are_left_alone() {
        // A numbered list in a reply: nothing is selected.
        let reply = "Found two issues:\n1. The cache leaks\n2. The lock is held too long\n";
        assert_eq!(choice(reply), None);
        // A question above the prompt line and the reply that followed it.
        let answered = format!("{ASKS}\nCreated the file.\nWhat next?\n\n\n\n> \n");
        assert_eq!(choice(&answered), None);
        // One answer, a gap in the numbers, a menu that does not start at 1, two
        // selected answers, a blank line inside the menu.
        for menu in [
            "Continue?\n> 1. Yes\n",
            "Pick one\n> 1. A\n  3. C\n",
            "Pick one\n> 2. B\n  3. C\n",
            "Pick one\n> 1. A\n> 2. B\n",
            "Pick one\n> 1. A\n\n  2. B\n",
            "Version\n> 1.5 is out\n  2. B\n",
        ] {
            assert_eq!(choice(menu), None, "{menu}");
        }
        assert_eq!(choice(""), None);
        // A request of yours written as a list, echoed while agy starts on it.
        let request = "\
> 1. Fix the cache
  2. Shorten the lock
───────────────────────────────────
>
───────────────────────────────────
esc to cancel                    Orchestrator · Gemini 4 Carbon · high
";
        assert_eq!(choice(request), None);
    }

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

    /// The name and payload of a translated event; empty when it is dropped.
    fn parts(fields: Value) -> (String, Map<String, Value>) {
        translate(&event(fields))
            .map(|event| (event.name, event.payload))
            .unwrap_or_default()
    }

    fn event_name(fields: Value) -> String {
        parts(fields).0
    }

    #[test]
    fn first_model_call_starts_the_turn() {
        let (name, payload) = parts(json!({"hookEventName": "PreInvocation", "invocationNum": 0}));
        assert_eq!(name, "UserPromptSubmit");
        assert_eq!(payload.get("prompt"), Some(&json!("fix the test")));
        assert_eq!(payload.get("session_id"), Some(&json!("c1")));
        assert_eq!(payload.get("cwd"), Some(&json!("/w")));
        assert_eq!(
            event_name(json!({"hookEventName": "PreInvocation"})),
            "UserPromptSubmit"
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
            assert_eq!(event_name(fields), "PostToolUse");
        }
        assert_eq!(
            event_name(json!({"hookEventName": "SessionStart"})),
            "SessionStart"
        );
        assert!(translate(&event(json!({"hookEventName": "Whatever"}))).is_none());
    }

    #[test]
    fn turn_end_says_how_it_ended() {
        let stop =
            |reason: &str| parts(json!({"hookEventName": "Stop", "terminationReason": reason}));
        assert_eq!(stop("NO_TOOL_CALL").0, "Stop");
        assert_eq!(stop("TERMINAL_STEP_TYPE").0, "Stop");
        assert_eq!(stop("USER_CANCELED").0, "Interrupt");
        let (name, payload) = parts(json!({
            "hookEventName": "Stop",
            "terminationReason": "ERROR",
            "error": "generating and executing: transport error (ResourceExhausted, HTTP 429): \
                      Individual quota reached. Resets in 4h44m3s.: RESOURCE_EXHAUSTED (code 429)",
        }));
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
    fn a_limit_is_a_failure_with_its_reason() {
        for reason in [
            "MAX_INVOCATIONS",
            "MAX_FORCED_INVOCATIONS",
            "MAX_TOKEN_BUDGET_EXCEEDED",
            "ERROR",
        ] {
            let (name, payload) = parts(json!({
                "hookEventName": "Stop",
                "terminationReason": reason,
                "fullyIdle": true,
            }));
            assert_eq!(name, "StopFailure", "{reason}");
            let error = payload.get("error").map(value_text).unwrap_or_default();
            assert!(!error.is_empty(), "{reason}");
        }
        // An error text fails even an end that names no failure.
        let (name, payload) = parts(json!({
            "hookEventName": "Stop",
            "terminationReason": "NO_TOOL_CALL",
            "error": "model returned nothing.",
        }));
        assert_eq!(name, "StopFailure");
        assert_eq!(
            payload.get("error"),
            Some(&json!("model returned nothing."))
        );
    }

    #[test]
    fn background_work_holds_the_turn() {
        let held = |idle: bool| {
            parts(json!({"hookEventName": "Stop", "fullyIdle": idle}))
                .1
                .get("background_tasks")
                .cloned()
        };
        assert!(held(false).is_some());
        assert_eq!(held(true), None);
    }

    #[test]
    fn child_conversation_is_work_of_the_root_session() {
        let child = |fields: Value| {
            let mut fields = fields;
            fields["conversationId"] = json!("k2");
            fields["transcriptPath"] = json!("/h/.gemini/antigravity/brain/k2/t.jsonl");
            translate(&event(fields))
        };
        let found = child(json!({"hookEventName": "PreInvocation", "invocationNum": 0}))
            .unwrap_or_default();
        assert_eq!(found.name, "PostToolUse");
        assert!(found.child);
        assert_eq!(found.payload.get("session_id"), Some(&json!("c1")));
        assert_eq!(found.payload.get("agent_id"), Some(&json!("k2")));
        assert_eq!(found.payload.get("transcript_path"), None);
        // The transcript of the child is not the session's, yet it tells the app.
        assert_eq!(found.app, Some("antigravity"));
        assert_eq!(found.child_id, "k2");
        assert_eq!(found.child_task, "fix the test");
        // A subagent that leaves work in the background goes on working.
        let held = json!({"hookEventName": "Stop", "fullyIdle": false});
        assert_eq!(
            child(held).map(|event| event.name),
            Some("PostToolUse".to_string())
        );
        assert_eq!(
            child(json!({"hookEventName": "Stop"})).map(|event| event.name),
            Some("SubagentStop".to_string())
        );
        let own = translate(&event(json!({"hookEventName": "PostToolUse"}))).unwrap_or_default();
        assert!(!own.child);
        assert_eq!(own.app, None);
    }

    #[test]
    fn subagents_are_listed_with_the_session() {
        let child = |name: &str, id: &str| Event {
            name: name.to_string(),
            child: true,
            child_id: id.to_string(),
            child_task: "audit the styles".to_string(),
            ..Event::default()
        };
        let mut state = Session::default();
        note_agents(&mut state, &child("PostToolUse", "k1"), 100);
        note_agents(&mut state, &child("PostToolUse", "k1"), 160);
        assert_eq!(state.agents.len(), 1);
        let agent = &state.agents[0];
        assert_eq!(
            (
                agent.running,
                agent.started,
                agent.updated,
                agent.what.as_str()
            ),
            (true, 100, 160, "audit the styles")
        );
        note_agents(&mut state, &child("SubagentStop", "k1"), 200);
        assert!(!state.agents[0].running);
        // An event of the session itself lists nothing.
        note_agents(&mut state, &Event::default(), 210);
        assert_eq!(state.agents.len(), 1);
        for n in 0..30 {
            note_agents(
                &mut state,
                &child("SubagentStop", &format!("d{n}")),
                300 + n,
            );
        }
        assert_eq!(state.agents.len(), KEEP_CHILDREN);
    }

    #[test]
    fn an_idle_session_has_no_working_subagents() {
        let event = |name: &str, child: bool, payload: Value| Event {
            name: name.to_string(),
            payload: payload.as_object().cloned().unwrap_or_default(),
            child,
            child_id: if child {
                "k1".to_string()
            } else {
                String::new()
            },
            ..Event::default()
        };
        let running = |state: &Session| state.agents.iter().filter(|a| a.running).count();
        let mut state = Session::default();
        note_agents(&mut state, &event("PostToolUse", true, json!({})), 100);
        // A turn that leaves work in the background keeps its subagents working.
        let held = json!({"background_tasks": [{"type": "background"}]});
        note_agents(&mut state, &event("Stop", false, held), 110);
        assert_eq!(running(&state), 1);
        note_agents(&mut state, &event("Stop", false, json!({})), 120);
        assert_eq!(running(&state), 0);
        note_agents(&mut state, &event("PostToolUse", true, json!({})), 130);
        assert_eq!(running(&state), 1);
        note_agents(&mut state, &event("Interrupt", false, json!({})), 140);
        assert_eq!(running(&state), 0);
        // A new turn lists only the subagents still at work.
        note_agents(&mut state, &event("PostToolUse", true, json!({})), 150);
        let mut other = event("PostToolUse", true, json!({}));
        other.child_id = "k2".to_string();
        note_agents(&mut state, &other, 150);
        other.name = "SubagentStop".to_string();
        note_agents(&mut state, &other, 160);
        note_agents(
            &mut state,
            &event("UserPromptSubmit", false, json!({})),
            170,
        );
        let ids: Vec<&str> = state.agents.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["k1"]);
    }

    #[test]
    fn a_subagent_at_work_again_shows_its_new_task() {
        let child = |name: &str, task: &str, transcript: &str| Event {
            name: name.to_string(),
            child: true,
            child_id: "k1".to_string(),
            child_task: task.to_string(),
            child_transcript: transcript.to_string(),
            ..Event::default()
        };
        let mut state = Session::default();
        note_agents(
            &mut state,
            &child("PostToolUse", "audit CSS", "/b/k1/t.jsonl"),
            100,
        );
        note_agents(&mut state, &child("SubagentStop", "audit CSS", ""), 200);
        note_agents(
            &mut state,
            &child("PostToolUse", "test deployment", ""),
            3800,
        );
        let agent = &state.agents[0];
        assert_eq!(
            (agent.what.as_str(), agent.started, agent.running),
            ("test deployment", 3800, true)
        );
        // The transcript its events named stays known.
        assert_eq!(agent.transcript.as_deref(), Some("/b/k1/t.jsonl"));
        // Given another task while its background work goes on: the new task shows.
        let mut next = child("PostToolUse", "write the changelog", "");
        next.child_turn = true;
        note_agents(&mut state, &next, 3900);
        let agent = &state.agents[0];
        assert_eq!(
            (agent.what.as_str(), agent.started, agent.running),
            ("write the changelog", 3900, true)
        );
    }

    #[test]
    fn sibling_transcript_lies_next_to_the_root_one() {
        let root =
            "/h/.gemini/antigravity-cli/brain/c1/.system_generated/logs/transcript_full.jsonl";
        assert_eq!(
            sibling_transcript(root, "c1", "k2"),
            Some(PathBuf::from(
                "/h/.gemini/antigravity-cli/brain/k2/.system_generated/logs/transcript_full.jsonl"
            ))
        );
        assert_eq!(sibling_transcript("/elsewhere/t.jsonl", "c1", "k2"), None);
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
