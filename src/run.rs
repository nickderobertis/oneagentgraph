//! Running a whole graph: dependency order, cron members, and one merged stream.
//!
//! `docs/contract.md` fixes what a run is worth at the end: "Exit 0 = every
//! member settled successfully; 1 = a member failed or died (the stream says
//! which and why); 2 = invalid config." So a run's job is to produce the stream
//! and reduce it to one of those three.
//!
//! Ordering is the graph's own: `deps` names the members whose settle precedes
//! this member's first run, and everything with no unsettled dependency runs
//! concurrently. A cron member is one whose schedule fires it again after each
//! settle, and `trigger` is how an operator moves that clock from outside the
//! run.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::clock::unix_millis;
use crate::config::{GraphConfig, Member, TaskText};
use crate::error::{Error, EXIT_INVALID_CONFIG, EXIT_MEMBER_FAILED, EXIT_SUCCESS};
use crate::event::{Emitter, EventKind, MemberStarted};
use crate::invoke::{self, Context, Invocation};
use crate::member::{self, Bounds, Outcome};
use crate::resolve::{ResolvedRef, Resolver};
use crate::scratch::Owned;

/// The control files a run watches for `trigger` and `cancel`.
///
/// A signal is a file rather than a socket because the two commands are the
/// contract's whole out-of-band surface, a run may be detached from any
/// terminal, and a file in the run's own directory is something an operator can
/// see, script, and clean up.
pub const SIGNAL_DIR: &str = "signals";

/// The file the run itself leaves in [`SIGNAL_DIR`] the moment its last
/// foreground member finishes — the quiescence boundary, made visible.
///
/// The one signal the run writes rather than an operator: a paced two-party
/// member's hold between turns runs on the engine's own thread, inside the
/// observation sink, where the count of unfinished foreground members is not
/// reachable — and everything else that ends such a hold is a file in this
/// directory, read from the member's scratch. So this is one too. A
/// background paced member reads it at its next hold and ends its conversation
/// there rather than opening another turn; a clock and a chain read the count.
pub const QUIESCENT_FILE: &str = "quiescent";

/// The file `cancel --mode stop|kill` leaves in [`SIGNAL_DIR`] for the whole
/// run; `<member>.stop` addresses one member.
pub(crate) const STOP_FILE: &str = "stop";

/// The file `cancel --mode finish` leaves in [`SIGNAL_DIR`] for the whole run;
/// `<member>.finish` addresses one member. Read where a turn closes and never
/// by a watchdog, so a member asked to finish is never condemned for it.
pub(crate) const FINISH_FILE: &str = "finish";

/// Whether the member whose scratch is `scratch` — `<run>/members/<name>` — has
/// been asked to finish, by the whole run's [`FINISH_FILE`] or its own.
pub(crate) fn finish_requested(scratch: &Path) -> bool {
    let (Some(name), Some(root)) = (scratch.file_name(), scratch.parent().and_then(Path::parent))
    else {
        return false;
    };
    let signals = root.join(SIGNAL_DIR);
    signals.join(FINISH_FILE).exists()
        || signals
            .join(format!("{}.{FINISH_FILE}", name.to_string_lossy()))
            .exists()
}

/// Where a run's merged NDJSON is always written, whatever `--output` renders.
pub const EVENTS_FILE: &str = "events.jsonl";

/// The directory a run gives each member for its own scratch, inside the run's.
///
/// One name for every part of this crate that reaches a member's scratch — the
/// run that creates it, the reaper that walks it, and the interrupt that reads
/// an address out of it — so a rename cannot leave one of them looking in a
/// directory nothing writes.
pub(crate) const MEMBERS_DIR: &str = "members";

/// The run record `history` reads back.
pub const RECORD_FILE: &str = "record.json";

/// The schema version this build writes into every [`Record`].
///
/// A run record outlives the binary that wrote it — `history` is expected to read
/// runs from months ago — so the shape needs a number a reader can branch on
/// rather than a guess from which keys happen to be present.
///
/// * **1** — the original shape, written without this field at all.
/// * **2** — adds `declared_members`, the graph's member list, so `trigger`
///   and `cancel` can tell a member of the run from a typo while
///   it is still in flight.
/// * **3** — records `skipped (...)` when unsuccessful dependencies prevent a
///   member from starting.
///
/// A record with no version reads as 1, and every field added since is optional
/// and omitted when empty, so a 1 still reads exactly as it did. A version
/// *above* this one is refused by name instead of parsed: those records were
/// written by a build that knew something this one does not, and `deny_unknown_fields`
/// would otherwise reject them with a message about a key rather than a version.
pub const RECORD_SCHEMA_VERSION: u32 = 3;

/// The version a record that names none was written under.
fn unversioned_record() -> u32 {
    1
}

/// How often a run notices a `trigger` signal, and re-checks a schedule's
/// clock.
const TICK: Duration = Duration::from_millis(100);

/// One run, as `history` keeps it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    /// The shape this record was written under — see [`RECORD_SCHEMA_VERSION`].
    ///
    /// Defaulted rather than required, because a record from before the field
    /// existed is a version 1 record and still has to read.
    #[serde(default = "unversioned_record")]
    pub schema_version: u32,
    /// The run's id.
    pub run_id: RunId,
    /// The graph it ran.
    pub graph: String,
    /// The graph's own name.
    pub name: String,
    /// When it started, as milliseconds since the Unix epoch.
    pub started_ms: u64,
    /// When it finished, absent while it is still running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_ms: Option<u64>,
    /// The process exit code the contract assigns this run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// What became of each member, by name.
    #[serde(default)]
    pub members: BTreeMap<String, MemberOutcome>,
    /// Every member the graph declared, written before any of them runs.
    ///
    /// `members` above fills in as members *settle*, so for the whole of a live
    /// run it is empty — and that is exactly when `trigger` and `cancel` are
    /// used. Without this, those verbs had nothing to check a member
    /// name against while the run was in flight, and answered a typo with a
    /// signal file nothing would ever read and an exit 0.
    ///
    /// Optional and omitted when empty, so a record written before this field
    /// existed still reads, and the verbs fall back to `members` for one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub declared_members: Vec<String>,
    /// Every config ref the run read, content-addressed, so replay and audit
    /// never depend on a URL staying stable.
    #[serde(default)]
    pub refs: Vec<ResolvedRef>,
    /// Where the run's merged NDJSON is.
    ///
    /// Reported, never followed. A run always writes its stream to
    /// [`EVENTS_FILE`] inside its own directory, so every reader in this crate
    /// derives that location from the run's id instead — this field is here so a
    /// consumer of the record, or of the `--detach` answer, is told the path
    /// without having to know how one is composed. Nothing branches on it, and
    /// no path this process reads or writes is built from it, so it stays a
    /// plain `String`: a validated path type would promise a guarantee about a
    /// value this crate never acts on.
    pub events_path: String,
}

impl Record {
    /// Refuse a member this run does not have, naming the ones it does.
    ///
    /// The names come from [`Record::declared_members`], written into the record
    /// before anything launches, because [`Record::members`] fills in only as
    /// members *settle* — so during a live run, which is when a member is
    /// addressed from outside, it is empty. A record from before that field
    /// existed falls back to the outcomes, and one that carries neither is not
    /// second-guessed: refusing then would refuse a member that is really there.
    ///
    /// Public because it is the one check every out-of-band route shares.
    /// [`signal`] and [`crate::control::interrupt`] make it themselves, and
    /// `cancel` — whose released signature takes a resolved run directory rather
    /// than a record — leaves it to its caller, so the `oneagentgraph cancel`
    /// verb makes it through this method rather than through a second copy of
    /// the rule.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidConfig`] naming the members this run does have.
    pub fn require_member(&self, member: &str) -> Result<(), Error> {
        let mut known: Vec<&str> = self.declared_members.iter().map(String::as_str).collect();
        if known.is_empty() {
            known = self.members.keys().map(String::as_str).collect();
        }
        if known.is_empty() || known.contains(&member) {
            return Ok(());
        }
        Err(Error::InvalidConfig(format!(
            "run {:?} has no member {member:?}; it has {}",
            self.run_id.as_str(),
            known.join(", ")
        )))
    }
}

/// What became of one member, as the run record keeps it.
///
/// A closed set rather than free-form prose: `history` and anything reading
/// `record.json` branch on it, and "incomplete" and "died" are the distinction a
/// supervisor most needs. It is written as the same one-line string it always
/// was, so the record's shape is unchanged and an existing reader still parses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum MemberOutcome {
    /// The member reached its completion bar.
    Settled,
    /// The member drove the task but did not complete it.
    Incomplete,
    /// The member died; the liveness rule that found it is named.
    Died(crate::member::Rule),
    /// The member could not be started at all.
    Unstartable(String),
    /// The member was not started because these dependencies did not succeed.
    Skipped(SkippedDeps),
}

/// The non-empty, validated dependency list carried by a skipped outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedDeps(Vec<String>);

impl SkippedDeps {
    fn new(deps: Vec<String>) -> Result<Self, String> {
        if deps.is_empty() || deps.iter().any(|dep| !crate::config::is_member_name(dep)) {
            return Err("a skipped outcome needs one or more valid dependency names".into());
        }
        Ok(Self(deps))
    }
}

impl From<MemberOutcome> for String {
    fn from(outcome: MemberOutcome) -> Self {
        match outcome {
            MemberOutcome::Settled => "settled".into(),
            MemberOutcome::Incomplete => "incomplete".into(),
            MemberOutcome::Died(rule) => format!("died ({})", rule.as_str()),
            MemberOutcome::Unstartable(reason) => format!("unstartable ({reason})"),
            MemberOutcome::Skipped(deps) => format!("skipped ({})", deps.0.join(", ")),
        }
    }
}

impl TryFrom<String> for MemberOutcome {
    type Error = String;

    fn try_from(recorded: String) -> Result<Self, String> {
        if recorded == "settled" {
            return Ok(MemberOutcome::Settled);
        }
        if recorded == "incomplete" {
            return Ok(MemberOutcome::Incomplete);
        }
        if let Some(rule) = recorded
            .strip_prefix("died (")
            .and_then(|rest| rest.strip_suffix(')'))
        {
            return crate::member::Rule::named(rule)
                .map(MemberOutcome::Died)
                .ok_or_else(|| format!("{rule:?} is not a liveness rule this build knows"));
        }
        if let Some(reason) = recorded
            .strip_prefix("unstartable (")
            .and_then(|rest| rest.strip_suffix(')'))
        {
            return Ok(MemberOutcome::Unstartable(reason.to_string()));
        }
        if let Some(deps) = recorded
            .strip_prefix("skipped (")
            .and_then(|rest| rest.strip_suffix(')'))
        {
            return SkippedDeps::new(deps.split(", ").map(str::to_string).collect())
                .map(MemberOutcome::Skipped);
        }
        Err(format!("{recorded:?} is not an outcome this build records"))
    }
}

/// What a run was asked to do.
#[derive(Debug, Clone)]
pub struct Request {
    /// The graph config, by path or URL.
    pub graph: crate::config::ConfigRef,
    /// The task prose every member that takes one is given.
    pub task: Option<String>,
    /// The directory members work in.
    pub dir: PathBuf,
    /// Extra labels stamped on every event.
    pub labels: Vec<Label>,
    /// `members.worker.agent.model=NAME`-style overrides, already parsed.
    pub overrides: Vec<Override>,
    /// Which envelopes this run puts on its merged stream, overriding the
    /// graph's own `events.filter`. `None` leaves that in force, and a graph
    /// naming none streams every envelope.
    pub filter: Option<crate::event::EventFilter>,
    /// Where run state lives.
    pub state_dir: PathBuf,
    /// The `oneharness` binary.
    pub oneharness_bin: String,
    /// An outside NDJSON event stream this run follows, by path: every envelope
    /// appended to it after graph start is matched against every `reset_on` in
    /// the graph, and none is re-emitted. `None` follows nothing, and a run's
    /// clocks still reset on its own events.
    pub follow_events: Option<PathBuf>,
    /// An earlier run whose two-party members' agent-side conversations this
    /// run's namesakes continue — see [`Continues`]. `None` starts every
    /// conversation fresh, as every run did before this field existed.
    pub continues: Option<Continues>,
}

/// What a run continues: an earlier run of this `state_dir`, by the id its
/// [`Started`] named.
///
/// The caller names no session and no directory. Each two-party member reads
/// the control record its namesake kept in that run
/// (`<state_dir>/<run>/members/<member>/control.json`), which holds the worker
/// address onejudge reported, and continues that conversation when the address
/// was filed under this run's own directory — see [`crate::continuation`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Continues {
    /// The earlier run.
    pub run: RunId,
    /// The context size above which an earlier conversation is compacted before
    /// the member's first turn. `None` compacts nothing.
    pub compact_above_tokens: Option<u64>,
}

/// A run that has started: what a caller needs to watch or cancel it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Started {
    /// The run's id.
    pub run_id: RunId,
    /// Where its merged NDJSON is being written.
    pub events_path: String,
    /// The process producing it.
    pub pid: u32,
}

/// A graph run in progress.
///
/// Obtain one with [`start`]. Envelopes are delivered in the same order and at
/// the same flush boundary as [`run`] writes them, [`Running::cancel`] performs
/// the whole-run equivalent of `oneagentgraph cancel --mode kill`, and
/// [`Running::wait`] returns the result the blocking entry point would return.
pub struct Running {
    started: Started,
    events: mpsc::Receiver<crate::event::Envelope>,
    result: mpsc::Receiver<Result<i32, Error>>,
    thread: std::thread::JoinHandle<()>,
    root: PathBuf,
}

/// How a cancellation stops what it addresses — `oneagentgraph cancel --mode`.
///
/// Exhaustive on purpose: the CLI's `--mode` value type maps onto this through
/// one exhaustive `match`, so a mode added here and not there fails to compile
/// rather than shipping a mode the command line cannot spell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelMode {
    /// Write the stop signal and let the member observe it: a two-party member
    /// is condemned where it stands, and a clock fires no further turn.
    Stop,
    /// Write the stop signal and reap the addressed process tree.
    Kill,
    /// Write the finish signal: each addressed member lets its live turn close
    /// and then ends, reported as cancelled, without opening another turn of
    /// either party. Nothing is stopped mid-turn and nothing is reaped.
    Finish,
}

/// One member of a run, addressed from outside it.
///
/// A type rather than a `&str` for the reason [`RunId`] is one: the name is
/// *joined onto the run's own directory* by everything that reaches a member out
/// of band — the signal file [`signal`] writes, the scratch tree `cancel --mode kill`
/// reaps, the `control.json` [`crate::control::interrupt`] reads an address out
/// of — so a value carrying a separator or a parent reference would write or
/// read outside that directory entirely. Parsing at the boundary is what makes
/// that unrepresentable, and the alphabet is the one a graph's own member names
/// are held to, so a name this refuses is one no graph could have declared.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct MemberName(String);

impl TryFrom<String> for MemberName {
    type Error = Error;

    fn try_from(name: String) -> Result<Self, Error> {
        Self::parse(&name)
    }
}

impl From<MemberName> for String {
    fn from(name: MemberName) -> Self {
        name.0
    }
}

impl MemberName {
    /// One `MEMBER` argument, parsed.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidConfig`] when `name` is outside that alphabet, and so
    /// could name a path outside the run's own directory.
    pub fn parse(name: &str) -> Result<Self, Error> {
        if crate::config::is_member_name(name) {
            return Ok(Self(name.to_string()));
        }
        Err(Error::InvalidConfig(format!(
            "member {name:?}: a member name is letters, digits, hyphens, and underscores — this \
             one would name a path outside the run's own directory"
        )))
    }

    /// This name as it is written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for MemberName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// The validated scope of a cancellation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelScope(Option<MemberName>);

impl CancelScope {
    /// Address the whole run.
    #[must_use]
    pub fn run() -> Self {
        Self(None)
    }

    /// Address one member by its validated name.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidConfig`] when `name` is not a safe member name.
    pub fn member(name: &str) -> Result<Self, Error> {
        Ok(Self(Some(MemberName::parse(name)?)))
    }

    fn member_name(&self) -> Option<&str> {
        self.0.as_ref().map(MemberName::as_str)
    }
}

/// The out-of-band signal the contract gives an operator over a scheduled
/// member's clock.
///
/// A closed set, because a run watches for a file named after one: a third
/// spelling would be a file nothing ever reads, and whoever wrote it would still
/// have been told it worked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    /// Fire a scheduled member now — `oneagentgraph trigger`.
    ///
    /// The only one: a clock restarts on a match of its own `reset_on`, which
    /// the document that declares the clock states, and never on a signal.
    Trigger,
}

impl Signal {
    /// The suffix a run watches for, which is also how this reads back to an
    /// operator.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Signal::Trigger => "trigger",
        }
    }
}

impl Running {
    /// The stable description of this run.
    #[must_use]
    pub fn started(&self) -> &Started {
        &self.started
    }

