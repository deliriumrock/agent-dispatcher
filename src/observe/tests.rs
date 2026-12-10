//! Тесты наблюдателя: поддельный `/proc`, файлы агентов во временном каталоге и
//! хранилище, где уведомления уходят строками в файл.

use super::*;
use crate::config::Paths;
use crate::fakeproc::FakeProc;
use chrono::{FixedOffset, Utc};
use std::os::unix::fs::PermissionsExt;

const ID: &str = "8c0233b8edde2a38477728c1396f581a8ccca3ccb7f2240111003ba04a7a3475";

#[test]
fn the_end_of_a_turn_is_read_from_the_end_of_its_rollout() {
    let utc = FixedOffset::east_opt(0).unwrap();
    let kyiv = FixedOffset::east_opt(2 * 3600).unwrap();
    let line = |payload: &str| format!(r#"{{"type":"event_msg","payload":{payload}}}"#) + "\n";
    let spent = line(concat!(
        r#"{"type":"token_count","rate_limits":{"limit_id":"codex","#,
        r#""primary":{"used_percent":100.0,"resets_at":1796888967},"#,
        r#""secondary":{"used_percent":20.0,"resets_at":1796999999}}}"#
    ));
    // A later count of another limit shows nothing spent: the spent one still holds.
    let other = line(
        r#"{"type":"token_count","rate_limits":{"limit_id":"premium","primary":null,"secondary":null}}"#,
    );
    let failed = line(concat!(
        r#"{"type":"task_complete","turn_id":"t1","last_agent_message":null,"#,
        r#""error":{"message":"You've hit your usage limit.","codex_error_info":"usage_limit_exceeded"}}"#
    ));
    let log = spent + &other + &failed;
    assert_eq!(
        turn_end_in(log.as_bytes(), false, "t1", &utc),
        Some(TurnEnd::Failed {
            message: "You've hit your usage limit.".to_string(),
            kind: "usage_limit_exceeded".to_string(),
            reset: Some(Reset::At(1796888967)),
        })
    );
    // The limit was restored since it was spent: until when it was spent is past news. A
    // count of another limit with its windows does not restore this one.
    let count = |limit: &str, used: f64, at: i64| {
        line(&format!(
            r#"{{"type":"token_count","rate_limits":{{"limit_id":"{limit}","primary":{{"used_percent":{used},"resets_at":{at}}},"secondary":null}}}}"#
        ))
    };
    let failed_at = |turn: &str| {
        line(&format!(
            r#"{{"type":"task_complete","turn_id":"{turn}","error":{{"message":"limit","codex_error_info":"usage_limit_exceeded"}}}}"#
        ))
    };
    let restored = count("codex", 100.0, 1796800000) + &count("codex", 10.0, 1796900000);
    let ended_in = |log: &str, turn: &str, zone: &FixedOffset| match turn_end_in(
        log.as_bytes(),
        false,
        turn,
        zone,
    ) {
        Some(TurnEnd::Failed { reset, .. }) => reset,
        other => panic!("{other:?}"),
    };
    let ended = |log: &str, turn: &str| ended_in(log, turn, &utc);
    let at = |time: i64| Some(Reset::At(time));
    assert_eq!(ended(&(restored + &failed_at("t6")), "t6"), None);
    let premium = count("codex", 100.0, 1796800000) + &count("premium", 5.0, 1796900000);
    assert_eq!(ended(&(premium + &failed_at("t7")), "t7"), at(1796800000));
    // A count of the same limit that shows none of its windows tells nothing about it.
    let blank = line(r#"{"type":"token_count","rate_limits":{"limit_id":"codex","primary":null}}"#);
    let silent = count("codex", 100.0, 1796800000) + &blank + &failed_at("t8");
    assert_eq!(ended(&silent, "t8"), at(1796800000));
    // Two limits are spent until different times. Without a time in the failure, the
    // time is that of the limit the failure names; a failure that names none keeps the
    // words of its time, which are in the local time of Codex, or has no time when it
    // says none.
    let named = |id: &str, name: &str, at: i64| {
        line(&format!(
            r#"{{"type":"token_count","rate_limits":{{"limit_id":"{id}","limit_name":"{name}","primary":{{"used_percent":100.0,"resets_at":{at}}}}}}}"#
        ))
    };
    let both =
        named("code_review", "Code Review", 1797591600) + &named("premium", "Premium", 1797508800);
    let failure = |turn: &str, message: &str| {
        line(&format!(
            r#"{{"type":"task_complete","turn_id":"{turn}","error":{{"message":"{message}","codex_error_info":"usage_limit_exceeded"}}}}"#
        ))
    };
    let premium =
        "You’ve hit your usage limit for Premium. Switch to another model now, or try again later.";
    let log_named = both.clone() + &failure("t9", premium);
    assert_eq!(ended(&log_named, "t9"), at(1797508800));
    let log_blind = both.clone() + &failure("t10", "You’ve hit your usage limit. Try again later.");
    assert_eq!(ended(&log_blind, "t10"), None);
    let dated = "You’ve hit your usage limit. Visit https://chatgpt.com/settings/usage to purchase more credits or try again at Dec 10th, 2026 9:49 AM.";
    let log_dated = both.clone() + &failure("t11", dated);
    let said = |words: &str| Some(Reset::Said(words.to_string()));
    assert_eq!(ended(&log_dated, "t11"), said("Dec 10th, 2026 9:49 AM"));
    let today = "You’ve hit your usage limit. Try again at 11:05 PM.";
    assert_eq!(
        ended(&(both.clone() + &failure("t12", today)), "t12"),
        said("11:05 PM")
    );
    // A limit that was restored by the time of the failure is not behind it: the one
    // still spent is.
    let written = |turn: &str, time: &str, message: &str| {
        format!(
            r#"{{"timestamp":"{time}","type":"event_msg","payload":{{"type":"task_complete","turn_id":"{turn}","error":{{"message":"{message}","codex_error_info":"usage_limit_exceeded"}}}}}}"#
        ) + "\n"
    };
    // Premium was spent until 2026-12-17 12:00 UTC, Code Review until 2026-12-18 11:00 UTC.
    let later = "You’ve hit your usage limit. Try again later.";
    let next_day = written("t14", "2026-12-18T08:00:00.000Z", later);
    assert_eq!(ended(&(both.clone() + &next_day), "t14"), at(1797591600));
    let same_day = written("t15", "2026-12-17T08:00:00.000Z", later);
    assert_eq!(ended(&(both.clone() + &same_day), "t15"), None);
    // The time the failure gives is its own and comes first: the counts of the limit
    // before it may show another reset. Theirs is taken when it reads as the words of the
    // failure, as Codex writes it here: the time on the day of the failure, the date too
    // on another day.
    let premium_at = |time: &str| {
        format!(
            "You’ve hit your usage limit for Premium. Switch to another model now, or try again at {time}."
        )
    };
    let on_day = |turn: &str, time: &str| {
        both.clone() + &written(turn, "2026-12-17T08:00:00.000Z", &premium_at(time))
    };
    assert_eq!(ended(&on_day("t13", "12:00 PM"), "t13"), at(1797508800));
    assert_eq!(ended(&on_day("t16", "1:30 PM"), "t16"), said("1:30 PM"));
    // Codex wrote in a time zone other than the one here, where 12:00 UTC is 2:00 PM.
    assert_eq!(
        ended_in(&on_day("t13", "12:00 PM"), "t13", &kyiv),
        said("12:00 PM")
    );
    let day_before = |turn: &str, time: &str| {
        both.clone() + &written(turn, "2026-12-16T08:00:00.000Z", &premium_at(time))
    };
    assert_eq!(
        ended(&day_before("t17", "12:00 PM"), "t17"),
        said("12:00 PM")
    );
    assert_eq!(
        ended(&day_before("t18", "Dec 17th, 2026 12:00 PM"), "t18"),
        at(1797508800)
    );
    // Without the time of the failure, its day is not known: only a date is compared.
    let unknown = both.clone() + &failure("t19", &premium_at("12:00 PM"));
    assert_eq!(ended(&unknown, "t19"), said("12:00 PM"));
    // The failure of 2026-12-09 in Kyiv, as Codex wrote it: the only limit spent is
    // restored at 09:49 EET the next day, which the words say.
    let real = count("codex", 100.0, 1796888967)
        + &other
        + &written("t20", "2026-12-09T16:27:44.316Z", dated);
    assert_eq!(ended_in(&real, "t20", &kyiv), at(1796888967));
    assert_eq!(ended(&real, "t20"), said("Dec 10th, 2026 9:49 AM"));
    // Another turn ended, or none.
    assert_eq!(turn_end_in(log.as_bytes(), false, "t2", &utc), None);
    let completed = line(r#"{"type":"task_complete","turn_id":"t3","last_agent_message":"ok"}"#);
    assert_eq!(
        turn_end_in(completed.as_bytes(), false, "t3", &utc),
        Some(TurnEnd::Completed)
    );
    let aborted = line(r#"{"type":"turn_aborted","turn_id":"t4","reason":"interrupted"}"#);
    assert_eq!(
        turn_end_in(aborted.as_bytes(), false, "t4", &utc),
        Some(TurnEnd::Aborted)
    );
    let stream = line(r#"{"type":"task_complete","turn_id":"t5","error":"stream disconnected"}"#);
    assert_eq!(
        turn_end_in(stream.as_bytes(), false, "t5", &utc),
        Some(TurnEnd::Failed {
            message: "stream disconnected".to_string(),
            kind: String::new(),
            reset: None,
        })
    );
    // An end still being written, a line cut at the start of the tail, and an end quoted
    // in the output of a tool are not taken.
    assert_eq!(
        turn_end_in(completed.trim_end().as_bytes(), false, "t3", &utc),
        None
    );
    assert_eq!(turn_end_in(completed.as_bytes(), true, "t3", &utc), None);
    let quoted = format!(
        r#"{{"type":"response_item","payload":{{"type":"function_call_output","output":{}}}}}"#,
        serde_json::Value::String(completed.trim_end().to_string())
    ) + "\n";
    assert_eq!(turn_end_in(quoted.as_bytes(), false, "t3", &utc), None);
}

#[test]
fn the_time_to_try_again_is_written_as_codex_writes_it() {
    let utc = FixedOffset::east_opt(0).unwrap();
    let kyiv = FixedOffset::east_opt(2 * 3600).unwrap();
    let day = |day: u32, hour: u32| {
        Utc.with_ymd_and_hms(2026, 12, day, hour, 5, 0)
            .unwrap()
            .timestamp()
    };
    for (on, text) in [
        (1, "Dec 1st, 2026 12:05 AM"),
        (2, "Dec 2nd, 2026 12:05 AM"),
        (3, "Dec 3rd, 2026 12:05 AM"),
        (4, "Dec 4th, 2026 12:05 AM"),
        (11, "Dec 11th, 2026 12:05 AM"),
        (12, "Dec 12th, 2026 12:05 AM"),
        (13, "Dec 13th, 2026 12:05 AM"),
        (21, "Dec 21st, 2026 12:05 AM"),
        (22, "Dec 22nd, 2026 12:05 AM"),
        (23, "Dec 23rd, 2026 12:05 AM"),
        (31, "Dec 31st, 2026 12:05 AM"),
    ] {
        assert_eq!(codex_time(day(on, 0), None, &utc).as_deref(), Some(text));
    }
    let failed = Some(day(10, 8));
    assert_eq!(
        codex_time(day(10, 13), failed, &utc).as_deref(),
        Some("1:05 PM")
    );
    assert_eq!(
        codex_time(day(10, 13), failed, &kyiv).as_deref(),
        Some("3:05 PM")
    );
    // The day is that of the time zone: 22:05 UTC is already the next day in Kyiv.
    assert_eq!(
        codex_time(day(10, 22), failed, &utc).as_deref(),
        Some("10:05 PM")
    );
    assert_eq!(
        codex_time(day(10, 22), failed, &kyiv).as_deref(),
        Some("Dec 11th, 2026 12:05 AM")
    );
}

/// Временный каталог, удаляется в `Drop`.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("disp-observe-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert!(fs::create_dir_all(&dir).is_ok());
        Dir(dir)
    }

    fn write(&self, path: &str, text: &str) -> PathBuf {
        let path = self.0.join(path);
        assert!(fs::create_dir_all(path.parent().unwrap_or(&self.0)).is_ok());
        assert!(fs::write(&path, text).is_ok());
        path
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn lines(text: &str) -> Vec<String> {
    text.lines().map(str::to_string).collect()
}

#[test]
fn containers_are_known_by_engine_cgroups() {
    let short = Some(ID[..12].to_string());
    assert_eq!(container_id(&format!("1:net_cls:/\n0::/system.slice/docker-{ID}.scope\n")), short);
    assert_eq!(container_id(&format!("0::/user.slice/user-1000.slice/libpod-{ID}.scope")), short);
    assert_eq!(container_id(&format!("0::/kubepods/pod1/cri-containerd-{ID}.scope")), short);
    assert_eq!(container_id(&format!("12:memory:/docker/{ID}")), short);
    // Песочница приложения и обычный сеанс — не контейнер.
    assert_eq!(container_id("0::/user.slice/user-1000.slice/app.slice/snap.code.code-1.scope"), None);
    assert_eq!(container_id("0::/user.slice/user-1000.slice/session-2.scope"), None);
}

#[test]
fn claude_transcripts_live_under_the_project_slug() {
    let transcript = |cwd: &str| match claude_log("/home/u/.claude", cwd, "s1") {
        Log::Claude { transcript } => transcript,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        transcript("/workspaces/nebularix/app-desktop"),
        "/home/u/.claude/projects/-workspaces-nebularix-app-desktop/s1.jsonl"
    );
    assert_eq!(transcript("/home/u/my.site"), "/home/u/.claude/projects/-home-u-my-site/s1.jsonl");
}

#[test]
fn claude_session_files_give_the_state() {
    let file = |status: &str| {
        format!(r#"{{"sessionId":"s1","cwd":"/w","status":"{status}","waitingFor":"permission prompt","procStart":"500"}}"#)
    };
    let state = |text: &str, start| claude_file(text, start).map(|(_, _, state)| state);
    assert_eq!(state(&file("busy"), 500), Some(State::Busy));
    assert_eq!(state(&file("waiting"), 500), Some(State::Waiting("permission prompt".to_string())));
    assert_eq!(state(&file("idle"), 500), Some(State::Idle));
    // Файл прежнего процесса с тем же номером.
    assert_eq!(state(&file("busy"), 501), None);
    assert_eq!(state(r#"{"status":"busy"}"#, 500), None);
}

/// Контейнер с Claude Code, который ждёт разрешения, и Codex посреди хода; рядом —
/// агенты, которых наблюдатель видеть не должен.
fn world(proc: &FakeProc, fs_root: &Dir) {
    let docker = format!("/system.slice/docker-{ID}.scope");
    let env = ["HOME=/home/dev"];
    proc.add_at(100, 1, &["/opt/claude"], "/", &env, 500);
    proc.contain(100, "mnt:[2]", &docker, 77, &fs_root.0);
    fs_root.write(
        "home/dev/.claude/sessions/77.json",
        r#"{"pid":77,"sessionId":"s-claude","cwd":"/work/app","status":"waiting","waitingFor":"permission prompt","procStart":"500"}"#,
    );
    // Агент на хосте и агент в песочнице со своей файловой системой — не в контейнере.
    proc.add_at(101, 1, &["/usr/bin/claude"], "/", &env, 600);
    proc.contain(101, "mnt:[1]", &docker, 78, &fs_root.0);
    proc.add_at(102, 1, &["/snap/claude"], "/", &env, 700);
    proc.contain(102, "mnt:[3]", "/user.slice/app.slice/snap.x.scope", 79, &fs_root.0);
    fs_root.write("home/dev/.claude/sessions/79.json", r#"{"sessionId":"s-snap","status":"busy"}"#);
    // Файл сессии от прежнего процесса с тем же номером: время запуска другое.
    proc.add_at(103, 1, &["/opt/claude"], "/", &env, 800);
    proc.contain(103, "mnt:[2]", &docker, 80, &fs_root.0);
    fs_root.write(
        "home/dev/.claude/sessions/80.json",
        r#"{"sessionId":"s-old","status":"busy","procStart":"1"}"#,
    );
    // Codex: сессия человека посреди хода и служебная проверка Guardian.
    proc.add_at(200, 1, &["/opt/codex"], "/", &env, 900);
    proc.contain(200, "mnt:[2]", &docker, 90, &fs_root.0);
    let day = "home/dev/.codex/sessions/2026/11/16";
    fs_root.write(
        &format!("{day}/rollout-2026-11-16T10-00-00-c1.jsonl"),
        concat!(
            r#"{"type":"session_meta","payload":{"id":"c1","cwd":"/work/app","source":"vscode"}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"task_started"}}"#,
            "\n",
        ),
    );
    fs_root.write(
        &format!("{day}/rollout-2026-11-16T10-01-00-g1.jsonl"),
        r#"{"type":"session_meta","payload":{"id":"g1","cwd":"/work/app","source":{"subagent":{"other":"guardian"}}}}"#,
    );
}

#[test]
fn scan_finds_agents_in_containers_only() {
    let proc = FakeProc::new("observe-scan");
    let fs_root = Dir::new("scan-root");
    world(&proc, &fs_root);
    let look = scan(&Procs::scan_in(&proc.root, 100), "mnt:[1]");
    let found: Vec<(&str, &str, &State)> = look
        .seen
        .iter()
        .map(|one| (one.agent, one.sid.as_str(), &one.state))
        .collect();
    assert_eq!(
        found,
        [
            ("claude", "s-claude", &State::Waiting("permission prompt".to_string())),
            ("codex", "c1", &State::Busy),
        ]
    );
    assert!(look.seen.iter().all(|one| one.container == ID[..12] && one.cwd == "/work/app"));
    assert_eq!(
        look.seen[0].log,
        Log::Claude {
            transcript: "/home/dev/.claude/projects/-work-app/s-claude.jsonl".to_string()
        }
    );
    assert_eq!(
        look.seen[1].log,
        Log::Codex {
            rollout: "/home/dev/.codex/sessions/2026/11/16/rollout-2026-11-16T10-00-00-c1.jsonl"
                .to_string(),
            index: "/home/dev/.codex/session_index.jsonl".to_string(),
        }
    );
    assert!(look.everywhere && look.blind.is_empty());
}

#[test]
fn unreadable_agents_make_their_container_blind() {
    let proc = FakeProc::new("observe-blind");
    let fs_root = Dir::new("blind-root");
    world(&proc, &fs_root);
    // Агент другого пользователя: окружение не прочитать.
    let other = format!("{:0>64}", "ab");
    proc.add_at(300, 1, &["/opt/claude"], "/", &[], 1000);
    proc.contain(300, "mnt:[4]", &format!("/system.slice/docker-{other}.scope"), 5, &fs_root.0);
    assert!(fs::remove_file(proc.root.join("300/environ")).is_ok());
    let look = scan(&Procs::scan_in(&proc.root, 100), "mnt:[1]");
    assert_eq!(look.blind, HashSet::from([other[..12].to_string()]));
    assert!(look.covers(&ID[..12]) && !look.covers(&other[..12]));
}

#[test]
fn codex_turns_follow_the_last_task_event() {
    let dir = Dir::new("codex-state");
    let meta = r#"{"type":"session_meta","payload":{"id":"x","source":"cli"}}"#;
    let started = r#"{"type":"event_msg","payload":{"type":"task_started"}}"#;
    let complete = r#"{"type":"event_msg","payload":{"type":"task_complete"}}"#;
    let file = |name: &str, lines: &[&str]| dir.write(name, &(lines.join("\n") + "\n"));
    assert_eq!(codex_state(&file("open.jsonl", &[meta])), State::Idle);
    assert_eq!(codex_state(&file("busy.jsonl", &[meta, started])), State::Busy);
    assert_eq!(codex_state(&file("done.jsonl", &[meta, started, complete])), State::Idle);
    // Упоминание события в тексте ответа — не событие.
    let quoted = r#"{"type":"response_item","payload":{"type":"message","text":"task_started"}}"#;
    assert_eq!(
        codex_state(&file("quoted.jsonl", &[meta, started, complete, quoted])),
        State::Idle
    );
    // Хвост долгого хода, где начала хода уже не видно.
    assert_eq!(turn_state(None, false), State::Busy);
}

#[test]
fn details_come_from_what_the_agents_write() {
    let transcript = lines(concat!(
        r#"{"type":"user","message":{"role":"user","content":"старый промпт"}}"#,
        "\n",
        r#"{"type":"last-prompt","lastPrompt":"Собери билд\nи подпиши"}"#,
        "\n",
        r#"{"type":"ai-title","aiTitle":"Сборка билда"}"#,
        "\n",
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Готово, билд подписан."}]}}"#,
        "\n",
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash"}]}}"#,
    ));
    assert_eq!(
        claude_details(&transcript),
        Details {
            prompt: Some("Собери билд и подпиши".to_string()),
            reply: Some("Готово, билд подписан.".to_string()),
            title: Some("Сборка билда".to_string()),
            project: None,
        }
    );
    let rollout = lines(concat!(
        r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Проверь PR #407"}]}}"#,
        "\n",
        r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>…</environment_context>"}]}}"#,
        "\n",
        r#"{"type":"event_msg","payload":{"type":"task_complete","last_agent_message":"Замечаний нет."}}"#,
    ));
    let index = lines(concat!(
        r#"{"id":"c1","thread_name":"Старое имя"}"#,
        "\n",
        r#"{"id":"other","thread_name":"Чужая"}"#,
        "\n",
        r#"{"id":"c1","thread_name":"Review PR #407"}"#,
    ));
    assert_eq!(
        codex_details(&rollout, &index, "c1"),
        Details {
            prompt: Some("Проверь PR #407".to_string()),
            reply: Some("Замечаний нет.".to_string()),
            title: Some("Review PR #407".to_string()),
            project: None,
        }
    );
}

#[test]
fn changes_become_hook_actions() {
    let with = |status: Status, ended: bool| Session {
        status,
        ended,
        ..Session::default()
    };
    let waiting = State::Waiting("permission prompt".to_string());
    assert_eq!(action_for(None, &State::Busy), Some(Action::Prompt));
    assert_eq!(action_for(None, &State::Idle), Some(Action::Start));
    assert_eq!(action_for(None, &waiting), Some(Action::Notice));
    let working = with(Status::Working, false);
    assert_eq!(action_for(Some(&working), &State::Busy), None);
    assert_eq!(action_for(Some(&working), &waiting), Some(Action::Notice));
    assert_eq!(action_for(Some(&working), &State::Idle), Some(Action::Stop));
    let asking = with(Status::Waiting, false);
    assert_eq!(action_for(Some(&asking), &State::Busy), Some(Action::Tool));
    assert_eq!(action_for(Some(&asking), &waiting), None);
    let done = with(Status::Done, false);
    assert_eq!(action_for(Some(&done), &State::Busy), Some(Action::Prompt));
    assert_eq!(action_for(Some(&done), &State::Idle), None);
    // Закрытая сессия, которую снова видно: окно VS Code перезагрузили.
    assert_eq!(action_for(Some(&with(Status::Done, true)), &State::Idle), Some(Action::Start));
    assert_eq!(action_for(Some(&with(Status::Working, true)), &State::Busy), Some(Action::Tool));
}

/// Хранилище во временном каталоге; уведомления уходят строками в `notes.log`.
fn store_in(dir: &Dir) -> (Store, Settings) {
    let notes = dir.0.join("notes.log");
    let script = dir.write(
        "note.sh",
        &format!("#!/bin/sh\nprintf '%s\\n' \"$1\" >> '{}'\n", notes.display()),
    );
    assert!(fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).is_ok());
    let conf = dir.write(
        "env",
        &format!(
            "DISP_DESKTOP=0\nDISP_NOTIFY_MIN_SEC=0\nDISP_NOTIFY_CMD={}\n",
            script.display()
        ),
    );
    let state_dir = dir.0.join("state");
    let paths = Paths {
        sessions: state_dir.join("sessions"),
        state_dir,
        conf_file: conf.clone(),
    };
    (Store::new(paths), Settings::load(&conf))
}

/// Строки `notes.log`, когда их станет `count` (уведомления уходят отдельным процессом).
fn notes(dir: &Dir, count: usize) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let lines = lines(&fs::read_to_string(dir.0.join("notes.log")).unwrap_or_default());
        if lines.len() >= count || Instant::now() > deadline {
            return lines;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Сессия Claude Code в контейнере с корнем `root`, в каталоге `/app`.
fn claude_seen(root: &Path, sid: &str, state: State) -> Seen {
    Seen {
        agent: "claude",
        sid: sid.to_string(),
        cwd: "/app".to_string(),
        container: ID[..12].to_string(),
        state,
        activity: None,
        access: Access::Root(root.to_path_buf()),
        log: claude_log("/home/dev/.claude", "/app", sid),
    }
}

/// Взгляд во все контейнеры, где видны только `seen`.
fn everywhere(seen: Vec<Seen>) -> Look {
    Look {
        seen,
        everywhere: true,
        ..Look::default()
    }
}

#[test]
fn apply_records_turns_like_hooks_do() {
    let dir = Dir::new("apply");
    let (store, settings) = store_in(&dir);
    assert!(fs::create_dir_all(dir.0.join("app")).is_ok());
    let look = |state: State| everywhere(vec![claude_seen(&dir.0, "s1", state)]);
    let file = store.session_file("claude", "s1");
    let read = || store::read_session(&file).unwrap_or_default();

    assert_eq!(apply(&store, &settings, &look(State::Busy), 1000), 1);
    let session = read();
    assert_eq!((session.status, session.task.as_str()), (Status::Working, "app"));
    assert_eq!(session.place, "контейнер 8c0233b8");
    assert_eq!(session.container.as_deref(), Some(&ID[..12]));
    assert_eq!(session.root.as_deref(), Some("/app"));
    // Ничего не изменилось — ничего не пишется.
    assert_eq!(apply(&store, &settings, &look(State::Busy), 1010), 0);
    // Долгий ход: время сессии обновляется, чтобы она не числилась молчащей.
    assert_eq!(apply(&store, &settings, &look(State::Busy), 1100), 1);
    assert_eq!(read().updated, 1100);

    let waiting = State::Waiting("permission prompt".to_string());
    assert_eq!(apply(&store, &settings, &look(waiting), 1110), 1);
    assert_eq!((read().status, read().detail), (Status::Waiting, "разрешение".to_string()));
    assert_eq!(apply(&store, &settings, &look(State::Busy), 1120), 1);
    assert_eq!(read().status, Status::Working);
    assert_eq!(apply(&store, &settings, &look(State::Idle), 1200), 1);
    assert_eq!(read().status, Status::Done);
    let sent = notes(&dir, 2);
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent[0].contains("ждёт тебя") && sent[0].contains("контейнер 8c0233b8"), "{sent:?}");
    assert!(sent[1].contains("закончил ход"), "{sent:?}");

    // Агента больше не видно: сессия закрыта, но остаётся в списке до приёмки.
    assert_eq!(apply(&store, &settings, &everywhere(vec![]), 1300), 1);
    let session = read();
    assert!(session.ended && session.status == Status::Done);
    assert_eq!(apply(&store, &settings, &everywhere(vec![]), 1310), 0);
    let journal = fs::read_to_string(store.paths.events()).unwrap_or_default();
    let moves: Vec<String> = journal
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .map(|event| {
            format!(
                "{}→{}",
                event["from"].as_str().unwrap_or(""),
                event["to"].as_str().unwrap_or("")
            )
        })
        .collect();
    assert_eq!(
        moves,
        ["new→working", "working→waiting", "waiting→working", "working→done", "done→ended"]
    );
}

#[test]
fn sessions_of_unseen_containers_stay_open() {
    let dir = Dir::new("unseen");
    let (store, settings) = store_in(&dir);
    let look = everywhere(vec![claude_seen(&dir.0, "s3", State::Busy)]);
    assert_eq!(apply(&store, &settings, &look, 1000), 1);
    let file = store.session_file("claude", "s3");
    // В контейнер не удалось заглянуть: о его сессиях ничего не известно.
    let blind = Look {
        everywhere: true,
        blind: HashSet::from([ID[..12].to_string()]),
        ..Look::default()
    };
    assert_eq!(apply(&store, &settings, &blind, 1010), 0);
    // Командой движка смотрели только в другие контейнеры.
    let elsewhere = Look {
        inspected: HashSet::from(["0123456789ab".to_string()]),
        ..Look::default()
    };
    assert_eq!(apply(&store, &settings, &elsewhere, 1020), 0);
    assert!(!store::read_session(&file).unwrap_or_default().ended);
}

#[test]
fn sessions_kept_by_hooks_are_left_alone() {
    let dir = Dir::new("hooked");
    let (store, settings) = store_in(&dir);
    assert!(store.ensure_dirs().is_ok());
    let file = store.session_file("claude", "s2");
    let hooked = Session {
        agent: "claude".to_string(),
        session_id: "s2".to_string(),
        status: Status::Working,
        updated: 1000,
        ..Session::default()
    };
    assert!(store::write_session(&file, &hooked).is_ok());
    let look = everywhere(vec![claude_seen(&dir.0, "s2", State::Idle)]);
    assert_eq!(apply(&store, &settings, &look, 2000), 0);
    assert_eq!(apply(&store, &settings, &everywhere(vec![]), 2000), 0);
    let session = store::read_session(&file).unwrap_or_default();
    assert_eq!(
        (session.status, session.ended, session.updated),
        (Status::Working, false, 1000)
    );
}

#[test]
fn words_in_message_text_are_not_turn_events() {
    let dir = Dir::new("event-text");
    let rollout = dir.write(
        "r.jsonl",
        concat!(
            r#"{"type":"session_meta","payload":{"id":"x","source":"cli"}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"task_started"}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"agent_message","message":"Checking task_complete handling."}}"#,
            "\n",
        ),
    );
    assert_eq!(codex_state(&rollout), State::Busy);
}

#[test]
fn unreadable_namespace_makes_the_container_blind() {
    let proc = FakeProc::new("observe-ns");
    let fs_root = Dir::new("ns-root");
    let other = format!("{:0>64}", "cd");
    proc.add_at(400, 1, &["/opt/codex"], "/", &["HOME=/root"], 100);
    proc.contain(400, "mnt:[5]", &format!("/system.slice/docker-{other}.scope"), 7, &fs_root.0);
    // Агент другого пользователя: `ns/mnt` не прочитать.
    let ns = proc.root.join("400/ns");
    assert!(fs::set_permissions(&ns, fs::Permissions::from_mode(0o000)).is_ok());
    let denied = fs::read_link(ns.join("mnt"))
        .is_err_and(|err| err.kind() == ErrorKind::PermissionDenied);
    let look = scan(&Procs::scan_in(&proc.root, 100), "mnt:[1]");
    assert!(fs::set_permissions(&ns, fs::Permissions::from_mode(0o755)).is_ok());
    // Под root права не мешают читать: проверять нечего.
    if denied {
        assert_eq!(look.blind, HashSet::from([other[..12].to_string()]));
        assert!(!look.covers(&other[..12]));
    }
}

#[test]
fn resumed_sessions_are_found_in_old_day_directories() {
    let dir = Dir::new("resumed");
    let meta = |id: &str| {
        format!(
            "{}\n{}\n",
            format_args!(r#"{{"type":"session_meta","payload":{{"id":"{id}","cwd":"/w","source":"cli"}}}}"#),
            r#"{"type":"event_msg","payload":{"type":"task_started"}}"#
        )
    };
    // Сессию создали год назад и продолжили сейчас; соседнюю не трогали.
    dir.write("home/dev/.codex/sessions/2025/11/01/rollout-2025-11-01T10-00-00-old1.jsonl", &meta("old1"));
    let idle = dir.write(
        "home/dev/.codex/sessions/2025/11/01/rollout-2025-11-01T11-00-00-old2.jsonl",
        &meta("old2"),
    );
    let year_ago = SystemTime::now() - Duration::from_secs(365 * 86_400);
    assert!(File::options().write(true).open(&idle).is_ok_and(|file| file.set_modified(year_ago).is_ok()));
    let seen = codex_sessions(&dir.0, "/home/dev/.codex", config::now() - 60, &ID[..12]);
    let sids: Vec<&str> = seen.iter().map(|one| one.sid.as_str()).collect();
    assert_eq!(sids, ["old1"]);
    assert_eq!(seen[0].state, State::Busy);
}

#[test]
fn codex_turns_stay_alive_only_while_the_rollout_grows() {
    let dir = Dir::new("codex-alive");
    let (store, settings) = store_in(&dir);
    let look = |activity: i64| {
        everywhere(vec![Seen {
            agent: "codex",
            sid: "c1".to_string(),
            cwd: "/app".to_string(),
            container: ID[..12].to_string(),
            state: State::Busy,
            activity: Some(activity),
            access: Access::Root(dir.0.clone()),
            log: Log::Codex {
                rollout: "/none.jsonl".to_string(),
                index: "/none-index.jsonl".to_string(),
            },
        }])
    };
    let updated = || {
        store::read_session(&store.session_file("codex", "c1"))
            .unwrap_or_default()
            .updated
    };
    assert_eq!(apply(&store, &settings, &look(1000), 1000), 1);
    // Журнал не пишется, хотя процесс Codex в контейнере жив: агент этой сессии мог
    // пропасть, и время не продлевается — через `DISP_STALE_MIN` она станет молчащей.
    assert_eq!(apply(&store, &settings, &look(1000), 5000), 0);
    assert_eq!(updated(), 1000);
    // Журнал снова пишется — ход жив.
    assert_eq!(apply(&store, &settings, &look(4900), 5000), 1);
    assert_eq!(updated(), 4900);
}

#[test]
fn half_written_session_meta_is_read_again() {
    let dir = Dir::new("meta-retry");
    let rollout = dir.0.join("rollout-x.jsonl");
    assert!(fs::write(&rollout, r#"{"type":"session_meta","payl"#).is_ok());
    assert!(codex_meta(&rollout).is_none());
    assert!(
        fs::write(
            &rollout,
            concat!(r#"{"type":"session_meta","payload":{"id":"x1","cwd":"/w","source":"cli"}}"#, "\n")
        )
        .is_ok()
    );
    assert_eq!(codex_meta(&rollout).map(|meta| meta.sid), Some("x1".to_string()));
}

#[test]
fn codex_children_are_found_by_their_parent() {
    let dir = Dir::new("children");
    let spawn = |id: &str, parent: &str, name: &str, path: &str| {
        format!(
            concat!(
                r#"{{"type":"session_meta","payload":{{"id":"{id}","timestamp":"2026-11-18T14:24:16.480Z","#,
                r#""source":{{"subagent":{{"thread_spawn":{{"parent_thread_id":"{parent}","depth":1,"#,
                r#""agent_path":"{path}","agent_nickname":"{name}","agent_role":null}}}}}}}}}}"#,
                "\n"
            ),
            id = id,
            parent = parent,
            name = name,
            path = path,
        )
    };
    let started = r#"{"type":"event_msg","payload":{"type":"task_started"}}"#;
    let complete = r#"{"type":"event_msg","payload":{"type":"task_complete"}}"#;
    let day = "sessions/2026/11/18";
    dir.write(
        &format!("{day}/rollout-1-c1.jsonl"),
        &format!("{}{started}\n", spawn("c1", "p1", "Newton", "/root/errors")),
    );
    dir.write(
        &format!("{day}/rollout-2-c2.jsonl"),
        &format!(
            "{}{started}\n{complete}\n",
            spawn("c2", "p1", "Locke", "/root/docs")
        ),
    );
    // Чужой родитель, проверка Guardian и обычная сессия человека — не агенты p1.
    dir.write(
        &format!("{day}/rollout-3-c3.jsonl"),
        &format!("{}{started}\n", spawn("c3", "other", "Pasteur", "/root/x")),
    );
    dir.write(
        &format!("{day}/rollout-4-g.jsonl"),
        concat!(
            r#"{"type":"session_meta","payload":{"id":"g","source":{"subagent":{"other":"guardian"}}}}"#,
            "\n"
        ),
    );
    dir.write(
        &format!("{day}/rollout-5-p1.jsonl"),
        concat!(
            r#"{"type":"session_meta","payload":{"id":"p1","source":"cli"}}"#,
            "\n"
        ),
    );
    let now = modified(&dir.0.join(format!("{day}/rollout-1-c1.jsonl"))).unwrap_or(0);
    let parents = HashMap::from([("p1".to_string(), now - 60)]);
    let found = codex_children(&dir.0.join("sessions"), &parents, now, 1800);
    let mut agents: Vec<(String, String, bool, i64)> = found
        .get("p1")
        .into_iter()
        .flatten()
        .map(|agent| {
            (
                agent.kind.clone(),
                agent.what.clone(),
                agent.running,
                agent.started,
            )
        })
        .collect();
    agents.sort();
    let at = 1_795_011_856;
    assert_eq!(
        agents,
        [
            ("Locke".to_string(), "docs".to_string(), false, at),
            ("Newton".to_string(), "errors".to_string(), true, at),
        ]
    );
    assert_eq!(found.len(), 1);

    // Родитель начал новый ход, а агент с прошлого хода ещё работает и пока молчит.
    let later = HashMap::from([("p1".to_string(), now + 10)]);
    let found = codex_children(&dir.0.join("sessions"), &later, now + 20, 1800);
    let running: Vec<&str> = found
        .get("p1")
        .into_iter()
        .flatten()
        .filter(|agent| agent.running)
        .map(|agent| agent.kind.as_str())
        .collect();
    assert_eq!(running, ["Newton"]);
}

#[test]
fn the_day_of_a_codex_thread_is_read_from_its_id() {
    assert_eq!(days_from_civil(1970, 1, 1), 0);
    assert_eq!(days_from_civil(2000, 3, 1), 11_017);
    let day = days_from_civil(2026, 12, 7);
    assert_eq!(
        thread_day("01a24f41-de3c-7091-a8f2-7bb0c6c0fa9a"),
        Some(day)
    );
    // Not a UUIDv7: no day.
    assert_eq!(thread_day("01a24f41-de3c-4091-a8f2-7bb0c6c0fa9a"), None);
    assert_eq!(thread_day("child-1"), None);
}

#[test]
fn a_rollout_is_read_in_pieces_and_a_line_being_written_waits() {
    let dir = Dir::new("pieces");
    let event = |kind: &str, turn: &str| {
        format!(r#"{{"type":"event_msg","payload":{{"type":"{kind}","turn_id":"{turn}"}}}}"#)
    };
    // Lines longer than the buffer and than the head kept of a line come before.
    let filler = format!(
        r#"{{"type":"response_item","payload":{{"text":"{}"}}}}"#,
        "z".repeat(3 * LINE_HEAD)
    );
    let path = dir.write(
        "sessions/r.jsonl",
        &format!("{filler}\n{filler}\n{}", event("turn_aborted", "t1")),
    );
    // The last line has no end yet: it is not taken.
    assert!(!turn_ended_in(&path, "t1"));
    let whole = fs::read_to_string(&path).unwrap_or_default() + "\n";
    assert!(fs::write(&path, whole).is_ok());
    assert!(turn_ended_in(&path, "t1"));
}
