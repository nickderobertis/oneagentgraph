//! Sealed members: a member whose every side runs inside one oneharness
//! **confidentiality domain**.
//!
//! A domain is a name and oneharness's policy for it. Nothing here decides what
//! one protects, whom it bills, or which harness it clears — oneharness owns
//! that, and onejudge owns what a sealed *conversation* does. What lives here is
//! this crate's three parts of it:
//!
//! * **which domain a member is sealed in** ([`crate::config::member_domain`], the one answer
//!   `validate`, `run` and an embedding host all read), and the refusals that
//!   keep one member in one domain;
//! * **where a sealed member runs** ([`Seal`]): the live area this process
//!   inherited from its opener, else one opened for the member and closed when
//!   it settles, with the member's scratch under `agentgraph/<member>` inside
//!   it;
//! * **the one rule for every outward string** ([`outward`]): what a sealed
//!   member publishes carries classification and activity only, and the full
//!   text is kept in the domain store ([`Seal::keep`]).
//!
//! This crate never names the variable a live area travels in:
//! [`LiveArea::child_env`] is the only source of it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use oneharness_core::domain::config::FileConfig;
use oneharness_core::io::confidentiality::{Domain, LiveArea, SealedRef};
use serde_json::{Map, Value};

use crate::config::{ConfigRef, DomainName, GraphConfig, JudgeSide, Member};
use crate::error::Error;
use crate::event::{Artifact, EventKind};
use crate::resolve::Resolver;

/// The directory, inside a live area, every sealed member's scratch sits under.
pub const SCRATCH_ROOT: &str = "agentgraph";

/// The store kind this crate keeps a sealed member's full text under, so a
/// reference reads `<domain>:agentgraph/<id>`.
pub const STORE_KIND: &str = "agentgraph";

/// The reader label this crate's own reads of the domain store are audited
/// under.
pub const READER: &str = "oneagentgraph";

/// The domain oneharness's own environment override names, read exactly as
/// oneharness reads it — through its `from_env`, never by naming the variable
/// here.
///
/// # Errors
///
/// oneharness's own refusal of an environment override it cannot read, and an
/// override that is set but not text: a process whose domain cannot be read is
/// not shown to be outside one.
pub(crate) fn ambient() -> Result<Option<DomainName>, Error> {
    let unreadable = std::cell::RefCell::new(Vec::new());
    let read = oneharness_core::domain::config::from_env(|name| match std::env::var(name) {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            unreadable.borrow_mut().push(name.to_string());
            None
        }
    });
    let unreadable = unreadable.into_inner();
    if !unreadable.is_empty() {
        return Err(Error::InvalidConfig(format!(
            "oneharness's environment override {} is set but is not valid unicode, so no \
             member can be shown to hold one domain",
            unreadable.join(", ")
        )));
    }
    let named = read
        .map_err(|why| {
            Error::InvalidConfig(format!(
                "oneharness's environment overrides could not be read, so no member can be \
                 shown to hold one domain: {why}"
            ))
        })?
        .and_then(|config| config.domain)
        .filter(|domain| !domain.is_empty());
    named.map(domain_name).transpose()
}

/// `name` as oneharness's own domain name, or the refusal of one that is not.
fn domain_name(name: String) -> Result<DomainName, Error> {
    DomainName::try_from(name.clone()).map_err(|_| {
        Error::InvalidConfig(format!("{name:?} is not a domain name oneharness accepts"))
    })
}

/// One harness side of a member: what a refusal calls it, and the config it
/// names.
struct Side<'a> {
    /// `worker`, or `judge[<label>]` — onejudge's own spelling of a side.
    name: String,
    config: &'a ConfigRef,
}

/// Every harness side `member` has, the worker first and each harness judge in
/// list order.
fn sides(member: &Member) -> Vec<Side<'_>> {
    match member {
        Member::Oneharness(member) => vec![Side {
            name: "worker".to_string(),
            config: &member.oneharness_config,
        }],
        Member::Onejudge(member) => {
            let mut all = vec![Side {
                name: "worker".to_string(),
                config: &member.agent.oneharness_config,
            }];
            for (index, judge) in member.judge.iter().enumerate() {
                if let JudgeSide::Harness(harness) = judge {
                    all.push(Side {
                        name: format!(
                            "judge[{}]",
                            crate::invoke::judge_file_label(&member.judge, index)
                        ),
                        config: &harness.oneharness_config,
                    });
                }
            }
            all
        }
    }
}

/// The configuration one side's file says, as oneharness layers it: the file
/// and its `extends` chain, **without** the environment's overrides — what the
/// file itself seals the side in is a different fact from what the process it
/// is read in does.
fn own_config(
    reference: &ConfigRef,
    graph_dir: Option<&Path>,
    resolver: &mut Resolver,
) -> Result<FileConfig, String> {
    use oneharness_core::domain::config::{merge, parse, ENV_SOURCE};
    if crate::resolve::is_remote(reference) {
        // A fetched config has no directory for an `extends` to mean anything
        // against, so its own text is the whole of what it says.
        let resolved = resolver
            .resolve(reference, graph_dir)
            .map_err(|err| err.to_string())?;
        return parse(&resolved.content);
    }
    let path = crate::resolve::local_path(reference, graph_dir);
    let start = path.parent().unwrap_or(Path::new(".")).to_path_buf();
    let layers = oneharness_core::io::config::load_layers(&[path], false, &start)
        .map_err(|err| err.to_string())?;
    Ok(layers
        .into_iter()
        .filter(|(source, _)| source != ENV_SOURCE)
        .fold(FileConfig::default(), |config, (_, layer)| {
            merge(config, layer)
        }))
}

/// One side's own configuration and the domain it names, or why it could not
/// be read.
type SideRead = Result<(FileConfig, Option<DomainName>), String>;

/// What one member resolved to: its domain, and the declaration that domain is
/// opened from.
pub(crate) struct Resolved {
    /// The domain the member is sealed in, or `None` for an unsealed one.
    pub(crate) domain: Option<DomainName>,
    /// The worker side's own configuration, which is where the domain's
    /// declaration is read from when the member is sealed.
    worker: FileConfig,
}

