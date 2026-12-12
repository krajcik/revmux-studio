use revmux_mac::transcript::{Filter, Transcript};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::symlink,
    path::Path,
};
use tempfile::tempdir;

fn append(path: &Path, bytes: &[u8]) {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}
fn record(file: &Path, v: Value) {
    append(file, format!("{v}\n").as_bytes());
}

#[test]
fn growing_events_and_round_switch() {
    let a = tempdir().unwrap();
    let b = tempdir().unwrap();
    let path = a.path().join("events.jsonl");
    let mut log = Transcript::default();
    let event = json!({"kind":"agent_activity","at":"12:13:14","agent":"bugs+impl","text":"Проверяю регистрацию"});
    append(&path, b"garbage\n");
    append(&path, event.to_string().as_bytes());
    assert!(log.read(a.path(), None).unwrap().is_empty());
    append(&path, b"\n");
    record(
        &path,
        json!({"kind":"agent_retried","agent":"verify src","text":"timeout"}),
    );
    record(
        &path,
        json!({"kind":"agent_state","agent":"synthesis","text":"idle timeout: 5m"}),
    );
    record(
        &path,
        json!({"kind":"agent_progress","agent":"bugs+impl","text":"run_command cargo test PRIVATE_ARGUMENT"}),
    );
    record(
        &path,
        json!({"kind":"agent_degraded","agent":"docs","text":"permission denied"}),
    );
    record(
        &path,
        json!({"kind":"findings","agent":"bugs+impl","findings":[{"title":"Ошибка входа","body":"Сессия истекла","reason":"Проверено","prompt":"PRIVATE_PROMPT"}]}),
    );
    let all = log.read(a.path(), None).unwrap();
    for text in [
        "12:13:14",
        "Проверяю регистрацию",
        "bugs+impl",
        "verify src",
        "timeout",
        "synthesis",
        "cargo",
        "permission denied",
        "Ошибка входа",
        "Сессия истекла",
        "Проверено",
    ] {
        assert!(all.contains(text), "{text}");
    }
    assert!(!all.contains("PRIVATE"));
    let verify = log.read(a.path(), Some("verify")).unwrap();
    assert!(verify.contains("verify src") && !verify.contains("регистрацию"));
    assert!(log.read(b.path(), None).unwrap().is_empty());
    assert_eq!(log.read(a.path(), None).unwrap(), all);
    fs::write(&path, b"").unwrap();
    assert!(log.read(a.path(), None).unwrap().is_empty());
}

#[test]
fn selected_logs_follow_complete_public_messages_without_new_events() {
    let d = tempdir().unwrap();
    let agents = d.path().join("agents");
    fs::create_dir(&agents).unwrap();
    let p = agents.join("a.jsonl");
    let mut log = Transcript::default();
    for ty in ["user_input", "reasoning", "tool", "system"] {
        record(
            &p,
            json!({"event":"step_update","step_update":{"step_type":ty,"text_delta":"PRIVATE","state":"DONE"}}),
        );
    }
    for (state, value) in [("ACTIVE", "Читаю "), ("DONE", "файл")] {
        record(
            &p,
            json!({"event":"step_update","step_update":{"step_type":"agent_response","step_index":4,"state":state,"text_delta":value}}),
        );
    }
    let selected = log.read(d.path(), Some("a")).unwrap();
    assert!(selected.contains("Читаю файл") && !selected.contains("PRIVATE"));
    let result = json!({"event":"result","result":{"response":"Проверка завершена","usage":{"key":"PRIVATE"}}});
    append(&p, result.to_string().as_bytes());
    assert_eq!(log.read(d.path(), Some("a")).unwrap(), selected);
    append(&p, b"\n");
    fs::write(
        agents.join("a.log"),
        serde_json::to_vec_pretty(
            &json!({"findings":[{"title":"Ошибка роли","body":"Отсутствует правило"}]}),
        )
        .unwrap(),
    )
    .unwrap();
    for s in [
        "Authorization: Bearer PRIVATE",
        "api_key=PRIVATE",
        "<think>PRIVATE</think>",
        "-----BEGIN PRIVATE KEY-----",
        "me@example.com",
    ] {
        record(
            &p,
            json!({"type":"item.completed","item":{"type":"agent_message","text":s}}),
        );
    }
    record(
        &p,
        json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"thinking","thinking":"PRIVATE"},{"type":"text","text":"Ответ Claude"}]}}),
    );
    record(
        &p,
        json!({"type":"item.completed","item":{"type":"command_execution","aggregated_output":"PRIVATE"}}),
    );
    let updated = log.read(d.path(), Some("a")).unwrap();
    for s in ["Проверка завершена", "Отсутствует правило", "Ответ Claude"]
    {
        assert!(updated.contains(s));
    }
    assert!(!updated.contains("PRIVATE") && !updated.contains("example.com"));
    assert!(log.read(d.path(), None).unwrap().is_empty());
    assert!(log.read(d.path(), Some("b")).unwrap().is_empty());
}

