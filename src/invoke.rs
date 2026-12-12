//! Preparing one member for launch.
//!
//! This is the whole of what `docs/contract.md` means by "prepares each member's
//! launch": a member's refs are resolved, its persona is merged onto its base,
//! each side's oneharness config is written into the run's own directory, and
//! what actually starts the member is assembled — a onejudge plan for a
//! two-party member, an oneharness run request for the single-sided one, each
//! driven by this process itself. Nothing here selects a harness, a model chain,
//! or a fallback order —
//! those live in the oneharness config files a graph names, and this module only
//! ever *carries* them.
//!
//! # How each side is pinned, in a process shared with every other member
//!
//! Both conversation sides are pinned by file: onejudge's `judge_config` and
//! `worker_config` name the resolved configs in the member's scratch. The worker
//! layers history defaults and that stamped file alone, without discovering a
//! project config from the conversation's worktree.
//!
//! Naming a worktree, rather than changing directory into it: a process has one working
//! directory and this one runs every member of the graph at once, so a member
//! that pinned its side by `cd`-ing would pin its siblings too. Everything
//! per-member is therefore carried *in the files this module writes*, never in
//! process-wide state — which is also why the two settings below are stamped into
//! a side's resolved config rather than exported:
//!
//! * A `model` override, because a config's per-harness `model` beats
//!   `ONEHARNESS_MODEL`, so exporting it would be a setting that silently loses.
//!   Stamping the per-harness sections is what the contract's pairing rule makes
//!   safe — a chain of one harness family has one set of sections to stamp.
//! * The member's `mode` and its [`crate::scratch::SCRATCH_ENV`] ownership stamp,
//!   because both are *per-member* values that would otherwise have to be
//!   exported from a process shared with every other member. oneharness's config
//!   carries both — `mode` at the top level, and `[env]` as the environment every
//!   harness process it starts is given — so the stamp reaches the harness the
//!   same way it always did: fixed at `exec`, on a process no walk from this one
//!   would find once its parent is gone. The stamp goes on every side; the
//!   `mode` on the agent side alone, because a judge's posture is its own
//!   config's over onejudge's read-only default — see `judge_config`.
//!
//! Writing the operator's config somewhere else is also why `anchor_paths`
//! below exists: a path written relative to that file has to be made absolute
//! here, while the directory it was written in is still known.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::Value;
use toml_edit::{DocumentMut, Item};

use crate::anchor::{anchored, anchored_path};
use crate::config::{AgentSide, ConfigRef, JudgeSide, Member, OnejudgeMember, Settings, TaskText};
use crate::error::Error;
use crate::persona::{self, Persona};
use crate::resolve::{ResolvedRef, Resolver};

/// The file name oneharness discovers upward from a working directory. Writing
/// the agent side's resolved config here is what pins that side.
pub const AGENT_CONFIG_FILE: &str = "oneharness.toml";

/// The judge side's config, named on its own `oneharness run --config`.
pub const JUDGE_CONFIG_FILE: &str = "oneharness.judge.toml";

/// The effective onejudge config a `kind: onejudge` member runs.
pub const ONEJUDGE_CONFIG_FILE: &str = "onejudge.yaml";

/// Where a member's `mode` lands.
///
/// onejudge's own config schema has no approval mode — it rejects the key
/// outright — because the mode is a harness posture, and oneharness is what maps
/// it to each harness's native mechanism. oneharness reads it from this variable,
/// which beats both sides' config files, so one member's `mode` reaches the agent
/// side and the judge side alike.
///
/// It is exported only for a **single-sided** member, which is still a child
/// process of its own and so has an environment of its own. A two-party member is
/// driven in this process, shared with every other member, so its `mode` is
/// stamped into each side's resolved config instead — see this module's own
/// documentation.
pub const MODE_ENV: &str = "ONEHARNESS_MODE";

/// oneharness's process-wide identity selection — the one variable that *beats*
/// a config's own `harnesses` chain.
///
/// The mirror image of the `ONEHARNESS_MODEL` case above, and the dangerous half.
/// A graph names an oneharness config per side and this crate hands each side
/// exactly that config; if a value the launching process happened to export then
/// overrides it, the graph did not choose anything — the run silently spends a
/// different subscription than the one it was pointed at. That launcher is not
/// hypothetical: ai-orchestrator, the system this crate was extracted from,
/// *exports* this variable around everything it dispatches.
///
/// So it is dropped from what a member inherits. It is not forbidden: a graph
/// that means to select this way says so in its own `env:` block, which is
/// applied afterwards and wins.
pub const PROCESS_WIDE_HARNESS_ENV: &str = "ONEHARNESS_HARNESSES";

/// How one member is started: which engine drives it, and over what config.
///
/// Neither kind is a process. What differs is the engine and the config shape,
/// which is exactly the two variants.
#[derive(Debug, Clone)]
pub enum Launch {
    /// onejudge's own run driver, over the config written into the member's
    /// scratch, driven in this process.
    Judge(Box<JudgeLaunch>),
    /// oneharness's own run driver, over the resolved oneharness config written
    /// into the member's scratch, driven in this process.
    Harness(Box<HarnessLaunch>),
}

/// Everything driving one single-sided member in this process needs.
///
/// A value this crate builds and can assert on rather than a `RunRequest`
/// assembled inline at the call, for the reason the argv it replaces was one: it
/// is the record of what was decided, and it is what `member-started` reports.
/// [`HarnessLaunch::request`](crate::harness) is the mapping onto oneharness's own
/// request, field by field.
#[derive(Debug, Clone)]
pub struct HarnessLaunch {
    /// The resolved oneharness config written into the member's scratch. Kept as
    /// a path rather than parsed content because it is also the run's evidence:
    /// an operator reads this file to see exactly what the member ran.
    pub config: PathBuf,
    /// The directory this member's harness works in — `member_dir`, and the value
    /// that used to be `oneharness run --cwd`.
    ///
    /// Named to oneharness rather than entered, for [`JudgeLaunch::worktree`]'s
    /// reason: it is not *this process's* working directory, which is shared with
    /// every other member.
    pub worktree: PathBuf,
    /// The task prose this member's turn is given.
    ///
    /// The *member's* prose. What its turn actually receives is this with
    /// [`views`](Self::views) folded in front of it, which is decided per turn
    /// rather than here: a scheduled member runs its views every firing, so a
    /// prompt built once would be the first turn's context served forever.
    pub prompt: String,
    /// The views run immediately before each of this member's turns, whose output
    /// is prepended to what that turn receives — see [`crate::preturn`].
    ///
    /// Empty for a member that declared none, which is a member no part of that
    /// module touches.
    pub views: Vec<crate::preturn::View>,
    /// How this member's turn reports what it did, which is **its own resolved
    /// config's** decision — see [`Reporting`]. Carried as the decision rather
    /// than re-derived at the call, because a run that asked the config twice
    /// could answer differently the second time.
    pub reporting: Reporting,
    // llmlint: ignore-block[invalid_states_unrepresentable] a `String` for the
    // reason [`JudgeLaunch::session`] records: what a session handle may be is
    // oneharness's rule, applied by it on both ends.
    /// The handle this member's turns are addressed by when they open with
    /// control — see [`crate::harness`] for which ones do. Each turn takes a
    /// handle of its own under it, so a scheduled member's firings never
    /// continue one another's conversation.
    pub session: String,
    // llmlint: ignore-end[invalid_states_unrepresentable]
}

/// Everything driving one two-party member in this process needs.
#[derive(Debug, Clone)]
pub struct JudgeLaunch {
    /// The effective onejudge config written into the member's scratch. Kept as
    /// a path rather than a parsed plan because it is also the run's evidence:
    /// an operator reads this file to see exactly what the member ran.
    pub config: PathBuf,
    /// The task prose this member drives to completion.
    pub task: String,
    /// The directory this member's harness works in — `member_dir`, the same
    /// value a single-sided member's `--cwd` gets: the member's own `dir` when
    /// it named one, and the graph's when it did not.
    ///
    /// Named to oneharness rather than entered, because it is not *this
    /// process's* working directory: this one is shared with every other member.
    /// It **is** a working directory in every other sense — onejudge takes it as
    /// the conversation's skill directory and puts it on the agent side's
    /// `oneharness run --cwd` — and that is the whole of what it is for.
    ///
    /// Repointing it needs [`Self::agent_config`] set too, or the member reverts
    /// to whatever config sits above the operator's directory: until that field
    /// existed, this one was also the only thing pinning the agent side.
    pub worktree: PathBuf,
    /// The agent side's resolved oneharness config, pinned by name rather than by
    /// where the harness happens to run.
    ///
    /// Composed as onejudge's `worker_config` on the provider running the worker
    /// side, so project config discovery cannot add routing from the worktree.
    pub agent_config: PathBuf,
    // llmlint: ignore-block[invalid_states_unrepresentable] the handle is a
    // `String` for the reason [`crate::control::Address::session`] records: what
    // a session handle may be is oneharness's rule, applied by it on both ends,
    // and a type here would either restate rules this crate does not own or
    // refuse a value oneharness accepts. It is written verbatim into the member's
    // onejudge config as `session:`, which is a YAML string either way.
    /// The session handle threaded across this member's turns, which is also
    /// how an `oneagentgraph interrupt` addresses the turn in flight — see
    /// [`crate::control`].
    pub session: String,
    // llmlint: ignore-end[invalid_states_unrepresentable]
    /// The pace this member's one conversation runs at, when its schedule paces
    /// it — see [`crate::judge::Pace`]. `None` for a conversation that is never
    /// held, which is every two-party member written before graph schema
    /// version [`crate::config::FIRST_TWO_PARTY_JOB_VERSION`].
    pub pace: Option<crate::judge::Pace>,
    /// The material this member's judge side judges in place of an agent's
    /// turn, when the run is `run --judge-only` — see [`crate::judge_only`].
    /// `None`, which is every launch [`build`] makes, is a normal two-party run.
    pub judge_only: Option<crate::judge_only::JudgeOnly>,
    /// The earlier run this member's agent side may continue, when the run was
    /// given one — see [`crate::continuation`]. `None`, which is every launch
    /// [`build`] makes, starts the agent side fresh.
    pub continuation: Option<crate::continuation::Continuation>,
}

/// One member, ready to start.
#[derive(Debug, Clone)]
pub struct Invocation {
    /// Which program's contract this member settles under, because the two read
    /// their outcomes differently.
    pub kind: crate::member::Kind,
    /// What starting it means, and where — a child process's working directory
    /// and an in-process member's worktree are different things, so each rides
    /// the variant it belongs to rather than one field claiming to be both.
    pub launch: Launch,
    /// The persona label to stamp on this member's events, when it has one.
    pub persona: Option<String>,
    /// What this member adds to the process environment of a child it starts,
    /// over and above the graph's own `env` block. Empty for a member with no
    /// child process of its own.
    pub env: Vec<(String, String)>,
    /// Every config ref this member read, content-addressed for the run record.
    pub refs: Vec<ResolvedRef>,
}

/// What a member's invocation is built against.
#[derive(Debug, Clone)]
pub struct Context<'a> {
    /// The directory the graph was told to work in.
    pub dir: &'a Path,
    /// Where this member's generated config files are written.
    pub scratch: &'a Path,
    /// The directory relative refs in the graph document resolve against.
    pub graph_dir: Option<&'a Path>,
    /// The graph's own persona catalog, when it named one — see
    /// [`crate::config::GraphConfig::personas`].
    pub personas: Option<&'a Path>,
    /// The task prose, when the run supplied one.
    pub task: Option<&'a str>,
    /// How a member's own task text is read, which the graph document's schema
    /// decided — see [`crate::config::TaskText`].
    pub task_text: TaskText,
    /// The session name threaded across this member's turns.
    pub session: &'a str,
    /// The `oneharness` binary onejudge shells out to, and that a single-sided
    /// member runs directly.
    pub oneharness_bin: &'a str,
    /// Whether this member is background — the run does not stay open for it —
    /// which is [`crate::config::GraphConfig::is_background`]'s answer and is
    /// taken here rather than re-derived, because what an omission means is the
    /// whole graph's to say. A paced two-party member's conversation is built to
    /// know it: a background one ends at the run's quiescence rather than
    /// opening another turn.
    pub background: bool,
    /// The confidentiality domain this member is sealed in —
    /// [`crate::config::member_domain`]'s answer, taken here rather than
    /// re-derived. `Some` writes `domain = "<name>"` into every harness side's
    /// resolved config, composes each side to run through the linked engine
    /// rather than a spawned `oneharness`, and anchors a command judge's
    /// program to the graph document's directory; `None` composes exactly what
    /// this module always has.
    pub domain: Option<&'a crate::config::DomainName>,
}

/// Build one member's invocation, resolving everything it names.
///
/// # Errors
///
/// [`Error::InvalidConfig`] when a ref cannot be read, a persona is invalid, a
/// base cannot be merged with one, the model pairing rule is broken, or a
/// generated file cannot be written.
pub fn build(
    member: &Member,
    context: &Context<'_>,
    resolver: &mut Resolver,
) -> Result<Invocation, Error> {
    // A catalog the graph named is read whether or not this member looks in it:
    // an unreadable one is the operator's mistake wherever it is found, and a run
    // that only surfaced it once somebody wrote a name-shaped `persona:` would
    // surface it a dispatch later than the graph it was written in.
    catalog_root(context)?;
    match member {
        Member::Onejudge(member) => onejudge(member, context, resolver),
        Member::Oneharness(member) => {
            let (config, persona_label) = harness_side(
                &member.oneharness_config,
                member.persona.as_ref(),
                Side {
                    domain: context.domain,
                    ..Side::default()
                },
                context,
                resolver,
            )?;
            let path = context.scratch.join(AGENT_CONFIG_FILE);
            write(&path, &config)?;
            Ok(Invocation {
                kind: crate::member::Kind::Oneharness,
                launch: Launch::Harness(Box::new(HarnessLaunch {
                    config: path,
                    worktree: scratch_anchored(
                        member_dir(member.dir.as_deref(), context),
                        context.scratch,
                    ),
                    prompt: member_task(member.task.as_deref(), context)?,
                    reporting: reporting(&config, &member.oneharness_config.0)?,
                    views: member
                        .pre_turn
                        .iter()
                        .map(crate::preturn::View::declared)
                        .collect(),
                    session: context.session.to_string(),
                })),
                persona: persona_label,
                env: Vec::new(),
                refs: resolver.inventory(),
            })
        }
    }
}