/// Resolve `name`'s domain against `graph_dir`, refusing a member this crate
/// cannot hold to one domain.
pub(crate) fn resolve(
    graph: &GraphConfig,
    name: &str,
    graph_dir: Option<&Path>,
    resolver: &mut Resolver,
) -> Result<Resolved, Error> {
    let member = graph
        .members
        .get(name)
        .ok_or_else(|| Error::InvalidConfig(format!("this graph has no member called {name:?}")))?;
    let field = member
        .domain()
        .map(|field| domain_name(field.to_string()))
        .transpose()?;
    let ambient = ambient()?;
    if let (Some(field), Some(ambient)) = (&field, &ambient) {
        if field != ambient {
            return Err(Error::InvalidConfig(format!(
                "member {name:?}: `domain` names {:?}, but this process runs inside domain {:?} \
                 and every member it runs is sealed there — one process holds one domain",
                &**field, &**ambient
            )));
        }
    }
    // Each side's own configuration, as far as it could be read. A member no
    // readable side seals resolves as unsealed and runs exactly as it did
    // before domains existed — a side whose configuration cannot be read fails
    // where it always has, naming it — while a **sealed** member with a side
    // whose domain cannot be read is not one member in one domain.
    // Each side as its configuration and the domain that configuration names —
    // a name that is not a domain's is a refusal, never an absent domain.
    let mut read: Vec<(String, SideRead)> = Vec::new();
    for side in sides(member) {
        let config = match own_config(side.config, graph_dir, resolver) {
            Ok(config) => {
                let own = config
                    .domain
                    .clone()
                    .filter(|domain| !domain.is_empty())
                    .map(domain_name)
                    .transpose()
                    .map_err(|err| {
                        Error::InvalidConfig(format!(
                            "member {name:?}: side {}'s oneharness configuration: {err}",
                            side.name
                        ))
                    })?;
                Ok((config, own))
            }
            Err(why) => Err(why),
        };
        read.push((side.name, config));
    }
    let sealed = field.is_some()
        || ambient.is_some()
        || read
            .iter()
            .any(|(_, config)| config.as_ref().is_ok_and(|(_, own)| own.is_some()));
    let mut resolved = Vec::new();
    let mut worker = FileConfig::default();
    for (side, config) in read {
        // llmlint: ignore-block[boundary_inputs_validated] the skipped side is
        // not unvalidated input waved through: it is a configuration that could
        // not be read at all, on a member nothing else seals, and that member
        // is not run on this answer — its launch reads the same file and is
        // refused there, naming it, exactly as it was before domains existed
        // (`tests/e2e/verbs.rs`, `dispatch.rs`, `selection.rs` and `panel.rs`
        // each drive one). Refusing here instead would re-word every one of
        // those refusals and is what onejudge's own resolution declines to do
        // (`docs/sealed.md`: "a side whose configuration cannot be read fails
        // on its own first call"). A member that *is* sealed is refused below.
        let (config, own) = match config {
            Ok(read) => read,
            Err(_) if !sealed => continue,
            // llmlint: ignore-end[boundary_inputs_validated]
            Err(why) => {
                return Err(Error::InvalidConfig(format!(
                    "member {name:?}: the oneharness configuration of side {side} could not be \
                     read, so the member cannot be shown to hold one domain: {why}"
                )))
            }
        };
        if let (Some(field), Some(own)) = (&field, &own) {
            if field != own {
                return Err(Error::InvalidConfig(format!(
                    "member {name:?}: `domain` names {:?}, but side {side}'s own oneharness \
                     configuration names domain {:?} — a member is sealed in one domain",
                    &**field, &**own
                )));
            }
        }
        let domain = ambient.clone().or_else(|| field.clone()).or(own);
        if side == "worker" {
            worker = config;
        }
        resolved.push((side, domain));
    }
    if resolved.windows(2).any(|pair| pair[0].1 != pair[1].1) {
        let each: Vec<String> = resolved
            .iter()
            .map(|(side, domain)| format!("{side}={}", domain.as_deref().unwrap_or("none")))
            .collect();
        return Err(Error::InvalidConfig(format!(
            "member {name:?}: sealed sides differ: {} — every side of a member is sealed in one \
             domain, or none is",
            each.join(" ")
        )));
    }
    let domain = resolved.into_iter().next().and_then(|(_, domain)| domain);
    if let (Some(domain), Member::Onejudge(member)) = (&domain, member) {
        if let Some(index) = member
            .judge
            .iter()
            .position(|judge| matches!(judge, JudgeSide::Llmlint(_)))
        {
            return Err(Error::InvalidConfig(format!(
                "member {name:?} is sealed in domain {:?} and refuses llmlint side {}: it \
                 selects its own harness, so it cannot be sealed",
                &**domain,
                crate::invoke::judge_file_label(&member.judge, index)
            )));
        }
    }
    Ok(Resolved { domain, worker })
}

/// [`crate::config::member_domain`], against the graph document's own
/// directory when the caller has one.
pub(crate) fn member_domain(
    graph: &GraphConfig,
    member: &str,
    graph_dir: Option<&Path>,
) -> Result<Option<DomainName>, Error> {
    resolve(graph, member, graph_dir, &mut Resolver::new()).map(|resolved| resolved.domain)
}

/// Every member's domain, each held to the rules a member is refused by — the
/// half of validation that needs the graph document's directory, run by
/// `validate` and by `run` before anything is created or started.
///
/// # Errors
///
/// [`Error::InvalidConfig`] naming the first member that cannot be held to one
/// domain.
pub fn validate(
    graph: &GraphConfig,
    graph_dir: Option<&Path>,
) -> Result<std::collections::BTreeMap<String, Option<DomainName>>, Error> {
    let mut resolver = Resolver::new();
    let domains: std::collections::BTreeMap<String, Option<DomainName>> = graph
        .members
        .keys()
        .map(|name| {
            resolve(graph, name, graph_dir, &mut resolver)
                .map(|resolved| (name.clone(), resolved.domain))
        })
        .collect::<Result<_, Error>>()?;
    // Sealed members of one domain run one at a time — see `turns` — and a
    // paced conversation holds its domain's turn for its whole life, which for
    // a background one ends only when the foreground work has: a foreground
    // sealed sibling waiting on that turn would wait forever. Refused, naming
    // both, rather than started and hung.
    for (name, member) in &graph.members {
        let Some(domain) = domains.get(name).and_then(Option::as_ref) else {
            continue;
        };
        let paced_in_the_background = matches!(member, Member::Onejudge(_))
            && member.schedule().is_some()
            && graph.is_background(name);
        if !paced_in_the_background {
            continue;
        }
        if let Some((sibling, _)) = domains.iter().find(|(other, sealed)| {
            *other != name && sealed.as_ref() == Some(domain) && !graph.is_background(other)
        }) {
            let domain = &**domain;
            return Err(Error::InvalidConfig(format!(
                "member {name:?} is a background paced conversation sealed in domain \
                 {domain:?}, and foreground member {sibling:?} is sealed there too: sealed \
                 members of one domain run one at a time, and a background paced conversation \
                 holds its domain's turn until the foreground work is done, so {sibling:?} \
                 could never start — seal them in different domains, declare {name:?} \
                 `background: false`, or drop its `schedule`"
            )));
        }
    }
    Ok(domains)
}

/// A classification of why a domain could not be used — oneharness's own, which
/// carries no path, key or diagnostic by design.
fn failure(error: &oneharness_core::io::confidentiality::DomainError) -> &'static str {
    use oneharness_core::io::confidentiality::DomainError;
    match error {
        DomainError::Invalid => "invalid",
        DomainError::Io => "io",
        DomainError::Key => "key",
        DomainError::Authentication => "authentication",
    }
}

/// A name no other run on this host uses, in the grammar a sealed component
/// takes.
fn unique_id(prefix: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    format!(
        "agentgraph-{prefix}-{nanos:x}-{pid:x}-{n:x}",
        pid = std::process::id(),
        n = NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// One sealed member's hold on its domain: the live area it runs in, the
/// scratch inside it, and the store its full text is kept in.
pub struct Seal {
    name: DomainName,
    domain: Domain,
    live: LiveArea,
    /// Whether this process opened the area, and so closes it.
    owned: bool,
    scratch: PathBuf,
    /// Where the member's controllable turn is addressed right now, held here
    /// rather than in the run's state directory: it is a location inside the
    /// domain, and only this process delivers an interrupt to it.
    turn: Mutex<Option<crate::control::Address>>,
}

impl std::fmt::Debug for Seal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Seal")
            .field("domain", &self.domain.name())
            .field("owned", &self.owned)
            .finish_non_exhaustive()
    }
}

