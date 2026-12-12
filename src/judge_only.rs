//! `run --judge-only`: one graph member's judge side, alone, over an input.
//!
//! A repository that wants a piece of work reviewed — a plan before launch, a
//! correction to a running node — names the graph member whose reviewer it
//! wants, and this runs that member's **judge side only**: its whole `judge:`
//! panel, under its own harness routing, against the bar a dispatch of it would
//! apply — its persona, or one named in its place — through onejudge's own
//! judge-only mode ([`onejudge::cli::Plan::with_judge_input`]). No agent side
//! starts.
//!
//! Nothing about the member is re-derived here. The graph is read, overridden
//! and validated by the reader [`crate::run`] uses; the member is prepared by
//! [`crate::invoke::build`] exactly as a dispatch prepares it; and it runs on the
//! same in-process driver, watchdogs and stream as any two-party member
//! ([`crate::judge::run`]). What this module adds is the selection — one
//! `kind: onejudge` member, the rest of the graph left unlaunched — the
//! material, and the reading of the settle as a verdict on the bar:
//! [`Verdict::Pass`] (`0`), [`Verdict::Fail`] with the findings (`1`), or
//! [`Verdict::CouldNotJudge`] (`2`).
//!
//! # The bar fingerprint
//!
//! [`bar_fingerprint`] digests the judge content such a verdict depends on
//! besides the material, and nothing about how a judge is routed. Which is
//! which is stated once, in `docs/contract.md`'s *Bar fingerprint* paragraph;
//! what this module adds is where each part comes from. The member's judge list,
//! `judge_settings`, `required_skills` and the persona it resolves to, merged
//! into its base config, are read here ([`crate::invoke::bar`]). Each harness
//! judge's share is the `answer_settings` the `oneharness` its run spawns
//! reports for the config that run is handed, and each llmlint judge's is its
//! own `llmlint fingerprint --judgment`: each tool is the one that knows which
//! of its settings can change an answer, so this asks rather than keeping a
//! copy of that line. Those probes are all it runs. A judge-only run computes
//! the same digest before it launches and publishes it on the member's
//! `member-settled` as `bar_fingerprint`, so a host can record what a pass was
//! judged against and later ask whether that bar has moved.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::config::{ConfigRef, GraphConfig, Member, OnejudgeMember, TaskText};
use crate::error::Error;
use crate::event::{JudgeVerdict, VerdictWord};
use crate::invoke::{Context, Invocation, Launch};
use crate::member::{Outcome, REPORT_FILE};
use crate::resolve::Resolver;
use crate::run::{Label, MemberName, Override};

/// A judge-only run passed its bar.
pub const EXIT_PASS: i32 = 0;

/// The judge side judged the material and found it short of the bar.
pub const EXIT_FAIL: i32 = 1;

/// The judge side could not judge the material: a judge that never answered,
/// failed, or answered nothing usable — or a request that could not be run.
pub const EXIT_COULD_NOT_JUDGE: i32 = 2;

/// The version of the material a [`BarFingerprint`] digests. Raised whenever
/// what is digested changes shape, so a digest recorded before the change reads
/// as a bar that moved rather than one that silently means something else.
const BAR_FORMAT: &str = "oneagentgraph.bar/2";

/// Whether a harness judge candidate's `model` is judge content — whether a
/// change of model voids a review recorded under the old one.
///
/// It is, today: a different model can answer the same bar differently. The
/// one place this is decided, because it — and whether a tool's version should
/// count, which nothing here adds — is a choice that may be reversed; reversing
/// it is this constant and the [`BAR_FORMAT`] it then has to raise.
const MODEL_IS_JUDGE_CONTENT: bool = true;

/// The first `llmlint` release whose `fingerprint` takes `--judgment`.
const LLMLINT_JUDGMENT_RELEASE: &str = "0.4.17";

/// The first `oneharness` release whose `config --format json` reports
/// `answer_settings`.
const ONEHARNESS_ANSWER_SETTINGS_RELEASE: &str = "0.38.2";

/// Which member's bar, in which graph — what [`bar_fingerprint`] reads and a
/// judge-only [`Request`] runs.
#[derive(Debug, Clone)]
pub struct Target {
    /// The graph config, by path or URL.
    pub graph: ConfigRef,
    /// The `kind: onejudge` member whose judge side is run.
    pub member: MemberName,
    /// The persona to judge under in place of the member's own: a persona
    /// **name** — looked up in the graph's catalog and the shipped roles exactly
    /// as a member's `persona:` is — or a path or URL to a persona file. A
    /// relative path is the caller's, so it is read against this process's
    /// working directory. `None` keeps the member's own.
    pub persona: Option<String>,
    /// `--set`-style overrides, applied to the graph as a run applies them.
    pub overrides: Vec<Override>,
    /// The directory the member works in, as `run --dir` gives it.
    pub dir: PathBuf,
}

/// What a judge-only run judges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// A file, judged where it lies when it is under the member's worktree.
    File(PathBuf),
    /// Material held in memory — what `--input -` reads from stdin.
    Text(String),
}

