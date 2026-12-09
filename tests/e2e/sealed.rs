//! Sealed members, end to end: a member whose every side runs inside one
//! oneharness confidentiality domain (`docs/contract.md`, *Sealed members*).
//!
//! Every journey drives the compiled `oneagentgraph` binary, with oneharness and
//! onejudge real and only the paid harness doubled: `oneagentgraph-fake-harness`,
//! run as a cleared `claude-code` variant through ordinary oneharness config and
//! answering the billing handshake a sealed turn opens with.
//!
//! **Canaries.** Every string a journey plants where sealed content lives — a
//! prompt, a reply, a tool's input and output, a child's stdout and stderr, a
//! judge's reason, an interrupt's text — carries [`CANARY`], and so does the
//! name of the domain's root, so one search finds any of them, and any path
//! under the root, in a place it must never reach. Nothing here is real data:
//! every value is synthetic and says so.

// llmlint: ignore-file[e2e_not_mocked] the same declaration its sibling journey
// files carry, and for the same reason — see tests/e2e/support.rs: the paid
// harness process is the one sanctioned double, replaced at oneharness's own
// per-harness `bin` seam.

use std::path::{Path, PathBuf};

use oneharness_core::io::confidentiality::Domain;
use serde_json::Value;

use crate::support::{fake_harness, make_executable, oneharness_bin, until, Run, Workspace, BASE};

/// What every planted string, and the domain root's own name, carries.
const CANARY: &str = "qzcanary";

/// The domain every sealed member of these journeys is sealed in.
const DOMAIN: &str = "acme-sealed";

/// A second domain, for a side that disagrees.
const OTHER: &str = "other-sealed";

/// `what`, as a planted string.
fn canary(what: &str) -> String {
    format!("{CANARY}-{what}")
}

/// One journey's workspace with a declared, initialized domain beside it.
struct Sandbox {
    workspace: Workspace,
}

impl Sandbox {
    fn new() -> Self {
        let sandbox = Self {
            workspace: Workspace::new(),
        };
        std::fs::create_dir_all(sandbox.workspace.at("home/.config")).expect("a home");
        // The host's own declaration of its domains: the user-level oneharness
        // file, which every profile below extends and which a process outside
        // the domain discovers them through.
        let mut declared = String::new();
        for domain in [DOMAIN, OTHER] {
            declared.push_str(&format!(
                "[domains.{domain}]\nroot = {:?}\nkey = {{ file = {:?} }}\nbilling = \"api-key\"\n",
                sandbox.root_of(domain).display().to_string(),
                sandbox
                    .workspace
                    .at(&format!("{domain}.key"))
                    .display()
                    .to_string(),
            ));
        }
        sandbox.workspace.write("domains.toml", &declared);
        sandbox.domain().init().expect("a fresh root and key");
        sandbox
    }

    fn root_of(&self, domain: &str) -> PathBuf {
        self.workspace.at(&format!("{CANARY}-root-{domain}"))
    }

    /// The sealed domain's root.
    fn root(&self) -> PathBuf {
        self.root_of(DOMAIN)
    }

    /// The domain, opened the way a cleared reader opens it.
    fn domain(&self) -> Domain {
        let text = self.workspace.read("domains.toml");
        let config = oneharness_core::domain::config::parse(&text).expect("the declaration reads");
        Domain::new(
            DOMAIN.to_string(),
            config.domains.get(DOMAIN).expect("declared").clone(),
        )
        .expect("a usable declaration")
    }

    /// The environment every process of a journey runs in: a home of its own,
    /// and the user-level oneharness file that declares the domains.
    fn env(&self) -> Vec<(&'static str, String)> {
        vec![
            ("HOME", self.workspace.at("home").display().to_string()),
            (
                "XDG_CONFIG_HOME",
                self.workspace.at("home/.config").display().to_string(),
            ),
            (
                "ONEHARNESS_CONFIG",
                self.workspace.at("domains.toml").display().to_string(),
            ),
        ]
    }

