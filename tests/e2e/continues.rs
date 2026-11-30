//! `run --continues`: a run that continues an earlier run's worker
//! conversations, member by namesake.
//!
//! Every journey runs the graph twice through the compiled binary, the second
//! time naming only the first run's id. Real onejudge threads each side's turns
//! through the real `oneharness` the justfile pins, and the paid harness at
//! oneharness's `ONEHARNESS_BIN_CLAUDE_CODE` seam is the stand-in, which files
//! each conversation by directory under this journey's own `CLAUDE_CONFIG_DIR`,
//! exactly where `oneharness session context` reads Claude Code's own, and logs
//! which token each launch resumed. That log is what "the worker continued its
//! conversation" is read off: the stand-in is the far end of the resume.
//!
//! The run's `oneharness_bin` is a shell wrapper that logs every verb and hands
//! it to the real binary — so "no `session context` was called" is read off what
//! the run actually ran — and, for the two journeys about a failing read,
//! answers `session context` itself.

// llmlint: ignore-file[e2e_not_mocked] the same declaration its sibling journey
// files carry, and for the same reason — see tests/e2e/support.rs: the paid
// harness process is the one sanctioned double, replaced at oneharness's own
// `ONEHARNESS_BIN_<ID>` seam. The `oneharness_bin` wrapper is no second seam: it
// is the binary a caller names, and it executes the real `oneharness` for every
// verb but the one `session context` failure each of two journeys is about.

// llmlint: ignore-file[expensive_tests_stay_behind_their_own_edge] this crate has
// exactly one e2e target, and every journey file is a module of it, by the
// design AGENTS.md states. Each journey here is two short runs of the doubled
// harness, a second or two each, in parallel with its siblings.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::support::{
    fake_harness, graph_with, make_executable, oneharness_bin, until, Run, Workspace,
};

/// The context size the stand-in records when a journey names none — its
/// `DEFAULT_CONTEXT_TOKENS`.
const DEFAULT_CONTEXT_TOKENS: u64 = 1000;

/// The task every run is given: the agent finishes on its first turn, so each
/// member's conversation is one agent turn and one supervisor turn.
const TASK: &str = "fake:complete-now";

/// What the wrapper answers `session context` with when a journey asks it to
/// fail, on its standard error.
const REFUSED_LINE: &str = "the stand-in session store is unreadable";

/// The wrapper the run names as its `oneharness_bin`.
///
/// It appends each invocation's arguments to `$CONTINUES_VERB_LOG`, and hands
/// it to `$CONTINUES_REAL_ONEHARNESS` — except a `session context` when
/// `$CONTINUES_SESSION_CONTEXT` says to exit 3 with [`REFUSED_LINE`] (`fail`)
/// or to exit 0 with prose (`garbage`), and a `compact` when
/// `$CONTINUES_COMPACT` says the same of it, with [`CRASHED_LINE`] and exit 4 —
/// or, for `hang`, writes its pid to `$CONTINUES_COMPACT_MARKER` and becomes a
/// compaction that never ends, still carrying the stamp it was started with.
/// Either verb answers with `$CONTINUES_ANSWER` on its standard output and
/// exits `$CONTINUES_ANSWER_EXIT` (`answer`), or exits 5 saying nothing
/// (`silent`); a `session context` may also be killed by a signal (`killed`).
const WRAPPER: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> "$CONTINUES_VERB_LOG"
if [ "$1 $2" = "session context" ]; then
  case "$CONTINUES_SESSION_CONTEXT" in
    fail) echo "the stand-in session store is unreadable" >&2; exit 3 ;;
    garbage) echo "this is not a session context"; exit 0 ;;
    answer) printf '%s\n' "$CONTINUES_ANSWER"; exit "${CONTINUES_ANSWER_EXIT:-0}" ;;
    silent) exit 5 ;;
    killed) kill -KILL $$ ;;
  esac
fi
if [ "$1" = "compact" ]; then
  case "$CONTINUES_COMPACT" in
    fail) echo "the stand-in compaction crashed" >&2; exit 4 ;;
    garbage) echo "this is not a compaction report"; exit 0 ;;
    answer) printf '%s\n' "$CONTINUES_ANSWER"; exit "${CONTINUES_ANSWER_EXIT:-0}" ;;
    silent) exit 5 ;;
    hang) echo $$ > "$CONTINUES_COMPACT_MARKER"; exec sleep 600 ;;
  esac
fi
exec "$CONTINUES_REAL_ONEHARNESS" "$@"
"#;

/// What the wrapper answers `compact` with when a journey asks it to crash, on
/// its standard error.
const CRASHED_LINE: &str = "the stand-in compaction crashed";

/// One journey's workspace, conversation store and logs.
struct Journey {
    workspace: Workspace,
}

impl Journey {
    /// A workspace whose graph has one two-party member per name in
    /// `members`, each on its own agent and judge configs, which tell the
    /// stand-in whose turn a launch is.
    fn new(members: &[&str]) -> Self {
        let journey = Self {
            workspace: Workspace::new(),
        };
        journey.workspace.write("oneharness-wrapper.sh", WRAPPER);
        make_executable(&journey.workspace.at("oneharness-wrapper.sh"));
        std::fs::create_dir_all(journey.dir_b()).expect("directory B");
        journey.graph(members, "");
        journey
    }