/// One judge-only run.
#[derive(Debug, Clone)]
pub struct Request {
    /// The member, and the bar it judges against.
    pub target: Target,
    /// The material judged.
    pub input: Input,
    /// Files or directories every judge is named to read, replacing the bar's
    /// own `user.artifacts` as onejudge's `--artifact` does. A relative path is
    /// read against this process's working directory.
    pub artifacts: Vec<PathBuf>,
    /// The task the material answers; `None` takes the member's own `task`, else
    /// onejudge's judge-only default ([`onejudge::cli::JUDGE_ONLY_TASK`]).
    pub task: Option<String>,
    /// Extra labels stamped on every event.
    pub labels: Vec<Label>,
    /// Which envelopes reach the stream, as `run --event-filter` says.
    pub filter: Option<crate::event::EventFilter>,
    /// Where run state lives.
    pub state_dir: PathBuf,
    /// The `oneharness` binary.
    pub oneharness_bin: String,
}

/// One digest of everything a judge-only verdict's bar depends on — 64
/// lowercase hex characters of SHA-256.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct BarFingerprint(String);

impl BarFingerprint {
    /// The digest, as printed and published.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for BarFingerprint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// What the judge side made of the material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The judge side declared the bar met.
    Pass,
    /// The judge side judged the material and found it short.
    Fail {
        /// What each judge that did not pass said, then each boolean verdict
        /// that failed.
        findings: Findings,
    },
    /// No judgement was reached.
    CouldNotJudge {
        /// Why.
        reason: String,
    },
}

/// What a [`Verdict::Fail`] found: at least one finding, by construction — a
/// fail with nothing to act on is not one this module can produce, because it
/// is read as [`Verdict::CouldNotJudge`] instead.
///
/// Serialized as the list of its [`Finding`]s, in order — the `findings` a
/// `judge-verdict` envelope carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Findings {
    first: Finding,
    rest: Vec<Finding>,
}

impl Findings {
    /// The findings, in order: `None` for an empty list, which is no fail.
    fn of(mut all: Vec<Finding>) -> Option<Self> {
        if all.is_empty() {
            return None;
        }
        let first = all.remove(0);
        Some(Self { first, rest: all })
    }

    /// Each finding's [`Finding::text`], in the order the report holds them —
    /// the lines a failed judge-only run prints on stderr.
    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.findings().map(Finding::text)
    }

    /// Each finding, structured, in the order [`iter`](Self::iter) gives their
    /// text.
    pub fn findings(&self) -> impl Iterator<Item = &Finding> {
        std::iter::once(&self.first).chain(&self.rest)
    }

    /// How many findings there are — never zero.
    #[must_use]
    pub fn len(&self) -> usize {
        1 + self.rest.len()
    }

    /// Always `false`: a [`Findings`] holds at least one finding.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        false
    }
}

impl Serialize for Findings {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.findings())
    }
}

/// One thing a [`Verdict::Fail`] found short: the structured parts its
/// [`text`](Finding::text) is formatted from, and that text.
///
/// Opaque, so the two cannot disagree: this module formats the text from the
/// parts as it builds one, and a finding read off the wire is refused unless its
/// `text` is exactly what its parts format to. On the wire, a `judge-verdict`
/// envelope's `findings` entry, whose `source` names which of the two it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "FindingWire", into = "FindingWire")]
pub struct Finding(FindingWire);

/// A [`Finding`]'s structured parts, borrowed — see [`Finding::parts`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindingParts<'a> {
    /// One judge of the panel decided something other than `done`.
    Judge {
        /// The judge's label within its panel.
        judge: &'a str,
        /// The judge's provider kind — `oneharness`, `llmlint`, `command`, … —
        /// as onejudge's own report names it.
        kind: &'a str,
        /// What it decided.
        decision: UnmetDecision,
        /// The judge's own reason, trimmed.
        reason: &'a str,
    },
    /// One boolean criterion verdict came back `false`.
    Criterion {
        /// The criterion's name.
        criterion: &'a str,
        /// The verdict's own reason, trimmed.
        reason: &'a str,
    },
}

/// A judge's decision that did not pass the material: every decision onejudge
/// records but `done`, in onejudge's own spelling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnmetDecision {
    /// It handed back a next instruction.
    Continue,
    /// It judged the work incomplete but named no next instruction.
    NoInstruction,
    /// It answered in neither documented shape.
    Unparseable,
    /// Its call failed.
    Error,
}

impl UnmetDecision {
    /// The decision onejudge recorded, unless it was `done`.
    fn of(decision: onejudge::Decision) -> Option<Self> {
        match decision {
            onejudge::Decision::Done => None,
            onejudge::Decision::Continue => Some(Self::Continue),
            onejudge::Decision::NoInstruction => Some(Self::NoInstruction),
            onejudge::Decision::Unparseable => Some(Self::Unparseable),
            onejudge::Decision::Error => Some(Self::Error),
        }
    }

    /// The wire spelling — onejudge's own.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Continue => "continue",
            Self::NoInstruction => "no_instruction",
            Self::Unparseable => "unparseable",
            Self::Error => "error",
        }
    }
}

/// A [`Finding`] as the wire carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "source", rename_all = "kebab-case", deny_unknown_fields)]
enum FindingWire {
    /// See [`FindingParts::Judge`].
    Judge {
        /// The judge's label within its panel.
        judge: String,
        // llmlint: ignore[invalid_states_unrepresentable] onejudge's own
        // `JudgeDecision::kind` is an open `String` — a panel's provider kinds
        // are onejudge's to add — so a closed set here would refuse a report
        // the engine this crate links legitimately writes.
        /// The judge's provider kind, as onejudge's report names it.
        kind: String,
        /// What it decided — never `done`.
        decision: UnmetDecision,
        /// The judge's own reason, trimmed.
        reason: String,
        /// `<judge> (<kind>) <decision>: <reason>` — the stderr bullet's text.
        text: String,
    },
    /// See [`FindingParts::Criterion`].
    Criterion {
        /// The criterion's name.
        criterion: String,
        /// The verdict's own reason, trimmed.
        reason: String,
        /// `<criterion>: <reason>` — the stderr bullet's text.
        text: String,
    },
}