/// Build a two-party member's invocation.
fn onejudge(
    member: &OnejudgeMember,
    context: &Context<'_>,
    resolver: &mut Resolver,
) -> Result<Invocation, Error> {
    let base = resolver
        .resolve(&member.base_config, context.graph_dir)?
        .clone();
    let (persona, label) = load_persona(member.persona.as_ref(), context, resolver)?;
    // What the merged config must hold is onejudge's to say, and it is said one
    // layer down: `judge::run` builds onejudge's own plan from this document, so
    // a field onejudge needs and nobody supplied is refused there, by the crate
    // that knows. Nothing is checked for a second time here.
    let mut effective = persona::merge(&base.content, &member.base_config.0, &persona)?;

    let side = Side {
        model: member.agent.model.as_deref(),
        mode: Some(member.mode.as_str()),
        scratch: Some(context.scratch),
        domain: context.domain,
    };
    let (agent_config, _) = harness_side(
        &member.agent.oneharness_config,
        None,
        side,
        context,
        resolver,
    )?;
    let agent_path = context.scratch.join(AGENT_CONFIG_FILE);
    write(&agent_path, &agent_config)?;

    let provider = provider_block(
        &member.judge,
        &member.judge_settings,
        &member.agent,
        context,
        resolver,
    )?;
    if let Some(domain) = context.domain {
        refuse_unsealable(&provider, domain)?;
    }
    let map = effective.as_object_mut().expect("merge returns a mapping");
    anchor_skill(map, base.base_dir.as_deref());
    map.insert("provider".into(), provider);
    map.insert("session".into(), Value::String(context.session.to_string()));
    if let Some(cap) = member.max_turns {
        // The block the cap is written into, made rather than found. A base may
        // write `user:` with nothing under it — to onejudge that is a run with no
        // simulated user at all, and a perfectly good config — and a persona that
        // brings no `user` of its own leaves it exactly as the base wrote it. So
        // what is there is not always a mapping, and assuming one turned a
        // configuration a member could have run into a panic.
        let mut user = match map.get("user") {
            Some(Value::Object(user)) => user.clone(),
            _ => serde_json::Map::new(),
        };
        user.insert("max_turns".into(), Value::Number(cap.into()));
        map.insert("user".into(), Value::Object(user));
    }
    if let Some(thresholds) = member.idle_compact {
        idle_compact_over(map, thresholds);
    }
    required_skills_over(map, &member.required_skills);

    let config_path = context.scratch.join(ONEJUDGE_CONFIG_FILE);
    let rendered = crate::yaml::to_string(&effective).map_err(|err| {
        Error::InvalidConfig(format!("cannot render the effective config: {err}"))
    })?;
    write(&config_path, &rendered)?;

    let prose = member_task(member.task.as_deref(), context)?;

    Ok(Invocation {
        kind: crate::member::Kind::Onejudge,
        launch: Launch::Judge(Box::new(JudgeLaunch {
            config: config_path,
            task: prose,
            // The conversation's worktree: the member's own `dir` when it named
            // one, resolved exactly as a single-sided member's is, and the
            // graph's directory when it did not. Nothing else moves for it —
            // the agent side is pinned to `agent_config` by name, so a member
            // working elsewhere still runs under the config the graph gave it.
            worktree: member_dir(member.dir.as_deref(), context),
            agent_config: agent_path,
            session: context.session.to_string(),
            // The hold between turns, from the schedule as written: `every` is
            // the cadence whatever the schema, and the first delay is the run's
            // clock's — resolved there, where the schema is known.
            pace: member.schedule.as_ref().map(|schedule| crate::judge::Pace {
                every: std::time::Duration::from_secs(schedule.every),
                background: context.background,
            }),
            judge_only: None,
            continuation: None,
        })),
        persona: label,
        // Nothing: this member starts no child process of its own, so it has no
        // environment to add to. Its `mode` and its ownership stamp are in the
        // resolved configs written above.
        env: Vec::new(),
        refs: resolver.inventory(),
    })
}

/// Write a member's `idle_compact` over the effective config's own, one key at a
/// time: each threshold the member sets replaces the base's or persona's for that
/// side, and each it leaves unset keeps theirs.
///
/// Where the base and persona name no thresholds — no key, an empty one, or
/// anything that is not a mapping — the member's are the whole block.
fn idle_compact_over(
    config: &mut serde_json::Map<String, Value>,
    thresholds: onejudge::IdleCompact,
) {
    let Ok(Value::Object(set)) = serde_json::to_value(thresholds) else {
        return;
    };
    match config.get_mut("idle_compact") {
        Some(Value::Object(block)) => block.extend(set),
        _ => {
            config.insert("idle_compact".into(), Value::Object(set));
        }
    }
}

/// Write a member's `required_skills` over the effective config's own.
///
/// An empty list writes nothing, so a member naming none composes the config it
/// always did — and keeps a list its base config names.
fn required_skills_over(config: &mut serde_json::Map<String, Value>, skills: &[String]) {
    if !skills.is_empty() {
        config.insert("required_skills".into(), serde_json::json!(skills));
    }
}

/// Everything a two-party member's verdict is judged against, gathered the way
/// [`build`] gathers it and without writing or launching anything — the
/// material [`crate::judge_only`] digests into a bar fingerprint.
///
/// Read through the same resolver, catalog lookup and persona merge a dispatch
/// of this member uses, so the bar digested is the bar a run of it applies: the
/// member's own judge list and `judge_settings` as the graph wrote them, the
/// persona document the member resolves to, and the effective onejudge config
/// that persona merges into — less the keys a judge never reads (`provider`,
/// which the judge list above stands for; `session`; `task`; `skill`; and
/// `user.max_turns`, which bounds the agent loop and not the bar).
///
/// A harness judge's share of the bar is the model and settings its oneharness
/// config resolves to, which only oneharness can resolve — through `extends`,
/// under the environment — so each one is returned as the config to ask it
/// about rather than read here, and its text, which is mostly routing, is not
/// part of the bar. An llmlint judge's bar is the rules it would load, which only
/// llmlint can enumerate, so each one is returned as what to ask it too.
pub(crate) struct Bar {
    /// The material this crate can read for itself, as one JSON document.
    pub(crate) document: Value,
    /// Each harness judge, in list order, as the config to ask oneharness about.
    pub(crate) harness: Vec<HarnessBar>,
    /// Each llmlint judge, in list order, as the `llmlint fingerprint` to run.
    pub(crate) llmlint: Vec<LlmlintBar>,
}

/// One harness judge's side of a [`Bar`]: the oneharness config a run of it
/// hands over, which `oneharness config` resolves to its `answer_settings`.
pub(crate) struct HarnessBar {
    /// The judge's 1-based position in the member's list, for a refusal.
    pub(crate) entry: usize,
    /// The config as the judge's run is handed it — its paths anchored and its
    /// `model` stamped — but with no run's scratch or domain stamped in, neither
    /// of which a judge's answer depends on.
    pub(crate) config: String,
}

/// One llmlint judge's side of a [`Bar`]: what `<bin> fingerprint` is asked.
pub(crate) struct LlmlintBar {
    /// The judge's 1-based position in the member's list, for a refusal.
    pub(crate) entry: usize,
    /// The executable, as onejudge would run it.
    pub(crate) bin: String,
    /// The judge's config, absolute, exactly as onejudge is handed it.
    pub(crate) config: Option<PathBuf>,
    /// The judge's own extra `args`.
    pub(crate) args: Vec<String>,
}

/// Gather `member`'s [`Bar`] against `context`.
///
/// # Errors
///
/// [`Error::InvalidConfig`] for the refusals [`build`] gives the same inputs: a
/// ref that cannot be read, a persona that does not load or merge, an llmlint
/// config that is not a readable file.
pub(crate) fn bar(
    member: &OnejudgeMember,
    context: &Context<'_>,
    resolver: &mut Resolver,
) -> Result<Bar, Error> {
    catalog_root(context)?;
    let base = resolver
        .resolve(&member.base_config, context.graph_dir)?
        .clone();
    let persona_text = match &member.persona {
        Some(reference) => Some(persona_document(reference, context, resolver)?.0),
        None => None,
    };
    let (persona, _) = load_persona(member.persona.as_ref(), context, resolver)?;
    let mut effective = persona::merge(&base.content, &member.base_config.0, &persona)?;
    if let Some(map) = effective.as_object_mut() {
        for key in ["provider", "session", "task", "skill"] {
            map.remove(key);
        }
        if let Some(Value::Object(user)) = map.get_mut("user") {
            user.remove("max_turns");
        }
        // Part of the bar: onejudge adds a clause per required skill to the
        // completion criterion and names each to every judge.
        required_skills_over(map, &member.required_skills);
    }
    let mut harnesses = Vec::new();
    let mut llmlint = Vec::new();
    for (index, judge) in member.judge.iter().enumerate() {
        let entry = index + 1;
        match judge {
            JudgeSide::Harness(harness) => {
                let (config, _) = harness_side(
                    &harness.oneharness_config,
                    None,
                    Side {
                        model: harness.model.as_deref(),
                        mode: None,
                        scratch: None,
                        domain: None,
                    },
                    context,
                    resolver,
                )
                .map_err(|err| match err {
                    Error::InvalidConfig(why) => {
                        Error::InvalidConfig(format!("judge entry {entry}: {why}"))
                    }
                    other => other,
                })?;
                harnesses.push(HarnessBar { entry, config });
            }
            JudgeSide::Llmlint(side) => {
                llmlint.push(LlmlintBar {
                    entry,
                    bin: side.bin.clone().unwrap_or_else(|| "llmlint".to_string()),
                    config: side
                        .config
                        .as_ref()
                        .map(|config| llmlint_config(config, entry, context))
                        .transpose()?,
                    args: side.args.clone(),
                });
            }
            JudgeSide::Command(_) => {}
        }
    }
    let document = serde_json::json!({
        "judge": member.judge,
        "judge_settings": member.judge_settings,
        "persona": persona_text,
        "bar": effective,
    });
    Ok(Bar {
        document,
        harness: harnesses,
        llmlint,
    })
}

/// The directory a member works in, as [`build`] resolves it — what an llmlint
/// judge of it is fingerprinted from.
pub(crate) fn worktree(member: &OnejudgeMember, context: &Context<'_>) -> PathBuf {
    member_dir(member.dir.as_deref(), context)
}

/// Anchor a base config's own `skill:` to the directory its author wrote it in.
///
/// onejudge resolves a config-file `skill:` against *that config's* directory,
/// and the config it is handed is the merged copy this module writes into the
/// member's scratch — a directory the author never saw. So a relative skill has
/// to be made absolute here, where the base's own directory is still known, or
/// it resolves under the scratch and the member dies having found no `SKILL.md`.
///
/// A base fetched over https has no directory for a relative path to mean
/// anything against, so its skill is left exactly as written: onejudge refuses it
/// by name, which is a better answer than a path this crate invented.
fn anchor_skill(config: &mut serde_json::Map<String, Value>, base_dir: Option<&Path>) {
    let Some(base_dir) = base_dir else {
        return;
    };
    let Some(named) = config.get("skill").and_then(Value::as_str) else {
        return;
    };
    let Some(anchored) = anchored(base_dir, named) else {
        return;
    };
    config.insert("skill".into(), Value::String(anchored));
}

/// How a single-sided member's turn reports what it did.
///
/// The two are exclusive in oneharness and on the wire — a turn either publishes
/// its events as they happen or publishes one report at the end — so they are
/// one value with two states rather than a flag some later branch could read as
/// neither or both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reporting {
    /// Events published to the run's sink as they occur
    /// (`RunRequest::stream: Some(true)`).
    Streamed,
    /// No incremental publishing: one report, returned by the run
    /// (`RunRequest::stream: Some(false)`).
    ///
    /// This is where the argv this replaces carried `--compact`, and the flag has
    /// no counterpart here by design: `--compact` is how the *CLI prints* a
    /// buffered report onto a pipe a reader took a line at a time, and a library
    /// call has the report as its return value with no printing in between.
    Buffered,
}

impl Reporting {
    /// Whether this shape publishes its events as they happen, which is what
    /// `RunRequest::stream` takes.
    #[must_use]
    pub fn streams(self) -> bool {
        matches!(self, Self::Streamed)
    }
}

/// Which of those a single-sided member's run takes, which is **its own resolved
/// config's** decision rather than this crate's.
///
/// A flag beats config in oneharness, so the `--stream` this argv used to carry
/// unconditionally was an override an operator had no way to win against: it put
/// `stream = false` and `schema_file` — a validated answer, which oneharness
/// refuses to *stream* — out of reach. A config declaring neither streams, as
/// every graph already written does.
///
/// Both keys are *read* here, so both are checked here, the pairing that
/// contradicts itself included: a member that died on a config error two
/// processes down is a worse answer than one sentence naming the file and the
/// key.
///
/// # Errors
///
/// [`Error::InvalidConfig`] when the config is not TOML, when either key holds a
/// value this cannot read, or when the two contradict each other.
fn reporting(config: &str, origin: &str) -> Result<Reporting, Error> {
    let document: DocumentMut = config
        .parse()
        .map_err(|err| Error::InvalidConfig(format!("{origin} is not valid TOML: {err}")))?;
    let schema = match document.get("schema_file") {
        None => false,
        // A value that names a file. An empty one names none — oneharness reads
        // it as the directory the harnesses run in and dies on that — and a
        // value that is not a string at all is not a path; both are refused
        // rather than quietly deciding this member's run for it.
        //
        // Checked here as well as in [`anchor`], which type-checks the same key
        // while stamping, because a config fetched over https is never anchored:
        // it has no directory to anchor to, and this is then the only place its
        // `schema_file` is read at all.
        Some(named) if named.as_str().is_some_and(|path| !path.is_empty()) => true,
        Some(_) => {
            return Err(Error::InvalidConfig(format!(
                "{origin}: `schema_file` must be a path — the JSON Schema this member's answer                  is validated against"
            )))
        }
    };
    match document.get("stream") {
        Some(declared) => match declared.as_bool() {
            Some(true) if schema => Err(Error::InvalidConfig(format!(
                "{origin}: `stream = true` and `schema_file` cannot both hold — oneharness \
                 validates a structured answer against the complete response, so a schema run \
                 does not stream. Drop one of them."
            ))),
            Some(true) => Ok(Reporting::Streamed),
            Some(false) => Ok(Reporting::Buffered),
            None => Err(Error::InvalidConfig(format!(
                "{origin}: `stream` must be true or false — it is whether this member's run \
                 streams its events"
            ))),
        },
        None if schema => Ok(Reporting::Buffered),
        None => Ok(Reporting::Streamed),
    }
}