    /// Replace the graph with one two-party member per name, and `events` —
    /// a graph's `events:` block, or nothing.
    fn graph(&self, members: &[&str], events: &str) {
        // The member blocks are written out here, where every value is a
        // literal this journey chose; the stand-in's path, which is not, goes
        // through `graph_with` so it is quoted by the serializer.
        let mut blocks = String::new();
        for member in members {
            let who = format!("{CHAIN}[env]\nFAKE_HARNESS_WHO = \"{member}\"\n");
            self.workspace
                .write(&format!("oneharness.{member}.toml"), &who);
            self.workspace
                .write(&format!("oneharness.judge.{member}.toml"), &who);
            blocks.push_str(&format!(
                "  {member}:\n    kind: onejudge\n    base_config: ./base.yaml\n    \
                 persona: engineer\n    mode: bypass\n    \
                 agent: {{oneharness_config: ./oneharness.{member}.toml}}\n    \
                 judge: {{oneharness_config: ./oneharness.judge.{member}.toml}}\n"
            ));
        }
        // An `events:` block needs schema version 5; without one, the first.
        let version = if events.is_empty() { 1 } else { 5 };
        let skeleton =
            format!("version: {version}\nname: node-scope\nenv: {{}}\n{events}members:\n{blocks}");
        self.workspace.graph(&graph_with(
            &skeleton,
            &[("env.ONEHARNESS_BIN_CLAUDE_CODE", fake_harness())],
        ));
    }

    /// Directory A, where both runs work unless a journey says otherwise.
    fn dir_a(&self) -> PathBuf {
        self.workspace.dir()
    }

    /// Directory B, the one a journey moves a second run to.
    fn dir_b(&self) -> PathBuf {
        self.workspace.at("work-b")
    }

    /// Run the graph in `dir` with these extra arguments and environment.
    fn run(&self, dir: &Path, extra: &[&str], env: &[(&str, &str)]) -> Run {
        self.invoke(dir, extra, env, |args, all| {
            self.workspace.run_with(args, all)
        })
    }

    /// [`run`](Self::run), left running.
    fn spawn(&self, dir: &Path, extra: &[&str], env: &[(&str, &str)]) -> std::process::Child {
        self.invoke(dir, extra, env, |args, all| {
            self.workspace.spawn_with(args, all)
        })
    }

    /// The binary's arguments and environment for one run in `dir`, handed to
    /// `start`.
    fn invoke<T>(
        &self,
        dir: &Path,
        extra: &[&str],
        env: &[(&str, &str)],
        start: impl FnOnce(&[&str], &[(&str, &str)]) -> T,
    ) -> T {
        let dir = dir.display().to_string();
        let mut args = vec!["run", "./graph.yaml", "--task", TASK, "--dir", &dir];
        args.extend_from_slice(extra);
        let wrapper = self
            .workspace
            .at("oneharness-wrapper.sh")
            .display()
            .to_string();
        let verbs = self.workspace.at("verbs.log").display().to_string();
        let claude = self.workspace.at("claude").display().to_string();
        let conversations = self.conversation_log().display().to_string();
        let real = oneharness_bin();
        let mut all: Vec<(&str, &str)> = vec![
            ("ONEAGENTGRAPH_ONEHARNESS_BIN", &wrapper),
            ("CONTINUES_VERB_LOG", &verbs),
            ("CONTINUES_REAL_ONEHARNESS", &real),
            ("CLAUDE_CONFIG_DIR", &claude),
            ("FAKE_HARNESS_FILE_CONVERSATIONS", "1"),
            ("FAKE_HARNESS_CONVERSATION_LOG", &conversations),
        ];
        all.extend_from_slice(env);
        start(&args, &all)
    }

    /// What `oneagentgraph render` makes of `run`'s stored stream.
    fn rendered(&self, run: &Run) -> String {
        let stored = self
            .workspace
            .state()
            .join(run_id(run))
            .join(oneagentgraph::run::EVENTS_FILE);
        let rendered = self
            .workspace
            .run(&["render", &stored.display().to_string()]);
        rendered.expect_code(0);
        rendered.stdout
    }

    /// The first run: no `--continues`, in directory A.
    fn first(&self, env: &[(&str, &str)]) -> Earlier {
        let run = self.run(&self.dir_a(), &[], env);
        run.expect_code(0);
        assert!(
            run.of_kind("conversation-continued").is_empty(),
            "a run with no --continues published a conversation-continued:\n{}",
            run.stdout
        );
        Earlier {
            id: run_id(&run),
            conversations: self.conversations().len(),
            verbs: self.verbs().len(),
        }
    }

    /// The second run, continuing `earlier`, with these extra arguments.
    fn second(&self, earlier: &Earlier, dir: &Path, extra: &[&str], env: &[(&str, &str)]) -> Run {
        let mut args = vec!["--continues", earlier.id.as_str()];
        args.extend_from_slice(extra);
        let run = self.run(dir, &args, env);
        run.expect_code(0);
        run
    }

    fn conversation_log(&self) -> PathBuf {
        self.workspace.at("conversations.jsonl")
    }

    /// `earlier` again, marked where everything logged so far ends — for a
    /// journey that continues one earlier run more than once.
    fn again(&self, earlier: &Earlier) -> Earlier {
        Earlier {
            id: earlier.id.clone(),
            conversations: self.conversations().len(),
            verbs: self.verbs().len(),
        }
    }

    /// Every line the stand-in logged, in order.
    fn conversations(&self) -> Vec<Value> {
        self.workspace
            .read("conversations.jsonl")
            .lines()
            .map(|line| serde_json::from_str(line).expect("a logged line is JSON"))
            .collect()
    }

