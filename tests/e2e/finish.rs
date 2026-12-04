//! `cancel --mode finish`: a member lets its live turn close and then ends,
//! reported as cancelled, without opening another turn of either party — and
//! without a process signalled or reaped on the way.
//!
//! Each journey holds a real turn open with the harness double's own `fake:`
//! gates, asks the run to finish while that turn is live, then releases it, and
//! reads the outcome off the run's stream, its record, and the report kept in
//! the member's scratch.

// llmlint: ignore-file[e2e_not_mocked] the same declaration its sibling journey
// files carry, and for the same reason — see tests/e2e/support.rs: the paid
// harness process is the one sanctioned double, replaced at oneharness's own
// `ONEHARNESS_BIN_<ID>` seam. This binary, `oneharness`, and the onejudge engine
// it links are the real ones, and so is the library `cancel` a journey calls.

use std::path::Path;
use std::process::Child;

use oneagentgraph::run::{CancelMode, CancelScope, RunId, SIGNAL_DIR};
use oneagentgraph::scratch::stamped_for;
use serde_json::Value;

use crate::support::{
    fake_harness, graph_with, single_sided_graph, until, Workspace, FAKE_HARNESS_KEY,
};
use crate::two_party::{
    base_without_done_when, exit_of, held_worker, of, run_id, stream, turns_of, until_held,
    KEEP_GOING,
};

/// Start this workspace's graph on `task`, leaving it running.
fn spawn(workspace: &Workspace, task: &str) -> Child {
    let dir = workspace.dir().display().to_string();
    workspace.spawn_with(&["run", "./graph.yaml", "--task", task, "--dir", &dir], &[])
}

/// `<path>.entered`, which `fake:supervisor-hold=<path>` writes as the
/// supervisor's turn begins.
fn entered(gate: &Path) -> std::path::PathBuf {
    gate.with_file_name(format!(
        "{}.entered",
        gate.file_name().expect("a gate").to_string_lossy()
    ))
}

/// `cancel RUN MEMBER --mode finish`, through the command line.
fn finish_by_command(workspace: &Workspace, id: &str) {
    let cancelled = workspace.run(&["cancel", id, "worker", "--mode", "finish"]);
    cancelled.expect_code(0);
    assert_eq!(cancelled.stdout, format!("{id}: cancelled member worker\n"));
    assert!(cancelled.stderr.is_empty(), "{}", cancelled.stderr);
}

/// [`run::cancel`](oneagentgraph::run::cancel) with [`CancelMode::Finish`] over
/// the whole run, the way a library caller reaches it.
fn finish_by_library(workspace: &Workspace, id: &str) {
    let run = RunId::parse(id).expect("a run id");
    let signalled = oneagentgraph::run::cancel(
        &workspace.state().join(id),
        &run,
        &CancelScope::run(),
        CancelMode::Finish,
    )
    .expect("the finish is written");
    assert_eq!(signalled, 0, "a finish signalled a process");
}

/// Everything a finished member is: dead by the `cancelled` cause and never
/// condemned, never settled, recorded so, and its report kept in its scratch.
/// Answers that report.
fn assert_finished(workspace: &Workspace, member: &str, events: &[Value]) -> Value {
    let died = of(events, "member-died", member);
    assert_eq!(died.len(), 1, "{events:?}");
    assert_eq!(died[0]["payload"]["cause"], "cancelled", "{died:?}");
    // `provider-failure` is the rule a cancel that no watchdog condemned dies
    // by — the one a stop at a hold has always recorded; `signalled` would be a
    // member stopped where it stood.
    assert_eq!(died[0]["payload"]["rule"], "provider-failure", "{died:?}");
    assert!(
        of(events, "member-settled", member).is_empty(),
        "{events:?}"
    );
    assert_eq!(
        workspace.record()["members"][member],
        "died (provider-failure)"
    );
    let report: Value = serde_json::from_str(&workspace.member_file(member, "report.json"))
        .expect("the kept report is JSON");
    let detail = died[0]["payload"]["detail"].as_str().expect("a detail");
    assert!(detail.contains("asked to finish"), "{detail}");
    assert!(detail.contains("report.json"), "{detail}");
    report
}

/// No stop was written beside the finish: the member was asked to finish and
/// nothing else, so nothing could have condemned it.
fn assert_only_finish_signalled(workspace: &Workspace, id: &str) {
    let signals = workspace.state().join(id).join(SIGNAL_DIR);
    for stop in ["stop", "worker.stop"] {
        assert!(!signals.join(stop).exists(), "{stop} was written");
    }
}