/// The keys of an oneharness config whose value is a **path**, and which
/// oneharness resolves somewhere other than the file the operator wrote: the
/// directory the harnesses run in, or — for `extends`, the parent config — the
/// directory of the file it reads, which for a member is the stamped copy in
/// its scratch.
///
/// `docs/contract.md` names this set, and `tests/contract.rs` checks the two
/// against each other, so a key added here without the document — or the other
/// way round — fails rather than drifts. It is deliberately not "every string that
/// could be a path": `[harness.<id>] bin` is a program looked up on `PATH` and a
/// `[[hooks]] command` is a command line, so anchoring either would turn a name
/// that resolves into a path that does not exist.
pub const ANCHORED_PATHS: [&str; 3] = ["schema_file", "history_dir", "extends"];

/// The same, one level down: `[harness.<id>.variant.<name>] env_file`, the file
/// an identity's environment is read out of.
pub const ANCHORED_VARIANT_PATH: &str = "env_file";

/// Anchor every relative path in one side's config to the directory that config
/// was written in.
///
/// The traversal; [`anchored`] does the splicing, for the reason it gives. The
/// file oneharness actually reads is the stamped copy in the member's scratch,
/// and it resolves a config-declared path against `oneharness run --cwd` — for a
/// member, the directory that member works in — so a path left as written points
/// at neither.
///
/// # Errors
///
/// [`Error::InvalidConfig`] when one of those keys holds something that is not a
/// path at all: a value carried into the scratch unexamined dies two processes
/// down instead.
fn anchor_paths(document: &mut DocumentMut, base_dir: &Path, origin: &str) -> Result<(), Error> {
    for key in ANCHORED_PATHS {
        anchor(document.as_table_mut(), key, base_dir, origin, key)?;
    }
    let Some(harnesses) = document
        .get_mut("harness")
        .and_then(Item::as_table_like_mut)
    else {
        return Ok(());
    };
    for (harness_name, harness) in harnesses.iter_mut() {
        let Some(variants) = harness
            .as_table_like_mut()
            .and_then(|harness| harness.get_mut("variant"))
            .and_then(Item::as_table_like_mut)
        else {
            continue;
        };
        for (variant_name, variant) in variants.iter_mut() {
            if let Some(variant) = variant.as_table_like_mut() {
                anchor(
                    variant,
                    ANCHORED_VARIANT_PATH,
                    base_dir,
                    origin,
                    &format!(
                        "harness.{harness_name}.variant.{variant_name}.{ANCHORED_VARIANT_PATH}"
                    ),
                )?;
            }
        }
    }
    Ok(())
}

/// Anchor one path-valued key of one table, when it holds a relative path.
///
/// An empty value is left alone: oneharness reads `history_dir = ""` as unset,
/// and joining it onto a directory would turn a key that said nothing into one
/// naming the config's own directory.
///
/// `named` is how the key is spelled in a refusal — the whole dotted path for one
/// inside a table, so an operator is told which of several to look at.
///
/// # Errors
///
/// [`Error::InvalidConfig`] when the key holds a value that is not a string.
fn anchor(
    table: &mut dyn toml_edit::TableLike,
    key: &str,
    base_dir: &Path,
    origin: &str,
    named: &str,
) -> Result<(), Error> {
    let Some(item) = table.get_mut(key) else {
        return Ok(());
    };
    let Some(written) = item.as_str() else {
        return Err(Error::InvalidConfig(format!(
            "{origin}: `{named}` must be a path"
        )));
    };
    // [`anchored`] answers `None` for the two values there is nothing to anchor:
    // an empty one, which oneharness reads as unset, and one that already names
    // where it starts from.
    let Some(anchored) = anchored(base_dir, written) else {
        return Ok(());
    };
    *item = toml_edit::value(anchored);
    Ok(())
}

/// Both sides of every two-party member ask for a controllable turn, so
/// `oneagentgraph interrupt` has a lever whenever the agent's harness has one and
/// a note can redirect whichever party's turn is live.
///
/// Unconditional rather than a graph field, because the ask costs nothing where
/// it cannot be honored: onejudge retries the same call once without `--control`
/// and records the refusal as a stated reason, so a harness with no control
/// mechanism runs exactly as it did before and `interrupt` reports the reason
/// instead of a lever that silently did nothing.
///
/// The judge side asks too, because a judge turn is where a ruling that changes
/// the bar has to land: without a lever there, a note to the supervisor waits for
/// the decision it was meant to change and costs a second judge invocation to
/// re-take it. The two sides run on separate session handles (`<base>-skill`,
/// `<base>-user`), so the two sockets never share an address. One `control` on
/// the `kind: oneharness` block is the ask for both parties. A `split` block's
/// judge entries do not ask: a split always seats a panel — one harness judge is
/// the plain block above — and onejudge never redirects a panel's turn, because
/// several judges deciding at once cannot be redirected one at a time. Asking
/// there would open sockets nothing dials, and move a Codex judge onto its
/// app-server to do it.
const ASK_FOR_CONTROL: bool = true;

/// The onejudge `provider` block for a two-party member.
///
/// A list holding exactly one harness-backed judge is one `kind: oneharness`
/// provider carrying both sides — byte for byte the block a member composed
/// before it could carry a list, which is what keeps every single-judge graph
/// and every `judge.oneharness_config=…` override running as it did. Any other
/// list cannot be expressed that way, so the two sides are split — onejudge's
/// `split` provider — with the judges under `judges:` in list order, one entry
/// per side: a harness side with its own resolved config in the member's
/// scratch, an llmlint side with its `config` anchored to the graph's directory
/// and handed over absolute, a command side as written. A label passes through
/// verbatim, and an absent one is left for onejudge to default.
///
/// Last, whichever shape was composed, the member's `judge_settings` are merged
/// into the block and each judge's own `settings` into its entry, every value
/// exactly as the graph wrote it: what a key means, and whether the shape it
/// lands in accepts it, is onejudge's to decide when it reads the plan. The keys
/// composed here are refused by [`crate::config::validate`] before anything is
/// built, so a pass-through key never replaces one this function wrote.
fn provider_block(
    judges: &[JudgeSide],
    settings: &Settings,
    agent: &AgentSide,
    context: &Context<'_>,
    resolver: &mut Resolver,
) -> Result<Value, Error> {
    if let [JudgeSide::Harness(harness)] = judges {
        let (config, _) = judge_config(harness, context, resolver)?;
        let path = context.scratch.join(JUDGE_CONFIG_FILE);
        write(&path, &config)?;
        let mut block = serde_json::json!({
            "kind": "oneharness",
            "bin": context.oneharness_bin,
            "judge_config": path.display().to_string(),
            "worker_config": context.scratch.join(AGENT_CONFIG_FILE),
            "stream": agent.stream,
            "control": ASK_FOR_CONTROL,
        });
        in_process_when_sealed(&mut block, context);
        pass_through(&mut block, settings);
        pass_through(&mut block, &harness.settings);
        return Ok(block);
    }
    if judges.is_empty() {
        return Err(Error::InvalidConfig(
            "`judge` names no side — a two-party member needs at least one judge".to_string(),
        ));
    }
    // Which scratch file each harness judge's config went to, so two judges
    // that would share one — a label another already carries, or one that
    // spells the name onejudge defaults an unlabelled judge to — are refused
    // here, naming both, rather than the second silently overwriting the first.
    let mut written: std::collections::BTreeMap<PathBuf, usize> = std::collections::BTreeMap::new();
    let mut entries = Vec::with_capacity(judges.len());
    for (index, judge) in judges.iter().enumerate() {
        let entry = index + 1;
        let mut block = match judge {
            JudgeSide::Harness(harness) => {
                let (config, _) =
                    judge_config(harness, context, resolver).map_err(|err| match err {
                        Error::InvalidConfig(why) => {
                            Error::InvalidConfig(format!("judge entry {entry}: {why}"))
                        }
                        other => other,
                    })?;
                let name = judge_file_label(judges, index);
                let path = context.scratch.join(format!("judge-{name}.toml"));
                if let Some(earlier) = written.insert(path.clone(), entry) {
                    return Err(Error::InvalidConfig(format!(
                        "judge entry {entry}: its config would be written to {}, which judge \
                         entry {earlier} already claims — give one of them a different `label`",
                        path.display()
                    )));
                }
                write(&path, &config)?;
                let mut block = serde_json::json!({
                    "kind": "oneharness",
                    "bin": context.oneharness_bin,
                    "judge_config": path.display().to_string(),
                });
                in_process_when_sealed(&mut block, context);
                block
            }
            JudgeSide::Llmlint(llmlint) => {
                let mut block = serde_json::json!({"kind": "llmlint"});
                if let Some(config) = &llmlint.config {
                    block["config"] = Value::String(
                        llmlint_config(config, entry, context)?
                            .display()
                            .to_string(),
                    );
                }
                if let Some(bin) = &llmlint.bin {
                    block["bin"] = Value::String(bin.clone());
                }
                if let Some(base) = &llmlint.diff_base {
                    block["diff_base"] = Value::String(base.clone());
                }
                if !llmlint.args.is_empty() {
                    block["args"] = serde_json::json!(llmlint.args);
                }
                block
            }
            JudgeSide::Command(command) => {
                if let Some(why) = crate::config::command_judge_refusal(&command.command) {
                    return Err(Error::InvalidConfig(format!("judge entry {entry}: {why}")));
                }
                serde_json::json!({
                    "kind": "command",
                    "command": command_argv(&command.command, context),
                })
            }
        };
        if let Some(label) = judge.label() {
            block["label"] = Value::String(label.to_string());
        }
        pass_through(&mut block, judge.settings());
        entries.push(block);
    }
    let mut skill = serde_json::json!({
        "kind": "oneharness",
        "worker_config": context.scratch.join(AGENT_CONFIG_FILE),
        "bin": context.oneharness_bin,
        "stream": agent.stream,
        "control": ASK_FOR_CONTROL,
    });
    in_process_when_sealed(&mut skill, context);
    let mut block = serde_json::json!({
        "kind": "split",
        "skill": skill,
        "judges": entries,
    });
    pass_through(&mut block, settings);
    Ok(block)
}

/// Drop the `oneharness` binary a harness side names when its member is sealed.
///
/// A `bin` runs the turn in a *spawned* `oneharness`, which prints its outward
/// shape alone; onejudge runs a sealed turn through the linked engine, in
/// process — the only seam on which oneharness hands a caller inside the domain
/// the turn's content — and refuses a sealed side that names one.
fn in_process_when_sealed(block: &mut Value, context: &Context<'_>) {
    if context.domain.is_some() {
        if let Some(map) = block.as_object_mut() {
            map.remove("bin");
        }
    }
}

/// A command judge's argv as onejudge is handed it.
///
/// As written for an unsealed member, which is what every graph already
/// composes. A sealed member's judge runs inside its conversation's live area
/// rather than wherever this process happens to be, so a program the graph
/// spelled as a **relative path** — one with a directory in it, `./checks/scan`
/// — is anchored to the graph document's directory, the way every other path a
/// graph names is. A bare name is left for `PATH`, and an absolute path is used
/// as written.
fn command_argv(command: &[String], context: &Context<'_>) -> Vec<String> {
    let mut argv = command.to_vec();
    if context.domain.is_none() {
        return argv;
    }
    if let Some(program) = argv.first_mut() {
        let written = Path::new(program.as_str());
        let names_a_directory = written.components().count() > 1;
        if names_a_directory && !crate::anchor::names_its_own_root(written) {
            let anchored = anchored_path(context.graph_dir, written);
            *program = std::path::absolute(&anchored)
                .unwrap_or(anchored)
                .display()
                .to_string();
        }
    }
    argv
}

/// Refuse a composed `provider` block a sealed conversation cannot hold: a
/// `kind: command` **worker**, which hands the whole conversation to a
/// subprocess that chooses its own harness and model, and a `kind: llmlint`
/// judge, which selects its own harness. Neither can be held to a domain.
///
/// onejudge's own rule, read off the block this module composed — the worker is
/// the block itself, or a split's `skill` — so a side that cannot be sealed is
/// refused here, before anything is launched, whichever way composition came to
/// hold one. The graph schema spells no command worker today: this is what
/// keeps that true of a sealed member if it ever does.
///
/// # Errors
///
/// [`Error::InvalidConfig`] naming the kind and the side.
pub(crate) fn refuse_unsealable(
    provider: &Value,
    domain: &crate::config::DomainName,
) -> Result<(), Error> {
    let domain = &**domain;
    fn kind(block: &Value) -> &str {
        block.get("kind").and_then(Value::as_str).unwrap_or("")
    }
    let worker = if kind(provider) == "split" {
        provider.get("skill").unwrap_or(&Value::Null)
    } else {
        provider
    };
    if kind(worker) == "command" {
        return Err(Error::InvalidConfig(format!(
            "a member sealed in domain {domain:?} refuses command side worker: it chooses its \
             own harness and model, so it cannot be sealed"
        )));
    }
    let judges = provider
        .get("judges")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    for (index, judge) in judges.iter().enumerate() {
        if kind(judge) == "llmlint" {
            let label = judge
                .get("label")
                .and_then(Value::as_str)
                .map_or_else(|| format!("entry {}", index + 1), str::to_string);
            return Err(Error::InvalidConfig(format!(
                "a member sealed in domain {domain:?} refuses llmlint side {label}: it selects \
                 its own harness, so it cannot be sealed"
            )));
        }
    }
    Ok(())
}

/// Merge `settings` into `block` key by key, each value as written.
fn pass_through(block: &mut Value, settings: &Settings) {
    let map = block
        .as_object_mut()
        .expect("every block composed here is a mapping");
    for (key, value) in settings {
        map.insert(key.clone(), value.clone());
    }
}

/// Resolve one harness judge's oneharness config, stamped with this member's
/// own ownership evidence and its judge's `model` exactly as the agent side's
/// is — and **not** with the member's `mode`.
///
/// A member's `mode` is the posture its *agent* works under. onejudge runs every
/// judge-side call over its own read-only default, layered beneath the judge's
/// config, so the judge's posture is the operator's judge config's to choose
/// and onejudge's to default. Stamping the member's `mode` here would grant every
/// judge the agent's write access by accident — and a panel of more than one
/// writable judge is refused outright, because they race on one worktree.
fn judge_config(
    harness: &crate::config::JudgeHarness,
    context: &Context<'_>,
    resolver: &mut Resolver,
) -> Result<(String, Option<String>), Error> {
    harness_side(
        &harness.oneharness_config,
        None,
        Side {
            model: harness.model.as_deref(),
            mode: None,
            scratch: Some(context.scratch),
            domain: context.domain,
        },
        context,
        resolver,
    )
}

/// The name the harness judge at `index` is known by, for the scratch file its
/// config is written to: its own label, or — so the file carries the name the
/// judge is reported under on every other surface — the label onejudge defaults
/// an unlabelled judge to, `<kind>` for the first judge of that kind and
/// `<kind>-<n>` for repeats, counting judges of that kind in list order.
pub(crate) fn judge_file_label(judges: &[JudgeSide], index: usize) -> String {
    let judge = &judges[index];
    if let Some(label) = judge.label() {
        return label.to_string();
    }
    let kind = judge.kind();
    let nth = judges[..=index]
        .iter()
        .filter(|earlier| earlier.kind() == kind)
        .count();
    if nth == 1 {
        kind.to_string()
    } else {
        format!("{kind}-{nth}")
    }
}