    /// One oneharness profile running the double as cleared variants of
    /// `claude-code`, each with its own environment.
    ///
    /// `sealed` is the domain the file itself names, if it names one. Every
    /// variant is cleared for both domains and answers the billing handshake as
    /// an API-key account; `mark` is what each one's every word carries.
    fn profile(
        &self,
        file: &str,
        sealed: Option<&str>,
        mark: &str,
        variants: &[(&str, &[(&str, &str)])],
    ) {
        let mut text = String::new();
        if let Some(domain) = sealed {
            text.push_str(&format!("domain = {domain:?}\n"));
        }
        let chain: Vec<String> = variants
            .iter()
            .map(|(variant, _)| format!("\"claude-code:{variant}\""))
            .collect();
        text.push_str(&format!(
            "extends = \"domains.toml\"\nrun_mode = \"fallback\"\nharnesses = [{}]\n\
             [harness.claude-code]\nbin = {:?}\n",
            chain.join(", "),
            fake_harness()
        ));
        for (variant, env) in variants {
            text.push_str(&format!(
                "[harness.claude-code.variant.{variant}]\nbilling = \"api-key\"\n\
                 cleared_domains = [{DOMAIN:?}, {OTHER:?}]\n\
                 [harness.claude-code.variant.{variant}.env]\n\
                 ANTHROPIC_API_KEY = \"synthetic-key-not-a-credential\"\n\
                 FAKE_HARNESS_ACCOUNT = \"api-key\"\n\
                 FAKE_HARNESS_CANARY = {:?}\n",
                canary(mark)
            ));
            for (name, value) in *env {
                text.push_str(&format!("{name} = {value:?}\n"));
            }
        }
        self.workspace.write(file, &text);
    }

    /// An executable shell script at `name`.
    fn script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.workspace.write(name, &format!("#!/bin/sh\n{body}"));
        make_executable(&path);
        path
    }

    fn run(&self, args: &[&str]) -> Run {
        let env = self.env();
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        self.workspace.run_with(args, &env)
    }

    /// Everything the domain's store holds, decrypted with its key — what a
    /// reader cleared for the domain can read.
    fn stored(&self) -> String {
        let store = self.domain().store().expect("the domain's key");
        let mut all = String::new();
        let history = self.root().join("history");
        for kind in std::fs::read_dir(&history).into_iter().flatten().flatten() {
            if !kind.path().is_dir() {
                continue;
            }
            for entry in std::fs::read_dir(kind.path())
                .into_iter()
                .flatten()
                .flatten()
            {
                let reference = format!(
                    "{DOMAIN}:{}/{}",
                    kind.file_name().to_string_lossy(),
                    entry.file_name().to_string_lossy()
                );
                let Ok(reference) = reference.parse() else {
                    continue;
                };
                if let Ok(bytes) = store.get(&reference, "sealed-journey") {
                    all.push_str(&String::from_utf8_lossy(&bytes));
                    all.push('\n');
                }
            }
        }
        all
    }

    /// Every file under the run store, as one text: the whole of what the
    /// graph's state directory holds.
    fn state_text(&self) -> String {
        fn walk(dir: &Path, into: &mut String) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                into.push_str(&path.display().to_string());
                into.push('\n');
                if path.is_dir() {
                    walk(&path, into);
                } else if let Ok(bytes) = std::fs::read(&path) {
                    into.push_str(&String::from_utf8_lossy(&bytes));
                    into.push('\n');
                }
            }
        }
        let mut all = String::new();
        walk(&self.workspace.state(), &mut all);
        all
    }
}

/// The events of `run` one member published, by kind.
fn of(run: &Run, member: &str, kind: &str) -> Vec<Value> {
    run.events()
        .into_iter()
        .filter(|event| event["kind"] == kind && event["labels"]["member"] == member)
        .collect()
}