/// Live processes stamped for `id`'s `member`.
fn live(workspace: &Workspace, id: &str, member: &str) -> usize {
    let scratch = workspace.state().join(id).join("members").join(member);
    stamped_for(&scratch.display().to_string()).len()
}

/// The worker turn live when the finish lands closes, with the worker's reply
/// on the stream and in the kept transcript, and no supervisor turn opens.
fn a_live_worker_turn_closes_and_nothing_opens_after_it(finish: fn(&Workspace, &str)) {
    let workspace = Workspace::new();
    let began = workspace.at("began");
    let release = workspace.at("release");
    let child = spawn(
        &workspace,
        &format!(
            "fake:should-fail fake:entered={} fake:hold={}",
            began.display(),
            release.display()
        ),
    );
    until("the worker's turn to begin", || began.exists());
    let id = run_id(&workspace);
    until("the worker's harness to be stamped", || {
        live(&workspace, &id, "worker") > 0
    });

    finish(&workspace, &id);
    assert_only_finish_signalled(&workspace, &id);
    // Asked, not reaped: the turn's harness is still running.
    assert!(
        live(&workspace, &id, "worker") > 0,
        "a finish reaped the live turn"
    );
    std::fs::write(&release, "go").expect("release the turn");

    let (code, stderr) = exit_of(child);
    assert_eq!(code, Some(1), "{stderr}");
    let events = stream(&workspace);
    assert_eq!(
        turns_of(&events, "worker", "assistant", "turn-started").len(),
        1
    );
    assert_eq!(
        turns_of(&events, "worker", "assistant", "turn-completed").len(),
        1,
        "the live worker turn did not run to its close: {events:?}"
    );
    assert!(
        turns_of(&events, "worker", "user", "turn-started").is_empty(),
        "a supervisor turn opened after the finish: {events:?}"
    );
    let report = assert_finished(&workspace, "worker", &events);
    assert_eq!(report["stopped_early"], true, "{report}");
    let transcript = report["transcript"].to_string();
    assert!(
        transcript.contains("assistant"),
        "the closed worker turn is not in the kept transcript: {transcript}"
    );
}

#[test]
fn a_finish_by_command_lets_the_live_worker_turn_close_and_opens_no_supervisor_turn() {
    a_live_worker_turn_closes_and_nothing_opens_after_it(finish_by_command);
}

#[test]
fn a_finish_by_library_lets_the_live_worker_turn_close_and_opens_no_supervisor_turn() {
    a_live_worker_turn_closes_and_nothing_opens_after_it(finish_by_library);
}