impl Seal {
    /// Enter `member`'s domain: the live area this process inherited from its
    /// opener, else one opened for the member.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidConfig`] carrying the member, the domain and oneharness's
    /// own classification — never a path — when the domain is undeclared where
    /// the member's worker configuration is read, its key is unavailable, or
    /// its live area cannot be used.
    pub(crate) fn enter(member: &str, resolved: &Resolved) -> Result<Option<Arc<Self>>, Error> {
        let Some(name) = &resolved.domain else {
            return Ok(None);
        };
        let refused = |kind: &str| {
            Error::InvalidConfig(format!(
                "member {member:?} cannot use domain {:?}: {kind}",
                &**name
            ))
        };
        let mut config = resolved.worker.clone();
        config.domain = Some(name.to_string());
        let domain = Domain::from_config(&config)
            .map_err(|error| refused(failure(&error)))?
            .ok_or_else(|| refused("invalid"))?;
        // Before anything runs: a domain whose key is unavailable would leave a
        // member with nowhere to keep its report.
        domain.store().map_err(|error| refused(failure(&error)))?;
        let (live, owned) = match domain
            .inherited_live()
            .map_err(|error| refused(failure(&error)))?
        {
            Some(live) => (live, false),
            None => (
                domain
                    .open_live(&unique_id("live"))
                    .map_err(|error| refused(failure(&error)))?,
                true,
            ),
        };
        let scratch = live.path().join(SCRATCH_ROOT).join(member);
        if std::fs::create_dir_all(&scratch).is_err() {
            if owned {
                let _ = live.close();
            }
            return Err(refused("io"));
        }
        Ok(Some(Arc::new(Self {
            name: name.clone(),
            domain,
            live,
            owned,
            scratch,
            turn: Mutex::new(None),
        })))
    }

    /// The domain's name — the label every outward payload carries.
    #[must_use]
    pub fn name(&self) -> &DomainName {
        &self.name
    }

    /// The member's scratch, inside the live area: where its resolved configs
    /// are written, and what its processes are stamped with.
    #[must_use]
    pub fn scratch(&self) -> &Path {
        &self.scratch
    }

    /// Whether this process opened the live area — and so whether the member
    /// has to run in a process of its own to be inside it.
    #[must_use]
    pub fn owned(&self) -> bool {
        self.owned
    }

    /// Whether `dir` lies inside this member's live area, compared with links
    /// followed: where a sealed run has to work from, and so a path that is
    /// the domain's and never printed. A directory that cannot be resolved is
    /// not shown to be outside, and is answered as inside.
    #[must_use]
    pub fn holds(&self, dir: &Path) -> bool {
        match (
            std::fs::canonicalize(dir),
            std::fs::canonicalize(self.live.path()),
        ) {
            (Ok(dir), Ok(area)) => dir.starts_with(area),
            _ => true,
        }
    }

    /// What every process started for this member is started with.
    #[must_use]
    pub fn child_env(&self) -> Vec<(String, String)> {
        self.live.child_env()
    }

    /// Keep `document` in the domain store and answer the reference naming it,
    /// or `None` when the store refused — a classification the caller reports
    /// as an absent reference, never as the store's own words.
    // llmlint: ignore-block[changed_behavior_has_e2e] the `None` this answers is
    // the domain's store refusing a write *after* the member started — and a
    // member starts only once `enter` has opened that same store, so what is
    // left is a key or a root removed from under a live run, which a journey
    // would have to do to a run in flight. It is answered as an absent
    // reference on purpose: losing the stored copy of a death or a report is
    // not a reason to report the member as anything other than what it was,
    // and the words stay unpublished either way. A store that cannot be opened
    // *before* a member starts is `tests/e2e/sealed.rs`'s journey of a domain
    // whose key is gone.
    pub fn keep(&self, what: &str, document: &Value) -> Option<SealedRef> {
        let mut bytes = serde_json::to_vec(&serde_json::json!({
            "type": format!("agentgraph-{what}"),
            "document": document,
        }))
        .ok()?;
        bytes.push(b'\n');
        self.domain
            .store()
            .and_then(|store| store.put(STORE_KIND, &unique_id(what), &bytes))
            .ok()
    }
    // llmlint: ignore-end[changed_behavior_has_e2e]

    /// Read back the text [`keep_outside`] stored under `reference`.
    pub(crate) fn read_text(&self, reference: &SealedRef) -> Option<String> {
        let bytes = self
            .domain
            .store()
            .and_then(|store| store.get(reference, READER))
            .ok()?;
        String::from_utf8(bytes).ok()
    }

    /// Take `turn` as where this member's turn is addressed, and answer what
    /// the run's state directory records of it: that the member is sealed, or
    /// that it has no lever — never the address, and never oneharness's own
    /// words for a refusal, which are kept in the store.
    pub(crate) fn record_turn(&self, turn: &crate::control::Turn) -> crate::control::Turn {
        use crate::control::Turn;
        let mut held = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        match turn {
            Turn::Open { address } => {
                *held = Some(address.clone());
                Turn::Sealed {
                    domain: self.name.clone(),
                }
            }
            Turn::Unavailable { reason } => {
                // onejudge reports a sealed conversation's control as the token
                // `sealed` on its finished report: the turn that was open is
                // over, and that is no refusal to record.
                if reason != NO_LEVER {
                    self.keep("control-unavailable", &Value::String(reason.clone()));
                }
                *held = None;
                Turn::Unavailable {
                    reason: NO_LEVER.to_string(),
                }
            }
            Turn::Sealed { domain } => Turn::Sealed {
                domain: domain.clone(),
            },
        }
    }