#[test]
fn stage_uses_events_and_filters_snapshot_by_verify_group() {
    let d = tempdir().unwrap();
    let stages = d.path().join("stages");
    fs::create_dir(&stages).unwrap();
    let sp = stages.join("3-verified.json");
    let findings = json!({"findings":[{"file":"src/ui.rs","title":"UI result"},{"file":"README.md","title":"Root result"}]});
    fs::write(&sp, findings.to_string()).unwrap();
    fs::write(stages.join("2-synthesized.json"), findings.to_string()).unwrap();
    let mut log = Transcript::default();
    let src = log.read(d.path(), Some("verify src")).unwrap();
    assert!(src.contains("UI result") && !src.contains("Root result"));
    let root = log.read(d.path(), Some("verify root")).unwrap();
    assert!(root.contains("Root result") && !root.contains("UI result"));
    let ev = d.path().join("events.jsonl");
    record(
        &ev,
        json!({"kind":"agent_activity","agent":"verify src","text":"Проверяю форму"}),
    );
    record(
        &ev,
        json!({"kind":"findings","agent":"synthesis","findings":[{"title":"Event result"}]}),
    );
    let synth = log.read(d.path(), Some("synthesis")).unwrap();
    assert!(
        synth.contains("Event result")
            && !synth.contains("UI result")
            && !synth.contains("Проверяю форму")
    );
    assert!(
        log.read(d.path(), Some("verify src"))
            .unwrap()
            .contains("Проверяю форму")
    );
}

#[test]
fn links_traversal_and_unbounded_records_are_rejected() {
    let d = tempdir().unwrap();
    let another = tempdir().unwrap();
    let mut log = Transcript::default();
    let p = d.path().join("events.jsonl");
    let foreign = another.path().join("events.jsonl");
    record(
        &foreign,
        json!({"kind":"agent_activity","agent":"a","text":"FOREIGN"}),
    );
    symlink(&foreign, &p).unwrap();
    assert!(log.read(d.path(), None).is_err());
    fs::remove_file(&p).unwrap();
    fs::hard_link(&foreign, &p).unwrap();
    assert!(log.read(d.path(), None).is_err());
    fs::remove_file(&p).unwrap();
    symlink(another.path(), d.path().join("agents")).unwrap();
    assert!(log.read(d.path(), Some("a")).is_err());
    symlink(another.path(), d.path().join("round")).unwrap();
    assert!(log.read(&d.path().join("round"), None).is_err());
    assert!(log.read(d.path(), Some("../events")).is_err());
    assert!(log.read(d.path(), Some("verify ../elsewhere")).is_err());
    append(&p, &vec![b'x'; 700_000]);
    append(&p, b"\n");
    record(
        &p,
        json!({"kind":"agent_activity","agent":"a","text":"Недавнее сообщение"}),
    );
    let out = log.read(d.path(), None).unwrap();
    assert!(out.contains("Недавнее сообщение") && out.len() < 200);
}