impl FindingWire {
    /// The text these parts format to, which is the stderr bullet's.
    fn formatted(&self) -> String {
        match self {
            FindingWire::Judge {
                judge,
                kind,
                decision,
                reason,
                ..
            } => format!("{judge} ({kind}) {}: {reason}", decision.as_str()),
            FindingWire::Criterion {
                criterion, reason, ..
            } => format!("{criterion}: {reason}"),
        }
    }
}

impl TryFrom<FindingWire> for Finding {
    type Error = String;

    fn try_from(wire: FindingWire) -> Result<Self, Self::Error> {
        let formatted = wire.formatted();
        let (FindingWire::Judge { text, .. } | FindingWire::Criterion { text, .. }) = &wire;
        if *text != formatted {
            return Err(format!(
                "a finding's text {text:?} is not what its parts format to: {formatted:?}"
            ));
        }
        Ok(Self(wire))
    }
}

impl From<Finding> for FindingWire {
    fn from(finding: Finding) -> Self {
        finding.0
    }
}

impl JsonSchema for Finding {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Finding".into()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        FindingWire::json_schema(generator)
    }
}

impl Finding {
    /// A judge decision that was not `done`, with its text formatted from it.
    fn judge(judge: &str, kind: &str, decision: UnmetDecision, reason: &str) -> Self {
        Self::formatted(FindingWire::Judge {
            judge: judge.to_string(),
            kind: kind.to_string(),
            decision,
            reason: reason.trim().to_string(),
            text: String::new(),
        })
    }

    /// A boolean criterion verdict that was `false`, with its text formatted
    /// from it.
    fn criterion(criterion: &str, reason: &str) -> Self {
        Self::formatted(FindingWire::Criterion {
            criterion: criterion.to_string(),
            reason: reason.trim().to_string(),
            text: String::new(),
        })
    }

    /// `wire` with its text set to what its parts format to.
    fn formatted(mut wire: FindingWire) -> Self {
        let formatted = wire.formatted();
        let (FindingWire::Judge { text, .. } | FindingWire::Criterion { text, .. }) = &mut wire;
        *text = formatted;
        Self(wire)
    }

    /// The one-line text this finding is reported as on stderr.
    #[must_use]
    pub fn text(&self) -> &str {
        match &self.0 {
            FindingWire::Judge { text, .. } | FindingWire::Criterion { text, .. } => text,
        }
    }

    /// The structured parts [`text`](Self::text) is formatted from.
    #[must_use]
    pub fn parts(&self) -> FindingParts<'_> {
        match &self.0 {
            FindingWire::Judge {
                judge,
                kind,
                decision,
                reason,
                ..
            } => FindingParts::Judge {
                judge,
                kind,
                decision: *decision,
                reason,
            },
            FindingWire::Criterion {
                criterion, reason, ..
            } => FindingParts::Criterion { criterion, reason },
        }
    }
}

impl Verdict {
    /// The exit status this verdict is: [`EXIT_PASS`], [`EXIT_FAIL`] or
    /// [`EXIT_COULD_NOT_JUDGE`].
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        match self {
            Verdict::Pass => EXIT_PASS,
            Verdict::Fail { .. } => EXIT_FAIL,
            Verdict::CouldNotJudge { .. } => EXIT_COULD_NOT_JUDGE,
        }
    }

    /// The word a `judge-verdict` envelope names this verdict by.
    #[must_use]
    pub fn word(&self) -> VerdictWord {
        match self {
            Verdict::Pass => VerdictWord::Pass,
            Verdict::Fail { .. } => VerdictWord::Fail,
            Verdict::CouldNotJudge { .. } => VerdictWord::CouldNotJudge,
        }
    }
}

/// A finished judge-only run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Judged {
    /// What the judge side made of the material.
    pub verdict: Verdict,
    /// The bar it was judged against — the digest [`bar_fingerprint`] prints for
    /// the same target, and the one the stream's `member-settled` carries.
    pub bar_fingerprint: BarFingerprint,
    /// The member's onejudge report, where the run stored it, when it settled
    /// on one.
    pub report_path: Option<PathBuf>,
}

impl Judged {
    /// This verdict as the payload of the `judge-verdict` envelope a judge-only
    /// run publishes for `member`.
    #[must_use]
    pub fn payload(&self, member: &str) -> JudgeVerdict {
        let (findings, reason) = match &self.verdict {
            Verdict::Pass => (Vec::new(), None),
            Verdict::Fail { findings } => (findings.findings().cloned().collect(), None),
            Verdict::CouldNotJudge { reason } => (Vec::new(), Some(reason.clone())),
        };
        JudgeVerdict {
            domain: None,
            member: member.to_string(),
            bar_fingerprint: self.bar_fingerprint.as_str().to_string(),
            verdict: self.verdict.word(),
            findings,
            reason,
            truncated: false,
        }
    }
}