    /// Where this member's controllable turn is addressed, when one is open.
    pub(crate) fn turn(&self) -> Option<crate::control::Address> {
        self.turn
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Leave the area once the member has settled for good: one this process
    /// opened is removed, with everything in it; an inherited one is its
    /// opener's, so only this member's own scratch inside it goes.
    pub(crate) fn leave(&self) {
        if self.owned {
            let _ = self.live.clone().close();
        } else {
            let _ = std::fs::remove_dir_all(&self.scratch);
        }
    }

    /// `outcome` as it leaves the domain: a death keeps its classification,
    /// and why a member could not start — prose that can name a path — is kept
    /// in the store and answered as the fixed [`UNSTARTABLE`].
    pub(crate) fn outcome(&self, outcome: crate::member::Outcome) -> crate::member::Outcome {
        use crate::member::{Death, Outcome};
        match outcome {
            Outcome::Died(death) => {
                let full = serde_json::to_value(&death.payload).unwrap_or(Value::Null);
                // Already its classification when it crossed from a hosted
                // member's process, which kept the words itself.
                if death.payload.domain.is_none() {
                    self.keep("death", &full);
                }
                let shaped = full.as_object().map(|payload| {
                    outward(self.name(), EventKind::MemberDied, payload, Vec::new()).0
                });
                // Fail closed: a death whose outward shape does not read back
                // as a death is published as its rule alone, never as the
                // payload it was shaped from.
                let payload = shaped
                    .and_then(|shaped| serde_json::from_value(Value::Object(shaped)).ok())
                    .unwrap_or_else(|| crate::event::MemberDied {
                        domain: Some(self.name().to_string()),
                        rule: death.rule.as_str().to_string(),
                        cause: crate::event::Cause::Unclassified,
                        detail: String::new(),
                        truncated: false,
                        exit_code: None,
                        disposition: None,
                        stderr_tail: None,
                        candidates: Vec::new(),
                    });
                Outcome::Died(Death {
                    rule: death.rule,
                    payload,
                })
            }
            Outcome::Unstartable(reason) => {
                if reason != UNSTARTABLE {
                    self.keep("unstartable", &Value::String(reason));
                }
                Outcome::Unstartable(UNSTARTABLE.to_string())
            }
            settled => settled,
        }
    }
}

/// What a sealed member's control record says when it has no lever: why is
/// oneharness's own words, and those are kept in the store.
pub const NO_LEVER: &str = "the sealed member opened no controllable turn";

/// Put `text` into `domain`'s store from a process **outside** the domain, and
/// answer the reference naming it.
///
/// The one thing such a process may do with a domain: add to it. The domain is
/// opened through oneharness's own config discovery — the user-level file and
/// the project file above the directory this process runs in, where a host
/// declares its domains — because the member's resolved config is inside the
/// live area and this process is not told where that is. `None` when the domain
/// is not declared there or its key is unavailable; nothing is written anywhere
/// then.
pub(crate) fn keep_outside(domain: &DomainName, what: &str, text: &str) -> Option<SealedRef> {
    use oneharness_core::domain::config::merge;
    let start = std::env::current_dir().ok()?;
    let config = oneharness_core::io::config::load_layers(&[], false, &start)
        .ok()?
        .into_iter()
        .fold(FileConfig::default(), |config, (_, layer)| {
            merge(config, layer)
        });
    let declaration = config.domains.get(&**domain)?.clone();
    Domain::new(domain.to_string(), declaration)
        .ok()?
        .store()
        .and_then(|store| store.put(STORE_KIND, &unique_id(what), text.as_bytes()))
        .ok()
}

/// The turn of each domain: sealed members of one domain run **one at a time**.
///
/// **Temporary, by design, and for a stated reason**: it goes in the bump that
/// adopts the oneharness-core release whose `directory` tolerates a concurrent
/// first creation. oneharness creates the directories a
/// sealed run needs — under the domain's root, and inside a live area — the
/// first time a run reaches them, and two runs reaching one that does not exist
/// yet at the same instant leave one of them refused (`io::confidentiality`'s
/// `directory`, oneharness-core 0.38: the loser of the `create_dir` is answered
/// `DomainError::Io`, and its run ends "sealed domain operation failed"). That
/// was observed as one of two sealed members of a graph dying about once in
/// tens of runs. Whichever member holds its domain's turn runs alone in it, so
/// no two of this graph's sealed runs ever meet there; an unsealed member takes
/// no turn and waits for nothing.
fn turns() -> &'static Mutex<HashMap<String, Arc<Mutex<()>>>> {
    static TURNS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    TURNS.get_or_init(Mutex::default)
}

/// The turn of `domain`, to be held for the whole of one member's run.
pub(crate) fn turn_of(domain: &str) -> Arc<Mutex<()>> {
    Arc::clone(
        turns()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(domain.to_string())
            .or_default(),
    )
}

/// What a sealed member that could not be started is recorded as: the reason
/// itself can name a path under the domain's root, so it is kept in the store.
pub const UNSTARTABLE: &str = "the sealed member could not be started; why is kept in its domain";

/// One registered member: its seal, and — when its run is hosted in a process
/// of its own — what that process is told to run.
struct Entry {
    seal: Arc<Seal>,
    host: Option<crate::host::Spec>,
    /// The `oneharness` this member's interrupts are delivered through.
    oneharness_bin: String,
}

fn registry() -> &'static Mutex<HashMap<PathBuf, Entry>> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Entry>>> = OnceLock::new();
    REGISTRY.get_or_init(Mutex::default)
}

/// The seal of the member whose state directory is `state`, when it is sealed.
///
/// Keyed by the state directory — `<run>/members/<member>`, the path every
/// module already knows a member by — for the reason
/// [`crate::scheduled`]'s registry is: a member's seal is run-time state its
/// engines read, and threading it through every signature between the run and
/// them would put a domain in the path of every unsealed member too.
pub(crate) fn of(state: &Path) -> Option<Arc<Seal>> {
    registry()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(state)
        .map(|entry| Arc::clone(&entry.seal))
}

/// The interrupt desk of the member whose state directory is `state`, opened
/// for as long as the answer is held — `None` for an unsealed member, whose
/// interrupts are delivered by the process that asks.
pub(crate) fn desk(state: &Path) -> Option<crate::control::Desk> {
    let (seal, bin) = {
        let registry = registry().lock().unwrap_or_else(PoisonError::into_inner);
        let entry = registry.get(state)?;
        (Arc::clone(&entry.seal), entry.oneharness_bin.clone())
    };
    crate::control::Desk::open(state, seal, bin)
}

/// The seal and the spec of the member whose state directory is `state`, when
/// its run is hosted in a process of its own — see [`crate::host`].
pub(crate) fn hosted(state: &Path) -> Option<(Arc<Seal>, crate::host::Spec)> {
    let registry = registry().lock().unwrap_or_else(PoisonError::into_inner);
    let entry = registry.get(state)?;
    Some((Arc::clone(&entry.seal), entry.host.clone()?))
}

/// The directory a member's processes are stamped with and its resolved configs
/// are written to: its sealed scratch when it has one, else its state directory.
pub(crate) fn stamp(state: &Path) -> PathBuf {
    of(state).map_or_else(|| state.to_path_buf(), |seal| seal.scratch.clone())
}

/// The seals one process registered, forgotten when it is done with them on
/// any path.
pub(crate) struct Registered {
    states: Vec<PathBuf>,
    /// Whether each member's area is left as its seal is forgotten: a run's
    /// own, and never a hosted member's process, whose area is its parent's.
    leave: bool,
}

impl Registered {
    /// The seals of a run, each left when the run returns.
    pub(crate) fn of_a_run() -> Self {
        Self {
            states: Vec::new(),
            leave: true,
        }
    }

    /// The one seal of a hosted member's own process, which leaves nothing:
    /// the process that started it opened the area and closes it.
    pub(crate) fn of_a_hosted_member() -> Self {
        Self {
            states: Vec::new(),
            leave: false,
        }
    }

    /// Register `seal` as the one `state`'s member runs under, hosted as `host`
    /// says when its run needs a process of its own.
    pub(crate) fn register(
        &mut self,
        state: &Path,
        seal: Arc<Seal>,
        host: Option<crate::host::Spec>,
        oneharness_bin: &str,
    ) {
        registry()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                state.to_path_buf(),
                Entry {
                    seal,
                    host,
                    oneharness_bin: oneharness_bin.to_string(),
                },
            );
        self.states.push(state.to_path_buf());
    }
}

