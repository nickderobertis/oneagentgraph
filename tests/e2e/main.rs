//! End-to-end journeys against the compiled binary.
//!
//! Every journey here spawns the real `oneagentgraph` executable as a subprocess
//! and asserts on its exit code, stdout, and stderr — the way a user reaches it.
//! Behind it run the real `onejudge` CLI and the real `oneharness` CLI, also as
//! subprocesses. The **only** thing standing in for something real is the paid
//! harness process, replaced at oneharness's own `ONEHARNESS_BIN_<ID>` seam by
//! this crate's `test-doubles` stand-in, because a model turn is the one genuinely
//! external thing a gate cannot run for free.
//!
//! The journeys themselves are ported from `ai-orchestrator/tests/e2e/`, which is
//! where the accumulated failure knowledge of this system lives — each is named
//! after the thing that once broke.

// llmlint: ignore-block[expensive_tests_stay_behind_their_own_edge] every journey
// in this crate lives behind the one `e2e` edge, by the design AGENTS.md states —
// a journey is a compiled-binary run with the fake harness, and these cost what
// the scheduler journeys beside them cost (a few seconds each, in parallel). A
// second edge for one module would be a target nothing else in the workspace
// has, and `just check` would still run both.
mod background;
// llmlint: ignore-end[expensive_tests_stay_behind_their_own_edge]
// llmlint: ignore-block[e2e_not_mocked] the journeys are in
// tests/e2e/codex_start.rs, which declares this itself: the double stands in only
// for the paid harness process, Codex, at oneharness's own `ONEHARNESS_BIN_<ID>`
// seam, and the real `oneharness` is what starts it and dials its socket. This
// line only names the module.
// llmlint: ignore[expensive_tests_stay_behind_their_own_edge] on the terms the
// declaration above `background` states: two short runs of the same doubled
// harness, in parallel, in the crate's one e2e target.
#[cfg(unix)]
mod codex_start;
// llmlint: ignore-end[e2e_not_mocked]
mod dispatch;
mod events;
// llmlint: ignore-block[expensive_tests_stay_behind_their_own_edge] on the terms
// the declaration above `background` states: this crate has exactly one e2e
// target, and these journeys cost what the `two_party` journeys beside them
// cost — one short run of the same doubled harness each, in parallel.
mod finish;
// llmlint: ignore-end[expensive_tests_stay_behind_their_own_edge]
// llmlint: ignore-block[expensive_tests_stay_behind_their_own_edge] on the terms
// the declaration above `background` states: this crate has exactly one e2e
// target, and this journey costs what its siblings do — one short run of the
// same doubled harness under a trace, about half a second.
#[cfg(target_os = "linux")]
mod history_store;
// llmlint: ignore-end[expensive_tests_stay_behind_their_own_edge]
mod interrupt;
// llmlint: ignore-block[e2e_not_mocked] the journeys are in
// tests/e2e/continues.rs, which declares the paid-harness seam itself. Its
// `oneharness_bin` wrapper is the run's own input — the binary a caller names —
// and it executes the real `oneharness` for every verb except a `session
// context` or `compact` answer a journey is about that the real binary at the
// pinned release cannot be made to produce on demand (the module lists them). The run under test
// spawns it, reads its exit status and output, and decides from them exactly
// as it does from the real binary's. This line only names the module.
// The journeys drive a POSIX-shell `oneharness_bin` wrapper; see the module.
#[cfg(unix)]
mod continues;
// llmlint: ignore[expensive_tests_stay_behind_their_own_edge] these journeys
// drive this binary end to end, which is this tier's edge: every one reads what
// a change to the crate can break. Their two slow waits are the stall bound's
// own seconds and twenty fresh domains of one concurrent journey.
mod sealed;
// The idle-compaction journeys drive the same POSIX-shell `oneharness_bin`
// wrapper `continues` does, for the same reason.
// llmlint: ignore-block[expensive_tests_stay_behind_their_own_edge] on the terms
// the declaration above `background` states: this crate has exactly one e2e
// target, and these journeys cost what the paced `two_party` journeys beside
// them cost — one short paced run of the same doubled harness each, in parallel.
#[cfg(unix)]
mod idle_compact;
// llmlint: ignore-end[expensive_tests_stay_behind_their_own_edge]
// llmlint: ignore-end[e2e_not_mocked]
// llmlint: ignore-block[e2e_not_mocked] the same declaration `mod panel;` below
// carries, for the same reason: the journeys are in tests/e2e/judge_only.rs,
// which declares it itself — the paid harness process is the one sanctioned
// double, replaced at oneharness's own `ONEHARNESS_BIN_<ID>` seam, and the
// `llmlint` its graphs name is an input the graph supplies. This line only
// names the module.
mod judge_only;
// llmlint: ignore-end[e2e_not_mocked]
mod library;
mod liveness;
// llmlint: ignore-block[e2e_not_mocked] the journeys are in tests/e2e/note.rs,
// which carries this declaration itself on the terms all ten of its siblings do:
// the paid harness process is the one double this suite sanctions, replaced at
// oneharness's own `ONEHARNESS_BIN_<ID>` seam, and everything else in those
// journeys is real. This line only names the module; it is here because a
// declaration in the file that owns the journeys does not reach the line that
// declares it.
//
// llmlint: ignore-block[expensive_tests_stay_behind_their_own_edge] and the same
// again for the same reason: `tests/e2e/note.rs` carries that declaration too,
// on the terms all eleven journey files share — this crate has exactly one e2e
// target (`[[test]] name = "e2e"` in Cargo.toml), so there is no narrower edge
// for these to sit behind and no way to make one without splitting that target,
// which is a change to how the whole suite is scheduled rather than anything
// this line decides. These journeys cost what their siblings cost: each drives
// one short run of the same doubled harness, and the whole file finishes in
// under a second.
mod note;
// llmlint: ignore-end[expensive_tests_stay_behind_their_own_edge]
// llmlint: ignore-end[e2e_not_mocked]
mod origin;
// llmlint: ignore-block[e2e_not_mocked] the same declaration `mod note;` above
// carries, for the same reason: the journeys are in tests/e2e/panel.rs, which
// declares it itself on the terms every journey file shares — the paid harness
// process is the one double this suite sanctions, replaced at oneharness's own
// `ONEHARNESS_BIN_<ID>` seam. The `llmlint` and the command judge those graphs
// name are *inputs* the graph supplies — a `bin` and an argv, on the `pre_turn`
// view double's terms — and real oneagentgraph composes them onto the real
// onejudge panel, which probes, spawns, and reads them exactly as it would the
// programs an operator names. This line only names the module; a declaration
// in the file that owns the journeys does not reach the line that declares it.
mod panel;
// llmlint: ignore-end[e2e_not_mocked]
mod preturn;
mod remote;
// llmlint: ignore-block[e2e_not_mocked] the same declaration `mod note;` above
// carries, for the same reason: the journeys are in
// tests/e2e/required_skills.rs, which declares it itself on the terms every
// journey file shares — the paid harness process is the one double this suite
// sanctions, replaced at oneharness's own `ONEHARNESS_BIN_<ID>` seam, and
// everything else in those journeys is real. This line only names the module.
//
// llmlint: ignore-block[expensive_tests_stay_behind_their_own_edge] on the terms
// the declaration above `background` states: this crate has exactly one e2e
// target, and these journeys cost what the `two_party` journeys beside them
// cost — at most one short run of the same doubled harness each, in parallel.
mod required_skills;
// llmlint: ignore-end[expensive_tests_stay_behind_their_own_edge]
// llmlint: ignore-end[e2e_not_mocked]
mod scheduler;
// llmlint: ignore-block[e2e_not_mocked] the same declaration `mod note;` above
// carries, for the same reason: the journeys are in
// tests/e2e/scheduled_notes.rs, which declares it itself on the terms every
// journey file shares — the paid harness process is the one double this suite
// sanctions, replaced at oneharness's own `ONEHARNESS_BIN_<ID>` seam, and
// everything else in those journeys is real. This line only names the module.
//
// llmlint: ignore-block[expensive_tests_stay_behind_their_own_edge] and the same
// again for the same reason: this crate has exactly one e2e target, so there is
// no narrower edge for these to sit behind. Each journey is one short run of the
// doubled harness, held only until the journey releases its gate.
mod scheduled_notes;
// llmlint: ignore-end[expensive_tests_stay_behind_their_own_edge]
// llmlint: ignore-end[e2e_not_mocked]
mod selection;
mod session;
mod support;
// llmlint: ignore-block[e2e_not_mocked] Only the paid harness is doubled at
// ONEHARNESS_BIN_<ID>, the seam AGENTS.md explicitly sanctions. The graph CLI,
// released oneharness CLI, linked onejudge engine, transcript store and public
// text renderer all run for real in these journeys.
mod transcript;
// llmlint: ignore-end[e2e_not_mocked]
// llmlint: ignore-block[e2e_not_mocked] the same declaration `mod note;` above
// carries, for the same reason: the journeys are in tests/e2e/two_party.rs,
// which declares it itself on the terms every journey file shares — the paid
// harness process is the one double this suite sanctions, replaced at
// oneharness's own `ONEHARNESS_BIN_<ID>` seam, and everything else in those
// journeys is real. This line only names the module; a declaration in the file
// that owns the journeys does not reach the line that declares it.
//
// llmlint: ignore-block[expensive_tests_stay_behind_their_own_edge] and the same
// again for the same reason: `tests/e2e/two_party.rs` declares it itself, on
// the terms every journey file shares — this crate has exactly one e2e target,
// so there is no narrower edge for these to sit behind and no way to make one
// without splitting that target. These journeys cost what the scheduler
// journeys beside them cost: a hold of a few seconds each, in parallel, and the
// file finishes in seconds.
mod two_party;
// llmlint: ignore-end[expensive_tests_stay_behind_their_own_edge]
// llmlint: ignore-end[e2e_not_mocked]
mod verbs;

