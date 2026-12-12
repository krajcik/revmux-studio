use revmux_mac::transcript::Transcript;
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