impl Drop for Registered {
    fn drop(&mut self) {
        let mut registry = registry().lock().unwrap_or_else(PoisonError::into_inner);
        for state in &self.states {
            if let Some(entry) = registry.remove(state) {
                if self.leave {
                    entry.seal.leave();
                }
            }
        }
    }
}

/// Leave the live area of the member whose state directory is `state`, once it
/// has settled for good. Its seal stays registered, so anything still asking
/// reads the same domain; a second leave removes nothing further.
pub(crate) fn settle(state: &Path) {
    if let Some(seal) = of(state) {
        seal.leave();
    }
}

/// Put back, on a sealed member's shaped `pre-turn-context`, the `label` and
/// `command` its graph declares for the view `full` names — the graph
/// document's own argv, written outside the domain by whoever wrote the graph.
///
/// Matched against `declared` rather than copied from `full`: a view the graph
/// does not declare has no label or argv of the graph's to show, so it is
/// published with neither.
pub fn declared_view(
    shaped: &mut Map<String, Value>,
    full: &Map<String, Value>,
    declared: &[(String, Vec<String>)],
) {
    let Some((label, command)) = full
        .get("label")
        .and_then(Value::as_str)
        .and_then(|named| declared.iter().find(|(label, _)| label == named))
    else {
        return;
    };
    shaped.insert("label".into(), Value::String(label.clone()));
    shaped.insert("command".into(), serde_json::json!(command));
}

/// `report` as this crate stores and publishes a sealed member's: the engine's
/// own outward shape of it, less the one thing this crate itself put there — a
/// spawned process's group is named by the member's scratch, which is a path
/// inside the domain's live area.
pub(crate) fn report(report: &Value) -> Value {
    let mut shaped = report.clone();
    if let Some(Value::Array(processes)) = shaped.get_mut("processes") {
        for process in processes {
            if let Some(group) = process.get_mut("group") {
                *group = Value::String(String::new());
            }
        }
    }
    shaped
}

/// One verdict as it leaves a domain, built field by field rather than copied
/// and trimmed: its kind as a token, its value when that is a boolean or a
/// number, its usage when every figure of it is a number — and an empty
/// criterion and reason, which are the conversation's own words. Nothing a
/// verdict did not name here survives.
fn outward_verdict(verdict: &Value) -> Value {
    let judged = verdict.get("verdict");
    let mut inner = Map::new();
    if let Some(value) = judged
        .and_then(|judged| judged.get("value"))
        .filter(|value| value.is_boolean() || value.is_number())
    {
        inner.insert("value".into(), value.clone());
    }
    inner.insert("reason".into(), Value::String(String::new()));
    if let Some(Value::Object(usage)) = judged.and_then(|judged| judged.get("usage")) {
        let figures: Map<String, Value> = USAGE_FIGURES
            .iter()
            .filter_map(|name| Some(((*name).to_string(), usage.get(*name)?.clone())))
            .filter(|(_, figure)| figure.is_number())
            .collect();
        inner.insert("usage".into(), Value::Object(figures));
    }
    let mut shaped = Map::new();
    shaped.insert("criterion".into(), Value::String(String::new()));
    if let Some(kind) = verdict.get("kind").and_then(Value::as_str) {
        shaped.insert("kind".into(), Value::String(token(kind)));
    }
    shaped.insert("verdict".into(), Value::Object(inner));
    Value::Object(shaped)
}

