//! Claude Code sessions sent to the background.
//!
//! When a session is sent to the background, Claude Code continues the conversation in a new
//! background session, and the old one sends neither Stop nor SessionEnd. Its transcript only
//! gets `continued-in` appended as the last entry (see `detect::claude_continued_in`). The
//! process of the old session stays alive and now shows the background one, so otherwise the
//! old session would hang in the list as working, and later as "stuck".
//!
//! When this entry appears relative to the events of the new session is not defined, so it
//! is looked for not by the hooks but by those that show the list: every sweep
//! (`observe::sync`) looks through the ends of the transcripts of open Claude Code sessions.
//! A transcript that has not changed since the last look is not read a second time.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use crate::config;
use crate::detect;
use crate::model::Session;
use crate::store::{self, Store};

/// Transcripts that showed no handover at the last look: their modification time and size
/// at that time.
static UNCHANGED: Mutex<Option<HashMap<PathBuf, (SystemTime, u64)>>> = Mutex::new(None);

/// Closes the open Claude Code sessions whose conversation continues in another session,
/// and removes them from the list: the same work shows in the row of the new one.
pub fn sweep(store: &Store) {
    sweep_at(store, config::now());
}

fn sweep_at(store: &Store, now: i64) {
    for (file, session) in store.all() {
        let handed = watched(&session).is_some_and(|transcript| handed_over(Path::new(transcript)));
        if handed {
            close(store, &file, &session, now);
        }
    }
}

/// Closes the session from the file `file` in which the sweep saw the conversation handed
/// over, if that is still so. While the sweep waited for the lock, the hook may have written
/// a new turn of the session, and Claude Code may have appended it to the transcript: then
/// the session goes on and must not be closed. So under the lock the session record is
/// compared with the one the sweep saw, and the end of the transcript is read again. Returns
/// whether the session was closed.
fn close(store: &Store, file: &Path, seen: &Session, now: i64) -> bool {
    let Ok(_lock) = store.lock() else {
        return false;
    };
    let Some(fresh) = store::read_session(file) else {
        return false;
    };
    let unchanged = fresh.updated == seen.updated && fresh.status == seen.status;
    let still = watched(&fresh)
        .is_some_and(|transcript| detect::claude_continued_in(Path::new(transcript)).is_some());
    // If the write fails, the next sweep tries again.
    unchanged && still && store::write_session(file, &hand_over(fresh, now)).is_ok()
}

/// Whether the conversation of the session goes on in another one, by the end of its
/// transcript as it is at this moment.
///
/// The record may not say so yet, as it is closed only by the next sweep, or not at all:
/// the sweep leaves a session alone that a person has accepted.
pub fn moved(session: &Session) -> bool {
    successor(session).is_some()
}

/// The identifier of the session in which the conversation of `session` goes on, as the end of
/// its transcript tells.
pub fn successor(session: &Session) -> Option<String> {
    detect::claude_continued_in(Path::new(transcript(session)?))
}

/// The transcript of a Claude Code session in the list, which the sweep looks through.
fn watched(session: &Session) -> Option<&str> {
    if session.ended || session.accepted {
        return None;
    }
    transcript(session)
}

/// The transcript of a Claude Code session on this machine, if the hook reported it.
fn transcript(session: &Session) -> Option<&str> {
    if session.agent != "claude" || session.container.is_some() {
        return None;
    }
    session
        .transcript
        .as_deref()
        .filter(|path| !path.is_empty())
}

/// Whether the transcript ends with the conversation handed over to another session.
fn handed_over(transcript: &Path) -> bool {
    let stamp = store::file_stamp(transcript);
    let Ok(mut unchanged) = UNCHANGED.lock() else {
        return detect::claude_continued_in(transcript).is_some();
    };
    let unchanged = unchanged.get_or_insert_with(HashMap::new);
    if stamp.is_some() && unchanged.get(transcript) == stamp.as_ref() {
        return false;
    }
    let found = detect::claude_continued_in(transcript).is_some();
    match stamp {
        Some(stamp) if !found => {
            unchanged.insert(transcript.to_path_buf(), stamp);
        }
        _ => {
            unchanged.remove(transcript);
        }
    }
    found
}