#[test]
fn a_sealed_member_of_each_kind_settles_beside_an_unsealed_one() {
    let sandbox = Sandbox::new();
    sandbox.profile("two.toml", None, "two", &[("cleared", &[])]);
    sandbox.profile("two.judge.toml", None, "twojudge", &[("cleared", &[])]);
    sandbox.profile("solo.toml", None, "solo", &[("cleared", &[])]);
    sandbox.workspace.graph(&format!(
        concat!(
            "version: 14\nname: sealed-scope\n",
            "env:\n  ONEHARNESS_BIN_CLAUDE_CODE: {fake}\n",
            "members:\n",
            "  two:\n    kind: onejudge\n    domain: {domain}\n    base_config: ./base.yaml\n",
            "    agent:\n      oneharness_config: ./two.toml\n",
            "    judge:\n      oneharness_config: ./two.judge.toml\n",
            "    mode: bypass\n",
            "  solo:\n    kind: oneharness\n    domain: {domain}\n",
            "    oneharness_config: ./solo.toml\n",
            "  open:\n    kind: oneharness\n    oneharness_config: ./oneharness.toml\n",
        ),
        fake = fake_harness(),
        domain = DOMAIN,
    ));
    let dir = sandbox.workspace.dir().display().to_string();
    let run = sandbox.run(&[
        "run",
        "./graph.yaml",
        "--task",
        "do the thing fake:complete-now",
        "--dir",
        &dir,
    ]);
    if run.code != 0 {
        eprintln!("--- store ---\n{}", sandbox.stored());
    }
    run.expect_code(0);
}

/// A command judge speaking onejudge's `docs/protocol.md`: it says something on
/// stderr, answers `completion:false` with a message on its first `supervisor`
/// request and `completion:true` after, and marks every word of every answer.
fn command_judge(sandbox: &Sandbox) {
    let asked = sandbox.workspace.at("scan.requests");
    sandbox.script(
        "judge.sh",
        &format!(
            r#"IFS= read -r request
printf '%s\n' "$request" >> {asked:?}
printf '%s\n' {stderr:?} >&2
case "$request" in
  *'"op":"supervisor"'*)
    if [ "$(grep -c '"op":"supervisor"' {asked:?})" -le 1 ]; then
      printf '%s\n' '{{"completion":false,"message":{message:?},"reason":{reason:?}}}'
    else
      printf '%s\n' '{{"completion":true,"reason":{done:?}}}'
    fi ;;
  *'"op":"judge"'*) printf '%s\n' '{{"value":true,"reason":{verdict:?}}}' ;;
  *'"op":"assess"'*) printf '%s\n' '{{"text":{assessment:?}}}' ;;
  *) printf '%s\n' '{{"message":"next","stop":false}}' ;;
esac
"#,
            asked = asked.display().to_string(),
            stderr = canary("scan-stderr"),
            message = canary("scan-message"),
            reason = canary("scan-reason"),
            done = canary("scan-done-reason"),
            verdict = canary("scan-verdict-reason"),
            assessment = canary("scan-assessment"),
        ),
    );
}