/// The material a judge-only member is launched with — what
/// [`crate::invoke::JudgeLaunch::judge_only`] carries.
#[derive(Debug, Clone)]
pub struct JudgeOnly {
    /// What the judge side judges, as onejudge takes it.
    pub input: onejudge::JudgeInput,
    /// The `--artifact`s, absolute; empty keeps the bar's own.
    pub artifacts: Vec<String>,
    /// The digest of the bar this run judges against.
    pub bar_fingerprint: BarFingerprint,
}

/// What [`crate::run`] is told to judge, prepared before the graph is read so a
/// request that cannot be honoured is refused before anything is created.
pub(crate) struct Judging {
    pub(crate) member: MemberName,
    persona: Option<ConfigRef>,
    input: onejudge::JudgeInput,
    artifacts: Vec<String>,
}

/// Print one digest of `target`'s bar, running nothing but its harness judges'
/// `oneharness config` and its llmlint judges' `llmlint fingerprint --judgment`.
///
/// # Errors
///
/// [`Error::InvalidConfig`] for a graph that does not read or validate, a member
/// that is absent or has no judge side, a persona or config that cannot be
/// read, and a harness judge's `oneharness config` or an llmlint judge's
/// `fingerprint --judgment` that fails.
pub fn bar_fingerprint(
    target: &Target,
    env: &BTreeMap<String, String>,
) -> Result<BarFingerprint, Error> {
    let mut resolver = Resolver::new();
    let document = resolver.resolve(&target.graph, None)?.clone();
    let mut graph = crate::run::read_graph(&document.content, &target.graph.0, |parsed| {
        crate::run::apply_background_env(parsed, env)?;
        crate::run::apply_overrides(parsed, &target.overrides)
    })?;
    crate::config::validate(&graph)?;
    let persona = persona_ref(target.persona.as_deref())?;
    let member = select(&mut graph, target.member.as_str(), persona)?.clone();
    // Where each harness judge's config is written for oneharness to resolve,
    // as a run writes it into the member's scratch; gone when this returns.
    let scratch = tempfile::tempdir().map_err(|err| {
        Error::InvalidConfig(format!(
            "cannot create a directory to resolve the judges' configs in: {err}"
        ))
    })?;
    let oneharness_bin = crate::run::oneharness_bin(env);
    let context = Context {
        domain: None,
        dir: &target.dir,
        scratch: scratch.path(),
        graph_dir: document.base_dir.as_deref(),
        personas: graph.personas.as_deref(),
        task: None,
        task_text: TaskText::under(graph.version),
        session: "bar-fingerprint",
        oneharness_bin: &oneharness_bin,
        background: false,
    };
    fingerprint(&member, &context, &mut resolver, &graph_env(&graph, env))
}

/// Run `request`'s member's judge side over its input, streaming envelopes to
/// `sink` as a run does.
///
/// # Errors
///
/// [`Error::InvalidConfig`] for everything that stops the judgement starting —
/// an input that cannot be read, a member that is absent or has no judge side,
/// and every refusal [`crate::run::run`] makes. A judgement that starts and
/// cannot finish is a [`Verdict::CouldNotJudge`], not an error.
pub fn run(
    request: &Request,
    sink: Box<dyn std::io::Write + Send>,
    env: &BTreeMap<String, String>,
) -> Result<Judged, Error> {
    let input = match &request.input {
        Input::File(path) => onejudge::JudgeInput::from_path(path).map_err(|err| {
            Error::InvalidConfig(format!("cannot read --input {}: {err}", path.display()))
        })?,
        Input::Text(text) => onejudge::JudgeInput::text(text.clone()),
    };
    let artifacts = request
        .artifacts
        .iter()
        .map(|path| {
            std::path::absolute(path)
                .map(|absolute| absolute.display().to_string())
                .map_err(|err| {
                    Error::InvalidConfig(format!(
                        "cannot resolve --artifact {}: {err}",
                        path.display()
                    ))
                })
        })
        .collect::<Result<_, _>>()?;
    let judging = Judging {
        member: request.target.member.clone(),
        persona: persona_ref(request.target.persona.as_deref())?,
        input,
        artifacts,
    };
    let run = crate::run::Request {
        graph: request.target.graph.clone(),
        task: request
            .task
            .clone()
            .or_else(|| Some(onejudge::cli::JUDGE_ONLY_TASK.to_string())),
        dir: request.target.dir.clone(),
        labels: request.labels.clone(),
        overrides: request.target.overrides.clone(),
        filter: request.filter.clone(),
        state_dir: request.state_dir.clone(),
        oneharness_bin: request.oneharness_bin.clone(),
        follow_events: None,
        continues: None,
    };
    crate::run::judge(&run, sink, env, &judging)
}

/// A `--persona` as the ref a member's `persona:` would carry: a name stays a
/// name, a URL stays a URL, and a path is made absolute against the caller's
/// working directory — a relative ref in a graph means the graph's directory,
/// and the caller who typed this one meant their own.
fn persona_ref(given: Option<&str>) -> Result<Option<ConfigRef>, Error> {
    let Some(given) = given else {
        return Ok(None);
    };
    if crate::persona::is_persona_name(given) || given.starts_with("https://") {
        return Ok(Some(ConfigRef(given.to_string())));
    }
    let absolute = std::path::absolute(given)
        .map_err(|err| Error::InvalidConfig(format!("cannot resolve --persona {given}: {err}")))?;
    Ok(Some(ConfigRef(absolute.display().to_string())))
}

