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
            for entry in std::fs::read_dir(kind.path()).into_iter().flatten().flatten() {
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
    let _ = (oneharness_bin(), BASE, until as fn(&str, fn() -> bool), of);
}