    /// Wait up to `timeout` for the next envelope.
    ///
    /// `Ok(None)` means the timeout elapsed. A disconnected channel means the
    /// run has stopped producing events; [`Running::wait`] still supplies its
    /// final result.
    ///
    /// # Errors
    ///
    /// [`mpsc::RecvTimeoutError::Disconnected`] when the run has stopped
    /// producing envelopes.
    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> Result<Option<crate::event::Envelope>, mpsc::RecvTimeoutError> {
        match self.events.recv_timeout(timeout) {
            Ok(envelope) => Ok(Some(envelope)),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Cancel the whole run and reap its live member process trees.
    ///
    /// This is the library form of `oneagentgraph cancel RUN --mode kill`: it writes
    /// the same stop signal and calls the same scratch-tree reaper. The return
    /// value is the number of processes signalled.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidConfig`] when the stop signal cannot be written.
    pub fn cancel(&self) -> Result<usize, Error> {
        cancel(
            &self.root,
            &self.started.run_id,
            &CancelScope::run(),
            CancelMode::Kill,
        )
    }

    /// Wait for the graph to end and return the blocking scheduler's result.
    ///
    /// # Errors
    ///
    /// The same errors as [`run`], or [`Error::InvalidConfig`] if the scheduler
    /// thread panicked before reporting its result.
    pub fn wait(self) -> Result<i32, Error> {
        let result = self.result.recv().unwrap_or_else(|_| {
            Err(Error::InvalidConfig(
                "the graph scheduler stopped without a result".into(),
            ))
        });
        let _ = self.thread.join();
        result
    }
}

/// Cancel a run, using the same signal and optional process-tree reap as the
/// CLI's `cancel` command.
///
/// `root` is the already-resolved state directory for `run_id`. `scope` selects
/// the whole run or one validated member. `mode` is the CLI's `--mode`: `Stop`
/// and `Kill` write `<root>/signals/stop` (or `<member>.stop`) and `Kill` then
/// reaps; `Finish` writes `<root>/signals/finish` (or `<member>.finish`) and
/// reaps nothing. The answer is the number of processes signalled — `0` for
/// every mode but `Kill`.
///
/// # Errors
///
/// [`Error::InvalidConfig`] when the signal cannot be written.
pub fn cancel(
    root: &Path,
    run_id: &RunId,
    scope: &CancelScope,
    mode: CancelMode,
) -> Result<usize, Error> {
    let member = scope.member_name();
    let signals = root.join(SIGNAL_DIR);
    std::fs::create_dir_all(&signals).map_err(|err| {
        Error::InvalidConfig(format!("cannot create {}: {err}", signals.display()))
    })?;
    let file = match mode {
        CancelMode::Stop | CancelMode::Kill => STOP_FILE,
        CancelMode::Finish => FINISH_FILE,
    };
    let path = match member {
        Some(member) => signals.join(format!("{member}.{file}")),
        None => signals.join(file),
    };
    std::fs::write(&path, file)
        .map_err(|err| Error::InvalidConfig(format!("cannot signal run {run_id:?}: {err}")))?;
    Ok(if mode == CancelMode::Kill {
        match member {
            Some(member) => crate::scratch::reap(&root.join(MEMBERS_DIR).join(member)),
            None => crate::scratch::reap(root),
        }
    } else {
        0
    })
}

/// Leave a run the out-of-band signal `oneagentgraph trigger` leaves.
///
/// One implementation serves that verb and a library caller, so a change
/// to where a run watches, or to what counts as a member of it, cannot land on
/// only one. The record is read for the reason the CLI reads it: a signal file
/// is *named after* a member, so a name this run never declared is a file
/// nothing will ever read — reported here rather than as a success the caller
/// goes on to act on. That check is why this takes the state directory a record
/// is found under, where [`cancel`] takes an already-resolved run directory.
///
/// The run picks the signal up on its own next tick. A member with no schedule
/// ignores it.
///
/// # Errors
///
/// [`Error::InvalidConfig`] when there is no such run, when `member` is not one
/// of its members, or when the signal cannot be written.
pub fn signal(
    state_dir: &Path,
    run_id: &RunId,
    member: &MemberName,
    kind: Signal,
) -> Result<(), Error> {
    let record = crate::history::show(state_dir, run_id.as_str())?;
    record.require_member(member.as_str())?;
    // From the run's *id*, the way `cancel` derives the same directory — not
    // from the record's `events_path`. That field is a string this crate wrote
    // into a file it later reads back, and a signal is a write: deriving a write
    // path from it would let a record place one anywhere the process can reach.
    let dir = state_dir.join(&record.run_id).join(SIGNAL_DIR);
    std::fs::create_dir_all(&dir)
        .map_err(|err| Error::InvalidConfig(format!("cannot create {}: {err}", dir.display())))?;
    let path = dir.join(format!("{member}.{}", kind.as_str()));
    std::fs::write(&path, kind.as_str())
        .map_err(|err| Error::InvalidConfig(format!("cannot write {}: {err}", path.display())))
}

/// A writer that turns the scheduler's flushed NDJSON back into typed events.
///
/// Going through [`run`] is deliberate: this adapter is only an observer of the
/// public blocking path, so there is one scheduler and one ordering decision.
struct EventWriter {
    events: mpsc::Sender<crate::event::Envelope>,
    buffered: Vec<u8>,
}

impl Write for EventWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.buffered.extend_from_slice(bytes);
        while let Some(end) = self.buffered.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.buffered.drain(..=end).collect();
            if let Ok(envelope) = serde_json::from_slice(&line[..line.len() - 1]) {
                let _ = self.events.send(envelope);
            }
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// What a caller needs to watch or cancel the run `run_id` names.
///
/// Derived from the id the scheduler minted rather than read off the stream it
/// publishes, because the stream is the one thing here a caller is entitled to
/// narrow: a filter excluding `graph-started` is a legal filter, and a handle
/// that could only be built from that envelope would refuse to describe a run
/// that had started perfectly well. Everything this returns is a fact about
/// *where* the run is, which no filter touches.
fn describe_started(run_id: RunId, state_dir: &Path) -> (Started, PathBuf) {
    let root = state_dir.join(&run_id);
    (
        Started {
            run_id,
            events_path: root.join(EVENTS_FILE).display().to_string(),
            pid: std::process::id(),
        },
        root,
    )
}

/// A run id: sortable, unique on one host, and readable in a directory listing.
///
/// A type rather than a `String` because a run id is *joined onto the state
/// directory* by every verb that reaches a run — and it arrives not only on the
/// argv but out of `record.json`, which is a file on disk this crate re-reads
/// and therefore external input like any other. Left as a `String`, a record
/// carrying `../..` in this field sends `cancel` on to create a directory and
/// write a stop signal outside the run store entirely. Parsing at the boundary
/// is what makes that unrepresentable: a value of this type is one this crate
/// could have minted, so the joins downstream need no guard of their own.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct RunId(String);

impl RunId {
    /// Mint one for `name`, sortable by `at` and unique on this host.
    #[must_use]
    pub fn mint(name: &str, at: SystemTime) -> Self {
        let slug: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        Self(format!(
            "{}-{}-{}",
            slug.trim_matches('-'),
            unix_millis(at),
            std::process::id()
        ))
    }

    /// One run id, parsed: nonempty, and drawn only from the alphabet
    /// [`RunId::mint`] writes — lowercase ASCII, digits, and `-`.
    ///
    /// That alphabet, and deliberately not `mint`'s *structure*
    /// (`<slug>-<millis>-<pid>`). A run directory outlives the version that made
    /// it, and `history` is expected to still read it; a parse tied to today's
    /// layout would make every earlier run unreadable the first time that layout
    /// gains a field, which is a worse failure than the one it would prevent.
    /// What the joins downstream actually depend on is that the value is a
    /// single path component that cannot traverse out of the run store, and the
    /// alphabet is exactly that guarantee — no separator, no `.`, so no `..`.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidConfig`] when `raw` is outside that alphabet, and so
    /// could name a path outside the run store.
    pub fn parse(raw: &str) -> Result<Self, Error> {
        let path_component = !raw.is_empty()
            && raw
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !path_component {
            return Err(Error::InvalidConfig(format!(
                "{raw:?} is not a run id: a run id is lowercase letters, digits, and hyphens, and \
                 this one would name a path outside the run store"
            )));
        }
        Ok(Self(raw.to_string()))
    }

    /// This id as it is written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for RunId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<Path> for RunId {
    fn as_ref(&self) -> &Path {
        Path::new(&self.0)
    }
}

impl<'de> Deserialize<'de> for RunId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

/// One `--set PATH=VALUE`, parsed.
///
/// A type rather than a pair, because the parse is what makes the path usable:
/// it names a field of the graph document, and one that names nothing refuses
/// the run. A `(String, String)` in the public request would let a caller hand
/// in an unparsed pair and reach the same code by another door.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Override {
    /// The dotted path into the graph document.
    path: String,
    /// What to set it to.
    value: String,
}

impl TryFrom<String> for Override {
    type Error = Error;

    /// One `PATH=VALUE`, held to what [`parse_set`] holds a `--set` to.
    fn try_from(raw: String) -> Result<Self, Error> {
        parse_set(&raw)
    }
}

impl From<Override> for String {
    fn from(set: Override) -> Self {
        format!("{}={}", set.path, set.value)
    }
}

/// One `--label k=v`, parsed.
///
/// A type for the same reason: the key lands in an envelope's flattened labels,
/// and which keys are usable there is decided once, here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Label {
    /// The label key.
    key: String,
    /// Its value.
    value: String,
}

impl TryFrom<String> for Label {
    type Error = Error;

    /// One `k=v`, held to what [`parse_label`] holds a `--label` to.
    fn try_from(raw: String) -> Result<Self, Error> {
        parse_label(&raw)
    }
}

impl From<Label> for String {
    fn from(label: Label) -> Self {
        format!("{}={}", label.key, label.value)
    }
}

impl Override {
    /// The config path this override names.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The value it sets there, as text.
    #[must_use]
    pub fn value(&self) -> &str {
        &self.value
    }
}

impl Label {
    /// The key, as an envelope carries it.
    #[must_use]
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The value.
    #[must_use]
    pub fn value(&self) -> &str {
        &self.value
    }
}

/// Parse one `--set members.worker.agent.model=NAME` override.
///
/// # Errors
///
/// [`Error::InvalidConfig`] when the argument carries no `=`, or an empty path.
pub fn parse_set(raw: &str) -> Result<Override, Error> {
    let (path, value) = raw.split_once('=').ok_or_else(|| {
        Error::InvalidConfig(format!(
            "--set {raw:?}: expected PATH=VALUE, as in members.worker.agent.model=NAME"
        ))
    })?;
    if path.is_empty() {
        return Err(Error::InvalidConfig(format!(
            "--set {raw:?}: the path before `=` is empty"
        )));
    }
    Ok(Override {
        path: path.to_string(),
        value: value.to_string(),
    })
}

/// Parse one `--label k=v`.
///
/// # Errors
///
/// [`Error::InvalidConfig`] when the argument carries no `=`, or an empty key.
pub fn parse_label(raw: &str) -> Result<Label, Error> {
    let (key, value) = raw
        .split_once('=')
        .ok_or_else(|| Error::InvalidConfig(format!("--label {raw:?}: expected k=v")))?;
    // The key lands in an envelope's flattened `labels`, beside the reserved
    // ones. A key that is not an identifier would produce an envelope a consumer
    // cannot address by field, and one that *is* a reserved key would look like
    // the run's own stamp while carrying whatever an operator typed — the
    // contract's "enrichers never rewrite" read from the wrong direction.
    if key.is_empty()
        || !key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
    {
        return Err(Error::InvalidConfig(format!(
            "--label {raw:?}: a label key is letters, digits, underscores, and dots"
        )));
    }
    if RESERVED_LABELS.contains(&key) {
        return Err(Error::InvalidConfig(format!(
            "--label {raw:?}: {key:?} is a reserved label this run stamps itself; pick another \
             name so a consumer can tell the two apart"
        )));
    }
    Ok(Label {
        key: key.to_string(),
        value: value.to_string(),
    })
}

/// The label keys `docs/contract.md` reserves, which a run stamps itself.
const RESERVED_LABELS: &[&str] = &["run_id", "member", "persona"];

/// Apply the run's `--set` overrides to a parsed graph document.
///
/// The paths are the config's own field names, so an override is checked against
/// the same schema the file is: a path naming nothing fails here rather than
/// being silently dropped, which is the difference between a member on the model
/// an operator asked for and one on the model they thought they asked for.
///
/// A segment addressing a list is its zero-based index, so one judge of a panel
/// is `members.<name>.judge.<index>.<field>`. A path naming a list itself takes
/// the whole list, written as a JSON array:
/// `members.<name>.required_skills=["a","b"]`. An absent parent is created as an
/// empty mapping when the schema accepts one there — an optional block every
/// field of which is optional, or a pass-through `judge_settings` or `settings`
/// mapping — so a key reaches such a mapping whether or not the graph wrote it.
///
/// # Errors
///
/// [`Error::InvalidConfig`] when a path names nothing in the schema, an
/// intermediate parent is absent and could not be empty, or the value does not
/// have the field's type.
pub fn apply_overrides(document: &mut Value, overrides: &[Override]) -> Result<(), Error> {
    for Override { path, value } in overrides {
        let mut before = document.clone();
        let segments: Vec<&str> = path.split('.').collect();
        let (last, parents) = segments.split_last().ok_or_else(|| {
            Error::InvalidConfig(format!("--set {path}=…: the path before `=` is empty"))
        })?;
        let present = present_depth(&before, parents);
        if present < parents.len() {
            // An override may add an optional leaf, but it may not repair an
            // otherwise invalid graph by supplying a required field — and a
            // parent it creates is held to the same rule, one level at a time.
            schema_holds(&before, path)?;
            for depth in present..parents.len() {
                let mut created = before.clone();
                let made = slot(&mut created, &parents[..depth])
                    .and_then(Value::as_object_mut)
                    .map(|parent| {
                        parent.insert(parents[depth].to_string(), Value::Object(Map::new()))
                    })
                    .is_some();
                if !made || graph_from_value(&created).is_err() {
                    return Err(Error::InvalidConfig(format!(
                        "--set {path}=…: this graph has no {}",
                        parents[depth]
                    )));
                }
                before = created;
            }
        }
        let object = slot(&mut before, parents)
            .and_then(Value::as_object_mut)
            .ok_or_else(|| {
                Error::InvalidConfig(format!("--set {path}=…: this graph has no {last}"))
            })?;
        if let Some(slot) = object.get_mut(*last) {
            *slot = match slot {
                Value::Number(_) => value.parse::<u64>().map(Value::from).map_err(|_| {
                    Error::InvalidConfig(format!("--set {path}={value:?}: not a number"))
                })?,
                Value::Bool(_) => value.parse::<bool>().map(Value::from).map_err(|_| {
                    Error::InvalidConfig(format!("--set {path}={value:?}: not a boolean"))
                })?,
                // A list the graph wrote is replaced whole by the list the
                // text spells — `required_skills=["a","b"]` — as an absent one
                // is populated below; what its elements have to be is the
                // schema's to say when the document is read.
                Value::Array(_) => crate::yaml::from_str::<Value>(value)
                    .ok()
                    .filter(Value::is_array)
                    .ok_or_else(|| {
                        Error::InvalidConfig(format!(
                            "--set {path}={value:?}: not a list, as in [\"a\",\"b\"]"
                        ))
                    })?,
                _ => Value::String(value.clone()),
            };
            *document = before;
        } else {
            schema_holds(&before, path)?;
            // The document cannot tell an absent optional leaf's type. Let the
            // same deny-unknown-fields schema that reads graph files decide
            // both whether the field exists and which textual shape it accepts.
            // A string field keeps CLI text such as `true`; YAML parsing
            // supplies numbers, booleans, lists, and maps. Where the schema
            // takes either — a pass-through setting, whose value is onejudge's
            // to type — the text means what it would mean written in the graph,
            // which is why the parsed reading is tried first. A parsed null is
            // never one: an override that meant "absent" would be no override.
            let written = Value::String(value.clone());
            let mut candidates = Vec::new();
            if let Some(parsed) = crate::yaml::from_str::<Value>(value)
                .ok()
                .filter(|parsed| !parsed.is_null() && parsed != &written)
            {
                candidates.push(parsed);
            }
            candidates.push(written);
            let candidate_document = candidates
                .into_iter()
                .map(|candidate| {
                    let mut candidate_document = before.clone();
                    insert_leaf(&mut candidate_document, parents, last, candidate);
                    candidate_document
                })
                .find(|candidate_document| graph_from_value(candidate_document).is_ok())
                .ok_or_else(|| {
                    Error::InvalidConfig(format!(
                        "--set {path}={value:?}: the schema has no field at this path, or the value does not parse as that field's type"
                    ))
                })?;
            *document = candidate_document;
        }
    }
    Ok(())
}

/// Refuse to populate an absent field of a document that does not already
/// satisfy the schema.
fn schema_holds(document: &Value, path: &str) -> Result<(), Error> {
    graph_from_value(document).map(drop).map_err(|err| {
        Error::InvalidConfig(format!(
            "--set {path}=…: the graph must satisfy the schema before an absent field can be populated: {err}"
        ))
    })
}

/// How many of `parents` the document already holds, from the root.
fn present_depth(document: &Value, parents: &[&str]) -> usize {
    let mut cursor = document;
    for (depth, segment) in parents.iter().enumerate() {
        let next = match cursor {
            Value::Array(items) => element(items, segment),
            other => other.get(segment),
        };
        match next {
            Some(next) => cursor = next,
            None => return depth,
        }
    }
    parents.len()
}

/// The value at `path` below `document`: a mapping's key, or a list's
/// zero-based index, segment by segment.
fn slot<'a>(document: &'a mut Value, path: &[&str]) -> Option<&'a mut Value> {
    let mut cursor = document;
    for segment in path {
        cursor = match cursor {
            Value::Array(items) => {
                let at = index_of(items, segment)?;
                items.get_mut(at)?
            }
            other => other.get_mut(segment)?,
        };
    }
    Some(cursor)
}

/// The element of a list one `--set` segment names: its zero-based index, or —
/// for a list of entries that carry an `id`, such as `scheduled_notes` — the
/// entry whose `id` it is.
fn element<'a>(items: &'a [Value], segment: &str) -> Option<&'a Value> {
    items.get(index_of(items, segment)?)
}

/// Where in `items` the element [`element`] names sits.
fn index_of(items: &[Value], segment: &str) -> Option<usize> {
    match segment.parse::<usize>() {
        Ok(index) => (index < items.len()).then_some(index),
        Err(_) => items
            .iter()
            .position(|item| item.get("id").and_then(Value::as_str) == Some(segment)),
    }
}

/// Apply what [`BACKGROUND_ENV`](crate::liveness::BACKGROUND_ENV) in `env` says
/// to a parsed graph document, as the `--set members.<name>.background=true`
/// overrides it stands for.
///
/// One mechanism rather than two: the variable is the operator's way of saying
/// what a `--set` says without retyping a command line, so it becomes those
/// overrides and goes through [`apply_overrides`] — *before* the request's own,
/// which is what lets a `--set` on the same member win. Everything else the field
/// is held to — the schema version it requires, what it means — is then
/// [`crate::config::validate`]'s, exactly as it is for the field in the document.
///
/// # Errors
///
/// [`Error::InvalidConfig`] naming the variable and the member when the graph
/// has no member by that name, before anything is launched; and, naming the
/// variable, whatever [`apply_overrides`] refuses.
pub fn apply_background_env(
    document: &mut Value,
    env: &BTreeMap<String, String>,
) -> Result<(), Error> {
    let overrides = background_overrides(env, document)?;
    apply_overrides(document, &overrides)
        .map_err(|err| Error::InvalidConfig(format!("{}: {err}", crate::liveness::BACKGROUND_ENV)))
}

/// The overrides [`apply_background_env`] applies, checked against `document`'s
/// members.
///
/// The list is read the way an operator types one: entries are trimmed, and an
/// empty one — a trailing comma, two in a row — names nothing rather than a
/// member called `""`.
fn background_overrides(
    env: &BTreeMap<String, String>,
    document: &Value,
) -> Result<Vec<Override>, Error> {
    let Some(named) = env.get(crate::liveness::BACKGROUND_ENV) else {
        return Ok(Vec::new());
    };
    let members = document.get("members").and_then(Value::as_object);
    let mut overrides = Vec::new();
    for name in named
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        if !members.is_some_and(|members| members.contains_key(name)) {
            return Err(Error::InvalidConfig(format!(
                "{} names {name:?}, which this graph has no member called",
                crate::liveness::BACKGROUND_ENV
            )));
        }
        overrides.push(Override {
            path: format!("members.{name}.background"),
            value: "true".to_string(),
        });
    }
    Ok(overrides)
}

/// Read one graph document the way every caller does: parsed loosely, handed to
/// `prepare` — where the environment's and the request's overrides go — and only
/// then read as a graph, so an override is checked against the schema rather
/// than against the document as written.
///
/// Hidden, and outside the contract's surface: public only so the binary's
/// preflight and the crate's tests read a graph through this one path.
///
/// # Errors
///
/// [`Error::InvalidConfig`], prefixed with `origin`, when the document is not
/// YAML or is not a graph; and whatever `prepare` refuses.
#[doc(hidden)]
pub fn read_graph(
    content: &str,
    origin: &str,
    prepare: impl FnOnce(&mut Value) -> Result<(), Error>,
) -> Result<GraphConfig, Error> {
    let mut parsed: Value = crate::yaml::from_str(content)
        .map_err(|err| Error::InvalidConfig(format!("{origin}: {err}")))?;
    prepare(&mut parsed)?;
    graph_from_value(&parsed).map_err(|err| Error::InvalidConfig(format!("{origin}: {err}")))
}

fn graph_from_value(document: &Value) -> Result<GraphConfig, serde_json::Error> {
    GraphConfig::deserialize(document)
}

