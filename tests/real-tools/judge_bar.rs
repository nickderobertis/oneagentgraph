//! `--bar-fingerprint` over the real tools that decide it, with no double for
//! either: the `llmlint` that `just setup-llmlint` installed answers `fingerprint
//! --judgment` for the llmlint judge, and the `oneharness` the justfile pins
//! answers `config --format json` for the harness judge. The compiled
//! `oneagentgraph` is driven as a subprocess and nothing here runs a model: the
//! fingerprint starts no judge.
//!
//! What it proves is the line `docs/contract.md`'s *Bar fingerprint* paragraph
//! draws, as those two releases draw it: a rule's text moves the digest, and
//! editing how either judge is routed — or the version the `oneharness` they
//! both ask reports — does not.
//!
//! A tier of its own rather than part of e2e because it needs the installed
//! llmlint, which only the Linux gate provisions, so it has no `test-quick` for
//! the cross legs to run. Unix-only: the stand-in that reports another
//! `oneharness` version is a shell script.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;

/// The graph: one member judged by a harness reviewer and an llmlint judge,
/// each with an oneharness config of its own. `{llmlint}` is the installed
/// llmlint's path.
const GRAPH: &str = "version: 11
name: review
members:
  planner:
    kind: onejudge
    base_config: ./base.yaml
    agent:
      oneharness_config: ./agent.toml
    judge:
      - oneharness_config: ./reviewer.toml
        label: reviewer
      - kind: llmlint
        config: ./llmlint.yml
        bin: {llmlint}
    mode: read-only
";

/// The onejudge base the member's bar is merged onto.
const BASE: &str = "provider:\n  kind: oneharness\nuser:\n  done_when: \"the plan is sound\"\n";

/// The llmlint judge's rules, judged under `lint.oneharness.toml`.
const RULES: &str = "rules:
  - name: plan_names_rollbacks
    description: Every step of the plan names how it is rolled back.
oneharness:
  config: [./lint.oneharness.toml]
";

/// One judge's routing: a variant identity first in a two-harness chain, what
/// that identity bills and withholds, and a comment.
const ROUTING: &str = "# How this judge is reached.
run_mode = \"fallback\"
harnesses = [\"claude-code:work\", \"codex\"]

[harness.claude-code.variant.work]
billing = \"subscription\"
unset_env = [\"ANTHROPIC_API_KEY\"]
";

/// The installed llmlint, found where `just setup-llmlint` puts it.
fn installed_llmlint() -> PathBuf {
    let home = std::env::var_os("HOME").map(|home| Path::new(&home).join(".local/bin"));
    let path = std::env::var_os("PATH").unwrap_or_default();
    home.into_iter()
        .chain(std::env::split_paths(&path))
        .map(|dir| dir.join("llmlint"))
        .find(|candidate| candidate.is_file())
        .expect("this journey runs the installed llmlint: run `just setup-llmlint` first")
}

/// The `oneharness` the justfile pins: `ONEAGENTGRAPH_TEST_ONEHARNESS`, else the
/// first `oneharness` on `PATH` or in cargo's bin directory that is that
/// release — chosen by release rather than by name, as the e2e suite chooses
/// it, because another release earlier on `PATH` would answer every probe here
/// with its own idea of `answer_settings`. Asserted present, never skipped.
fn pinned_oneharness() -> String {
    let justfile = include_str!("../../justfile");
    let (_, rest) = justfile
        .split_once("\noneharness-version := \"")
        .expect("the justfile pins `oneharness-version`");
    let (pinned, _) = rest.split_once('"').expect("the pin is quoted");
    let is_pinned = |program: &Path| {
        Command::new(program)
            .arg("--version")
            .output()
            .is_ok_and(|output| {
                String::from_utf8_lossy(&output.stdout).trim() == format!("oneharness {pinned}")
            })
    };
    if let Some(named) = std::env::var_os("ONEAGENTGRAPH_TEST_ONEHARNESS") {
        let named = PathBuf::from(named);
        assert!(
            is_pinned(&named),
            "ONEAGENTGRAPH_TEST_ONEHARNESS={} is not oneharness {pinned}",
            named.display()
        );
        return named.display().to_string();
    }
    let cargo_bin = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".cargo")))
        .map(|home| home.join("bin"));
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain(cargo_bin)
        .map(|dir| dir.join("oneharness"))
        .find(|candidate| candidate.is_file() && is_pinned(candidate))
        .unwrap_or_else(|| {
            panic!(
                "no oneharness {pinned} on PATH or in cargo's bin directory: run `just bootstrap`"
            )
        })
        .display()
        .to_string()
}

/// A directory holding the graph and every file it names.
struct Workspace {
    dir: tempfile::TempDir,
    llmlint: PathBuf,
    oneharness: String,
}

impl Workspace {
    fn new() -> Self {
        let workspace = Self {
            dir: tempfile::tempdir().expect("a workspace"),
            llmlint: installed_llmlint(),
            oneharness: pinned_oneharness(),
        };
        workspace.write(
            "graph.yaml",
            &GRAPH.replace("{llmlint}", &workspace.llmlint.display().to_string()),
        );
        workspace.write("base.yaml", BASE);
        workspace.write("agent.toml", "harnesses = [\"claude-code\"]\n");
        workspace.write("reviewer.toml", ROUTING);
        workspace.write("lint.oneharness.toml", ROUTING);
        workspace.write("llmlint.yml", RULES);
        workspace
    }