/// Whether `id` is one an artifact reference may leave a domain with: one
/// token of letters, digits, `.`, `_` and `-`, so it names something and says
/// nothing.
fn is_reference(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Whether `text` is shaped like a classification — an identity, a kind, a
/// timestamp, an id — rather than prose or a location: one run of at most
/// [`MAX_WORD`] characters with no whitespace, no control character and no
/// path separator in it. No field this crate keeps is a path, so a string that
/// could be one is not kept.
fn is_word(text: &str) -> bool {
    text.chars().count() <= MAX_WORD
        && !text
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\'))
}

/// The longest string a kept field may carry: longer than any identity, id or
/// timestamp this crate publishes, and far short of a sentence run together.
const MAX_WORD: usize = 256;

/// The two kept fields that are mappings, and so are read one level down — by
/// the keys each is declared with, and no other: a turn's `usage` and a
/// restart's `cause`.
const MAPPINGS: [(&str, &[&str]); 2] = [
    ("usage", USAGE_FIGURES),
    ("cause", &["source", "kind", "seq", "stream"]),
];

/// The figures a `usage` carries.
const USAGE_FIGURES: &[&str] = &[
    "input_tokens",
    "output_tokens",
    "cache_read_tokens",
    "cache_write_tokens",
    "cost_usd",
];

/// `value` when it is something a classification can be — a boolean, a
/// number, or a string shaped like a word — and nothing when it is not. What a
/// field is *named* is not enough to carry it out of a domain: a kept field
/// holding prose, a list or a mapping is withheld like a field never named.
fn held(value: &Value) -> Option<Value> {
    match value {
        Value::Bool(_) | Value::Number(_) | Value::Null => Some(value.clone()),
        Value::String(text) if is_word(text) => Some(value.clone()),
        _ => None,
    }
}

/// `payload` holding only `kept`, each held to what a classification can be:
/// a scalar, or — for [`MAPPINGS`] alone — a mapping of them.
fn only(payload: &Map<String, Value>, kept: &[&str]) -> Map<String, Value> {
    kept.iter()
        .filter_map(|key| {
            let value = payload.get(*key)?;
            let declared = MAPPINGS
                .iter()
                .find(|(mapping, _)| mapping == key)
                .map(|(_, declared)| *declared);
            let value = match (value, declared) {
                (Value::Object(fields), Some(declared)) => Value::Object(
                    declared
                        .iter()
                        .filter_map(|name| Some(((*name).to_string(), held(fields.get(*name)?)?)))
                        .collect(),
                ),
                (scalar, _) => held(scalar)?,
            };
            Some(((*key).to_string(), value))
        })
        .collect()
}

/// How many characters the text at `key` runs to, or `0` for no text.
fn chars_of(payload: &Map<String, Value>, key: &str) -> u64 {
    payload
        .get(key)
        .and_then(Value::as_str)
        .map_or(0, |text| text.chars().count() as u64)
}

/// `text` when it is one snake_case or kebab-case token, else `unclassified`:
/// a classification leaves a domain, and prose does not.
pub(crate) fn token(text: &str) -> String {
    let classified = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if classified {
        text.to_string()
    } else {
        "unclassified".to_string()
    }
}

/// One payload as it leaves `domain`: **the one rule for every outward
/// string**, applied where every envelope a sealed member publishes is
/// stamped.
///
/// An allow-list per kind rather than a deny-list: what survives is named
/// here, so a field a payload gains later is withheld until this function says
/// it is a classification. Kinds, outcomes, rules, causes, exit statuses,
/// identities, failure kinds, counts and timing survive; prose, a child's
/// output, a candidate's own words and every path do not. Exhaustive over
/// [`EventKind`], so a kind added to the vocabulary fails this build until it
/// is decided.
pub fn outward(
    domain: &DomainName,
    kind: EventKind,
    payload: &Map<String, Value>,
    artifacts: Vec<Artifact>,
) -> (Map<String, Value>, Vec<Artifact>) {
    let empty = || Value::String(String::new());
    let mut artifacts = artifacts;
    let mut shaped = match kind {
        EventKind::GraphStarted | EventKind::GraphSettled => payload.clone(),
        EventKind::MemberStarted => {
            let mut shaped = only(payload, &["runner", "engine", "start_after"]);
            // Where the member's config and worktree are is a path, and its
            // scratch is under the domain's root.
            for key in ["config", "worktree"] {
                if payload.contains_key(key) {
                    shaped.insert(key.to_string(), empty());
                }
            }
            shaped
        }
        // A heartbeat says the member is alive, and nothing else.
        EventKind::MemberHeartbeat => Map::new(),
        EventKind::TurnStarted => {
            let mut shaped = only(payload, &["turn", "role", "started_at", "origin"]);
            shaped.insert("instruction".into(), empty());
            shaped
        }
        EventKind::TurnMessage => {
            let chars = payload
                .get("chars")
                .and_then(Value::as_u64)
                .unwrap_or_else(|| chars_of(payload, "text"));
            let mut shaped = only(payload, &["turn", "role", "origin"]);
            shaped.insert("text".into(), empty());
            shaped.insert("chars".into(), Value::from(chars));
            shaped
        }
        EventKind::TurnActivity => {
            let chars = payload
                .get("chars")
                .and_then(Value::as_u64)
                .unwrap_or_else(|| {
                    chars_of(payload, "name")
                        + chars_of(payload, "detail")
                        + chars_of(payload, "output")
                });
            let mut shaped = only(payload, &["kind", "index", "category"]);
            shaped.insert("chars".into(), Value::from(chars));
            for key in ["name", "detail", "output"] {
                shaped.insert(key.into(), empty());
            }
            shaped
        }
        EventKind::TurnCompleted => only(
            payload,
            &["turn", "role", "usage", "started_at", "finished_at"],
        ),
        EventKind::JudgeDecided => {
            let mut shaped = only(payload, &["turn", "judge", "kind", "decision"]);
            shaped.insert("reason".into(), empty());
            shaped
        }
        EventKind::TurnInterrupted => {
            let mut shaped = only(
                payload,
                &[
                    "member",
                    "delivered",
                    "input_bytes",
                    "outcome",
                    "offer",
                    "accepted",
                    "party",
                ],
            );
            if payload.contains_key("reason") {
                shaped.insert("reason".into(), empty());
            }
            shaped
        }
        EventKind::NoteAdmitted => {
            only(payload, &["member", "addressee", "offer", "scheduled_note"])
        }
        EventKind::NoteWithdrawn => {
            // Why a note was withdrawn is one of four words; held to a token so
            // nothing else can ride the field.
            let mut shaped = only(payload, &["member", "offer", "scheduled_note"]);
            if let Some(reason) = payload.get("reason").and_then(Value::as_str) {
                shaped.insert("reason".into(), Value::String(token(reason)));
            }
            shaped
        }

        EventKind::CronFired => only(payload, &["scheduled_note", "undelivered"]),
        EventKind::CronReset => only(payload, &["scheduled_note", "cause"]),
        EventKind::FallbackAdvanced => {
            let mut shaped = only(payload, &["identity", "role", "turn"]);
            shaped.insert(
                "reason".into(),
                Value::String(token(
                    payload.get("reason").and_then(Value::as_str).unwrap_or(""),
                )),
            );
            shaped
        }
        EventKind::OneharnessSession => {
            // The history's id names it inside the domain; where it is filed
            // locates the store, and its size is the store's to say.
            artifacts.retain(|artifact| {
                artifact.kind == crate::event::ONEHARNESS_SESSION_ARTIFACT
                    && is_reference(&artifact.id)
                    && payload.get("history_id").and_then(Value::as_str) == Some(&artifact.id)
            });
            for artifact in &mut artifacts {
                artifact.bytes = 0;
            }
            only(payload, &["role", "turn", "identity", "history_id"])
        }
        // A view's `label` and `command` are not taken from the payload at all:
        // they are the graph document's own words, and [`declared_view`] puts
        // back the ones the member's graph declares.
        EventKind::PreTurnContext => only(payload, &["outcome", "bytes", "truncated"]),
        EventKind::MemberDied => {
            let mut shaped = only(payload, &["rule", "cause", "exit_code", "disposition"]);
            shaped.insert("detail".into(), empty());
            if let Some(Value::Array(candidates)) = payload.get("candidates") {
                let kept: Vec<Value> = candidates
                    .iter()
                    .map(|candidate| {
                        // Each held to what a classification can be, as every
                        // kept field is: an identity or a kind, or nothing.
                        let kept =
                            |key: &str| candidate.get(key).and_then(held).filter(Value::is_string);
                        serde_json::json!({
                            // An identity is text or it is nothing: an empty
                            // one keeps the entry a candidate's, so the death
                            // still reads back as one.
                            "identity": kept("identity").unwrap_or_else(empty),
                            "failure_kind": kept("failure_kind").unwrap_or(Value::Null),
                            "detail": "",
                        })
                    })
                    .collect();
                shaped.insert("candidates".into(), Value::Array(kept));
            }
            shaped
        }
        EventKind::MemberSettled => {
            // The one artifact a settle carries is its report's reference.
            artifacts.retain(|artifact| artifact.kind == "report" && is_reference(&artifact.id));
            // Each verdict keeps its kind and value; a criterion and a reason
            // are the conversation's own words.
            let mut shaped = only(payload, &["completed", "bar_fingerprint"]);
            // The reference naming the full report: kept when it is one in
            // oneharness's own grammar, `<domain>:<kind>/<id>`, and not otherwise.
            if let Some(kept) = payload
                .get("sealed_report")
                .and_then(Value::as_str)
                .filter(|kept| kept.parse::<SealedRef>().is_ok())
            {
                shaped.insert("sealed_report".into(), Value::String(kept.to_string()));
            }
            let verdicts: Vec<Value> = payload
                .get("verdict")
                .and_then(Value::as_array)
                .map(|verdicts| verdicts.iter().map(outward_verdict).collect())
                .unwrap_or_default();
            shaped.insert("verdict".into(), Value::Array(verdicts));
            shaped.insert(
                "completion_reason".into(),
                match payload.get("completion_reason").and_then(Value::as_str) {
                    Some(reason) => Value::String(token(reason)),
                    None => Value::Null,
                },
            );
            shaped
        }
        EventKind::ConversationContinued => only(
            payload,
            &[
                "member",
                "from_run",
                "status",
                "context_tokens",
                "context_tokens_after",
            ],
        ),
        // llmlint: ignore-block[changed_behavior_has_e2e] no sealed member
        // publishes this kind, so there is no journey to drive: onejudge
        // configures no idle compaction for a sealed plan (`docs/sealed.md`,
        // "What a sealed conversation does not do"), so `Plan::idle_compaction`
        // answers none and the hold never compacts. The arm exists because this
        // match is exhaustive over every kind on purpose, and what it decides
        // is the safe direction if onejudge ever compacts a sealed side: the
        // session's name and the reason are withheld. Held, with every other
        // kind, by `tests::no_kind_carries_prose_out_of_a_domain`.
        EventKind::ConversationCompacted => only(
            payload,
            &[
                "member",
                "side",
                "judge",
                "status",
                "context_tokens",
                "context_tokens_after",
            ],
        ),
        // llmlint: ignore-end[changed_behavior_has_e2e]
        EventKind::JudgeVerdict => {
            let mut shaped = only(payload, &["member", "bar_fingerprint"]);
            // The verdict is one of three words; held to a token so nothing
            // else can ride the field.
            if let Some(verdict) = payload.get("verdict").and_then(Value::as_str) {
                shaped.insert("verdict".into(), Value::String(token(verdict)));
            }
            let findings: Vec<Value> = payload
                .get("findings")
                .and_then(Value::as_array)
                .map(|findings| {
                    findings
                        .iter()
                        .map(|finding| {
                            // Who found what, by its classification; the words
                            // of a finding are empty, and nothing else it
                            // carried is kept.
                            let mut kept = finding
                                .as_object()
                                .map(|written| {
                                    only(written, &["source", "judge", "kind", "decision"])
                                })
                                .unwrap_or_default();
                            for words in ["criterion", "reason", "text"] {
                                if finding.get(words).is_some() {
                                    kept.insert(words.into(), empty());
                                }
                            }
                            Value::Object(kept)
                        })
                        .collect()
                })
                .unwrap_or_default();
            shaped.insert("findings".into(), Value::Array(findings));
            shaped.insert("reason".into(), Value::Null);
            shaped
        }
    };
    // An artifact reference is published by two kinds and no other, each held
    // to its own shape above: anything else riding a sealed envelope is
    // nothing this build put there.
    if !matches!(
        kind,
        EventKind::GraphStarted
            | EventKind::GraphSettled
            | EventKind::OneharnessSession
            | EventKind::MemberSettled
    ) {
        artifacts.clear();
    }
    if !matches!(kind, EventKind::GraphStarted | EventKind::GraphSettled) {
        shaped.insert("domain".into(), Value::String(domain.to_string()));
    }
    (shaped, artifacts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acme() -> DomainName {
        DomainName::try_from("acme".to_string()).expect("a domain name")
    }

    fn map(value: Value) -> Map<String, Value> {
        value.as_object().cloned().expect("a mapping")
    }

    /// Every kind's outward payload is held to the rule at once: a planted
    /// string in every text field of every kind survives nowhere, and the
    /// classification beside it does.
    #[test]
    fn no_kind_carries_prose_out_of_a_domain() {
        const PLANTED: &str = "qzplanted words under /qzroot/live";
        for kind in EventKind::ALL {
            let payload = map(serde_json::json!({
                "instruction": PLANTED, "text": PLANTED, "detail": PLANTED, "output": PLANTED,
                "name": PLANTED, "reason": PLANTED, "stderr_tail": PLANTED,
                "report_path": PLANTED, "config": PLANTED, "worktree": PLANTED,
                "history_dir": PLANTED, "history_project": PLANTED, "history_session": PLANTED,
                "session_id": PLANTED, "session": PLANTED, "tool_call_id": PLANTED,
                "transcript": {"history_dir": PLANTED},
                "completion_reason": PLANTED,
                "verdict": [{"criterion": PLANTED, "kind": "boolean",
                             "verdict": {"value": true, "reason": PLANTED}}],
                "candidates": [{"identity": "claude-code:cleared", "failure_kind": "auth",
                                "detail": PLANTED}],
                "findings": [{"source": "judge", "judge": "reviewer", "reason": PLANTED,
                              "text": PLANTED}],
                "kind": "tool_call", "index": 3, "turn": 2, "role": "assistant",
                "rule": "provider-failure", "cause": "auth", "exit_code": 7,
                "outcome": "failed", "bytes": 12, "label": "queue",
            }));
            let (shaped, _) = outward(&acme(), kind, &payload, Vec::new());
            let rendered = Value::Object(shaped.clone()).to_string();
            if matches!(kind, EventKind::GraphStarted | EventKind::GraphSettled) {
                // The graph's own two events are no member's, and carry nothing
                // a member said.
                assert!(shaped.get("domain").is_none(), "{kind:?}");
                continue;
            }
            assert!(
                !rendered.contains("qzplanted"),
                "{kind:?} kept prose: {rendered}"
            );
            assert!(
                !rendered.contains("qzroot"),
                "{kind:?} kept a path: {rendered}"
            );
            assert_eq!(shaped["domain"], "acme", "{kind:?}");
        }
    }

    #[test]
    fn an_activity_keeps_its_kind_category_and_count_and_no_content() {
        let payload = map(serde_json::json!({
            "kind": "tool_call", "name": "Bash", "detail": "just check", "output": "ok",
            "tool_call_id": "t1", "index": 4, "category": "shell", "chars": 21,
        }));
        let (shaped, _) = outward(&acme(), EventKind::TurnActivity, &payload, Vec::new());
        assert_eq!(
            Value::Object(shaped),
            serde_json::json!({
                "kind": "tool_call", "index": 4, "category": "shell", "chars": 21,
                "name": "", "detail": "", "output": "", "domain": "acme",
            })
        );
        // An event nobody counted is counted here, over the text it carried.
        let uncounted = map(serde_json::json!({"kind": "message", "output": "héllo", "index": 0}));
        let (shaped, _) = outward(&acme(), EventKind::TurnActivity, &uncounted, Vec::new());
        assert_eq!(shaped["chars"], 5);
    }

    #[test]
    fn a_death_keeps_its_classification_and_each_candidates_identity_and_kind() {
        let payload = map(serde_json::json!({
            "rule": "provider-failure", "cause": "fallback_chain_exhausted",
            "detail": "claude-code [auth]", "exit_code": 1, "stderr_tail": "words",
            "candidates": [{"identity": "claude-code:cleared", "failure_kind": "auth",
                            "detail": "not logged in"}],
        }));
        let (shaped, _) = outward(&acme(), EventKind::MemberDied, &payload, Vec::new());
        assert_eq!(
            Value::Object(shaped),
            serde_json::json!({
                "rule": "provider-failure", "cause": "fallback_chain_exhausted",
                "exit_code": 1, "detail": "",
                "candidates": [{"identity": "claude-code:cleared", "failure_kind": "auth",
                                "detail": ""}],
                "domain": "acme",
            })
        );
    }

    #[test]
    fn a_settle_keeps_its_outcome_and_names_the_stored_report() {
        let payload = map(serde_json::json!({
            "completed": true, "completion_reason": "completed",
            "verdict": [{"criterion": "", "kind": "boolean",
                         "verdict": {"value": true, "reason": ""}}],
            "report_path": "/state/report.json", "sealed_report": "acme:onejudge/r1",
        }));
        let (shaped, _) = outward(&acme(), EventKind::MemberSettled, &payload, Vec::new());
        assert!(shaped.get("report_path").is_none());
        assert_eq!(shaped["sealed_report"], "acme:onejudge/r1");
        assert_eq!(shaped["completion_reason"], "completed");
        assert_eq!(shaped["verdict"][0]["verdict"]["value"], true);
    }

    #[test]
    fn a_verdict_and_an_artifact_leave_as_the_shape_named_for_them_and_nothing_more() {
        let artifact = |id: &str, kind: &str| Artifact {
            id: id.into(),
            kind: kind.into(),
            bytes: 9,
        };
        let payload = map(serde_json::json!({
            "completed": true,
            "verdict": [{
                "criterion": "words", "kind": "boolean", "smuggled": "qzplanted",
                "verdict": {"value": true, "reason": "words", "extra": "qzplanted",
                            "usage": {"input_tokens": 3, "note": "qzplanted"}},
            }],
        }));
        let (shaped, artifacts) = outward(
            &acme(),
            EventKind::MemberSettled,
            &payload,
            vec![
                artifact("report-run-1", "report"),
                artifact("qzplanted words", "report"),
                artifact("report-run-1", "other"),
            ],
        );
        assert_eq!(
            shaped["verdict"],
            serde_json::json!([{
                "criterion": "", "kind": "boolean",
                "verdict": {"value": true, "reason": "", "usage": {"input_tokens": 3}},
            }])
        );
        assert_eq!(artifacts.len(), 1);
        assert_eq!(artifacts[0].id, "report-run-1");

        // A session's artifact is the history it names, with no size; one
        // naming anything else, and any artifact on another kind, is dropped.
        let session = map(serde_json::json!({"history_id": "h1", "role": "agent", "turn": 1}));
        let (_, artifacts) = outward(
            &acme(),
            EventKind::OneharnessSession,
            &session,
            vec![
                artifact("h1", crate::event::ONEHARNESS_SESSION_ARTIFACT),
                artifact("elsewhere", crate::event::ONEHARNESS_SESSION_ARTIFACT),
            ],
        );
        assert_eq!(artifacts.len(), 1);
        assert_eq!((artifacts[0].id.as_str(), artifacts[0].bytes), ("h1", 0));
        let (_, artifacts) = outward(
            &acme(),
            EventKind::TurnStarted,
            &session,
            vec![artifact("h1", "report")],
        );
        assert!(artifacts.is_empty());
    }

    /// A kept field is kept only as what a classification can be: a field
    /// named on the list but holding prose, a list or a mapping is withheld.
    #[test]
    fn a_kept_field_holding_anything_but_a_classification_is_withheld() {
        let payload = map(serde_json::json!({
            "kind": "tool_call", "index": 0,
            "category": {"smuggled": "qzplanted words"},
        }));
        let (shaped, _) = outward(&acme(), EventKind::TurnActivity, &payload, Vec::new());
        assert!(shaped.get("category").is_none(), "{shaped:?}");
        // Nor is anything that could be a location, however short.
        let located = map(serde_json::json!({
            "role": "/qzroot/live", "turn": 1, "identity": "C:\\qzroot", "history_id": "h1",
        }));
        let (shaped, _) = outward(&acme(), EventKind::OneharnessSession, &located, Vec::new());
        assert!(shaped.get("role").is_none() && shaped.get("identity").is_none());
        let settled = map(serde_json::json!({"completed": true, "sealed_report": "/qzroot/x"}));
        let (shaped, _) = outward(&acme(), EventKind::MemberSettled, &settled, Vec::new());
        assert!(shaped.get("sealed_report").is_none(), "{shaped:?}");
        let payload = map(serde_json::json!({
            "turn": 1, "role": "qzplanted words in a role", "started_at": ["a", "b"],
            "finished_at": "2026-12-08T00:00:00.000Z",
            "usage": {"input_tokens": 3, "note": "qzplanted words", "nested": {"a": 1}},
        }));
        let (shaped, _) = outward(&acme(), EventKind::TurnCompleted, &payload, Vec::new());
        assert_eq!(
            Value::Object(shaped),
            serde_json::json!({
                "turn": 1, "finished_at": "2026-12-08T00:00:00.000Z",
                "usage": {"input_tokens": 3}, "domain": "acme",
            })
        );
        // A view's label and argv are the graph's own words: never copied from
        // the payload, and put back from what the graph declares.
        let declared = vec![(
            "queue depth".to_string(),
            vec!["./views/queue depth".to_string(), "--json".to_string()],
        )];
        let payload = map(serde_json::json!({
            "label": "queue depth", "command": ["qzplanted", "words"],
            "outcome": "captured", "bytes": 12,
        }));
        let (mut shaped, _) = outward(&acme(), EventKind::PreTurnContext, &payload, Vec::new());
        assert!(shaped.get("label").is_none() && shaped.get("command").is_none());
        declared_view(&mut shaped, &payload, &declared);
        assert_eq!(shaped["label"], "queue depth");
        assert_eq!(
            shaped["command"],
            serde_json::json!(["./views/queue depth", "--json"])
        );
        let undeclared = map(serde_json::json!({"label": "qzplanted words", "outcome": "empty"}));
        let (mut shaped, _) = outward(&acme(), EventKind::PreTurnContext, &undeclared, Vec::new());
        declared_view(&mut shaped, &undeclared, &declared);
        assert!(shaped.get("label").is_none() && shaped.get("command").is_none());
        // And a candidate, a finding and a session's artifact keep nothing that
        // is not a classification.
        let died = map(serde_json::json!({
            "rule": "provider-failure", "cause": "auth",
            "candidates": [{"identity": {"a": "qzplanted words"}, "failure_kind": "qzplanted words"}],
        }));
        let (shaped, _) = outward(&acme(), EventKind::MemberDied, &died, Vec::new());
        assert_eq!(
            shaped["candidates"],
            serde_json::json!([{"identity": "", "failure_kind": null, "detail": ""}])
        );
        // Shaped that way, the death still reads back as one.
        let _: crate::event::MemberDied =
            serde_json::from_value(Value::Object(shaped)).expect("a death reads back");
        let judged = map(serde_json::json!({
            "member": "worker", "verdict": "fail",
            "findings": [{"source": "judge", "judge": "qzplanted words", "smuggled": "x",
                          "reason": "words", "text": "words"}],
        }));
        let (shaped, _) = outward(&acme(), EventKind::JudgeVerdict, &judged, Vec::new());
        assert_eq!(
            shaped["findings"],
            serde_json::json!([{"source": "judge", "reason": "", "text": ""}])
        );
        let session = map(serde_json::json!({"history_id": "a path/with words"}));
        let (_, artifacts) = outward(
            &acme(),
            EventKind::OneharnessSession,
            &session,
            vec![Artifact {
                id: "a path/with words".into(),
                kind: crate::event::ONEHARNESS_SESSION_ARTIFACT.into(),
                bytes: 1,
            }],
        );
        assert!(artifacts.is_empty());
    }

    #[test]
    fn a_reason_leaves_only_as_a_token() {
        assert_eq!(token("rate_limit"), "rate_limit");
        assert_eq!(token("turn-limit"), "turn-limit");
        assert_eq!(token("the model said no"), "unclassified");
        assert_eq!(token(""), "unclassified");
    }

    #[test]
    fn ids_are_distinct_and_one_safe_component() {
        let (a, b) = (unique_id("live"), unique_id("live"));
        assert_ne!(a, b);
        assert!(a
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'));
    }
}