fn insert_leaf(document: &mut Value, parents: &[&str], last: &str, value: Value) {
    slot(document, parents)
        .expect("parents were found in the source document")
        .as_object_mut()
        .expect("the leaf's parent was an object in the source document")
        .insert(last.to_string(), value);
}

/// The order members may start in, or the reason there is none.
///
/// # Errors
///
/// [`Error::InvalidConfig`] naming a dependency that is not a member, the members
/// left in a cycle, or a graph whose every turn is deferred past a quiescence it
/// has nothing to hold open. A graph whose `deps` cannot be satisfied would
/// otherwise start nothing and settle as if it had.
pub fn ready_order(graph: &GraphConfig) -> Result<Vec<Vec<String>>, Error> {
    let mut pending: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (name, member) in &graph.members {
        let deps = member.deps();
        for dep in deps {
            if !graph.members.contains_key(dep) {
                return Err(Error::InvalidConfig(format!(
                    "member {name:?} depends on {dep:?}, which this graph has no member called"
                )));
            }
        }
        pending.insert(name, deps.iter().map(String::as_str).collect());
    }
    let mut waves = Vec::new();
    while !pending.is_empty() {
        let ready: Vec<String> = pending
            .iter()
            .filter(|(_, deps)| deps.is_empty())
            .map(|(name, _)| (*name).to_string())
            .collect();
        if ready.is_empty() {
            let stuck: Vec<&str> = pending.keys().copied().collect();
            return Err(Error::InvalidConfig(format!(
                "the `deps` of {} form a cycle, so none of them can ever start",
                stuck.join(", ")
            )));
        }
        for name in &ready {
            pending.remove(name.as_str());
        }
        for deps in pending.values_mut() {
            deps.retain(|dep| !ready.iter().any(|name| name == dep));
        }
        waves.push(ready);
    }
    refuse_a_turn_that_never_comes_due(graph)?;
    Ok(waves)
}

/// Refuse a member whose deferred first turn could never come due.
///
/// A graph that nothing holds open — no member both foreground and either
/// scheduled or able to take a turn in the initial waves — settles as soon as
/// those waves are done, so its background clocks stop on their first tick and a
/// turn deferred past that tick never happens: the run exits 0 without the
/// member ever having run. Per deferred member rather than per graph: a sibling
/// firing at t=0 is not what holds the run open either, so that graph half-runs.
/// A member whose dependency (transitively) defers its own first turn takes none
/// in those waves — it is skipped there and reached only by that dependency's
/// chain — so it holds nothing open however it is declared.
///
/// Refused rather than held open, because a run kept alive for a pacemaker
/// outlives the work it paces, and firing one into a finished run is a paid turn
/// with nothing to report. Under a schema before
/// [`crate::config::FIRST_BACKGROUND_VERSION`] this is exactly the refusal those
/// documents have always met — every member scheduled or descended from
/// schedules, and one of them deferred — in the words it has always used; from
/// that version the words name the declaration that answers it.
///
/// At the *end* of [`ready_order`], so `run` and `validate` share it and the
/// descent below walks a graph already proven acyclic and complete.
fn refuse_a_turn_that_never_comes_due(graph: &GraphConfig) -> Result<(), Error> {
    let mut memo = BTreeMap::new();
    let held_open = graph.members.iter().any(|(name, member)| {
        !graph.is_background(name)
            && (member.schedule().is_some() || takes_an_initial_turn(name, graph, &mut memo))
    });
    if held_open {
        return Ok(());
    }
    let deferred: Vec<&str> = graph
        .members
        .iter()
        .filter(|(_, member)| defers_first_turn(member, graph.version))
        .map(|(name, _)| name.as_str())
        .collect();
    if deferred.is_empty() {
        return Ok(());
    }
    let deferred = deferred.join(", ");
    if graph.version >= crate::config::FIRST_BACKGROUND_VERSION {
        return Err(Error::InvalidConfig(format!(
            "nothing holds this run open — no member is foreground and either scheduled or able \
             to take a turn in the initial waves — so it settles as soon as those waves are done \
             and a deferred first turn ({deferred}) never comes due; declare `background: false` \
             on one of them, give each of them `start_after: 0`, or add a foreground member for \
             them to pace"
        )));
    }
    Err(Error::InvalidConfig(format!(
        "every member of this graph is scheduled or descends from one, so the run quiesces as \
         soon as its clocks tick and a deferred first turn ({deferred}) never comes due; give \
         each of them `start_after: 0`, or a member outside the schedules for them to pace"
    )))
}

/// Whether `name` takes a turn in the initial waves: it does not defer its own
/// first turn, and neither does anything it depends on, because a member whose
/// dependency has no outcome when its wave is reached is skipped there.
fn takes_an_initial_turn(
    name: &str,
    graph: &GraphConfig,
    memo: &mut BTreeMap<String, bool>,
) -> bool {
    if let Some(answer) = memo.get(name) {
        return *answer;
    }
    let member = &graph.members[name];
    let answer = !defers_first_turn(member, graph.version)
        && member
            .deps()
            .iter()
            .all(|dep| takes_an_initial_turn(dep, graph, memo));
    memo.insert(name.to_string(), answer);
    answer
}

/// Run a graph to its end, writing envelopes to `sink`.
///
/// # Errors
///
/// [`Error::InvalidConfig`] for anything that stops the graph starting; a member
/// that starts and then fails is reported through the stream and the exit code,
/// not as an error.
pub fn run(
    request: &Request,
    sink: Box<dyn std::io::Write + Send>,
    env: &BTreeMap<String, String>,
) -> Result<i32, Error> {
    run_announcing(request, sink, env, &mut |_| {}, None).map(|ran| ran.exit)
}

/// [`run`], narrowed to one member's judge side over a judge-only input — the
/// whole of `run --judge-only` past its argument parsing, which is
/// [`crate::judge_only::run`]'s.
pub(crate) fn judge(
    request: &Request,
    sink: Box<dyn std::io::Write + Send>,
    env: &BTreeMap<String, String>,
    judging: &crate::judge_only::Judging,
) -> Result<crate::judge_only::Judged, Error> {
    let ran = run_announcing(request, sink, env, &mut |_| {}, Some(judging))?;
    Ok(ran
        .judged
        .expect("a judge-only run settles on a judgement or refuses"))
}

/// What one run of [`run_announcing`] came to.
struct Ran {
    /// The exit code the graph settled with.
    exit: i32,
    /// The judgement, for a judge-only run.
    judged: Option<crate::judge_only::Judged>,
}

/// [`run`], telling `announce` the run's id at the moment the graph starts.
///
/// The seam [`start`] is built on. It fires exactly where `graph-started` is
/// published — not where the id is minted — so everything that refuses between
/// the two, an unreadable ref or an unpairable model among them, is still a
/// refusal the caller receives instead of a handle to a run that never ran.
/// What it is *not* is a reader of the stream: the announcement reaches the
/// caller whether or not that envelope was admitted onto it.
fn run_announcing(
    request: &Request,
    sink: Box<dyn std::io::Write + Send>,
    env: &BTreeMap<String, String>,
    announce: &mut dyn FnMut(RunId),
    judging: Option<&crate::judge_only::Judging>,
) -> Result<Ran, Error> {
    let mut resolver = Resolver::new();
    let graph_document = resolver.resolve(&request.graph, None)?.clone();
    let mut graph = read_graph(&graph_document.content, &request.graph.0, |parsed| {
        // The environment's say first, so the request's own `--set` — which is
        // the operator's, typed for this run — wins over it.
        apply_background_env(parsed, env)?;
        apply_overrides(parsed, &request.overrides)
    })?;
    crate::config::validate(&graph)?;
    // Which domain each member is sealed in, and the refusal of a member that
    // cannot be held to one — before a directory is created or anything starts.
    let domains = crate::sealed::validate(&graph, graph_document.base_dir.as_deref())?;
    refuse_what_a_hosted_member_cannot_do(&graph, &domains, judging)?;
    // A judge-only run is this same run over the one member it judges: the
    // whole graph is validated as written, and then nothing but that member is
    // prepared, recorded or launched.
    if let Some(judging) = judging {
        crate::judge_only::narrow(&mut graph, judging)?;
    }
    // The flag beats the graph's own key, and whichever one is in force is
    // checked here — before a directory is created, a ref is fetched, or a
    // member is launched. A spec that names an unmatchable matcher is the same
    // class of refusal as a bad persona ref or an unpairable model: something
    // the run cannot do, found before it spends a paid turn doing the rest.
    let filter = match &request.filter {
        Some(given) => {
            given
                .validate()
                .map_err(|why| Error::InvalidConfig(format!("`--event-filter`: {why}")))?;
            given.clone()
        }
        None => graph
            .events
            .as_ref()
            .and_then(|events| events.filter.clone())
            .unwrap_or_default(),
    };
    let waves = ready_order(&graph)?;
    let resets = crate::resets::Resets::new();

    let run_id = RunId::mint(&graph.name, SystemTime::now());
    let root = request.state_dir.join(&run_id);
    let mut owned = Owned::claim(&root)?;
    owned.keep();
    std::fs::create_dir_all(root.join(SIGNAL_DIR)).map_err(|err| {
        Error::InvalidConfig(format!(
            "cannot create {}: {err}",
            root.join(SIGNAL_DIR).display()
        ))
    })?;
    let events_path = root.join(EVENTS_FILE);

    let mut member_env = env.clone();
    // Before the graph's own block, so a graph that means to select this way
    // still can — see `invoke::PROCESS_WIDE_HARNESS_ENV`.
    member_env.remove(invoke::PROCESS_WIDE_HARNESS_ENV);
    for (key, value) in &graph.env {
        member_env.insert(key.clone(), expand(value, env));
    }
    let bounds = Bounds::from_env(&member_env).map_err(Error::InvalidConfig)?;
    export(&graph.env, env)?;
    settle_session_store();

    let file = std::fs::File::create(&events_path).map_err(|err| {
        Error::InvalidConfig(format!("cannot create {}: {err}", events_path.display()))
    })?;
    // Every envelope this run produces is matched against every `reset_on`,
    // before the filter decides whether a consumer sees it.
    let observed = Arc::clone(&resets);
    let emitter = Emitter::new(run_id.to_string(), Box::new(Tee { sink, file }))
        .with_observer(crate::event::Observer::new(move |envelope| {
            observed.observe(envelope, crate::resets::Provenance::Own);
        }))
        .with_filter(filter)
        .with_labels(crate::event::Labels {
            run_id: Some(run_id.to_string()),
            extra: request
                .labels
                .iter()
                .map(|label| (label.key.clone(), Value::String(label.value.clone())))
                .collect(),
            ..crate::event::Labels::default()
        });

    let mut record = Record {
        schema_version: RECORD_SCHEMA_VERSION,
        run_id: run_id.clone(),
        graph: request.graph.0.clone(),
        name: graph.name.clone(),
        started_ms: unix_millis(SystemTime::now()),
        finished_ms: None,
        exit_code: None,
        members: BTreeMap::new(),
        declared_members: graph.members.keys().cloned().collect(),
        refs: Vec::new(),
        events_path: events_path.display().to_string(),
    };
    write_record(&root, &record)?;

    // Every member's invocation is built before *anything* is launched, and
    // before the first envelope is written. The model pairing rule, a persona
    // that does not validate, and a ref that cannot be read are all refusals —
    // and a graph that refuses half way has already spent a paid turn on the
    // members it did start. Emitting `graph-started` first would also make a
    // refusal read as a graph that began, which is exactly what a caller wired
    // in early must not see.
    let mut invocations = BTreeMap::new();
    // Each sealed member's hold on its domain, by its state directory; left —
    // an area this run opened removed with everything in it — when this run
    // returns on any path, and as each member settles for good before that.
    let mut seals = crate::sealed::Registered::of_a_run();
    // The judged member's bar, for a judge-only run — computed as its launch is
    // prepared, before anything starts.
    let mut bar = None;
    // Whether the run's directory is inside a sealed member's live area — the
    // place a sealed run has to work from — and so the domain's, never printed.
    let mut dir_sealed = false;
    for (name, member) in &graph.members {
        let scratch = root.join(MEMBERS_DIR).join(name);
        std::fs::create_dir_all(&scratch).map_err(|err| {
            Error::InvalidConfig(format!("cannot create {}: {err}", scratch.display()))
        })?;
        // A sealed member's resolved configs are written inside its domain's
        // live area, never under the run's state directory: `scratch` goes on
        // naming the state directory every other module knows the member by.
        let resolved = crate::sealed::resolve(
            &graph,
            name,
            graph_document.base_dir.as_deref(),
            &mut resolver,
        )?;
        let seal = crate::sealed::Seal::enter(name, &resolved)?;
        if let Some(seal) = &seal {
            dir_sealed |= seal.holds(&request.dir);
            let host = seal
                .owned()
                .then(|| crate::host::Spec::of(request, &run_id, MemberName::parse(name)))
                .transpose()?;
            seals.register(&scratch, Arc::clone(seal), host, &request.oneharness_bin);
        }
        let context = Context {
            dir: &request.dir,
            domain: seal.as_deref().map(crate::sealed::Seal::name),
            scratch: seal
                .as_deref()
                .map_or(scratch.as_path(), crate::sealed::Seal::scratch),
            graph_dir: graph_document.base_dir.as_deref(),
            personas: graph.personas.as_deref(),
            task: request.task.as_deref(),
            task_text: TaskText::under(graph.version),
            session: &format!("{run_id}-{name}"),
            oneharness_bin: &request.oneharness_bin,
            background: graph.is_background(name),
        };
        let mut invocation = invoke::build(member, &context, &mut resolver)?;
        // A two-party member's agent side is what a continuing run continues; a
        // judge-only run starts no agent side, so there is nothing to continue.
        if let (Some(continues), invoke::Launch::Judge(launch), None) =
            (&request.continues, &mut invocation.launch, judging)
        {
            launch.continuation = Some(crate::continuation::Continuation {
                member: MemberName::parse(name)?,
                from_run: continues.run.clone(),
                state_dir: request.state_dir.clone(),
                compact_above_tokens: continues.compact_above_tokens,
                oneharness_bin: request.oneharness_bin.clone(),
            });
        }
        if let Some(judging) = judging {
            bar = Some(crate::judge_only::arm(
                &mut invocation,
                member,
                &context,
                &mut resolver,
                &member_env,
                judging,
            )?);
        }
        invocations.insert(name.clone(), (invocation, scratch));
    }
    record.refs = resolver.inventory();
    write_record(&root, &record)?;

    // Each member's run-time clocks, by its scratch: what its own schedule
    // resets on, and where its scheduled notes are offered. Forgotten when this
    // run returns, on every path.
    let mut registered = crate::scheduled::Registered::new();
    let mut clocks = BTreeMap::new();
    for (name, member) in &graph.members {
        let (_, scratch) = &invocations[name];
        let schedule_reset = member
            .schedule()
            .and_then(|schedule| schedule.reset_on)
            .map(|filter| {
                MemberName::parse(name).map(|member| {
                    resets.subscribe(crate::resets::ClockId::schedule(member), filter)
                })
            })
            .transpose()?;
        let notes = (!member.scheduled_notes().is_empty())
            .then(|| Arc::new(crate::note::ScheduledNotes::default()));
        let note_resets: Vec<_> = member
            .scheduled_notes()
            .iter()
            .map(|note| {
                note.reset_on
                    .clone()
                    .map(|filter| {
                        MemberName::parse(name).map(|member| {
                            resets.subscribe(
                                crate::resets::ClockId::note(
                                    member,
                                    crate::note::ScheduledNoteId::of(note),
                                ),
                                filter,
                            )
                        })
                    })
                    .transpose()
            })
            .collect::<Result<_, _>>()?;
        let registered_clocks = registered.register(
            scratch,
            crate::scheduled::MemberClocks {
                schedule_reset,
                notes,
            },
        );
        clocks.insert(name.clone(), (registered_clocks, note_resets));
    }
    // Set once the graph is settling, so every scheduled note's clock stops.
    let over = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut note_threads = Vec::new();

    // From its end *now*: an envelope written to the followed stream before the
    // graph started is one this run never saw happen.
    // llmlint: ignore-block[changed_behavior_has_e2e] the `Err` arm is the host
    // refusing this process one more thread, which no graph, task or config
    // asks for and no seam this crate sanctions fakes — the same refusal the
    // engine thread's arm in `crate::judge` records. What it decides is the
    // safe direction: the run is refused before the graph starts rather than
    // run with every followed reset silently missing. The reachable half is
    // `tests/e2e/scheduled_notes.rs`'s followed-stream journeys.
    let follower = match request.follow_events.clone() {
        Some(path) => Some((
            crate::resets::follow(path.clone(), Arc::clone(&resets)).map_err(|err| {
                Error::InvalidConfig(format!(
                    "cannot follow --follow-events {}: {err}",
                    path.display()
                ))
            })?,
            path,
        )),
        None => None,
    };
    // llmlint: ignore-end[changed_behavior_has_e2e]

    announce(run_id.clone());
    emitter.emit(
        EventKind::GraphStarted,
        [
            ("graph".to_string(), Value::String(request.graph.0.clone())),
            ("name".to_string(), Value::String(graph.name.clone())),
            (
                "dir".to_string(),
                Value::String(if dir_sealed {
                    String::new()
                } else {
                    request.dir.display().to_string()
                }),
            ),
        ]
        .into_iter()
        .collect::<Map<String, Value>>(),
    );

    // How many foreground members are unfinished. A run stays open while this is
    // above zero, and every background clock stops — and no chain starts — once
    // it reaches zero. An unscheduled member finishes at its initial outcome; a
    // scheduled one when its clock stops, which is the clock thread's to count.
    let foreground_live = Arc::new(Foreground::new(
        graph
            .members
            .keys()
            .filter(|name| !graph.is_background(name))
            .count(),
        &root,
    ));
    let (cron_tx, cron_rx) = mpsc::channel();
    let turns = Arc::new(MemberTurns::new(graph.members.keys()));
    let successful_members = Arc::new(Mutex::new(BTreeSet::new()));
    let mut cron_threads = Vec::new();
    let mut failed = false;
    // How each member's initial turn came out, which a judge-only run reads its
    // verdict off.
    let mut settled: BTreeMap<String, Outcome> = BTreeMap::new();
    for wave in waves {
        let mut runnable = Vec::new();
        let mut deferred = Vec::new();
        for name in wave {
            let unsuccessful: Vec<String> = graph.members[&name]
                .deps()
                .iter()
                .filter(|dep| record.members.get(*dep) != Some(&MemberOutcome::Settled))
                .cloned()
                .collect();
            if unsuccessful.is_empty() {
                // A schedule that defers its first turn takes no turn in this
                // wave. It still comes up here, with everything else.
                if defers_first_turn(&graph.members[&name], graph.version) {
                    deferred.push(name);
                } else {
                    runnable.push(name);
                }
            } else {
                record.members.insert(
                    name.clone(),
                    MemberOutcome::Skipped(
                        SkippedDeps::new(unsuccessful)
                            .expect("eligibility found validated graph dependencies"),
                    ),
                );
                // Skipped is finished, whatever its kind: a skipped schedule
                // never gets a clock, so nothing else will count it down.
                if !graph.is_background(&name) {
                    foreground_live.finish();
                }
            }
        }
        // A scheduled note's clock starts when its member's wave is reached —
        // the moment a deferred schedule's clock starts below, and before
        // `run_wave` blocks, for the same reason.
        for name in runnable.iter().chain(&deferred) {
            let (registered_clocks, note_resets) = &clocks[name];
            let Some(seam) = &registered_clocks.notes else {
                continue;
            };
            let (invocation, _) = &invocations[name];
            let (_, scratch) = &invocations[name];
            let member_emitter = member_emitter(&emitter, name, invocation, scratch);
            for (note, reset_on) in graph.members[name]
                .scheduled_notes()
                .iter()
                .zip(note_resets)
            {
                note_threads.extend(crate::scheduled::spawn_note_clock(
                    crate::scheduled::NoteClock {
                        note: note.clone(),
                        seam: Arc::clone(seam),
                        reset_on: reset_on.clone(),
                        emitter: member_emitter.clone(),
                        signals: root.join(SIGNAL_DIR),
                        member: MemberName::parse(name)?,
                        over: Arc::clone(&over),
                        restart: match &invocation.launch {
                            invoke::Launch::Judge(launch) => {
                                crate::resets::Restart::of(&launch.task)
                            }
                            invoke::Launch::Harness(_) => crate::resets::Restart::default(),
                        },
                        #[cfg(feature = "test-doubles")]
                        from: match &invocation.launch {
                            invoke::Launch::Judge(launch) => crate::member::FixtureGate::parse(
                                &launch.task,
                                crate::scheduled::NOTE_CLOCK_FROM,
                            ),
                            _ => None,
                        },
                    },
                ));
            }
        }
        // Before this wave runs, not after it: `run_wave` blocks until every
        // member in the wave has settled, and the sibling `start_after` exists to
        // pace is exactly the one that takes the whole run.
        for name in deferred {
            let (invocation, scratch) = &invocations[&name];
            let schedule = graph.members[&name]
                .schedule()
                .expect("a deferred member is scheduled");
            // The same `member-started` a turn of its own would publish, plus
            // the delay before that turn: the member is up, and this names what
            // it will run when its clock comes due.
            member_emitter(&emitter, &name, invocation, scratch).emit(
                EventKind::MemberStarted,
                member::started_payload(&MemberStarted {
                    domain: None,
                    runner: member::runner(&invocation.launch),
                    start_after: Some(schedule.first_turn_after(graph.version)),
                    truncated: false,
                }),
            );
            let span = first_span(&schedule, graph.version);
            cron_threads.push(spawn_cron(
                schedule,
                span,
                name,
                graph.clone(),
                invocations.clone(),
                emitter.clone(),
                bounds,
                root.to_path_buf(),
                Arc::clone(&foreground_live),
                cron_tx.clone(),
                Arc::clone(&successful_members),
                Arc::clone(&turns),
            ));
        }
        // Each member is counted finished *as it settles* rather than once the
        // wave has: a paced conversation in this wave holds it open for as long
        // as it runs, and a background one ends at the run's quiescence — which
        // is a moment inside the wave when the last foreground member is a
        // sibling of it. A member the run keeps a clock for is not finished by
        // its initial turn; the clock counts itself down when it stops.
        let outcomes = run_wave(
            &runnable,
            &invocations,
            &emitter,
            bounds,
            &turns,
            None,
            &mut |name| {
                if !graph.is_background(name) && clocked(&graph.members[name]).is_none() {
                    foreground_live.finish();
                }
            },
        );
        for (name, outcome) in &outcomes {
            // A member the run keeps no clock for has settled for good, so a
            // live area this run opened for it is closed here rather than held
            // until every sibling is done.
            if clocked(&graph.members[name]).is_none() {
                crate::sealed::settle(&invocations[name].1);
            }
            record.members.insert(name.clone(), describe(outcome));
            settled.insert(name.clone(), outcome.clone());
            failed |= !outcome.is_success();
            if outcome.is_success() {
                successful_members
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(name.clone());
            }
        }
        // A schedule that took its turn at t=0 hands its clock over here, once
        // that turn has settled — the deferred ones already started theirs above.
        // A paced conversation that opened at t=0 has just returned, and its
        // schedule started it no second one.
        for (name, _) in outcomes {
            if let Some(schedule) = clocked(&graph.members[&name]) {
                let span = first_span(&schedule, graph.version);
                cron_threads.push(spawn_cron(
                    schedule,
                    span,
                    name,
                    graph.clone(),
                    invocations.clone(),
                    emitter.clone(),
                    bounds,
                    root.to_path_buf(),
                    Arc::clone(&foreground_live),
                    cron_tx.clone(),
                    Arc::clone(&successful_members),
                    Arc::clone(&turns),
                ));
            }
        }
    }
    drop(cron_tx);
    for thread in cron_threads {
        let _ = thread.join();
    }
    for (name, outcome) in cron_rx {
        failed |= !outcome.is_success();
        record.members.insert(name, describe(&outcome));
    }
    // A scheduled note's clock holds nothing open: the graph is settling, so
    // each stops within a tick.
    over.store(true, Ordering::SeqCst);
    for thread in note_threads {
        let _ = thread.join();
    }
    if let Some((follower, path)) = follower {
        let skipped = follower.finish();
        // Counted rather than fatal, and said once rather than per line: a
        // stream another program writes is that program's to get right, and a
        // run that refused over it would be a run hostage to its neighbour.
        if skipped > 0 {
            eprintln!(
                "oneagentgraph: --follow-events {}: skipped {skipped} line(s) that were not \
                 envelopes",
                path.display()
            );
        }
    }

    let judged = judging.and_then(|judging| {
        let (_, scratch) = invocations.get(judging.member.as_str())?;
        Some(crate::judge_only::judged(
            settled.get(judging.member.as_str()),
            scratch,
            bar.clone()?,
        ))
    });
    // The verdict as data, under the judged member's own labels, after its
    // `member-settled` and before `graph-settled`: a caller reads it here rather
    // than parsing stderr.
    if let (Some(judged), Some(judging)) = (&judged, judging) {
        let name = judging.member.as_str();
        let persona = invocations
            .get(name)
            .and_then(|(invocation, _)| invocation.persona.as_deref());
        let labelled = match invocations.get(name) {
            Some((invocation, scratch)) => member_emitter(&emitter, name, invocation, scratch),
            None => emitter.with_labels(member::labels(emitter.stream(), name, persona)),
        };
        labelled.emit(
            EventKind::JudgeVerdict,
            member::as_payload(&judged.payload(name)),
        );
    }
    let exit = match &judged {
        Some(judged) => judged.verdict.exit_code(),
        None if failed => EXIT_MEMBER_FAILED,
        None => EXIT_SUCCESS,
    };
    emitter.emit(
        EventKind::GraphSettled,
        [
            ("exit_code".to_string(), Value::from(exit)),
            (
                "members".to_string(),
                Value::Object(
                    record
                        .members
                        .iter()
                        .map(|(name, outcome)| {
                            (name.clone(), Value::String(String::from(outcome.clone())))
                        })
                        .collect(),
                ),
            ),
        ]
        .into_iter()
        .collect::<Map<String, Value>>(),
    );
    record.finished_ms = Some(unix_millis(SystemTime::now()));
    record.exit_code = Some(exit);
    write_record(&root, &record)?;
    let _ = crate::scratch::reap(&root);
    // A sealed member's processes are stamped with its scratch inside its
    // domain's live area, which the reap of the run's own directory above does
    // not reach.
    for (_, scratch) in invocations.values() {
        if crate::sealed::of(scratch).is_some() {
            let _ = crate::scratch::reap(scratch);
        }
    }
    drop(seals);
    Ok(Ran { exit, judged })
}