    /// Every verb the run's `oneharness_bin` was handed, one line each.
    fn verbs(&self) -> Vec<String> {
        self.workspace
            .read("verbs.log")
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// The `session context` and `compact` invocations since `earlier`.
    fn reads_since(&self, earlier: &Earlier) -> Vec<String> {
        self.verbs()[earlier.verbs..]
            .iter()
            .filter(|line| line.starts_with("session context") || line.starts_with("compact"))
            .cloned()
            .collect()
    }

    /// The agent-side token `member` ran under in `earlier`.
    fn earlier_token(&self, earlier: &Earlier, member: &str) -> String {
        self.conversations()[..earlier.conversations]
            .iter()
            .find(|line| line["who"] == member && line["side"] == "agent")
            .and_then(|line| line["token"].as_str())
            .unwrap_or_else(|| panic!("{member} logged no agent turn in the first run"))
            .to_string()
    }

    /// `member`'s turns of `side` since `earlier`, in order.
    fn since(&self, earlier: &Earlier, member: &str, side: &str) -> Vec<Value> {
        self.conversations()[earlier.conversations..]
            .iter()
            .filter(|line| line["who"] == member && line["side"] == side)
            .cloned()
            .collect()
    }

    /// The control record `member` kept in `run`, as written.
    fn control(&self, run: &str, member: &str) -> Value {
        let path = self
            .workspace
            .state()
            .join(run)
            .join("members")
            .join(member)
            .join("control.json");
        serde_json::from_str(&std::fs::read_to_string(&path).expect("a control record"))
            .expect("the control record is JSON")
    }
}

/// What a journey needs of its first run.
struct Earlier {
    /// Its run id.
    id: String,
    /// How many lines the stand-in had logged when it ended.
    conversations: usize,
    /// How many verbs the wrapper had logged when it ended.
    verbs: usize,
}

/// The one-identity claude-code chain the stand-in answers on.
const CHAIN: &str = "run_mode = \"fallback\"\nharnesses = [\"claude-code\"]\n";

fn run_id(run: &Run) -> String {
    run.of_kind("graph-started")[0]["labels"]["run_id"]
        .as_str()
        .expect("graph-started names its run")
        .to_string()
}

/// `member`'s one `conversation-continued`, asserted to be the only one and to
/// precede that member's first turn.
fn continued(run: &Run, member: &str) -> Value {
    let mine: Vec<Value> = run
        .of_kind("conversation-continued")
        .into_iter()
        .filter(|event| event["labels"]["member"] == member)
        .collect();
    assert_eq!(
        mine.len(),
        1,
        "expected one conversation-continued for {member}:\n{}",
        run.stdout
    );
    let event = mine.into_iter().next().expect("one");
    let first_turn = run
        .of_kind("turn-started")
        .into_iter()
        .filter(|turn| turn["labels"]["member"] == member)
        .filter_map(|turn| turn["seq"].as_u64())
        .min()
        .unwrap_or_else(|| panic!("{member} took no turn:\n{}", run.stdout));
    assert!(
        event["seq"].as_u64().expect("a seq") < first_turn,
        "{member}'s conversation-continued came after its first turn:\n{}",
        run.stdout
    );
    assert_eq!(event["payload"]["member"], member);
    event["payload"].clone()
}

/// Assert `member` settled having completed its task.
fn completed(run: &Run, member: &str) {
    let settled = run
        .of_kind("member-settled")
        .into_iter()
        .find(|event| event["labels"]["member"] == member)
        .unwrap_or_else(|| panic!("{member} did not settle:\n{}", run.stdout));
    assert_eq!(settled["payload"]["completed"], true, "{settled}");
}

/// Assert `member` started fresh since `earlier`: its first agent turn resumed
/// nothing and it completed.
fn started_fresh(journey: &Journey, earlier: &Earlier, run: &Run, member: &str) {
    let turns = journey.since(earlier, member, "agent");
    assert!(!turns.is_empty(), "{member} took no agent turn");
    assert_eq!(
        turns[0]["resumed"],
        Value::Null,
        "{member}'s first turn resumed a conversation"
    );
    completed(run, member);
}

fn reason(payload: &Value) -> &str {
    payload["reason"].as_str().unwrap_or_default()
}

#[test]
fn a_second_run_continues_each_workers_own_conversation_and_starts_each_supervisor_fresh() {
    let journey = Journey::new(&["alpha", "beta"]);
    let earlier = journey.first(&[]);
    // A run with no `--continues` reads no earlier conversation.
    let before = Earlier {
        id: String::new(),
        conversations: 0,
        verbs: 0,
    };
    assert!(
        journey.reads_since(&before).is_empty(),
        "the first run read a conversation: {:?}",
        journey.verbs()
    );
    let alpha = journey.earlier_token(&earlier, "alpha");
    let beta = journey.earlier_token(&earlier, "beta");
    assert_ne!(alpha, beta, "two workers shared one conversation");
    let first_run: BTreeSet<String> = journey.conversations()[..earlier.conversations]
        .iter()
        .filter_map(|line| line["token"].as_str().map(str::to_string))
        .collect();

    let run = journey.second(&earlier, &journey.dir_a(), &[], &[]);

    for (member, token) in [("alpha", &alpha), ("beta", &beta)] {
        let payload = continued(&run, member);
        assert_eq!(payload["status"], "continued", "{payload}");
        assert_eq!(payload["from_run"], earlier.id.as_str());
        assert_eq!(payload["context_tokens"], DEFAULT_CONTEXT_TOKENS);
        assert_eq!(payload.get("reason"), None, "{payload}");

        let turns = journey.since(&earlier, member, "agent");
        assert_eq!(
            turns[0]["resumed"],
            token.as_str(),
            "{member}'s first turn did not continue its own conversation"
        );
        let supervisor = journey.since(&earlier, member, "supervisor");
        assert!(!supervisor.is_empty(), "{member}'s supervisor took no turn");
        assert_eq!(supervisor[0]["resumed"], Value::Null, "{supervisor:?}");
        for turn in &supervisor {
            let resumed = turn["resumed"].as_str().unwrap_or_default();
            assert!(
                !first_run.contains(resumed),
                "{member}'s supervisor continued a first-run conversation: {turn}"
            );
        }
        assert_eq!(
            journey.control(&run_id(&run), member)["turn"]["address"]["session"],
            journey.control(&earlier.id, member)["turn"]["address"]["session"],
            "{member}'s control record does not name the session its namesake recorded"
        );
        completed(&run, member);
    }
    // `--output text` and `render` say the same, a line per member.
    let rendered = journey.rendered(&run);
    for member in ["alpha", "beta"] {
        let expected = format!(
            " {member} conversation-continued continued from {} ({DEFAULT_CONTEXT_TOKENS} tokens)",
            earlier.id
        );
        assert!(
            rendered.lines().any(|line| line.ends_with(&expected)),
            "no {expected:?} in:\n{rendered}"
        );
    }
    // Each read is of the worker's own recorded session, in directory A.
    let reads = journey.reads_since(&earlier);
    assert_eq!(reads.len(), 2, "{reads:?}");
    for member in ["alpha", "beta"] {
        let session = journey.control(&earlier.id, member)["turn"]["address"]["session"]
            .as_str()
            .expect("a session")
            .to_string();
        assert!(
            reads.iter().any(|read| read.starts_with("session context")
                && read.contains(&format!("--session {session} "))
                && read.contains(&format!("--cwd {}", journey.dir_a().display()))),
            "no session context of {session}: {reads:?}"
        );
    }
}

#[test]
fn a_conversation_above_the_threshold_is_compacted_before_the_first_turn() {
    let journey = Journey::new(&["alpha"]);
    let earlier = journey.first(&[("FAKE_HARNESS_CONTEXT_TOKENS", "5000")]);
    let token = journey.earlier_token(&earlier, "alpha");

    let run = journey.second(
        &earlier,
        &journey.dir_a(),
        &["--compact-above-tokens", "4000"],
        &[],
    );

    let payload = continued(&run, "alpha");
    assert_eq!(payload["status"], "compacted", "{payload}");
    assert_eq!(payload["context_tokens"], 5000);
    assert_eq!(payload["context_tokens_after"], 500);
    let compactions: Vec<String> = journey
        .reads_since(&earlier)
        .into_iter()
        .filter(|read| read.starts_with("compact"))
        .collect();
    assert_eq!(compactions.len(), 1, "{compactions:?}");
    let session = journey.control(&earlier.id, "alpha")["turn"]["address"]["session"]
        .as_str()
        .expect("a session")
        .to_string();
    assert!(
        compactions[0].contains(&format!("--session {session} ")),
        "{compactions:?}"
    );

    // The compaction forked the conversation before the first turn, and that
    // turn continued the fork.
    let since = &journey.conversations()[earlier.conversations..];
    let compaction = since
        .iter()
        .position(|line| line["side"] == "compact")
        .expect("the stand-in compacted");
    assert_eq!(since[compaction]["resumed"], token.as_str());
    let fork = since[compaction]["token"].as_str().expect("a fork");
    let first_turn = since
        .iter()
        .position(|line| line["who"] == "alpha" && line["side"] == "agent")
        .expect("alpha took a turn");
    assert!(
        compaction < first_turn,
        "the compaction ran after the first turn"
    );
    assert_eq!(since[first_turn]["resumed"], fork);
    completed(&run, "alpha");
    let expected = format!(
        " alpha conversation-continued compacted from {} (5000 -> 500 tokens)",
        earlier.id
    );
    let rendered = journey.rendered(&run);
    assert!(
        rendered.lines().any(|line| line.ends_with(&expected)),
        "no {expected:?} in:\n{rendered}"
    );
}

#[test]
fn a_conversation_at_or_below_the_threshold_or_with_none_is_continued_uncompacted() {
    let journey = Journey::new(&["alpha"]);
    let earlier = journey.first(&[("FAKE_HARNESS_CONTEXT_TOKENS", "5000")]);
    let token = journey.earlier_token(&earlier, "alpha");

    // Exactly at the threshold (only a conversation *larger* is compacted),
    // above it, and with no threshold at all, each continuing the same earlier
    // run, so each case is marked from where the one before it ended.
    let thresholds: [&[&str]; 3] = [
        &["--compact-above-tokens", "5000"],
        &["--compact-above-tokens", "6000"],
        &[],
    ];
    let mut mark = journey.again(&earlier);
    for extra in thresholds {
        mark = journey.again(&mark);
        let run = journey.second(
            &mark,
            &journey.dir_a(),
            extra,
            &[("FAKE_HARNESS_CONTEXT_TOKENS", "5000")],
        );

        let payload = continued(&run, "alpha");
        assert_eq!(payload["status"], "continued", "{extra:?}: {payload}");
        assert_eq!(payload["context_tokens"], 5000, "{extra:?}: {payload}");
        assert_eq!(payload.get("context_tokens_after"), None, "{extra:?}");
        let reads = journey.reads_since(&mark);
        assert!(
            reads.iter().all(|read| !read.starts_with("compact")),
            "{extra:?} compacted: {reads:?}"
        );
        assert_eq!(reads.len(), 1, "{extra:?}: {reads:?}");
        assert_eq!(
            journey.since(&mark, "alpha", "agent")[0]["resumed"],
            token.as_str(),
            "{extra:?} did not continue the earlier conversation"
        );
    }
}

#[test]
fn a_conversation_whose_size_cannot_be_read_is_continued_and_never_compacted() {
    let journey = Journey::new(&["alpha"]);
    let earlier = journey.first(&[("FAKE_HARNESS_CONTEXT_TOKENS", "none")]);
    let token = journey.earlier_token(&earlier, "alpha");

    let run = journey.second(
        &earlier,
        &journey.dir_a(),
        &["--compact-above-tokens", "10"],
        &[],
    );

    let payload = continued(&run, "alpha");
    assert_eq!(payload["status"], "continued", "{payload}");
    assert_eq!(payload.get("context_tokens"), None);
    assert!(
        reason(&payload).contains("context size could not be read"),
        "{payload}"
    );
    assert!(
        journey
            .reads_since(&earlier)
            .iter()
            .all(|read| !read.starts_with("compact")),
        "{:?}",
        journey.verbs()
    );
    assert_eq!(
        journey.since(&earlier, "alpha", "agent")[0]["resumed"],
        token.as_str()
    );
}

#[test]
fn a_compaction_that_fails_starts_the_worker_fresh() {
    let journey = Journey::new(&["alpha"]);
    let earlier = journey.first(&[("FAKE_HARNESS_CONTEXT_TOKENS", "5000")]);

    let run = journey.second(
        &earlier,
        &journey.dir_a(),
        &["--compact-above-tokens", "4000"],
        &[("FAKE_HARNESS_COMPACT", "fail")],
    );

    let payload = continued(&run, "alpha");
    assert_eq!(payload["status"], "fresh", "{payload}");
    assert!(
        reason(&payload).contains("compacting the earlier conversation failed")
            && reason(&payload).contains("the stand-in was told to refuse this compaction"),
        "{payload}"
    );
    started_fresh(&journey, &earlier, &run, "alpha");
}

#[test]
fn a_compaction_that_crashes_or_answers_no_report_starts_the_worker_fresh() {
    let journey = Journey::new(&["alpha"]);
    let earlier = journey.first(&[("FAKE_HARNESS_CONTEXT_TOKENS", "5000")]);

    for (mode, says) in [
        ("fail", vec!["exited 4", CRASHED_LINE]),
        ("garbage", vec!["not a compaction report", "expected"]),
    ] {
        let from = journey.again(&earlier);
        let run = journey.second(
            &from,
            &journey.dir_a(),
            &["--compact-above-tokens", "4000"],
            &[("CONTINUES_COMPACT", mode)],
        );
        let payload = continued(&run, "alpha");
        assert_eq!(payload["status"], "fresh", "{mode}: {payload}");
        assert!(
            reason(&payload).contains("compacting the earlier conversation failed"),
            "{mode}: {payload}"
        );
        for part in says {
            assert!(
                reason(&payload).contains(part),
                "{mode}: {part:?} not in {payload}"
            );
        }
        assert_eq!(
            journey
                .reads_since(&from)
                .iter()
                .filter(|read| read.starts_with("compact"))
                .count(),
            1,
            "{mode}: {:?}",
            journey.verbs()
        );
        started_fresh(&journey, &from, &run, "alpha");
    }
}

#[test]
fn a_detached_run_is_handed_the_continuation_and_its_threshold() {
    let journey = Journey::new(&["alpha"]);
    let earlier = journey.first(&[("FAKE_HARNESS_CONTEXT_TOKENS", "5000")]);
    let token = journey.earlier_token(&earlier, "alpha");

    let detached = journey.run(
        &journey.dir_a(),
        &[
            "--continues",
            &earlier.id,
            "--compact-above-tokens",
            "4000",
            "--detach",
        ],
        &[],
    );
    detached.expect_code(0);
    let started: Value =
        serde_json::from_str(detached.stdout.trim()).expect("--detach prints one JSON object");
    let path = started["events_path"].as_str().expect("a path").to_string();
    until("the detached run to settle", || {
        std::fs::read_to_string(&path).is_ok_and(|stream| stream.contains("\"graph-settled\""))
    });
    let stream = Run {
        code: 0,
        stdout: std::fs::read_to_string(&path).expect("the detached stream"),
        stderr: String::new(),
    };

    let payload = continued(&stream, "alpha");
    assert_eq!(payload["status"], "compacted", "{payload}");
    assert_eq!(payload["from_run"], earlier.id.as_str());
    let since = &journey.conversations()[earlier.conversations..];
    assert!(
        since
            .iter()
            .any(|line| line["side"] == "compact" && line["resumed"] == token.as_str()),
        "the detached run did not compact the earlier conversation: {since:?}"
    );
    completed(&stream, "alpha");
}

#[test]
fn a_cancel_reaps_a_compaction_still_in_flight() {
    let journey = Journey::new(&["alpha"]);
    let earlier = journey.first(&[("FAKE_HARNESS_CONTEXT_TOKENS", "5000")]);
    let marker = journey.workspace.at("compacting");
    let named = marker.display().to_string();

    let child = journey.spawn(
        &journey.dir_a(),
        &["--continues", &earlier.id, "--compact-above-tokens", "4000"],
        &[
            ("CONTINUES_COMPACT", "hang"),
            ("CONTINUES_COMPACT_MARKER", &named),
        ],
    );
    until("the compaction to start", || marker.exists());
    let state = journey.workspace.state();
    let running = std::fs::read_dir(&state)
        .expect("the state directory")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .find(|run| *run != earlier.id)
        .expect("the continuing run recorded itself");
    let scratch = state
        .join(&running)
        .join("members/alpha")
        .display()
        .to_string();
    assert!(
        !oneagentgraph::scratch::stamped_for(&scratch).is_empty(),
        "the compaction in flight is not stamped for its member"
    );

    journey
        .workspace
        .run(&["cancel", &running, "alpha", "--kill"])
        .expect_code(0);

    until("the compaction to be reaped", || {
        oneagentgraph::scratch::stamped_for(&scratch).is_empty()
    });
    let output = child.wait_with_output().expect("the run exits");
    assert!(
        output.status.code().is_some(),
        "the cancelled run never exited"
    );
}

#[test]
fn an_oneharness_bin_that_cannot_start_says_so_before_the_member_dies() {
    let journey = Journey::new(&["alpha"]);
    let earlier = journey.first(&[]);
    let missing = journey.workspace.unreachable_harness();

    let run = journey.run(
        &journey.dir_a(),
        &["--continues", &earlier.id],
        &[("ONEAGENTGRAPH_ONEHARNESS_BIN", &missing)],
    );

    run.expect_code(1);
    let payload = continued(&run, "alpha");
    assert_eq!(payload["status"], "fresh", "{payload}");
    assert!(
        reason(&payload).contains("cannot run") && reason(&payload).contains(&missing),
        "{payload}"
    );
    assert_eq!(run.of_kind("member-died").len(), 1, "{}", run.stdout);
}

/// Each case that calls no `oneharness` verb: the worker starts fresh naming
/// the case, and nothing read the earlier conversation.
fn assert_fresh_without_reading(journey: &Journey, earlier: &Earlier, run: &Run, says: &[&str]) {
    let payload = continued(run, "alpha");
    assert_eq!(payload["status"], "fresh", "{payload}");
    for part in says {
        assert!(reason(&payload).contains(part), "{part:?} not in {payload}");
    }
    assert!(
        journey.reads_since(earlier).is_empty(),
        "an earlier conversation was read: {:?}",
        journey.reads_since(earlier)
    );
    started_fresh(journey, earlier, run, "alpha");
}

#[test]
fn a_run_id_with_no_record_starts_the_worker_fresh() {
    let journey = Journey::new(&["alpha"]);
    let nothing = Earlier {
        id: "node-scope-1-1".to_string(),
        conversations: 0,
        verbs: 0,
    };
    let run = journey.second(&nothing, &journey.dir_a(), &[], &[]);
    assert_fresh_without_reading(&journey, &nothing, &run, &["no run", "node-scope-1-1"]);
}

#[test]
fn an_earlier_run_with_no_namesake_starts_the_worker_fresh() {
    let journey = Journey::new(&["gamma"]);
    let earlier = journey.first(&[]);
    journey.graph(&["alpha"], "");

    let run = journey.second(&earlier, &journey.dir_a(), &[], &[]);

    assert_fresh_without_reading(&journey, &earlier, &run, &["no member named alpha"]);
}

#[test]
fn an_earlier_member_with_no_control_record_starts_the_worker_fresh() {
    let journey = Journey::new(&["alpha"]);
    let earlier = journey.first(&[]);
    // llmlint: ignore-block[tests_mirror_real_usage] the condition under test
    // is a record that went missing from a run directory between two runs —
    // the setup this task's acceptance criteria prescribe ("the earlier
    // member's control record is removed before the second run"). No interface
    // removes one file of a run on purpose; what reaches it in practice is a
    // run directory damaged or pruned from outside, which is what this is.
    let record = journey
        .workspace
        .state()
        .join(&earlier.id)
        .join("members/alpha/control.json");
    std::fs::remove_file(&record).expect("the first run kept a control record");
    // llmlint: ignore-end[tests_mirror_real_usage]

    let run = journey.second(&earlier, &journey.dir_a(), &[], &[]);

    assert_fresh_without_reading(
        &journey,
        &earlier,
        &run,
        &["kept no control record for alpha"],
    );
}

#[test]
fn an_earlier_member_whose_control_was_unavailable_starts_the_worker_fresh() {
    let journey = Journey::new(&["alpha"]);
    // The first run's oneharness state is too deep for any control socket to
    // bind under, so its worker runs uncontrolled and its record says why —
    // the state a harness with no lever leaves, reached through a real run.
    let deep = journey
        .workspace
        .path()
        .join("a-state-root-nested-so-deep-that-no-unix-socket-address-under-it-fits")
        .join("the-platform-limit-on-any-host-this-suite-runs-on");
    let earlier = journey.first(&[("XDG_STATE_HOME", &deep.display().to_string())]);
    let recorded = journey.control(&earlier.id, "alpha");
    assert_eq!(recorded["turn"]["state"], "unavailable", "{recorded}");
    let why = recorded["turn"]["reason"]
        .as_str()
        .expect("an unavailable turn says why")
        .to_string();

    let run = journey.second(&earlier, &journey.dir_a(), &[], &[]);

    assert_fresh_without_reading(&journey, &earlier, &run, &["unavailable", &why]);
}

#[test]
fn a_second_run_in_another_directory_starts_the_worker_fresh() {
    let journey = Journey::new(&["alpha"]);
    let earlier = journey.first(&[]);

    let run = journey.second(&earlier, &journey.dir_b(), &[], &[]);

    let a = journey.dir_a().display().to_string();
    let b = journey.dir_b().display().to_string();
    assert_fresh_without_reading(&journey, &earlier, &run, &[&a, &b]);
    let opening = format!(
        " alpha conversation-continued fresh from {}: the earlier conversation was filed \
         under {a}",
        earlier.id
    );
    let rendered = journey.rendered(&run);
    assert!(
        rendered.lines().any(|line| line.contains(&opening)),
        "no {opening:?} in:\n{rendered}"
    );
}

/// oneharness keys a conversation by the spelling of the directory it ran in,
/// so a link to directory A is another directory as far as the earlier
/// conversation goes: nothing is read through it, and the reason names both.
#[test]
fn a_second_run_through_a_link_to_the_same_directory_starts_the_worker_fresh() {
    let journey = Journey::new(&["alpha"]);
    let earlier = journey.first(&[]);
    let alias = journey.workspace.at("work-alias");
    std::os::unix::fs::symlink(journey.dir_a(), &alias).expect("a link to directory A");

    let run = journey.second(&earlier, &alias, &[], &[]);

    let a = journey.dir_a().display().to_string();
    let link = alias.display().to_string();
    assert_fresh_without_reading(&journey, &earlier, &run, &[&a, &link]);
}

#[test]
fn a_session_context_that_exits_non_zero_starts_the_worker_fresh() {
    let journey = Journey::new(&["alpha"]);
    let earlier = journey.first(&[]);

    let run = journey.second(
        &earlier,
        &journey.dir_a(),
        &[],
        &[("CONTINUES_SESSION_CONTEXT", "fail")],
    );

    let payload = continued(&run, "alpha");
    assert_eq!(payload["status"], "fresh", "{payload}");
    assert!(
        reason(&payload).contains("exited 3") && reason(&payload).contains(REFUSED_LINE),
        "{payload}"
    );
    started_fresh(&journey, &earlier, &run, "alpha");
}

#[test]
fn a_session_context_that_answers_prose_starts_the_worker_fresh() {
    let journey = Journey::new(&["alpha"]);
    let earlier = journey.first(&[]);

    let run = journey.second(
        &earlier,
        &journey.dir_a(),
        &[],
        &[("CONTINUES_SESSION_CONTEXT", "garbage")],
    );

    let payload = continued(&run, "alpha");
    assert_eq!(payload["status"], "fresh", "{payload}");
    assert!(
        reason(&payload).contains("not a session context") && reason(&payload).contains("expected"),
        "the reason does not quote the parse error: {payload}"
    );
    started_fresh(&journey, &earlier, &run, "alpha");
}

#[test]
fn a_conversation_whose_transcript_is_gone_starts_the_worker_fresh() {
    let journey = Journey::new(&["alpha"]);
    let earlier = journey.first(&[]);
    let token = journey.earlier_token(&earlier, "alpha");
    let transcript = find(&journey.workspace.at("claude"), &format!("{token}.jsonl"))
        .expect("the stand-in filed the first conversation");
    std::fs::remove_file(&transcript).expect("remove the transcript");

    let run = journey.second(&earlier, &journey.dir_a(), &[], &[]);

    let payload = continued(&run, "alpha");
    assert_eq!(payload["status"], "fresh", "{payload}");
    assert!(
        reason(&payload).contains("is gone") && reason(&payload).contains(&token),
        "the reason is not the session context's own: {payload}"
    );
    started_fresh(&journey, &earlier, &run, "alpha");
}

#[test]
fn a_filter_excluding_the_event_still_continues_the_conversation() {
    let journey = Journey::new(&["alpha"]);
    let earlier = journey.first(&[]);
    let token = journey.earlier_token(&earlier, "alpha");
    journey.graph(
        &["alpha"],
        "events:\n  filter:\n    exclude:\n      - {kind: conversation-continued}\n",
    );

    let run = journey.second(&earlier, &journey.dir_a(), &[], &[]);

    assert!(
        run.of_kind("conversation-continued").is_empty(),
        "the filter let a conversation-continued through:\n{}",
        run.stdout
    );
    assert_eq!(
        journey.since(&earlier, "alpha", "agent")[0]["resumed"],
        token.as_str()
    );
    completed(&run, "alpha");
}

#[test]
fn an_unusable_continuation_is_refused_before_any_member_starts() {
    let journey = Journey::new(&["alpha"]);
    let input = journey.workspace.write("material.txt", "the work to judge");
    let input = input.display().to_string();
    for (args, says) in [
        // A threshold says when to compact a conversation it continues.
        (vec!["--compact-above-tokens", "10"], "--continues"),
        // A run id is joined onto the state directory, so one that could name
        // a path outside it is no run id.
        (vec!["--continues", "../elsewhere"], "--continues"),
        // A judge-only run starts no agent side, so it has nothing to continue.
        (
            vec![
                "--continues",
                "node-scope-1-1",
                "--judge-only",
                "--member",
                "alpha",
                "--input",
                &input,
            ],
            "--judge-only",
        ),
    ] {
        let run = journey.run(&journey.dir_a(), &args, &[]);
        run.expect_code(2);
        assert!(run.stdout.trim().is_empty(), "{args:?}: {}", run.stdout);
        assert!(run.stderr.contains(says), "{args:?}: {}", run.stderr);
        assert!(
            journey.conversations().is_empty(),
            "{args:?}: a member started"
        );
        assert!(
            std::fs::read_dir(journey.workspace.state())
                .expect("the state directory")
                .next()
                .is_none(),
            "{args:?}: a run was recorded"
        );
    }
}

/// The one file named `name` anywhere under `root`.
fn find(root: &Path, name: &str) -> Option<PathBuf> {
    for entry in std::fs::read_dir(root).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find(&path, name) {
                return Some(found);
            }
        } else if path.file_name().is_some_and(|file| file == name) {
            return Some(path);
        }
    }
    None
}