/// The old session, whose conversation continues in another one: closed and removed from
/// the list.
fn hand_over(mut session: Session, now: i64) -> Session {
    session.ended = true;
    session.end_reason = Some("continued".to_string());
    session.accepted = true;
    session.accepted_at = Some(now);
    session.updated = now;
    session
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::config::Paths;
    use crate::model::Status;

    /// A store and transcripts in a temporary directory.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("disp-handover-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            assert!(fs::create_dir_all(&dir).is_ok());
            Scratch(dir)
        }

        fn store(&self) -> Store {
            let state_dir = self.0.join("state");
            let store = Store::new(Paths {
                sessions: state_dir.join("sessions"),
                state_dir,
                conf_file: self.0.join("env"),
            });
            assert!(store.ensure_dirs().is_ok());
            store
        }

        /// A Claude Code session with the transcript `<sid>.jsonl` made of the lines `lines`.
        fn session(&self, store: &Store, sid: &str, lines: &[&str]) -> Session {
            let transcript = self.0.join(format!("{sid}.jsonl"));
            assert!(fs::write(&transcript, lines.join("\n") + "\n").is_ok());
            let session = Session {
                agent: "claude".to_string(),
                session_id: sid.to_string(),
                status: Status::Working,
                transcript: Some(transcript.to_string_lossy().into_owned()),
                ..Session::default()
            };
            assert!(store::write_session(&store.session_file("claude", sid), &session).is_ok());
            session
        }

        fn append(&self, sid: &str, line: &str) {
            let transcript = self.0.join(format!("{sid}.jsonl"));
            let text = fs::read_to_string(&transcript).unwrap_or_default();
            assert!(fs::write(&transcript, format!("{text}{line}\n")).is_ok());
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn read(store: &Store, sid: &str) -> Session {
        store::read_session(&store.session_file("claude", sid)).unwrap_or_default()
    }

    const USER: &str = r#"{"type":"user","message":"поправь иконку"}"#;
    const MARKER: &str =
        r#"{"type":"continued-in","sessionId":"old","continuedInSessionId":"new"}"#;

    #[test]
    fn handed_over_session_leaves_the_list_once_the_marker_appears() {
        let scratch = Scratch::new("late");
        let store = scratch.store();
        scratch.session(&store, "old", &[USER]);
        // The new session sent an event before the handover entry appeared.
        scratch.session(&store, "new", &[USER]);
        sweep_at(&store, 100);
        assert!(!read(&store, "old").ended);

        scratch.append("old", MARKER);
        sweep_at(&store, 200);
        let old = read(&store, "old");
        assert!(old.ended && old.accepted);
        assert_eq!(old.end_reason.as_deref(), Some("continued"));
        assert_eq!((old.accepted_at, old.updated), (Some(200), 200));
        assert!(!read(&store, "new").ended);
    }

    #[test]
    fn a_moved_conversation_is_told_by_the_transcript_whatever_the_record_says() {
        let scratch = Scratch::new("moved");
        let store = scratch.store();
        let open = scratch.session(&store, "old", &[USER]);
        assert!(!moved(&open));
        scratch.append("old", MARKER);
        assert!(moved(&open));
        // The sweep never closes a session that was accepted before the handover.
        let accepted = Session {
            accepted: true,
            ..open.clone()
        };
        assert!(store::write_session(&store.session_file("claude", "old"), &accepted).is_ok());
        sweep_at(&store, 100);
        assert!(!read(&store, "old").ended);
        assert!(moved(&accepted));
        // The path of a transcript in a container means nothing on this machine, and
        // another agent leaves no such mark.
        let inside = Session {
            container: Some(Default::default()),
            ..open.clone()
        };
        let other = Session {
            agent: "codex".to_string(),
            ..open.clone()
        };
        assert!(!moved(&inside) && !moved(&other));
        // The conversation came back.
        scratch.append("old", USER);
        assert!(!moved(&open));
    }

    #[test]
    fn session_resumed_while_the_sweep_waited_is_kept() {
        let scratch = Scratch::new("race");
        let store = scratch.store();
        let file = store.session_file("claude", "old");
        let seen = scratch.session(&store, "old", &[USER, MARKER]);

        // While the sweep waited for the lock, the hook wrote a new turn.
        let mut resumed = seen.clone();
        resumed.updated += 1;
        assert!(store::write_session(&file, &resumed).is_ok());
        assert!(!close(&store, &file, &seen, 100));
        // Claude Code appended a turn to the transcript, and the hook has not yet.
        assert!(store::write_session(&file, &seen).is_ok());
        scratch.append("old", USER);
        assert!(!close(&store, &file, &seen, 100));
        assert!(!read(&store, "old").ended);

        // Nothing has changed: the session closes.
        scratch.append("old", MARKER);
        assert!(close(&store, &file, &seen, 100));
        assert!(read(&store, "old").accepted);
    }

    #[test]
    fn only_open_claude_sessions_on_this_machine_are_closed() {
        let scratch = Scratch::new("scope");
        let store = scratch.store();
        let write = |session: &Session| {
            let file = store.session_file(&session.agent, &session.session_id);
            assert!(store::write_session(&file, session).is_ok());
        };
        let mut boxed = scratch.session(&store, "boxed", &[USER, MARKER]);
        boxed.container = Some("8c0233b8edde".to_string());
        write(&boxed);
        let mut closed = scratch.session(&store, "closed", &[USER, MARKER]);
        closed.ended = true;
        closed.end_reason = Some("other".to_string());
        write(&closed);
        let mut codex = scratch.session(&store, "codex", &[USER, MARKER]);
        codex.agent = "codex".to_string();
        write(&codex);
        let _ = fs::remove_file(store.session_file("claude", "codex"));
        // After the handover the conversation went on in the old session: it is working again.
        scratch.session(&store, "back", &[USER, MARKER, USER]);

        sweep_at(&store, 300);
        assert!(!read(&store, "boxed").ended);
        assert_eq!(read(&store, "closed").end_reason.as_deref(), Some("other"));
        let codex = store::read_session(&store.session_file("codex", "codex"));
        assert!(codex.is_some_and(|codex| !codex.ended));
        assert!(!read(&store, "back").ended);
    }
}