/// Narrow `graph` to the one member being judged, which runs once, now: its
/// dependencies, schedule, scheduled notes and background flag belong to a
/// dispatch of the whole graph, not to one judgement of one member.
///
/// # Errors
///
/// [`Error::InvalidConfig`] when the graph has no such member, or it has no
/// judge side to run.
fn select<'a>(
    graph: &'a mut GraphConfig,
    name: &str,
    persona: Option<ConfigRef>,
) -> Result<&'a OnejudgeMember, Error> {
    let Some(member) = graph.members.remove(name) else {
        return Err(Error::InvalidConfig(format!(
            "--member {name:?}: graph {:?} has no such member (it has: {})",
            graph.name,
            graph.members.keys().cloned().collect::<Vec<_>>().join(", ")
        )));
    };
    let Member::Onejudge(mut member) = member else {
        return Err(Error::InvalidConfig(format!(
            "--member {name:?} is a single-sided member (kind: oneharness): it has no judge side \
             to run judge-only"
        )));
    };
    member.deps.clear();
    member.schedule = None;
    member.scheduled_notes.clear();
    member.background = None;
    if persona.is_some() {
        member.persona = persona;
    }
    graph.members.clear();
    graph
        .members
        .insert(name.to_string(), Member::Onejudge(member));
    match &graph.members[name] {
        Member::Onejudge(member) => Ok(member),
        Member::Oneharness(_) => unreachable!("inserted as a two-party member above"),
    }
}

/// [`select`] for a run: the one place [`crate::run`] narrows a graph.
pub(crate) fn narrow(graph: &mut GraphConfig, judging: &Judging) -> Result<(), Error> {
    select(graph, judging.member.as_str(), judging.persona.clone()).map(|_| ())
}

/// Arm `invocation` — the judged member's, as [`crate::invoke::build`] made it
/// — with the material and the bar it is judged against, returning that bar.
pub(crate) fn arm(
    invocation: &mut Invocation,
    member: &Member,
    context: &Context<'_>,
    resolver: &mut Resolver,
    env: &BTreeMap<String, String>,
    judging: &Judging,
) -> Result<BarFingerprint, Error> {
    let (Member::Onejudge(member), Launch::Judge(launch)) = (member, &mut invocation.launch) else {
        unreachable!("`narrow` keeps only a two-party member, and `build` launches one as such")
    };
    let bar = fingerprint(member, context, resolver, env)?;
    launch.judge_only = Some(JudgeOnly {
        input: judging.input.clone(),
        artifacts: judging.artifacts.clone(),
        bar_fingerprint: bar.clone(),
    });
    Ok(bar)
}

/// Read the judged member's settle as a verdict on its bar.
///
/// A settle that met the bar is a pass. One that did not is a fail only when the
/// judge side said *why* — a judge that did not pass, or a boolean verdict that
/// failed — because a fail without findings gives its caller nothing to act on;
/// a settle onejudge records as having no decision at all (`settled_reason`: an
/// answer that never parsed, or no instruction even asked again) could not
/// judge, and neither could a member that died or never started.
pub(crate) fn judged(outcome: Option<&Outcome>, scratch: &Path, bar: BarFingerprint) -> Judged {
    let path = scratch.join(REPORT_FILE);
    // onejudge's own `Report`, read back through its own type from the copy
    // the settle stored: what a decision is called, and where a verdict's value
    // lives, are onejudge's to say.
    let report: Option<onejudge::Report> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok());
    let report_path = report.as_ref().map(|_| path);
    let verdict = match outcome {
        Some(Outcome::Settled) => Verdict::Pass,
        Some(Outcome::Incomplete) => incomplete(report.as_ref()),
        Some(Outcome::Died(death)) => Verdict::CouldNotJudge {
            reason: format!(
                "the judge side died ({}): {}",
                death.rule.as_str(),
                death.payload.detail
            ),
        },
        Some(Outcome::Unstartable(why)) => Verdict::CouldNotJudge {
            reason: format!("the judge side could not start: {why}"),
        },
        // llmlint: ignore-block[changed_behavior_has_e2e] no input reaches this
        // arm: `narrow` leaves the judged member alone in the graph with no
        // dependency and no schedule, so the first wave always runs it and records
        // its outcome. It exists so the absence a bug elsewhere would cause is a
        // could-not-judge, never a pass.
        None => Verdict::CouldNotJudge {
            reason: "the judged member never ran".to_string(),
        },
        // llmlint: ignore-end[changed_behavior_has_e2e]
    };
    Judged {
        verdict,
        bar_fingerprint: bar,
        report_path,
    }
}

/// The verdict on a report that did not meet its bar — see [`judged`].
fn incomplete(report: Option<&onejudge::Report>) -> Verdict {
    // llmlint: ignore-block[changed_behavior_has_e2e] an incomplete settle is one
    // `settle_report` wrote a report for moments before, so this arm is reached
    // only when the host refused that write or the read back — a host failure no
    // graph, input or flag asks for. Its direction is the safe one: no report is
    // no judgement, never a fail with nothing in it.
    let Some(report) = report else {
        return Verdict::CouldNotJudge {
            reason: "the judge side settled without a report".to_string(),
        };
    };
    // llmlint: ignore-end[changed_behavior_has_e2e]
    if let Some(why) = &report.settled_reason {
        return Verdict::CouldNotJudge {
            reason: why.clone(),
        };
    }
    let judges = report
        .judge_decisions
        .iter()
        .flat_map(|turn| &turn.decisions)
        .filter_map(|decision| {
            UnmetDecision::of(decision.decision).map(|unmet| {
                Finding::judge(&decision.judge, &decision.kind, unmet, &decision.reason)
            })
        });
    let verdicts = report
        .verdicts
        .iter()
        .filter(|named| named.verdict.value == onejudge::JudgeValue::Bool(false))
        .map(|named| Finding::criterion(&named.criterion, &named.verdict.reason));
    match Findings::of(judges.chain(verdicts).collect()) {
        Some(findings) => Verdict::Fail { findings },
        // llmlint: ignore-block[changed_behavior_has_e2e] onejudge records a
        // judge-only run's bar as a boolean verdict whose value is whether it was
        // met, so a settle that did not meet it and carries no `settled_reason`
        // always holds that `false` verdict — a finding. This arm is what keeps
        // `Findings` non-empty should a later onejudge stop recording it, and it
        // reads that change as no judgement rather than an empty fail.
        None => Verdict::CouldNotJudge {
            reason: "the judge side neither passed the material nor said what it lacks".to_string(),
        },
        // llmlint: ignore-end[changed_behavior_has_e2e]
    }
}

