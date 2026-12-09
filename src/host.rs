//! A sealed member hosted in a process of its own.
//!
//! oneharness gives a run its live area only through the process environment,
//! and onejudge refuses a sealed conversation beside an unsealed one in one
//! process (its `docs/sealed.md`: *one process, one domain* — an embedder runs
//! one process per sealed conversation, handing each its area through
//! `LiveArea::child_env()`). So a graph that **inherited** its live area runs
//! every member in this process, as it always has — the whole process is inside
//! the domain — and a graph that did not runs each sealed member here: a child
//! `oneagentgraph` started with the area's `child_env()`, which is then a
//! process that inherited one.
//!
//! The split is at one member's run and nowhere wider. The parent keeps the
//! waves, the dependencies, the clocks, the chains and the record; the child
//! runs exactly [`crate::member::run`] for the one member, over the same run
//! directory, and prints the envelopes it would have published. The parent
//! publishes each through its own emitter — and so through
//! [`crate::sealed::outward`] a second time, because what crosses a process
//! boundary is input like any other.
//!
//! **Why this is a child process and not a library call**, as the root
//! `AGENTS.md` asks every hop that stays to say: the library seam exists and is
//! what the child itself calls. What the library does not expose is a way to
//! hand one call a live area — it reads the process environment — so the hop
//! is the only way two members of one graph hold two different answers to
//! "which domain is this process in".

use std::collections::BTreeMap;
use std::io::{BufRead as _, Read as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::Error;
use crate::event::{Artifact, Cause, Disposition, Emitter, EventKind, MemberDied};
use crate::member::{Death, Outcome, Rule};
use crate::sealed::Seal;

/// The hidden verb a hosted member's process is started with.
pub const VERB: &str = "member-host";

/// The file, in the member's sealed scratch, the child reads what to run from.
const SPEC_FILE: &str = "host.json";

/// The `oneagentgraph` a hosted member is started with, when the process
/// hosting the graph is not itself one — a program embedding this library.
pub const BIN_ENV: &str = "ONEAGENTGRAPH_BIN";

/// The key of the one line a hosted member prints that is not an envelope: how
/// its run came out.
const OUTCOME_KEY: &str = "oneagentgraph-member-outcome";

/// Everything a hosted member's process needs to rebuild and run its member:
/// the run's own request, narrowed to one member of one run.
///
/// Written inside the member's sealed scratch, never under the run's state
/// directory: it carries the task.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    /// The graph document, as the run was given it.
    pub graph: String,
    /// The run's task, when it supplied one.
    pub task: Option<String>,
    /// The directory the graph works in.
    pub dir: PathBuf,
    /// The run's `--set` overrides, as `(path, value)`.
    pub overrides: Vec<(String, String)>,
    /// The run's `--label`s, as `(key, value)`.
    pub labels: Vec<(String, String)>,
    /// The run store.
    pub state_dir: PathBuf,
    /// The `oneharness` the run names.
    pub oneharness_bin: String,
    /// The run this member belongs to.
    pub run_id: String,
    /// The member to run.
    pub member: String,
    /// The earlier run a continuing run names, and its compaction threshold.
    pub continues: Option<(String, Option<u64>)>,
}

impl Spec {
    /// The spec of `member` of the run `request` describes.
    pub(crate) fn of(request: &crate::run::Request, run_id: &str, member: &str) -> Self {
        Self {
            graph: request.graph.0.clone(),
            task: request.task.clone(),
            dir: request.dir.clone(),
            overrides: request
                .overrides
                .iter()
                .map(|set| (set.path().to_string(), set.value().to_string()))
                .collect(),
            labels: request
                .labels
                .iter()
                .map(|label| (label.key().to_string(), label.value().to_string()))
                .collect(),
            state_dir: request.state_dir.clone(),
            oneharness_bin: request.oneharness_bin.clone(),
            run_id: run_id.to_string(),
            member: member.to_string(),
            continues: request.continues.as_ref().map(|continues| {
                (
                    continues.run.as_str().to_string(),
                    continues.compact_above_tokens,
                )
            }),
        }
    }
}

