//! How a continuing run's two-party member starts its agent side.
//!
//! A run given [`crate::run::Continues`] looks, for each two-party member, for
//! the conversation its namesake's agent side held in the earlier run, and
//! decides — once, before that member's first turn — whether to continue it,
//! compact it first, or start fresh. Every outcome is published as one
//! [`ConversationContinued`], so a fresh start is never mistaken for a
//! continued one.
//!
//! **Nothing here derives a session name.** The earlier address is the one
//! onejudge *reported* in that run's `Report.control` — its `session`,
//! `session_dir` and `cwd` — which [`crate::judge`] wrote into the member's
//! control record, read back here through [`crate::control::record`]. A
//! continued member names that session as onejudge's `agent_session:`, which
//! threads its worker turns under it, so the harness resumes that conversation.
//!
//! # Why the two verbs are processes
//!
//! `oneharness session context` and `oneharness compact` are run through the
//! run's own `oneharness_bin` rather than called in-process. The core this crate
//! links moves in lockstep with onejudge's (`Cargo.toml`) and predates
//! `session_context`, and the conversation being read was threaded by that same
//! CLI — both sides of a two-party member run in it (`src/judge.rs`'s spawn
//! hook) — so the binary that wrote the session record and resolved its store is
//! the one that reads it back. Each is spawned into the member's own process
//! group, so a cancel reaps a compaction exactly as it reaps a turn.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde::Deserialize;

use crate::event::{ConversationContinued, COMPACTED, CONTINUED, FRESH};
use crate::run::{MemberName, RunId, MEMBERS_DIR};

/// What one two-party member of a continuing run continues from, attached to
/// its launch by [`crate::run`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Continuation {
    /// The member this is for, which is also its namesake's name in the
    /// earlier run — and a path component of that run's member scratch.
    pub member: MemberName,
    /// The earlier run, as the request named it.
    pub from_run: RunId,
    /// The run state directory both runs live under.
    pub state_dir: PathBuf,
    /// The context size above which the earlier conversation is compacted
    /// first; `None` compacts nothing.
    pub compact_above_tokens: Option<u64>,
    /// The `oneharness` binary the run's sides run in, which reads the earlier
    /// conversation back.
    pub oneharness_bin: String,
}

/// Where a member works this run, and the oneharness config its agent side
/// runs under.
#[derive(Debug, Clone, Copy)]
pub struct Member<'a> {
    /// The directory this run's agent side works in.
    pub worktree: &'a Path,
    /// The agent side's resolved oneharness config.
    pub agent_config: &'a Path,
}

/// How a member's agent side starts — each outcome carrying exactly what it
/// reports, so the session continued and the status published cannot disagree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// A new conversation, as a run with nothing to continue starts.
    Fresh {
        /// Why the earlier conversation is not continued.
        reason: String,
        /// The earlier conversation's size, when one was read.
        context_tokens: Option<u64>,
    },
    /// The earlier conversation, as it was.
    Continued {
        /// The recorded session the agent side's turns are threaded under.
        session: String,
        /// Its size, when oneharness could read it.
        context_tokens: Option<u64>,
        /// What is not known about it, when something is not.
        reason: Option<String>,
    },
    /// The earlier conversation, compacted first.
    Compacted {
        /// The recorded session, rebound to the compacted conversation.
        session: String,
        /// Its size before the compaction.
        context_tokens: u64,
        /// Its size after, when the harness reported one.
        context_tokens_after: Option<u64>,
    },
}

impl Outcome {
    /// A fresh start for `reason`, having read no size.
    #[must_use]
    pub fn fresh(reason: String) -> Self {
        Self::Fresh {
            reason,
            context_tokens: None,
        }
    }

    /// The recorded session this outcome continues, if it continues one.
    #[must_use]
    pub fn session(&self) -> Option<&str> {
        match self {
            Self::Fresh { .. } => None,
            Self::Continued { session, .. } | Self::Compacted { session, .. } => Some(session),
        }
    }

    /// The earlier conversation's size before anything was done to it, when
    /// one was read.
    #[must_use]
    pub fn context_tokens(&self) -> Option<u64> {
        match self {
            Self::Fresh { context_tokens, .. } | Self::Continued { context_tokens, .. } => {
                *context_tokens
            }
            Self::Compacted { context_tokens, .. } => Some(*context_tokens),
        }
    }

    /// What `continuation`'s member publishes about this outcome.
    #[must_use]
    pub fn event(&self, continuation: &Continuation) -> ConversationContinued {
        let (status, reason, context_tokens_after) = match self {
            Self::Fresh { reason, .. } => (FRESH, Some(reason.clone()), None),
            Self::Continued { reason, .. } => (CONTINUED, reason.clone(), None),
            Self::Compacted {
                context_tokens_after,
                ..
            } => (COMPACTED, None, *context_tokens_after),
        };
        ConversationContinued {
            member: continuation.member.to_string(),
            from_run: continuation.from_run.clone(),
            status: status.to_string(),
            reason,
            context_tokens: self.context_tokens(),
            context_tokens_after,
            truncated: false,
        }
    }
}