#[test]
fn find_stage_survives_a_clipped_stage_marker() {
    let d = tempdir().unwrap();
    let ev = d.path().join("events.jsonl");
    record(&ev, json!({"kind":"stage","stage":"find"}));
    append(&ev, &vec![b' '; 600_000]);
    append(&ev, b"\n");
    record(
        &ev,
        json!({"kind":"agent_activity","agent":"bugs","text":"Finder message"}),
    );
    record(
        &ev,
        json!({"kind":"agent_activity","agent":"verify src","text":"Verifier message"}),
    );
    let mut log = Transcript::default();
    let view = log.read(d.path(), Some("find")).unwrap();
    assert!(view.contains("Finder message") && !view.contains("Verifier message"));
    for filter in [
        Filter::Stage("verify src".into()),
        Filter::Agent("verify src".into()),
    ] {
        assert!(
            !log.read_filtered(d.path(), &filter)
                .unwrap()
                .contains("Verifier message")
        );
    }
    assert!(
        log.read(d.path(), None)
            .unwrap()
            .contains("Verifier message")
    );
}

#[test]
fn clipped_log_resumes_at_a_known_step_boundary() {
    let d = tempdir().unwrap();
    fs::create_dir(d.path().join("agents")).unwrap();
    let p = d.path().join("agents/a.jsonl");
    append(&p, &vec![b' '; 600_000]);
    append(&p, b"\n");
    record(
        &p,
        json!({"event":"step_update","step_update":{"step_index":1,"state":"DONE","step_type":"tool","text_delta":"PRIVATE"}}),
    );
    record(
        &p,
        json!({"event":"step_update","step_update":{"step_index":2,"state":"ACTIVE","step_type":"agent_response","text_delta":"Полная "}}),
    );
    record(
        &p,
        json!({"event":"step_update","step_update":{"step_index":2,"state":"DONE","step_type":"agent_response","text_delta":"запись"}}),
    );
    let view = Transcript::default().read(d.path(), Some("a")).unwrap();
    assert!(view.contains("Полная запись") && !view.contains("PRIVATE"));
}

#[test]
fn group_event_keeps_other_groups_in_the_final_stage_result() {
    let d = tempdir().unwrap();
    fs::create_dir(d.path().join("stages")).unwrap();
    fs::write(
        d.path().join("stages/3-verified.json"),
        br#"{"findings":[{"file":"README.md","title":"Root finding"}]}"#,
    )
    .unwrap();
    record(
        &d.path().join("events.jsonl"),
        json!({"kind":"findings","agent":"verify src","findings":[{"title":"Source finding"}]}),
    );
    let view = Transcript::default()
        .read(d.path(), Some("verify"))
        .unwrap();
    assert!(view.contains("Source finding") && view.contains("Root finding"));
}

#[test]
fn stage_names_select_separate_participant_events_and_replies() {
    let d = tempdir().unwrap();
    let ev = d.path().join("events.jsonl");
    let agents = d.path().join("agents");
    let stages = d.path().join("stages");
    fs::create_dir(&agents).unwrap();
    fs::create_dir(&stages).unwrap();
    let names = ["find", "synthesis", "verify", "verify src"];
    record(&ev, json!({"kind":"stage","stage":"find"}));
    for name in names {
        record(
            &ev,
            json!({"kind":"findings","agent":name,"findings":[{"title":format!("role [{name}]")}]}),
        );
        record(
            &agents.join(format!("{name}.jsonl")),
            json!({"event":"result","result":{"response":format!("reply [{name}]")}}),
        );
    }
    for (stage, file) in [
        ("find", "1-found"),
        ("synthesis", "2-synthesized"),
        ("verify", "3-verified"),
    ] {
        let snapshot =
            json!({"findings":[{"file":"src/ui.rs","title":format!("snapshot [{stage}]")}]});
        fs::write(stages.join(format!("{file}.json")), snapshot.to_string()).unwrap();
        if stage != "find" {
            record(&ev, json!({"kind":"stage","stage":stage}));
            record(
                &ev,
                json!({"kind":"agent_activity","agent":stage,"text":format!("stage [{stage}]")}),
            );
        }
    }
    record(
        &ev,
        json!({"kind":"agent_activity","agent":"verify src","text":"stage [group]"}),
    );
    let mut log = Transcript::default();
    for name in names {
        let stage = log
            .read_filtered(d.path(), &Filter::Stage(name.into()))
            .unwrap();
        let agent = log
            .read_filtered(d.path(), &Filter::Agent(name.into()))
            .unwrap();
        assert!(
            agent.contains(&format!("role [{name}]")) && agent.contains(&format!("reply [{name}]"))
        );
        assert!(
            !agent.contains("stage [") && !agent.contains("snapshot [") && !agent.contains("Этап")
        );
        assert_eq!(agent.matches("role [").count(), 1);
        assert_eq!(agent.matches("reply [").count(), 1);
        assert!(!stage.contains("reply ["));
        let phase = if name == "verify src" { "verify" } else { name };
        assert!(stage.contains(&format!("snapshot [{phase}]")));
        if name == "find" {
            assert_eq!(stage.matches("role [").count(), 4);
            assert!(!stage.contains("stage ["));
        } else {
            assert!(!stage.contains("role ["));
            let label = if name == "verify src" { "group" } else { name };
            assert!(stage.contains(&format!("stage [{label}]")));
        }
        assert_eq!(log.read(d.path(), Some(name)).unwrap(), stage);
    }
    assert!(
        !log.read_filtered(d.path(), &Filter::All)
            .unwrap()
            .contains("reply [")
    );
    assert!(
        log.read_filtered(d.path(), &Filter::Agent("verify src/ui".into()))
            .is_err()
    );
    assert!(
        log.read_filtered(d.path(), &Filter::Stage("verify src/ui".into()))
            .is_ok()
    );
}