/// Where an llmlint judge's `config` points, absolute, once anchored to the
/// graph document's directory the way every other path in a graph is.
///
/// Anchored and checked here, never copied: an llmlint config resolves its own
/// plugins relative to itself, so the file onejudge is handed has to be the one
/// the operator wrote, where they wrote it. A graph read from a URL has no
/// directory, so a relative path there means what it means for every other ref
/// of that graph — the directory this process runs in — and is made absolute
/// against it, because "absolute" is the whole of what the llmlint side of the
/// provider block promises. Opened for the reason a harness side's config is
/// read before launch: a file that is not there, or that this process may not
/// read, is the operator's mistake, and finding it after the agent's first turn
/// is finding it a paid turn too late. Asked what it is before it is opened,
/// and then opened: a stat says nothing about permission, so the open is what
/// proves this process may read it; but a directory opens on Linux and is
/// refused by the open on Windows, so asking after opening would name a
/// different reason on each host for the one mistake. The stat first gives the
/// directory one reason everywhere, and leaves the open to say only what the
/// stat cannot.
fn llmlint_config(written: &Path, entry: usize, context: &Context<'_>) -> Result<PathBuf, Error> {
    let anchored = anchored_path(context.graph_dir, written);
    let absolute = if crate::anchor::names_its_own_root(&anchored) {
        anchored
    } else {
        std::path::absolute(&anchored).map_err(|err| {
            Error::InvalidConfig(format!(
                "judge entry {entry}: cannot resolve llmlint config {}: {err}",
                anchored.display()
            ))
        })?
    };
    let cannot_read = |why: &dyn std::fmt::Display| {
        Error::InvalidConfig(format!(
            "judge entry {entry}: llmlint config {} ({}) cannot be read: {why}",
            absolute.display(),
            written.display()
        ))
    };
    let meta = std::fs::metadata(&absolute).map_err(|err| cannot_read(&err))?;
    if !meta.is_file() {
        return Err(cannot_read(&"not a file"));
    }
    std::fs::File::open(&absolute).map_err(|err| cannot_read(&err))?;
    Ok(absolute)
}

/// What one conversation side's resolved config carries beyond what its author
/// wrote.
///
/// Every field is a value that is *this member's*, not the config file's, and
/// that therefore cannot be exported: the process this crate now drives onejudge
/// in is shared with every other member of the graph.
#[derive(Debug, Clone, Copy, Default)]
struct Side<'a> {
    /// A `model` override to pair with the config's chain.
    model: Option<&'a str>,
    /// The member's approval mode.
    mode: Option<&'a str>,
    /// The member's scratch directory, stamped as the ownership evidence every
    /// harness process this side starts carries.
    scratch: Option<&'a Path>,
    /// The confidentiality domain the member is sealed in, written as the
    /// config's top-level `domain` so oneharness swaps this side's chain for
    /// its cleared twins.
    domain: Option<&'a crate::config::DomainName>,
}

/// Resolve one side's oneharness config, stamping this member's own values into
/// it.
///
/// Returns the config text and, when a persona was named, its label.
fn harness_side(
    config: &ConfigRef,
    persona_ref: Option<&ConfigRef>,
    side: Side<'_>,
    context: &Context<'_>,
    resolver: &mut Resolver,
) -> Result<(String, Option<String>), Error> {
    let resolved = resolver.resolve(config, context.graph_dir)?;
    let text = resolved.content.clone();
    // The directory the operator wrote this file in, which is what a relative
    // path inside it means — `None` for one fetched over https, which has none.
    let base_dir = resolved.base_dir.clone();
    let label = match persona_ref {
        Some(_) => load_persona(persona_ref, context, resolver)?.1,
        None => None,
    };
    Ok((
        stamp_side(&text, &config.0, base_dir.as_deref(), side)?,
        label,
    ))
}

/// Stamp one side's own values into its resolved config, and anchor the paths
/// its author wrote relative to it.
///
/// The rest of the operator's file — comments included — stays byte-identical,
/// and a side with nothing to stamp and no directory to anchor against is
/// returned untouched.
///
/// # Errors
///
/// [`Error::InvalidConfig`] when the config is not TOML, or when a `model` breaks
/// the pairing rule — see [`stamp_model`].
fn stamp_side(
    config: &str,
    origin: &str,
    base_dir: Option<&Path>,
    side: Side<'_>,
) -> Result<String, Error> {
    let stamped = match side.model {
        Some(model) => stamp_model(config, origin, model)?,
        None => config.to_string(),
    };
    if side.mode.is_none() && side.scratch.is_none() && side.domain.is_none() && base_dir.is_none()
    {
        return Ok(stamped);
    }
    let mut document: DocumentMut = stamped
        .parse()
        .map_err(|err| Error::InvalidConfig(format!("{origin} is not valid TOML: {err}")))?;
    if let Some(base_dir) = base_dir {
        anchor_paths(&mut document, base_dir, origin)?;
    }
    if let Some(mode) = side.mode {
        document["mode"] = toml_edit::value(mode);
    }
    if let Some(domain) = side.domain {
        document["domain"] = toml_edit::value(&**domain);
    }
    if let Some(scratch) = side.scratch {
        // oneharness's `[env]` is the environment it gives every harness process
        // it starts, which is where this stamp has to land: the kernel fixes an
        // environment at `exec`, so it is evidence a descendant cannot shed and
        // one that still answers for its member after its parent is gone.
        let env = document
            .entry("env")
            .or_insert(Item::Table(toml_edit::Table::new()));
        let table = env.as_table_mut().ok_or_else(|| {
            Error::InvalidConfig(format!(
                "{origin}: `env` must be a table of environment values"
            ))
        })?;
        table[crate::scratch::SCRATCH_ENV] = toml_edit::value(scratch.display().to_string());
    }
    Ok(document.to_string())
}

/// Load a member's persona, from the shipped catalog or a ref.
fn load_persona(
    reference: Option<&ConfigRef>,
    context: &Context<'_>,
    resolver: &mut Resolver,
) -> Result<(Persona, Option<String>), Error> {
    let Some(reference) = reference else {
        return Ok((Persona::default(), None));
    };
    let (document, origin) = persona_document(reference, context, resolver)?;
    let persona = Persona::parse(&document, &origin)?;
    let label = persona.label().map(str::to_string).or_else(|| {
        Path::new(&reference.0)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(str::to_string)
    });
    Ok((persona, label))
}

/// The document one `persona:` ref names, and the origin to report it under.
///
/// A ref that parses as a persona *name* — `engineer`, or the slash-qualified
/// `crozier/crozier-corpus` — is a catalog lookup; anything else is the path or
/// URL it has always been, and `./roles/lead.yaml` is not a name. That split is
/// what makes an operator's own catalog dispatchable without taking a path ref
/// away from anyone.
///
/// A name in the graph's catalog **and** in the shipped set is refused rather
/// than resolved. Either answer would be silent: a graph would depend on which
/// catalog this build happens to prefer, and today's preference for the shipped
/// one shadows an operator's file of the same name without a word. The explicit
/// selection is a path ref, which reaches a file whatever it is called.
fn persona_document(
    reference: &ConfigRef,
    context: &Context<'_>,
    resolver: &mut Resolver,
) -> Result<(String, String), Error> {
    let name = &reference.0;
    if persona::is_persona_name(name) {
        match (catalog_file(name, context)?, persona::shipped(name)) {
            (Some(path), Some(_)) => {
                return Err(Error::InvalidConfig(format!(
                    "persona {name:?} names both {} in this graph's catalog and one this crate \
                     ships, and which of them a member runs under must not be this build's to \
                     decide: rename yours, or name it by path (`persona: {}`)",
                    path.display(),
                    path.display()
                )))
            }
            (Some(path), None) => {
                let reference = ConfigRef(path.display().to_string());
                let resolved = resolver.resolve(&reference, None)?;
                return Ok((resolved.content.clone(), reference.0));
            }
            (None, Some(document)) => return Ok((document.to_string(), name.clone())),
            // A graph that named a catalog meant a name to be looked up in it,
            // so a miss is refused with both catalogs named rather than falling
            // through to read a file called `crozier/crozier-corpus`.
            (None, None) => {
                if let Some(root) = catalog_root(context)? {
                    return Err(Error::InvalidConfig(format!(
                        "persona {name:?}: this graph's catalog ({}) holds no {name}.yaml, and it \
                         is not one this crate ships ({}). Name a file by path to use one from \
                         anywhere else.",
                        root.display(),
                        persona::shipped_names()
                            .into_iter()
                            .collect::<Vec<_>>()
                            .join(", ")
                    )));
                }
            }
        }
    }
    let resolved = resolver.resolve(reference, context.graph_dir)?;
    Ok((resolved.content.clone(), reference.0.clone()))
}

/// This graph's persona catalog, resolved against the graph document the way
/// every other relative ref in it is.
///
/// # Errors
///
/// [`Error::InvalidConfig`] when the graph named a catalog that is not a
/// directory this run can read. Refused rather than treated as an empty catalog,
/// because an empty one is indistinguishable from a correct lookup that missed:
/// a typo in the path, or a directory this process cannot search, would send
/// every name a member gives straight back to the shipped personas, which is the
/// silent shadowing this catalog exists to end.
///
/// Opened rather than asked about: a metadata check answers what a path *is*,
/// and what this needs to know is whether the catalog can be read at all.
fn catalog_root(context: &Context<'_>) -> Result<Option<PathBuf>, Error> {
    let Some(root) = context.personas else {
        return Ok(None);
    };
    let root = anchored_path(context.graph_dir, root);
    if let Err(err) = std::fs::read_dir(&root) {
        return Err(Error::InvalidConfig(format!(
            "this graph's persona catalog ({}) is not a directory this run can read ({err}), so \
             every name a member gives would resolve to a shipped persona or to nothing",
            root.display()
        )));
    }
    Ok(Some(root))
}

/// The catalog file a persona name points at, when this graph named a catalog
/// and the file is there.
///
/// The name has already been through [`persona::is_persona_name`], which is what
/// keeps a slash-qualified one inside the catalog it is joined onto.
///
/// # Errors
///
/// [`Error::InvalidConfig`] for a catalog root that is not readable — see
/// [`catalog_root`] — and for an entry the filesystem refused to describe. Only
/// *absence* is a miss: an entry this process may not stat is a persona that may
/// well be there, and reading it as absent would resolve the member to a shipped
/// role instead of saying what went wrong.
fn catalog_file(name: &str, context: &Context<'_>) -> Result<Option<PathBuf>, Error> {
    let Some(root) = catalog_root(context)? else {
        return Ok(None);
    };
    let file = root.join(format!("{name}.yaml"));
    match std::fs::metadata(&file) {
        Ok(found) if found.is_file() => Ok(Some(file)),
        // A directory by that name is not a persona, and neither is a device.
        Ok(_) => Ok(None),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(Error::InvalidConfig(format!(
            "persona {name:?}: cannot read {} from this graph's catalog: {err}",
            file.display()
        ))),
    }
}

/// Stamp `model` into every per-harness section of one side's config.
///
/// # Errors
///
/// [`Error::InvalidConfig`] when the config is not TOML, declares no chain, or
/// declares one spanning more than one harness family — the pairing rule
/// `docs/contract.md` states, checked here, before anything is launched. One
/// model applies to whichever candidate the chain settles on, and a fallback
/// chain falls through only a candidate that could not run at all — never a task
/// failure — so an unpaired model would reach a candidate of another provider
/// and kill the member on a rejection instead of degrading.
pub fn stamp_model(config: &str, origin: &str, model: &str) -> Result<String, Error> {
    let mut document: DocumentMut = config
        .parse()
        .map_err(|err| Error::InvalidConfig(format!("{origin} is not valid TOML: {err}")))?;
    let families = harness_families(&document, origin)?;
    if families.len() > 1 {
        let named: Vec<&str> = families.iter().copied().collect();
        return Err(Error::InvalidConfig(format!(
            "model {model:?}: {origin} declares a chain spanning {}, and one model cannot name \
             a model of each. A model override must be paired with a config whose chain is one \
             harness family.",
            named.join(", ")
        )));
    }
    let family = families
        .iter()
        .next()
        .copied()
        .unwrap_or_default()
        .to_string();
    let harness = document
        .entry("harness")
        .or_insert(Item::Table(toml_edit::Table::new()));
    let table = harness.as_table_mut().ok_or_else(|| {
        Error::InvalidConfig(format!(
            "{origin}: `harness` must be a table of per-harness settings"
        ))
    })?;
    table.set_implicit(true);
    let section = table
        .entry(&family)
        .or_insert(Item::Table(toml_edit::Table::new()));
    let section = section.as_table_mut().ok_or_else(|| {
        Error::InvalidConfig(format!("{origin}: `harness.{family}` must be a table"))
    })?;
    section["model"] = toml_edit::value(model);
    Ok(document.to_string())
}

/// The harness families one config's chain names — `claude-code:alternate2` is
/// the `claude-code` family.
fn harness_families<'a>(
    document: &'a DocumentMut,
    origin: &str,
) -> Result<BTreeSet<&'a str>, Error> {
    let chain = document
        .get("harnesses")
        .and_then(Item::as_array)
        .ok_or_else(|| {
            Error::InvalidConfig(format!(
                "{origin} declares no `harnesses` chain, so there is nothing a model could be \
                 paired with"
            ))
        })?;
    let mut families = BTreeSet::new();
    for value in chain {
        let identity = value.as_str().ok_or_else(|| {
            Error::InvalidConfig(format!(
                "{origin}: every entry in `harnesses` must be a string"
            ))
        })?;
        families.insert(identity.split(':').next().unwrap_or(identity));
    }
    if families.is_empty() {
        return Err(Error::InvalidConfig(format!(
            "{origin} declares an empty `harnesses` chain, so there is nothing a model could be \
             paired with"
        )));
    }
    Ok(families)
}

const TASK_TOKEN: &str = "{task}";

/// The whole escape mechanism, and this exact spelling on purpose.
///
/// A general `{{`-doubling rule would change what documents already written say;
/// this one cannot, because a document carrying `{{task}}` carries `{task}` too
/// and so is already in the set expansion touches.
const ESCAPED_TASK_TOKEN: &str = "{{task}}";