/// A `session context` answer for `session`, as oneharness spells one, with
/// `status`, `context_tokens` and `reason` as a journey gives them.
fn context_answer(session: &str, status: &str, tokens: Value, reason: Value) -> String {
    serde_json::json!({
        "schema_version": "0.1",
        "session": session,
        "harness": "claude-code",
        "token": null,
        "status": status,
        "context_tokens": tokens,
        "reason": reason,
    })
    .to_string()
}

/// A `compact` report for `session`, as oneharness spells one.
fn compact_answer(session: &str, status: &str, after: Value, error: Option<&str>) -> String {
    let mut report = serde_json::json!({
        "schema_version": "0.1",
        "status": status,
        "session": session,
        "harness": "claude-code",
        "context_tokens_before": 5000,
        "context_tokens_after": after,
        "usage": {},
    });
    if let Some(error) = error {
        report["error"] = Value::String(error.to_string());
    }
    report.to_string()
}

/// The session `member`'s namesake recorded in `earlier`.
fn earlier_session(journey: &Journey, earlier: &Earlier, member: &str) -> String {
    journey.control(&earlier.id, member)["turn"]["address"]["session"]
        .as_str()
        .expect("a recorded session")
        .to_string()
}

#[test]
fn answers_that_name_no_reason_say_so_in_the_reason() {
    let journey = Journey::new(&["alpha"]);
    let earlier = journey.first(&[]);
    let session = earlier_session(&journey, &earlier, "alpha");
    let token = journey.earlier_token(&earlier, "alpha");

    // A conversation oneharness says cannot be resumed, without saying why.
    let from = journey.again(&earlier);
    let answer = context_answer(&session, "not-resumable", Value::Null, Value::Null);
    let run = journey.second(
        &from,
        &journey.dir_a(),
        &[],
        &[
            ("CONTINUES_SESSION_CONTEXT", "answer"),
            ("CONTINUES_ANSWER", &answer),
        ],
    );
    let payload = continued(&run, "alpha");
    assert_eq!(payload["status"], "fresh", "{payload}");
    assert!(reason(&payload).contains("cannot be resumed"), "{payload}");
    started_fresh(&journey, &from, &run, "alpha");

    // A size oneharness could not read, again without saying why: continued,
    // never compacted, and the reason says no reason was named.
    let from = journey.again(&earlier);
    let answer = context_answer(&session, "resumable", Value::Null, Value::Null);
    let run = journey.second(
        &from,
        &journey.dir_a(),
        &["--compact-above-tokens", "10"],
        &[
            ("CONTINUES_SESSION_CONTEXT", "answer"),
            ("CONTINUES_ANSWER", &answer),
        ],
    );
    let payload = continued(&run, "alpha");
    assert_eq!(payload["status"], "continued", "{payload}");
    assert!(
        reason(&payload).contains("context size could not be read")
            && reason(&payload).contains("oneharness named no reason"),
        "{payload}"
    );
    assert!(
        journey
            .reads_since(&from)
            .iter()
            .all(|read| !read.starts_with("compact")),
        "{:?}",
        journey.verbs()
    );
    assert_eq!(
        journey.since(&from, "alpha", "agent")[0]["resumed"],
        token.as_str()
    );
}