#[test]
fn configured_unicode_agent_name_selects_its_own_log() {
    let d = tempdir().unwrap();
    fs::create_dir(d.path().join("agents")).unwrap();
    fs::write(
        d.path().join("agents/проверка.log"),
        br#"{"findings":[{"title":"Direct response"}]}"#,
    )
    .unwrap();
    record(
        &d.path().join("events.jsonl"),
        json!({"kind":"agent_activity","agent":"проверка","text":"Обновление"}),
    );
    let mut log = Transcript::default();
    assert!(log.read(d.path(), None).unwrap().contains("проверка"));
    let view = log.read(d.path(), Some("проверка")).unwrap();
    assert!(view.contains("Обновление") && view.contains("Direct response"));
}

#[test]
fn redact_wrapped_credentials_before_rendering() {
    let d = tempdir().unwrap();
    record(
        &d.path().join("events.jsonl"),
        json!({"kind":"agent_activity","agent":"a","text":"Bearer\nDemoValue42"}),
    );
    assert!(
        !Transcript::default()
            .read(d.path(), None)
            .unwrap()
            .contains("DemoValue42")
    );
}

#[test]
fn structured_jsonl_reply_can_report_zero_findings() {
    let d = tempdir().unwrap();
    fs::create_dir(d.path().join("agents")).unwrap();
    record(
        &d.path().join("agents/a.jsonl"),
        json!({"event":"result","result":{"response":"{\"findings\":[]}"}}),
    );
    assert!(
        Transcript::default()
            .read(d.path(), Some("a"))
            .unwrap()
            .contains("Замечаний нет")
    );
}

#[test]
fn active_responding_step_updates_between_events() {
    let d = tempdir().unwrap();
    fs::create_dir(d.path().join("agents")).unwrap();
    let p = d.path().join("agents/a.jsonl");
    let mut log = Transcript::default();
    record(
        &p,
        json!({"event":"step_update","step_update":{"step_type":"agent_response","step_index":1,"state":"ACTIVE","text_delta":"Читаю файл. "}}),
    );
    assert!(
        log.read(d.path(), Some("a"))
            .unwrap()
            .contains("Читаю файл.")
    );
    record(
        &p,
        json!({"event":"step_update","step_update":{"step_type":"agent_response","step_index":1,"state":"DONE","text_delta":"Проверяю тип."}}),
    );
    assert!(
        log.read(d.path(), Some("a"))
            .unwrap()
            .contains("Читаю файл. Проверяю тип.")
    );
}