/// The program a hosted member is started as: the one [`BIN_ENV`] names, else
/// this process when it is `oneagentgraph` itself, else `oneagentgraph` on
/// `PATH`.
fn program() -> std::ffi::OsString {
    if let Some(named) = std::env::var_os(BIN_ENV).filter(|named| !named.is_empty()) {
        return named;
    }
    std::env::current_exe()
        .ok()
        .filter(|exe| exe.file_stem().is_some_and(|stem| stem == "oneagentgraph"))
        .map_or_else(|| "oneagentgraph".into(), PathBuf::into_os_string)
}

/// A hosted member that ended without saying how: its process's exit is the
/// whole of what is known, and all of it is a classification.
fn ended(status: Option<std::process::ExitStatus>) -> Outcome {
    let code = status.and_then(|status| status.code());
    let disposition = match (status, code) {
        (Some(_), None) => Disposition::Signaled,
        _ => Disposition::Exited,
    };
    Outcome::Died(Death {
        rule: Rule::Signalled,
        payload: MemberDied {
            domain: None,
            rule: Rule::Signalled.as_str().into(),
            cause: Cause::from(disposition),
            detail: String::new(),
            truncated: false,
            exit_code: code,
            disposition: Some(disposition),
            stderr_tail: None,
            candidates: Vec::new(),
        },
    })
}

/// How a hosted member's run came out, read off the line it printed.
fn outcome_of(line: &Value) -> Option<Outcome> {
    let said = line.get(OUTCOME_KEY)?;
    Some(match said.get("outcome").and_then(Value::as_str)? {
        "settled" => Outcome::Settled,
        "incomplete" => Outcome::Incomplete,
        "died" => Outcome::Died(Death {
            rule: Rule::named(said.get("rule").and_then(Value::as_str)?)?,
            payload: serde_json::from_value(said.get("died")?.clone()).ok()?,
        }),
        _ => Outcome::Unstartable(crate::sealed::UNSTARTABLE.to_string()),
    })
}

/// The line a hosted member prints for `outcome`.
fn outcome_line(outcome: &Outcome) -> String {
    let said = match outcome {
        Outcome::Settled => serde_json::json!({"outcome": "settled"}),
        Outcome::Incomplete => serde_json::json!({"outcome": "incomplete"}),
        Outcome::Died(death) => serde_json::json!({
            "outcome": "died",
            "rule": death.rule.as_str(),
            "died": death.payload,
        }),
        Outcome::Unstartable(_) => serde_json::json!({"outcome": "unstartable"}),
    };
    serde_json::json!({ OUTCOME_KEY: said }).to_string()
}