    fn at(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.at(name), text).expect("write a workspace file");
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.at(name)).expect("read a workspace file")
    }

    /// `--bar-fingerprint` of the member, with both judges asking `oneharness`:
    /// what it printed, having asserted it printed one digest.
    fn fingerprint_with(&self, oneharness: &str) -> String {
        let state = self.at("state");
        let mut command = Command::new(env!("CARGO_BIN_EXE_oneagentgraph"));
        // Nothing this process inherited that either tool reads as a setting.
        for (key, _) in std::env::vars_os() {
            let key = key.to_string_lossy().into_owned();
            if key.starts_with("ONEHARNESS_") || key.starts_with("LLMLINT_") {
                command.env_remove(key);
            }
        }
        let output = command
            .args([
                "run",
                "./graph.yaml",
                "--judge-only",
                "--member",
                "planner",
                "--bar-fingerprint",
            ])
            .current_dir(self.dir.path())
            .env("ONEAGENTGRAPH_STATE_DIR", &state)
            .env("ONEAGENTGRAPH_ONEHARNESS_BIN", oneharness)
            .env("LLMLINT_ONEHARNESS_BIN", oneharness)
            .env("XDG_CONFIG_HOME", self.at("config"))
            .env("XDG_CACHE_HOME", self.at("cache"))
            .env("XDG_STATE_HOME", self.at("xdg-state"))
            .output()
            .expect("oneagentgraph runs");
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        assert!(
            output.status.success(),
            "--bar-fingerprint failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            stdout.len() == 64 && stdout.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')),
            "--bar-fingerprint printed {stdout:?}"
        );
        stdout
    }

    fn fingerprint(&self) -> String {
        self.fingerprint_with(&self.oneharness)
    }

    /// The digest with `from` replaced by `to` in `file`, restoring it after.
    fn edited(&self, file: &str, from: &str, to: &str) -> String {
        let original = self.read(file);
        assert!(original.contains(from), "{file} has no {from:?}");
        self.write(file, &original.replace(from, to));
        let digest = self.fingerprint();
        self.write(file, &original);
        digest
    }
}

/// Editing how either judge is routed leaves the bar where it was; editing a
/// rule the llmlint judge holds the plan to moves it.
#[test]
fn a_rule_moves_the_bar_and_either_judges_routing_does_not() {
    let workspace = Workspace::new();
    let base = workspace.fingerprint();
    assert_eq!(workspace.fingerprint(), base, "not stable");

    for file in ["reviewer.toml", "lint.oneharness.toml"] {
        for (what, from, to) in [
            (
                "an added unset_env entry",
                "[\"ANTHROPIC_API_KEY\"]",
                "[\"ANTHROPIC_API_KEY\", \"ANTHROPIC_AUTH_TOKEN\"]",
            ),
            (
                "a variant no chain reaches",
                "\n[harness.claude-code.variant.work]",
                "\n[harness.codex.variant.spare]\nmodel = \"spare-model\"\n\n\
                 [harness.claude-code.variant.work]",
            ),
            (
                "a reordered chain",
                "[\"claude-code:work\", \"codex\"]",
                "[\"codex\", \"claude-code:work\"]",
            ),
        ] {
            assert_eq!(
                workspace.edited(file, from, to),
                base,
                "{what} in {file} moved the bar"
            );
        }
    }

    assert_ne!(
        workspace.edited("llmlint.yml", "rolled back", "undone"),
        base,
        "a rule's text did not move the bar"
    );
    assert_eq!(workspace.fingerprint(), base, "restored");
}

/// The version the `oneharness` both judges ask reports is not part of the
/// bar: the same release behind a stand-in that reports another version prints
/// the same digest — while llmlint's own default fingerprint, which does count
/// that version, moves, so the stand-in is seen to have been asked.
#[test]
fn the_version_oneharness_reports_does_not_move_the_bar() {
    let workspace = Workspace::new();
    let base = workspace.fingerprint();
    let stand_in = workspace.at("oneharness-reporting-another-version");
    std::fs::write(
        &stand_in,
        format!(
            "#!/usr/bin/env bash\n\
             if [ \"${{1:-}}\" = --version ]; then echo 'oneharness 99.0.0'; exit 0; fi\n\
             exec {:?} \"$@\"\n",
            workspace.oneharness
        ),
    )
    .expect("write the stand-in");
    let mut permissions = std::fs::metadata(&stand_in)
        .expect("the stand-in")
        .permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
    std::fs::set_permissions(&stand_in, permissions).expect("make the stand-in executable");
    let stand_in = stand_in.display().to_string();

    assert_eq!(workspace.fingerprint_with(&stand_in), base);

    let default_fingerprint = |oneharness: &str| {
        let output = Command::new(&workspace.llmlint)
            .args(["fingerprint", "-c", "llmlint.yml", "--cwd", "."])
            .current_dir(workspace.dir.path())
            .env("LLMLINT_ONEHARNESS_BIN", oneharness)
            .output()
            .expect("llmlint runs");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    assert_ne!(
        default_fingerprint(&stand_in),
        default_fingerprint(&workspace.oneharness),
        "the stand-in's version never reached llmlint"
    );
}