/// The canary sweep's graph: a sealed two-party member judged by a harness
/// judge and a command judge, a sealed single-sided member with two pre-turn
/// views, a sealed single-sided member whose whole chain refuses, and an
/// unsealed member.
fn sweep_graph(sandbox: &Sandbox) {
    sandbox.profile("two.toml", None, "two", &[("cleared", &[])]);
    sandbox.profile("two.judge.toml", None, "twojudge", &[("cleared", &[])]);
    sandbox.profile("solo.toml", None, "solo", &[("cleared", &[])]);
    sandbox.profile(
        "dead.toml",
        None,
        "dead",
        &[
            ("first", &[("FAKE_HARNESS_REFUSAL", "auth")]),
            ("second", &[("FAKE_HARNESS_REFUSAL", "auth")]),
        ],
    );
    command_judge(sandbox);
    sandbox.script(
        "view-ok.sh",
        &format!(
            "printf '%s\\n' {:?}\nprintf '%s\\n' {:?} >&2\n",
            canary("view-ok-stdout"),
            canary("view-ok-stderr")
        ),
    );
    sandbox.script(
        "view-fail.sh",
        &format!(
            "printf '%s\\n' {:?}\nprintf '%s\\n' {:?} >&2\nexit 1\n",
            canary("view-fail-stdout"),
            canary("view-fail-stderr")
        ),
    );
    sandbox.workspace.write(
        "sealed.base.yaml",
        &format!(
            "{BASE}evals:\n  - criterion: {:?}\n    kind: boolean\nassessment: {:?}\n",
            canary("criterion"),
            canary("assessment-request"),
        ),
    );
    sandbox.workspace.graph(&format!(
        concat!(
            "version: 14\nname: sealed-scope\n",
            "env:\n  ONEHARNESS_BIN_CLAUDE_CODE: {fake}\n",
            "members:\n",
            "  two:\n    kind: onejudge\n    domain: {domain}\n",
            "    base_config: ./sealed.base.yaml\n",
            "    task: {two_task:?}\n",
            "    agent:\n      oneharness_config: ./two.toml\n",
            "    judge:\n",
            "      - oneharness_config: ./two.judge.toml\n        label: reviewer\n",
            "      - command: [./judge.sh]\n        label: scan\n",
            "    mode: bypass\n",
            "  solo:\n    kind: oneharness\n    domain: {domain}\n",
            "    oneharness_config: ./solo.toml\n",
            "    task: {solo_task:?}\n",
            "    pre_turn:\n",
            "      - {{command: [{view_ok:?}], label: queue}}\n",
            "      - {{command: [{view_fail:?}], label: broken}}\n",
            "  dead:\n    kind: oneharness\n    domain: {domain}\n",
            "    oneharness_config: ./dead.toml\n",
            "    task: {dead_task:?}\n",
            "  open:\n    kind: oneharness\n    oneharness_config: ./oneharness.toml\n",
            "    task: \"plainmark words fake:complete-now\"\n",
        ),
        fake = fake_harness(),
        domain = DOMAIN,
        // A view runs in its member's own directory, so each is named whole.
        view_ok = sandbox.workspace.at("view-ok.sh").display().to_string(),
        view_fail = sandbox.workspace.at("view-fail.sh").display().to_string(),
        // Held rather than parked: a judge's prompt embeds the transcript, so
        // every sentinel here reaches each judge too, and a hold whose file
        // exists by then holds nobody.
        two_task = format!(
            "{} fake:entered={} fake:hold={}",
            canary("two-prompt"),
            sandbox.workspace.at("two-parked").display(),
            sandbox.workspace.at("two-first-release").display()
        ),
        solo_task = format!(
            "{} fake:complete-now fake:hold={}",
            canary("solo-prompt"),
            sandbox.workspace.at("solo-release").display()
        ),
        dead_task = canary("dead-prompt"),
    ));
}

/// The `oneharness` a sweep's run delivers its interrupts through: the real
/// one, with what an interrupt process prints marked — and the second
/// interrupt failing in words of its own, having delivered nothing.
fn marked_oneharness(sandbox: &Sandbox) -> PathBuf {
    let count = sandbox.workspace.at("interrupts.count");
    sandbox.script(
        "oneharness-marked.sh",
        &format!(
            r#"real={real:?}
if [ "$1" != interrupt ]; then exec "$real" "$@"; fi
n=$(($(cat {count:?} 2>/dev/null || echo 0) + 1))
echo "$n" > {count:?}
printf '%s\n' "{mark}-interrupt$n-stderr" >&2
if [ "$n" -ge 2 ]; then
  printf '%s\n' "{mark}-interrupt$n-stdout"
  exit 1
fi
exec "$real" "$@"
"#,
            real = oneharness_bin(),
            count = count.display().to_string(),
            mark = CANARY,
        ),
    )
}