#[test]
fn a_completed_compaction_with_no_after_count_continues_without_one() {
    let journey = Journey::new(&["alpha"]);
    let earlier = journey.first(&[("FAKE_HARNESS_CONTEXT_TOKENS", "5000")]);
    let session = earlier_session(&journey, &earlier, "alpha");
    let token = journey.earlier_token(&earlier, "alpha");

    let answer = compact_answer(&session, "completed", Value::Null, None);
    let run = journey.second(
        &earlier,
        &journey.dir_a(),
        &["--compact-above-tokens", "4000"],
        &[
            ("FAKE_HARNESS_CONTEXT_TOKENS", "5000"),
            ("CONTINUES_COMPACT", "answer"),
            ("CONTINUES_ANSWER", &answer),
        ],
    );

    let payload = continued(&run, "alpha");
    assert_eq!(payload["status"], "compacted", "{payload}");
    assert_eq!(payload["context_tokens"], 5000);
    assert_eq!(payload.get("context_tokens_after"), None, "{payload}");
    assert_eq!(
        journey.since(&earlier, "alpha", "agent")[0]["resumed"],
        token.as_str()
    );
    completed(&run, "alpha");
}

#[test]
fn a_failed_compaction_naming_no_error_quotes_its_exit_and_stderr() {
    let journey = Journey::new(&["alpha"]);
    let earlier = journey.first(&[("FAKE_HARNESS_CONTEXT_TOKENS", "5000")]);
    let session = earlier_session(&journey, &earlier, "alpha");

    // A report saying `failed` with no `error`, on an exit of 1 and an empty
    // standard error: both fall back to saying what there was.
    let from = journey.again(&earlier);
    let answer = compact_answer(&session, "failed", Value::Null, None);
    let run = journey.second(
        &from,
        &journey.dir_a(),
        &["--compact-above-tokens", "4000"],
        &[
            ("CONTINUES_COMPACT", "answer"),
            ("CONTINUES_ANSWER", &answer),
            ("CONTINUES_ANSWER_EXIT", "1"),
        ],
    );
    let payload = continued(&run, "alpha");
    assert_eq!(payload["status"], "fresh", "{payload}");
    for part in [
        "compacting the earlier conversation failed",
        "reported it failed",
        "exited 1",
        "its standard error was empty",
    ] {
        assert!(reason(&payload).contains(part), "{part:?} not in {payload}");
    }
    started_fresh(&journey, &from, &run, "alpha");

    // No report at all, and nothing on standard error either.
    let from = journey.again(&earlier);
    let run = journey.second(
        &from,
        &journey.dir_a(),
        &["--compact-above-tokens", "4000"],
        &[("CONTINUES_COMPACT", "silent")],
    );
    let payload = continued(&run, "alpha");
    assert_eq!(payload["status"], "fresh", "{payload}");
    assert!(
        reason(&payload).contains("exited 5")
            && reason(&payload).contains("its standard error was empty"),
        "{payload}"
    );
    started_fresh(&journey, &from, &run, "alpha");
}