/// The emitter member `name` publishes through: the run's, labelled for it —
/// and, for a sealed member, held to [`crate::sealed::outward`].
fn member_emitter(
    emitter: &Emitter,
    name: &str,
    invocation: &Invocation,
    scratch: &Path,
) -> Emitter {
    let labelled = emitter.with_labels(member::labels(
        emitter.stream(),
        name,
        invocation.persona.as_deref(),
    ));
    match crate::sealed::of(scratch) {
        // A sealed member's views are published by the label and argv its
        // graph declares, never by what a payload says they were.
        Some(seal) => labelled
            .sealed_in(seal.name())
            .declaring(match &invocation.launch {
                invoke::Launch::Harness(launch) => launch
                    .views
                    .iter()
                    .map(|view| (view.label().to_string(), view.command()))
                    .collect(),
                invoke::Launch::Judge(_) => Vec::new(),
            }),
        None => labelled,
    }
}

/// Refuse what a sealed member cannot do when its run is hosted in a process of
/// its own — which is every sealed member of a graph that inherited no live
/// area, and none of one that did.
///
/// The parent keeps the clocks; a scheduled note's seam and a paced
/// conversation's `reset_on` are in-memory seams between a clock and the
/// conversation it paces, and a judge-only run hands its material to the judge
/// in memory too. Each works unchanged for a graph run **inside** the domain's
/// live area, where the member runs in this process — so the refusal names the
/// member and says to run the graph there, rather than running it with a
/// declared clock silently missing.
fn refuse_what_a_hosted_member_cannot_do(
    graph: &GraphConfig,
    domains: &BTreeMap<String, Option<crate::config::DomainName>>,
    judging: Option<&crate::judge_only::Judging>,
) -> Result<(), Error> {
    if crate::sealed::ambient()?.is_some() {
        return Ok(());
    }
    for (name, member) in &graph.members {
        let Some(domain) = domains.get(name).and_then(|domain| domain.as_deref()) else {
            continue;
        };
        let cannot = if judging.is_some_and(|judging| judging.member.as_str() == name) {
            Some("be judged with `--judge-only`")
        } else if !member.scheduled_notes().is_empty() {
            Some("carry `scheduled_notes`")
        } else if matches!(member, Member::Onejudge(_))
            && member
                .schedule()
                .is_some_and(|schedule| schedule.reset_on.is_some())
        {
            Some("carry a `schedule` with `reset_on`")
        } else {
            None
        };
        if let Some(cannot) = cannot {
            return Err(Error::InvalidConfig(format!(
                "member {name:?} is sealed in domain {domain:?} and cannot {cannot} unless the \
                 graph runs inside that domain's live area: this process inherited none, so the \
                 member runs in a process of its own — start the graph from a process that \
                 opened the area, handing it the area's `LiveArea::child_env()`"
            )));
        }
    }
    Ok(())
}

/// Run the one member a hosted member's process was started for — see
/// [`crate::host`] — over the run directory its parent created, and answer how
/// it came out.
///
/// The graph is read, overridden and validated exactly as its parent read it,
/// and the member's invocation is built again inside the live area this process
/// inherited. Its envelopes go to this process's standard output, unfiltered
/// and under the run's own stream: the parent publishes each one.
///
/// # Errors
///
/// [`Error::InvalidConfig`] for anything that stops the member being built, and
/// when this process inherited no live area of the member's domain.
pub(crate) fn host_member(
    spec: &crate::host::Spec,
    env: &BTreeMap<String, String>,
) -> Result<Outcome, Error> {
    let mut resolver = Resolver::new();
    let reference = crate::config::ConfigRef(spec.graph.clone());
    let graph_document = resolver.resolve(&reference, None)?.clone();
    let graph = read_graph(&graph_document.content, &spec.graph, |parsed| {
        apply_background_env(parsed, env)?;
        apply_overrides(parsed, &spec.overrides)
    })?;
    crate::config::validate(&graph)?;
    let name = spec.member.as_str();
    let member = graph
        .members
        .get(name)
        .ok_or_else(|| Error::InvalidConfig(format!("this graph has no member called {name:?}")))?;
    let run_id = &spec.run_id;
    let graph_dir = graph_document.base_dir.as_deref();
    let resolved = crate::sealed::resolve(&graph, name, graph_dir, &mut resolver)?;
    let seal = crate::sealed::Seal::enter(name, &resolved)?
        .filter(|seal| !seal.owned())
        .ok_or_else(|| {
            Error::InvalidConfig(format!(
                "member {name:?} was started as a hosted member outside its domain's live area"
            ))
        })?;
    let scratch = spec.state_dir.join(run_id).join(MEMBERS_DIR).join(name);
    let mut seals = crate::sealed::Registered::of_a_hosted_member();
    seals.register(&scratch, Arc::clone(&seal), None, &spec.oneharness_bin);
    let context = Context {
        dir: &spec.dir,
        domain: Some(seal.name()),
        scratch: seal.scratch(),
        graph_dir,
        personas: graph.personas.as_deref(),
        task: spec.task.as_deref(),
        task_text: TaskText::under(graph.version),
        session: &format!("{run_id}-{name}"),
        oneharness_bin: &spec.oneharness_bin,
        background: graph.is_background(name),
    };
    let mut invocation = invoke::build(member, &context, &mut resolver)?;
    if let (Some(continues), invoke::Launch::Judge(launch)) =
        (&spec.continues, &mut invocation.launch)
    {
        launch.continuation = Some(crate::continuation::Continuation {
            member: spec.member.clone(),
            from_run: continues.run.clone(),
            state_dir: spec.state_dir.clone(),
            compact_above_tokens: continues.compact_above_tokens,
            oneharness_bin: spec.oneharness_bin.clone(),
        });
    }
    let mut member_env = env.clone();
    for (key, value) in &graph.env {
        member_env.insert(key.clone(), expand(value, env));
    }
    let bounds = Bounds::from_env(&member_env).map_err(Error::InvalidConfig)?;
    let emitter = Emitter::new(run_id.to_string(), Box::new(std::io::stdout())).with_labels(
        crate::event::Labels {
            run_id: Some(run_id.to_string()),
            extra: spec
                .labels
                .iter()
                .map(|label| (label.key.clone(), Value::String(label.value.clone())))
                .collect(),
            ..crate::event::Labels::default()
        },
    );
    let emitter = member_emitter(&emitter, name, &invocation, &scratch);
    Ok(member::run(&invocation, &emitter, bounds, &scratch))
}

/// Start a graph on a scheduler thread and return a live handle.
///
/// This returns when the scheduler starts the graph, rather than when the graph
/// settles. No envelope is consumed to learn that: the scheduler says so
/// directly, so a run whose filter omits `graph-started` — a legal thing for a
/// caller to ask for — still yields a handle describing where it is. Everything
/// it publishes stays available through that handle.
///
/// The scheduler itself is [`run`]: this function supplies a channel-backed
/// writer to that entry point and adds no scheduling path of its own.
///
/// # Errors
///
/// The same startup errors as [`run`], which is every refusal up to and
/// including the moment the graph starts. Errors after it are returned by
/// [`Running::wait`].
pub fn start(request: &Request, env: &BTreeMap<String, String>) -> Result<Running, Error> {
    let request = request.clone();
    let state_dir = request.state_dir.clone();
    let env = env.clone();
    let (event_tx, event_rx) = mpsc::channel();
    let (result_tx, result_rx) = mpsc::channel();
    let (started_tx, started_rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let writer = EventWriter {
            events: event_tx,
            buffered: Vec::new(),
        };
        let result = run_announcing(
            &request,
            Box::new(writer),
            &env,
            &mut |run_id| {
                let _ = started_tx.send(run_id);
            },
            None,
        )
        .map(|ran| ran.exit);
        let _ = result_tx.send(result);
    });

    loop {
        match started_rx.recv_timeout(Duration::from_millis(10)) {
            Ok(run_id) => {
                let (started, root) = describe_started(run_id, &state_dir);
                return Ok(Running {
                    started,
                    events: event_rx,
                    result: result_rx,
                    thread,
                    root,
                });
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Ok(result) = result_rx.try_recv() {
                    let _ = thread.join();
                    return match result {
                        Err(error) => Err(error),
                        Ok(_) => Err(Error::InvalidConfig(
                            "the graph ended without ever starting".into(),
                        )),
                    };
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let result = result_rx.recv().unwrap_or_else(|_| {
                    Err(Error::InvalidConfig(
                        "the graph scheduler stopped without a result".into(),
                    ))
                });
                let _ = thread.join();
                return match result {
                    Err(error) => Err(error),
                    Ok(_) => Err(Error::InvalidConfig(
                        "the graph ended without ever starting".into(),
                    )),
                };
            }
        }
    }
}

/// How many foreground members are unfinished, and the marker written when the
/// last one finishes.
///
/// One ledger for the whole run, seeded from [`GraphConfig::is_background`] over
/// every member. A run stays open while the count is above zero, and every
/// background clock stops — and no chain starts — once it reaches zero; that
/// moment is also written to [`QUIESCENT_FILE`], for the one reader that cannot
/// see the count. Seeded at zero — a graph whose every member is background —
/// the marker is written at once, because that run is quiescent from the start.
struct Foreground {
    live: AtomicUsize,
    marker: PathBuf,
}

impl Foreground {
    fn new(count: usize, root: &Path) -> Self {
        let ledger = Self {
            live: AtomicUsize::new(count),
            marker: root.join(SIGNAL_DIR).join(QUIESCENT_FILE),
        };
        if count == 0 {
            ledger.mark();
        }
        ledger
    }

    /// One foreground member finished.
    fn finish(&self) {
        if self.live.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.mark();
        }
    }

    /// Whether every unfinished member is background.
    fn quiet(&self) -> bool {
        self.live.load(Ordering::SeqCst) == 0
    }

    // llmlint: ignore-block[changed_behavior_has_e2e] the `Err` arm is the
    // signal directory this run created moments ago having become unwritable —
    // a host failure rather than a request — and what it decides is that the
    // count still stands: a clock and a chain read the count, and the one
    // reader of the file goes on holding, which is the conservative direction.
    // The `Ok` arm is what `tests/e2e/two_party.rs`'s quiescence journey
    // drives.
    fn mark(&self) {
        let _ = std::fs::write(&self.marker, QUIESCENT_FILE);
    }
    // llmlint: ignore-end[changed_behavior_has_e2e]
}

/// The schedule the run keeps a **clock** for: a single-sided member's.
///
/// A two-party member's schedule is a pace, not a clock: its conversation is its
/// whole life, `every` is held from inside it — see [`crate::judge::Pace`] — and
/// once the conversation has returned there is nothing to fire again. So the run
/// spawns no clock for one after its wave, and the one it spawns to defer a first
/// turn fires once. [`Member::schedule`] is still the schedule for everything
/// else: whether the first turn defers, and what the member is by default.
fn clocked(member: &Member) -> Option<crate::config::Schedule> {
    match member {
        Member::Oneharness(member) => member.schedule.clone(),
        Member::Onejudge(_) => None,
    }
}

/// Whether this member's first turn waits, rather than happening in the wave that
/// starts the member.
///
/// Named for the turn because the turn is all that waits: such a member is built,
/// refused if it cannot be, and announced exactly where it always was.
fn defers_first_turn(member: &Member, schema: u32) -> bool {
    member
        .schedule()
        .is_some_and(|schedule| schedule.first_turn_after(schema) > 0)
}

// These are the immutable run resources a detached clock and its chain need;
// bundling them would only move the same fields into a single-use struct.
#[allow(clippy::too_many_arguments)]
fn spawn_cron(
    schedule: crate::config::Schedule,
    first_span: Duration,
    name: String,
    graph: GraphConfig,
    invocations: BTreeMap<String, (Invocation, PathBuf)>,
    emitter: Emitter,
    bounds: Bounds,
    root: PathBuf,
    live: Arc<Foreground>,
    outcomes: mpsc::Sender<(String, Outcome)>,
    successful: Arc<Mutex<BTreeSet<String>>>,
    turns: Arc<MemberTurns>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let (invocation, scratch) = &invocations[&name];
        let member_emitter = member_emitter(&emitter, &name, invocation, scratch);
        let descendants = descendants_of(&name, &graph);
        let outcome = cron(
            &schedule,
            first_span,
            &name,
            invocation,
            &member_emitter,
            bounds,
            scratch,
            &root.join(SIGNAL_DIR),
            &live,
            || {
                successful
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(name.clone());
                run_cron_chain(
                    &descendants,
                    &graph,
                    &invocations,
                    &emitter,
                    bounds,
                    &outcomes,
                    &successful,
                    &live,
                    &turns,
                );
            },
        );
        // A scheduled member finishes when its clock stops — by the run's `stop`
        // or its own `cancel`, or, for a paced conversation, by the conversation
        // returning — and a foreground one held the run open until then. Counted
        // down here, after the last turn this clock ran has been recorded, so a
        // foreground schedule is never "finished" with a turn still in flight.
        if !graph.is_background(&name) {
            live.finish();
        }
        if let Some(outcome) = outcome {
            let _ = outcomes.send((name, outcome));
        }
    })
}

