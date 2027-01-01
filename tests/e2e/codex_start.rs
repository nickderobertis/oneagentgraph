//! A member whose agent is Codex, on the shared app-server oneharness runs its
//! turns on, and the history record that says how each turn started.
//!
// llmlint: ignore-block[e2e_not_mocked] the paid harness process is the one seam
// this suite fakes, at oneharness's own `ONEHARNESS_BIN_<ID>`: the double serves
// Codex's `app-server` protocol on the real socket the real `oneharness` dials.

use oneharness_core::domain::history::{HistoryRecord, TurnStartup};
use oneharness_core::io::history;
use serde_json::{json, Value};

use crate::support::{
    fake_harness, make_executable, recorded_documents, two_party_graph, until, Run, Workspace,
};

const CODEX_CHAIN: &str = "run_mode = \"fallback\"\nharnesses = [\"codex\"]\n";

/// The double as a `codex` that still knows where its coverage profile goes.
///
/// oneharness starts a shared server with only the environment Codex reads, which
/// drops `LLVM_PROFILE_FILE`: every line the server ran would count as missed.
fn codex(workspace: &Workspace) -> String {
    let profile = std::env::var("LLVM_PROFILE_FILE").map_or_else(
        |_| String::new(),
        |file| format!("LLVM_PROFILE_FILE='{file}' "),
    );
    let script = workspace.write(
        "codex.sh",
        &format!("#!/bin/sh\n{profile}exec '{}' \"$@\"\n", fake_harness()),
    );
    make_executable(&script);
    script.display().to_string()
}

/// Remove the workspace, which is what ends its server, and wait until it has:
/// the server writes its coverage profile as it exits.
fn close(workspace: Workspace, server_pid: &Value) {
    let pid = server_pid
        .as_u64()
        .expect("the server's pid is a number")
        .to_string();
    drop(workspace);
    until("the shared app-server to exit with its workspace", || {
        !std::process::Command::new("kill")
            .args(["-0", &pid])
            .stderr(std::process::Stdio::null())
            .status()
            .expect("kill runs")
            .success()
    });
}

/// Run a worker on Codex for two turns: the task, then `next`, which the
/// supervisor sends it back with.
fn run_two_codex_turns(workspace: &Workspace, next: &str) -> Run {
    workspace.write("oneharness.toml", CODEX_CHAIN);
    workspace.graph(&two_party_graph(
        &fake_harness(),
        &[("ONEHARNESS_BIN_CODEX", codex(workspace))],
    ));
    let next_turn = workspace.write("next-turn", next);
    workspace.run_task(&format!(
        "fake:next-turn={} fake:record-codex-turn={} take the first step",
        next_turn.display(),
        workspace.at("codex-turns").display(),
    ))
}

/// The turns the app-server began, in order.
fn served(workspace: &Workspace) -> Vec<Value> {
    recorded_documents(&workspace.read("codex-turns"))
}

/// The history record each of the run's Codex session events points at, in order.
fn codex_records(run: &Run) -> Vec<HistoryRecord> {
    run.of_kind("oneharness-session")
        .iter()
        .map(|event| &event["payload"])
        .filter(|payload| payload["identity"] == "codex")
        .map(|payload| {
            let store = history::resolve_dir(payload["history_dir"].as_str())
                .expect("the event names a store");
            let id = payload["history_id"]
                .as_str()
                .expect("the event names a record")
                .parse()
                .expect("a history id");
            history::find_record_by_id(&store, id).expect("the event's record reads back")
        })
        .collect()
}

#[test]
fn a_codex_member_resumes_on_the_shared_app_server_and_records_how_each_turn_started() {
    let workspace = Workspace::new();
    let run = run_two_codex_turns(
        &workspace,
        &format!(
            "fake:complete-now fake:record-codex-turn={}",
            workspace.at("codex-turns").display()
        ),
    );
    run.expect_code(0);
    let settled = run.of_kind("member-settled");
    assert_eq!(settled.len(), 1, "{:?}", run.kinds());
    assert_eq!(settled[0]["payload"]["completed"], json!(true));

    let served = served(&workspace);
    assert_eq!(served.len(), 2, "{served:?}");
    assert_eq!(served[0]["server_pid"], served[1]["server_pid"]);
    assert_eq!(served[0]["thread"], served[1]["thread"]);
    assert_eq!(served[0]["opening"], json!({"method": "thread/start"}));
    // Asked for its past turns, Codex opens a thread slower with every compaction.
    assert_eq!(
        served[1]["opening"],
        json!({"method": "thread/resume", "exclude_turns": true})
    );

    let records = codex_records(&run);
    assert_eq!(records.len(), 2, "{:?}", run.kinds());
    for record in records {
        let Some(TurnStartup {
            server_ready_ms: Some(server_ready),
            thread_open_sent_ms: Some(thread_open_sent),
            thread_opened_ms: Some(thread_opened),
            turn_started_ms: Some(turn_started),
        }) = record.startup
        else {
            panic!("an instant is missing: {:?}", record.startup);
        };
        assert!(
            [server_ready, thread_open_sent, thread_opened, turn_started].is_sorted(),
            "{:?}",
            record.startup
        );
    }
    close(workspace, &served[0]["server_pid"]);
}

#[test]
fn a_codex_member_whose_server_dies_under_the_resumed_turn_dies_with_its_start_recorded() {
    let workspace = Workspace::new();
    let run = run_two_codex_turns(&workspace, "fake:codex-server-dies");
    run.expect_code(1);
    let died = run.of_kind("member-died");
    assert_eq!(died.len(), 1, "{:?}", run.kinds());
    assert!(
        died[0]["payload"].to_string().contains("app-server-lost"),
        "{}",
        died[0]
    );

    let records = codex_records(&run);
    assert_eq!(records.len(), 2, "{:?}", run.kinds());
    assert!(
        records[1]
            .startup
            .is_some_and(|startup| startup.thread_opened_ms.is_some()),
        "the lost turn keeps the instants it reached: {:?}",
        records[1].startup
    );
}
// llmlint: ignore-end[e2e_not_mocked]
