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
//!
//! **Platforms.** Every journey runs on Linux, macOS, and Windows, except the
//! ones that deliver an interrupt or a note: those reach a live turn through
//! oneharness's control socket, which is a unix domain socket, so they are
//! `cfg(unix)` exactly as `tests/e2e/interrupt.rs` and `tests/e2e/note.rs` are.
//! Every program a journey plants is a compiled fixture rather than a shell
//! script for the same reason — the one shell script left is the `oneharness`
//! wrapper an interrupt journey delivers through.

// llmlint: ignore-file[e2e_not_mocked] the same declaration its sibling journey
// files carry, and for the same reason — see tests/e2e/support.rs: the paid
// harness process is the one sanctioned double, replaced at oneharness's own
// per-harness `bin` seam.

use std::path::{Path, PathBuf};

use oneharness_core::io::confidentiality::{Domain, LiveArea};
use serde_json::Value;

use crate::support::{
    fake_harness, fake_llmlint, fake_provider, fake_view, session_store, until, Run, Running,
    Workspace, BASE,
};
#[cfg(unix)]
use crate::support::{make_executable, oneharness_bin};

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

/// One journey's workspace with a declared, initialized domain beside it — and,
/// for a journey run [`inside`](Sandbox::inside) its domain, the live area its
/// opener holds.
struct Sandbox {
    workspace: Workspace,
    /// Where the domains' roots live: short, and outside the workspace.
    ///
    /// A sealed Claude Code turn binds its sandbox's proxy socket under its live
    /// area, and oneharness refuses the turn before it starts when that socket's
    /// path would pass the platform's unix-socket bound — on macOS a domain root
    /// past 56 bytes. A root inside the workspace tempdir under `/var/folders/…/T/`
    /// is well past it, so the roots sit in the same short `/tmp` directory a
    /// journey's session store does — named by its canonical path, so on macOS,
    /// where `/tmp` is a link to `/private/tmp`, a member's worktree under the
    /// live area is spelled the way the area itself resolves.
    roots: tempfile::TempDir,
    live: Option<LiveArea>,
}