/// One member's own task prose, with the run's `--task` interpolated into it.
///
/// A run that supplied none expands the token to nothing rather than refusing: a
/// member carrying its own task is the one shape that never needed a `--task`,
/// and a token demanding one would take that away.
fn expand_task(template: &str, given: Option<&str>) -> String {
    let mut expanded = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(brace) = rest.find('{') {
        expanded.push_str(&rest[..brace]);
        rest = &rest[brace..];
        if let Some(tail) = rest.strip_prefix(ESCAPED_TASK_TOKEN) {
            expanded.push_str(TASK_TOKEN);
            rest = tail;
        } else if let Some(tail) = rest.strip_prefix(TASK_TOKEN) {
            expanded.push_str(given.unwrap_or_default());
            rest = tail;
        } else {
            // Any other brace is a brace. `{` is one ASCII byte, so this index is
            // a character boundary.
            expanded.push('{');
            rest = &rest[1..];
        }
    }
    expanded.push_str(rest);
    expanded
}

fn member_task(own: Option<&str>, context: &Context<'_>) -> Result<String, Error> {
    match own {
        // Prose is prose: under the schema that predates the token, the six
        // characters `{task}` said themselves, and a document is entitled to keep
        // meaning what it meant.
        Some(own) if context.task_text == TaskText::Literal => Ok(own.to_string()),
        Some(own) => Ok(expand_task(own, context.task)),
        None => task(context),
    }
}

/// The task prose the run supplied, or the refusal for a member that needs one.
fn task(context: &Context<'_>) -> Result<String, Error> {
    context.task.map(str::to_string).ok_or_else(|| {
        Error::InvalidConfig(
            "no task: supply one with --task/--task-file, or give the member its own `task`"
                .to_string(),
        )
    })
}

/// The directory one member is told to work in: its own when it named one, and
/// the graph's when it did not.
///
/// **Both member kinds**, and by the same call. A single-sided member carries it
/// on [`HarnessLaunch::worktree`], which reaches oneharness's own `cwd`; a
/// two-party one
/// carries it on [`JudgeLaunch::worktree`], which onejudge puts on the same flag.
/// Either kind may name a `dir` of its own — the two-party one from graph schema
/// version [`crate::config::FIRST_TWO_PARTY_JOB_VERSION`] — and both resolve it
/// here, so a relative `dir` means one thing whichever kind wrote it.
///
/// A member that named none gets `context.dir` **exactly as the run was given
/// it**, relative or not, because that is what this crate has always passed to
/// `oneharness run --cwd` and a member with no `dir` behaves as it did before.
/// A single-sided member anchors that value before it reaches oneharness — see
/// [`scratch_anchored`], which is what keeps "as the run was given it" meaning the same
/// directory now that no child resolves it.
///
/// A member's own `dir` is resolved rather than passed through, and the
/// difference is not tidiness. The value goes to `--cwd` on a child spawned with
/// its working directory set to the *member's scratch*, so a relative path left
/// as written would resolve against a generated directory the graph's author has
/// never seen — the graph-wide `--dir`'s own sharp edge, which a new field has no
/// reason to inherit. So a relative `dir` is joined onto the graph's directory —
/// `dir: ./api` is the member working one level inside the graph's own — and the
/// result is made absolute against this process's working directory. Absolute
/// rather than canonical: the directory need not exist yet, and no symlink an
/// operator wrote is rewritten under them.
fn member_dir(named: Option<&Path>, context: &Context<'_>) -> PathBuf {
    let Some(named) = named else {
        return context.dir.to_path_buf();
    };
    let joined = context.dir.join(named);
    std::path::absolute(&joined).unwrap_or(joined)
}

/// Resolve a single-sided member's directory in its **scratch**, which is where
/// the child that used to run its turn resolved a relative `--cwd`.
///
/// Absolute values — an absolute `--dir`, or a member's own `dir`, which
/// [`member_dir`] has already made absolute — are returned unchanged, and a
/// leading `.` is dropped rather than joined. Not applied to a two-party member:
/// onejudge starts that member's harness from this process, so a relative
/// worktree has always resolved against the host there.
fn scratch_anchored(dir: PathBuf, scratch: &Path) -> PathBuf {
    if dir.is_absolute() {
        return dir;
    }
    let mut anchored = scratch.to_path_buf();
    anchored.extend(
        dir.components()
            .filter(|part| !matches!(part, std::path::Component::CurDir)),
    );
    anchored
}