/// The environment a run gives its members: the graph's `env:` block over this
/// process's, with the process-wide harness selection removed first — the same
/// composition [`crate::run`] exports, given here to an llmlint probe alone.
fn graph_env(graph: &GraphConfig, env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut composed = env.clone();
    composed.remove(crate::invoke::PROCESS_WIDE_HARNESS_ENV);
    for (key, value) in &graph.env {
        composed.insert(key.clone(), crate::run::expand(value, env));
    }
    composed
}

/// `member`'s bar, digested — see the module docs for what goes in.
pub(crate) fn fingerprint(
    member: &OnejudgeMember,
    context: &Context<'_>,
    resolver: &mut Resolver,
    env: &BTreeMap<String, String>,
) -> Result<BarFingerprint, Error> {
    let bar = crate::invoke::bar(member, context, resolver)?;
    let worktree = crate::invoke::worktree(member, context);
    let answer_settings = bar
        .harness
        .iter()
        .map(|probe| answer_settings(probe, context, env))
        .collect::<Result<Vec<_>, _>>()?;
    let llmlint = bar
        .llmlint
        .iter()
        .map(|probe| llmlint_fingerprint(probe, &worktree, env))
        .collect::<Result<Vec<_>, _>>()?;
    let material = serde_json::json!({
        "format": BAR_FORMAT,
        "member": bar.document,
        "answer_settings": answer_settings,
        "llmlint": llmlint,
    });
    let canonical = serde_json::to_vec(&canonicalize(material)).map_err(|err| {
        Error::InvalidConfig(format!("cannot serialize the bar to digest it: {err}"))
    })?;
    let digest = Sha256::digest(&canonical);
    Ok(BarFingerprint(
        digest.iter().map(|byte| format!("{byte:02x}")).collect(),
    ))
}

/// `value` with every mapping's keys sorted, so the digest does not depend on
/// the order a document happened to write them in.
fn canonicalize(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<String, Value> = map
                .into_iter()
                .map(|(key, value)| (key, canonicalize(value)))
                .collect();
            Value::Object(sorted.into_iter().collect())
        }
        Value::Array(items) => Value::Array(items.into_iter().map(canonicalize).collect()),
        other => other,
    }
}