fn descendants_of(root: &str, graph: &GraphConfig) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    loop {
        let added: Vec<String> = graph
            .members
            .iter()
            .filter(|(name, member)| {
                *name != root
                    && !found.contains(*name)
                    && member
                        .deps()
                        .iter()
                        .any(|dep| dep == root || found.contains(dep))
            })
            .map(|(name, _)| name.clone())
            .collect();
        if added.is_empty() {
            return found;
        }
        found.extend(added);
    }
}

// The chain reuses the same immutable run resources as its clock, plus the
// descendant and prior-success sets that define this iteration's eligibility.
#[allow(clippy::too_many_arguments)]
fn run_cron_chain(
    descendants: &BTreeSet<String>,
    graph: &GraphConfig,
    invocations: &BTreeMap<String, (Invocation, PathBuf)>,
    emitter: &Emitter,
    bounds: Bounds,
    outcomes: &mpsc::Sender<(String, Outcome)>,
    settled_successes: &Mutex<BTreeSet<String>>,
    live: &Arc<Foreground>,
    turns: &Arc<MemberTurns>,
) {
    let Ok(waves) = ready_order(graph) else {
        return;
    };
    let mut successful = settled_successes
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    successful.retain(|name| !descendants.contains(name));
    for wave in waves {
        // Once the last foreground member has finished, no member starts a new
        // turn — not from a clock, and not from here. The wave in flight when
        // that happened runs to its end and is recorded; the next never starts.
        if live.quiet() {
            return;
        }
        let runnable: Vec<String> = wave
            .into_iter()
            .filter(|name| descendants.contains(name))
            .filter(|name| {
                graph.members[name]
                    .deps()
                    .iter()
                    .all(|dep| successful.contains(dep))
            })
            .collect();
        // A chain member was counted finished where it was skipped in the
        // initial waves, so nothing is counted here.
        for (name, outcome) in run_wave(
            &runnable,
            invocations,
            emitter,
            bounds,
            turns,
            Some(live),
            &mut |_| {},
        ) {
            if outcome.is_success() {
                successful.insert(name.clone());
            }
            let _ = outcomes.send((name, outcome));
        }
    }
}

/// One lock per member, held for the length of each turn it takes.
///
/// A firing's chain and the initial waves run at the same time, so a trigger can
/// reach a member through the chain while that member's turn from its own wave
/// is still running. Two turns of one member share one scratch directory, and
/// what supervises a member is built on owning that directory alone: on Windows
/// the second turn's jobs are named from it, asks for a job already in use, and
/// is refused with "Access is denied", which kills the member. So the later turn
/// waits for the earlier one rather than running beside it.
struct MemberTurns(BTreeMap<String, Mutex<()>>);

impl MemberTurns {
    fn new<'a>(members: impl Iterator<Item = &'a String>) -> Self {
        Self(members.map(|name| (name.clone(), Mutex::new(()))).collect())
    }

    /// Wait for `member`'s turn, answering the guard that holds it — `None` for
    /// a member this run was not built with, which nothing can contend for.
    fn take(&self, member: &str) -> Option<std::sync::MutexGuard<'_, ()>> {
        self.0
            .get(member)
            .map(|turn| turn.lock().unwrap_or_else(|poisoned| poisoned.into_inner()))
    }
}

/// Run one wave of members concurrently.
///
/// `settled` is told each member's name the moment that member's outcome
/// arrives, while its siblings may still be running — which is the moment a
/// foreground member finishes, and the moment a paced sibling still in this
/// wave has to be able to learn about.
///
/// `stop_when_quiet` is a chain's: a member that waited on [`MemberTurns`] past
/// the run's quiescence has no turn left to take, because no chain starts once
/// the last foreground member has finished. It reports no outcome, as a member
/// the chain never reached does not. The initial waves pass `None`.
fn run_wave(
    wave: &[String],
    invocations: &BTreeMap<String, (Invocation, PathBuf)>,
    emitter: &Emitter,
    bounds: Bounds,
    turns: &Arc<MemberTurns>,
    stop_when_quiet: Option<&Arc<Foreground>>,
    settled: &mut dyn FnMut(&str),
) -> Vec<(String, Outcome)> {
    let (tx, rx) = mpsc::channel();
    let mut running = 0;
    // One thread per member — except that the sealed members of one domain
    // share one, and take their runs on it in wave order: they run one at a
    // time by design (`crate::sealed::turn_of`), and a shared thread is what
    // makes *which* of them runs first the wave's order rather than a race for
    // the domain's turn.
    let mut threads: Vec<(Option<String>, Vec<&String>)> = Vec::new();
    for name in wave {
        let Some((_, scratch)) = invocations.get(name) else {
            continue;
        };
        let domain = crate::sealed::of(scratch).map(|seal| seal.name().to_string());
        match threads
            .iter_mut()
            .find(|(of, _)| domain.is_some() && *of == domain)
        {
            Some((_, members)) => members.push(name),
            None => threads.push((domain, vec![name])),
        }
    }
    for (_, members) in threads {
        let members: Vec<_> = members
            .into_iter()
            .filter_map(|name| {
                let (invocation, scratch) = invocations.get(name)?;
                Some((
                    name.clone(),
                    invocation.clone(),
                    scratch.clone(),
                    member_emitter(emitter, name, invocation, scratch),
                ))
            })
            .collect();
        running += members.len();
        let tx = tx.clone();
        let (turns, stop_when_quiet) = (Arc::clone(turns), stop_when_quiet.cloned());
        std::thread::spawn(move || {
            for (name, invocation, scratch, member_emitter) in members {
                let _turn = turns.take(&name);
                if stop_when_quiet.as_ref().is_some_and(|live| live.quiet()) {
                    continue;
                }
                let outcome = member::run(&invocation, &member_emitter, bounds, &scratch);
                let _ = tx.send((name, outcome));
            }
        });
    }
    drop(tx);
    let mut outcomes = Vec::new();
    for _ in 0..running {
        if let Ok(outcome) = rx.recv() {
            settled(&outcome.0);
            outcomes.push(outcome);
        }
    }
    outcomes.sort_by(|a, b| a.0.cmp(&b.0));
    outcomes
}

/// Keep firing a scheduled member until its run is asked to stop.
///
/// A cron member's own settle is not the end of it: the schedule fires it again
/// after `every` seconds, `trigger` fires it now, and a match of the schedule's
/// own `reset_on` restarts the clock — the only restart there is, so a
/// member's cadence moves on what its author's document says and on nothing
/// an operator writes beside it.
// Every parameter is one thing a firing needs and none is derivable from
// another: its schedule, identity and invocation, event sink, bounds, scratch
// and signals, plus the liveness gate and successful-chain callback. Bundling
// them would name the same values twice.
#[allow(clippy::too_many_arguments)]
fn cron(
    schedule: &crate::config::Schedule,
    first_span: Duration,
    name: &str,
    invocation: &Invocation,
    emitter: &Emitter,
    bounds: Bounds,
    scratch: &Path,
    signals: &Path,
    live: &Foreground,
    mut on_success: impl FnMut(),
) -> Option<Outcome> {
    let stop = signals.join(STOP_FILE);
    // A member-scoped `cancel` stops this member alone; the whole-run `stop`
    // above stops every one of them.
    let own_stop = signals.join(format!("{name}.{STOP_FILE}"));
    let trigger = signals.join(format!("{name}.trigger"));
    // A finish fires nothing further either: the firing it found in flight ran
    // to its end inside `member::run`, which reported it cancelled.
    let stopped = || stop.exists() || own_stop.exists() || finish_requested(scratch);
    // The schedule's own `reset_on`, when it declares one — see
    // [`crate::resets`].
    let reset_on = crate::scheduled::of(scratch).and_then(|clocks| clocks.schedule_reset.clone());
    let restart = crate::resets::Restart::of(match &invocation.launch {
        invoke::Launch::Judge(launch) => &launch.task,
        invoke::Launch::Harness(launch) => &launch.prompt,
    });
    let mut last = None;
    // The interval this clock is currently counting down — `first_span` while it
    // owes the member a first turn, and the cadence after that
    // — and the moment it started counting. A span measured against `elapsed`
    // rather than a deadline computed by `Instant + Duration`: the interval comes
    // from a document, and that addition *panics* on a sum the platform cannot
    // represent, while comparing two `Duration`s is total for every value a
    // document can carry.
    let mut interval = first_span;
    let mut counting_since = crate::clock::SpanStart::now();
    loop {
        std::thread::sleep(TICK);
        // Again, after the sleep: a cancel that landed while this member slept
        // has to beat a trigger that landed beside it. Read only at the top, a
        // `cancel` and a `trigger` arriving inside the same tick let the trigger
        // win, and the member spent a paid turn *after* an operator stopped it.
        if stopped() {
            break;
        }
        if live.quiet() {
            break;
        }
        // The wait in progress, restarted by a matching envelope, naming it —
        // so a reset before the first turn restores the whole of `start_after`
        // rather than quietly promoting the member to its steady cadence.
        if let Some(cause) = reset_on.as_ref().and_then(crate::resets::ResetOn::take) {
            counting_since = restart.announce(
                emitter,
                member::as_payload(&crate::event::CronReset {
                    domain: None,
                    scheduled_note: None,
                    cause: Some(cause),
                }),
            );
            continue;
        }
        let fired = if trigger.exists() {
            let _ = std::fs::remove_file(&trigger);
            true
        } else {
            counting_since.elapsed() >= interval
        };
        if !fired {
            continue;
        }
        emitter.emit(EventKind::CronFired, Map::new());
        let outcome = member::run(invocation, emitter, bounds, scratch);
        if outcome.is_success() {
            on_success();
        }
        last = Some(outcome);
        // A two-party member's firing was its whole conversation, paced from
        // inside by the same schedule — see [`crate::judge::Pace`] — so the
        // clock that opened it has nothing left to fire: the schedule starts
        // no second conversation.
        if matches!(invocation.launch, invoke::Launch::Judge(_)) {
            break;
        }
        interval = Duration::from_secs(schedule.every);
        counting_since = crate::clock::SpanStart::now();
    }
    last
}

/// The span a clock counts down before the first turn it is responsible for.
///
/// `start_after` when that turn is still ahead of it, and `every` when the turn
/// already happened in the wave that started the member — a clock handed a
/// schedule that fired at t=0 owes the cadence rather than a delay. Every span
/// after this one is the cadence, whichever this was.
fn first_span(schedule: &crate::config::Schedule, schema: u32) -> Duration {
    Duration::from_secs(match schedule.first_turn_after(schema) {
        0 => schedule.every,
        waited => waited,
    })
}

/// One member's outcome, as the run record keeps it.
fn describe(outcome: &Outcome) -> MemberOutcome {
    match outcome {
        Outcome::Settled => MemberOutcome::Settled,
        Outcome::Incomplete => MemberOutcome::Incomplete,
        Outcome::Died(died) => MemberOutcome::Died(died.rule),
        Outcome::Unstartable(reason) => MemberOutcome::Unstartable(reason.clone()),
    }
}

/// Put the graph's `env` block into **this process's** environment.
///
/// The contract says a graph's `env` is "exported to every member process", and
/// **no member is a process**: both kinds run here, and the harness each of them
/// starts — onejudge's `oneharness run` per side, or the harness
/// `oneharness_core` spawns for a single-sided turn — inherits this environment.
/// So the block has to be on this process for either member to receive what the
/// contract promises it: `ONEHARNESS_BIN_<ID>`, a proxy, a credential path.
///
/// This is also what makes a `RunRequest` need no environment layer of its own.
/// The `Command` that a single-sided member's turn used to be was built with
/// `env_remove(PROCESS_WIDE_HARNESS_ENV).envs(graph_env)`; that is byte for byte
/// what the two statements below do, once, to the process both engines read.
///
/// Once, here, before the first member thread starts, and never again: an
/// environment is process-wide, so a per-member write would race every sibling's
/// spawn. That is exactly why nothing per-member is exported at all — a member's
/// `mode` and its scratch stamp are stamped into the files `crate::invoke` writes
/// instead. A graph's block is safe to export because it is one block for the
/// whole graph, decided before anything runs.
///
/// `PROCESS_WIDE_HARNESS_ENV` is removed first for the reason that constant
/// gives, and re-added when the graph's own block asks for it.
///
/// # Errors
///
/// [`Error::InvalidConfig`] naming the pair that cannot be a variable.
/// `std::env::set_var` answers a name or value it cannot represent by
/// *panicking*, and a graph is external input, so every pair is checked against
/// the same rule [`crate::config::validate`] applies — here too, and not only
/// there, because a panic reached through a second door is still a document
/// taking the run down.
fn export(block: &BTreeMap<String, String>, env: &BTreeMap<String, String>) -> Result<(), Error> {
    let expanded: Vec<(&String, String)> = block
        .iter()
        .map(|(key, value)| (key, expand(value, env)))
        .collect();
    for (key, value) in &expanded {
        if key.is_empty() || key.contains('=') || key.contains('\0') || value.contains('\0') {
            return Err(Error::InvalidConfig(format!(
                "env {key:?}: an environment variable name cannot be empty or contain '=' or a \
                 NUL, and neither a name nor a value may carry one — this pair is exported to \
                 every member"
            )));
        }
    }
    std::env::remove_var(invoke::PROCESS_WIDE_HARNESS_ENV);
    for (key, value) in expanded {
        std::env::set_var(key, value);
    }
    Ok(())
}

/// Name oneharness's state root as it resolves, so every member's control
/// socket is fitted to the address it is really bound at.
///
/// oneharness fits a socket's file name to the platform's `sun_path` budget
/// against the store directory it is handed, then binds through the *resolved*
/// directory. Where the root is reached through a symlink — on macOS `/tmp` and
/// `/var` both are, into `/private` — the bound address comes out longer than the
/// one that was budgeted, and the bind is refused: a single-sided member dies
/// unstartable, and a two-party member's sides lose their lever, for control
/// they merely asked for. Neither engine is handed a store — onejudge passes no
/// `--session-dir` and resolves the same default the run does — so the one
/// place both read it is this process's environment, and the one moment it can
/// be written is this one, after the graph's own block and before the first
/// member thread starts (see [`export`] for why only then).
///
/// The root is oneharness's own default, read back off the store it resolves,
/// and is rewritten only when resolving it changes it, to the same directory
/// spelled the way it is bound. Only its existing part is resolved, so nothing
/// is created here. Unix only: elsewhere there is no `sun_path` to overrun.
fn settle_session_store() {
    if !cfg!(unix) {
        return;
    }
    let Some(store) = oneharness_core::io::session::resolve_dir(None) else {
        return;
    };
    let Some(root) = store.parent().and_then(Path::parent) else {
        return;
    };
    let resolved = crate::control::resolve_existing(root);
    if resolved != root {
        std::env::set_var("XDG_STATE_HOME", resolved);
    }
}

/// The `oneharness` binary a run drives, overridable so a test — or a host with
/// a pinned install — can name its own.
///
/// There is no companion for `onejudge`: `docs/contract.md` runs that one through
/// its library, so no build of this crate has a `onejudge` binary to point at.
pub const ONEHARNESS_BIN_ENV: &str = "ONEAGENTGRAPH_ONEHARNESS_BIN";

/// The `oneharness` binary a run drives, as `env` names it: the one
/// [`ONEHARNESS_BIN_ENV`] gives, else `oneharness` on `PATH`. A bar fingerprint
/// asks the same one, so it resolves a judge's config as that judge's run would.
#[must_use]
pub fn oneharness_bin(env: &BTreeMap<String, String>) -> String {
    env.get(ONEHARNESS_BIN_ENV)
        .cloned()
        .unwrap_or_else(|| "oneharness".into())
}

