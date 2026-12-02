//! A paced two-party member's `idle_compact`: each side of its conversation
//! compacted while the member is held between turns.
//!
//! Every journey runs a real paced member through the compiled binary. Real
//! onejudge, linked into it, decides which session each side is and compacts it
//! through the real `oneharness` the justfile pins; the paid harness at
//! oneharness's `ONEHARNESS_BIN_CLAUDE_CODE` seam is the stand-in, which files
//! each side's conversation under this journey's own `CLAUDE_CONFIG_DIR` — where
//! `oneharness session context` reads Claude Code's — records the size each turn
//! leaves, compacts one onto a fork, and logs which token every launch resumed.
//! That log is what "the side was compacted and its next turn resumed the fork"
//! is read off.
//!
//! The run's `oneharness_bin` is a shell wrapper that logs every verb and hands
//! it to the real binary, so "no `session context` was called" is read off what
//! the run actually ran — and, for the one answer the real binary cannot be made
//! to give on demand (an unreadable conversation), gives it itself.

// llmlint: ignore-file[e2e_not_mocked] the same declaration tests/e2e/continues.rs
// carries, for the same reason: the paid harness process is the one sanctioned
// double, replaced at oneharness's own `ONEHARNESS_BIN_<ID>` seam, and the
// `oneharness_bin` wrapper executes the real `oneharness` for every verb except
// the refused `session context` one journey is about.

// llmlint: ignore-file[expensive_tests_stay_behind_their_own_edge] this crate has
// exactly one e2e target, and every journey file is a module of it, by the design
// AGENTS.md states. Each journey here is one short paced run of the doubled
// harness, in parallel with its siblings.

use std::path::PathBuf;
use std::process::Child;

use oneagentgraph::control::{self, Accepted, Addressee, Note, NoteDelivery, NoteOffered};
use oneagentgraph::run::{MemberName, RunId};
use serde_json::Value;

use crate::support::{
    as_env, bounds, fake_harness, fake_provider, graph_with, make_executable, oneharness_bin,
    until, Run, Workspace, FAKE_HARNESS_KEY,
};
use crate::two_party::{base_without_done_when, exit_of, of, stream, turns_of};

/// The size every filed turn records.
const SIZE: &str = "5000";

/// The note offered into a hold whose compaction is in flight.
const NOTE: &str = "sent while compacting: take it on the next turn";

/// The task every journey runs: a conversation both kinds of judge continue
/// turn after turn, so every supervisor turn below the cap opens a hold.
const TASK: &str = "fake:should-fail keep going";

/// The wrapper the run names as its `oneharness_bin`: it appends each
/// invocation's arguments to `$IDLE_VERB_LOG` and hands it to
/// `$IDLE_REAL_ONEHARNESS`, except a `session context` while
/// `$IDLE_SESSION_CONTEXT` is `fail`, which it refuses on stderr with exit 3.
const WRAPPER: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> "$IDLE_VERB_LOG"
if [ "$1 $2" = "session context" ] && [ "$IDLE_SESSION_CONTEXT" = "fail" ]; then
  echo "the stand-in session store is unreadable" >&2
  exit 3
fi
exec "$IDLE_REAL_ONEHARNESS" "$@"
"#;

/// Which judge the member is supervised by.
#[derive(Clone, Copy)]
enum Judge {
    /// A harness judge, whose supervisor side is a conversation of its own.
    Harness,
    /// The repository's command double, as a monitor's is: no supervisor
    /// conversation to compact.
    Command,
    /// A panel of both, labelled `reviewer` and `checks`: a supervisor side
    /// per judge, each named by its label.
    Panel,
}

/// One journey's workspace, conversation store and logs.
struct Journey {
    workspace: Workspace,
}

impl Journey {
    /// A paced member on `judge`, capped at `max_turns`, held `every` seconds,
    /// with `idle` — a member's `idle_compact:` line, or nothing — and `extra`
    /// member keys.
    fn new(judge: Judge, max_turns: u32, every: u64, idle: &str, extra: &str) -> Self {
        let journey = Self {
            workspace: Workspace::new(),
        };
        journey
            .workspace
            .write("base.yaml", &base_without_done_when(""));
        journey.workspace.write("oneharness-wrapper.sh", WRAPPER);
        make_executable(&journey.workspace.at("oneharness-wrapper.sh"));
        let judge_block = match judge {
            Judge::Harness => "    judge:\n      oneharness_config: ./oneharness.judge.toml\n",
            Judge::Command => "    judge:\n      command: [placeholder]\n",
            Judge::Panel => concat!(
                "    judge:\n",
                "      - oneharness_config: ./oneharness.judge.toml\n        label: reviewer\n",
                "      - command: [placeholder]\n        label: checks\n",
            ),
        };
        let skeleton = format!(
            concat!(
                "version: 12\nname: idle\nenv: {{}}\n",
                "members:\n  worker:\n    kind: onejudge\n",
                "    base_config: ./base.yaml\n",
                "    agent:\n      oneharness_config: ./oneharness.toml\n",
                "{judge_block}",
                "    mode: bypass\n    max_turns: {max_turns}\n",
                "    schedule: {{every: {every}, start_after: 0}}\n",
                "    background: false\n{idle}{extra}",
            ),
            judge_block = judge_block,
            max_turns = max_turns,
            every = every,
            idle = idle,
            extra = extra,
        );
        let mut values = vec![(FAKE_HARNESS_KEY.to_string(), fake_harness())];
        match judge {
            Judge::Harness => {}
            Judge::Command => {
                values.push(("members.worker.judge.command.0".into(), fake_provider()));
            }
            Judge::Panel => {
                values.push(("members.worker.judge.1.command.0".into(), fake_provider()));
            }
        }
        journey.workspace.graph(&graph_with(&skeleton, &values));
        journey
    }