#[test]
fn a_session_context_killed_by_a_signal_says_it_ended_without_an_exit_code() {
    let journey = Journey::new(&["alpha"]);
    let earlier = journey.first(&[]);

    let run = journey.second(
        &earlier,
        &journey.dir_a(),
        &[],
        &[("CONTINUES_SESSION_CONTEXT", "killed")],
    );

    let payload = continued(&run, "alpha");
    assert_eq!(payload["status"], "fresh", "{payload}");
    assert!(
        reason(&payload).contains("ended without an exit code"),
        "{payload}"
    );
    started_fresh(&journey, &earlier, &run, "alpha");
}

#[test]
fn a_recorded_session_store_is_where_both_verbs_read_the_conversation() {
    let journey = Journey::new(&["alpha"]);
    let earlier = journey.first(&[("FAKE_HARNESS_CONTEXT_TOKENS", "5000")]);
    let session = earlier_session(&journey, &earlier, "alpha");

    // Move oneharness's store out of its default place, and record the move
    // as onejudge would have reported a configured store: the earlier
    // conversation is now found only through the recorded `session_dir`.
    let default = journey
        .workspace
        .session_store()
        .join("oneharness")
        .join("sessions");
    let moved = journey.workspace.at("moved-sessions");
    std::fs::rename(&default, &moved).expect("move the session store");
    let control = journey
        .workspace
        .state()
        .join(&earlier.id)
        .join("members")
        .join("alpha")
        .join("control.json");
    let mut record = journey.control(&earlier.id, "alpha");
    record["turn"]["address"]["session_dir"] = Value::String(moved.display().to_string());
    std::fs::write(&control, record.to_string()).expect("rewrite the control record");

    let run = journey.second(
        &earlier,
        &journey.dir_a(),
        &["--compact-above-tokens", "4000"],
        &[],
    );

    let payload = continued(&run, "alpha");
    assert_eq!(payload["status"], "compacted", "{payload}");
    assert_eq!(payload["context_tokens"], 5000);
    let reads = journey.reads_since(&earlier);
    assert_eq!(reads.len(), 2, "{reads:?}");
    for read in &reads {
        assert!(
            read.contains(&format!("--session {session} "))
                && read.contains(&format!("--session-dir {} ", moved.display())),
            "{read:?} does not read the recorded store"
        );
    }
    completed(&run, "alpha");
}