/// The envelopes the live run has written to its journal so far.
fn journal(sandbox: &Sandbox) -> Vec<Value> {
    let Some(run) = std::fs::read_dir(sandbox.workspace.state())
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .next()
    else {
        return Vec::new();
    };
    std::fs::read_to_string(run.join("events.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

fn is(event: &Value, member: &str, kind: &str) -> bool {
    event["kind"] == kind && event["labels"]["member"] == member
}

/// The canary sweep: a sealed member of each kind and an unsealed one run in
/// one graph, with a distinct canary planted everywhere sealed content lives,
/// across a settle, a failing pre-turn view, a command judge that sends the
/// worker round again, an exhausted chain, a delivered interrupt and a failed
/// one — and no canary reaches anything outside the domain, while every one
/// reads back from its store.
#[test]
fn no_sealed_content_leaves_its_domain_and_all_of_it_reads_back_from_the_store() {
    let sandbox = Sandbox::new();
    sweep_graph(&sandbox);
    let marked = marked_oneharness(&sandbox);
    let dir = sandbox.workspace.dir().display().to_string();
    let mut env = sandbox.env();
    env.push(("ONEAGENTGRAPH_ONEHARNESS_BIN", marked.display().to_string()));
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let child = sandbox
        .workspace
        .spawn_with(&["run", "./graph.yaml", "--dir", &dir], &env);

    // The two-party member's worker turn is in flight, held open on its control
    // socket inside the domain.
    until("the sealed worker's turn to be in flight", || {
        sandbox.workspace.at("two-parked").exists()
    });
    let run_id = sandbox.workspace.record()["run_id"]
        .as_str()
        .expect("the run recorded its id")
        .to_string();

    // Heartbeats keep arriving for the single-sided member after its failed
    // view, while its turn is held open.
    until("a heartbeat after the failed pre-turn view", || {
        let journal = journal(&sandbox);
        let failed = journal.iter().position(|event| {
            is(event, "solo", "pre-turn-context") && event["payload"]["outcome"] == "failed"
        });
        failed.is_some_and(|at| {
            journal[at..]
                .iter()
                .any(|event| is(event, "solo", "member-heartbeat"))
        })
    });
    std::fs::write(sandbox.workspace.at("solo-release"), "go").expect("release");

    // An interrupt redirects the held turn: its words go into the domain, and
    // what comes back is a classification. The turn it opens says what it is
    // doing as it works, the way a real harness's does — which is where a
    // two-party member's reply gets its count from.
    let redirect = format!(
        "{} fake:narrate fake:entered={} fake:hold={}",
        canary("interrupt-text"),
        sandbox.workspace.at("two-redirected").display(),
        sandbox.workspace.at("two-release").display(),
    );
    let delivered = sandbox.run(&["interrupt", &run_id, "two", "--input", &redirect]);
    delivered.expect_code(0);
    std::fs::write(sandbox.workspace.at("two-first-release"), "go").expect("release");
    until("the redirected turn to be in flight", || {
        sandbox.workspace.at("two-redirected").exists()
    });
    // A second one whose delivery fails, in the interrupt process's own words.
    let failed = sandbox.run(&["interrupt", &run_id, "two"]);
    failed.expect_code(1);
    std::fs::write(sandbox.workspace.at("two-release"), "go").expect("release");

    let output = child.wait_with_output().expect("the run finishes");
    let run = Run {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    };
    let stored = sandbox.stored();
    if run.code != 1 {
        eprintln!("--- store ---\n{stored}");
    }
    // One member died on purpose — its chain refused — so the graph exits 1.
    run.expect_code(1);

    // Nothing outside the domain holds a canary: not the merged stream, not
    // this process's own streams, not either interrupt's output, not one file
    // under the run's state directory.
    for (surface, text) in [
        ("the run's stdout", &run.stdout),
        ("the run's stderr", &run.stderr),
        ("the delivered interrupt's stdout", &delivered.stdout),
        ("the delivered interrupt's stderr", &delivered.stderr),
        ("the failed interrupt's stdout", &failed.stdout),
        ("the failed interrupt's stderr", &failed.stderr),
        ("the run's state directory", &sandbox.state_text()),
    ] {
        if let Some(at) = text.find(CANARY) {
            let from = text[..at].rfind('\n').map_or(0, |line| line + 1);
            let to = text[at..].find('\n').map_or(text.len(), |end| at + end);
            panic!("{surface} holds a canary: {}", &text[from..to]);
        }
    }

    // Every canary reads back from the domain store with the domain's key.
    for planted in [
        "two-prompt",
        "two-stderr",
        "two-tool-input",
        "two-tool-output",
        "two-reply",
        "twojudge-stderr",
        "twojudge-judge-reason",
        "scan-stderr",
        "scan-message",
        "scan-reason",
        "scan-done-reason",
        "solo-prompt",
        "solo-stderr",
        "solo-tool-input",
        "solo-tool-output",
        "solo-reply",
        "view-ok-stdout",
        "view-ok-stderr",
        "view-fail-stdout",
        "view-fail-stderr",
        "dead-prompt",
        "dead-stderr",
        "dead-failure",
        "interrupt-text",
        "interrupt1-stderr",
        "interrupt2-stdout",
        "interrupt2-stderr",
    ] {
        assert!(
            stored.contains(&canary(planted)),
            "the domain store does not hold {}",
            canary(planted)
        );
    }
    // The command judge's message reached the worker's next turn, in full.
    assert!(
        stored
            .lines()
            .any(|line| line.contains("\"run-started\"") && line.contains(&canary("scan-message"))),
        "no worker turn opened on the command judge's message"
    );

    // Every sealed event carries its domain and nothing but classification.
    for member in ["two", "solo", "dead"] {
        let events: Vec<Value> = run
            .events()
            .into_iter()
            .filter(|event| event["labels"]["member"] == member)
            .collect();
        assert!(!events.is_empty(), "{member} published nothing");
        for event in &events {
            assert_eq!(event["payload"]["domain"], DOMAIN, "{event}");
        }
        assert_eq!(events[0]["kind"], "member-started", "{member}");
    }
    for member in ["two", "solo"] {
        let activity = of(&run, member, "turn-activity");
        let call = activity
            .iter()
            .find(|event| event["payload"]["kind"] == "tool_call")
            .unwrap_or_else(|| panic!("{member} published no tool call: {activity:?}"));
        assert_eq!(call["payload"]["category"], "shell", "{call}");
        assert!(
            call["payload"]["chars"].as_u64().is_some_and(|n| n > 0),
            "{call}"
        );
        for field in ["name", "detail", "output"] {
            assert_eq!(call["payload"][field], "", "{call}");
        }
        assert!(call["payload"].get("transcript").is_none(), "{call}");
        for opened in of(&run, member, "turn-started") {
            assert_eq!(opened["payload"]["instruction"], "", "{opened}");
            assert!(opened["payload"].get("transcript").is_none(), "{opened}");
        }
        let settled = of(&run, member, "member-settled");
        assert_eq!(settled.len(), 1, "{member}: {settled:?}");
        let payload = &settled[0]["payload"];
        assert_eq!(payload["completed"], true, "{payload}");
        assert!(payload.get("report_path").is_none(), "{payload}");
        assert!(
            payload["sealed_report"]
                .as_str()
                .is_some_and(|kept| kept.starts_with(&format!("{DOMAIN}:"))),
            "{payload}"
        );
        // The stored report is its outward shape, and names the full one.
        let report: Value =
            serde_json::from_str(&sandbox.workspace.member_file(member, "report.json"))
                .expect("a report");
        assert_eq!(
            report["sealed_report"], payload["sealed_report"],
            "{report}"
        );
    }
    assert_eq!(
        of(&run, "two", "member-settled")[0]["payload"]["completion_reason"],
        "completed"
    );
    // A conversation's words are published as their count and no text — a
    // single-sided member publishes no `turn-message` at all, sealed or not.
    let messages = of(&run, "two", "turn-message");
    assert!(
        messages
            .iter()
            .all(|message| message["payload"]["text"] == ""
                && message["payload"].get("transcript").is_none()
                && message["payload"]["chars"].is_u64()),
        "{messages:?}"
    );
    assert!(
        messages
            .iter()
            .any(|message| message["payload"]["chars"].as_u64().is_some_and(|n| n > 0)),
        "no message was counted: {messages:?}"
    );
    // Each judge's decision keeps who decided what, and no reason.
    let decided = of(&run, "two", "judge-decided");
    let decisions: Vec<(&str, &str, &str)> = decided
        .iter()
        .map(|event| {
            (
                event["payload"]["judge"].as_str().unwrap_or_default(),
                event["payload"]["decision"].as_str().unwrap_or_default(),
                event["payload"]["reason"].as_str().unwrap_or("absent"),
            )
        })
        .collect();
    assert_eq!(
        decisions,
        [
            ("reviewer", "done", ""),
            ("scan", "continue", ""),
            ("reviewer", "done", ""),
            ("scan", "done", ""),
        ]
    );
    // A single-sided member's session names its history by id and nothing else.
    let session = &of(&run, "solo", "oneharness-session")[0]["payload"];
    assert!(session["history_id"]
        .as_str()
        .is_some_and(|id| !id.is_empty()));
    for located in ["history_dir", "history_project", "history_session"] {
        assert!(session.get(located).is_none(), "{session}");
    }
    // Each view keeps its label, its command, its outcome and its count.
    let views = of(&run, "solo", "pre-turn-context");
    let outcomes: Vec<(&str, &str)> = views
        .iter()
        .map(|view| {
            (
                view["payload"]["label"].as_str().unwrap_or_default(),
                view["payload"]["outcome"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(outcomes, [("queue", "captured"), ("broken", "failed")]);
    assert!(views[0]["payload"]["bytes"].as_u64().is_some_and(|n| n > 0));
    assert_eq!(
        views[0]["payload"]["command"][0],
        sandbox.workspace.at("view-ok.sh").display().to_string()
    );
    for view in &views {
        assert!(view["payload"].get("detail").is_none(), "{view}");
    }
    // The exhausted chain's death is its classification.
    let died = of(&run, "dead", "member-died");
    assert_eq!(died.len(), 1, "{died:?}");
    let payload = &died[0]["payload"];
    assert_eq!(payload["rule"], "provider-failure");
    assert_eq!(payload["cause"], "fallback_chain_exhausted");
    assert_eq!(payload["detail"], "");
    assert!(
        payload["exit_code"].as_i64().is_some_and(|code| code != 0),
        "{payload}"
    );
    assert!(payload.get("stderr_tail").is_none(), "{payload}");
    assert_eq!(
        payload["candidates"],
        serde_json::json!([
            {"identity": "claude-code:first", "failure_kind": "auth", "detail": ""},
            {"identity": "claude-code:second", "failure_kind": "auth", "detail": ""},
        ])
    );
    // Each interrupt published its outcome, and no reason.
    let outcome = |run: &Run| run.of_kind("turn-interrupted")[0]["payload"].clone();
    let (landed, missed) = (outcome(&delivered), outcome(&failed));
    assert_eq!(landed["outcome"], "delivered", "{landed}");
    assert_eq!(landed["delivered"], true, "{landed}");
    assert_eq!(landed["input_bytes"], redirect.len(), "{landed}");
    assert_eq!(landed["domain"], DOMAIN, "{landed}");
    assert_eq!(missed["outcome"], "failed", "{missed}");
    assert_eq!(missed["reason"], "", "{missed}");
    assert_eq!(missed["domain"], DOMAIN, "{missed}");
    // The delivered one reached the sealed conversation: the turn it opened is
    // the one this journey then released.
    assert!(sandbox.workspace.at("two-redirected").exists());

    // The unsealed member's events still carry its content.
    let opened = &of(&run, "open", "turn-started")[0]["payload"];
    assert!(opened["instruction"]
        .as_str()
        .is_some_and(|said| said.contains("plainmark")));
    assert!(opened.get("domain").is_none(), "{opened}");
    assert_eq!(
        of(&run, "open", "turn-activity")[0]["payload"]["name"],
        "Bash"
    );
    assert!(of(&run, "open", "member-settled")[0]["payload"]["report_path"].is_string());
}