use assert_cmd::Command;
use predicates::prelude::*;

/// clap's exit code for a usage error — a command line the surface does not
/// accept, rejected before anything is attempted. It coincides with the
/// contract's `2` for an invalid config, and deliberately so: both are "this
/// invocation was never going to run."
const USAGE_ERROR: i32 = 2;

/// The compiled binary under test, resolved by cargo rather than by PATH.
fn oneagentgraph() -> Command {
    Command::new(env!("CARGO_BIN_EXE_oneagentgraph"))
}

/// Every command the surface is expected to carry, taken from the published
/// smoke script's own list.
///
/// Read from the script rather than from `docs/contract.md` on purpose: this is
/// one link in a chain, and `tests/contract.rs` owns the other — it holds that
/// script's list to the contract document. So the document is parsed in exactly
/// one place, the script in exactly one place, and `--help` is held to both
/// transitively. A second parser of the contract here is the drift this whole
/// arrangement exists to prevent.
fn expected_commands() -> Vec<String> {
    let script = include_str!("../../scripts/smoke-published.sh");
    let loop_line = script
        .lines()
        .find(|line| line.trim_start().starts_with("for command in "))
        .expect("scripts/smoke-published.sh no longer loops over the command list");
    loop_line
        .trim()
        .trim_start_matches("for command in ")
        .trim_end_matches("; do")
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

#[test]
fn help_lists_every_documented_command() {
    let assert = oneagentgraph().arg("--help").assert().success();
    let help = String::from_utf8(assert.get_output().stdout.clone()).expect("help is UTF-8");

    let expected = expected_commands();
    assert!(
        expected.len() >= 9,
        "the published smoke's command list stopped parsing: {expected:?}"
    );
    for name in &expected {
        assert!(
            help.contains(name),
            "`--help` does not mention `{name}`:\n{help}"
        );
    }
}

#[test]
fn version_reports_the_crate_version() {
    oneagentgraph()
        .arg("--version")
        .assert()
        .success()
        .stdout(predicate::str::contains(env!("CARGO_PKG_VERSION")));
}

/// The help surface, not the flags' behaviour: each of these is driven for real
/// by the journeys in `dispatch.rs`, `verbs.rs`, and `liveness.rs`. What is left
/// unproven by those is that `run --help` still *tells* a caller they exist.
#[test]
fn run_help_lists_every_documented_flag() {
    oneagentgraph()
        .args(["run", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--task-file"))
        .stdout(predicate::str::contains("--label"))
        .stdout(predicate::str::contains("--set"))
        .stdout(predicate::str::contains("--output"))
        .stdout(predicate::str::contains("--detach"))
        .stdout(predicate::str::contains("--dir"));
}

#[test]
fn an_unknown_command_is_a_usage_error_that_names_it() {
    oneagentgraph()
        .arg("orchestrate")
        .assert()
        .code(USAGE_ERROR)
        .stderr(predicate::str::contains("orchestrate"))
        .stdout(predicate::str::is_empty());
}

#[test]
fn a_missing_required_argument_is_a_usage_error_that_names_it() {
    oneagentgraph()
        .arg("validate")
        .assert()
        .code(USAGE_ERROR)
        .stderr(predicate::str::contains("GRAPH"))
        .stdout(predicate::str::is_empty());
}

#[test]
fn a_missing_member_argument_is_a_usage_error() {
    oneagentgraph()
        .args(["trigger", "run-1"])
        .assert()
        .code(USAGE_ERROR)
        .stderr(predicate::str::contains("MEMBER"));
}

#[test]
fn an_unsupported_output_format_is_a_usage_error_naming_the_supported_ones() {
    oneagentgraph()
        .args(["run", "graph.yaml", "--output", "yaml"])
        .assert()
        .code(USAGE_ERROR)
        .stderr(predicate::str::contains("json"))
        .stderr(predicate::str::contains("text"));
}

#[test]
fn no_arguments_at_all_is_a_usage_error_that_shows_the_surface() {
    oneagentgraph()
        .assert()
        .code(USAGE_ERROR)
        .stderr(predicate::str::contains("Usage:"));
}

/// `interrupt`'s own surface, which differs from its sibling's in exactly two
/// places: the member is required — there is no whole-run turn to redirect — and
/// the redirection comes from one of two flags.
#[test]
fn interrupt_requires_a_member_and_takes_the_redirection_either_way() {
    oneagentgraph()
        .args(["interrupt", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("MEMBER"))
        .stdout(predicate::str::contains("--input <INPUT>"))
        .stdout(predicate::str::contains("--input-file <INPUT_FILE>"));

    oneagentgraph()
        .args(["interrupt", "run-1"])
        .assert()
        .code(USAGE_ERROR)
        .stderr(predicate::str::contains("MEMBER"));
}

/// `cancel --help` documents `--mode` with its three values and its `stop`
/// default, and no longer lists the removed `--kill`.
#[test]
fn cancel_takes_an_optional_member_and_a_mode() {
    oneagentgraph()
        .args(["cancel", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--mode <MODE>"))
        .stdout(predicate::str::contains("- stop:"))
        .stdout(predicate::str::contains("- kill:"))
        .stdout(predicate::str::contains("- finish:"))
        .stdout(predicate::str::contains("[default: stop]"))
        .stdout(predicate::str::contains("--kill").not())
        .stdout(predicate::str::contains("MEMBER"));
}

/// The published smoke, run for real over the binary this repo just compiled.
///
/// `release.yml` and `published-smoke.yml` run this same file over an artifact
/// installed from PyPI or npm, where a failure is a release that already shipped.
/// Running it here is what makes that a gate rather than a report: the script's
/// own assertions — the version it reports, the command list, the refusals and
/// their exit codes, and the graph `validate` must read — are held to the
/// compiled binary on every `just check`.
///
/// Unix-only because the script is bash and the release legs that run it on
/// Windows do so under a bash CI shell rather than a bare shell this test can
/// assume.
#[cfg(unix)]
#[test]
fn the_published_smoke_passes_against_the_binary_this_repo_compiled() {
    let path_dir = tempfile::tempdir().expect("a PATH directory");
    // The script reaches its subject as `oneagentgraph` on PATH — that is the
    // thing it is written to check — so the compiled binary is put there under
    // that name rather than the script being told where to look.
    std::os::unix::fs::symlink(
        env!("CARGO_BIN_EXE_oneagentgraph"),
        path_dir.path().join("oneagentgraph"),
    )
    .expect("link the binary onto a PATH");

    let existing = std::env::var("PATH").unwrap_or_default();
    let output = std::process::Command::new("bash")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/scripts/smoke-published.sh"
        ))
        .args(["--expect-version", env!("CARGO_PKG_VERSION")])
        .args(["--label", "the binary just compiled"])
        .env("PATH", format!("{}:{existing}", path_dir.path().display()))
        .output()
        .expect("bash runs the published smoke");

    assert!(
        output.status.success(),
        "scripts/smoke-published.sh failed against this build\n--- stdout ---\n{}\n--- stderr \
         ---\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("surface smoke test passed"),
        "the smoke exited 0 without reporting a pass: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}