    fn edit_graph(&self, edit: impl FnOnce(&mut Value)) {
        let mut document: Value =
            oneagentgraph::yaml::from_str(&self.workspace.read("graph.yaml")).expect("YAML");
        edit(&mut document);
        self.workspace
            .graph(&oneagentgraph::yaml::to_string(&document).expect("the graph serializes"));
    }

    fn rendered(&self) -> String {
        let stored = self
            .workspace
            .state()
            .join(self.run_id())
            .join(oneagentgraph::run::EVENTS_FILE);
        let rendered = self
            .workspace
            .run(&["render", &stored.display().to_string()]);
        rendered.expect_code(0);
        rendered.stdout
    }

    fn environment(&self, env: &[(&str, &str)]) -> Vec<(String, String)> {
        let at = |name: &str| self.workspace.at(name).display().to_string();
        let mut all = vec![
            (
                "ONEAGENTGRAPH_ONEHARNESS_BIN".into(),
                at("oneharness-wrapper.sh"),
            ),
            ("IDLE_VERB_LOG".into(), at("verbs.log")),
            ("IDLE_REAL_ONEHARNESS".into(), oneharness_bin()),
            ("CLAUDE_CONFIG_DIR".into(), at("claude")),
            ("FAKE_HARNESS_FILE_CONVERSATIONS".into(), "1".into()),
            (
                "FAKE_HARNESS_CONVERSATION_LOG".into(),
                at("conversations.jsonl"),
            ),
            ("FAKE_HARNESS_CONTEXT_TOKENS".into(), SIZE.into()),
        ];
        all.extend(
            env.iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string())),
        );
        all
    }

    fn args(&self, task: &str) -> Vec<String> {
        vec![
            "run".into(),
            "./graph.yaml".into(),
            "--task".into(),
            task.into(),
            "--dir".into(),
            self.workspace.dir().display().to_string(),
        ]
    }

    fn run(&self, task: &str, env: &[(&str, &str)]) -> Run {
        let env = self.environment(env);
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let args = self.args(task);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.workspace.run_with(&args, &env)
    }

    fn spawn(&self, task: &str, env: &[(&str, &str)]) -> Child {
        let env = self.environment(env);
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let args = self.args(task);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        self.workspace.spawn_with(&args, &env)
    }

    fn conversations(&self) -> Vec<Value> {
        self.workspace
            .read("conversations.jsonl")
            .lines()
            .map(|line| serde_json::from_str(line).expect("a logged line is JSON"))
            .collect()
    }

    fn turns(&self, side: &str) -> Vec<Value> {
        self.conversations()
            .into_iter()
            .filter(|line| line["side"] == side)
            .collect()
    }

    fn compacted(&self) -> Vec<String> {
        self.turns("compact")
            .iter()
            .map(|line| line["resumed"].as_str().expect("a token").to_string())
            .collect()
    }

    fn verbs(&self) -> Vec<String> {
        self.workspace
            .read("verbs.log")
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn idle_verbs(&self) -> Vec<String> {
        self.verbs()
            .into_iter()
            .filter(|line| line.starts_with("session context") || line.starts_with("compact"))
            .collect()
    }

    fn run_id(&self) -> String {
        crate::two_party::run_id(&self.workspace)
    }

    /// The member's session base, which both sides' names are onejudge's
    /// derivations of.
    fn base(&self) -> String {
        format!("{}-worker", self.run_id())
    }

    /// The member's scratch, which its processes are stamped for.
    fn scratch(&self) -> String {
        self.workspace
            .state()
            .join(self.run_id())
            .join("members")
            .join("worker")
            .display()
            .to_string()
    }

    fn agent_context(&self) -> Value {
        let output = std::process::Command::new(oneharness_bin())
            .args([
                "session",
                "context",
                "--session",
                &onejudge::agent_session_name(&self.base()),
                "--cwd",
                &self.workspace.dir().display().to_string(),
                "--config",
                &self.workspace.at("oneharness.toml").display().to_string(),
                "--format",
                "json",
            ])
            .env("CLAUDE_CONFIG_DIR", self.workspace.at("claude"))
            .env("XDG_STATE_HOME", self.workspace.session_store())
            .output()
            .expect("oneharness runs");
        assert!(
            output.status.success(),
            "session context: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("a session context document")
    }
}

fn both(agent: u64, supervisor: u64) -> String {
    format!("    idle_compact: {{agent_above_tokens: {agent}, supervisor_above_tokens: {supervisor}}}\n")
}

fn agent_only(agent: u64) -> String {
    format!("    idle_compact: {{agent_above_tokens: {agent}}}\n")
}

fn compactions(events: &[Value]) -> Vec<Value> {
    of(events, "conversation-compacted", "worker")
        .into_iter()
        .map(|event| event["payload"].clone())
        .collect()
}

/// Assert the member ran its conversation to its cap and settled there, exactly
/// as it does with no `idle_compact`: one settle, no death, the run's record
/// `incomplete`, and the paced run's exit code.
fn settled_as_without(journey: &Journey, run: &Run, turns: usize) {
    run.expect_code(1);
    let events = run.events();
    assert!(
        of(&events, "member-died", "worker").is_empty(),
        "{}",
        run.stdout
    );
    assert_eq!(of(&events, "member-settled", "worker").len(), 1);
    assert_eq!(
        turns_of(&events, "worker", "assistant", "turn-started").len(),
        turns,
        "{}",
        run.stdout
    );
    assert_eq!(
        journey.workspace.record()["members"]["worker"],
        "incomplete"
    );
}

fn second_agent_turn_resumed(journey: &Journey, token: &str) {
    let agent = journey.turns("agent");
    assert!(agent.len() >= 2, "{agent:?}");
    assert_eq!(agent[1]["resumed"], token, "{agent:?}");
}

#[test]
fn both_sides_over_their_thresholds_are_compacted_in_the_first_hold_and_resumed_on_their_forks() {
    // Three turns: a harness judge takes no supervisor turn at the cap, and
    // the journey reads the second supervisor turn.
    let journey = Journey::new(Judge::Harness, 3, 1, &both(4000, 4000), "");
    let run = journey.run(TASK, &[]);
    settled_as_without(&journey, &run, 3);

    let log = journey.conversations();
    let agent: Vec<&Value> = log.iter().filter(|l| l["side"] == "agent").collect();
    let supervisor: Vec<&Value> = log.iter().filter(|l| l["side"] == "supervisor").collect();
    assert!(agent.len() == 3 && supervisor.len() == 2, "{log:?}");
    // The first hold sits between the first supervisor turn and the second
    // agent turn, and exactly the two compactions are in it.
    let at = |line: &Value| log.iter().position(|l| l == line).expect("logged");
    let compactions: Vec<&Value> = log[at(supervisor[0])..at(agent[1])]
        .iter()
        .filter(|l| l["side"] == "compact")
        .collect();
    assert_eq!(compactions.len(), 2, "{log:?}");
    let agent_token = agent[0]["token"].as_str().expect("a token");
    let supervisor_token = supervisor[0]["token"].as_str().expect("a token");
    let fork_of = |token: &str| {
        let found: Vec<&&Value> = compactions
            .iter()
            .filter(|line| line["resumed"] == token)
            .collect();
        assert_eq!(
            found.len(),
            1,
            "{token} compacted {} times: {log:?}",
            found.len()
        );
        found[0]["token"].as_str().expect("a fork").to_string()
    };
    let agent_fork = fork_of(agent_token);
    let supervisor_fork = fork_of(supervisor_token);
    // Each side's next turn resumed its own fork, under its own session name.
    assert_eq!(agent[1]["resumed"], agent_fork.as_str(), "{log:?}");
    assert_eq!(
        supervisor[1]["resumed"],
        supervisor_fork.as_str(),
        "{log:?}"
    );
    let base = journey.base();
    let verbs = journey.verbs();
    let names = [
        onejudge::agent_session_name(&base),
        onejudge::supervisor_session_name(&base),
    ];
    let compacts: Vec<&String> = verbs
        .iter()
        .filter(|verb| verb.starts_with("compact"))
        .collect();
    assert_eq!(
        compacts.len(),
        4,
        "two sides at each of two holds: {verbs:?}"
    );
    for name in &names {
        assert_eq!(
            compacts
                .iter()
                .filter(|verb| verb.contains(&format!("--session {name} ")))
                .count(),
            2,
            "{name}: {verbs:?}"
        );
        assert!(
            verbs
                .iter()
                .filter(
                    |verb| verb.starts_with("run") && verb.contains(&format!("--session {name} "))
                )
                .count()
                >= 2,
            "{name}'s turns did not run under it: {verbs:?}"
        );
    }

    // Two events, agent then supervisor, after the supervisor's turn closed and
    // before the firing that opened the second turn.
    let events = run.events();
    let seq = |event: &Value| event["seq"].as_u64().expect("a seq");
    let closed = turns_of(&events, "worker", "user", "turn-completed");
    let fired = of(&events, "cron-fired", "worker");
    assert_eq!(fired.len(), 2, "{}", run.stdout);
    let published: Vec<&Value> = of(&events, "conversation-compacted", "worker")
        .into_iter()
        .filter(|event| seq(event) < seq(fired[0]))
        .collect();
    assert_eq!(published.len(), 2, "{}", run.stdout);
    let sides: Vec<&Value> = published.iter().map(|e| &e["payload"]["side"]).collect();
    assert_eq!(sides, ["agent", "supervisor"]);
    for (event, name) in published.iter().zip([
        onejudge::agent_session_name(&base),
        onejudge::supervisor_session_name(&base),
    ]) {
        assert_eq!(event["payload"]["status"], "compacted", "{event}");
        assert_eq!(event["payload"]["session"], name.as_str(), "{event}");
        assert_eq!(event["payload"]["context_tokens"], 5000, "{event}");
        assert_eq!(event["payload"]["context_tokens_after"], 500, "{event}");
    }
    for event in &published {
        assert!(seq(event) > seq(closed[0]), "{}", run.stdout);
    }
}

/// The monitor's shape: a command judge, and an agent threshold alone. Its
/// `every` is long, so the outcome is on the stream while the hold still
/// waits — published as the compaction finishes, not when the hold ends — and
/// a trigger then opens the next turn.
#[test]
fn a_command_judged_monitor_compacts_its_agent_side_alone() {
    let journey = Journey::new(Judge::Command, 2, 600, &agent_only(4000), "");
    let child = journey.spawn(TASK, &[]);
    until("the compaction to be published during the hold", || {
        let events = stream(&journey.workspace);
        !of(&events, "conversation-compacted", "worker").is_empty()
            && turns_of(&events, "worker", "assistant", "turn-started").len() == 1
    });
    journey
        .workspace
        .run(&["trigger", &journey.run_id(), "worker"])
        .expect_code(0);
    let (code, stderr) = exit_of(child);
    assert_eq!(code, Some(1), "{stderr}");
    let run = Run {
        code: 1,
        stdout: std::fs::read_to_string(
            journey
                .workspace
                .state()
                .join(journey.run_id())
                .join(oneagentgraph::run::EVENTS_FILE),
        )
        .expect("the stored stream"),
        stderr,
    };
    settled_as_without(&journey, &run, 2);
    let rendered = journey.rendered();
    assert!(
        rendered.lines().any(|line| line
            .ends_with(" worker conversation-compacted agent compacted (5000 -> 500 tokens)")),
        "{rendered}"
    );

    let agent = journey.turns("agent");
    let token = agent[0]["token"].as_str().expect("a token");
    assert_eq!(
        journey.compacted(),
        [token],
        "{:?}",
        journey.conversations()
    );
    let fork = journey.turns("compact")[0]["token"].clone();
    assert_eq!(agent[1]["resumed"], fork);
    let published = compactions(&run.events());
    assert_eq!(published.len(), 1, "{}", run.stdout);
    assert_eq!(published[0]["side"], "agent");
    assert_eq!(published[0]["status"], "compacted");
}

#[test]
fn a_supervisor_threshold_a_command_judge_cannot_take_is_reported_skipped_once() {
    let journey = Journey::new(
        Judge::Command,
        4,
        1,
        "    idle_compact: {supervisor_above_tokens: 4000}\n",
        "",
    );
    let run = journey.run(TASK, &[]);
    settled_as_without(&journey, &run, 4);
    let events = run.events();
    assert_eq!(of(&events, "cron-fired", "worker").len(), 3, "three holds");
    let published = compactions(&events);
    assert_eq!(published.len(), 1, "{}", run.stdout);
    assert_eq!(published[0]["status"], "skipped");
    assert_eq!(published[0]["side"], "supervisor");
    assert!(
        !published[0]["reason"]
            .as_str()
            .unwrap_or_default()
            .is_empty(),
        "{}",
        published[0]
    );
    assert!(journey.compacted().is_empty());
    // Never read, so rendered with no size.
    let rendered = journey.rendered();
    assert!(
        rendered
            .lines()
            .any(|line| line.contains(" worker conversation-compacted supervisor skipped: ")),
        "{rendered}"
    );
}

/// In a panel of judges every judge is a supervisor side of its own, reported
/// and rendered under its label: the harness reviewer's conversation is
/// compacted, and the command judge, which has none, is skipped.
#[test]
fn each_judge_of_a_panel_is_its_own_supervisor_side_named_by_its_label() {
    let journey = Journey::new(
        Judge::Panel,
        2,
        1,
        "    idle_compact: {supervisor_above_tokens: 4000}\n",
        "",
    );
    let run = journey.run(TASK, &[]);
    settled_as_without(&journey, &run, 2);
    let published = compactions(&run.events());
    let labelled: Vec<(&Value, &Value, &Value)> = published
        .iter()
        .map(|payload| (&payload["side"], &payload["judge"], &payload["status"]))
        .collect();
    assert_eq!(
        labelled,
        [
            (
                &"supervisor".into(),
                &"reviewer".into(),
                &"compacted".into()
            ),
            (&"supervisor".into(), &"checks".into(), &"skipped".into()),
        ],
        "{}",
        run.stdout
    );
    assert_eq!(journey.compacted().len(), 1);
    let rendered = journey.rendered();
    for line in [
        " worker conversation-compacted supervisor compacted (reviewer) (5000 -> 500 tokens)",
        " worker conversation-compacted supervisor skipped (checks): ",
    ] {
        assert!(
            rendered.lines().any(|rendered| rendered.contains(line)),
            "{line:?} in {rendered}"
        );
    }
}

#[test]
fn a_conversation_under_its_thresholds_is_left_as_it_is() {
    let journey = Journey::new(Judge::Harness, 3, 1, &both(9000, 9000), "");
    let run = journey.run(TASK, &[]);
    settled_as_without(&journey, &run, 3);
    assert!(
        journey.compacted().is_empty(),
        "{:?}",
        journey.conversations()
    );
    assert!(compactions(&run.events()).is_empty(), "{}", run.stdout);
    for side in ["agent", "supervisor"] {
        let turns = journey.turns(side);
        assert_eq!(turns[1]["resumed"], turns[0]["token"], "{side}: {turns:?}");
    }
}

#[test]
fn a_refused_compaction_is_reported_failed_and_the_conversation_goes_on() {
    let journey = Journey::new(Judge::Command, 2, 1, &agent_only(4000), "");
    let run = journey.run(TASK, &[("FAKE_HARNESS_COMPACT", "fail")]);
    settled_as_without(&journey, &run, 2);
    let published = compactions(&run.events());
    assert_eq!(published.len(), 1, "{}", run.stdout);
    assert_eq!(published[0]["status"], "failed");
    assert_eq!(published[0]["side"], "agent");
    assert!(!published[0]["reason"]
        .as_str()
        .unwrap_or_default()
        .is_empty());
    let first = journey.turns("agent")[0]["token"].clone();
    second_agent_turn_resumed(&journey, first.as_str().expect("a token"));
    let rendered = journey.rendered();
    assert!(
        rendered.lines().any(
            |line| line.contains(" worker conversation-compacted agent failed (5000 tokens): ")
        ),
        "{rendered}"
    );
}

#[test]
fn an_unreadable_conversation_is_reported_unread_and_the_conversation_goes_on() {
    let journey = Journey::new(Judge::Command, 2, 1, &agent_only(4000), "");
    let run = journey.run(TASK, &[("IDLE_SESSION_CONTEXT", "fail")]);
    settled_as_without(&journey, &run, 2);
    let published = compactions(&run.events());
    assert_eq!(published.len(), 1, "{}", run.stdout);
    assert_eq!(published[0]["status"], "unread");
    assert!(journey.compacted().is_empty());
    let first = journey.turns("agent")[0]["token"].clone();
    second_agent_turn_resumed(&journey, first.as_str().expect("a token"));
}

/// A conversation whose size cannot be read is never compacted blind, and the
/// ordinary pause it is publishes nothing.
#[test]
fn a_conversation_of_unknown_size_is_left_as_it_is_and_publishes_nothing() {
    let journey = Journey::new(Judge::Command, 2, 1, &agent_only(4000), "");
    let run = journey.run(TASK, &[("FAKE_HARNESS_CONTEXT_TOKENS", "none")]);
    settled_as_without(&journey, &run, 2);
    assert!(
        journey
            .idle_verbs()
            .iter()
            .any(|verb| verb.starts_with("session context")),
        "the size was never asked for: {:?}",
        journey.verbs()
    );
    assert!(journey.compacted().is_empty());
    assert!(compactions(&run.events()).is_empty(), "{}", run.stdout);
}

/// `conversation-compacted` goes through the graph's ordinary event filter: a
/// graph excluding it compacts all the same and publishes none.
#[test]
fn the_graph_event_filter_holds_conversation_compacted_back_like_any_kind() {
    let journey = Journey::new(Judge::Command, 2, 1, &agent_only(4000), "");
    journey.edit_graph(|document| {
        document["events"] =
            serde_json::json!({"filter": {"exclude": [{"kind": "conversation-compacted"}]}});
    });
    let run = journey.run(TASK, &[]);
    settled_as_without(&journey, &run, 2);
    assert_eq!(
        journey.compacted().len(),
        1,
        "{:?}",
        journey.conversations()
    );
    assert!(compactions(&run.events()).is_empty(), "{}", run.stdout);
}

#[test]
fn a_graph_with_no_threshold_anywhere_reads_and_compacts_nothing() {
    let journey = Journey::new(Judge::Harness, 2, 1, "", "");
    let run = journey.run(TASK, &[]);
    settled_as_without(&journey, &run, 2);
    assert!(
        journey.verbs().iter().any(|verb| verb.starts_with("run")),
        "the wrapper logged no turn, so its log proves nothing: {:?}",
        journey.verbs()
    );
    assert!(journey.idle_verbs().is_empty(), "{:?}", journey.verbs());
    assert!(compactions(&run.events()).is_empty(), "{}", run.stdout);
}

/// The base config sets both sides; the member overrides only the agent's, so
/// the agent compacts at the member's value — the base's would not — and the
/// supervisor keeps the base's, and compacts by it.
#[test]
fn a_members_threshold_overrides_its_base_configs_for_its_side_alone() {
    let journey = Journey::new(Judge::Harness, 3, 1, &agent_only(4000), "");
    let mut base = base_without_done_when("");
    base.push_str("idle_compact:\n  agent_above_tokens: 9000\n  supervisor_above_tokens: 4000\n");
    journey.workspace.write("base.yaml", &base);
    let run = journey.run(TASK, &[]);
    settled_as_without(&journey, &run, 3);
    let sides: Vec<Value> = compactions(&run.events())
        .iter()
        .map(|payload| {
            assert_eq!(payload["status"], "compacted", "{payload}");
            payload["side"].clone()
        })
        .collect();
    assert_eq!(
        sides,
        ["agent", "supervisor", "agent", "supervisor"],
        "{}",
        run.stdout
    );
    assert_eq!(journey.compacted().len(), 4);
}

/// A threshold set only in the base config, with no `idle_compact` on the
/// member, compacts the member all the same.
#[test]
fn a_threshold_set_only_in_the_base_config_compacts_the_member() {
    let journey = Journey::new(Judge::Command, 2, 1, "", "");
    let mut base = base_without_done_when("");
    base.push_str("idle_compact:\n  agent_above_tokens: 4000\n");
    journey.workspace.write("base.yaml", &base);
    let run = journey.run(TASK, &[]);
    settled_as_without(&journey, &run, 2);
    let published = compactions(&run.events());
    assert_eq!(published.len(), 1, "{}", run.stdout);
    assert_eq!(published[0]["status"], "compacted");
    let agent = journey.turns("agent");
    assert_eq!(
        journey.compacted(),
        [agent[0]["token"].as_str().expect("a token")]
    );
}

/// The persona sets both sides; the member overrides only the supervisor's,
/// above the size, so the supervisor is left as it is while the agent keeps the
/// persona's threshold and compacts by it.
#[test]
fn a_members_threshold_overrides_its_personas_for_its_side_alone() {
    let journey = Journey::new(
        Judge::Harness,
        3,
        1,
        "    idle_compact: {supervisor_above_tokens: 9000}\n",
        "    persona: ./compacting.yaml\n",
    );
    journey.workspace.write(
        "compacting.yaml",
        concat!(
            "name: compacting\n",
            "system_prompt: You keep a long conversation small.\n",
            "idle_compact:\n  agent_above_tokens: 4000\n  supervisor_above_tokens: 4000\n",
        ),
    );
    let run = journey.run(TASK, &[]);
    settled_as_without(&journey, &run, 3);
    let published = compactions(&run.events());
    assert_eq!(published.len(), 2, "one per hold: {}", run.stdout);
    for payload in &published {
        assert_eq!(payload["side"], "agent", "{payload}");
        assert_eq!(payload["status"], "compacted", "{payload}");
    }
    let agent = journey.turns("agent");
    assert_eq!(
        journey.compacted(),
        [
            agent[0]["token"].as_str().expect("a token"),
            agent[1]["token"].as_str().expect("a token"),
        ]
    );
    let supervisor = journey.turns("supervisor");
    assert_eq!(supervisor[1]["resumed"], supervisor[0]["token"]);
}

/// A gate the stand-in's `/compact` waits on, and the `.entered` it writes.
struct Gate {
    gate: PathBuf,
    entered: PathBuf,
}

impl Gate {
    fn in_(journey: &Journey) -> Self {
        Self {
            gate: journey.workspace.at("compact-gate"),
            entered: journey.workspace.at("compact-gate.entered"),
        }
    }

    fn env(&self) -> String {
        self.gate.display().to_string()
    }

    fn until_held(&self) {
        until("a compaction to be held open", || self.entered.exists());
    }

    fn release(&self) {
        std::fs::write(&self.gate, "go").expect("the gate is writable");
    }
}

/// A hold that fires while its compaction is held open — its `every` expiring,
/// or a trigger — opens the next turn only once the compaction has finished.
#[test]
fn a_hold_that_fires_during_a_compaction_opens_the_next_turn_after_it() {
    for (every, cause) in [(1, "every"), (600, "trigger"), (600, "note")] {
        let journey = Journey::new(Judge::Command, 2, every, &agent_only(4000), "");
        let gate = Gate::in_(&journey);
        let held = gate.env();
        let child = journey.spawn(TASK, &[("FAKE_HARNESS_COMPACT_HOLD", &held)]);
        gate.until_held();
        if cause == "trigger" {
            journey
                .workspace
                .run(&["trigger", &journey.run_id(), "worker"])
                .expect_code(0);
        }
        // Offered, not waited on: a note is answered only once the turn it opens
        // takes it, and that turn waits for the compaction held open here.
        let offered = (cause == "note").then(|| {
            let id = RunId::parse(&journey.run_id()).expect("a run id");
            let member = MemberName::parse("worker").expect("a member name");
            let note = Note::new(Addressee::Worker, NOTE).expect("a note with text in it");
            let offered = control::offer_note(
                &journey.workspace.state(),
                &id,
                &member,
                &note,
                &oneharness_bin(),
            )
            .expect("the run and its member are addressable");
            let NoteOffered::Admitted(offer) = offered else {
                panic!("a note offered into a hold was not admitted: {offered:?}");
            };
            offer
        });
        // Long past `every`, and past a trigger's or a note's tick: the hold
        // has fired, and is waiting on the compaction.
        std::thread::sleep(std::time::Duration::from_millis(2500));
        let events = stream(&journey.workspace);
        assert_eq!(
            turns_of(&events, "worker", "assistant", "turn-started").len(),
            1,
            "{cause}: a turn opened while its compaction was in flight"
        );
        assert!(of(&events, "cron-fired", "worker").is_empty(), "{cause}");
        gate.release();
        if let Some(offer) = offered {
            assert_eq!(
                offer.wait().expect("the member answers its note"),
                NoteDelivery::Accepted(Accepted::Queued),
                "a note offered into a hold was not held for the next turn to open"
            );
        }
        let (code, stderr) = exit_of(child);
        assert_eq!(code, Some(1), "{stderr}");

        let events = stream(&journey.workspace);
        let compacted = of(&events, "conversation-compacted", "worker");
        assert_eq!(compacted.len(), 1, "{events:?}");
        assert_eq!(compacted[0]["payload"]["status"], "compacted");
        let opened = turns_of(&events, "worker", "assistant", "turn-started");
        assert_eq!(opened.len(), 2, "{cause}");
        if cause == "note" {
            assert_eq!(opened[1]["payload"]["origin"], "delivered", "{events:?}");
        }
        let seq = |event: &Value| event["seq"].as_u64().expect("a seq");
        let fired = of(&events, "cron-fired", "worker");
        assert!(
            seq(compacted[0]) < seq(fired[0]) && seq(fired[0]) < seq(opened[1]),
            "{cause}: {events:?}"
        );
        let fork = journey.turns("compact")[0]["token"].clone();
        assert_eq!(journey.turns("agent")[1]["resumed"], fork);
    }
}

/// A stop of the whole run, or a cancel of the member, while its compaction is
/// held open ends the member as a hold-time stop does: the compaction is
/// cancelled and reported so, nothing it started outlives the member, no next
/// turn opens, and the conversation is the one it was.
#[test]
fn a_stop_or_cancel_during_a_compaction_cancels_it_and_ends_the_member_as_at_any_hold() {
    // The last case's hold has already fired, and is waiting on the compaction
    // alone when the stop arrives.
    for (member, every) in [(None, 600), (Some("worker"), 600), (None, 1)] {
        let journey = Journey::new(Judge::Command, 3, every, &agent_only(4000), "");
        let gate = Gate::in_(&journey);
        let held = gate.env();
        let child = journey.spawn(TASK, &[("FAKE_HARNESS_COMPACT_HOLD", &held)]);
        gate.until_held();
        if every == 1 {
            std::thread::sleep(std::time::Duration::from_millis(2500));
            assert!(of(&stream(&journey.workspace), "cron-fired", "worker").is_empty());
        }
        let scratch = journey.scratch();
        assert!(
            !oneagentgraph::scratch::stamped_for(&scratch).is_empty(),
            "{member:?}: the compaction in flight is not stamped for its member"
        );
        let id = journey.run_id();
        let mut args = vec!["cancel", id.as_str()];
        args.extend(member);
        journey.workspace.run(&args).expect_code(0);
        let (code, stderr) = exit_of(child);
        assert_eq!(code, Some(1), "{member:?}: {stderr}");

        let events = stream(&journey.workspace);
        let died = of(&events, "member-died", "worker");
        assert_eq!(died.len(), 1, "{member:?}: {events:?}");
        assert_eq!(died[0]["payload"]["cause"], "cancelled", "{member:?}");
        assert_eq!(died[0]["payload"]["rule"], "provider-failure", "{member:?}");
        assert_eq!(
            journey.workspace.record()["members"]["worker"],
            "died (provider-failure)"
        );
        assert_eq!(
            turns_of(&events, "worker", "assistant", "turn-started").len(),
            1,
            "{member:?}: a turn opened after the stop"
        );
        let compacted = of(&events, "conversation-compacted", "worker");
        assert_eq!(compacted.len(), 1, "{member:?}: {events:?}");
        assert_eq!(compacted[0]["payload"]["status"], "cancelled");
        assert_eq!(compacted[0]["payload"]["side"], "agent");
        assert!(
            oneagentgraph::scratch::stamped_for(&scratch).is_empty(),
            "{member:?}: a process stamped for the member outlived it"
        );
        let original = journey.turns("agent")[0]["token"].clone();
        let context = journey.agent_context();
        assert_eq!(context["status"], "resumable", "{context}");
        assert_eq!(context["token"], original, "{member:?}: {context}");
    }
}

/// A background member whose run goes quiescent while its compaction is held
/// open is ended as quiescence ends it at any hold — settled — with the
/// compaction cancelled and reported so, and nothing it started left running.
#[test]
fn quiescence_during_a_compaction_cancels_it_and_settles_the_member() {
    let journey = Journey::new(Judge::Command, 3, 600, &agent_only(4000), "");
    let release = journey.workspace.at("anchor-release");
    let anchor_task = format!(
        "fake:complete-now hold the run open. fake:hold={}",
        release.display()
    );
    journey.edit_graph(|document| {
        let members = document["members"].as_object_mut().expect("members");
        members["worker"]
            .as_object_mut()
            .expect("the worker")
            .remove("background");
        members.insert(
            "anchor".into(),
            serde_json::json!({
                "kind": "oneharness",
                "oneharness_config": "./oneharness.toml",
                "task": anchor_task,
            }),
        );
    });
    let gate = Gate::in_(&journey);
    let held = gate.env();
    let child = journey.spawn(TASK, &[("FAKE_HARNESS_COMPACT_HOLD", &held)]);
    gate.until_held();
    let scratch = journey.scratch();
    std::fs::write(&release, "release").expect("release the anchor");
    let (code, stderr) = exit_of(child);
    assert_eq!(code, Some(0), "{stderr}");

    let events = stream(&journey.workspace);
    assert_eq!(
        of(&events, "member-settled", "worker").len(),
        1,
        "{events:?}"
    );
    assert!(
        of(&events, "member-died", "worker").is_empty(),
        "{events:?}"
    );
    assert_eq!(journey.workspace.record()["members"]["worker"], "settled");
    assert_eq!(
        turns_of(&events, "worker", "assistant", "turn-started").len(),
        1,
        "a turn opened after the run went quiescent"
    );
    let compacted = compactions(&events);
    assert_eq!(compacted.len(), 1, "{events:?}");
    assert_eq!(compacted[0]["status"], "cancelled");
    assert_eq!(compacted[0]["side"], "agent");
    assert!(
        oneagentgraph::scratch::stamped_for(&scratch).is_empty(),
        "a process stamped for the member outlived it"
    );
}

/// The heartbeat rule condemning a member while its compaction is held open:
/// one death by that rule, nothing left running, no next turn, and the agent
/// conversation still resumable on the token it had.
#[test]
fn the_heartbeat_rule_condemning_a_member_mid_compaction_leaves_the_conversation_as_it_was() {
    let journey = Journey::new(Judge::Command, 3, 600, &agent_only(4000), "");
    let gate = Gate::in_(&journey);
    let held = gate.env();
    let stop_beating = journey.workspace.at("stop-beating");
    let task = format!(
        "{TASK} oneagentgraph-fixture:stop-heartbeat={}",
        stop_beating.display()
    );
    let liveness = bounds("1.5", "600");
    let mut env = as_env(&liveness);
    env.push(("FAKE_HARNESS_COMPACT_HOLD", &held));
    let child = journey.spawn(&task, &env);
    gate.until_held();
    let scratch = journey.scratch();
    std::fs::write(&stop_beating, "now").expect("the stop is writable");
    let (code, stderr) = exit_of(child);
    assert_eq!(code, Some(1), "{stderr}");

    let events = stream(&journey.workspace);
    let died = of(&events, "member-died", "worker");
    assert_eq!(died.len(), 1, "{events:?}");
    assert_eq!(died[0]["payload"]["rule"], "heartbeat", "{}", died[0]);
    assert!(
        journey.workspace.at("stop-beating.entered").is_file(),
        "condemned without the beat having stopped"
    );
    assert_eq!(
        turns_of(&events, "worker", "assistant", "turn-started").len(),
        1,
        "a turn opened after the condemnation"
    );
    assert!(
        oneagentgraph::scratch::stamped_for(&scratch).is_empty(),
        "a process stamped for the condemned member outlived it"
    );
    let original = journey.turns("agent")[0]["token"].clone();
    let context = journey.agent_context();
    assert_eq!(context["status"], "resumable", "{context}");
    assert_eq!(context["token"], original, "{context}");
}

#[test]
fn idle_compact_is_validated_before_any_member_is_built() {
    let journey = Journey::new(Judge::Harness, 2, 1, &agent_only(4000), "");
    let current = journey.workspace.read("graph.yaml");
    let edited = |edit: &dyn Fn(&mut serde_json::Map<String, Value>)| {
        let mut document: Value =
            oneagentgraph::yaml::from_str(&current).expect("the graph is YAML");
        edit(
            document["members"]["worker"]
                .as_object_mut()
                .expect("the member is a mapping"),
        );
        oneagentgraph::yaml::to_string(&document).expect("the graph serializes")
    };
    let validate = |document: &str| {
        journey.workspace.graph(document);
        journey.workspace.run(&["validate", "./graph.yaml"])
    };
    validate(&current).expect_code(0);

    for (document, says) in [
        (current.replace("version: 12", "version: 11"), "\"worker\""),
        (
            edited(&|member| {
                member.remove("schedule");
            }),
            "\"worker\"",
        ),
        (
            edited(&|member| {
                member.insert(
                    "idle_compact".into(),
                    serde_json::json!({"agent_above_tokens": 0}),
                );
            }),
            "agent_above_tokens",
        ),
        (
            edited(&|member| {
                member.insert(
                    "idle_compact".into(),
                    serde_json::json!({"agent_above_token": 4000}),
                );
            }),
            "agent_above_token",
        ),
    ] {
        let refused = validate(&document);
        assert_ne!(refused.code, 0, "{says}: accepted\n{document}");
        assert!(
            refused.stderr.contains(says),
            "{says}: {}\n{document}",
            refused.stderr
        );
    }
}