/// Expand `${VAR}` references in a graph's `env` value.
///
/// The contract shows `${HOME}`, so this is the shell-shaped spelling an author
/// expects. An unset variable expands to nothing rather than to its own name:
/// a path with an empty segment fails visibly where a literal `${HOME}` would be
/// created as a directory called that.
#[must_use]
pub fn expand(value: &str, env: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(open) = rest.find("${") {
        out.push_str(&rest[..open]);
        let after = &rest[open + 2..];
        match after.find('}') {
            Some(close) => {
                out.push_str(env.get(&after[..close]).map_or("", String::as_str));
                rest = &after[close + 1..];
            }
            None => {
                rest = &rest[open..];
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Write the run record under `root`, the run's own directory, replacing whatever
/// was there **whole**.
///
/// The record is read by other processes while the run is still writing it —
/// `trigger`, `cancel`, `interrupt` and `history` all read it to
/// learn which members a live run has — so it is never rewritten in place: an
/// in-place write truncates first, and a reader landing in that window read an
/// empty file and reported a live run as missing. See `replace_whole` in this module.
///
/// Public for the one reason a reader can check: it is the store's only
/// writer, and a run rewrites its record just three times — so a journey that
/// proves a reader never sees half a record has to drive this writer
/// continuously itself, and a second copy of it there would prove only the copy.
///
/// # Errors
///
/// [`Error::InvalidConfig`] when the record cannot be rendered or written.
pub fn write_record(root: &Path, record: &Record) -> Result<(), Error> {
    let path = root.join(RECORD_FILE);
    let rendered = serde_json::to_string_pretty(record)
        .map_err(|err| Error::InvalidConfig(format!("cannot render the run record: {err}")))?;
    replace_whole(&path, rendered.as_bytes())
        .map_err(|err| Error::InvalidConfig(format!("cannot write {}: {err}", path.display())))
}

// The replace-and-read contract for a record another process reads while this
// one rewrites it — the run record and each member's turn-control record.
//
// **The writer**, [`replace_whole`], never writes the name in place and never
// removes it. It writes the whole new record to a sibling unique to this
// process and call, then — holding the record's lock exclusively — renames the
// sibling onto the name, and releases the lock once the rename has returned.
// The lock is a file of its own beside the record, `.<record>.lock`
// ([`lock_path`]); the writer creates it before the record's first rename and
// nothing ever replaces or removes it, so it is one file for the record's
// whole life. The rename is the one that replaces a name in a single call:
//
// - On Unix `rename(2)`.
// - On Windows `SetFileInformationByHandle(FileRenameInfoEx)` with
//   `FILE_RENAME_FLAG_POSIX_SEMANTICS | FILE_RENAME_FLAG_REPLACE_IF_EXISTS`
//   ([`rename_over`]), and deliberately not `std::fs::rename`, which (as of the
//   1.97 toolchain this crate pins) tries a classic `MoveFileExW` replace first.
//   A volume that cannot rename with POSIX semantics (FAT, some network shares,
//   Windows before 10 1607) gets no classic fallback: the write is refused with
//   an error naming the record, and the whole record already there is left as
//   it was — see [`rename_over`].
//
// **Why the lock and not the rename alone.** A single rename call is not a
// promise that a concurrent *open* of the name finds a file at every instant of
// it. On Windows it does not: with the POSIX-semantics rename above, an open
// racing it on the CI's NTFS volume was answered `ERROR_FILE_NOT_FOUND` once in
// 200 reads (`cross (windows-latest)`, job 128752439322), and a reader took that
// for a run that does not exist. So the reader does not rely on the rename
// being instantaneous; it relies on never opening the name while one is in
// progress.
//
// **The reader**, [`read_whole`], takes the record's lock *shared*
// ([`lock_shared`]), opens the name, and releases the lock; then it reads the
// whole file through the handle it opened. While a writer holds the lock the
// shared request waits for it — a wait on the kernel's lock, granted the
// instant the writer's rename has returned, not an attempt that can come back
// empty — so the open always lands on the name before a rename or after one,
// never inside one. Readers share the lock, so they never wait on each other.
// The open shares read, write and *delete* ([`open_shared`]): releasing the lock
// before reading lets the next rename land while this handle is open — Windows
// refuses a rename over a file opened without sharing deletion — and the handle
// goes on reading the file it opened, so a read a replacement lands under still
// returns the whole record from before it. What the reader does with a
// refusal is decided by what the refusal means:
//
// - *Absent* (`NotFound`) is a run or a turn that recorded nothing: the writer
//   never removes the name, and no open happens inside a rename, so a
//   replacement in flight never makes it absent.
// - *Anything else* is the file's own, and the caller reports it naming the
//   file — never as an absent record.
//
// A record with no lock file beside it is one no writer of this build has
// begun to write when the reader looked: either nothing is recorded yet — its
// first write creates the lock before the name exists, and a name that appears
// appears whole — or it was written by an earlier build. Either may have such a
// writer begin the instant after the reader looked, so the reader opens it
// without the lock and, when that open is refused, looks for the lock again
// ([`read_opened`]). Every writer creates the lock before it touches the name,
// so a refusal met inside a replacement that began after the first look finds
// the lock there, and the open is made once more under it, where no
// replacement can be in flight; with still no lock beside it, the refusal is
// the record's own. That second open is not a retry against a window: it is
// made under the lock, and its answer stands. The reader never creates the
// lock itself, so it writes nothing to a store it only reads, and a store it
// cannot write reads as it always did.
//
// So no reader reports a run or a turn control as missing because a writer was
// replacing it, and none reads a partial. `history::show` and `control::record`
// are the two readers, and every verb that acts on a live run reads through one
// of them.

/// Read the whole of `path`, a record [`replace_whole`] replaces, under the
/// replace-and-read contract above: one open under the record's shared lock,
/// and the whole file read through it.
///
/// # Errors
///
/// `NotFound` when nothing is recorded there, and otherwise the refusal the
/// lock, the open or the read met.
pub(crate) fn read_whole(path: &Path) -> std::io::Result<String> {
    #[cfg(feature = "test-doubles")]
    read_during_replace::at_read(path)?;
    let raw = read_opened(path);
    #[cfg(feature = "test-doubles")]
    let raw = {
        let finished = read_during_replace::finish();
        raw.and_then(|raw| finished.map(|()| raw))
    };
    raw
}

/// Open `path` under its record's shared lock, release the lock, and read the
/// whole file through the handle.
///
/// A record with no lock beside it is opened without one, and when that open
/// is refused the lock is looked for again: a writer creates the lock before
/// it touches the name, so a refusal met inside a replacement that began after
/// the first look always finds the lock there, and the open is made once more
/// under it — where no replacement can be in flight, so its answer stands. A
/// refusal with still no lock beside it is the record's own.
fn read_opened(path: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let open = |lock: Option<std::fs::File>| {
        let opened = open_shared(path);
        #[cfg(feature = "test-doubles")]
        read_during_replace::reached();
        drop(lock);
        opened
    };
    let mut file = match lock_shared(path)? {
        Some(lock) => open(Some(lock))?,
        None => match open(None) {
            Ok(file) => file,
            Err(unlocked) => match lock_shared(path)? {
                Some(lock) => open(Some(lock))?,
                None => return Err(unlocked),
            },
        },
    };
    #[cfg(feature = "test-doubles")]
    replace_under_read::land(path)?;
    let mut raw = String::new();
    file.read_to_string(&mut raw)?;
    Ok(raw)
}

/// The lock file beside the record at `path`: `.<record>.lock` in the same
/// directory.
fn lock_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(format!(".{name}.lock"))
}

/// Take the shared lock of the record at `path`, waiting while a writer holds
/// it exclusively, or `None` when there is no lock file beside the record yet —
/// see the contract above, and [`read_opened`] for what a reader does then.
///
/// The lock is first asked for without waiting, so that a reader that does
/// have to wait is one the suite's [`read_during_replace`] lever can see
/// waiting; either way the lock is held when this returns.
fn lock_shared(path: &Path) -> std::io::Result<Option<std::fs::File>> {
    let lock = match std::fs::File::open(lock_path(path)) {
        Ok(lock) => lock,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            #[cfg(feature = "test-doubles")]
            read_during_replace::at_no_lock(path)?;
            return Ok(None);
        }
        Err(err) => return Err(err),
    };
    match lock.try_lock_shared() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            #[cfg(feature = "test-doubles")]
            read_during_replace::reached();
            lock.lock_shared()?;
        }
        Err(std::fs::TryLockError::Error(err)) => return Err(err),
    }
    Ok(Some(lock))
}

/// Open `path` for reading without standing in the way of a replacement: on
/// Windows the open shares read, write and delete, so the writer's rename lands
/// while this handle is open. `std`'s default share mode is the same today; it
/// is spelled out because the contract above depends on it.
fn open_shared(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
    }
    options.open(path)
}

/// The suite's lever on the replace-and-read contract: a replacement landed by
/// the writer's own [`replace_whole`] at the one instant between a reader's
/// open and its read — the window a concurrent writer hits only some of the
/// time — forced with no clock, on every host.
///
/// `ONEAGENTGRAPH_FIXTURE_REPLACE_UNDER_READ=<file name>=<replacement>` makes
/// this process's first read through [`read_whole`] of a record by that file
/// name — `record.json`, `control.json` — replace the record with the bytes of
/// the file at `<replacement>` after opening it and before reading it. The
/// reader then reads through the handle it already holds, exactly as it does
/// when a real writer lands there. A replacement the open stood in the way of
/// fails the read with the rename's refusal, so a reader that stopped a rename
/// landing — on Windows, one that opened without sharing deletion — is caught,
/// and so is one that kept the record's lock past its open, on which the
/// writer would wait forever.
/// Compiled only under `test-doubles`; no shipped build reads the variable.
#[cfg(feature = "test-doubles")]
mod replace_under_read {
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Land the requested replacement under the read of `path`, once.
    pub(super) fn land(path: &Path) -> std::io::Result<()> {
        static LANDED: AtomicBool = AtomicBool::new(false);
        let Ok(request) = std::env::var("ONEAGENTGRAPH_FIXTURE_REPLACE_UNDER_READ") else {
            return Ok(());
        };
        let Some((name, replacement)) = request.split_once('=') else {
            return Ok(());
        };
        if path.file_name().is_none_or(|file| file != name) || LANDED.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        super::replace_whole(path, &std::fs::read(replacement)?)
    }
}

/// The suite's lever on the lock: a read that arrives while the writer's
/// replacement is in progress, with the name missing — the instant a Windows
/// rename exposed to an open — forced with no clock, on every host.
///
/// Two variables start it, each at its own point of the read, and each names
/// a record by its file name — `record.json`, `control.json` — and a file
/// holding the replacement's bytes, as `<file name>=<replacement>`:
///
/// - `ONEAGENTGRAPH_FIXTURE_READ_DURING_REPLACE` starts it as this process's
///   first read through [`read_whole`] of that record begins.
/// - `ONEAGENTGRAPH_FIXTURE_REPLACE_AFTER_NO_LOCK` starts it the first time
///   this process's reader of that record finds no lock file beside it — a
///   record an earlier build wrote — so the replacement begins after the
///   reader has looked for the lock and before it opens the name.
///
/// Either way the replacement runs on a thread of its own through the
/// production [`replace_whole`]. That writer takes the record's lock as it
/// always does — creating the lock file when there is none — and inside it
/// removes the name before renaming onto it, so the name is missing for as
/// long as this lever holds it there: until the reader has either waited on
/// the record's lock or opened the name. Only then does it rename, release the
/// lock, and let the read go on. A reader that honours the lock reads the
/// replacement whole; one that opens the name without it meets the missing
/// name. Compiled only under `test-doubles`; no shipped build reads either
/// variable.
#[cfg(feature = "test-doubles")]
mod read_during_replace {
    use std::cell::RefCell;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Mutex, PoisonError};

    /// What the writer thread holds the name missing with: where to say the
    /// name is gone, and where the reader says it has arrived.
    struct Gap {
        missing: mpsc::Sender<()>,
        arrived: mpsc::Receiver<()>,
    }

    thread_local! {
        /// Set on the lever's writer thread alone, and taken by its rename.
        static GAP: RefCell<Option<Gap>> = const { RefCell::new(None) };
    }

    /// Where the reader says it has arrived — at the lock, or at the name.
    static ARRIVED: Mutex<Option<mpsc::Sender<()>>> = Mutex::new(None);

    /// The replacement in progress under this process's read, if one started.
    static WRITER: Mutex<Option<std::thread::JoinHandle<std::io::Result<()>>>> = Mutex::new(None);

    /// The read of `path` is beginning.
    pub(super) fn at_read(path: &Path) -> std::io::Result<()> {
        static STARTED: AtomicBool = AtomicBool::new(false);
        start(path, "ONEAGENTGRAPH_FIXTURE_READ_DURING_REPLACE", &STARTED)
    }

    /// The reader of `path` found no lock file beside it.
    pub(super) fn at_no_lock(path: &Path) -> std::io::Result<()> {
        static STARTED: AtomicBool = AtomicBool::new(false);
        start(
            path,
            "ONEAGENTGRAPH_FIXTURE_REPLACE_AFTER_NO_LOCK",
            &STARTED,
        )
    }

    /// Start the replacement `variable` asks for, once, and return once its
    /// writer holds the record's lock with the name missing — or once it has
    /// failed, which [`finish`] reports.
    fn start(path: &Path, variable: &str, started: &AtomicBool) -> std::io::Result<()> {
        let Ok(request) = std::env::var(variable) else {
            return Ok(());
        };
        let Some((name, replacement)) = request.split_once('=') else {
            return Ok(());
        };
        if path.file_name().is_none_or(|file| file != name) || started.swap(true, Ordering::SeqCst)
        {
            return Ok(());
        }
        let bytes = std::fs::read(replacement)?;
        let (missing, gone) = mpsc::channel();
        let (arrive, arrived) = mpsc::channel();
        *ARRIVED.lock().unwrap_or_else(PoisonError::into_inner) = Some(arrive);
        let path = path.to_path_buf();
        let writer = std::thread::spawn(move || {
            GAP.with(|gap| *gap.borrow_mut() = Some(Gap { missing, arrived }));
            super::replace_whole(&path, &bytes)
        });
        *WRITER.lock().unwrap_or_else(PoisonError::into_inner) = Some(writer);
        // A writer that failed before the gap drops its sender, which ends
        // this wait too.
        let _ = gone.recv();
        Ok(())
    }

    /// The reader has arrived at the record's lock or at its name.
    pub(super) fn reached() {
        if let Some(arrive) = ARRIVED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            let _ = arrive.send(());
        }
    }

    /// On the lever's writer thread, inside the record's lock: remove the name
    /// at `to` and hold it missing until the reader arrives. Anywhere else,
    /// nothing.
    pub(super) fn gap(to: &Path) -> std::io::Result<()> {
        let Some(gap) = GAP.with(|gap| gap.borrow_mut().take()) else {
            return Ok(());
        };
        std::fs::remove_file(to)?;
        let _ = gap.missing.send(());
        let _ = gap.arrived.recv();
        Ok(())
    }

    /// Wait for a replacement this process started to finish, and say how it
    /// went; `Ok` when none started.
    pub(super) fn finish() -> std::io::Result<()> {
        ARRIVED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(writer) = WRITER.lock().unwrap_or_else(PoisonError::into_inner).take() else {
            return Ok(());
        };
        writer
            .join()
            .map_err(|_| std::io::Error::other("the replacement under the read panicked"))?
    }
}

/// Replace `path` with `bytes` so that a concurrent reader opens either the file
/// that was there or the whole of this one — never an empty, partial or absent
/// one.
///
/// The writer half of the replace-and-read contract above. The bytes go to a
/// sibling first and are renamed onto `path` by [`rename_over`] while this
/// holds the record's lock exclusively, where an in-place write truncates and
/// then fills. The sibling's name is unique to this process and this call, so
/// two writers in one run — member threads rewriting their own control records
/// — never share one; the lock serializes their renames with each other and
/// with every reader's open.
pub(crate) fn replace_whole(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let partial = path.with_file_name(format!(
        ".{name}.{}.{}.partial",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let replaced = std::fs::write(&partial, bytes).and_then(|()| {
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path(path))?;
        lock.lock()?;
        rename_over(&partial, path)
        // Dropping `lock` closes it, which releases the lock.
    });
    if replaced.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    replaced
}

/// Rename `from` onto `to` in one step — the writer half of the replace-and-read
/// contract above — or refuse, leaving the record at `to` as it was.
///
/// The one rename is [`rename_once`]: `rename(2)` on Unix, and on Windows the
/// POSIX-semantics rename and nothing else. What a refusal of it means is read
/// from its Windows error code ([`rename_refusal`]):
///
/// - *Held*: a holder of `to` that is not this crate's — this crate's readers
///   always share deletion — opened it without sharing deletion, which refuses
///   any rename over it for as long as it holds it. That refusal is the
///   writer's, never a reader's, so it is retried, a bounded number of times,
///   rather than failing the run's write; readers meanwhile go on reading the
///   whole record from before it.
/// - *Unsupported*: the volume cannot rename with POSIX semantics at all (FAT,
///   some network shares, Windows before 10 1607). There is **no fallback** to
///   `std::fs::rename`: the classic replace it would make is the very one that
///   leaves the name missing for an instant under a reader. The write is
///   refused instead, with an error naming the record and why, and the record
///   at `to` stays the whole one that was there — the rename never happened,
///   and [`replace_whole`] removes its sibling.
///
/// Unix answers neither, because its rename replaces a name in one step even
/// under an open reader, so there every refusal is returned as it came.
fn rename_over(from: &Path, to: &Path) -> std::io::Result<()> {
    const ATTEMPTS: u32 = 50;
    let mut attempt = 1;
    loop {
        match rename_once(from, to) {
            Err(err) if rename_refusal(&err) == Some(Refusal::Held) && attempt < ATTEMPTS => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err) if rename_refusal(&err) == Some(Refusal::Unsupported) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    format!(
                        "this volume cannot replace {} with POSIX rename semantics, which a \
                         whole read of it depends on, so the record there is left as it was \
                         ({err})",
                        to.display()
                    ),
                ));
            }
            done => return done,
        }
    }
}

/// One rename of `from` onto `to`, which the suite's [`rename_refusal_fixture`]
/// can answer as Windows answers it, and its [`read_during_replace`] lever can
/// hold open with the name missing.
fn rename_once(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(feature = "test-doubles")]
    if let Some(refusal) = rename_refusal_fixture::refusal(to) {
        return Err(refusal);
    }
    #[cfg(feature = "test-doubles")]
    read_during_replace::gap(to)?;
    #[cfg(windows)]
    return rename_posix(from, to);
    #[cfg(not(windows))]
    return std::fs::rename(from, to);
}

/// What a refused rename onto a record means to its writer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    /// Another holder has the record open without sharing deletion.
    Held,
    /// The volume cannot rename with POSIX semantics.
    Unsupported,
}

/// The file system has no rename-by-handle at all.
const ERROR_INVALID_FUNCTION: u32 = 1;
/// A holder of the target opened it without sharing deletion (also how a
/// read-only or delete-pending target answers).
const ERROR_ACCESS_DENIED: u32 = 5;
/// A holder of the target, or of the sibling, refuses the sharing a rename needs.
const ERROR_SHARING_VIOLATION: u32 = 32;
/// The volume does not support POSIX-semantics renames.
const ERROR_NOT_SUPPORTED: u32 = 50;
/// A system that predates `FileRenameInfoEx` or its POSIX flag rejects it.
const ERROR_INVALID_PARAMETER: u32 = 87;

/// What `err`, a refused rename, means — decided by its Windows error code, so
/// only on Windows, or in the suite's build for a refusal its
/// [`rename_refusal_fixture`] made, on any host.
///
/// The codes are this module's rather than `windows-sys`'s so this compiles on
/// every host; the Windows leg holds each one to `windows-sys`'s definition.
fn rename_refusal(err: &std::io::Error) -> Option<Refusal> {
    #[cfg(feature = "test-doubles")]
    let injected = rename_refusal_fixture::code(err);
    #[cfg(not(feature = "test-doubles"))]
    let injected = None;
    let code = injected.or_else(|| {
        cfg!(windows)
            .then(|| err.raw_os_error())
            .flatten()
            .and_then(|code| u32::try_from(code).ok())
    })?;
    match code {
        ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION => Some(Refusal::Held),
        ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED | ERROR_INVALID_PARAMETER => {
            Some(Refusal::Unsupported)
        }
        _ => None,
    }
}

/// The suite's lever on the writer's refusals: a rename answered as Windows
/// answers it, on any host and with no clock.
///
/// `ONEAGENTGRAPH_FIXTURE_RENAME_REFUSAL=<file name>=<landed>@<code>` lets this
/// process's first `<landed>` renames onto a record by that file name —
/// `record.json`, `control.json` — through, and answers every later one with a
/// refusal carrying the Windows error `code`. [`rename_refusal`] classifies that
/// code exactly as it classifies the system's own on Windows, so a journey
/// drives the very decision a Windows writer makes — `50`, `ERROR_NOT_SUPPORTED`,
/// is the volume that cannot rename with POSIX semantics. Compiled only under
/// `test-doubles`; no shipped build reads the variable.
#[cfg(feature = "test-doubles")]
mod rename_refusal_fixture {
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::OnceLock;

    /// The Windows error code an injected refusal carries.
    #[derive(Debug)]
    struct Injected(u32);

    impl std::fmt::Display for Injected {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(
                f,
                "Windows error {} (oneagentgraph-fixture:rename-refusal)",
                self.0
            )
        }
    }

    impl std::error::Error for Injected {}

    /// What a journey asked for: which record, how many renames land, which code.
    struct Request {
        name: String,
        landed: u64,
        code: u32,
    }

    /// The refusal this rename onto `to` is to meet, once the requested renames
    /// have landed.
    pub(super) fn refusal(to: &Path) -> Option<std::io::Error> {
        static REQUESTED: OnceLock<Option<Request>> = OnceLock::new();
        static SEEN: AtomicU64 = AtomicU64::new(0);
        let request = REQUESTED
            .get_or_init(|| {
                let request = std::env::var("ONEAGENTGRAPH_FIXTURE_RENAME_REFUSAL").ok()?;
                let (name, held) = request.rsplit_once('=')?;
                let (landed, code) = held.split_once('@')?;
                Some(Request {
                    name: name.to_string(),
                    landed: landed.parse().ok()?,
                    code: code.parse().ok()?,
                })
            })
            .as_ref()?;
        let named = to
            .file_name()
            .is_some_and(|file| file == request.name.as_str());
        (named && SEEN.fetch_add(1, Ordering::SeqCst) >= request.landed)
            .then(|| std::io::Error::other(Injected(request.code)))
    }

    /// The code a refusal [`refusal`] made carries.
    pub(super) fn code(err: &std::io::Error) -> Option<u32> {
        err.get_ref()?
            .downcast_ref::<Injected>()
            .map(|injected| injected.0)
    }
}

