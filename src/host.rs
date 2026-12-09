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
    /// The run's `--set` overrides, each held to what a `--set` is held to.
    pub overrides: Vec<crate::run::Override>,
    /// The run's `--label`s, each held to what a `--label` is held to.
    pub labels: Vec<crate::run::Label>,
    /// The run store.
    pub state_dir: PathBuf,
    /// The `oneharness` the run names.
    pub oneharness_bin: String,
    /// The run this member belongs to.
    pub run_id: crate::run::RunId,
    /// The member to run.
    pub member: crate::run::MemberName,
    /// The earlier run a continuing run names, and its compaction threshold.
    pub continues: Option<crate::run::Continues>,
}

impl Spec {
    /// The spec of `member` of the run `request` describes.
    ///
    /// # Errors
    ///
    /// Whatever refused `member` as a member's name.
    pub(crate) fn of(
        request: &crate::run::Request,
        run_id: &crate::run::RunId,
        member: Result<crate::run::MemberName, Error>,
    ) -> Result<Self, Error> {
        Ok(Self {
            graph: request.graph.0.clone(),
            task: request.task.clone(),
            dir: request.dir.clone(),
            overrides: request.overrides.clone(),
            labels: request.labels.clone(),
            state_dir: request.state_dir.clone(),
            oneharness_bin: request.oneharness_bin.clone(),
            run_id: run_id.clone(),
            member: member?,
            continues: request.continues.clone(),
        })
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

/// How a hosted member's run came out, as the one line it prints says it: a
/// closed set, so a line naming anything else is no outcome at all and the
/// member is answered for by how its process ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "lowercase", deny_unknown_fields)]
enum Said {
    Settled,
    Incomplete,
    Died {
        /// The death's payload, already its outward shape. The rule that fired
        /// is the one it names: said once, so it cannot be said two ways.
        died: MemberDied,
    },
    Unstartable,
}

/// The line a hosted member prints for how it came out, and nothing else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OutcomeLine {
    #[serde(rename = "oneagentgraph-member-outcome")]
    said: Said,
}

/// How a hosted member's run came out, read off the line it printed.
///
/// Tested in-process rather than by a journey: the real `member-host` never
/// prints a line this build cannot read as an outcome, so a journey reaching
/// the refusal would have to replace the binary under test with a script that
/// forges the protocol — faking a seam other than the harness, at a hosted run
/// per case. The test
/// `a_line_that_is_no_outcome_this_build_knows_is_not_read_as_one` proves it
/// instead, and the hosted journeys in `tests/e2e/sealed.rs` prove every line
/// the real host prints.
fn outcome_of(line: &str) -> Option<Outcome> {
    let OutcomeLine { said } = serde_json::from_str(line).ok()?;
    Some(match said {
        Said::Settled => Outcome::Settled,
        Said::Incomplete => Outcome::Incomplete,
        Said::Died { died } => Outcome::Died(Death {
            rule: Rule::named(&died.rule)?,
            payload: died,
        }),
        Said::Unstartable => Outcome::Unstartable(crate::sealed::UNSTARTABLE.to_string()),
    })
}

/// The line a hosted member prints for `outcome`.
fn outcome_line(outcome: &Outcome) -> String {
    let said = match outcome {
        Outcome::Settled => Said::Settled,
        Outcome::Incomplete => Said::Incomplete,
        Outcome::Died(death) => Said::Died {
            died: death.payload.clone(),
        },
        Outcome::Unstartable(_) => Said::Unstartable,
    };
    serde_json::to_string(&OutcomeLine { said }).unwrap_or_default()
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
    // llmlint: ignore-block[changed_behavior_has_e2e] no graph, task or config
    // reaches this arm: it is the member's own scratch, inside a live area this
    // run opened moments ago, becoming unwritable — a host failure, and a
    // journey would have to revoke a live run's directory from under it. What
    // it decides is the safe direction, a member reported unstartable with
    // nothing started. Its sibling, a process that cannot be started, is driven
    // by `tests/e2e/sealed.rs`.
    if let Err(why) = written {
        return unstartable(&format!("cannot write the hosted member's spec: {why}"));
    }
    // llmlint: ignore-end[changed_behavior_has_e2e]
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
            if let Some(said) = outcome_of(&line) {
                outcome = Some(said);
                continue;
            }
            relay(&line, spec.member.as_str(), emitter);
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
    believed(outcome, status.and_then(|status| status.code())).unwrap_or_else(|| {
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

/// The outcome a hosted member's process said, when how it ended agrees: a
/// member that settled exits zero, and any other outcome exits with the code a
/// failed member's process does. A line saying one thing from a process that
/// ended another way is answered for by the exit, so this is `None`.
///
/// Tested in-process rather than by a journey: the real `member-host` never
/// says an outcome its own exit contradicts, so a journey reaching `None` here
/// would have to replace the binary under test with a script that forges the
/// protocol — faking a seam other than the harness, at a hosted run per case.
/// The test `an_outcome_is_believed_only_beside_the_exit_it_has` proves it
/// instead, and the hosted journeys in `tests/e2e/sealed.rs` prove each
/// agreeing outcome and a crash that says none.
fn believed(said: Option<Outcome>, code: Option<i32>) -> Option<Outcome> {
    said.filter(|outcome| {
        if outcome.is_success() {
            code == Some(crate::error::EXIT_SUCCESS)
        } else {
            code == Some(crate::error::EXIT_MEMBER_FAILED)
        }
    })
}

/// Publish one envelope a hosted member printed, under this process's own
/// stream and through its own emitter's rule.
///
/// What a child prints is input like any other. A line is published only when
/// it reads as an envelope of the stack's shape, names a kind this build
/// publishes for a **member** — the graph's own two kinds are the parent's to
/// say, never a member's — is labelled for the member this process was started
/// for, and carries a payload that reads as the type its kind declares. Anything else is dropped. What survives is then held to
/// [`crate::sealed::outward`] by the emitter it is published through, which
/// keeps only the fields that kind names.
///
/// Tested in-process rather than by a journey: the real `member-host` never
/// prints a graph kind, another member's envelope or a payload not of its
/// kind, so a journey reaching those refusals would have to replace the binary
/// under test with a script that forges them — faking a seam other than the
/// harness, at a hosted run per case. The test
/// `only_the_hosted_members_own_envelopes_are_relayed` proves them instead, and
/// the hosted journeys in `tests/e2e/sealed.rs` prove what the real host's
/// envelopes become.
fn relay(line: &str, member: &str, emitter: &Emitter) {
    let Ok(envelope) = serde_json::from_str::<crate::event::Envelope>(line) else {
        return;
    };
    let Some(kind) = EventKind::from_wire(envelope.kind.as_str()) else {
        return;
    };
    if matches!(kind, EventKind::GraphStarted | EventKind::GraphSettled)
        || envelope.labels.member.as_deref() != Some(member)
        || !crate::event::payload_reads(kind, &envelope.payload)
    {
        return;
    }
    let artifacts: Vec<Artifact> = envelope.artifacts;
    emitter.emit_with(kind, envelope.payload, artifacts);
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
            assert_eq!(outcome_of(&outcome_line(&outcome)), Some(outcome));
        }
        let died = ended(None);
        assert_eq!(outcome_of(&outcome_line(&died)), Some(died));
        // Why a member could not start is prose, and prose stays in the domain.
        let line = outcome_line(&Outcome::Unstartable("/root/key".into()));
        assert_eq!(
            outcome_of(&line),
            Some(Outcome::Unstartable(crate::sealed::UNSTARTABLE.to_string()))
        );
        assert!(!line.contains("/root/key"));
    }

    #[test]
    fn a_line_that_is_no_outcome_this_build_knows_is_not_read_as_one() {
        for line in [
            r#"{"kind": "turn-started"}"#,
            r#"{"oneagentgraph-member-outcome": {"outcome": "triumphant"}}"#,
            r#"{"oneagentgraph-member-outcome": {"outcome": "died", "died": {"rule": "no-such-rule", "cause": "other", "detail": ""}}}"#,
            "not json",
        ] {
            assert_eq!(outcome_of(line), None, "{line}");
        }
    }

    /// A process's word on how its member came out stands only beside the exit
    /// that outcome has.
    #[test]
    fn an_outcome_is_believed_only_beside_the_exit_it_has() {
        let success = Some(crate::error::EXIT_SUCCESS);
        let failed = Some(crate::error::EXIT_MEMBER_FAILED);
        assert_eq!(
            believed(Some(Outcome::Settled), success),
            Some(Outcome::Settled)
        );
        assert_eq!(believed(Some(Outcome::Settled), Some(7)), None);
        assert_eq!(believed(Some(Outcome::Settled), failed), None);
        assert_eq!(
            believed(Some(Outcome::Incomplete), failed),
            Some(Outcome::Incomplete)
        );
        assert_eq!(believed(Some(Outcome::Incomplete), success), None);
        assert_eq!(believed(Some(Outcome::Incomplete), None), None);
        assert_eq!(believed(None, success), None);
    }

    /// Only an envelope of a member kind, labelled for the hosted member, is
    /// published, and as its sealed shape; a graph kind, another member's
    /// envelope, a payload that is not its kind's and a line that is no envelope
    /// are dropped.
    #[test]
    fn only_the_hosted_members_own_envelopes_are_relayed() {
        use std::sync::{Arc, Mutex};
        #[derive(Clone, Default)]
        struct Recorder(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Recorder {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().expect("recorder").extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let child = Recorder::default();
        let printed = Emitter::new("run-1", Box::new(child.clone()));
        let labelled =
            |member: &str| printed.with_labels(crate::member::labels("run-1", member, None));
        labelled("two").emit(EventKind::MemberHeartbeat, serde_json::Map::new());
        labelled("other").emit(EventKind::MemberHeartbeat, serde_json::Map::new());
        labelled("two").emit(EventKind::GraphSettled, serde_json::Map::new());
        // A turn's opening whose turn is no number reads as no opening at all.
        labelled("two").emit(
            EventKind::TurnStarted,
            serde_json::json!({"turn": "invalid", "role": "assistant", "started_at": "t"})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        );
        let words = "words that stay in the domain";
        labelled("other").emit(
            EventKind::TurnMessage,
            serde_json::json!({"turn": 1, "role": "assistant", "text": words})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        );
        labelled("two").emit(
            EventKind::TurnMessage,
            serde_json::json!({"turn": 1, "role": "assistant", "text": words})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        );
        let lines = String::from_utf8(child.0.lock().expect("recorder").clone()).expect("utf-8");

        let parent = Recorder::default();
        let acme = crate::config::DomainName::try_from("acme".to_string()).expect("a name");
        let emitter = Emitter::new("run-1", Box::new(parent.clone())).sealed_in(&acme);
        for line in lines.lines().chain(["not an envelope", "{}"]) {
            relay(line, "two", &emitter);
        }
        let relayed = String::from_utf8(parent.0.lock().expect("recorder").clone()).expect("utf-8");
        let kinds: Vec<Value> = relayed
            .lines()
            .map(|line| serde_json::from_str(line).expect("an envelope"))
            .collect();
        assert_eq!(kinds.len(), 2, "{relayed}");
        assert_eq!(kinds[0]["kind"], "member-heartbeat");
        assert_eq!(kinds[0]["payload"]["domain"], "acme");
        assert_eq!(kinds[1]["kind"], "turn-message");
        assert_eq!(
            kinds[1]["payload"],
            serde_json::json!({
                "turn": 1, "role": "assistant", "text": "",
                "chars": words.chars().count(), "domain": "acme",
            })
        );
        assert!(!relayed.contains(words), "{relayed}");
    }
}