/// A finish that lands while the supervisor is deciding lets that decision
/// close — published on the stream, the transcript's last word — and opens no
/// further worker turn.
#[test]
fn a_finish_during_the_supervisor_turn_lets_it_close_and_opens_no_further_turn() {
    let workspace = Workspace::new();
    let gate = workspace.at("supervisor");
    let child = spawn(
        &workspace,
        &format!("fake:should-fail fake:supervisor-hold={}", gate.display()),
    );
    until("the supervisor's turn to begin", || entered(&gate).exists());
    let id = run_id(&workspace);

    finish_by_command(&workspace, &id);
    assert_only_finish_signalled(&workspace, &id);
    assert!(
        live(&workspace, &id, "worker") > 0,
        "a finish reaped the live supervisor turn"
    );
    std::fs::write(&gate, "go").expect("release the supervisor");

    let (code, stderr) = exit_of(child);
    assert_eq!(code, Some(1), "{stderr}");
    let events = stream(&workspace);
    for (role, kind) in [
        ("assistant", "turn-started"),
        ("assistant", "turn-completed"),
        ("user", "turn-started"),
        ("user", "turn-completed"),
    ] {
        assert_eq!(
            turns_of(&events, "worker", role, kind).len(),
            1,
            "{role} {kind}: {events:?}"
        );
    }
    assert_eq!(
        turns_of(&events, "worker", "user", "turn-message").len(),
        1,
        "the supervisor's closed turn is not on the stream: {events:?}"
    );
    let report = assert_finished(&workspace, "worker", &events);
    // The kept transcript runs through the supervisor turn the finish let
    // close: the worker's reply, then the supervisor's own words as its last
    // entry — exactly once, and nothing after them.
    let messages = report["transcript"]["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("a transcript of messages: {report}"));
    let roles: Vec<&str> = messages
        .iter()
        .map(|message| message["role"].as_str().expect("a role"))
        .collect();
    assert_eq!(roles, ["user", "assistant", "user"], "{report}");
    assert_eq!(messages[1]["content"], "working on it", "{report}");
    assert_eq!(
        messages[2]["content"], "verify it before you call it done",
        "the closed supervisor turn is not the kept transcript's last entry: {report}"
    );
}

/// A single-party member's turn runs to its end, and its clock — which would
/// fire it again every second, and as a foreground member keep the run open
/// for it — fires nothing further.
#[test]
fn a_finish_lets_a_single_party_turn_run_to_its_end_and_fires_nothing_further() {
    let workspace = Workspace::new();
    workspace.graph(&graph_with(
        concat!(
            "version: 8\nname: node-scope\n",
            "env: {}\n",
            "members:\n  reporter:\n    kind: oneharness\n",
            "    oneharness_config: ./oneharness.toml\n",
            "    schedule: {every: 1}\n",
            "    background: false\n",
        ),
        &[(FAKE_HARNESS_KEY, fake_harness())],
    ));
    let began = workspace.at("began");
    let release = workspace.at("release");
    let child = spawn(
        &workspace,
        &format!(
            "fake:complete-now fake:entered={} fake:hold={}",
            began.display(),
            release.display()
        ),
    );
    until("the reporter's turn to begin", || began.exists());
    let id = run_id(&workspace);
    until("the reporter's harness to be stamped", || {
        live(&workspace, &id, "reporter") > 0
    });

    let cancelled = workspace.run(&["cancel", &id, "--mode", "finish"]);
    cancelled.expect_code(0);
    assert_eq!(cancelled.stdout, format!("{id}: cancelled\n"));
    let signals = workspace.state().join(&id).join(SIGNAL_DIR);
    assert!(signals.join("finish").exists());
    assert!(!signals.join("stop").exists());
    assert!(
        live(&workspace, &id, "reporter") > 0,
        "a finish reaped the live turn"
    );
    std::fs::write(&release, "go").expect("release the turn");

    let (code, stderr) = exit_of(child);
    assert_eq!(code, Some(1), "{stderr}");
    let events = stream(&workspace);
    assert_eq!(
        of(&events, "turn-started", "reporter").len(),
        1,
        "a turn opened after the finish: {events:?}"
    );
    assert_eq!(
        of(&events, "turn-completed", "reporter").len(),
        1,
        "the live turn did not run to its end: {events:?}"
    );
    assert_finished(&workspace, "reporter", &events);
}

/// A single-party turn that fails after the finish landed is still the cancel
/// it was asked for: reported cancelled, never as the provider failure its
/// chain would otherwise have died of.
#[test]
fn a_finished_single_party_turn_that_fails_is_reported_cancelled() {
    let workspace = Workspace::new();
    workspace.graph(&single_sided_graph(&fake_harness()));
    let began = workspace.at("began");
    let release = workspace.at("release");
    // After the hold, the double refuses its first launch as a rate limit — and
    // this chain has no candidate to step to.
    let child = spawn(
        &workspace,
        &format!(
            "fake:entered={} fake:hold={} fake:activity-fallback={}",
            began.display(),
            release.display(),
            workspace.at("refused").display()
        ),
    );
    until("the reporter's turn to begin", || began.exists());
    let id = run_id(&workspace);

    let cancelled = workspace.run(&["cancel", &id, "reporter", "--mode", "finish"]);
    cancelled.expect_code(0);
    std::fs::write(&release, "go").expect("release the turn");

    let (code, stderr) = exit_of(child);
    assert_eq!(code, Some(1), "{stderr}");
    let events = stream(&workspace);
    assert!(
        workspace.at("refused").exists(),
        "the turn never reached its refusal"
    );
    assert!(
        of(&events, "turn-completed", "reporter").is_empty(),
        "a failed turn was closed as one that completed: {events:?}"
    );
    assert_finished(&workspace, "reporter", &events);
}

/// A clock idle between firings, asked to finish, has no turn to let close: it
/// fires nothing further and the run it was holding open ends, with the member
/// recorded by the firing it last took — exactly as a stop leaves it.
#[test]
fn a_finish_while_a_clock_is_idle_fires_nothing_further() {
    let workspace = Workspace::new();
    workspace.graph(&graph_with(
        concat!(
            "version: 8\nname: node-scope\n",
            "env: {}\n",
            "members:\n  reporter:\n    kind: oneharness\n",
            "    oneharness_config: ./oneharness.toml\n",
            "    schedule: {every: 3600, start_after: 0}\n",
            "    background: false\n",
        ),
        &[(FAKE_HARNESS_KEY, fake_harness())],
    ));
    let child = spawn(&workspace, "fake:complete-now report");
    until("the reporter's first firing to settle", || {
        !of(&stream(&workspace), "member-settled", "reporter").is_empty()
    });
    let id = run_id(&workspace);

    workspace
        .run(&["cancel", &id, "reporter", "--mode", "finish"])
        .expect_code(0);

    let (code, stderr) = exit_of(child);
    assert_eq!(code, Some(0), "{stderr}");
    let events = stream(&workspace);
    assert_eq!(
        of(&events, "turn-started", "reporter").len(),
        1,
        "the clock fired after the finish: {events:?}"
    );
    assert!(of(&events, "member-died", "reporter").is_empty());
    assert_eq!(workspace.record()["members"]["reporter"], "settled");
}

/// A paced conversation asked to finish at its hold ends there, as a stop
/// would, and is never condemned for it.
#[test]
fn a_finish_at_a_hold_ends_the_conversation_without_condemning_it() {
    let workspace = Workspace::new();
    workspace.write("base.yaml", &base_without_done_when(""));
    workspace.graph(&held_worker(60, 3, "    background: false\n"));
    let child = spawn(&workspace, KEEP_GOING);
    until_held(&workspace, 1);
    let id = run_id(&workspace);

    finish_by_command(&workspace, &id);
    assert_only_finish_signalled(&workspace, &id);

    let (code, stderr) = exit_of(child);
    assert_eq!(code, Some(1), "{stderr}");
    let events = stream(&workspace);
    assert_eq!(
        turns_of(&events, "worker", "assistant", "turn-started").len(),
        1,
        "a turn opened after the finish: {events:?}"
    );
    assert_finished(&workspace, "worker", &events);
}

/// A stop sent after a finish still stops the live turn where it stands — the
/// member condemned, exactly as a stop alone condemns it — rather than waiting
/// for the turn the finish was letting close.
#[test]
fn a_stop_after_a_finish_still_condemns_the_live_turn() {
    let workspace = Workspace::new();
    let began = workspace.at("began");
    let child = spawn(
        &workspace,
        &format!(
            "fake:should-fail fake:entered={} fake:hold={}",
            began.display(),
            workspace.at("never").display()
        ),
    );
    until("the worker's turn to begin", || began.exists());
    let id = run_id(&workspace);

    finish_by_command(&workspace, &id);
    workspace
        .run(&["cancel", &id, "worker", "--mode", "stop"])
        .expect_code(0);

    let (code, stderr) = exit_of(child);
    assert_eq!(code, Some(1), "{stderr}");
    let events = stream(&workspace);
    let died = of(&events, "member-died", "worker");
    assert_eq!(died.len(), 1, "{events:?}");
    assert_eq!(died[0]["payload"]["rule"], "signalled", "{died:?}");
    assert!(
        turns_of(&events, "worker", "assistant", "turn-completed").is_empty(),
        "the stopped turn ran to its close: {events:?}"
    );
}

/// A kill sent after a finish still reaps the live turn's process tree and
/// counts what it signalled.
#[test]
fn a_kill_after_a_finish_still_reaps_the_live_turn() {
    let workspace = Workspace::new();
    let began = workspace.at("began");
    let child = spawn(
        &workspace,
        &format!(
            "fake:should-fail fake:entered={} fake:hold={}",
            began.display(),
            workspace.at("never").display()
        ),
    );
    until("the worker's turn to begin", || began.exists());
    let id = run_id(&workspace);
    until("the worker's harness to be stamped", || {
        live(&workspace, &id, "worker") > 0
    });

    finish_by_library(&workspace, &id);
    let killed = workspace.run(&["cancel", &id, "--mode", "kill"]);
    killed.expect_code(0);
    let signalled: usize = killed
        .stdout
        .trim()
        .strip_prefix(&format!("{id}: cancelled, "))
        .and_then(|rest| rest.strip_suffix(" process(es) signalled"))
        .and_then(|count| count.parse().ok())
        .unwrap_or_else(|| panic!("an unexpected answer: {}", killed.stdout));
    assert!(signalled > 0, "{}", killed.stdout);
    until("the reaped tree to be gone", || {
        live(&workspace, &id, "worker") == 0
    });

    let (code, stderr) = exit_of(child);
    assert_eq!(code, Some(1), "{stderr}");
    let events = stream(&workspace);
    assert!(
        turns_of(&events, "worker", "assistant", "turn-completed").is_empty(),
        "the killed turn ran to its close: {events:?}"
    );
}