/// Decide how `member`'s agent side starts, spawning any `oneharness` call
/// into `group`.
///
/// Never an error: every way the earlier conversation cannot be read or
/// compacted is a [`Outcome::Fresh`] start carrying the reason, because a
/// member working in a new conversation is a member that still does its job.
#[must_use]
pub fn decide(
    continuation: &Continuation,
    member: Member<'_>,
    group: &crate::scratch::Group,
) -> Outcome {
    Decider {
        continuation,
        member,
        group,
    }
    .outcome()
}

/// Everything one decision reads, so each step is a method rather than a
/// function of five arguments.
struct Decider<'a> {
    continuation: &'a Continuation,
    member: Member<'a>,
    group: &'a crate::scratch::Group,
}

impl Decider<'_> {
    fn outcome(&self) -> Outcome {
        let address = match self.earlier_address() {
            Ok(address) => address,
            Err(reason) => return Outcome::fresh(reason),
        };
        let context = match self.session_context(&address) {
            Ok(context) => context,
            Err(reason) => return Outcome::fresh(reason),
        };
        if context.status == ContextStatus::NotResumable {
            return Outcome::fresh(context.reason.unwrap_or_else(|| {
                "oneharness answered that the earlier conversation cannot be resumed".to_string()
            }));
        }
        let Some(tokens) = context.context_tokens else {
            // A size nobody could read is never compacted: compacting is a paid
            // turn, and the threshold is a statement about a known size.
            return Outcome::Continued {
                session: address.session,
                context_tokens: None,
                reason: Some(format!(
                    "the earlier conversation's context size could not be read: {}",
                    context
                        .reason
                        .as_deref()
                        .unwrap_or("oneharness named no reason")
                )),
            };
        };
        match self.continuation.compact_above_tokens {
            Some(threshold) if tokens > threshold => match self.compact(&address) {
                Ok(after) => Outcome::Compacted {
                    session: address.session,
                    context_tokens: tokens,
                    context_tokens_after: after,
                },
                // An oversized conversation resumed uncompacted risks failing
                // the turn on context size, so a failed compaction starts fresh.
                Err(why) => Outcome::Fresh {
                    reason: format!("compacting the earlier conversation failed: {why}"),
                    context_tokens: Some(tokens),
                },
            },
            _ => Outcome::Continued {
                session: address.session,
                context_tokens: Some(tokens),
                reason: None,
            },
        }
    }

    /// The worker address the earlier run recorded for this member's namesake,
    /// or why there is none to continue.
    fn earlier_address(&self) -> Result<crate::control::Address, String> {
        let run = &self.continuation.from_run;
        let name = self.continuation.member.as_str();
        let record = crate::history::show(&self.continuation.state_dir, run.as_str())
            .map_err(|err| format!("the earlier run has no readable record: {err}"))?;
        if !record
            .declared_members
            .iter()
            .any(|declared| declared == name)
        {
            return Err(format!("run {run} has no member named {name}"));
        }
        let scratch = self
            .continuation
            .state_dir
            .join(run)
            .join(MEMBERS_DIR)
            .join(name);
        let turn = crate::control::read(&scratch).map_err(|why| {
            format!("run {run} kept no control record for {name} that this run can read: {why}")
        })?;
        let address = match turn {
            crate::control::Turn::Open { address } => address,
            crate::control::Turn::Unavailable { reason } => {
                return Err(format!(
                    "run {run} recorded that {name}'s turn control was unavailable: {reason}"
                ));
            }
        };
        if !same_directory(&address.cwd, self.member.worktree) {
            return Err(format!(
                "the earlier conversation was filed under {}, and this run works in {}; a \
                 conversation is continued only from the directory it was filed under",
                address.cwd.display(),
                self.member.worktree.display()
            ));
        }
        Ok(address)
    }

    /// `oneharness session context` over the earlier address.
    fn session_context(&self, address: &crate::control::Address) -> Result<SessionContext, String> {
        let output = self.oneharness(&["session", "context"], address)?;
        if !output.status.success() {
            return Err(format!(
                "`oneharness session context` {}: {}",
                exit_status(&output),
                stderr(&output)
            ));
        }
        serde_json::from_slice(&output.stdout).map_err(|err| {
            format!("`oneharness session context` answered something that is not a session context ({err})")
        })
    }

    /// `oneharness compact` over the earlier address, answering the context
    /// size after it, or why it did not complete.
    fn compact(&self, address: &crate::control::Address) -> Result<Option<u64>, String> {
        let output = self.oneharness(&["compact"], address)?;
        // The report first, whatever the exit code: a compaction that did not
        // complete exits 1 *with* the document saying why, and that reason is
        // better than the bare status.
        match serde_json::from_slice::<CompactOutcome>(&output.stdout) {
            Ok(outcome)
                if outcome.status == CompactStatus::Completed && output.status.success() =>
            {
                Ok(outcome.context_tokens_after)
            }
            Ok(outcome) => Err(format!(
                "oneharness reported it {} ({})",
                outcome.status,
                outcome.error.unwrap_or_else(|| format!(
                    "{}; {}",
                    exit_status(&output),
                    stderr(&output)
                ))
            )),
            Err(_) if !output.status.success() => Err(format!(
                "`oneharness compact` {}: {}",
                exit_status(&output),
                stderr(&output)
            )),
            Err(err) => Err(format!(
                "`oneharness compact` answered something that is not a compaction report ({err})"
            )),
        }
    }

    /// Run one `oneharness` verb over `address`, in the member's group.
    fn oneharness(
        &self,
        verb: &[&str],
        address: &crate::control::Address,
    ) -> Result<Output, String> {
        let bin = &self.continuation.oneharness_bin;
        let mut command = Command::new(bin);
        command
            .args(verb)
            .arg("--session")
            .arg(&address.session)
            .arg("--cwd")
            .arg(self.member.worktree);
        if let Some(store) = &address.session_dir {
            command.arg("--session-dir").arg(store);
        }
        command
            .arg("--config")
            .arg(self.member.agent_config)
            .args(["--format", "json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let verb = verb.join(" ");
        self.group
            .spawn(&mut command)
            .and_then(std::process::Child::wait_with_output)
            .map_err(|err| format!("cannot run `{bin} {verb}`: {err}"))
    }
}

/// Whether two spellings name one directory: equal as written, or equal once
/// both resolve — the earlier run's `cwd` is oneharness's spelling of it.
fn same_directory(recorded: &Path, current: &Path) -> bool {
    recorded == current
        || matches!(
            (recorded.canonicalize(), current.canonicalize()),
            (Ok(a), Ok(b)) if a == b
        )
}

fn exit_status(output: &Output) -> String {
    match output.status.code() {
        Some(code) => format!("exited {code}"),
        None => format!("ended without an exit code ({})", output.status),
    }
}

fn stderr(output: &Output) -> String {
    match String::from_utf8_lossy(&output.stderr).trim() {
        "" => "its standard error was empty".to_string(),
        said => said.to_string(),
    }
}

/// The part of `oneharness session context --format json`'s answer this reads.
///
/// oneharness's `SessionContext` (core 0.35), restated because the core this
/// crate links predates it — see the module docs. It is held to the producer by
/// the journeys in `tests/e2e/continues.rs`, which parse the answer of the
/// `oneharness` binary the justfile pins, both statuses included.
#[derive(Debug, Deserialize)]
struct SessionContext {
    status: ContextStatus,
    #[serde(default)]
    context_tokens: Option<u64>,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum ContextStatus {
    Resumable,
    NotResumable,
}

/// The part of `oneharness compact --format json`'s report this reads —
/// restated, and held to its producer, on [`SessionContext`]'s terms.
#[derive(Debug, Deserialize)]
struct CompactOutcome {
    status: CompactStatus,
    #[serde(default)]
    context_tokens_after: Option<u64>,
    #[serde(default)]
    error: Option<String>,
}

/// How a compaction ended: the one outcome this decides on, or any other in
/// oneharness's own word.
///
/// Not an enum of the producer's four: `completed` is the spelling the
/// journeys read off the pinned binary, and every other status is quoted back
/// as oneharness wrote it, so no spelling here can drift from one nothing
/// exercises.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(from = "String")]
enum CompactStatus {
    /// The compaction completed and the session names the compacted fork.
    Completed,
    /// Any other outcome, which leaves the session as it was.
    Other(String),
}

impl From<String> for CompactStatus {
    fn from(status: String) -> Self {
        if status == "completed" {
            Self::Completed
        } else {
            Self::Other(status)
        }
    }
}

impl std::fmt::Display for CompactStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Completed => f.write_str("completed"),
            Self::Other(status) => f.write_str(status),
        }
    }
}

/// Name `session` as the agent side's `agent_session:` in the member's
/// effective onejudge config, so onejudge threads its worker turns under it.
///
/// # Errors
///
/// Why the config could not be read, parsed or rewritten.
pub fn name_agent_session(config: &Path, session: &str) -> Result<(), String> {
    let text = std::fs::read_to_string(config)
        .map_err(|err| format!("cannot read {}: {err}", config.display()))?;
    let mut document: serde_json::Map<String, serde_json::Value> = crate::yaml::from_str(&text)
        .map_err(|err| format!("{} is not a mapping: {err}", config.display()))?;
    document.insert(
        AGENT_SESSION_KEY.to_string(),
        serde_json::Value::String(session.to_string()),
    );
    let rendered = crate::yaml::to_string(&document)
        .map_err(|err| format!("cannot render {}: {err}", config.display()))?;
    std::fs::write(config, rendered)
        .map_err(|err| format!("cannot write {}: {err}", config.display()))
}

/// onejudge's config key naming the session the agent side's turns are threaded
/// under, in place of the one it derives from `session:`.
pub const AGENT_SESSION_KEY: &str = "agent_session";