/// Run the sealed member whose state directory is `state` in a process of its
/// own, publishing what it publishes through `emitter`.
///
/// The child's standard error is captured and kept in the domain, never
/// forwarded: it is a child's output like any other.
pub(crate) fn run(seal: &Seal, spec: &Spec, emitter: &Emitter) -> Outcome {
    let unstartable = |why: &str| {
        let died = crate::member::unstartable(why);
        emitter.emit(EventKind::MemberDied, crate::member::as_payload(&died));
        seal.keep("unstartable", &Value::String(why.to_string()));
        Outcome::Unstartable(crate::sealed::UNSTARTABLE.to_string())
    };
    let spec_path = seal.scratch().join(SPEC_FILE);
    let written = serde_json::to_vec(spec)
        .map_err(|err| err.to_string())
        .and_then(|bytes| std::fs::write(&spec_path, bytes).map_err(|err| err.to_string()));
    if let Err(why) = written {
        return unstartable(&format!("cannot write the hosted member's spec: {why}"));
    }
    let mut child = match Command::new(program())
        .arg(VERB)
        .arg(&spec_path)
        .envs(seal.child_env())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => return unstartable(&format!("cannot start the hosted member: {err}")),
    };
    let stderr = child.stderr.take().map(|mut pipe| {
        std::thread::Builder::new().spawn(move || {
            let mut said = Vec::new();
            let _ = pipe.read_to_end(&mut said);
            said
        })
    });
    let mut outcome = None;
    if let Some(stdout) = child.stdout.take() {
        for line in std::io::BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
        {
            let Ok(read) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if let Some(said) = outcome_of(&read) {
                outcome = Some(said);
                continue;
            }
            relay(&read, emitter);
        }
    }
    let status = child.wait().ok();
    if let Some(Ok(reader)) = stderr {
        let said = reader.join().unwrap_or_default();
        if !said.is_empty() {
            seal.keep(
                "host-stderr",
                &Value::String(String::from_utf8_lossy(&said).into_owned()),
            );
        }
    }
    outcome.unwrap_or_else(|| {
        let died = ended(status);
        if let Outcome::Died(death) = &died {
            emitter.emit(
                EventKind::MemberDied,
                crate::member::as_payload(&death.payload),
            );
        }
        died
    })
}

/// Publish one envelope a hosted member printed, under this process's own
/// stream and through its own emitter's rule.
fn relay(envelope: &Value, emitter: &Emitter) {
    let Some(kind) = envelope
        .get("kind")
        .and_then(Value::as_str)
        .and_then(EventKind::from_wire)
    else {
        return;
    };
    let payload = envelope
        .get("payload")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let artifacts: Vec<Artifact> = envelope
        .get("artifacts")
        .cloned()
        .and_then(|artifacts| serde_json::from_value(artifacts).ok())
        .unwrap_or_default();
    emitter.emit_with(kind, payload, artifacts);
}

/// The hidden `member-host` verb: run the one member `spec_path` names, inside
/// the live area this process inherited, printing its envelopes and then how it
/// came out.
///
/// # Errors
///
/// [`Error::InvalidConfig`] when the spec cannot be read, the graph no longer
/// reads as it did, or this process inherited no live area of the member's
/// domain — each a refusal before the member starts.
pub fn serve(spec_path: &Path, env: &BTreeMap<String, String>) -> Result<i32, Error> {
    let spec: Spec = std::fs::read(spec_path)
        .map_err(|err| err.to_string())
        .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|err| err.to_string()))
        .map_err(|why| {
            Error::InvalidConfig(format!("cannot read the hosted member's spec: {why}"))
        })?;
    let outcome = crate::run::host_member(&spec, env)?;
    println!("{}", outcome_line(&outcome));
    Ok(if outcome.is_success() {
        crate::error::EXIT_SUCCESS
    } else {
        crate::error::EXIT_MEMBER_FAILED
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_outcome_crosses_the_process_boundary_as_its_classification() {
        for outcome in [Outcome::Settled, Outcome::Incomplete] {
            let line: Value = serde_json::from_str(&outcome_line(&outcome)).unwrap();
            assert_eq!(outcome_of(&line), Some(outcome));
        }
        let died = ended(None);
        let line: Value = serde_json::from_str(&outcome_line(&died)).unwrap();
        assert_eq!(outcome_of(&line), Some(died));
        // Why a member could not start is prose, and prose stays in the domain.
        let line: Value =
            serde_json::from_str(&outcome_line(&Outcome::Unstartable("/root/key".into()))).unwrap();
        assert_eq!(
            outcome_of(&line),
            Some(Outcome::Unstartable(crate::sealed::UNSTARTABLE.to_string()))
        );
        assert!(!line.to_string().contains("/root/key"));
    }

    #[test]
    fn a_line_that_is_no_outcome_is_not_read_as_one() {
        assert_eq!(
            outcome_of(&serde_json::json!({"kind": "turn-started"})),
            None
        );
    }
}