#[test]
fn entries_keep_event_metadata_and_decoded_messages_across_refreshes() {
    use revmux_mac::transcript::Entry;

    let dir = tempdir().unwrap();
    let events = dir.path().join("events.jsonl");
    let mut reader = Transcript::default();
    record(
        &events,
        json!({"kind":"stage","stage":"find","at":"10:11:12"}),
    );
    let message = "Проверяю «вход» и \"роль\".\nПуть C:\\src";
    record(
        &events,
        json!({"kind":"agent_activity","agent":"Поиск","text":message}),
    );
    record(&events, json!({"kind":"stage","stage":"verify"}));
    record(
        &events,
        json!({"kind":"agent_progress","agent":"verify src","text":"run_command cargo PRIVATE"}),
    );
    let mut entries = reader.entries(dir.path(), &Filter::All).unwrap();
    assert_eq!(entries.len(), 4);
    assert_eq!(
        entries[0],
        Entry {
            at: "10:11:12".into(),
            author: "find".into(),
            kind: "Этап".into(),
            body: "".into()
        }
    );
    assert_eq!(
        entries[1],
        Entry {
            at: "".into(),
            author: "Поиск".into(),
            kind: "Сообщение".into(),
            body: message.into()
        }
    );
    assert_eq!(
        (&entries[2].author, &entries[2].kind),
        (&String::from("verify"), &String::from("Этап"))
    );
    assert_eq!(
        entries[3],
        Entry {
            at: "".into(),
            author: "verify src".into(),
            kind: "Действие".into(),
            body: "cargo".into()
        }
    );
    assert_eq!(
        reader
            .entries(dir.path(), &Filter::Stage("verify src".into()))
            .unwrap(),
        entries[3..]
    );
    assert_eq!(reader.entries(dir.path(), &Filter::All).unwrap(), entries);
    entries[1].body.clear();
    assert_eq!(
        reader.entries(dir.path(), &Filter::All).unwrap()[1].body,
        message
    );
    record(
        &events,
        json!({"kind":"agent_done","agent":"verify src","at":"PRIVATE@HOST","text":"Готово"}),
    );
    let updated = reader.entries(dir.path(), &Filter::All).unwrap();
    assert_eq!(updated.len(), 5);
    assert_eq!(updated[4].at, "");
    assert_eq!(updated[4].kind, "Завершён");
    fs::write(&events, "").unwrap();
    assert!(reader.entries(dir.path(), &Filter::All).unwrap().is_empty());
}

#[test]
fn entries_format_findings_and_separate_public_replies() {
    let dir = tempdir().unwrap();
    let stages = dir.path().join("stages");
    let agents = dir.path().join("agents");
    fs::create_dir(&stages).unwrap();
    fs::create_dir(&agents).unwrap();
    let findings = json!({"findings":[{"title":"Первая","body":"Причина\nи следствие","file":"src/я.rs","line":2,"end_line":4,"verdict":"confirmed","reason":"Проверено","fix":"Исправить","prompt":"PRIVATE"},{"title":"Вторая","body":"Bearer\nPRIVATE"}],"system":"PRIVATE"});
    let expected = "Первая\nФайл: src/я.rs:2-4\nПричина\nи следствие\nВердикт: confirmed\nОбоснование: Проверено\nИсправление: Исправить\n\nВторая\n[скрыто]";
    fs::write(stages.join("2-synthesized.json"), findings.to_string()).unwrap();
    let mut reader = Transcript::default();
    let stage = reader
        .entries(dir.path(), &Filter::Stage("synthesis".into()))
        .unwrap();
    assert_eq!(stage.len(), 1);
    assert_eq!(
        (
            stage[0].at.as_str(),
            stage[0].author.as_str(),
            stage[0].kind.as_str(),
            stage[0].body.as_str()
        ),
        ("", "synthesis", "Итог этапа", expected)
    );
    let log = agents.join("Анна.jsonl");
    record(
        &log,
        json!({"type":"assistant","timestamp":"2026-12-10T13:00:00Z","message":{"role":"assistant","content":[{"type":"thinking","thinking":"PRIVATE"},{"type":"text","text":"Первый ответ\nсо второй строкой"}]}}),
    );
    record(
        &log,
        json!({"event":"result","result":{"response":findings.to_string()}}),
    );
    record(
        &log,
        json!({"event":"result","result":{"response":"{\"type\":\"system\",\"text\":\"PRIVATE\"}"}}),
    );
    let entries = reader
        .entries(dir.path(), &Filter::Agent("Анна".into()))
        .unwrap();
    assert_eq!(entries.len(), 2);
    assert!(
        entries
            .iter()
            .all(|e| e.author == "Анна" && e.kind == "Ответ участника")
    );
    assert_eq!(entries[0].at, "2026-12-10T13:00:00Z");
    assert_eq!(entries[0].body, "Первый ответ\nсо второй строкой");
    assert_eq!(entries[1].body, expected);
}