/// `absolute`, a normalized absolute Windows path in UTF-16, as the verbatim
/// (`\\?\`) path that names it.
///
/// `SetFileInformationByHandle` takes the rename's target as given and applies
/// no long-path handling of its own, so a plain `C:\…` name longer than
/// `MAX_PATH` is refused with `ERROR_FILENAME_EXCED_RANGE` — an over-long run
/// id makes one. The verbatim form has no such limit, and it is the one
/// `std::fs::rename` hands the same call. `\\?\` and `\??\` paths are kept,
/// `\\.\` becomes `\\?\`, a UNC `\\server\share` becomes
/// `\\?\UNC\server\share`, and a drive path gains the prefix.
#[cfg(any(windows, test))]
fn verbatim(absolute: &[u16]) -> Vec<u16> {
    let wide = |text: &str| text.encode_utf16().collect::<Vec<u16>>();
    let (prefix, rest) =
        if absolute.starts_with(&wide(r"\\?\")) || absolute.starts_with(&wide(r"\??\")) {
            (Vec::new(), absolute)
        } else if absolute.starts_with(&wide(r"\\.\")) {
            (wide(r"\\?\"), &absolute[4..])
        } else if absolute.starts_with(&wide(r"\\")) {
            (wide(r"\\?\UNC\"), &absolute[2..])
        } else if absolute.get(1) == Some(&u16::from(b':')) {
            (wide(r"\\?\"), absolute)
        } else {
            (Vec::new(), absolute)
        };
    [prefix.as_slice(), rest].concat()
}

/// One `SetFileInformationByHandle(FileRenameInfoEx)` of `from` onto `to`, with
/// `FILE_RENAME_FLAG_POSIX_SEMANTICS | FILE_RENAME_FLAG_REPLACE_IF_EXISTS`.
// llmlint: ignore-block[changed_behavior_has_e2e] this body compiles only for
// Windows. Linux's `check` never compiles it; the rename it performs is what the
// concurrent-read journeys and the replace-under-read journeys in
// `tests/e2e/verbs.rs` and `tests/e2e/interrupt.rs` drive on every leg, Windows
// included, and how its refusals are decided is driven on every host through
// `rename_refusal`.
#[cfg(windows)]
fn rename_posix(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileRenameInfoEx, SetFileInformationByHandle, DELETE, FILE_RENAME_INFO, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    use windows_sys::Win32::System::WindowsProgramming::{
        FILE_RENAME_FLAG_POSIX_SEMANTICS, FILE_RENAME_FLAG_REPLACE_IF_EXISTS,
    };
    let too_long = || std::io::Error::from(std::io::ErrorKind::InvalidFilename);
    let source = std::fs::OpenOptions::new()
        .access_mode(DELETE)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(from)?;
    let absolute: Vec<u16> = std::path::absolute(to)?.as_os_str().encode_wide().collect();
    let name = verbatim(&absolute);
    let name_bytes = name.len() * size_of::<u16>();
    // The structure, its name, and the terminating NUL the zeroed buffer
    // already holds, in a buffer aligned for the structure's handle field.
    let size = std::mem::offset_of!(FILE_RENAME_INFO, FileName) + name_bytes + size_of::<u16>();
    let mut buffer = vec![0u64; size.div_ceil(size_of::<u64>())];
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: `buffer` is zeroed, aligned to 8 — `FILE_RENAME_INFO`'s own
    // alignment — and at least `size` bytes, which holds the structure up to
    // `FileName` plus `name` and its NUL, so every write below is in bounds.
    unsafe {
        (*info).Anonymous.Flags =
            FILE_RENAME_FLAG_REPLACE_IF_EXISTS | FILE_RENAME_FLAG_POSIX_SEMANTICS;
        (*info).RootDirectory = std::ptr::null_mut();
        (*info).FileNameLength = u32::try_from(name_bytes).map_err(|_| too_long())?;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            (&raw mut (*info).FileName).cast::<u16>(),
            name.len(),
        );
    }
    // SAFETY: `source` is an open handle with `DELETE` access, and `buffer`
    // holds a `FILE_RENAME_INFO` of `size` bytes built above, alive for the call.
    let renamed = unsafe {
        SetFileInformationByHandle(
            source.as_raw_handle(),
            FileRenameInfoEx,
            buffer.as_ptr().cast(),
            u32::try_from(size).map_err(|_| too_long())?,
        )
    };
    if renamed == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}
// llmlint: ignore-end[changed_behavior_has_e2e]

/// The exit code a run failed to start with.
#[must_use]
pub fn refusal_exit() -> i32 {
    EXIT_INVALID_CONFIG
}

/// Writes each envelope to the caller's sink *and* the run's own events file.
///
/// The file is the run record's evidence and the sink is the view: `--detach`
/// and `history` read the first, a terminal reads the second, and neither can
/// be the only copy.
struct Tee {
    sink: Box<dyn std::io::Write + Send>,
    file: std::fs::File,
}

impl std::io::Write for Tee {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let _ = self.file.write_all(buf);
        self.sink.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        let _ = self.file.flush();
        self.sink.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(document: &str) -> GraphConfig {
        crate::yaml::from_str(document).expect("a graph")
    }

    /// The codes [`rename_refusal`] decides on are Windows' own, held to
    /// `windows-sys` on the leg where that crate is linked.
    #[cfg(windows)]
    #[test]
    fn the_rename_refusal_codes_are_windows_own() {
        use windows_sys::Win32::Foundation as win;
        assert_eq!(ERROR_INVALID_FUNCTION, win::ERROR_INVALID_FUNCTION);
        assert_eq!(ERROR_ACCESS_DENIED, win::ERROR_ACCESS_DENIED);
        assert_eq!(ERROR_SHARING_VIOLATION, win::ERROR_SHARING_VIOLATION);
        assert_eq!(ERROR_NOT_SUPPORTED, win::ERROR_NOT_SUPPORTED);
        assert_eq!(ERROR_INVALID_PARAMETER, win::ERROR_INVALID_PARAMETER);
    }

    /// The rename's target is named verbatim, so an over-long one is not
    /// refused for its length: a drive path and a UNC path gain their prefix,
    /// and a path already verbatim is kept.
    #[test]
    fn a_rename_target_is_named_verbatim() {
        let named = |path: &str| {
            String::from_utf16(&verbatim(&path.encode_utf16().collect::<Vec<u16>>()))
                .expect("utf-16")
        };
        let long = format!(r"C:\Temp\{}\record.json", "r".repeat(300));
        assert_eq!(named(&long), format!(r"\\?\{long}"));
        assert_eq!(
            named(r"\\server\share\r\record.json"),
            r"\\?\UNC\server\share\r\record.json"
        );
        assert_eq!(named(r"\\.\C:\r\record.json"), r"\\?\C:\r\record.json");
        assert_eq!(named(r"\\?\C:\r\record.json"), r"\\?\C:\r\record.json");
        assert_eq!(named(r"\??\C:\r\record.json"), r"\??\C:\r\record.json");
    }

    /// Off Windows no rename refusal is classified — Unix's rename replaces a
    /// name in one step, so a refusal is returned as it came, never retried.
    #[cfg(unix)]
    #[test]
    fn unix_classifies_no_rename_refusal() {
        for code in [1, 5, 32, 50, 87] {
            assert_eq!(
                rename_refusal(&std::io::Error::from_raw_os_error(code)),
                None
            );
        }
    }

    const TWO_MEMBERS: &str = concat!(
        "version: 1\nname: g\nmembers:\n",
        "  build:\n    kind: oneharness\n    oneharness_config: ./a.toml\n",
        "  report:\n    kind: oneharness\n    oneharness_config: ./a.toml\n    deps: [build]\n",
    );

    /// `deps` decides the waves: a dependant waits, and everything else runs at
    /// once.
    #[test]
    fn deps_decide_which_members_start_together() {
        let waves = ready_order(&graph(TWO_MEMBERS)).expect("an order");
        assert_eq!(
            waves,
            vec![vec!["build".to_string()], vec!["report".to_string()]]
        );
    }

    /// A dependency naming no member, and a cycle, both refuse the run — a graph
    /// that started nothing would otherwise settle as though it had.
    #[test]
    fn an_unsatisfiable_dependency_refuses_the_run() {
        let missing = graph(concat!(
            "version: 1\nname: g\nmembers:\n",
            "  a:\n    kind: oneharness\n    oneharness_config: ./a.toml\n    deps: [ghost]\n",
        ));
        let err = ready_order(&missing).unwrap_err();
        assert!(err.to_string().contains("no member called"), "{err}");

        let cyclic = graph(concat!(
            "version: 1\nname: g\nmembers:\n",
            "  a:\n    kind: oneharness\n    oneharness_config: ./a.toml\n    deps: [b]\n",
            "  b:\n    kind: oneharness\n    oneharness_config: ./a.toml\n    deps: [a]\n",
        ));
        let err = ready_order(&cyclic).unwrap_err();
        assert!(err.to_string().contains("form a cycle"), "{err}");
    }

    /// A clock's first span is the delay it still owes, and the cadence when it
    /// owes none.
    ///
    /// What keeps `start_after` a *first*-turn delay rather than a cadence: a
    /// schedule settling in for ten minutes and then reporting every minute is one
    /// member, not two — and a schedule that already fired at t=0 has no delay
    /// left to owe, so its clock starts on the cadence rather than firing again at
    /// once.
    #[test]
    fn a_clocks_first_span_is_the_delay_it_still_owes() {
        let schedule = |every: u64, start_after: Option<u64>| crate::config::Schedule {
            every,
            start_after,
            reset_on: None,
        };
        let current = crate::config::SCHEMA_VERSION;
        assert_eq!(
            first_span(&schedule(1800, None), current),
            Duration::from_secs(1800),
            "a schedule naming no delay owes one whole interval"
        );
        assert_eq!(
            first_span(&schedule(60, Some(600)), current),
            Duration::from_secs(600),
            "the first turn must wait the delay the schedule named"
        );
        assert_eq!(
            first_span(&schedule(60, Some(0)), current),
            Duration::from_secs(60),
            "a schedule that fired at t=0 owes its cadence, not another turn now"
        );
        // Under a schema that predates the field, a schedule naming none fired at
        // t=0 in its wave, so what its clock owes is already the cadence.
        for older in crate::config::FIRST_SCHEMA_VERSION..crate::config::FIRST_START_AFTER_VERSION {
            assert_eq!(
                first_span(&schedule(1800, None), older),
                Duration::from_secs(1800),
                "version {older}"
            );
        }
    }

    /// A deferred first turn in a graph with nothing to pace is refused, and a
    /// graph where it can come due is not.
    ///
    /// The one shape the `start_after` default can silence: a run with no work
    /// outside the cron descent ends as soon as its clocks tick, so a first turn
    /// deferred past that tick never happens and the run exits 0 having not run
    /// the member at all.
    #[test]
    fn a_deferred_turn_that_could_never_come_due_is_refused() {
        const CRON_ONLY: &str = concat!(
            "version: 4\nname: g\nmembers:\n",
            "  ticker:\n    kind: oneharness\n    oneharness_config: ./a.toml\n",
            "    schedule: {every: 1800}\n",
            "  report:\n    kind: oneharness\n    oneharness_config: ./a.toml\n",
            "    deps: [ticker]\n",
        );
        let err = ready_order(&graph(CRON_ONLY)).unwrap_err();
        assert!(err.to_string().contains("ticker"), "{err}");
        assert!(err.to_string().contains("start_after: 0"), "{err}");

        // The same graph asking for a turn at t=0 — the behaviour every schedule
        // had before the field existed — runs exactly as it always did.
        assert!(ready_order(&graph(
            &CRON_ONLY.replace("{every: 1800}", "{every: 1800, start_after: 0}")
        ))
        .is_ok());

        // And a deferred schedule beside work that holds the run open is the
        // whole point of the field, so it is never refused.
        assert!(ready_order(&graph(&format!(
            "{CRON_ONLY}  worker:\n    kind: oneharness\n    oneharness_config: ./a.toml\n"
        )))
        .is_ok());

        // A sibling firing at t=0 does not rescue it: a scheduled member is not
        // live work either, so the count is still zero when its own turn ends.
        // The graph would half-run — one schedule firing, the other silently
        // never — so it is refused by the member that could never come due.
        let mixed = format!(
            concat!(
                "{}  pacemaker:\n    kind: oneharness\n    oneharness_config: ./a.toml\n",
                "    schedule: {{every: 60, start_after: 0}}\n"
            ),
            CRON_ONLY
        );
        let err = ready_order(&graph(&mixed)).unwrap_err();
        assert!(err.to_string().contains("ticker"), "{err}");
        assert!(
            !err.to_string().contains("pacemaker"),
            "the refusal blamed a schedule that does come due: {err}"
        );
    }

    /// From the schema that has `background`, the refusal is decided by the
    /// declaration rather than by the graph's shape: a foreground member that is
    /// scheduled, or that takes a turn in the initial waves, holds the run open
    /// for a deferred sibling, and nothing else does.
    #[test]
    fn under_version_eight_the_refusal_is_decided_by_the_declaration() {
        const ALL_SCHEDULED: &str = concat!(
            "version: 8\nname: g\nmembers:\n",
            "  ticker:\n    kind: oneharness\n    oneharness_config: ./a.toml\n",
            "    schedule: {every: 1800}\n",
            "  pacemaker:\n    kind: oneharness\n    oneharness_config: ./a.toml\n",
            "    schedule: {every: 60, start_after: 0}\n",
        );
        // Every member scheduled and stating nothing is every member background,
        // and the deferred one is refused with the declaration named as an answer.
        let err = ready_order(&graph(ALL_SCHEDULED)).unwrap_err();
        assert!(err.to_string().contains("ticker"), "{err}");
        assert!(!err.to_string().contains("pacemaker"), "{err}");
        assert!(err.to_string().contains("background: false"), "{err}");
        assert!(err.to_string().contains("start_after: 0"), "{err}");

        // A scheduled member declared foreground holds the run open — whether
        // it is the deferred one itself or its sibling.
        for held in ["ticker", "pacemaker"] {
            let declared = ALL_SCHEDULED.replace(
                &format!("  {held}:\n    kind: oneharness\n"),
                &format!("  {held}:\n    kind: oneharness\n    background: false\n"),
            );
            assert_ne!(declared, ALL_SCHEDULED);
            ready_order(&graph(&declared)).unwrap_or_else(|err| panic!("{held}: {err}"));
        }

        // An unscheduled member that takes a turn in the initial waves holds
        // it open by default — and not once it is declared background, or once
        // it can take no initial turn because what it depends on defers its own.
        let worker = format!(
            "{ALL_SCHEDULED}  worker:\n    kind: oneharness\n    oneharness_config: ./a.toml\n"
        );
        assert!(ready_order(&graph(&worker)).is_ok());
        let err = ready_order(&graph(&format!("{worker}    background: true\n"))).unwrap_err();
        assert!(err.to_string().contains("ticker"), "{err}");
        let err = ready_order(&graph(&format!("{worker}    deps: [ticker]\n"))).unwrap_err();
        assert!(err.to_string().contains("ticker"), "{err}");
        assert!(ready_order(&graph(&format!("{worker}    deps: [pacemaker]\n"))).is_ok());
        // Two members behind the same deferred schedule: neither takes an
        // initial turn, and the second is answered from the first's descent.
        let err = ready_order(&graph(&format!(
            "{worker}    deps: [ticker]\n  second:\n    kind: oneharness\n    \
             oneharness_config: ./a.toml\n    deps: [ticker, worker]\n"
        )))
        .unwrap_err();
        assert!(err.to_string().contains("ticker"), "{err}");

        // And the words a version 7 document meets are the ones it always has.
        let older = ALL_SCHEDULED.replace("version: 8", "version: 7");
        let err = ready_order(&graph(&older)).unwrap_err();
        assert!(
            err.to_string()
                .contains("every member of this graph is scheduled or descends from one"),
            "{err}"
        );
        assert!(!err.to_string().contains("background"), "{err}");
    }

    /// `ONEAGENTGRAPH_BACKGROUND` is read the way an operator types it, becomes
    /// the overrides it stands for, and refuses a name the graph does not have
    /// with the variable and the name.
    #[test]
    fn the_background_variable_names_members_and_refuses_one_the_graph_lacks() {
        let document: Value = serde_json::json!({
            "version": 8,
            "name": "g",
            "members": {
                "a": {"kind": "oneharness", "oneharness_config": "a.toml"},
                "b": {"kind": "oneharness", "oneharness_config": "a.toml"},
            }
        });
        let env = |value: &str| {
            BTreeMap::from([(
                crate::liveness::BACKGROUND_ENV.to_string(),
                value.to_string(),
            )])
        };
        assert!(background_overrides(&BTreeMap::new(), &document)
            .expect("unset is nothing")
            .is_empty());
        let paths = |value: &str| -> Vec<String> {
            background_overrides(&env(value), &document)
                .unwrap_or_else(|err| panic!("{value:?}: {err}"))
                .into_iter()
                .map(|Override { path, value }| {
                    assert_eq!(value, "true");
                    path
                })
                .collect()
        };
        assert_eq!(paths("a"), vec!["members.a.background"]);
        assert_eq!(
            paths(" a, b,"),
            vec!["members.a.background", "members.b.background"]
        );
        assert!(paths("").is_empty());
        assert!(paths(" , ").is_empty());

        let err = background_overrides(&env("a,ghost"), &document).unwrap_err();
        assert!(
            err.to_string().contains(crate::liveness::BACKGROUND_ENV),
            "{err}"
        );
        assert!(err.to_string().contains("\"ghost\""), "{err}");
        assert!(err.to_string().contains("no member called"), "{err}");

        // Applied through `--set`'s own mechanism, so the leaf lands as the
        // boolean the schema reads — and an explicit `--set` after it wins.
        let mut applied = document.clone();
        apply_background_env(&mut applied, &env("b")).expect("applies");
        assert_eq!(applied["members"]["b"]["background"], Value::from(true));
        assert_eq!(applied["members"]["a"].get("background"), None);
        apply_overrides(
            &mut applied,
            &[parse_set("members.b.background=false").expect("parses")],
        )
        .expect("applies");
        assert_eq!(applied["members"]["b"]["background"], Value::from(false));
    }

    /// `--set` reaches the field it names, keeping the field's own type, and a
    /// path naming nothing refuses rather than being dropped.
    /// `--set members.<m>.scheduled_notes.<id>.<field>` addresses one note by
    /// its `id` rather than by where it sits in the list, and reaches a field the
    /// note left out; an id the member does not declare names nothing.
    #[test]
    fn set_overrides_address_a_scheduled_note_by_its_id() {
        let mut document: Value = serde_json::json!({
            "version": 11,
            "name": "g",
            "members": {"monitor": {
                "kind": "onejudge",
                "base_config": "base.yaml",
                "agent": {"oneharness_config": "agent.toml"},
                "judge": {"oneharness_config": "judge.toml"},
                "mode": "bypass",
                "scheduled_notes": [
                    {"id": "first", "every": 60, "addressee": "worker", "text": "one"},
                    {"id": "progress-report", "every": 1800, "addressee": "supervisor", "text": "two"}
                ]
            }}
        });
        let set = |raw: &str| parse_set(raw).expect("a parsed override");
        apply_overrides(
            &mut document,
            &[
                set("members.monitor.scheduled_notes.progress-report.every=600"),
                set("members.monitor.scheduled_notes.progress-report.text=write it now"),
                set("members.monitor.scheduled_notes.first.start_after=5"),
                set("members.monitor.scheduled_notes.first.reset_on={include: [{source: pipeline}]}"),
            ],
        )
        .expect("each note is addressed by its id");
        let notes = &document["members"]["monitor"]["scheduled_notes"];
        assert_eq!(notes[1]["every"], Value::from(600u64));
        assert_eq!(notes[1]["text"], Value::from("write it now"));
        assert_eq!(notes[0]["start_after"], Value::from(5u64));
        assert_eq!(notes[0]["reset_on"]["include"][0]["source"], "pipeline");
        assert_eq!(
            notes[0]["every"],
            Value::from(60u64),
            "a sibling field was touched"
        );

        let err = apply_overrides(
            &mut document,
            &[set("members.monitor.scheduled_notes.no-such-note.every=5")],
        )
        .unwrap_err();
        assert!(err.to_string().contains("no-such-note"), "{err}");
    }

    #[test]
    fn set_overrides_reach_the_field_they_name() {
        let mut document: Value = serde_json::json!({
            "version": 1,
            "name": "g",
            "members": {"worker": {
                "kind": "onejudge",
                "base_config": "base.yaml",
                "agent": {"oneharness_config": "agent.toml", "model": Value::Null, "stream": true},
                "judge": {"oneharness_config": "judge.toml"},
                "mode": "bypass",
                "max_turns": 4
            }}
        });
        let set = |raw: &str| parse_set(raw).expect("a parsed override");
        apply_overrides(
            &mut document,
            &[
                set("members.worker.agent.model=claude-opus-5"),
                set("members.worker.agent.stream=false"),
                set("members.worker.max_turns=9"),
            ],
        )
        .expect("every path exists");
        assert_eq!(
            document["members"]["worker"]["agent"]["model"],
            Value::from("claude-opus-5")
        );
        assert_eq!(
            document["members"]["worker"]["agent"]["stream"],
            Value::from(false)
        );
        assert_eq!(
            document["members"]["worker"]["max_turns"],
            Value::from(9u64)
        );

        apply_overrides(
            &mut document,
            &[
                set("members.worker.persona=engineer"),
                set("members.worker.task=true"),
            ],
        )
        .expect("schema-known optional string leaves can be absent");
        assert_eq!(document["members"]["worker"]["persona"], "engineer");
        assert_eq!(document["members"]["worker"]["task"], "true");

        for (path, expected) in [
            ("members.ghost.model", "this graph has no ghost"),
            ("members.worker.ghost", "schema has no field"),
        ] {
            let err = apply_overrides(&mut document, &[set(&format!("{path}=x"))]).unwrap_err();
            assert!(
                err.to_string().contains(path) && err.to_string().contains(expected),
                "{path}: {err}"
            );
        }
        let err =
            apply_overrides(&mut document, &[set("members.worker.max_turns=many")]).unwrap_err();
        assert!(err.to_string().contains("not a number"), "{err}");
        let err =
            apply_overrides(&mut document, &[set("members.worker.agent.stream=yes")]).unwrap_err();
        assert!(err.to_string().contains("not a boolean"), "{err}");

        let err =
            apply_overrides(&mut document, &[set("members.worker.schedule.every=3")]).unwrap_err();
        assert!(
            err.to_string().contains("members.worker.schedule.every"),
            "{err}"
        );

        let mut missing_required = document.clone();
        missing_required["members"]["worker"]
            .as_object_mut()
            .expect("member object")
            .remove("mode");
        let err = apply_overrides(&mut missing_required, &[set("members.worker.mode=bypass")])
            .unwrap_err();
        assert!(err.to_string().contains("members.worker.mode"), "{err}");
    }

    /// `--set` reaches a two-party member's `judge_settings` and one judge's
    /// `settings` whether or not the graph wrote either mapping — a panel's
    /// judge by its index, a single judge through the mapping it was spelled
    /// as — with the value typed as it would read written in the graph, while
    /// a string field keeps CLI text as text, a list index past the end names
    /// nothing, and a block that cannot be empty is still never conjured.
    #[test]
    fn set_overrides_reach_pass_through_settings_the_graph_never_wrote() {
        let member = |judge: Value| {
            serde_json::json!({
                "version": 10,
                "name": "g",
                "env": {},
                "members": {"worker": {
                    "kind": "onejudge",
                    "base_config": "base.yaml",
                    "agent": {"oneharness_config": "agent.toml"},
                    "judge": judge,
                    "mode": "bypass"
                }}
            })
        };
        let set = |raw: &str| parse_set(raw).expect("a parsed override");
        let mut panel = member(serde_json::json!([
            {"oneharness_config": "judge.toml"},
            {"command": ["checks"]}
        ]));
        apply_overrides(
            &mut panel,
            &[
                set("members.worker.judge_settings.allow_writable_judges=true"),
                set("members.worker.judge.0.settings.instructions=./look.md"),
                set("members.worker.judge.1.settings.retries=3"),
                set("members.worker.judge_settings.allow_writable_judges=false"),
                set("env.COUNT=1"),
                set("members.worker.task=null"),
            ],
        )
        .expect("every path is a field");
        let worker = &panel["members"]["worker"];
        assert_eq!(
            worker["judge_settings"],
            serde_json::json!({"allow_writable_judges": false})
        );
        assert_eq!(
            worker["judge"][0]["settings"],
            serde_json::json!({"instructions": "./look.md"})
        );
        assert_eq!(
            worker["judge"][1]["settings"],
            serde_json::json!({"retries": 3})
        );
        assert_eq!(panel["env"]["COUNT"], "1");
        assert_eq!(worker["task"], "null");

        let mut single = member(serde_json::json!({"oneharness_config": "judge.toml"}));
        apply_overrides(
            &mut single,
            &[set("members.worker.judge.settings.events=true")],
        )
        .expect("the single spelling is a mapping");
        assert_eq!(
            single["members"]["worker"]["judge"]["settings"],
            serde_json::json!({"events": true})
        );

        for (path, expected) in [
            ("members.worker.judge.2.settings.x", "this graph has no 2"),
            (
                "members.worker.judge_setings.x",
                "this graph has no judge_setings",
            ),
            (
                "members.worker.schedule.every",
                "this graph has no schedule",
            ),
        ] {
            let err = apply_overrides(&mut panel, &[set(&format!("{path}=1"))]).unwrap_err();
            assert!(err.to_string().contains(expected), "{path}: {err}");
        }
    }

    /// `--set members.<name>.required_skills=<JSON array>` sets the whole
    /// list, whether the graph wrote one or not, and the result reads as the
    /// member field; text that is not a list is refused where a list stands.
    #[test]
    fn set_overrides_take_a_members_required_skills_as_a_json_array() {
        let graph = |written: Option<Value>| {
            let mut document = serde_json::json!({
                "version": 13,
                "name": "g",
                "members": {"worker": {
                    "kind": "onejudge",
                    "base_config": "base.yaml",
                    "agent": {"oneharness_config": "agent.toml"},
                    "judge": {"oneharness_config": "judge.toml"},
                    "mode": "bypass"
                }}
            });
            if let Some(written) = written {
                document["members"]["worker"]["required_skills"] = written;
            }
            document
        };
        let set = |raw: &str| parse_set(raw).expect("a parsed override");
        for written in [None, Some(serde_json::json!(["release"]))] {
            let mut document = graph(written.clone());
            apply_overrides(
                &mut document,
                &[set(
                    r#"members.worker.required_skills=["run-e2e","migrate"]"#,
                )],
            )
            .unwrap_or_else(|err| panic!("{written:?}: {err}"));
            let read = graph_from_value(&document).expect("the document still reads");
            let Some(crate::config::Member::Onejudge(worker)) = read.members.get("worker") else {
                panic!("the worker is two-party")
            };
            assert_eq!(
                worker.required_skills,
                ["run-e2e", "migrate"],
                "{written:?}"
            );
        }

        let mut written = graph(Some(serde_json::json!(["release"])));
        let err = apply_overrides(
            &mut written,
            &[set("members.worker.required_skills=run-e2e")],
        )
        .unwrap_err();
        assert!(err.to_string().contains("not a list"), "{err}");
        let mut absent = graph(None);
        let err = apply_overrides(
            &mut absent,
            &[set("members.worker.required_skills=run-e2e")],
        )
        .unwrap_err();
        assert!(err.to_string().contains("does not parse"), "{err}");
    }

    /// `--set` and `--label` say what they expected when they are given
    /// something else.
    #[test]
    fn a_malformed_set_or_label_says_what_it_expected() {
        assert!(parse_set("no-equals")
            .unwrap_err()
            .to_string()
            .contains("PATH=VALUE"));
        assert!(parse_set("=v")
            .unwrap_err()
            .to_string()
            .contains("path before `=` is empty"));
        assert_eq!(
            parse_set("a.b=c").unwrap(),
            Override {
                path: "a.b".into(),
                value: "c".into()
            }
        );
        assert!(parse_label("bare").unwrap_err().to_string().contains("k=v"));
        for bad in ["=v", "a b=v", "a-b=v"] {
            assert!(
                parse_label(bad)
                    .unwrap_err()
                    .to_string()
                    .contains("letters, digits, underscores, and dots"),
                "{bad}"
            );
        }
        // A run stamps `run_id`, `member`, and `persona` itself, so an operator
        // naming one would produce an envelope a consumer cannot tell apart.
        for reserved in RESERVED_LABELS {
            let err = parse_label(&format!("{reserved}=mine")).unwrap_err();
            assert!(
                err.to_string().contains("reserved label"),
                "{reserved}: {err}"
            );
        }
        let label = parse_label("tier=gate").unwrap();
        assert_eq!((label.key(), label.value()), ("tier", "gate"));
    }

    /// A graph's `env` block reaches this process's own environment, and a pair
    /// the platform cannot represent is refused rather than allowed to panic
    /// `set_var` — a graph is a document somebody wrote, not a reason to take
    /// the run down.
    #[test]
    fn an_env_pair_the_platform_cannot_represent_is_refused_rather_than_fatal() {
        let launching: BTreeMap<String, String> = BTreeMap::new();
        for (key, value) in [
            ("", "fine"),
            ("HAS=EQUALS", "fine"),
            ("HAS\0NUL", "fine"),
            ("FINE", "has\0nul"),
        ] {
            let block: BTreeMap<String, String> =
                [(key.to_string(), value.to_string())].into_iter().collect();
            let err = export(&block, &launching).unwrap_err();
            assert!(
                err.to_string().contains("exported to every member"),
                "{key:?}={value:?}: {err}"
            );
        }

        // And the same pairs are refused by `validate`, so `oneagentgraph
        // validate` answers for them without a run being started at all.
        for document in [
            "version: 1\nname: g\nenv:\n  \"HAS=EQUALS\": fine\nmembers:\n  a:\n    kind: oneharness\n    oneharness_config: ./a.toml\n",
            "version: 1\nname: g\nenv:\n  FINE: \"has\\0nul\"\nmembers:\n  a:\n    kind: oneharness\n    oneharness_config: ./a.toml\n",
        ] {
            let err = crate::config::validate(&graph(document)).unwrap_err();
            assert!(
                err.to_string().contains("exported to every member"),
                "{document}: {err}"
            );
        }
    }

    /// `${VAR}` expands from the launching environment; an unset one expands to
    /// nothing rather than to its own spelling.
    #[test]
    fn env_values_expand_their_references() {
        let env: BTreeMap<String, String> = [("HOME".to_string(), "/home/a".to_string())]
            .into_iter()
            .collect();
        assert_eq!(expand("${HOME}/.cache", &env), "/home/a/.cache");
        assert_eq!(expand("no references", &env), "no references");
        assert_eq!(expand("${NOTHING}/x", &env), "/x");
        assert_eq!(expand("${unterminated", &env), "${unterminated");
        assert_eq!(expand("${HOME}${HOME}", &env), "/home/a/home/a");
    }

    /// A run id sorts by time, carries the graph's name, and survives a name
    /// nobody could put in a path.
    #[test]
    fn a_run_id_is_readable_and_sortable() {
        let at = SystemTime::UNIX_EPOCH + Duration::from_millis(1_700_000_000_000);
        let id = RunId::mint("Node Scope/2", at);
        assert!(
            id.as_str().starts_with("node-scope-2-1700000000000-"),
            "{id}"
        );
        let later = RunId::mint("Node Scope/2", at + Duration::from_millis(1));
        assert!(later > id, "{later} did not sort after {id}");

        // What the type is for: a minted id parses, and a record carrying a
        // traversal in this field is refused rather than joined onto the state
        // directory by whichever verb reads it back.
        assert_eq!(RunId::parse(id.as_str()).expect("a run id"), id);
        // The alphabet is exactly what `mint` emits — nothing it never produces
        // is a run id, however harmless it would be in a path.
        for hostile in ["../../etc", "a/b", "", "has space", "Node-Scope-1-1", "r_1"] {
            let err = RunId::parse(hostile).unwrap_err();
            assert!(err.to_string().contains("is not a run id"), "{err}");
        }
        let err = serde_json::from_str::<RunId>("\"../escape\"").unwrap_err();
        assert!(err.to_string().contains("is not a run id"), "{err}");
        assert_eq!(
            serde_json::to_string(&id).expect("json"),
            format!("\"{id}\""),
            "a run id must still serialize as the bare string a reader expects"
        );
    }

    /// Each outcome has one spelling in the record, and it round-trips — an
    /// existing reader of `record.json` parses exactly what it always did.
    #[test]
    fn each_outcome_has_one_spelling_that_round_trips() {
        let cases = [
            (describe(&Outcome::Settled), "settled"),
            (describe(&Outcome::Incomplete), "incomplete"),
            (
                describe(&Outcome::Died(crate::member::Death {
                    rule: crate::member::Rule::Activity,
                    payload: crate::event::MemberDied {
                        domain: None,
                        rule: "activity".into(),
                        cause: crate::event::Cause::Cancelled,
                        detail: String::new(),
                        truncated: false,
                        exit_code: None,
                        disposition: None,
                        stderr_tail: None,
                        candidates: Vec::new(),
                    },
                })),
                "died (activity)",
            ),
            (
                describe(&Outcome::Unstartable("no such".into())),
                "unstartable (no such)",
            ),
            (
                MemberOutcome::Skipped(
                    SkippedDeps::new(vec!["build".into(), "lint".into()]).expect("valid deps"),
                ),
                "skipped (build, lint)",
            ),
        ];
        for (outcome, expected) in cases {
            let rendered = serde_json::to_value(&outcome).expect("a record value");
            assert_eq!(rendered, Value::from(expected));
            assert_eq!(
                serde_json::from_value::<MemberOutcome>(rendered).expect("round-trips"),
                outcome
            );
        }
        // A record from a build that spelled an outcome differently is a record
        // this one cannot read, and says so rather than guessing.
        assert!(serde_json::from_value::<MemberOutcome>(Value::from("vanished")).is_err());
        for invalid in ["skipped ()", "skipped (../build)"] {
            assert!(serde_json::from_value::<MemberOutcome>(Value::from(invalid)).is_err());
        }
        assert_eq!(refusal_exit(), EXIT_INVALID_CONFIG);
    }

    #[test]
    fn the_live_writer_preserves_a_fragmented_envelope() {
        let (tx, rx) = mpsc::channel();
        let mut writer = EventWriter {
            events: tx,
            buffered: Vec::new(),
        };
        let line = serde_json::json!({
            "v": 1,
            "ts": "2026-01-01T00:00:00.000Z",
            "stream": "s",
            "seq": 0,
            "source": "agentgraph",
            "kind": "graph-started",
            "labels": {},
            "payload": {},
            "artifacts": []
        })
        .to_string();
        writer
            .write_all(&line.as_bytes()[..20])
            .expect("first fragment");
        assert!(rx.try_recv().is_err(), "a partial line is not an envelope");
        writer
            .write_all(&[&line.as_bytes()[20..], b"\nnot-json\n"].concat())
            .expect("remaining lines");
        writer.flush().expect("flush");
        let envelope = rx.recv().expect("typed envelope");
        assert_eq!(envelope.kind, EventKind::GraphStarted);
        assert!(rx.try_recv().is_err(), "invalid NDJSON was not forwarded");
    }

    /// A live handle describes where the run is, from the id the scheduler
    /// minted — nothing here reads the stream, which a caller is entitled to
    /// have filtered down to nothing at all.
    #[test]
    fn a_live_handle_is_built_from_the_run_id_rather_than_from_the_stream() {
        let state = tempfile::tempdir().expect("state");
        let run_id = RunId::parse("node-scope-1786171301679-1447994").expect("a run id");
        let (started, root) = describe_started(run_id.clone(), state.path());
        assert_eq!(started.run_id, run_id);
        assert_eq!(root, state.path().join(&run_id));
        assert_eq!(
            started.events_path,
            root.join(EVENTS_FILE).display().to_string()
        );
        assert_eq!(started.pid, std::process::id());
    }

    #[test]
    fn shared_cancellation_validates_scope_and_supports_stop_only() {
        let state = tempfile::tempdir().expect("state");
        let id = RunId::parse("run-1").expect("run id");
        assert_eq!(
            cancel(state.path(), &id, &CancelScope::run(), CancelMode::Stop).expect("stop"),
            0
        );
        assert_eq!(
            std::fs::read_to_string(state.path().join(SIGNAL_DIR).join("stop")).expect("signal"),
            "stop"
        );
        assert_eq!(
            cancel(
                state.path(),
                &id,
                &CancelScope::member("worker").expect("member"),
                CancelMode::Stop
            )
            .expect("member stop"),
            0
        );
        assert!(state.path().join(SIGNAL_DIR).join("worker.stop").exists());
        assert!(CancelScope::member("../escape").is_err());
        let not_a_directory = state.path().join("file");
        std::fs::write(&not_a_directory, "file").expect("plain file");
        assert!(cancel(&not_a_directory, &id, &CancelScope::run(), CancelMode::Stop).is_err());
    }

    /// A finish writes its own file, never the stop a watchdog condemns on, and
    /// is read back from a member's scratch by the run's or its own name only.
    #[test]
    fn a_finish_writes_only_the_finish_signal_and_is_read_from_the_scratch() {
        let state = tempfile::tempdir().expect("state");
        let id = RunId::parse("run-1").expect("run id");
        let scratch = |name: &str| state.path().join(MEMBERS_DIR).join(name);
        assert!(!finish_requested(&scratch("worker")));
        let member = CancelScope::member("worker").expect("member");
        assert_eq!(
            cancel(state.path(), &id, &member, CancelMode::Finish).expect("finish"),
            0
        );
        let signals = state.path().join(SIGNAL_DIR);
        assert_eq!(
            std::fs::read_to_string(signals.join("worker.finish")).expect("signal"),
            "finish"
        );
        assert!(!signals.join("worker.stop").exists());
        assert!(finish_requested(&scratch("worker")));
        assert!(!finish_requested(&scratch("reporter")));
        cancel(state.path(), &id, &CancelScope::run(), CancelMode::Finish).expect("finish");
        assert!(signals.join("finish").exists());
        assert!(!signals.join("stop").exists());
        assert!(finish_requested(&scratch("reporter")));
        assert!(!finish_requested(Path::new("/")));
    }
}