/// Write one generated file, creating the directory that holds it.
fn write(path: &Path, content: &str) -> Result<(), Error> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| {
            Error::InvalidConfig(format!("cannot create {}: {err}", parent.display()))
        })?;
    }
    std::fs::write(path, content)
        .map_err(|err| Error::InvalidConfig(format!("cannot write {}: {err}", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE_FAMILY: &str = concat!(
        "# an operator's own comment\n",
        "run_mode = \"fallback\"\n",
        "harnesses = [\"claude-code:alternate\", \"claude-code:primary\"]\n",
        "\n[harness.claude-code]\nmodel = \"claude-opus-5\"\n",
    );

    /// The stamp lands on the family's own section, and the rest of the
    /// operator's file — comments included — is byte-identical.
    #[test]
    fn a_model_is_stamped_into_the_family_it_was_paired_with() {
        let stamped = stamp_model(ONE_FAMILY, "oneharness.toml", "claude-sonnet-5").unwrap();
        assert!(stamped.contains("model = \"claude-sonnet-5\""));
        assert!(!stamped.contains("claude-opus-5"));
        assert!(stamped.starts_with("# an operator's own comment\n"));
        assert!(stamped.contains("run_mode = \"fallback\""));
    }

    /// A config with no per-harness section yet gains one, so a chain that never
    /// pinned a model still takes the override.
    #[test]
    fn a_config_with_no_per_harness_section_gains_one() {
        let stamped = stamp_model("harnesses = [\"codex\"]\n", "c.toml", "gpt-5.5").unwrap();
        assert!(stamped.contains("[harness.codex]"), "{stamped}");
        assert!(stamped.contains("model = \"gpt-5.5\""), "{stamped}");
    }

    /// The pairing rule: a chain spanning two families refuses before launch,
    /// naming both.
    #[test]
    fn a_chain_spanning_two_families_refuses_the_model() {
        let err = stamp_model(
            "harnesses = [\"claude-code:alternate\", \"codex\"]\n",
            "oneharness.toml",
            "claude-opus-5",
        )
        .unwrap_err();
        let message = err.to_string();
        assert!(message.contains("claude-code, codex"), "{message}");
        assert!(message.contains("one harness family"), "{message}");
    }

    /// A config that declares no chain, an empty one, or a non-string entry has
    /// nothing to pair a model with, and says so.
    #[test]
    fn a_config_with_no_usable_chain_refuses_the_model() {
        for (config, expected) in [
            ("run_mode = \"fallback\"\n", "declares no `harnesses` chain"),
            ("harnesses = []\n", "declares an empty `harnesses` chain"),
            ("harnesses = [1]\n", "must be a string"),
            ("harnesses = [\"codex\"]\nharness = 3\n", "must be a table"),
            ("not = toml = here\n", "not valid TOML"),
        ] {
            let err = stamp_model(config, "c.toml", "m").unwrap_err();
            assert!(err.to_string().contains(expected), "{config:?}: {err}");
        }
    }

    /// A model value is forwarded unchecked — the contract's deliberate asymmetry
    /// with the identity, which the config alone selects.
    #[test]
    fn the_model_value_itself_is_never_checked() {
        let stamped = stamp_model(ONE_FAMILY, "c.toml", "no-such-model-anywhere").unwrap();
        assert!(stamped.contains("no-such-model-anywhere"));
    }

    /// One workspace with a graph's refs on disk, for the builders below.
    fn workspace() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("oneharness.toml"), ONE_FAMILY).expect("chain");
        std::fs::write(
            dir.path().join("base.yaml"),
            concat!(
                "provider:\n  kind: oneharness\n",
                "system_prompt: preamble\n",
                "user:\n  persona: lead\n  done_when: done\n  max_turns: 4\n",
            ),
        )
        .expect("base");
        dir
    }

    /// A member's `idle_compact` reaches the effective onejudge config key by
    /// key over the base's, and is the whole block where the base wrote an
    /// empty one; onejudge reads the result back as the thresholds meant.
    #[test]
    fn a_members_idle_compact_is_merged_over_the_bases_side_by_side() {
        for (base_block, merged) in [
            (
                "idle_compact:\n  agent_above_tokens: 9000\n  supervisor_above_tokens: 4000\n",
                (4000, Some(4000)),
            ),
            ("idle_compact:\n", (4000, None)),
            ("", (4000, None)),
        ] {
            let dir = workspace();
            let base = std::fs::read_to_string(dir.path().join("base.yaml")).expect("base");
            std::fs::write(dir.path().join("base.yaml"), format!("{base}{base_block}"))
                .expect("base");
            let scratch = dir.path().join("scratch");
            let member: Member = crate::yaml::from_str(concat!(
                "kind: onejudge\nbase_config: ./base.yaml\nmode: bypass\n",
                "agent: {oneharness_config: ./oneharness.toml}\n",
                "judge: {oneharness_config: ./oneharness.toml}\n",
                "schedule: {every: 60}\n",
                "idle_compact: {agent_above_tokens: 4000}\n",
            ))
            .expect("a member");
            build(
                &member,
                &context(dir.path(), &scratch),
                &mut Resolver::new(),
            )
            .expect("built");
            let effective: Value = crate::yaml::from_str(
                &std::fs::read_to_string(scratch.join(ONEJUDGE_CONFIG_FILE)).expect("config"),
            )
            .expect("the effective config is YAML");
            let read: onejudge::IdleCompact =
                serde_json::from_value(effective["idle_compact"].clone())
                    .unwrap_or_else(|err| panic!("{base_block:?}: onejudge refused it: {err}"));
            assert_eq!(
                (
                    read.agent_above_tokens.map(u64::from),
                    read.supervisor_above_tokens.map(u64::from)
                ),
                (Some(merged.0), merged.1),
                "{base_block:?}"
            );
        }
    }

    /// A [`Context`] over `dir`, under the schema this build writes.
    fn context<'a>(dir: &'a Path, scratch: &'a Path) -> Context<'a> {
        Context {
            domain: None,
            dir,
            scratch,
            graph_dir: Some(dir),
            personas: None,
            task: Some("do the thing"),
            task_text: TaskText::Template,
            session: "s",
            oneharness_bin: "oneharness",
            background: false,
        }
    }

    /// A member's own `max_turns` beats the merged config's, and the effective
    /// config is written where onejudge is told to read it.
    #[test]
    fn a_members_own_turn_cap_reaches_the_effective_config() {
        let dir = workspace();
        let scratch = dir.path().join("scratch");
        let member: Member = crate::yaml::from_str(concat!(
            "kind: onejudge\nbase_config: ./base.yaml\nmode: bypass\nmax_turns: 9\n",
            "agent: {oneharness_config: ./oneharness.toml}\n",
            "judge: {oneharness_config: ./oneharness.toml}\n",
        ))
        .expect("a member");
        let invocation = build(
            &member,
            &context(dir.path(), &scratch),
            &mut Resolver::new(),
        )
        .expect("built");
        assert_eq!(invocation.kind, crate::member::Kind::Onejudge);
        // Nothing exported: this member is driven in a process it shares with
        // every other one, so its own values are in its own files.
        assert!(invocation.env.is_empty(), "{:?}", invocation.env);
        let effective =
            std::fs::read_to_string(scratch.join(ONEJUDGE_CONFIG_FILE)).expect("config");
        assert!(effective.contains("max_turns: 9"), "{effective}");
        assert!(effective.contains("system_prompt"), "{effective}");
        // Both sides carry the member's ownership stamp, which is what replaces
        // exporting it; only the agent side carries the member's mode, because a
        // judge's posture is its own config's over onejudge's read-only default.
        //
        // Read back as TOML, not searched for as text: oneharness *parses* this
        // file, and a path decides how it is spelled. A Windows scratch carries
        // backslashes, which `toml_edit` correctly renders as a literal string
        // (`'C:\…'`) rather than escaping every one of them into a basic string —
        // so a text search for `KEY = "value"` asserted this platform's rendering
        // rather than the value oneharness would read on either.
        for side in [AGENT_CONFIG_FILE, JUDGE_CONFIG_FILE] {
            let config = std::fs::read_to_string(scratch.join(side)).expect(side);
            let document: DocumentMut = config.parse().expect(side);
            let mode = (side == AGENT_CONFIG_FILE).then_some("bypass");
            assert_eq!(
                document.get("mode").and_then(Item::as_str),
                mode,
                "{side}: {config}"
            );
            assert_eq!(
                document["env"][crate::scratch::SCRATCH_ENV].as_str(),
                Some(scratch.display().to_string().as_str()),
                "{side}: {config}"
            );
            // And the operator's own file is otherwise untouched — comments
            // included, which is why this half stays a check on the raw text.
            assert!(
                config.starts_with("# an operator's own comment\n"),
                "{config}"
            );
        }
        // The member's own task beats the run's, because a member that carries
        // one is asking for that task rather than the graph's.
        assert_eq!(judge_launch(&invocation).task, "do the thing");
        // The member works in the directory the graph was given, and is pinned by
        // the stamped config in its scratch — two values now, because one field
        // doing both is what kept `--dir` from reaching this member's harness.
        assert_eq!(judge_launch(&invocation).worktree, dir.path());
        assert_eq!(
            judge_launch(&invocation).agent_config,
            scratch.join(AGENT_CONFIG_FILE)
        );
    }

    /// The two-party launch of `invocation`, or a panic naming what it was.
    fn judge_launch(invocation: &Invocation) -> &JudgeLaunch {
        match &invocation.launch {
            Launch::Judge(launch) => launch,
            other => panic!("expected a library launch, got {other:?}"),
        }
    }

    /// A member with its own `task` uses it, and one with a persona file takes
    /// its label from the file when the persona names none.
    #[test]
    fn a_member_takes_its_own_task_and_its_files_name() {
        let dir = workspace();
        std::fs::write(
            dir.path().join("lead.yaml"),
            "system_prompt: role\nuser:\n  persona: supervisor\n",
        )
        .expect("persona");
        let scratch = dir.path().join("scratch");
        let member: Member = crate::yaml::from_str(concat!(
            "kind: onejudge\nbase_config: ./base.yaml\nmode: bypass\n",
            "task: its own task\npersona: ./lead.yaml\n",
            "agent: {oneharness_config: ./oneharness.toml}\n",
            "judge: {oneharness_config: ./oneharness.toml}\n",
        ))
        .expect("a member");
        let invocation = build(
            &member,
            &context(dir.path(), &scratch),
            &mut Resolver::new(),
        )
        .expect("built");
        assert_eq!(judge_launch(&invocation).task, "its own task");
        assert_eq!(invocation.persona.as_deref(), Some("lead"));
    }

    /// A single-sided member resolves its own persona, and a run with no task at
    /// all is refused rather than launched with nothing to do.
    #[test]
    fn a_single_sided_member_carries_its_persona_and_needs_a_task() {
        let dir = workspace();
        let scratch = dir.path().join("scratch");
        let member: Member = crate::yaml::from_str(
            "kind: oneharness\noneharness_config: ./oneharness.toml\npersona: reviewer\n",
        )
        .expect("a member");
        let invocation = build(
            &member,
            &context(dir.path(), &scratch),
            &mut Resolver::new(),
        )
        .expect("built");
        assert_eq!(invocation.kind, crate::member::Kind::Oneharness);
        assert_eq!(invocation.persona.as_deref(), Some("reviewer"));

        let mut taskless = context(dir.path(), &scratch);
        taskless.task = None;
        let err = build(&member, &taskless, &mut Resolver::new()).unwrap_err();
        assert!(err.to_string().contains("no task"), "{err}");
    }

    /// A graph's own catalog is what makes an operator's personas dispatchable
    /// by name — a bare one and a slash-qualified one alike — and a name that is
    /// in that catalog *and* in the shipped set is refused rather than quietly
    /// resolved to either.
    #[test]
    fn a_graph_local_catalog_is_reachable_by_name() {
        let dir = workspace();
        let catalog = dir.path().join("personas");
        std::fs::create_dir_all(catalog.join("crozier")).expect("catalog");
        std::fs::write(
            catalog.join("crozier/crozier-corpus.yaml"),
            "system_prompt: corpus role\nuser:\n  persona: corpus supervisor\n",
        )
        .expect("a catalog persona");
        let scratch = dir.path().join("scratch");
        let member = |named: &str| -> Member {
            crate::yaml::from_str(&format!(
                "kind: oneharness\noneharness_config: ./oneharness.toml\npersona: {named}\n"
            ))
            .expect("a member")
        };
        let mut catalogued = context(dir.path(), &scratch);
        catalogued.personas = Some(Path::new("personas"));

        let invocation = build(
            &member("crozier/crozier-corpus"),
            &catalogued,
            &mut Resolver::new(),
        )
        .expect("the catalog persona resolves");
        assert_eq!(invocation.persona.as_deref(), Some("crozier-corpus"));
        // And it is in the run record as the file it was read from, so an audit
        // says which document the member actually ran under.
        assert!(
            invocation
                .refs
                .iter()
                .any(|resolved| resolved.origin.ends_with("crozier-corpus.yaml")),
            "{:?}",
            invocation.refs
        );

        // A shipped name still resolves through a catalog that does not hold it.
        assert_eq!(
            build(&member("reviewer"), &catalogued, &mut Resolver::new())
                .expect("a shipped persona still resolves")
                .persona
                .as_deref(),
            Some("reviewer")
        );

        // Until the catalog holds one too, and then neither wins silently.
        std::fs::write(
            catalog.join("reviewer.yaml"),
            "system_prompt: our reviewer\nuser:\n  persona: ours\n",
        )
        .expect("a colliding persona");
        let err = build(&member("reviewer"), &catalogued, &mut Resolver::new()).unwrap_err();
        assert!(err.to_string().contains("names both"), "{err}");
        assert!(err.to_string().contains("reviewer.yaml"), "{err}");

        // A name in neither is refused with both catalogs named, rather than
        // read as a file called `nobody`.
        let err = build(&member("nobody"), &catalogued, &mut Resolver::new()).unwrap_err();
        assert!(err.to_string().contains("holds no nobody.yaml"), "{err}");
        assert!(err.to_string().contains("engineer"), "{err}");

        // A path ref is how an operator names their own file whatever it
        // collides with, and it is not a catalog lookup at all.
        assert_eq!(
            build(
                &member("./personas/reviewer.yaml"),
                &catalogued,
                &mut Resolver::new()
            )
            .expect("a path ref reaches the file")
            .persona
            .as_deref(),
            Some("reviewer")
        );
    }

    /// A catalog an operator wrote relative to their graph is resolved against
    /// that graph's directory, and one that names its own root is searched where
    /// they wrote it.
    ///
    /// The graph directory is a real temporary one because only a base carrying a
    /// drive prefix is one a `join` could re-root `/graphs/api` under. The refusal
    /// is what names the resolved path back, since a catalog at the filesystem
    /// root is one no run can read.
    #[test]
    fn a_catalog_that_names_its_own_root_is_not_re_rooted_under_this_run() {
        let dir = workspace();
        std::fs::create_dir_all(dir.path().join("personas")).expect("catalog");
        let scratch = dir.path().join("scratch");

        let mut relative = context(dir.path(), &scratch);
        relative.personas = Some(Path::new("personas"));
        assert_eq!(
            catalog_root(&relative).expect("a readable catalog"),
            Some(dir.path().join("personas"))
        );

        let mut rooted = context(dir.path(), &scratch);
        rooted.personas = Some(Path::new("/graphs/api"));
        let err = catalog_root(&rooted).unwrap_err();
        assert!(
            err.to_string().contains("catalog (/graphs/api) is not"),
            "{err}"
        );
    }

    /// A graph that names no catalog resolves exactly as it did before there
    /// were any: a shipped name, or a ref.
    #[test]
    fn a_graph_with_no_catalog_resolves_the_shipped_personas_and_refs() {
        let dir = workspace();
        std::fs::create_dir_all(dir.path().join("personas")).expect("catalog");
        std::fs::write(
            dir.path().join("personas/reviewer.yaml"),
            "system_prompt: our reviewer\nuser:\n  persona: ours\n",
        )
        .expect("a persona no graph named");
        let scratch = dir.path().join("scratch");
        let member: Member = crate::yaml::from_str(
            "kind: oneharness\noneharness_config: ./oneharness.toml\npersona: reviewer\n",
        )
        .expect("a member");
        // The directory is there, unnamed, and so is not consulted — a graph
        // opts into its own catalog rather than acquiring one by being near it.
        let invocation = build(
            &member,
            &context(dir.path(), &scratch),
            &mut Resolver::new(),
        )
        .expect("the shipped persona resolves");
        assert_eq!(invocation.persona.as_deref(), Some("reviewer"));
    }

    /// A two-party member's own `dir` is the conversation's worktree, resolved
    /// exactly as a single-sided member's is — and whatever it says, the agent
    /// side stays pinned to the stamped config in the member's scratch.
    #[test]
    fn a_two_party_member_is_told_its_own_directory_and_keeps_its_stamped_config() {
        let dir = workspace();
        let scratch = dir.path().join("scratch");
        let two_party = |own: &str| -> Member {
            crate::yaml::from_str(&format!(
                concat!(
                    "kind: onejudge\nbase_config: ./base.yaml\nmode: bypass\n",
                    "agent: {{oneharness_config: ./oneharness.toml}}\n",
                    "judge: {{oneharness_config: ./oneharness.toml}}\n{}",
                ),
                own
            ))
            .expect("a member")
        };
        let mut resolver = Resolver::new();
        let mut launch = |member: &Member, context: &Context<'_>| -> JudgeLaunch {
            let invocation = build(member, context, &mut resolver).expect("builds");
            judge_launch(&invocation).clone()
        };

        let graph_wide = launch(&two_party(""), &context(dir.path(), &scratch));
        assert_eq!(
            graph_wide.worktree,
            dir.path(),
            "a member with no directory of its own must be told the graph's, unchanged"
        );

        // Relative: joined onto the graph's directory and made absolute, exactly
        // as a single-sided member's is.
        let relative = launch(&two_party("dir: ./api\n"), &context(dir.path(), &scratch));
        assert_eq!(relative.worktree, dir.path().join("api"));

        // Absolute: used as written.
        let elsewhere = tempfile::tempdir().expect("tempdir");
        let absolute = launch(
            &two_party(&format!("dir: {}\n", elsewhere.path().display())),
            &context(dir.path(), &scratch),
        );
        assert_eq!(absolute.worktree, elsewhere.path());

        // And whatever `dir` says, the agent side stays pinned to the stamped
        // config in this member's scratch — the same file, byte for byte, as a
        // member with no `dir` is pinned to.
        assert_eq!(relative.agent_config, graph_wide.agent_config);
        assert_eq!(absolute.agent_config, graph_wide.agent_config);
        assert_eq!(
            std::fs::read_to_string(&relative.agent_config).expect("the stamped config"),
            std::fs::read_to_string(&graph_wide.agent_config).expect("the stamped config"),
        );
    }

    /// A single-sided member's own `task` and `dir` are what oneharness is told,
    /// and a member carrying neither is told the graph's — byte for byte what it
    /// was told before either field existed.
    ///
    /// Asserted on the argv because that is the whole of what this crate decides
    /// for a single-sided member: `--prompt` is the job it is given and `--cwd`
    /// is where it does it, and a member whose job differs from its graph's is
    /// one where these two differ from the run's.
    #[test]
    fn a_single_sided_member_is_told_its_own_task_and_directory() {
        let dir = workspace();
        let scratch = dir.path().join("scratch");
        let graph_wide: Member =
            crate::yaml::from_str("kind: oneharness\noneharness_config: ./oneharness.toml\n")
                .expect("a member");
        let own: Member = crate::yaml::from_str(concat!(
            "kind: oneharness\noneharness_config: ./oneharness.toml\n",
            "task: write one status update\ndir: ./api\n",
        ))
        .expect("a member");

        let default = harness_launch(&graph_wide, &context(dir.path(), &scratch));
        assert_eq!(default.prompt, "do the thing");
        assert_eq!(
            default.worktree,
            dir.path(),
            "a member with no directory of its own must be told the graph's, unchanged"
        );

        let job = harness_launch(&own, &context(dir.path(), &scratch));
        assert_eq!(
            job.prompt, "write one status update",
            "a member carrying its own task was handed the graph's"
        );
        // Joined onto the graph's directory and made absolute, so the value
        // reaches oneharness meaning the same thing however the turn is driven —
        // nothing enters it, and this process's own directory never moves.
        assert_eq!(job.worktree, dir.path().join("api"));

        // An absolute `dir` is used exactly as written: a member working
        // somewhere that is not below the graph's directory at all is the case a
        // scratch-dwelling member is.
        let elsewhere = tempfile::tempdir().expect("tempdir");
        let absolute: Member = crate::yaml::from_str(&format!(
            "kind: oneharness\noneharness_config: ./oneharness.toml\ndir: {}\n",
            elsewhere.path().display()
        ))
        .expect("a member");
        assert_eq!(
            harness_launch(&absolute, &context(dir.path(), &scratch)).worktree,
            elsewhere.path(),
        );

        // And a member with its own task needs no `--task` from the run at all,
        // which is the whole point: its job is not the graph's.
        let mut taskless = context(dir.path(), &scratch);
        taskless.task = None;
        assert_eq!(
            harness_launch(&own, &taskless).prompt,
            "write one status update",
        );
        let err = build(&graph_wide, &taskless, &mut Resolver::new()).unwrap_err();
        assert!(err.to_string().contains("no task"), "{err}");
    }

    /// A single-sided member carrying `{task}` is handed the run's task where it
    /// named it, and everything else about the field is exactly as it was.
    ///
    /// Read off the argv, because `--prompt` *is* what this crate decides for a
    /// single-sided member: the two compatibility guarantees below — a member with
    /// no task of its own, and one whose task names no token — are only worth
    /// anything as statements about the value that reaches oneharness.
    #[test]
    fn a_members_own_task_takes_the_runs_where_it_names_it() {
        let dir = workspace();
        let scratch = dir.path().join("scratch");
        let given = context(dir.path(), &scratch);
        let mut taskless = context(dir.path(), &scratch);
        taskless.task = None;

        for (own, expanded, alone) in [
            // The token is the whole task, and the token inside prose of the
            // member's own — the shape a pacemaker's `task:` actually takes.
            ("{task}", "do the thing", ""),
            (
                "{task}\n\nReport it, and nothing else.",
                "do the thing\n\nReport it, and nothing else.",
                "\n\nReport it, and nothing else.",
            ),
            // No token: the member's task replaces the run's outright, which is
            // what the field has always meant and what every document already
            // written depends on.
            (
                "write one status update",
                "write one status update",
                "write one status update",
            ),
            // The one escape, and every other brace left alone.
            ("{{task}}", "{task}", "{task}"),
            (
                "{task} {{task}} {other} {",
                "do the thing {task} {other} {",
                " {task} {other} {",
            ),
        ] {
            assert_eq!(
                Some(harness_launch(&single_sided(own), &given).prompt.as_str()),
                Some(expanded),
                "{own:?}"
            );
            // And with no `--task` at all the token expands to nothing rather
            // than refusing: a member carrying its own task is the one shape that
            // never needed a run's.
            assert_eq!(
                Some(
                    harness_launch(&single_sided(own), &taskless)
                        .prompt
                        .as_str()
                ),
                Some(alone),
                "{own:?} in a run with no task"
            );
        }

        // And under every schema that predates the token, a member's own task is
        // the prose it has always been — the six characters said themselves
        // there, and a document written then keeps meaning what it meant.
        for older in crate::config::FIRST_SCHEMA_VERSION..crate::config::FIRST_TASK_TOKEN_VERSION {
            let mut before = context(dir.path(), &scratch);
            before.task_text = TaskText::under(older);
            assert_eq!(
                Some(
                    harness_launch(&single_sided("{task}\n\nand report it"), &before)
                        .prompt
                        .as_str()
                ),
                Some("{task}\n\nand report it"),
                "version {older} expanded a token that schema never had"
            );
        }

        // The run's own task is prose, not a template: a member that named no
        // task of its own is handed it byte for byte, token or no token.
        let mut literal = context(dir.path(), &scratch);
        literal.task = Some("mind the {task} in this sentence");
        let graph_wide: Member =
            crate::yaml::from_str("kind: oneharness\noneharness_config: ./oneharness.toml\n")
                .expect("a member");
        assert_eq!(
            Some(harness_launch(&graph_wide, &literal).prompt.as_str()),
            Some("mind the {task} in this sentence"),
        );
    }

    /// A two-party member's own `task` takes the run's on the same terms — one
    /// field, one rule, whichever kind of member carries it.
    #[test]
    fn a_two_party_members_own_task_takes_the_runs_the_same_way() {
        let dir = workspace();
        let scratch = dir.path().join("scratch");
        let member: Member = crate::yaml::from_str(concat!(
            "kind: onejudge\nbase_config: ./base.yaml\nmode: bypass\n",
            "task: \"{task}\\n\\nand judge it\"\n",
            "agent: {oneharness_config: ./oneharness.toml}\n",
            "judge: {oneharness_config: ./oneharness.toml}\n",
        ))
        .expect("a member");
        let invocation = build(
            &member,
            &context(dir.path(), &scratch),
            &mut Resolver::new(),
        )
        .expect("built");
        assert_eq!(
            judge_launch(&invocation).task,
            "do the thing\n\nand judge it"
        );
    }

    /// One single-sided member carrying `task`, built rather than parsed so a
    /// template's braces and newlines need no YAML quoting to survive.
    fn single_sided(task: &str) -> Member {
        Member::Oneharness(crate::config::OneharnessMember {
            domain: None,
            oneharness_config: ConfigRef("./oneharness.toml".to_string()),
            persona: None,
            task: Some(task.to_string()),
            dir: None,
            schedule: None,
            background: None,
            pre_turn: Vec::new(),
            deps: Vec::new(),
        })
    }

    /// The launch a single-sided member is driven from.
    fn harness_launch(member: &Member, context: &Context<'_>) -> HarnessLaunch {
        let invocation = build(member, context, &mut Resolver::new()).expect("built");
        match invocation.launch {
            Launch::Harness(launch) => *launch,
            other => panic!("expected a single-sided member, got {other:?}"),
        }
    }

    /// The two-party member `document` spells beside a fixed base and agent —
    /// its judge list read through the member field that accepts both the
    /// single spelling and the list.
    fn member(document: &str) -> OnejudgeMember {
        crate::yaml::from_str(&format!(
            "base_config: ./base.yaml\nmode: bypass\nagent: {{oneharness_config: ./oneharness.toml}}\n{document}"
        ))
        .expect("a member")
    }

    /// The provider block `document`'s judge list composes over a fresh
    /// scratch, or the refusal it earns.
    fn compose(dir: &Path, scratch: &Path, document: &str) -> Result<Value, Error> {
        let agent: AgentSide =
            crate::yaml::from_str("oneharness_config: ./oneharness.toml\n").expect("a side");
        let member = member(document);
        provider_block(
            &member.judge,
            &member.judge_settings,
            &agent,
            &context(dir, scratch),
            &mut Resolver::new(),
        )
    }

    /// The domain these tests seal a member in.
    fn acme() -> crate::config::DomainName {
        crate::config::DomainName::try_from("acme".to_string()).expect("a domain name")
    }

    /// A sealed member's composed provider: every harness side runs through the
    /// linked engine (no `bin`), each side's resolved config names the domain,
    /// a command judge is the entry it always was with a relative program
    /// anchored to the graph document's directory — and a bare name or an
    /// absolute path left as written.
    #[test]
    fn a_sealed_member_composes_in_process_sides_that_name_its_domain() {
        let dir = workspace();
        let scratch = dir.path().join("scratch");
        let agent: AgentSide =
            crate::yaml::from_str("oneharness_config: ./oneharness.toml\n").expect("a side");
        let acme = acme();
        let sealed = Context {
            domain: Some(&acme),
            ..context(dir.path(), &scratch)
        };
        let compose_sealed = |document: &str| {
            let member = member(document);
            provider_block(
                &member.judge,
                &member.judge_settings,
                &agent,
                &sealed,
                &mut Resolver::new(),
            )
            .expect("a provider")
        };
        let block = compose_sealed(concat!(
            "judge:\n",
            "  - {oneharness_config: ./oneharness.toml, label: reviewer}\n",
            "  - {command: [./checks/scan, --strict], label: scan}\n",
            "  - {command: [scan-on-path]}\n",
            "  - {command: [/opt/scan]}\n",
        ));
        assert_eq!(block["kind"], "split");
        assert!(block["skill"].get("bin").is_none(), "{block}");
        assert_eq!(block["judges"][0]["kind"], "oneharness");
        assert!(block["judges"][0].get("bin").is_none(), "{block}");
        assert_eq!(
            block["judges"][1],
            serde_json::json!({
                "kind": "command",
                "command": [dir.path().join("checks").join("scan").display().to_string(), "--strict"],
                "label": "scan",
            })
        );
        assert_eq!(
            block["judges"][2]["command"],
            serde_json::json!(["scan-on-path"])
        );
        assert_eq!(
            block["judges"][3]["command"],
            serde_json::json!(["/opt/scan"])
        );
        let stamped =
            std::fs::read_to_string(scratch.join("judge-reviewer.toml")).expect("a config");
        assert!(stamped.contains("domain = \"acme\""), "{stamped}");
        refuse_unsealable(&block, &acme).expect("a harness judge and command judges seal");

        // One harness judge alone is the single block, and it names no `bin`.
        let single = compose_sealed("judge: {oneharness_config: ./oneharness.toml}\n");
        assert_eq!(single["kind"], "oneharness");
        assert!(single.get("bin").is_none(), "{single}");
        refuse_unsealable(&single, &acme).expect("a single harness judge seals");

        // An unsealed member composes exactly what it always did.
        let unsealed = compose(
            dir.path(),
            &scratch,
            "judge: [{command: [./checks/scan]}]\n",
        )
        .expect("a provider");
        assert_eq!(
            unsealed["judges"][0]["command"],
            serde_json::json!(["./checks/scan"])
        );
        assert_eq!(unsealed["skill"]["bin"], "oneharness");
    }

    /// The composed provider of a sealed member is refused when its **worker**
    /// is a command provider, or a judge is an llmlint side — onejudge's own
    /// rule, read off the block.
    ///
    /// The graph schema spells no command worker — `agent:` takes an
    /// `oneharness_config` and nothing else, and the worker this module
    /// composes is always `kind: oneharness` — so no graph reaches the first
    /// refusal today. This is what proves it would be refused if one did: the
    /// block is built by hand, in both shapes a worker takes.
    #[test]
    fn a_sealed_members_command_worker_and_llmlint_judge_are_refused() {
        for provider in [
            serde_json::json!({"kind": "command", "command": ["my-agent"]}),
            serde_json::json!({
                "kind": "split",
                "skill": {"kind": "command", "command": ["my-agent"]},
                "judges": [{"kind": "oneharness", "judge_config": "judge.toml"}],
            }),
        ] {
            let err = refuse_unsealable(&provider, &acme())
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("\"acme\"") && err.contains("refuses command side worker"),
                "{err}"
            );
        }
        let err = refuse_unsealable(
            &serde_json::json!({
                "kind": "split",
                "skill": {"kind": "oneharness"},
                "judges": [
                    {"kind": "command", "command": ["scan"]},
                    {"kind": "llmlint", "label": "lint"},
                ],
            }),
            &acme(),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("refuses llmlint side lint"), "{err}");
        let unlabelled = refuse_unsealable(
            &serde_json::json!({
                "kind": "split",
                "skill": {"kind": "oneharness"},
                "judges": [{"kind": "llmlint"}],
            }),
            &acme(),
        )
        .unwrap_err()
        .to_string();
        assert!(unlabelled.contains("llmlint side entry 1"), "{unlabelled}");
    }

    /// A single harness judge — spelled as the mapping every graph wrote before
    /// a member could carry a list, or as a list of that one side — composes
    /// one `kind: oneharness` block with both stamped side configs.
    #[test]
    fn a_single_harness_judge_composes_both_explicit_side_configs() {
        let dir = workspace();
        let scratch = dir.path().join("scratch");
        // Both graph spellings must compose the same explicit side configs.
        let before = serde_json::json!({
            "kind": "oneharness",
            "bin": "oneharness",
            "judge_config": scratch.join(JUDGE_CONFIG_FILE).display().to_string(),
            "worker_config": scratch.join(AGENT_CONFIG_FILE),
            "stream": true,
            "control": true,
        });
        for spelling in [
            "judge: {oneharness_config: ./oneharness.toml}\n",
            "judge:\n  - oneharness_config: ./oneharness.toml\n",
        ] {
            let block = compose(dir.path(), &scratch, spelling).expect("a provider");
            assert_eq!(block, before, "{spelling}");
            // Carrying the member's ownership stamp and not its `mode`: a judge's
            // posture is its own config's, over onejudge's read-only default.
            let written = std::fs::read_to_string(scratch.join(JUDGE_CONFIG_FILE)).expect("config");
            let document: DocumentMut = written.parse().expect("the judge config");
            assert!(document.get("mode").is_none(), "{spelling}: {written}");
            assert!(
                document["env"].get(crate::scratch::SCRATCH_ENV).is_some(),
                "{spelling}: {written}"
            );
        }
    }

    /// A single command judge composes onejudge's `split` provider with that
    /// one judge under `judges:`, an empty command is refused naming the
    /// entry rather than written into a config nothing can run, and an empty
    /// list is refused rather than composed as a panel of nobody.
    #[test]
    fn a_command_judge_composes_the_split_provider() {
        let dir = workspace();
        let scratch = dir.path().join("scratch");
        let block = compose(
            dir.path(),
            &scratch,
            "judge: {command: [my-provider, --flag], label: checks}\n",
        )
        .expect("a provider");
        assert_eq!(block["kind"], serde_json::json!("split"));
        assert_eq!(
            block["skill"]["worker_config"],
            serde_json::json!(scratch.join(AGENT_CONFIG_FILE))
        );
        assert_eq!(block["skill"]["stream"], serde_json::json!(true));
        assert_eq!(block["skill"]["control"], serde_json::json!(true));
        assert_eq!(
            block["judges"],
            serde_json::json!([
                {"kind": "command", "command": ["my-provider", "--flag"], "label": "checks"}
            ])
        );

        let err = compose(dir.path(), &scratch, "judge: [{command: []}]\n").unwrap_err();
        assert!(
            err.to_string()
                .contains("judge entry 1: a command judge needs a command to run"),
            "{err}"
        );

        let err = compose(dir.path(), &scratch, "judge: []\n").unwrap_err();
        assert!(err.to_string().contains("names no side"), "{err}");
    }

    /// `judge_settings` lands in the composed provider block and each judge's
    /// `settings` in that judge's entry, after this crate's own keys and with
    /// every value exactly as written — a relative path stays the text it was,
    /// a nested mapping stays a mapping — in both shapes the block takes. A
    /// single harness judge's entry is the provider block itself, so its
    /// `settings` land there.
    #[test]
    fn settings_pass_through_verbatim_into_the_block_and_each_entry() {
        let dir = workspace();
        let scratch = dir.path().join("scratch");
        let block = compose(
            dir.path(),
            &scratch,
            concat!(
                "judge_settings: {allow_writable_judges: true, nested: {path: ./x.md}}\n",
                "judge:\n",
                "  - oneharness_config: ./oneharness.toml\n",
                "    settings: {instructions: ./read-me.md, events: false}\n",
                "  - command: [my-provider]\n    settings: {unknown_to_us: [1, two]}\n",
            ),
        )
        .expect("a provider");
        assert_eq!(block["kind"], serde_json::json!("split"));
        assert_eq!(block["allow_writable_judges"], serde_json::json!(true));
        assert_eq!(block["nested"], serde_json::json!({"path": "./x.md"}));
        assert_eq!(
            block["judges"][0]["instructions"],
            serde_json::json!("./read-me.md")
        );
        assert_eq!(block["judges"][0]["events"], serde_json::json!(false));
        assert_eq!(block["judges"][0]["kind"], serde_json::json!("oneharness"));
        assert_eq!(
            block["judges"][1],
            serde_json::json!({"kind": "command", "command": ["my-provider"], "unknown_to_us": [1, "two"]})
        );

        let block = compose(
            dir.path(),
            &scratch,
            concat!(
                "judge_settings: {instructions: ./member.md}\n",
                "judge: {oneharness_config: ./oneharness.toml, settings: {events: true}}\n",
            ),
        )
        .expect("a provider");
        assert_eq!(block["kind"], serde_json::json!("oneharness"));
        assert_eq!(block["instructions"], serde_json::json!("./member.md"));
        assert_eq!(block["events"], serde_json::json!(true));
        assert_eq!(block["stream"], serde_json::json!(true));
    }

    /// A stack of judges composes `kind: split` with one entry per side in
    /// list order: each harness side's resolved config in its own scratch file,
    /// named by its label or by the name onejudge defaults an unlabelled judge
    /// to; the llmlint side's `config` anchored to the graph's directory and
    /// handed over absolute, never copied; labels through verbatim and absent
    /// ones absent.
    #[test]
    fn a_stack_of_judges_composes_split_with_one_entry_per_side_in_order() {
        let dir = workspace();
        let scratch = dir.path().join("scratch");
        std::fs::write(dir.path().join("llmlint.yml"), "rules: []\n").expect("llmlint config");
        let block = compose(
            dir.path(),
            &scratch,
            concat!(
                "judge:\n",
                "  - oneharness_config: ./oneharness.toml\n    label: reviewer\n",
                "  - kind: llmlint\n    config: ./llmlint.yml\n    diff_base: origin/main\n",
                "    args: [--rule, no_todo]\n",
                "  - command: [my-judge]\n",
                "  - oneharness_config: ./oneharness.toml\n",
                "  - kind: llmlint\n    bin: /opt/llmlint\n    label: lint\n",
            ),
        )
        .expect("a provider");
        assert_eq!(block["kind"], serde_json::json!("split"));
        assert_eq!(block["skill"]["kind"], serde_json::json!("oneharness"));
        assert!(block.get("judge").is_none(), "{block}");

        let llmlint_config = dir.path().join("llmlint.yml");
        assert!(crate::anchor::names_its_own_root(&llmlint_config));
        let reviewer = scratch.join("judge-reviewer.toml");
        let second = scratch.join("judge-oneharness-2.toml");
        assert_eq!(
            block["judges"],
            serde_json::json!([
                {"kind": "oneharness", "bin": "oneharness",
                 "judge_config": reviewer.display().to_string(), "label": "reviewer"},
                {"kind": "llmlint", "config": llmlint_config.display().to_string(),
                 "diff_base": "origin/main", "args": ["--rule", "no_todo"]},
                {"kind": "command", "command": ["my-judge"]},
                {"kind": "oneharness", "bin": "oneharness",
                 "judge_config": second.display().to_string()},
                {"kind": "llmlint", "bin": "/opt/llmlint", "label": "lint"},
            ])
        );
        // Each harness side's own file, carrying the member's ownership stamp
        // and no `mode` — so a stacked panel's judges keep onejudge's read-only
        // default rather than the agent's posture — and the single-judge file
        // untouched: nothing composed here is that block.
        for path in [&reviewer, &second] {
            let written = std::fs::read_to_string(path).expect("config");
            let document: DocumentMut = written.parse().expect("a judge config");
            assert!(
                document.get("mode").is_none(),
                "{}: {written}",
                path.display()
            );
            assert!(
                document["env"].get(crate::scratch::SCRATCH_ENV).is_some(),
                "{}: {written}",
                path.display()
            );
        }
        assert!(!scratch.join(JUDGE_CONFIG_FILE).exists());
        assert!(
            !scratch.join("llmlint.yml").exists(),
            "an llmlint config is never copied"
        );
    }

    /// Two harness sides that would share one scratch file — one labelled by
    /// hand with the name onejudge would default the other to — are refused
    /// naming the second, rather than its config overwriting the first's.
    #[test]
    fn two_harness_judges_that_would_share_one_scratch_file_are_refused_naming_the_second() {
        let dir = workspace();
        let scratch = dir.path().join("scratch");
        let err = compose(
            dir.path(),
            &scratch,
            concat!(
                "judge:\n  - oneharness_config: ./oneharness.toml\n",
                "  - oneharness_config: ./oneharness.toml\n    label: oneharness\n",
            ),
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("judge entry 2: its config would be written to"),
            "{err}"
        );
    }

    /// A side whose config cannot be read is refused naming the entry — a
    /// harness side through the resolver, an llmlint side by the path it
    /// anchored.
    #[test]
    fn a_judge_whose_config_cannot_be_resolved_is_refused_naming_the_entry() {
        let dir = workspace();
        let scratch = dir.path().join("scratch");
        for (document, expected) in [
            (
                "judge:\n  - command: [ok]\n  - oneharness_config: ./missing.toml\n",
                "judge entry 2: cannot read",
            ),
            (
                "judge:\n  - command: [ok]\n  - kind: llmlint\n    config: ./missing.yml\n",
                "judge entry 2: llmlint config",
            ),
        ] {
            let err = compose(dir.path(), &scratch, document).unwrap_err();
            assert!(err.to_string().contains(expected), "{document}: {err}");
        }
        let err = compose(
            dir.path(),
            &scratch,
            "judge:\n  - command: [ok]\n  - kind: llmlint\n    config: ./missing.yml\n",
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("missing.yml") && err.to_string().contains("cannot be read"),
            "{err}"
        );

        // A path that is there but is a directory: it opens, and is still not
        // a config.
        std::fs::create_dir(dir.path().join("rules")).expect("a directory");
        let err = compose(
            dir.path(),
            &scratch,
            "judge:\n  - command: [ok]\n  - kind: llmlint\n    config: ./rules\n",
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("judge entry 2: llmlint config")
                && err.to_string().contains("cannot be read: not a file"),
            "{err}"
        );
    }

    /// An llmlint config that is there but that this process may not read is
    /// refused before launch, naming the entry and the OS's reason — a stat
    /// alone would have passed it, and onejudge would have found out after the
    /// first turn. Unix, because mode bits are how the file is made unreadable;
    /// and no gate runs as root, which reads every file and would have nothing
    /// to refuse.
    #[cfg(unix)]
    #[test]
    fn an_llmlint_config_this_process_cannot_read_is_refused_naming_the_entry() {
        use std::os::unix::fs::PermissionsExt;
        let dir = workspace();
        let scratch = dir.path().join("scratch");
        let config = dir.path().join("llmlint.yml");
        std::fs::write(&config, "rules: []\n").expect("llmlint config");
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o000))
            .expect("permissions");
        let err = compose(
            dir.path(),
            &scratch,
            "judge:\n  - command: [ok]\n  - kind: llmlint\n    config: ./llmlint.yml\n",
        )
        .unwrap_err();
        let text = err.to_string();
        assert!(
            text.contains("judge entry 2: llmlint config")
                && text.contains("llmlint.yml")
                && text.contains("cannot be read: Permission denied"),
            "{text}"
        );
    }

    /// A side with nothing of its own to carry is handed back untouched, and one
    /// whose config cannot hold the stamp says which key is wrong.
    ///
    /// The second half is what makes the refusal *pre-launch*: a member whose
    /// `mode` or ownership stamp could not be written would otherwise run with
    /// neither, and the run would only find out when a cancel reached nothing.
    #[test]
    fn a_side_with_nothing_to_carry_is_untouched_and_one_that_cannot_hold_it_says_so() {
        assert_eq!(
            stamp_side(ONE_FAMILY, "oneharness.toml", None, Side::default()).expect("untouched"),
            ONE_FAMILY,
            "a side with nothing to stamp must not be rewritten at all"
        );

        let err = stamp_side(
            "harnesses = [\"codex\"]\nenv = 3\n",
            "c.toml",
            None,
            Side {
                scratch: Some(Path::new("/state/run/members/worker")),
                ..Side::default()
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("`env` must be a table"), "{err}");

        let err = stamp_side(
            "not = toml = here\n",
            "c.toml",
            None,
            Side {
                mode: Some("bypass"),
                ..Side::default()
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("not valid TOML"), "{err}");
    }

    /// A relative path in an operator's config keeps meaning what it meant where
    /// that file was written, and an absolute one is left exactly as written.
    ///
    /// Every key the contract names, in one config: oneharness resolves each of
    /// them against the directory the harnesses run in, which is not the
    /// directory any of them was written in.
    #[test]
    fn a_relative_path_is_anchored_to_the_directory_its_config_was_written_in() {
        let written = Path::new("/graphs/api");
        let stamped = stamp_side(
            concat!(
                "harnesses = [\"claude-code\"]\n",
                "schema_file = \"./answer.schema.json\"\n",
                "history_dir = \"history\"\n",
                "[harness.claude-code.variant.alternate]\n",
                "env_file = \"../secrets/alternate.env\"\n",
            ),
            "oneharness.toml",
            Some(written),
            Side::default(),
        )
        .expect("stamped");
        let document: DocumentMut = stamped.parse().expect("still TOML");
        assert_eq!(
            document["schema_file"].as_str(),
            Some("/graphs/api/answer.schema.json"),
            "{stamped}"
        );
        assert_eq!(
            document["history_dir"].as_str(),
            Some("/graphs/api/history"),
            "{stamped}"
        );
        assert_eq!(
            document["harness"]["claude-code"]["variant"]["alternate"]["env_file"].as_str(),
            Some("/graphs/api/../secrets/alternate.env"),
            "{stamped}"
        );

        // An absolute path, an empty value — which oneharness reads as unset —
        // and a key whose value is not a path at all are all left alone.
        let untouched = concat!(
            "harnesses = [\"claude-code\"]\n",
            "schema_file = \"/etc/answer.schema.json\"\n",
            "history_dir = \"\"\n",
            "[harness.claude-code]\nbin = \"claude\"\n",
        );
        assert_eq!(
            stamp_side(untouched, "oneharness.toml", Some(written), Side::default())
                .expect("stamped"),
            untouched,
        );

        // A key that is not a path at all is refused where it is read, naming
        // the whole dotted key so an operator knows which of several to look at.
        for (config, expected) in [
            (
                "harnesses = [\"claude-code\"]\nhistory_dir = 3\n",
                "`history_dir` must be a path",
            ),
            (
                concat!(
                    "harnesses = [\"claude-code\"]\n",
                    "[harness.claude-code.variant.alternate]\nenv_file = true\n",
                ),
                "`harness.claude-code.variant.alternate.env_file` must be a path",
            ),
        ] {
            let err =
                stamp_side(config, "oneharness.toml", Some(written), Side::default()).unwrap_err();
            assert!(err.to_string().contains(expected), "{config:?}: {err}");
        }

        // A config fetched over https has no directory for a relative path to
        // mean anything against, so it is carried exactly as written.
        let remote = "harnesses = [\"claude-code\"]\nschema_file = \"answer.schema.json\"\n";
        assert_eq!(
            stamp_side(
                remote,
                "https://example.com/oneharness.toml",
                None,
                Side::default()
            )
            .expect("stamped"),
            remote,
        );
    }

    /// A config named by a bare filename was written in the directory this
    /// process runs in, and a relative path beside it is anchored there.
    ///
    /// `Path::parent` answers `""` for such a ref — `oneharness_config:
    /// oneharness.toml` beside a graph named the same way — and an empty
    /// directory is the one place a *textual* splice has nothing to splice onto:
    /// it would produce a rooted path pointing at the filesystem root. The
    /// expectation is built with `join` rather than typed out, because the claim
    /// is the directory, and its spelling belongs to whichever platform is
    /// running this.
    #[test]
    fn a_path_beside_a_config_named_by_a_bare_filename_is_anchored_to_this_process() {
        let stamped = stamp_side(
            "harnesses = [\"claude-code\"]\nhistory_dir = \"history\"\n",
            "oneharness.toml",
            Some(Path::new("")),
            Side::default(),
        )
        .expect("stamped");
        let document: DocumentMut = stamped.parse().expect("still TOML");
        let here = std::env::current_dir().expect("a working directory");
        assert_eq!(
            document["history_dir"].as_str(),
            Some(here.join("history").display().to_string().as_str()),
            "{stamped}"
        );
    }

    /// A single-sided member's own config decides whether its run streams: one
    /// that says nothing streams exactly as it always has, one asking for a
    /// schema does not, and `stream = false` is honoured rather than overridden.
    ///
    /// Asserted on the launch value, because that decision is what used to
    /// override the file: `RunRequest::stream` beats `stream` in oneharness — as
    /// the `--stream` flag it replaces did — and is mutually exclusive with a
    /// schema there, so this crate carrying `Some(true)` unconditionally is
    /// precisely what made both settings unreachable.
    #[test]
    fn a_single_sided_members_config_decides_whether_its_run_streams() {
        let dir = workspace();
        let scratch = dir.path().join("scratch");
        let member: Member =
            crate::yaml::from_str("kind: oneharness\noneharness_config: ./oneharness.toml\n")
                .expect("a member");
        // Top-level keys only, so a setting appended below is one and not the
        // last line of a `[harness.…]` section.
        let chain = "run_mode = \"fallback\"\nharnesses = [\"claude-code\"]\n";

        for (config, streams) in [
            // What every graph already written does.
            (chain.to_string(), true),
            // The operator's own setting, in both directions.
            (format!("{chain}stream = true\n"), true),
            (format!("{chain}stream = false\n"), false),
            // A schema run cannot stream, so declaring one is declaring that —
            // and saying it out loud beside the schema is the same run.
            (format!("{chain}schema_file = \"./answer.json\"\n"), false),
            (
                format!("{chain}stream = false\nschema_file = \"./answer.json\"\n"),
                false,
            ),
        ] {
            std::fs::write(dir.path().join("oneharness.toml"), &config).expect("chain");
            let launch = harness_launch(&member, &context(dir.path(), &scratch));
            assert_eq!(
                launch.reporting.streams(),
                streams,
                "{config:?} produced {launch:?}"
            );
            // Carried into the request as a decision in both directions, never
            // as `None` — which would hand it back to the config layer that has
            // already answered.
            assert_eq!(
                launch.request(&launch.prompt).stream,
                Some(streams),
                "{config:?} produced {launch:?}"
            );
            // The prompt still arrives, whichever branch was taken above.
            assert_eq!(launch.prompt, "do the thing");
        }
    }

    /// A single-sided member whose config this cannot read is refused before
    /// anything is launched, naming the file and what is wrong with it.
    ///
    /// Both keys the argv is built from are checked, because both are read: a
    /// member that streams or does not is decided here, and deciding it off a
    /// value that is not the type it claims to be is deciding it off nothing.
    #[test]
    fn a_single_sided_member_whose_config_cannot_be_read_is_refused_by_name() {
        let dir = workspace();
        let scratch = dir.path().join("scratch");
        let member: Member =
            crate::yaml::from_str("kind: oneharness\noneharness_config: ./oneharness.toml\n")
                .expect("a member");
        for (config, expected) in [
            ("not = toml = here\n", "not valid TOML"),
            (
                "harnesses = [\"codex\"]\nstream = \"yes\"\n",
                "`stream` must be true or false",
            ),
            (
                "harnesses = [\"codex\"]\nschema_file = 3\n",
                "`schema_file` must be a path",
            ),
            (
                "harnesses = [\"codex\"]\nschema_file = \"\"\n",
                "`schema_file` must be a path",
            ),
            (
                "harnesses = [\"codex\"]\nstream = true\nschema_file = \"./a.json\"\n",
                "cannot both hold",
            ),
        ] {
            std::fs::write(dir.path().join("oneharness.toml"), config).expect("chain");
            let err = build(
                &member,
                &context(dir.path(), &scratch),
                &mut Resolver::new(),
            )
            .unwrap_err();
            assert!(err.to_string().contains(expected), "{config:?}: {err}");
            assert!(
                err.to_string().contains("./oneharness.toml"),
                "{config:?}: {err}"
            );
        }
    }

    /// A scratch path carrying backslashes round-trips through the stamp with
    /// its value intact.
    ///
    /// The stamp is *evidence*: `crate::scratch` reads it back out of a live
    /// process's environment to decide whether that process belongs to this
    /// member, so a path that came back a single byte different would orphan
    /// every descendant it was supposed to name. A Windows scratch is exactly
    /// that path — `C:\Users\…` — and TOML has two ways to spell it, a basic
    /// string with every backslash escaped and a literal string with none.
    /// `toml_edit` picks the literal one, which is why this asserts the parsed
    /// value rather than the rendered line. Run on every platform, because the
    /// property is about the *value* and nothing here needs Windows to hold it.
    #[test]
    fn a_scratch_path_with_backslashes_round_trips_through_the_stamp() {
        let windows = r"C:\Users\RUNNER~1\AppData\Local\Temp\.tmpCuzqTi\scratch";
        let stamped = stamp_side(
            ONE_FAMILY,
            "oneharness.toml",
            None,
            Side {
                mode: Some("bypass"),
                scratch: Some(Path::new(windows)),
                ..Side::default()
            },
        )
        .expect("stamped");

        let document: DocumentMut = stamped.parse().expect("the stamped config is still TOML");
        assert_eq!(
            document["env"][crate::scratch::SCRATCH_ENV].as_str(),
            Some(windows),
            "the stamp did not survive being written and read back: {stamped}"
        );
        assert_eq!(document["mode"].as_str(), Some("bypass"), "{stamped}");
    }

    /// A config whose `harness` key is not a table of sections cannot take a
    /// stamp, and says which key is wrong.
    #[test]
    fn a_config_whose_harness_section_is_not_a_table_is_refused() {
        let err = stamp_model(
            "harnesses = [\"codex\"]\n[harness]\ncodex = 3\n",
            "c.toml",
            "gpt-5.5",
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("`harness.codex` must be a table"),
            "{err}"
        );
    }

    /// A generated file that cannot be written names the path, because the run
    /// that could not write it is the one an operator has to fix.
    #[test]
    fn a_generated_file_that_cannot_be_written_names_its_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let blocked = dir.path().join("not-a-directory");
        std::fs::write(&blocked, "").expect("write");
        let err = write(&blocked.join("child").join("x.toml"), "body").unwrap_err();
        assert!(err.to_string().contains("cannot create"), "{err}");
    }
}