impl Sandbox {
    fn new() -> Self {
        let sandbox = Self {
            workspace: Workspace::new(),
            roots: session_store(),
            live: None,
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

    /// A sandbox whose graph runs **inside** its domain, the way the engine
    /// dispatches a sealed member: this journey is the opener, holding a live
    /// area it hands the graph's process through `LiveArea::child_env()`, with
    /// the members' worktree placed in that area's `work_dir()`. oneharness runs
    /// a sealed turn only from inside its live area, so this is the one place a
    /// sealed member can do its work; an area oneagentgraph opens for itself
    /// holds no worktree, and a member run in one is refused.
    fn inside() -> Self {
        let mut sandbox = Self::new();
        sandbox.live = Some(sandbox.domain().open_live("opener").expect("a live area"));
        sandbox
    }

    /// The members' worktree: inside the opener's area for a journey run
    /// inside its domain, else the workspace's own.
    fn dir(&self) -> String {
        self.live
            .as_ref()
            .map_or_else(|| self.workspace.dir(), LiveArea::work_dir)
            .display()
            .to_string()
    }

    /// The environment the graph's own process runs in: [`env`](Sandbox::env),
    /// with the opener's area handed down when the journey runs inside its
    /// domain. Every other verb — `interrupt`, `cancel`, `trigger` — runs
    /// outside the domain, as a host's operator does.
    fn graph_env(&self) -> Vec<(&'static str, String)> {
        let mut env = self.env();
        if let Some(live) = &self.live {
            env.extend(
                live.child_env()
                    .into_iter()
                    .map(|(name, value)| (&*Box::leak(name.into_boxed_str()), value)),
            );
        }
        env
    }

    fn root_of(&self, domain: &str) -> PathBuf {
        resolved(self.roots.path()).join(format!("{CANARY}-root-{domain}"))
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
    #[cfg(unix)]
    fn script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.workspace.write(name, &format!("#!/bin/sh\n{body}"));
        make_executable(&path);
        path
    }

    /// Run the binary: a graph's `run` with [`graph_env`](Sandbox::graph_env),
    /// any other verb with [`env`](Sandbox::env).
    fn run(&self, args: &[&str]) -> Run {
        let env = if args.first() == Some(&"run") {
            self.graph_env()
        } else {
            self.env()
        };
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

/// `path` resolved through every link above it, as the platform spells it for
/// the processes a journey starts: on Windows that is the drive path rather
/// than the `\\?\` form `canonicalize` answers with, which the paths a run is
/// handed would otherwise be compared against in two spellings.
fn resolved(path: &Path) -> PathBuf {
    let canonical = path.canonicalize().expect("the path resolves");
    #[cfg(windows)]
    if let Some(drive) = canonical
        .to_str()
        .and_then(|text| text.strip_prefix(r"\\?\"))
    {
        return PathBuf::from(drive);
    }
    canonical
}

/// The events of `run` one member published, by kind.
fn of(run: &Run, member: &str, kind: &str) -> Vec<Value> {
    run.events()
        .into_iter()
        .filter(|event| event["kind"] == kind && event["labels"]["member"] == member)
        .collect()
}

/// A graph run **outside** its domain, so that oneagentgraph opens a live area
/// for each sealed member itself: neither kind can do its work there, because
/// the member's worktree is the graph's and oneharness runs a sealed turn only
/// from inside its live area. Each sealed member is refused as a classification
/// — the single-sided one unstartable, the two-party one (run in a process of
/// its own) dead of a provider failure — with the refusal's words kept in the
/// domain's store, nothing of the domain printed or written under the run's
/// state, and every area it opened gone. The unsealed member beside them runs
/// and settles with its events carrying its content, byte for byte as before
/// domains existed. Where a sealed member of each kind does settle is a graph
/// run inside its domain: `a_graph_that_inherits_its_live_area_runs_every_member_sealed_in_it`.
#[test]
fn a_sealed_member_without_an_inherited_area_is_refused_beside_an_unsealed_one_that_settles() {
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
            "    mode: auto\n",
            "  solo:\n    kind: oneharness\n    domain: {domain}\n",
            "    oneharness_config: ./solo.toml\n",
            "  open:\n    kind: oneharness\n    oneharness_config: ./oneharness.toml\n",
        ),
        fake = fake_harness(),
        domain = DOMAIN,
    ));
    let dir = sandbox.dir();
    let run = sandbox.run(&[
        "run",
        "./graph.yaml",
        "--task",
        "plainmark words fake:complete-now",
        "--dir",
        &dir,
    ]);
    run.expect_code(1);

    // Each sealed member is refused, and says so as a classification alone.
    let unstartable = of(&run, "solo", "member-died");
    assert_eq!(unstartable.len(), 1, "{:?}", run.kinds());
    assert_eq!(
        unstartable[0]["payload"],
        serde_json::json!({
            "rule": "unstartable", "cause": "spawn", "detail": "", "domain": DOMAIN,
        })
    );
    let died = of(&run, "two", "member-died");
    assert_eq!(died.len(), 1, "{:?}", run.kinds());
    assert_eq!(
        died[0]["payload"]["rule"], "provider-failure",
        "{}",
        died[0]
    );
    assert_eq!(died[0]["payload"]["detail"], "", "{}", died[0]);
    assert_eq!(died[0]["payload"]["domain"], DOMAIN, "{}", died[0]);
    let record = sandbox.workspace.record();
    assert_eq!(record["members"]["two"], "died (provider-failure)");
    assert!(
        record["members"]["solo"]
            .as_str()
            .is_some_and(|said| said.starts_with("unstartable")),
        "{record}"
    );
    // The conversation's note spool closed on the classification alone, not on
    // onejudge's own words for the failure.
    let run_id = record["run_id"].as_str().expect("the run recorded its id");
    assert_eq!(
        spool_closed_with(&sandbox, run_id, "two"),
        serde_json::json!({"member_settled": {"outcome": "its conversation failed"}})
    );
    // What refused each is oneharness's and onejudge's own words, kept in the
    // domain and printed nowhere.
    let stored = sandbox.stored();
    for refusal in [
        "its working directory is outside its live area",
        "its worktree is outside the live area",
    ] {
        assert!(stored.contains(refusal), "{refusal}: {stored}");
    }
    for surface in [&run.stdout, &run.stderr, &sandbox.state_text()] {
        assert!(!surface.contains("live area"), "{surface}");
        assert!(!surface.contains(CANARY), "{surface}");
    }
    // Every area this run opened is gone with the member it was opened for.
    let left: Vec<PathBuf> = std::fs::read_dir(sandbox.root().join("live"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|area| area.path())
        .collect();
    assert!(left.is_empty(), "a live area outlived its member: {left:?}");

    // The unsealed member beside them settles, its events carrying its content.
    assert_eq!(record["members"]["open"], "settled");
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

/// The command judge's program, as the graph names it: relative, so it is
/// anchored to the graph document's directory.
fn judge_program() -> String {
    format!("./judge{}", std::env::consts::EXE_SUFFIX)
}

/// A command judge speaking onejudge's `docs/protocol.md`, as the judge entry a
/// graph lists it by: the compiled provider fixture, copied beside the graph,
/// marking every word of every answer — on stderr, a `completion:false` with a
/// message on its first `supervisor` request, and `completion:true` after.
fn command_judge(sandbox: &Sandbox) -> String {
    std::fs::copy(fake_provider(), sandbox.workspace.at(&judge_program()))
        .expect("the judge is copied beside the graph");
    let mark = sandbox.workspace.write("scan.mark", &canary("scan"));
    format!(
        "      - command: [{:?}, --marked-by, {:?}, --tally, {:?}]\n        label: scan\n",
        judge_program(),
        mark.display().to_string(),
        sandbox.workspace.at("scan.requests").display().to_string(),
    )
}

/// The canary sweep's graph: a sealed two-party member judged by a harness
/// judge and a command judge, a sealed single-sided member with two pre-turn
/// views, and a sealed single-sided member whose whole chain refuses — every
/// one of them sealed, as every member of a graph run inside its domain is.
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
    let scan = command_judge(sandbox);
    // What each view prints is read from a file: a view's argv is the graph's
    // own and is published on its outward event, so a canary there would be a
    // leak this journey planted itself.
    let planted = |what: &str| {
        sandbox
            .workspace
            .write(&format!("{what}.txt"), &canary(what))
            .display()
            .to_string()
    };
    let view = |stdout: &str, stderr: &str| {
        format!(
            "{:?}, --say-from, {:?}, --complain-from, {:?}",
            fake_view(),
            planted(stdout),
            planted(stderr)
        )
    };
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
            "{scan}",
            "    mode: auto\n",
            "  solo:\n    kind: oneharness\n    domain: {domain}\n",
            "    oneharness_config: ./solo.toml\n",
            "    task: {solo_task:?}\n",
            "    pre_turn:\n",
            "      - {{command: [{view_ok}], label: queue}}\n",
            "      - {{command: [{view_fail}, --fail, \"1\"], label: broken}}\n",
            "  dead:\n    kind: oneharness\n    domain: {domain}\n",
            "    oneharness_config: ./dead.toml\n",
            "    task: {dead_task:?}\n",
        ),
        fake = fake_harness(),
        domain = DOMAIN,
        scan = scan,
        view_ok = view("view-ok-stdout", "view-ok-stderr"),
        view_fail = view("view-fail-stdout", "view-fail-stderr"),
        // Held rather than parked: a judge's prompt embeds the transcript, so
        // every sentinel here reaches each judge too, and a hold whose file
        // exists by then holds nobody. It narrates, as a real harness's turn
        // does, which is where a conversation's published word count comes
        // from where no interrupt opens a narrating turn of its own.
        two_task = format!(
            "{} fake:narrate fake:entered={} fake:hold={}",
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
#[cfg(unix)]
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

/// The two interrupts a sweep delivers to its held conversation, and what each
/// interrupt process printed.
#[cfg(unix)]
struct Interrupts {
    redirect: String,
    delivered: Run,
    failed: Run,
}

#[cfg(unix)]
impl Interrupts {
    /// Redirect the held worker turn, release it, and once the redirected turn
    /// is in flight send a second interrupt whose delivery fails.
    fn deliver(sandbox: &Sandbox, run_id: &str) -> Self {
        // An interrupt redirects the held turn: its words go into the domain,
        // and what comes back is a classification. The turn it opens says what
        // it is doing as it works, the way a real harness's does — which is
        // where a two-party member's reply gets its count from.
        let redirect = format!(
            "{} fake:narrate fake:entered={} fake:hold={}",
            canary("interrupt-text"),
            sandbox.workspace.at("two-redirected").display(),
            sandbox.workspace.at("two-release").display(),
        );
        let delivered = sandbox.run(&["interrupt", run_id, "two", "--input", &redirect]);
        delivered.expect_code(0);
        std::fs::write(sandbox.workspace.at("two-first-release"), "go").expect("release");
        until("the redirected turn to be in flight", || {
            sandbox.workspace.at("two-redirected").exists()
        });
        // A second one whose delivery fails, in the interrupt process's own words.
        let failed = sandbox.run(&["interrupt", run_id, "two"]);
        failed.expect_code(1);
        std::fs::write(sandbox.workspace.at("two-release"), "go").expect("release");
        Self {
            redirect,
            delivered,
            failed,
        }
    }

    /// Each interrupt published its outcome, and no reason; the delivered one
    /// reached the sealed conversation, whose turn it opened is the one the
    /// sweep then released.
    fn assert_classified(&self, sandbox: &Sandbox) {
        let outcome = |run: &Run| run.of_kind("turn-interrupted")[0]["payload"].clone();
        let (landed, missed) = (outcome(&self.delivered), outcome(&self.failed));
        assert_eq!(landed["outcome"], "delivered", "{landed}");
        assert_eq!(landed["delivered"], true, "{landed}");
        assert_eq!(landed["input_bytes"], self.redirect.len(), "{landed}");
        assert_eq!(landed["domain"], DOMAIN, "{landed}");
        assert_eq!(missed["outcome"], "failed", "{missed}");
        assert_eq!(missed["reason"], "", "{missed}");
        assert_eq!(missed["domain"], DOMAIN, "{missed}");
        assert!(sandbox.workspace.at("two-redirected").exists());
    }
}

/// The canary sweep: a sealed member of each kind run in one graph inside its
/// domain, with a distinct canary planted everywhere sealed content lives,
/// across a settle, a failing pre-turn view, a command judge that sends the
/// worker round again, an exhausted chain, and — where a turn can be
/// interrupted — a delivered interrupt and a failed one, and no canary reaches
/// anything outside the domain, while every one reads back from its store.
#[test]
fn no_sealed_content_leaves_its_domain_and_all_of_it_reads_back_from_the_store() {
    let sandbox = Sandbox::inside();
    sweep_graph(&sandbox);
    let dir = sandbox.dir();
    let mut env = sandbox.graph_env();
    #[cfg(unix)]
    env.push((
        "ONEAGENTGRAPH_ONEHARNESS_BIN",
        marked_oneharness(&sandbox).display().to_string(),
    ));
    // A heartbeat is published a quarter of the way to its own deadline, so a
    // shorter deadline is what lets this journey see one soon after the failed
    // view rather than fifteen seconds later.
    env.push(("ONEAGENTGRAPH_HEARTBEAT_TIMEOUT", "12".to_string()));
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let child = sandbox
        .workspace
        .start_with(&["run", "./graph.yaml", "--dir", &dir], &env);

    // Sealed members of one domain run one at a time, in wave order: the
    // refused chain first, then the single-sided member, then the conversation.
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

    // The two-party member's worker turn is in flight, held open on its control
    // socket inside the domain.
    until("the sealed worker's turn to be in flight", || {
        sandbox.workspace.at("two-parked").exists()
    });
    #[cfg(unix)]
    let interrupts = {
        let run_id = sandbox.workspace.record()["run_id"]
            .as_str()
            .expect("the run recorded its id")
            .to_string();
        Interrupts::deliver(&sandbox, &run_id)
    };
    #[cfg(not(unix))]
    std::fs::write(sandbox.workspace.at("two-first-release"), "go").expect("release");

    let run = child.finish();
    let stored = sandbox.stored();
    if run.code != 1 {
        eprintln!("--- store ---\n{stored}");
    }
    // One member died on purpose — its chain refused — so the graph exits 1.
    run.expect_code(1);

    // Nothing outside the domain holds a canary: not the merged stream, not
    // this process's own streams, not either interrupt's output, not one file
    // under the run's state directory.
    let state = sandbox.state_text();
    #[cfg(not(unix))]
    let interrupted: [(&str, &String); 0] = [];
    #[cfg(unix)]
    let interrupted = [
        (
            "the delivered interrupt's stdout",
            &interrupts.delivered.stdout,
        ),
        (
            "the delivered interrupt's stderr",
            &interrupts.delivered.stderr,
        ),
        ("the failed interrupt's stdout", &interrupts.failed.stdout),
        ("the failed interrupt's stderr", &interrupts.failed.stderr),
    ];
    let surfaces = [
        ("the run's stdout", &run.stdout),
        ("the run's stderr", &run.stderr),
        ("the run's state directory", &state),
    ];
    for (surface, text) in surfaces.into_iter().chain(interrupted) {
        if let Some(at) = text.find(CANARY) {
            let from = text[..at].rfind('\n').map_or(0, |line| line + 1);
            let to = text[at..].find('\n').map_or(text.len(), |end| at + end);
            panic!("{surface} holds a canary: {}", &text[from..to]);
        }
    }

    // Every canary reads back from the domain store with the domain's key.
    #[cfg(not(unix))]
    let interrupt_words: [&str; 0] = [];
    #[cfg(unix)]
    let interrupt_words = [
        "interrupt-text",
        "interrupt1-stderr",
        "interrupt2-stdout",
        "interrupt2-stderr",
    ];
    let planted = [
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
    ];
    for planted in planted.into_iter().chain(interrupt_words) {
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
    assert_eq!(views[0]["payload"]["command"][0], fake_view());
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
    #[cfg(unix)]
    interrupts.assert_classified(&sandbox);
}

/// A graph of one two-party member, `two`, with this `domain` line (or none)
/// and these judge entries, over `agent` as its worker's profile.
fn two_party(version: u32, domain: Option<&str>, agent: &str, judges: &str) -> String {
    format!(
        concat!(
            "version: {version}\nname: sealed-scope\n",
            "env:\n  ONEHARNESS_BIN_CLAUDE_CODE: {fake}\n",
            "members:\n  two:\n    kind: onejudge\n{domain}",
            "    base_config: ./base.yaml\n",
            "    agent:\n      oneharness_config: ./{agent}\n",
            "    judge:\n{judges}",
            "    mode: auto\n",
        ),
        version = version,
        fake = fake_harness(),
        domain = domain.map_or_else(String::new, |domain| format!("    domain: {domain}\n")),
        agent = agent,
        judges = judges,
    )
}

/// `validate` refuses every member it cannot hold to one domain, naming the
/// member and the side, and accepts a sealed member judged by a harness judge
/// and a command judge.
#[test]
fn validate_refuses_a_member_it_cannot_hold_to_one_domain() {
    let sandbox = Sandbox::new();
    // A profile that names no domain, one that names the journey's, and one
    // that names another.
    sandbox.profile("open.toml", None, "v", &[("cleared", &[])]);
    sandbox.profile("sealed.toml", Some(DOMAIN), "v", &[("cleared", &[])]);
    sandbox.profile("other.toml", Some(OTHER), "v", &[("cleared", &[])]);
    let scan = command_judge(&sandbox);
    let harness = |profile: &str| {
        format!("      - oneharness_config: ./{profile}\n        label: reviewer\n")
    };
    let llmlint = "      - kind: llmlint\n        label: lint\n";
    let refused: [(&str, String, &[&str]); 5] = [
        (
            "an agent and a judge in different domains",
            two_party(14, None, "sealed.toml", &harness("open.toml")),
            &[
                "\"two\"",
                "sealed sides differ",
                &format!("worker={DOMAIN}"),
                "judge[reviewer]=none",
            ],
        ),
        (
            "a `domain` field a side's own config disagrees with",
            two_party(14, Some(DOMAIN), "other.toml", &harness("open.toml")),
            &["\"two\"", DOMAIN, OTHER, "side worker"],
        ),
        (
            "a `domain` field beside an llmlint judge",
            two_party(
                14,
                Some(DOMAIN),
                "open.toml",
                &format!("{}{llmlint}", harness("open.toml")),
            ),
            &["\"two\"", DOMAIN, "llmlint side lint"],
        ),
        (
            "a profile naming a domain beside an llmlint judge",
            two_party(
                14,
                None,
                "sealed.toml",
                &format!("{}{llmlint}", harness("sealed.toml")),
            ),
            &["\"two\"", DOMAIN, "llmlint side lint"],
        ),
        (
            "an older document naming `domain`",
            two_party(13, Some(DOMAIN), "open.toml", &harness("open.toml")),
            &["\"two\"", "`domain`", "graph schema version 14"],
        ),
    ];
    for (what, graph, named) in refused {
        sandbox.workspace.graph(&graph);
        let run = sandbox.run(&["validate", "./graph.yaml"]);
        assert_eq!(
            run.code, 2,
            "{what} was not refused: {}{}",
            run.stdout, run.stderr
        );
        for needle in named {
            assert!(
                run.stderr.contains(needle),
                "{what}: the refusal does not name {needle}: {}",
                run.stderr
            );
        }
    }
    sandbox.workspace.graph(&two_party(
        14,
        Some(DOMAIN),
        "open.toml",
        &format!("{}{scan}", harness("open.toml")),
    ));
    sandbox.run(&["validate", "./graph.yaml"]).expect_code(0);
}

/// `member_domain` answers each member's domain, or none, after overrides —
/// a member sealed by its field, one by its profile alone, one by a `--set`
/// over a graph that names no domain, and an unsealed one.
#[test]
fn member_domain_answers_each_members_domain_after_overrides() {
    let sandbox = Sandbox::new();
    sandbox.profile("open.toml", None, "v", &[("cleared", &[])]);
    sandbox.profile("sealed.toml", Some(DOMAIN), "v", &[("cleared", &[])]);
    let at = |file: &str| sandbox.workspace.at(file).display().to_string();
    let single = |name: &str, domain: &str, profile: &str| {
        format!(
            "  {name}:\n    kind: oneharness\n{domain}    oneharness_config: {:?}\n",
            at(profile)
        )
    };
    let document = format!(
        "version: 14\nname: sealed-scope\nmembers:\n{}{}{}{}",
        single("by-field", &format!("    domain: {DOMAIN}\n"), "open.toml"),
        single("by-profile", "", "sealed.toml"),
        single("by-set", "", "open.toml"),
        single("unsealed", "", "open.toml"),
    );
    let graph = oneagentgraph::run::read_graph(&document, "graph.yaml", |parsed| {
        oneagentgraph::run::apply_overrides(
            parsed,
            &[
                oneagentgraph::run::parse_set(&format!("members.by-set.domain={DOMAIN}"))
                    .expect("a --set"),
            ],
        )
    })
    .expect("the graph reads");
    for (member, sealed) in [
        ("by-field", Some(DOMAIN)),
        ("by-profile", Some(DOMAIN)),
        ("by-set", Some(DOMAIN)),
        ("unsealed", None),
    ] {
        assert_eq!(
            oneagentgraph::config::member_domain(&graph, member)
                .expect("the member resolves")
                .as_deref(),
            sealed,
            "{member}"
        );
    }
    assert!(oneagentgraph::config::member_domain(&graph, "nobody").is_err());

    // A config that cannot be read, and one naming something that is no
    // domain's name. The first answers unsealed for a member nothing seals —
    // which is then refused where it always was, by the launch that reads the
    // same file — and is a refusal for a member that is sealed; the second is a
    // refusal either way.
    sandbox.workspace.write(
        "misnamed.toml",
        "domain = \"Not A Domain\"\nrun_mode = \"fallback\"\nharnesses = [\"claude-code\"]\n",
    );
    let document = format!(
        "version: 14\nname: sealed-scope\nmembers:\n{}{}{}",
        single("unread", "", "nowhere.toml"),
        single(
            "unread-sealed",
            &format!("    domain: {DOMAIN}\n"),
            "nowhere.toml"
        ),
        single("misnamed", "", "misnamed.toml"),
    );
    let graph = oneagentgraph::run::read_graph(&document, "graph.yaml", |_| Ok(()))
        .expect("the graph reads");
    assert_eq!(
        oneagentgraph::config::member_domain(&graph, "unread").expect("an unsealed answer"),
        None
    );
    let unread = oneagentgraph::config::member_domain(&graph, "unread-sealed")
        .expect_err("a sealed member's side must be readable")
        .to_string();
    assert!(unread.contains("could not be read"), "{unread}");
    let misnamed = oneagentgraph::config::member_domain(&graph, "misnamed")
        .expect_err("a name that is no domain's")
        .to_string();
    assert!(misnamed.contains("is not a domain name"), "{misnamed}");
    // And the unsealed member with the unreadable config is refused by the
    // verb that would run it, naming the file.
    sandbox.workspace.graph(&format!(
        "version: 14\nname: sealed-scope\nmembers:\n{}",
        single("unread", "", "nowhere.toml")
    ));
    let refused = sandbox.run(&["validate", "./graph.yaml"]);
    refused.expect_code(2);
    assert!(
        refused.stderr.contains("nowhere.toml"),
        "{}",
        refused.stderr
    );
}

/// A member whose profile alone seals it, judged by an llmlint side, is refused
/// by `run` before any process starts: no harness, no llmlint, no event.
#[test]
fn run_refuses_a_side_it_cannot_seal_before_any_process_starts() {
    let sandbox = Sandbox::new();
    let (attempts, marker) = (
        sandbox.workspace.at("harness.attempts"),
        sandbox.workspace.at("llmlint.started"),
    );
    let attempt_log = attempts.display().to_string();
    sandbox.profile(
        "sealed.toml",
        Some(DOMAIN),
        "refused",
        &[("cleared", &[("FAKE_HARNESS_ATTEMPT_LOG", &attempt_log)])],
    );
    // The compiled `llmlint`, which logs its argv to `marker` the moment
    // anything starts it.
    sandbox.workspace.graph(&two_party(
        14,
        None,
        "sealed.toml",
        &format!(
            "      - oneharness_config: ./sealed.toml\n        label: reviewer\n      - kind: llmlint\n        bin: {:?}\n        label: lint\n",
            fake_llmlint()
        ),
    ));
    let dir = sandbox.workspace.dir().display().to_string();
    let mut env = sandbox.env();
    env.push(("FAKE_LLMLINT_ARGV_LOG", marker.display().to_string()));
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let run = sandbox.workspace.run_with(
        &["run", "./graph.yaml", "--task", "do it", "--dir", &dir],
        &env,
    );
    run.expect_code(2);
    for needle in ["\"two\"", DOMAIN, "llmlint side lint"] {
        assert!(run.stderr.contains(needle), "{needle}: {}", run.stderr);
    }
    assert!(!attempts.exists(), "a harness was started");
    assert!(!marker.exists(), "the llmlint side was started");
    assert_eq!(run.stdout, "", "an event was written for a refused run");
    assert!(
        std::fs::read_dir(sandbox.workspace.state())
            .expect("the state directory")
            .next()
            .is_none(),
        "a refused run left a record"
    );
    assert!(
        std::fs::read_dir(sandbox.root().join("live"))
            .map(|mut live| live.next().is_none())
            .unwrap_or(true),
        "a refused run opened a live area"
    );
}

/// Every file under the domain's live areas named `name` for `member`.
fn sealed_scratch(sandbox: &Sandbox, member: &str, name: &str) -> Option<PathBuf> {
    std::fs::read_dir(sandbox.root().join("live"))
        .ok()?
        .flatten()
        .map(|area| area.path().join("agentgraph").join(member).join(name))
        .find(|path| path.exists())
}

/// A member sealed by `--set` in a graph run inside its domain has every side's
/// resolved config written inside the live area it inherited, carrying the
/// domain; its command judge's program is anchored to the graph document's
/// directory; nothing of it is under the run's state directory; and once it
/// settles its scratch is gone while the area stays its opener's. (An area
/// oneagentgraph opens for a member itself is removed with the member's
/// refusal — `a_sealed_member_without_an_inherited_area_is_refused_beside_an_unsealed_one_that_settles`.)
#[test]
fn a_member_sealed_by_set_runs_in_its_inherited_area_and_leaves_no_scratch_when_it_settles() {
    let sandbox = Sandbox::inside();
    sandbox.profile("open.toml", None, "set", &[("cleared", &[])]);
    let scan = command_judge(&sandbox);
    let (entered, release) = (
        sandbox.workspace.at("entered"),
        sandbox.workspace.at("release"),
    );
    let task = format!(
        "fake:complete-now fake:entered={} fake:hold={}",
        entered.display(),
        release.display()
    );
    sandbox.workspace.graph(&format!(
        concat!(
            "version: 14\nname: sealed-scope\n",
            "members:\n",
            "  two:\n    kind: onejudge\n    base_config: ./base.yaml\n",
            "    agent:\n      oneharness_config: ./open.toml\n",
            "    judge:\n",
            "      - oneharness_config: ./open.toml\n        label: reviewer\n",
            "{scan}",
            "    mode: auto\n",
            "  solo:\n    kind: oneharness\n    oneharness_config: ./open.toml\n",
        ),
        scan = scan,
    ));
    let dir = sandbox.dir();
    let seal_two = format!("members.two.domain={DOMAIN}");
    let seal_solo = format!("members.solo.domain={DOMAIN}");
    let env = sandbox.graph_env();
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let child = sandbox.workspace.start_with(
        &[
            "run",
            "./graph.yaml",
            "--task",
            &task,
            "--dir",
            &dir,
            "--set",
            &seal_two,
            "--set",
            &seal_solo,
        ],
        &env,
    );
    until("a sealed turn to be in flight", || entered.exists());

    let named = format!("domain = {DOMAIN:?}");
    for (member, config) in [
        ("two", "oneharness.toml"),
        ("two", "judge-reviewer.toml"),
        ("solo", "oneharness.toml"),
    ] {
        let path = sealed_scratch(&sandbox, member, config)
            .unwrap_or_else(|| panic!("{member}'s {config} is not in a live area"));
        let text = std::fs::read_to_string(&path).expect("a resolved config");
        assert!(text.contains(&named), "{}: {text}", path.display());
    }
    let composed: Value = serde_yaml_ng_or_json(
        &std::fs::read_to_string(
            sealed_scratch(&sandbox, "two", "onejudge.yaml").expect("the effective config"),
        )
        .expect("readable"),
    );
    let judges = &composed["provider"]["judges"];
    assert_eq!(judges[0]["kind"], "oneharness", "{composed}");
    assert!(judges[0].get("bin").is_none(), "{composed}");
    assert_eq!(judges[1]["kind"], "command", "{composed}");
    // Compared resolved, because the graph document's directory is resolved
    // through any symlink above it (macOS's `/var` is `/private/var`).
    let composed_judge = judges[1]["command"][0].as_str().expect("an argv string");
    assert_eq!(
        std::fs::canonicalize(composed_judge).expect("the composed judge exists"),
        std::fs::canonicalize(sandbox.workspace.at(&judge_program())).expect("the judge exists"),
        "{composed}"
    );
    // Nothing a member's scratch holds is under the run's state directory.
    let state = sandbox.state_text();
    for config in ["oneharness.toml", "judge-reviewer.toml", "onejudge.yaml"] {
        assert!(
            !state.contains(config),
            "{config} is under the state directory"
        );
    }

    std::fs::write(&release, "go").expect("release");
    let output = child.finish();
    output.expect_code(0);
    let live = sandbox.live.as_ref().expect("the opener's area");
    assert!(
        live.path().is_dir(),
        "the run closed an area it did not open"
    );
    for member in ["two", "solo"] {
        assert!(
            !live.path().join("agentgraph").join(member).exists(),
            "{member}'s scratch outlived it"
        );
    }
}

/// One YAML document read as JSON, through the reader this crate reads its own
/// graphs with.
fn serde_yaml_ng_or_json(text: &str) -> Value {
    oneagentgraph::yaml::from_str(text).expect("the effective config is YAML")
}

/// A graph run inside its domain names its directory on `graph-started` only
/// when that directory is shown to be outside every sealed member's live area:
/// one inside the area is the domain's path, and so is one that cannot be
/// resolved at all, which is not shown to be outside it. Neither is printed,
/// while a directory outside the area — where no sealed member can work — is
/// named as it always was.
#[test]
fn a_graph_inside_its_domain_prints_no_directory_it_cannot_show_is_outside_its_area() {
    let sandbox = Sandbox::inside();
    sealed_single(&sandbox);
    let started_dir = |dir: &str| {
        let run = sandbox.run(&["run", "./graph.yaml", "--task", "do it", "--dir", dir]);
        for surface in [&run.stdout, &run.stderr] {
            assert!(!surface.contains(CANARY), "{surface}");
        }
        run.of_kind("graph-started")[0]["payload"]["dir"].clone()
    };
    assert_eq!(started_dir(&sandbox.dir()), "");
    let unresolved = format!("{}/not-created", sandbox.dir());
    assert_eq!(started_dir(&unresolved), "");
    let outside = sandbox.workspace.dir().display().to_string();
    assert_eq!(started_dir(&outside), outside.as_str());
}

/// A graph of one sealed single-sided member, `solo`.
fn sealed_single(sandbox: &Sandbox) {
    sandbox.profile("solo.toml", None, "stall", &[("cleared", &[])]);
    sandbox.workspace.graph(&format!(
        concat!(
            "version: 14\nname: sealed-scope\n",
            "members:\n  solo:\n    kind: oneharness\n    domain: {domain}\n",
            "    oneharness_config: ./solo.toml\n",
        ),
        domain = DOMAIN,
    ));
}

/// The stall bound these journeys shorten the watchdog to, and how long a
/// working member stays silent past it.
const STALL: std::time::Duration = std::time::Duration::from_secs(2);
const SILENT_FOR: std::time::Duration = std::time::Duration::from_secs(7);

/// How long a reaped descendant is watched for a tick it should no longer be
/// writing: thirty of the double's 50ms ticks, so a survivor has every chance
/// to say so — what is asserted is an absence.
const SETTLE: std::time::Duration = std::time::Duration::from_millis(1_500);

/// How long may be spent reaching a condemnation with the witness below live.
const REACH_BUDGET: std::time::Duration = std::time::Duration::from_secs(120);

/// A sealed member that stops producing activity is condemned by the stall
/// rule, from timing and process probes alone — and what it publishes of its
/// own death is the rule and the cause — and nothing it started outlives it.
///
/// The witness is a **detached** descendant the silent harness leaves behind,
/// ticking into a file while it lives: no cascade down the chain reaches a
/// process whose parent has already exited, so only the reap of the member's
/// sealed scratch — its environment stamp on unix, its job object on Windows —
/// can stop it. A file that stops growing once the run returns is that tree
/// gone. An attempt whose witness had not started by the time the rule fired
/// never reached that state, so it is run again rather than passed.
#[test]
fn a_sealed_member_that_goes_silent_is_condemned_by_the_stall_rule() {
    let give_up_at = std::time::Instant::now() + REACH_BUDGET;
    for attempt in 1.. {
        let sandbox = Sandbox::inside();
        sealed_single(&sandbox);
        let ticks = sandbox.workspace.at("descendant.ticks");
        let dir = sandbox.dir();
        let mut env = sandbox.graph_env();
        env.push(("ONEAGENTGRAPH_STALL_TIMEOUT", STALL.as_secs().to_string()));
        env.push(("ONEAGENTGRAPH_HEARTBEAT_TIMEOUT", "60".to_string()));
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        // Captured to files rather than read from pipes: on Windows the ticker
        // inherits every inheritable handle its harness holds, this run's
        // output among them, so a pipe would end only when the ticker did — and
        // a run read that way would wait out a surviving ticker's own bound and
        // then find a file that had stopped growing, passing for the wrong
        // reason.
        let run = sandbox
            .workspace
            .start_with(
                &[
                    "run",
                    "./graph.yaml",
                    "--task",
                    &format!("fake:hang fake:spawn-ticker={}", ticks.display()),
                    "--dir",
                    &dir,
                ],
                &env,
            )
            .finish();
        run.expect_code(1);
        let died = of(&run, "solo", "member-died");
        assert_eq!(died.len(), 1, "{:?}", run.kinds());
        assert_eq!(
            died[0]["payload"],
            serde_json::json!({
                "rule": "activity", "cause": "cancelled", "detail": "", "domain": DOMAIN,
            })
        );
        assert_eq!(
            sandbox.workspace.record()["members"]["solo"],
            "died (activity)"
        );

        let ticked = tick_bytes_written(&ticks);
        if ticked == 0 {
            assert!(
                std::time::Instant::now() < give_up_at,
                "no descendant was live when the stall rule fired, across {attempt} runs"
            );
            continue;
        }
        std::thread::sleep(SETTLE);
        assert_eq!(
            tick_bytes_written(&ticks),
            ticked,
            "attempt {attempt}: the stall rule condemned the sealed member, but its descendant \
             is still running"
        );
        return;
    }
}

/// How many bytes of ticks a descendant has written, or zero when it never
/// wrote: every caller asks only whether the file grew.
fn tick_bytes_written(path: &Path) -> u64 {
    std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

/// A sealed member that stays active — its harness working, publishing nothing
/// — is not condemned however long the silence runs.
#[test]
fn a_sealed_member_whose_harness_is_working_is_not_condemned() {
    let sandbox = Sandbox::inside();
    sealed_single(&sandbox);
    let release = sandbox.workspace.at("release");
    let dir = sandbox.dir();
    let mut env = sandbox.graph_env();
    env.push(("ONEAGENTGRAPH_STALL_TIMEOUT", STALL.as_secs().to_string()));
    env.push(("ONEAGENTGRAPH_HEARTBEAT_TIMEOUT", "60".to_string()));
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let releaser = {
        let release = release.clone();
        std::thread::spawn(move || {
            std::thread::sleep(SILENT_FOR);
            std::fs::write(&release, "go").expect("release");
        })
    };
    let run = sandbox.workspace.run_with(
        &[
            "run",
            "./graph.yaml",
            "--task",
            &format!("fake:complete-now fake:work={}", release.display()),
            "--dir",
            &dir,
        ],
        &env,
    );
    releaser.join().expect("releaser");
    run.expect_code(0);
    assert!(
        of(&run, "solo", "member-died").is_empty(),
        "{:?}",
        run.kinds()
    );
    assert_eq!(of(&run, "solo", "member-settled").len(), 1);
}

/// A graph run **inside** its domain's live area — the area its opener handed
/// it through `LiveArea::child_env()` — runs every member in this process,
/// sealed there, with each member's scratch under `agentgraph/<member>` in that
/// area; the area is its opener's, and only the scratches go when the members
/// settle.
///
/// **Two sealed members of one wave, sharing that one area, never overlap and
/// both succeed — every time.** oneagentgraph runs the sealed members of one
/// domain one at a time by design (`docs/contract.md`), because two sealed runs
/// reaching a directory oneharness has not created yet at the same instant
/// leave one of them refused. So this journey is run [`REPETITIONS`] times
/// over, each on a fresh domain — where every such directory is still to be
/// created — and each time the second member starts only after the first has
/// settled.
#[test]
fn a_graph_that_inherits_its_live_area_runs_every_member_sealed_in_it() {
    for repetition in 0..REPETITIONS {
        two_sealed_members_share_one_inherited_area(repetition);
    }
}

/// How many times the shared-area journey is repeated: enough that a start-up
/// race losing once in tens of runs would show.
const REPETITIONS: usize = 20;

fn two_sealed_members_share_one_inherited_area(repetition: usize) {
    let sandbox = Sandbox::new();
    sandbox.profile("open.toml", None, "inherited", &[("cleared", &[])]);
    let (entered, release) = (
        sandbox.workspace.at("entered"),
        sandbox.workspace.at("release"),
    );
    sandbox.workspace.graph(concat!(
        "version: 14\nname: sealed-scope\n",
        "members:\n",
        "  two:\n    kind: onejudge\n    base_config: ./base.yaml\n",
        "    agent:\n      oneharness_config: ./open.toml\n",
        "    judge:\n      oneharness_config: ./open.toml\n",
        "    mode: auto\n",
        "  solo:\n    kind: oneharness\n    oneharness_config: ./open.toml\n",
    ));
    // The opener: this journey, opening the area the way a host does and
    // handing it to the graph's process.
    let live = sandbox.domain().open_live("opener").expect("a live area");
    let dir = live.work_dir().display().to_string();
    let task = format!(
        "fake:complete-now fake:entered={} fake:hold={}",
        entered.display(),
        release.display()
    );
    let mut env = sandbox.env();
    env.extend(
        live.child_env()
            .into_iter()
            .map(|(name, value)| (&*Box::leak(name.into_boxed_str()), value)),
    );
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let child = sandbox.workspace.start_with(
        &["run", "./graph.yaml", "--task", &task, "--dir", &dir],
        &env,
    );
    until("a sealed turn to be in flight", || entered.exists());
    for member in ["two", "solo"] {
        assert!(
            live.path()
                .join("agentgraph")
                .join(member)
                .join("oneharness.toml")
                .exists(),
            "{member}'s scratch is not in the inherited area"
        );
    }
    std::fs::write(&release, "go").expect("release");
    let run = child.finish();
    if run.code != 0 {
        eprintln!("--- store ---\n{}", sandbox.stored());
    }
    run.expect_code(0);
    // The two were started in one wave and did not overlap: the conversation
    // started only once the single-sided member had settled.
    let kinds: Vec<(String, String)> = run
        .events()
        .iter()
        .map(|event| {
            (
                event["labels"]["member"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                event["kind"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    let at = |member: &str, kind: &str| {
        kinds
            .iter()
            .position(|(of, what)| of == member && what == kind)
            .unwrap_or_else(|| panic!("repetition {repetition}: no {kind} of {member}: {kinds:?}"))
    };
    assert!(
        at("solo", "member-settled") < at("two", "member-started"),
        "repetition {repetition}: the two sealed members overlapped: {kinds:?}"
    );
    // No member named a domain, and every one ran sealed in the inherited one.
    for member in ["two", "solo"] {
        assert_eq!(of(&run, member, "member-settled").len(), 1, "{member}");
        for event in run
            .events()
            .iter()
            .filter(|event| event["labels"]["member"] == member)
        {
            assert_eq!(event["payload"]["domain"], DOMAIN, "{event}");
        }
    }
    for surface in [&run.stdout, &run.stderr, &sandbox.state_text()] {
        assert!(!surface.contains(CANARY), "{surface}");
    }
    assert!(sandbox.stored().contains(&canary("inherited-reply")));
    // The area is still its opener's; each member's scratch went with it.
    assert!(
        live.path().is_dir(),
        "the run closed an area it did not open"
    );
    for member in ["two", "solo"] {
        assert!(
            !live.path().join("agentgraph").join(member).exists(),
            "{member}'s scratch outlived it"
        );
    }
    live.close().expect("the opener closes its area");
}

/// A file a sealed member's agent changes leaves the domain as the event's kind
/// and size, and its diff reads back from the domain's store.
#[test]
fn a_sealed_members_changed_file_leaves_as_its_kind_and_size() {
    let sandbox = Sandbox::inside();
    sandbox.profile("open.toml", None, "changed", &[("cleared", &[])]);
    sandbox.workspace.graph(concat!(
        "version: 14\nname: sealed-scope\n",
        "members:\n",
        "  two:\n    kind: onejudge\n    base_config: ./base.yaml\n",
        "    agent:\n      oneharness_config: ./open.toml\n",
        "    judge:\n      oneharness_config: ./open.toml\n",
        "    mode: auto\n",
        "  solo:\n    kind: oneharness\n    oneharness_config: ./open.toml\n",
    ));
    let dir = sandbox.dir();
    let task = format!(
        "fake:complete-now fake:change-file={}",
        Path::new(&dir).join("changed.txt").display()
    );
    let run = sandbox.run(&["run", "./graph.yaml", "--task", &task, "--dir", &dir]);
    run.expect_code(0);

    for member in ["solo", "two"] {
        let changes: Vec<Value> = of(&run, member, "turn-activity")
            .into_iter()
            .filter(|event| event["payload"]["kind"] == "files_changed")
            .collect();
        assert_eq!(changes.len(), 1, "{member}: {}", run.stdout);
        let payload = &changes[0]["payload"];
        let chars = payload["chars"].as_u64().expect("a size");
        assert!(chars > 0, "{payload}");
        assert_eq!(
            *payload,
            serde_json::json!({
                "domain": DOMAIN, "kind": "files_changed", "index": payload["index"],
                "chars": chars, "name": "", "detail": "", "output": "",
            }),
            "{member}"
        );
    }
    for surface in [&run.stdout, &run.stderr, &sandbox.state_text()] {
        assert!(!surface.contains(CANARY), "{surface}");
        assert!(!surface.contains("changed.txt"), "{surface}");
    }
    assert!(sandbox.stored().contains(&canary("changed-file-change")));
}

/// What a hosted sealed member cannot do is refused before anything starts,
/// naming the member and saying where the graph can do it.
#[test]
fn a_hosted_sealed_member_refuses_the_clocks_only_an_inherited_area_can_keep() {
    let sandbox = Sandbox::new();
    sandbox.profile("open.toml", None, "hosted", &[("cleared", &[])]);
    sandbox.workspace.graph(&format!(
        concat!(
            "version: 14\nname: sealed-scope\n",
            "members:\n  two:\n    kind: onejudge\n    domain: {domain}\n",
            "    base_config: ./base.yaml\n",
            "    agent:\n      oneharness_config: ./open.toml\n",
            "    judge:\n      oneharness_config: ./open.toml\n",
            "    mode: auto\n",
            "    scheduled_notes:\n",
            "      - {{id: report, every: 60, addressee: supervisor, text: Report now.}}\n",
        ),
        domain = DOMAIN,
    ));
    let dir = sandbox.workspace.dir().display().to_string();
    let run = sandbox.run(&["run", "./graph.yaml", "--task", "do it", "--dir", &dir]);
    run.expect_code(2);
    for needle in [
        "\"two\"",
        "scheduled_notes",
        "inside that domain's live area",
    ] {
        assert!(run.stderr.contains(needle), "{needle}: {}", run.stderr);
    }
    assert_eq!(run.stdout, "");
}

/// Sealed members of one domain run one at a time, so a background paced sealed
/// conversation beside a foreground sealed member of that domain — which would
/// then never start — is refused at validation, naming both.
#[test]
fn a_background_paced_sealed_conversation_beside_a_sealed_sibling_is_refused() {
    let sandbox = Sandbox::new();
    sandbox.profile("open.toml", None, "paced", &[("cleared", &[])]);
    sandbox.workspace.graph(&format!(
        concat!(
            "version: 14\nname: sealed-scope\n",
            "members:\n",
            "  monitor:\n    kind: onejudge\n    domain: {domain}\n",
            "    base_config: ./base.yaml\n",
            "    agent:\n      oneharness_config: ./open.toml\n",
            "    judge:\n      oneharness_config: ./open.toml\n",
            "    mode: auto\n",
            "    schedule: {{every: 60, start_after: 0}}\n",
            "  worker:\n    kind: oneharness\n    domain: {domain}\n",
            "    oneharness_config: ./open.toml\n",
        ),
        domain = DOMAIN,
    ));
    let run = sandbox.run(&["validate", "./graph.yaml"]);
    run.expect_code(2);
    for needle in ["\"monitor\"", "\"worker\"", "one at a time"] {
        assert!(run.stderr.contains(needle), "{needle}: {}", run.stderr);
    }
    // The same pair in different domains, or with the conversation foreground,
    // is a graph that runs.
    let graph = sandbox.workspace.read("graph.yaml");
    sandbox
        .workspace
        .graph(&graph.replace("    schedule: {every: 60, start_after: 0}\n", ""));
    sandbox.run(&["validate", "./graph.yaml"]).expect_code(0);
}

/// A sealed member is refused where its domain cannot be established: a
/// `domain` other than the one the process already runs inside, and a sealed
/// member with a side whose configuration cannot be read.
#[test]
fn validate_refuses_a_sealed_member_whose_domain_cannot_be_established() {
    let sandbox = Sandbox::new();
    sandbox.profile("open.toml", None, "v", &[("cleared", &[])]);
    let reviewer = "      - oneharness_config: ./open.toml\n        label: reviewer\n";
    sandbox
        .workspace
        .graph(&two_party(14, Some(DOMAIN), "open.toml", reviewer));
    // Inside another domain: one process holds one domain.
    let mut env = sandbox.env();
    env.push(("ONEHARNESS_DOMAIN", OTHER.to_string()));
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let elsewhere = sandbox
        .workspace
        .run_with(&["validate", "./graph.yaml"], &env);
    elsewhere.expect_code(2);
    for needle in ["\"two\"", DOMAIN, OTHER, "one process holds one domain"] {
        assert!(
            elsewhere.stderr.contains(needle),
            "{needle}: {}",
            elsewhere.stderr
        );
    }
    // A sealed member's side that cannot be read has no domain to show.
    sandbox.workspace.graph(&two_party(
        14,
        Some(DOMAIN),
        "open.toml",
        "      - oneharness_config: ./nowhere.toml\n        label: reviewer\n",
    ));
    let unread = sandbox.run(&["validate", "./graph.yaml"]);
    unread.expect_code(2);
    for needle in ["\"two\"", "side judge[reviewer]", "could not be read"] {
        assert!(
            unread.stderr.contains(needle),
            "{needle}: {}",
            unread.stderr
        );
    }
}

/// `text` followed by a code unit no text holds — a byte that is not UTF-8 on
/// unix, an unpaired surrogate on Windows: what each platform's environment
/// carries and `std::env::var` cannot read as a string.
fn not_text(text: &str) -> std::ffi::OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(0xff);
        std::ffi::OsString::from_vec(bytes)
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        wide.push(0xD800);
        std::ffi::OsString::from_wide(&wide)
    }
}

/// A domain override set to bytes that are not text cannot be read as any
/// domain, so validation refuses rather than reading the process as unsealed.
#[test]
fn validate_refuses_a_domain_override_that_is_not_text() {
    let sandbox = Sandbox::new();
    sandbox.profile("open.toml", None, "v", &[("cleared", &[])]);
    let reviewer = "      - oneharness_config: ./open.toml\n        label: reviewer\n";
    sandbox
        .workspace
        .graph(&two_party(14, None, "open.toml", reviewer));
    sandbox.run(&["validate", "./graph.yaml"]).expect_code(0);
    let domain = not_text("acme-");
    let env = sandbox.env();
    let mut env: Vec<(&str, &std::ffi::OsStr)> = env
        .iter()
        .map(|(k, v)| (*k, std::ffi::OsStr::new(v.as_str())))
        .collect();
    env.push(("ONEHARNESS_DOMAIN", &domain));
    let unreadable = sandbox
        .workspace
        .run_with_os(&["validate", "./graph.yaml"], &env);
    unreadable.expect_code(2);
    for needle in ["ONEHARNESS_DOMAIN", "not valid unicode"] {
        assert!(
            unreadable.stderr.contains(needle),
            "{needle}: {}",
            unreadable.stderr
        );
    }
}

/// The double's account is a journey's own setting, so one it cannot read as
/// either account — misspelled, or not text at all — refuses the launch rather
/// than answering as an account nobody asked for.
#[test]
fn the_fake_harness_refuses_an_account_it_cannot_read() {
    for account in [std::ffi::OsString::from("api_key"), not_text("api-key")] {
        let launched = std::process::Command::new(fake_harness())
            .args(["-p", "hello"])
            .env("FAKE_HARNESS_ACCOUNT", &account)
            .stdin(std::process::Stdio::null())
            .output()
            .expect("the double runs");
        assert_eq!(launched.status.code(), Some(2), "{account:?}");
        let said = String::from_utf8_lossy(&launched.stderr);
        assert!(
            said.contains("FAKE_HARNESS_ACCOUNT must be api-key or subscription"),
            "{account:?}: {said}"
        );
    }
}

/// A domain that cannot be used — one nobody declared, and one whose key is
/// gone — refuses the run before anything starts, as oneharness's own
/// classification and never a path.
#[test]
fn a_domain_that_cannot_be_used_refuses_the_run_as_a_classification() {
    let sandbox = Sandbox::new();
    sandbox.profile("open.toml", None, "unusable", &[("cleared", &[])]);
    let dir = sandbox.workspace.dir().display().to_string();
    let single = |domain: &str| {
        format!(
            "version: 14\nname: sealed-scope\nmembers:\n  solo:\n    kind: oneharness\n    \
             domain: {domain}\n    oneharness_config: ./open.toml\n"
        )
    };
    sandbox.workspace.graph(&single("nobody-declared"));
    let undeclared = sandbox.run(&["run", "./graph.yaml", "--task", "do it", "--dir", &dir]);
    undeclared.expect_code(2);
    assert!(
        undeclared
            .stderr
            .contains("member \"solo\" cannot use domain \"nobody-declared\": invalid"),
        "{}",
        undeclared.stderr
    );

    std::fs::remove_file(sandbox.workspace.at(&format!("{DOMAIN}.key"))).expect("the key");
    sandbox.workspace.graph(&single(DOMAIN));
    let keyless = sandbox.run(&["run", "./graph.yaml", "--task", "do it", "--dir", &dir]);
    keyless.expect_code(2);
    assert!(
        keyless.stderr.contains(&format!(
            "member \"solo\" cannot use domain {DOMAIN:?}: key"
        )),
        "{}",
        keyless.stderr
    );
    for run in [&undeclared, &keyless] {
        assert_eq!(run.stdout, "", "an event was written for a refused run");
        assert!(!run.stderr.contains(CANARY), "{}", run.stderr);
    }
}

/// The other two things a hosted sealed member refuses: a paced conversation's
/// `reset_on`, and `run --judge-only`.
#[test]
fn a_hosted_sealed_member_refuses_reset_on_and_judge_only() {
    let sandbox = Sandbox::new();
    sandbox.profile("open.toml", None, "hosted", &[("cleared", &[])]);
    let member = format!(
        concat!(
            "version: 14\nname: sealed-scope\n",
            "members:\n  two:\n    kind: onejudge\n    domain: {domain}\n",
            "    base_config: ./base.yaml\n",
            "    agent:\n      oneharness_config: ./open.toml\n",
            "    judge:\n      oneharness_config: ./open.toml\n",
            "    mode: auto\n",
        ),
        domain = DOMAIN,
    );
    let dir = sandbox.workspace.dir().display().to_string();
    sandbox.workspace.graph(&format!(
        "{member}    background: false\n    schedule: {{every: 60, start_after: 0, reset_on: \
         {{include: [{{kind: member-settled}}]}}}}\n"
    ));
    let paced = sandbox.run(&["run", "./graph.yaml", "--task", "do it", "--dir", &dir]);
    paced.expect_code(2);
    for needle in [
        "\"two\"",
        "`schedule` with `reset_on`",
        "inside that domain's live area",
    ] {
        assert!(paced.stderr.contains(needle), "{needle}: {}", paced.stderr);
    }

    sandbox.workspace.graph(&member);
    let input = sandbox.workspace.write("material.txt", "the work to judge");
    let judged = sandbox.run(&[
        "run",
        "./graph.yaml",
        "--judge-only",
        "--member",
        "two",
        "--input",
        &input.display().to_string(),
        "--dir",
        &dir,
    ]);
    judged.expect_code(2);
    for needle in [
        "\"two\"",
        "`--judge-only`",
        "inside that domain's live area",
    ] {
        assert!(
            judged.stderr.contains(needle),
            "{needle}: {}",
            judged.stderr
        );
    }
}

/// Inside an inherited live area the same member carries its scheduled notes
/// and is judged with `--judge-only`: what a hosted member refuses, a member of
/// a graph that is itself inside the domain does in this process.
#[test]
fn a_graph_inside_its_domain_keeps_scheduled_notes_and_judges_a_sealed_member() {
    let sandbox = Sandbox::new();
    sandbox.profile("open.toml", None, "inside", &[("cleared", &[])]);
    sandbox.workspace.graph(concat!(
        "version: 14\nname: sealed-scope\n",
        "members:\n  two:\n    kind: onejudge\n",
        "    base_config: ./base.yaml\n",
        "    agent:\n      oneharness_config: ./open.toml\n",
        "    judge:\n      oneharness_config: ./open.toml\n",
        "    mode: auto\n",
        "    scheduled_notes:\n",
        "      - {id: report, every: 3600, addressee: supervisor, text: Report now.}\n",
    ));
    let live = sandbox.domain().open_live("opener").expect("a live area");
    let dir = live.work_dir().display().to_string();
    let mut env = sandbox.env();
    env.extend(
        live.child_env()
            .into_iter()
            .map(|(name, value)| (&*Box::leak(name.into_boxed_str()), value)),
    );
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let run = sandbox.workspace.run_with(
        &[
            "run",
            "./graph.yaml",
            "--task",
            "do it fake:complete-now",
            "--dir",
            &dir,
        ],
        &env,
    );
    eprintln!("DBG STORE {}", sandbox.stored());
    run.expect_code(0);
    assert_eq!(
        of(&run, "two", "member-settled")[0]["payload"]["domain"],
        DOMAIN
    );

    let input = sandbox.workspace.write("material.txt", "the work to judge");
    let judged = sandbox.workspace.run_with(
        &[
            "run",
            "./graph.yaml",
            "--judge-only",
            "--member",
            "two",
            "--input",
            &input.display().to_string(),
            "--dir",
            &dir,
        ],
        &env,
    );
    judged.expect_code(0);
    let verdict = &judged.of_kind("judge-verdict")[0]["payload"];
    assert_eq!(verdict["verdict"], "pass", "{verdict}");
    assert_eq!(verdict["domain"], DOMAIN, "{verdict}");
    for surface in [&judged.stdout, &judged.stderr, &sandbox.state_text()] {
        assert!(!surface.contains(CANARY), "{surface}");
    }
    live.close().expect("the opener closes its area");
}

/// A hosted member whose process cannot be started, and one whose process ends
/// without saying how its run came out, are each a death the stream names as a
/// classification — with what the process printed kept in the domain.
#[test]
fn a_hosted_member_whose_process_fails_is_a_classified_death() {
    let sandbox = Sandbox::new();
    sealed_single(&sandbox);
    let dir = sandbox.workspace.dir().display().to_string();
    let hosted_by_with = |program: &str, extra: &[(&'static str, String)]| {
        let mut env = sandbox.env();
        env.push(("ONEAGENTGRAPH_BIN", program.to_string()));
        env.extend(extra.iter().cloned());
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
        sandbox.workspace.run_with(
            &["run", "./graph.yaml", "--task", "do it", "--dir", &dir],
            &env,
        )
    };
    let hosted_by = |program: &str| hosted_by_with(program, &[]);

    // Nothing to start: the member is unstartable, and why is kept in the store.
    let missing = sandbox.workspace.at("no-such-oneagentgraph");
    let unstarted = hosted_by(&missing.display().to_string());
    unstarted.expect_code(1);
    let died = &of(&unstarted, "solo", "member-died")[0]["payload"];
    assert_eq!(
        died,
        &serde_json::json!({
            "rule": "unstartable", "cause": "spawn", "detail": "", "domain": DOMAIN,
        })
    );
    assert!(sandbox.stored().contains("cannot start the hosted member"));

    // A process that prints and then exits as no member's process does: the
    // member died as its process's exit, and what it printed went to the store.
    // The compiled view fixture, steered from its environment because the
    // argv is the hosting run's `member-host <spec>`.
    let planted = |what: &str| {
        sandbox
            .workspace
            .write(&format!("{what}.txt"), &canary(what))
            .display()
            .to_string()
    };
    let crashing = serde_json::json!([
        "--say-from",
        planted("host-stdout"),
        "--complain-from",
        planted("host-stderr"),
        "--fail",
        "7",
    ]);
    let ended = hosted_by_with(&fake_view(), &[("FAKE_VIEW_ARGV", crashing.to_string())]);
    ended.expect_code(1);
    let died = &of(&ended, "solo", "member-died")[0]["payload"];
    assert_eq!(
        died,
        &serde_json::json!({
            "rule": "signalled", "cause": "exited", "exit_code": 7, "disposition": "exited",
            "detail": "", "domain": DOMAIN,
        })
    );
    assert!(sandbox.stored().contains(&canary("host-stderr")));
    let settled = ended.of_kind("graph-settled");
    assert_eq!(settled.len(), 1, "{:?}", ended.kinds());
    assert_eq!(settled[0]["payload"]["exit_code"], 1);
    // A process a signal ends: the death names the signal's disposition. POSIX
    // alone, because a signal is: a Windows process ends with an exit code
    // whatever ended it, which is the death above.
    #[cfg(unix)]
    {
        let killed = sandbox.script("killed-host.sh", "kill -9 $$\n");
        let signalled = hosted_by(&killed.display().to_string());
        signalled.expect_code(1);
        let died = &of(&signalled, "solo", "member-died")[0]["payload"];
        assert_eq!(
            died,
            &serde_json::json!({
                "rule": "signalled", "cause": "signaled", "disposition": "signaled",
                "detail": "", "domain": DOMAIN,
            })
        );
        for surface in [&signalled.stdout, &signalled.stderr] {
            assert!(!surface.contains(CANARY), "{surface}");
        }
    }
    for run in [&unstarted, &ended] {
        for surface in [&run.stdout, &run.stderr] {
            assert!(!surface.contains(CANARY), "{surface}");
        }
    }
    assert!(!sandbox.state_text().contains(CANARY));
}

/// The hidden `member-host` verb refuses a spec it cannot read — one that is
/// missing, and one that is not a spec — before any member starts.
#[test]
fn member_host_refuses_a_spec_it_cannot_read() {
    let sandbox = Sandbox::new();
    let missing = sandbox.workspace.at("no-such-spec.json");
    let malformed = sandbox
        .workspace
        .write("malformed-spec.json", "{\"member\": 7}");
    for spec in [missing, malformed] {
        let hosted = sandbox
            .workspace
            .run(&["member-host", &spec.display().to_string()]);
        hosted.expect_code(2);
        assert!(
            hosted
                .stderr
                .contains("cannot read the hosted member's spec"),
            "{}",
            hosted.stderr
        );
        assert!(hosted.stdout.is_empty(), "{}", hosted.stdout);
    }
}

/// A sealed conversation that reaches its turn cap without completing settles
/// as the incomplete settle it is: the graph records it incomplete and exits 1.
/// Run inside its domain, because that is the one place a sealed conversation
/// can do its work; a hosted one, in an area oneagentgraph opens itself, is
/// refused before its first turn
/// (`a_sealed_member_without_an_inherited_area_is_refused_beside_an_unsealed_one_that_settles`).
#[test]
fn a_sealed_conversation_that_never_completes_settles_incomplete() {
    let sandbox = Sandbox::inside();
    sandbox.profile("open.toml", None, "incomplete", &[("cleared", &[])]);
    sandbox.workspace.graph(&two_party(
        14,
        Some(DOMAIN),
        "open.toml",
        "      oneharness_config: ./open.toml\n",
    ));
    let dir = sandbox.dir();
    let run = sandbox.run(&[
        "run",
        "./graph.yaml",
        "--task",
        "fake:should-fail",
        "--dir",
        &dir,
    ]);
    run.expect_code(1);
    let settled = of(&run, "two", "member-settled");
    assert_eq!(settled.len(), 1, "{:?}", run.kinds());
    assert_eq!(settled[0]["payload"]["completed"], false);
    assert_eq!(settled[0]["payload"]["domain"], DOMAIN);
    assert_eq!(sandbox.workspace.record()["members"]["two"], "incomplete");
    // The refusal its note spool closed with — what a note still in flight is
    // answered — is the classification alone, never the supervisor's decision
    // quoted, because the spool is under the run's state directory.
    let run_id = sandbox.workspace.record()["run_id"]
        .as_str()
        .expect("the run recorded its id")
        .to_string();
    assert_eq!(
        spool_closed_with(&sandbox, &run_id, "two"),
        serde_json::json!({
            "member_settled": {"outcome": "its conversation ended without completing"},
        })
    );
}

/// The refusal `member`'s note spool in run `run_id` closed with, as written
/// under the run's state directory.
fn spool_closed_with(sandbox: &Sandbox, run_id: &str, member: &str) -> Value {
    let closed: Value = serde_json::from_str(
        &std::fs::read_to_string(
            sandbox
                .workspace
                .state()
                .join(run_id)
                .join("members")
                .join(member)
                .join("notes/closed.json"),
        )
        .expect("the spool closed"),
    )
    .expect("the close is JSON");
    serde_json::from_str(closed["reason"].as_str().expect("a reason")).expect("the reason is JSON")
}

/// A profile served over https seals its member exactly as one on disk does:
/// its `domain` is read from the document it was served as, so a worker sealed
/// by it beside an unsealed judge is refused naming both.
#[test]
fn a_profile_served_over_https_seals_its_member_like_one_on_disk() {
    use crate::origin::{Origin, Trust};
    let sandbox = Sandbox::new();
    sandbox.profile("open.toml", None, "remote", &[("cleared", &[])]);
    let served =
        format!("domain = {DOMAIN:?}\nrun_mode = \"fallback\"\nharnesses = [\"claude-code\"]\n");
    let origin = Origin::start(
        vec![("/sealed.toml".to_string(), served.into_bytes())],
        Trust::Trusted,
    );
    let url = origin.url("/sealed.toml");
    sandbox.workspace.graph(
        &two_party(
            14,
            None,
            "open.toml",
            "      oneharness_config: ./open.toml\n      label: reviewer\n",
        )
        .replace("./open.toml\n    judge", &format!("{url}\n    judge")),
    );
    let mut env = sandbox.env();
    env.push(("SSL_CERT_FILE", origin.ca_file().display().to_string()));
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let run = sandbox
        .workspace
        .run_with(&["validate", "./graph.yaml"], &env);
    run.expect_code(2);
    for needle in [
        "sealed sides differ",
        &format!("worker={DOMAIN}"),
        "judge[reviewer]=none",
    ] {
        assert!(run.stderr.contains(needle), "{needle}: {}", run.stderr);
    }
}

/// A run that continues an earlier one starts a sealed conversation fresh: its
/// address was never written down outside the domain, and saying so names no
/// path.
#[test]
fn a_continuing_run_starts_a_sealed_conversation_fresh() {
    let sandbox = Sandbox::inside();
    sandbox.profile("open.toml", None, "continued", &[("cleared", &[])]);
    let reviewer = "      oneharness_config: ./open.toml\n";
    sandbox
        .workspace
        .graph(&two_party(14, Some(DOMAIN), "open.toml", reviewer));
    let dir = sandbox.dir();
    let task = [
        "run",
        "./graph.yaml",
        "--task",
        "do it fake:complete-now",
        "--dir",
        &dir,
    ];
    sandbox.run(&task).expect_code(0);
    let earlier = sandbox.workspace.record()["run_id"]
        .as_str()
        .expect("the run recorded its id")
        .to_string();
    // The completed conversation's spool closed on its classification alone,
    // not on its supervisor's decision quoted.
    assert_eq!(
        spool_closed_with(&sandbox, &earlier, "two"),
        serde_json::json!({
            "conversation_completed": {"completion_reason": "its conversation completed"},
        })
    );
    let mut continuing = task.to_vec();
    continuing.extend(["--continues", &earlier]);
    let run = sandbox.run(&continuing);
    run.expect_code(0);
    let continued = of(&run, "two", "conversation-continued");
    assert_eq!(continued.len(), 1, "{:?}", run.kinds());
    assert_eq!(
        continued[0]["payload"],
        serde_json::json!({
            "member": "two", "from_run": earlier, "status": "fresh", "domain": DOMAIN,
        })
    );
    for surface in [&run.stdout, &run.stderr, &sandbox.state_text()] {
        assert!(!surface.contains(CANARY), "{surface}");
    }
}

/// An interrupt of a sealed member whose run is not there to answer — a
/// scheduled member between firings — is the fact it is: exit 3, outcome
/// `no-turn`, and nothing waited on.
#[cfg(unix)]
#[test]
fn an_interrupt_of_a_sealed_member_between_firings_answers_no_turn() {
    let sandbox = Sandbox::inside();
    sandbox.profile("solo.toml", None, "between", &[("cleared", &[])]);
    sandbox.workspace.graph(&format!(
        concat!(
            "version: 14\nname: sealed-scope\n",
            "members:\n  solo:\n    kind: oneharness\n    domain: {domain}\n",
            "    oneharness_config: ./solo.toml\n",
            "    background: false\n",
            "    schedule: {{every: 3600, start_after: 0}}\n",
        ),
        domain = DOMAIN,
    ));
    let dir = sandbox.dir();
    let env = sandbox.graph_env();
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let child = sandbox.workspace.start_with(
        &[
            "run",
            "./graph.yaml",
            "--task",
            "do it fake:complete-now",
            "--dir",
            &dir,
        ],
        &env,
    );
    until("the member's first firing to settle", || {
        journal(&sandbox)
            .iter()
            .any(|event| is(event, "solo", "member-settled"))
    });
    let run_id = sandbox.workspace.record()["run_id"]
        .as_str()
        .expect("the run recorded its id")
        .to_string();
    let started = std::time::Instant::now();
    let interrupt = sandbox.run(&["interrupt", &run_id, "solo", "--input", "look again"]);
    interrupt.expect_code(3);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "an interrupt nobody was there to answer was waited on"
    );
    let payload = &interrupt.of_kind("turn-interrupted")[0]["payload"];
    assert_eq!(payload["outcome"], "no-turn", "{payload}");
    assert_eq!(payload["delivered"], false, "{payload}");
    assert_eq!(payload["reason"], "", "{payload}");
    assert_eq!(payload["domain"], DOMAIN, "{payload}");

    // Fired now, the member's clock says so as a sealed member's event, and the
    // firing it starts settles like the first.
    sandbox.run(&["trigger", &run_id, "solo"]).expect_code(0);
    until("the triggered firing to settle", || {
        journal(&sandbox)
            .iter()
            .filter(|event| is(event, "solo", "member-settled"))
            .count()
            == 2
    });
    let fired: Vec<Value> = journal(&sandbox)
        .into_iter()
        .filter(|event| is(event, "solo", "cron-fired"))
        .collect();
    assert_eq!(fired.len(), 1, "{fired:?}");
    assert_eq!(fired[0]["payload"], serde_json::json!({"domain": DOMAIN}));
    sandbox.run(&["cancel", &run_id]).expect_code(0);
    let output = child.finish();
    assert_ne!(output.code, -1, "the run ended by signal");
}

/// A sealed chain that steps past a refusing candidate to one that runs says
/// which it stepped past and why as a classification, and settles.
#[test]
fn a_sealed_chain_that_falls_through_names_the_candidate_it_stepped_past() {
    let sandbox = Sandbox::inside();
    sandbox.profile(
        "solo.toml",
        None,
        "fallback",
        &[
            ("first", &[("FAKE_HARNESS_REFUSAL", "auth")]),
            ("second", &[]),
        ],
    );
    sandbox.workspace.graph(&format!(
        concat!(
            "version: 14\nname: sealed-scope\n",
            "members:\n  solo:\n    kind: oneharness\n    domain: {domain}\n",
            "    oneharness_config: ./solo.toml\n",
        ),
        domain = DOMAIN,
    ));
    let dir = sandbox.dir();
    let run = sandbox.run(&[
        "run",
        "./graph.yaml",
        "--task",
        "do it fake:complete-now",
        "--dir",
        &dir,
    ]);
    run.expect_code(0);
    let advanced = of(&run, "solo", "fallback-advanced");
    assert_eq!(advanced.len(), 1, "{:?}", run.kinds());
    assert_eq!(
        advanced[0]["payload"],
        serde_json::json!({
            "identity": "claude-code:first", "reason": "auth", "domain": DOMAIN,
        })
    );
    assert_eq!(of(&run, "solo", "member-settled").len(), 1);
    for surface in [&run.stdout, &run.stderr, &sandbox.state_text()] {
        assert!(!surface.contains(CANARY), "{surface}");
    }
    assert!(sandbox.stored().contains(&canary("fallback-failure")));
}

/// One sealed single-sided member whose turn is held open, and the run id an
/// interrupt names it by.
fn held_single(sandbox: &Sandbox, extra: &[(&'static str, String)]) -> (Running, String, PathBuf) {
    sealed_single(sandbox);
    let (entered, release) = (
        sandbox.workspace.at("entered"),
        sandbox.workspace.at("release"),
    );
    let dir = sandbox.dir();
    let task = format!(
        "fake:complete-now fake:entered={} fake:hold={}",
        entered.display(),
        release.display()
    );
    let mut env = sandbox.graph_env();
    env.extend(extra.iter().cloned());
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let child = sandbox.workspace.start_with(
        &["run", "./graph.yaml", "--task", &task, "--dir", &dir],
        &env,
    );
    until("the sealed turn to be in flight", || entered.exists());
    let run_id = sandbox.workspace.record()["run_id"]
        .as_str()
        .expect("the run recorded its id")
        .to_string();
    (child, run_id, release)
}

/// A redirection oneharness will not take is refused like any other bad
/// argument — exit 2 — and a sealed member's `turn-interrupted` says so as the
/// outcome `invalid`, with what oneharness said about it kept in the domain.
#[cfg(unix)]
#[test]
fn a_redirection_a_sealed_turn_will_not_take_is_published_as_invalid() {
    let sandbox = Sandbox::inside();
    // An `oneharness` whose `interrupt` refuses its input the way oneharness
    // does: on stderr, with its usage code, and no answer frame.
    let refusing = sandbox.script(
        "oneharness-refusing.sh",
        &format!(
            "if [ \"$1\" != interrupt ]; then exec {:?} \"$@\"; fi\nprintf '%s\\n' {:?} >&2\nexit 2\n",
            oneharness_bin(),
            canary("refused-input")
        ),
    );
    let (child, run_id, release) = held_single(
        &sandbox,
        &[(
            "ONEAGENTGRAPH_ONEHARNESS_BIN",
            refusing.display().to_string(),
        )],
    );
    let interrupt = sandbox.run(&["interrupt", &run_id, "solo", "--input", "look again"]);
    interrupt.expect_code(2);
    let payload = &interrupt.of_kind("turn-interrupted")[0]["payload"];
    assert_eq!(payload["outcome"], "invalid", "{payload}");
    assert_eq!(payload["delivered"], false, "{payload}");
    assert_eq!(payload["reason"], "", "{payload}");
    assert_eq!(payload["domain"], DOMAIN, "{payload}");
    for surface in [&interrupt.stdout, &interrupt.stderr] {
        assert!(!surface.contains(CANARY), "{surface}");
    }
    std::fs::write(&release, "go").expect("release");
    let output = child.finish();
    output.expect_code(0);
    assert!(sandbox.stored().contains(&canary("refused-input")));
    assert!(!sandbox.state_text().contains(CANARY));
}

/// A note offered to a sealed conversation's live turn reaches it, and the
/// member publishes what became of it as a classification: that it was
/// accepted and how, and no reason.
#[cfg(unix)]
#[test]
fn a_note_to_a_sealed_conversation_is_published_as_its_classification() {
    use oneagentgraph::control::{self, Addressee, Note, NoteDelivery};
    let sandbox = Sandbox::inside();
    sandbox.profile("open.toml", None, "noted", &[("cleared", &[])]);
    sandbox.workspace.graph(&two_party(
        14,
        Some(DOMAIN),
        "open.toml",
        "      oneharness_config: ./open.toml\n",
    ));
    let (entered, release) = (
        sandbox.workspace.at("entered"),
        sandbox.workspace.at("release"),
    );
    let dir = sandbox.dir();
    let task = format!(
        "fake:complete-now fake:entered={} fake:hold={}",
        entered.display(),
        release.display()
    );
    let env = sandbox.graph_env();
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let child = sandbox.workspace.start_with(
        &["run", "./graph.yaml", "--task", &task, "--dir", &dir],
        &env,
    );
    until("the sealed worker's turn to be in flight", || {
        entered.exists()
    });
    let run_id = oneagentgraph::run::RunId::parse(
        sandbox.workspace.record()["run_id"]
            .as_str()
            .expect("the run recorded its id"),
    )
    .expect("a run id");
    let member = oneagentgraph::run::MemberName::parse("two").expect("a member");
    // Taken at the turn's end, so the held turn is left to finish on its own.
    let note = Note::new(Addressee::Worker, "one more thing")
        .expect("a note with text in it")
        .with_delivery(control::NoteDeliveryMode::TurnEnd);
    let offered = {
        let state = sandbox.workspace.state();
        std::thread::spawn(move || {
            control::note(&state, &run_id, &member, &note, &oneharness_bin())
                .expect("the run and its member are addressable")
        })
    };
    until("the note to be admitted", || {
        journal(&sandbox)
            .iter()
            .any(|event| is(event, "two", "note-admitted"))
    });
    std::fs::write(&release, "go").expect("release");
    let delivery = offered.join().expect("the offer");
    assert!(
        matches!(delivery, NoteDelivery::Accepted(_)),
        "the note was not accepted: {delivery:?}"
    );
    let run = child.finish();
    let noted: Vec<Value> = of(&run, "two", "turn-interrupted");
    assert_eq!(noted.len(), 1, "{:?}", run.kinds());
    let payload = &noted[0]["payload"];
    assert_eq!(payload["delivered"], true, "{payload}");
    assert_eq!(payload["domain"], DOMAIN, "{payload}");
    assert!(payload["accepted"].is_string(), "{payload}");
    assert!(payload["offer"].is_string(), "{payload}");
    assert!(payload.get("reason").is_none(), "{payload}");
    assert_eq!(
        of(&run, "two", "note-admitted")[0]["payload"]["domain"],
        DOMAIN
    );
}

/// Inside an inherited live area a paced sealed conversation's `reset_on`
/// restarts its hold, as it does for an unsealed one — what a hosted member is
/// refused — and the restart it publishes is a sealed member's event.
#[test]
fn a_paced_sealed_conversation_inside_its_domain_is_reset_by_its_reset_on() {
    let sandbox = Sandbox::new();
    sandbox.profile("open.toml", None, "paced", &[("cleared", &[])]);
    sandbox.workspace.graph(concat!(
        "version: 14\nname: sealed-scope\n",
        "members:\n  two:\n    kind: onejudge\n",
        "    base_config: ./base.yaml\n",
        "    agent:\n      oneharness_config: ./open.toml\n",
        "    judge:\n      oneharness_config: ./open.toml\n",
        "    mode: auto\n",
        "    background: false\n",
        // Held an hour between turns, and restarted by the heartbeat the hold
        // itself keeps publishing.
        "    schedule: {every: 3600, start_after: 0, reset_on: {include: [{kind: member-heartbeat}]}}\n",
    ));
    let live = sandbox.domain().open_live("opener").expect("a live area");
    let dir = live.work_dir().display().to_string();
    let mut env = sandbox.env();
    env.extend(
        live.child_env()
            .into_iter()
            .map(|(name, value)| (&*Box::leak(name.into_boxed_str()), value)),
    );
    env.push(("ONEAGENTGRAPH_HEARTBEAT_TIMEOUT", "8".to_string()));
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    // The supervisor asks for another turn, so the conversation is held.
    let child = sandbox.workspace.start_with(
        &[
            "run",
            "./graph.yaml",
            "--task",
            "fake:should-fail",
            "--dir",
            &dir,
        ],
        &env,
    );
    until("the hold to be restarted by its `reset_on`", || {
        journal(&sandbox)
            .iter()
            .any(|event| is(event, "two", "cron-reset"))
    });
    let reset = journal(&sandbox)
        .into_iter()
        .find(|event| is(event, "two", "cron-reset"))
        .expect("a restart");
    assert_eq!(reset["payload"]["domain"], DOMAIN, "{reset}");
    assert_eq!(
        reset["payload"]["cause"]["kind"], "member-heartbeat",
        "{reset}"
    );
    let run_id = sandbox.workspace.record()["run_id"]
        .as_str()
        .expect("the run recorded its id")
        .to_string();
    sandbox.run(&["cancel", &run_id]).expect_code(0);
    let output = child.finish();
    assert_ne!(output.code, -1, "the run ended by signal");
    assert!(!sandbox.state_text().contains(CANARY));
    live.close().expect("the opener closes its area");
}

/// A sealed member asked to finish lets its live turn close and ends as the
/// cancel it was asked for, and the report kept for it under the run's state
/// directory is its outward shape, naming the full one in the domain.
#[test]
fn a_sealed_member_asked_to_finish_keeps_its_report_as_its_outward_shape() {
    let sandbox = Sandbox::inside();
    let (child, run_id, release) = held_single(&sandbox, &[]);
    sandbox
        .run(&["cancel", &run_id, "--mode", "finish"])
        .expect_code(0);
    std::fs::write(&release, "go").expect("release");
    let run = child.finish();
    run.expect_code(1);
    let died = &of(&run, "solo", "member-died")[0]["payload"];
    assert_eq!(
        died,
        &serde_json::json!({
            "rule": "provider-failure", "cause": "cancelled", "detail": "", "domain": DOMAIN,
        })
    );
    let report: Value = serde_json::from_str(&sandbox.workspace.member_file("solo", "report.json"))
        .expect("the finished member's report is kept");
    assert!(
        report["sealed_report"]
            .as_str()
            .is_some_and(|kept| kept.starts_with(&format!("{DOMAIN}:"))),
        "{report}"
    );
    for surface in [&run.stdout, &run.stderr, &sandbox.state_text()] {
        assert!(!surface.contains(CANARY), "{surface}");
    }
    // The turn it let close is in the domain, in full.
    assert!(sandbox.stored().contains(&canary("stall-reply")));
}

/// An interrupt from a process that cannot find the member's domain declared —
/// so has nowhere inside the domain to put the redirection — fails as a
/// classification, files nothing, and writes the redirection's words nowhere.
#[cfg(unix)]
#[test]
fn an_interrupt_that_cannot_store_its_redirection_fails_and_writes_it_nowhere() {
    let sandbox = Sandbox::inside();
    let (child, run_id, release) = held_single(&sandbox, &[]);
    let redirect = canary("unstored-redirection");
    // The same home, without the user-level file that declares the domains.
    let home = sandbox.workspace.at("home").display().to_string();
    let config = sandbox.workspace.at("home/.config").display().to_string();
    let interrupt = sandbox.workspace.run_with(
        &["interrupt", &run_id, "solo", "--input", &redirect],
        &[("HOME", &home), ("XDG_CONFIG_HOME", &config)],
    );
    interrupt.expect_code(1);
    let payload = &interrupt.of_kind("turn-interrupted")[0]["payload"];
    assert_eq!(payload["outcome"], "failed", "{payload}");
    assert_eq!(payload["reason"], "", "{payload}");
    assert_eq!(payload["domain"], DOMAIN, "{payload}");
    for surface in [&interrupt.stdout, &interrupt.stderr, &sandbox.state_text()] {
        assert!(!surface.contains(CANARY), "{surface}");
    }
    std::fs::write(&release, "go").expect("release");
    let output = child.finish();
    output.expect_code(0);
    // Never delivered, and never stored: the turn ran on as it was.
    assert!(!sandbox.stored().contains(&redirect));
    assert!(!sandbox.state_text().contains(CANARY));
}

/// The journey's environment with an opener's live area handed down, as a
/// graph run inside its domain receives it.
fn inherited_env(
    sandbox: &Sandbox,
    live: &oneharness_core::io::confidentiality::LiveArea,
) -> Vec<(&'static str, String)> {
    let mut env = sandbox.env();
    env.extend(
        live.child_env()
            .into_iter()
            .map(|(name, value)| (&*Box::leak(name.into_boxed_str()), value)),
    );
    env
}

/// A sealed judge-only run whose bar fails, and one whose judge answers in
/// words that are no decision, each publish their verdict as a classification:
/// who decided what for a failure and no words, and no reason for a
/// could-not-judge, while what the judge said is kept in the domain.
#[test]
fn a_sealed_judge_only_run_that_fails_or_cannot_judge_withholds_its_words() {
    let sandbox = Sandbox::new();
    sandbox.profile("open.toml", None, "judged", &[("cleared", &[])]);
    sandbox.workspace.graph(concat!(
        "version: 14\nname: sealed-scope\n",
        "members:\n  two:\n    kind: onejudge\n",
        "    base_config: ./base.yaml\n",
        "    agent:\n      oneharness_config: ./open.toml\n",
        "    judge:\n      oneharness_config: ./open.toml\n",
        "    mode: auto\n",
    ));
    let live = sandbox.domain().open_live("opener").expect("a live area");
    let dir = live.work_dir().display().to_string();
    let env = inherited_env(&sandbox, &live);
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let judge = |name: &str, text: &str| {
        let input = sandbox.workspace.write(name, text);
        sandbox.workspace.run_with(
            &[
                "run",
                "./graph.yaml",
                "--judge-only",
                "--member",
                "two",
                "--input",
                &input.display().to_string(),
                "--dir",
                &dir,
            ],
            &env,
        )
    };

    let failed = judge(
        "rejected.md",
        &format!("{} fake:should-fail\n", canary("judged-material")),
    );
    failed.expect_code(1);
    let verdict = &failed.of_kind("judge-verdict")[0]["payload"];
    assert_eq!(verdict["verdict"], "fail", "{verdict}");
    assert_eq!(verdict["domain"], DOMAIN, "{verdict}");
    assert!(verdict["reason"].is_null(), "{verdict}");
    let findings = verdict["findings"].as_array().expect("findings");
    assert!(!findings.is_empty(), "{verdict}");
    for finding in findings {
        assert!(finding["source"].is_string(), "{finding}");
        for words in ["criterion", "reason", "text"] {
            assert!(
                finding.get(words).is_none_or(|kept| kept == ""),
                "{words}: {finding}"
            );
        }
    }

    let unjudged = judge(
        "evasive.md",
        &format!("{} fake:unparseable\n", canary("evaded-material")),
    );
    unjudged.expect_code(2);
    let could_not = &unjudged.of_kind("judge-verdict")[0]["payload"];
    assert_eq!(could_not["verdict"], "could-not-judge", "{could_not}");
    assert_eq!(could_not["findings"], serde_json::json!([]), "{could_not}");
    assert!(could_not["reason"].is_null(), "{could_not}");
    assert_eq!(could_not["domain"], DOMAIN, "{could_not}");

    for surface in [
        &failed.stdout,
        &failed.stderr,
        &unjudged.stdout,
        &unjudged.stderr,
        &sandbox.state_text(),
    ] {
        assert!(!surface.contains(CANARY), "{surface}");
    }
    // What the judge said of each is in the domain, in full.
    assert!(sandbox.stored().contains(&canary("judged")));
    live.close().expect("the opener closes its area");
}

/// A note offered to a sealed conversation and withdrawn before any turn
/// takes it is published as its classification: which offer it was and why it
/// went, in one word.
#[cfg(unix)]
#[test]
fn a_note_withdrawn_from_a_sealed_conversation_is_published_as_its_classification() {
    use oneagentgraph::control::{self, Addressee, Note, NoteOffered};
    let sandbox = Sandbox::inside();
    sandbox.profile("open.toml", None, "withdrawn", &[("cleared", &[])]);
    sandbox.workspace.graph(&two_party(
        14,
        Some(DOMAIN),
        "open.toml",
        "      oneharness_config: ./open.toml\n",
    ));
    let (entered, release) = (
        sandbox.workspace.at("entered"),
        sandbox.workspace.at("release"),
    );
    let dir = sandbox.dir();
    let task = format!(
        "fake:complete-now fake:entered={} fake:hold={}",
        entered.display(),
        release.display()
    );
    let env = sandbox.graph_env();
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let child = sandbox.workspace.start_with(
        &["run", "./graph.yaml", "--task", &task, "--dir", &dir],
        &env,
    );
    until("the sealed worker's turn to be in flight", || {
        entered.exists()
    });
    let run_id = oneagentgraph::run::RunId::parse(
        sandbox.workspace.record()["run_id"]
            .as_str()
            .expect("the run recorded its id"),
    )
    .expect("a run id");
    let member = oneagentgraph::run::MemberName::parse("two").expect("a member");
    let text = canary("withdrawn-note");
    let note = Note::new(Addressee::Worker, &text)
        .expect("a note with text in it")
        .with_delivery(control::NoteDeliveryMode::TurnEnd);
    let offer = match control::offer_note(
        &sandbox.workspace.state(),
        &run_id,
        &member,
        &note,
        &oneharness_bin(),
    )
    .expect("the run and its member are addressable")
    {
        NoteOffered::Admitted(offer) => offer,
        NoteOffered::Undelivered(undelivered) => {
            panic!("the note was not admitted: {undelivered}")
        }
    };
    let id = offer.id().to_string();
    // Past the instant the live turn's watch reads a turn-end note and hands it
    // back, as for an unsealed conversation.
    std::thread::sleep(std::time::Duration::from_millis(500));
    offer
        .withdraw()
        .expect("a note no turn had taken was not taken back");
    std::fs::write(&release, "go").expect("release");
    let run = child.finish();
    run.expect_code(0);
    let withdrawn = of(&run, "two", "note-withdrawn");
    assert_eq!(withdrawn.len(), 1, "{:?}", run.kinds());
    let payload = &withdrawn[0]["payload"];
    assert_eq!(payload["reason"], "withdrawn", "{payload}");
    assert_eq!(payload["offer"], id.as_str(), "{payload}");
    assert_eq!(payload["domain"], DOMAIN, "{payload}");
    for surface in [&run.stdout, &run.stderr, &sandbox.state_text()] {
        assert!(!surface.contains(CANARY), "{surface}");
    }
}

/// Inside an inherited live area a sealed conversation's scheduled note fires
/// as an unsealed one's does, and its `cron-fired` names the note and nothing
/// of its words.
#[test]
fn a_scheduled_note_of_a_sealed_conversation_fires_as_its_classification() {
    let sandbox = Sandbox::new();
    sandbox.profile("open.toml", None, "scheduled", &[("cleared", &[])]);
    let (entered, release) = (
        sandbox.workspace.at("entered"),
        sandbox.workspace.at("release"),
    );
    sandbox.workspace.graph(&format!(
        concat!(
            "version: 14\nname: sealed-scope\n",
            "members:\n  two:\n    kind: onejudge\n",
            "    base_config: ./base.yaml\n",
            "    agent:\n      oneharness_config: ./open.toml\n",
            "    judge:\n      oneharness_config: ./open.toml\n",
            "    mode: auto\n",
            "    scheduled_notes:\n",
            "      - {{id: report, every: 1, addressee: worker, text: {text:?}}}\n",
        ),
        text = canary("scheduled-note"),
    ));
    let live = sandbox.domain().open_live("opener").expect("a live area");
    let dir = live.work_dir().display().to_string();
    let task = format!(
        "fake:complete-now fake:entered={} fake:hold={}",
        entered.display(),
        release.display()
    );
    let env = inherited_env(&sandbox, &live);
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let child = sandbox.workspace.start_with(
        &["run", "./graph.yaml", "--task", &task, "--dir", &dir],
        &env,
    );
    until("the sealed conversation's note to fire", || {
        journal(&sandbox)
            .iter()
            .any(|event| is(event, "two", "cron-fired"))
    });
    std::fs::write(&release, "go").expect("release");
    let output = child.finish();
    output.expect_code(0);
    let fired = journal(&sandbox)
        .into_iter()
        .find(|event| is(event, "two", "cron-fired"))
        .expect("a firing");
    assert_eq!(fired["payload"]["scheduled_note"], "report", "{fired}");
    assert_eq!(fired["payload"]["domain"], DOMAIN, "{fired}");
    for surface in [&output.stdout, &output.stderr, &sandbox.state_text()] {
        assert!(!surface.contains(CANARY), "{surface}");
    }
    live.close().expect("the opener closes its area");
}

/// A sealed conversation whose worker's chain steps past its first candidate
/// names that step by the identity, the role and the turn it fell on, and the
/// refusal's prose only as its classification.
#[test]
fn a_sealed_conversation_that_falls_through_names_the_side_and_turn() {
    let sandbox = Sandbox::inside();
    sandbox.profile(
        "split.toml",
        None,
        "conversation-fallback",
        &[
            ("first", &[("FAKE_HARNESS_REFUSAL", "auth")]),
            ("second", &[]),
        ],
    );
    sandbox.profile("open.toml", None, "steady", &[("cleared", &[])]);
    sandbox.workspace.graph(&two_party(
        14,
        Some(DOMAIN),
        "split.toml",
        "      oneharness_config: ./open.toml\n",
    ));
    let dir = sandbox.dir();
    let run = sandbox.run(&[
        "run",
        "./graph.yaml",
        "--task",
        "do it fake:complete-now",
        "--dir",
        &dir,
    ]);
    run.expect_code(0);
    let advanced = of(&run, "two", "fallback-advanced");
    assert!(!advanced.is_empty(), "{:?}", run.kinds());
    let payload = &advanced[0]["payload"];
    assert_eq!(payload["identity"], "claude-code:first", "{payload}");
    assert_eq!(payload["reason"], "auth", "{payload}");
    assert_eq!(payload["domain"], DOMAIN, "{payload}");
    assert!(payload["role"].is_string(), "{payload}");
    assert!(payload["turn"].is_u64(), "{payload}");
    assert_eq!(of(&run, "two", "member-settled").len(), 1);
    for surface in [&run.stdout, &run.stderr, &sandbox.state_text()] {
        assert!(!surface.contains(CANARY), "{surface}");
    }
    assert!(sandbox.stored().contains(&canary("conversation-fallback")));
}