#[test]
fn entries_bound_fields_and_keep_the_recent_utf8_tail_of_a_large_result() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("events.jsonl");
    let mut reader = Transcript::default();
    record(
        &path,
        json!({"kind":"agent_activity","agent":"А","text":"я".repeat(2500)}),
    );
    assert_eq!(
        reader.entries(dir.path(), &Filter::All).unwrap()[0].body,
        "я".repeat(2400)
    );
    let mut findings = vec![json!({"title":"Раннее","body":"☀".repeat(1500)}); 36];
    findings.push(json!({"title":"Последнее"}));
    record(
        &path,
        json!({"kind":"findings","agent":"Б","findings":findings}),
    );
    let entries = reader.entries(dir.path(), &Filter::All).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].kind, "Результат");
    assert!(entries[0].body.ends_with("\n\nПоследнее"));
    let text = reader.read_filtered(dir.path(), &Filter::All).unwrap();
    assert!(text.len() <= 128 * 1024 && text.starts_with("…\n"));
    assert!(text.contains(&entries[0].body));
}

#[test]
fn event_text_is_redacted_before_showing_fields_and_plain_arrays_remain_visible() {
    let dir = tempdir().unwrap();
    let events = dir.path().join("events.jsonl");
    let sensitive = json!({"findings":[{"title":"Authorization: Bearer","body":"DemoValue42"}]});
    for text in [sensitive.to_string(), "[1, 2, 3]".into()] {
        record(
            &events,
            json!({"kind":"agent_activity","agent":"a","text":text}),
        );
    }
    let filter = Filter::Agent("a".into());
    fs::create_dir(dir.path().join("agents")).unwrap();
    let log = dir.path().join("agents/a.jsonl");
    for text in ["[1, 2, 3]", r#"[{"type":"system","text":"PRIVATE"}]"#] {
        record(
            &log,
            json!({"type":"item.completed","item":{"type":"agent_message","text":text}}),
        );
    }
    let mut reader = Transcript::default();
    let rows = reader.entries(dir.path(), &filter).unwrap();
    assert_eq!(
        rows.iter().map(|e| e.body.as_str()).collect::<Vec<_>>(),
        ["[скрыто]", "[1, 2, 3]", "[1, 2, 3]"]
    );
    let legacy = reader.read_filtered(dir.path(), &filter).unwrap();
    assert!(!legacy.contains("DemoValue42") && !legacy.contains("PRIVATE"));
}

#[test]
fn finding_metadata_does_not_hide_a_full_stage_snapshot() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("stages")).unwrap();
    fs::write(
        dir.path().join("stages/3-verified.json"),
        r#"{"findings":[{"title":"Полный результат","file":" ","line":10,"fix":"  "}]}"#,
    )
    .unwrap();
    record(
        &dir.path().join("events.jsonl"),
        json!({"kind":"findings","agent":"verify","findings":[{"file":"src/ui.rs","severity":"major","body":" "}]}),
    );
    let entries = Transcript::default()
        .entries(dir.path(), &Filter::Stage("verify".into()))
        .unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].body, "Файл: src/ui.rs\nВажность: major");
    assert_eq!(entries[1].body, "Полный результат");
}

#[test]
fn display_limit_drops_a_header_if_its_last_character_does_not_fit() {
    let dir = tempdir().unwrap();
    let events = dir.path().join("events.jsonl");
    record(
        &events,
        json!({"kind":"agent_activity","agent":"a","text":"я"}),
    );
    // Leave space for the older header and only one byte of its Cyrillic message.
    let size = 128 * 1024 - "…\n—  a  Сообщение  \n—  a  Результат  \n".len() - 1;
    let mut findings = vec![json!({"title":"x".repeat(2000)}); size / 2002];
    findings.push(json!({"title":"x".repeat(size % 2002)}));
    record(
        &events,
        json!({"kind":"findings","agent":"a","findings":findings}),
    );
    let entries = Transcript::default()
        .entries(dir.path(), &Filter::All)
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].body.len(), size);
}