/// One harness judge's `answer_settings`, as the `oneharness` its run would
/// spawn reports them for the config that run is handed — resolved through its
/// `extends` chain, under the environment the run gives its judges.
///
/// What oneharness reports there is exactly the model and settings that can
/// change a judge's answer, so everything else a config says — credentials,
/// accounts, identities, fallback order, unreachable variants, comments and
/// layout — is left out by the one tool that knows which is which.
fn answer_settings(
    probe: &crate::invoke::HarnessBar,
    context: &Context<'_>,
    env: &BTreeMap<String, String>,
) -> Result<Value, Error> {
    let bin = context.oneharness_bin;
    let refused = |why: String| {
        Error::InvalidConfig(format!(
            "judge entry {}: `{bin} config --format json` {why}",
            probe.entry
        ))
    };
    // Written beside the config a run of this member hands its judge, under a
    // name no run writes; removed once read, whatever the answer.
    let path = context
        .scratch
        .join(format!("bar-judge-{}.toml", probe.entry));
    std::fs::write(&path, &probe.config)
        .map_err(|err| refused(format!("could not be handed {}: {err}", path.display())))?;
    let output = std::process::Command::new(bin)
        .args(["config", "--format", "json", "--config"])
        .arg(&path)
        .env_clear()
        .envs(env)
        .stdin(std::process::Stdio::null())
        .output();
    let _ = std::fs::remove_file(&path);
    let output = output.map_err(|err| refused(format!("could not run: {err}")))?;
    if !output.status.success() {
        return Err(refused(format!(
            "failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    reported_answer_settings(&String::from_utf8_lossy(&output.stdout)).map_err(refused)
}

/// The `answer_settings` out of `oneharness config --format json`'s report,
/// and nothing else of it — not its schema version, the files it read, or any
/// version a later release adds — with each candidate's `model` kept or
/// dropped as [`MODEL_IS_JUDGE_CONTENT`] says.
fn reported_answer_settings(report: &str) -> Result<Value, String> {
    let report: Value = serde_json::from_str(report)
        .map_err(|err| format!("printed something that is not JSON: {err}"))?;
    let missing = || {
        format!(
            "reports no `answer_settings`; a bar fingerprint needs oneharness \
             {ONEHARNESS_ANSWER_SETTINGS_RELEASE} or later"
        )
    };
    let mut settings = report.get("answer_settings").cloned().ok_or_else(missing)?;
    let candidates = settings
        .get_mut("candidates")
        .and_then(Value::as_array_mut)
        .ok_or_else(missing)?;
    if !MODEL_IS_JUDGE_CONTENT {
        for candidate in candidates.iter_mut() {
            if let Some(candidate) = candidate.as_object_mut() {
                candidate.remove("model");
            }
        }
    }
    Ok(settings)
}

/// The options `<bin> fingerprint` takes, as its own `--help` lists them —
/// each spelling paired with whether it takes a value. llmlint is the one
/// source of which options decide a verdict, so this asks it rather than
/// keeping a copy of its command line here: an option a later llmlint adds is
/// forwarded the day it ships, and one it drops is never passed to a release
/// that would refuse it.
fn fingerprint_options(
    bin: &str,
    env: &BTreeMap<String, String>,
) -> Result<Vec<(String, bool)>, String> {
    let output = std::process::Command::new(bin)
        .args(["fingerprint", "--help"])
        .env_clear()
        .envs(env)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|err| format!("could not run `{bin} fingerprint --help`: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "`{bin} fingerprint --help` failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let options = options_listed(&String::from_utf8_lossy(&output.stdout));
    // A help that lists nothing is one this reader no longer understands, not
    // a command that takes no options: forwarding nothing would digest a bar
    // without the options that decide it.
    if options.is_empty() {
        return Err(format!(
            "`{bin} fingerprint --help` listed no option this can read, so which of the \
             judge's args decide its verdict is unknown"
        ));
    }
    Ok(options)
}

/// Options `fingerprint --help` lists that are never forwarded from a judge's
/// `args`: help itself, and the two that decide what `fingerprint` *prints*
/// rather than what it digests — `--judgment`, which is always passed, and
/// `--format`, which `lint` also takes and which would turn the one line read
/// back into a document.
const NOT_FORWARDED: [&str; 4] = ["-h", "--help", "--judgment", "--format"];

/// Every option a clap `--help` lists: each line that opens with `-` names
/// one or two spellings, and takes a value when a `<VALUE>` follows them.
fn options_listed(help: &str) -> Vec<(String, bool)> {
    let mut options = Vec::new();
    for line in help.lines().map(str::trim_start) {
        if !line.starts_with('-') {
            continue;
        }
        let head = line.split("  ").next().unwrap_or(line);
        let takes_value = head.contains('<');
        for word in head.split_whitespace() {
            let spelling = word.trim_end_matches(',');
            if spelling.starts_with('-') && !NOT_FORWARDED.contains(&spelling) {
                options.push((spelling.to_string(), takes_value));
            }
        }
    }
    options
}

/// The part of a judge's `args` its `fingerprint` takes, by `options` — see
/// [`fingerprint_options`]. The rest (`--label`, `--diff`, …) shape a run
/// rather than its bar; they are in the digest as the graph wrote them.
fn fingerprint_args(args: &[String], options: &[(String, bool)]) -> Vec<String> {
    let mut kept = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        // `--long=VALUE`, and a short option's attached `-cVALUE` / `-c=VALUE`,
        // carry their value in the one argument.
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, _)) if flag.starts_with("--") => (flag, true),
            _ if !arg.starts_with("--") && arg.len() > 2 && arg.is_char_boundary(2) => {
                (&arg[..2], true)
            }
            _ => (arg.as_str(), false),
        };
        let Some((_, takes_value)) = options.iter().find(|(name, _)| name == flag) else {
            continue;
        };
        if inline && !takes_value {
            continue;
        }
        kept.push(arg.clone());
        if *takes_value && !inline {
            if let Some(value) = args.next() {
                kept.push(value.clone());
            }
        }
    }
    kept
}

/// One llmlint judge's own `<bin> fingerprint --judgment`, run as onejudge
/// would run its `lint`: the same config, from the member's worktree, in the
/// member's environment. `--judgment` digests what the judge is asked and the
/// settings that can change its answer, leaving out how it is routed and every
/// tool's version.
fn llmlint_fingerprint(
    probe: &crate::invoke::LlmlintBar,
    worktree: &Path,
    env: &BTreeMap<String, String>,
) -> Result<String, Error> {
    let refused = |why: String| {
        Error::InvalidConfig(format!(
            "judge entry {}: `{} fingerprint --judgment` {why}",
            probe.entry, probe.bin
        ))
    };
    let options = if probe.args.is_empty() {
        Vec::new()
    } else {
        fingerprint_options(&probe.bin, env)
            .map_err(|why| Error::InvalidConfig(format!("judge entry {}: {why}", probe.entry)))?
    };
    let mut command = std::process::Command::new(&probe.bin);
    command.args(["fingerprint", "--judgment"]);
    if let Some(config) = &probe.config {
        command.arg("-c").arg(config);
    }
    command
        .arg("--cwd")
        .arg(worktree)
        .args(fingerprint_args(&probe.args, &options))
        .env_clear()
        .envs(env)
        .stdin(std::process::Stdio::null());
    let output = command
        .output()
        .map_err(|err| refused(format!("could not run: {err}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        // A release before `--judgment` refuses the flag by name.
        let needs = if stderr.contains("--judgment") {
            format!(
                "; a bar fingerprint needs `llmlint fingerprint --judgment`, which llmlint \
                 {LLMLINT_JUDGMENT_RELEASE} and later carry"
            )
        } else {
            String::new()
        };
        return Err(refused(format!(
            "failed ({}): {}{needs}",
            output.status,
            stderr.trim()
        )));
    }
    let digest = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if digest.len() != 64 || !digest.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')) {
        return Err(refused(format!(
            "printed {digest:?}, which is not one SHA-256 digest"
        )));
    }
    Ok(digest)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The subset of llmlint's own `fingerprint --help` the llmlint double
    /// answers with, which `tests/judged-lint/lint_llm_diff.rs` holds to the
    /// installed llmlint.
    const HELP: &str = include_str!("bin/llmlint-fingerprint-help.txt");

    #[test]
    fn the_options_forwarded_are_the_ones_fingerprint_lists() {
        let options = options_listed(HELP);
        assert_eq!(
            options,
            [
                ("-c".to_string(), true),
                ("--config".to_string(), true),
                ("--oneharness-config".to_string(), true),
                ("--oneharness-bin".to_string(), true),
                ("--model".to_string(), true),
                ("--prompt-template".to_string(), true),
                ("--schema-max-retries".to_string(), true),
                ("--rationales".to_string(), false),
                ("--no-rationales".to_string(), false),
                ("--max-prompt-chars".to_string(), true),
                ("--cwd".to_string(), true),
            ],
            "every option but help, `--judgment` and `--format`"
        );
        let args: Vec<String> = [
            "--label",
            "k=v",
            "--model",
            "m",
            "--no-ignore-check",
            "--config=x.yml",
            "--rationales",
            "-c",
            "extra.yml",
            "-cattached.yml",
            "-c=equals.yml",
            "-x",
        ]
        .map(str::to_string)
        .to_vec();
        assert_eq!(
            fingerprint_args(&args, &options),
            [
                "--model",
                "m",
                "--config=x.yml",
                "--rationales",
                "-c",
                "extra.yml",
                "-cattached.yml",
                "-c=equals.yml",
            ]
        );
    }

    /// Only `answer_settings` is read out of `oneharness config`'s report:
    /// a report that differs in nothing else a judge's answer depends on — its
    /// schema version, the files it read, a version a later release adds —
    /// reads the same, and one with no `answer_settings` names the release
    /// that reports them.
    #[test]
    fn only_the_answer_settings_are_read_out_of_oneharness_config() {
        let settings = serde_json::json!({"candidates": [
            {"harness": "claude-code", "model": "opus", "settings": {"mode": "read-only"}}
        ]});
        let one = serde_json::json!({
            "schema_version": "1", "config_files": ["/a/judge.toml"],
            "harnesses": {"value": ["claude-code"]}, "answer_settings": settings,
        });
        let two = serde_json::json!({
            "schema_version": "2", "config_files": ["/b/judge.toml", "/b/parent.toml"],
            "oneharness_version": "9.9.9", "harnesses": {"value": ["claude-code:api"]},
            "answer_settings": settings,
        });
        assert_eq!(
            reported_answer_settings(&one.to_string()).expect("reported"),
            reported_answer_settings(&two.to_string()).expect("reported"),
        );
        assert_eq!(
            reported_answer_settings(&one.to_string()).expect("reported")["candidates"][0]["model"],
            "opus",
            "the model is judge content while MODEL_IS_JUDGE_CONTENT says so"
        );
        for older in [
            serde_json::json!({"schema_version": "1"}),
            serde_json::json!({"answer_settings": {}}),
        ] {
            let refused = reported_answer_settings(&older.to_string()).expect_err("refused");
            assert!(
                refused.contains(ONEHARNESS_ANSWER_SETTINGS_RELEASE),
                "{refused}"
            );
        }
        assert!(reported_answer_settings("not json")
            .expect_err("refused")
            .contains("not JSON"));
    }

    #[test]
    fn a_digest_does_not_depend_on_key_order() {
        let one = serde_json::json!({"b": 1, "a": {"y": 2, "x": [ {"q": 1, "p": 2} ]}});
        let two = serde_json::json!({"a": {"x": [ {"p": 2, "q": 1} ], "y": 2}, "b": 1});
        assert_eq!(
            serde_json::to_string(&canonicalize(one)).unwrap(),
            serde_json::to_string(&canonicalize(two)).unwrap()
        );
    }

    #[test]
    fn a_fail_is_never_empty() {
        assert!(Findings::of(Vec::new()).is_none());
        let findings = Findings::of(vec![
            Finding::judge(
                "lint",
                "llmlint",
                UnmetDecision::Continue,
                " two violations\n",
            ),
            Finding::criterion("the task is complete", "not yet"),
        ])
        .expect("two findings");
        assert_eq!(
            findings.iter().collect::<Vec<_>>(),
            [
                "lint (llmlint) continue: two violations",
                "the task is complete: not yet"
            ]
        );
        assert_eq!(findings.len(), 2);
        assert!(!findings.is_empty());
        assert_eq!(
            serde_json::to_value(&findings).expect("serializes"),
            serde_json::json!([
                {"source": "judge", "judge": "lint", "kind": "llmlint", "decision": "continue",
                 "reason": "two violations", "text": "lint (llmlint) continue: two violations"},
                {"source": "criterion", "criterion": "the task is complete", "reason": "not yet",
                 "text": "the task is complete: not yet"}
            ])
        );
        assert!(matches!(incomplete(None), Verdict::CouldNotJudge { .. }));
    }
}
