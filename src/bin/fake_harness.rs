//! `oneagentgraph-fake-harness` — a stand-in for a paid harness CLI.
//!
//! This is the **one** thing the e2e suite is allowed to fake, and it is faked
//! at oneharness's own designated seam: `ONEHARNESS_BIN_<ID>` names a binary,
//! and pointing it here replaces exactly the paid provider process. Real
//! `oneagentgraph` constructs the invocation, real `onejudge` runs the
//! conversation loop, real `oneharness` selects the identity, spawns this,
//! classifies its refusal, and falls through to the next candidate. Nothing
//! between them is stubbed.
//!
//! It speaks Claude Code's `stream-json` wire shape, because that is what
//! `oneharness run` asks a claude-code candidate for:
//!
//! ```jsonl
//! {"type":"system","subtype":"init","session_id":"…"}
//! {"type":"assistant","message":{"content":[{"type":"tool_use",…}]}}
//! {"type":"user","message":{"content":[{"type":"tool_result",…}]}}
//! {"type":"result","subtype":"success","result":"…","usage":{…}}
//! ```
//!
//! …unless the run asked for another one. oneharness picks the format per run
//! and parses this process's stdout under it, so the format on the argv is read
//! rather than assumed — see [`Shape`], which is what a structured-output run
//! (`--output-format json`, one document) needs.
//!
//! The turn is steered by sentinels in the prompt (which arrives on this
//! process's stdin, because from oneharness-core 0.31.0 that is how oneharness
//! hands every uncontrolled turn its prompt — see [`prompt_on_stdin`])
//! and by `FAKE_HARNESS_*` variables, so one binary covers every journey.
//!
//! Every sentinel carries the [`MARK`] prefix, and that is not decoration: a
//! prompt is the whole rendered system prompt, persona included, so a bare word
//! matches prose nobody meant it to. `hang` is a substring of `change`, which is
//! how a persona telling an agent to state a change's blast radius silently
//! parked every turn of the suite. [`steers`] is the only way this file asks the
//! question, so the prefix is applied by construction rather than remembered.
//!
//! | sentinel / variable | what this turn does |
//! | --- | --- |
//! | `fake:complete-now` | the agent finishes on its first turn |
//! | `fake:noisy-tool` | bury this turn's tool observation under kilobytes of startup chatter |
//! | `fake:bare-tool` | take a first tool whose trace exposes neither a call identity nor an observation |
//! | `fake:narrate` | say what it is doing around its tool call: a `thinking` block and a `text` block before the call, and a `text` block after its result — the agent's own reasoning and words on the stream, as oneharness normalizes them to `reasoning` and `message` events |
//! | `fake:no-tool` | take the turn having called no tool at all — the toolless half of a quiet exchange |
//! | `fake:answer-file=<path>` | answer with that file's contents — the document a structured-output run validates, or the text the *next* side is meant to read |
//! | `fake:project-skill=<name>` | answer with the body of `.claude/skills/<name>/SKILL.md` under the directory this process was started in — the project skill Claude Code discovers from its working directory, so a journey reads off the transcript *which* directory's skills reached the conversation |
//! | `fake:silent-reply` | take the turn, do the work, and report **no text** — a completed turn that said nothing, whose stdout is still full of wire framing |
//! | `fake:should-fail` | the agent never finishes, so the run hits its turn cap |
//! | `fake:activity-fallback=<path>` | refuse once after reasoning, remembered at the path |
//! | `fake:activity-hold=<path>` | pause after tool activity until the path exists |
//! | `fake:change-file=<path>` | *agent side only:* append a line to the file while this turn's tool call is open, once oneharness has taken its first snapshot of the directory |
//! | `fake:hold=<path>` | block until `<path>` exists — an observably in-flight turn |
//! | `fake:park` | *agent's controlled turn only:* do nothing until an interrupt arrives |
//! | `fake:entered=<path>` | write `<path>` the moment any turn begins |
//! | `fake:started=<path>` | *agent's controlled turn only:* write `<path>` the moment this turn begins |
//! | `fake:did-work=<path>` | *agent's controlled turn only:* append this turn's prompt once it finishes its work — never written by a turn an interrupt stopped |
//! | `fake:vanish-on-interrupt` | *controlled turn only:* acknowledge an interrupt and exit at once, with no terminal result — a turn that ended before its redirection could be written |
//! | `fake:crash-before-recovery` | crash every launch of the initial turn, then let a command judge's recovery turn run |
//! | `FAKE_HARNESS_FAIL_AFTER_MARKER` | let an `exec`-shaped provider run once, then crash later launches |
//! | `FAKE_HARNESS_FAIL_ONCE_MARKER` | crash an `exec`-shaped provider once, then allow later launches |
//! | `fake:hang` | never answer at all, for the watchdogs |
//! | `fake:work=<path>` | publish nothing and *consume CPU* until `<path>` exists, then take the turn |
//! | `fake:murmur=<path>` | consume **no** CPU and publish only the agent's own finished `text` items, one every [`MURMUR_EVERY`], until `<path>` exists, then take the turn |
//! | `fake:tick=<path>` | while hanging, append to `<path>` — a descendant's own proof it is still alive |
//! | `fake:spawn-ticker=<path>` | leave a **detached** ticker behind, which no cascade down the chain reaches |
//! | `fake:supervisor-hold=<path>` | *judge side only:* write `<path>.entered` as the supervisor's turn begins, then block until `<path>` exists or an interrupt arrives |
//! | `fake:next-turn=<path>` | *judge side only:* while `<path>` exists, continue the conversation with that file's contents as the next user turn, and consume it |
//! | `fake:unparseable` | *judge side only:* answer the supervisor in two lines of prose that are neither documented decision shape, every time it is asked |
//! | `fake:record-prompt=<path>` | append the exact prompt this side was given |
//! | `fake:record-supervisor-prompt=<path>` | *judge side only:* append the exact prompt the supervisor was given |
//! | `fake:record-cwd=<path>` | append the directory this process was started in |
//! | `fake:record-env=<path>` | append this process's selection-shaped environment |
//! | `fake:record-argv=<path>` | append the argv this side was spawned with |
//! | `fake:record-codex-turn=<path>` | *shared codex `app-server` only:* append one JSON line as the turn starts: the server's pid, the thread, and the request that opened it |
//! | `fake:codex-server-dies` | *shared codex `app-server` only:* exit once the turn has started |
//! | `FAKE_HARNESS_REFUSAL=quota` | a zero-work 429 the chain steps past |
//! | `FAKE_HARNESS_REFUSAL=auth` | an unauthenticated refusal, on stderr alone |
//! | `FAKE_HARNESS_REFUSAL=rate_limit` | the refusal a chain does **not** step past |
//! | `FAKE_HARNESS_REFUSAL=server_overloaded` | Codex reports a zero-work capacity refusal the chain steps past |
//! | `FAKE_HARNESS_DECLARED_REJECTION=rate_limit` | a turn that ran, answered and was billed, declaring the provider's 429 in the same terminal record and exiting 0 — so its record reads `status: ok`, `exit_code: 0`, billed usage |
//! | `FAKE_HARNESS_CRASH=<code>` | exit that code having published nothing |
//! | `FAKE_HARNESS_SERVED_MODEL=<model>` | *codex `app-server` only:* name that model as the one the thread runs under, whatever `thread/start` asked for — the refusal oneharness answers before a token is spent |
//! | `FAKE_HARNESS_ATTEMPT_LOG=<path>` | append a line per launch, so a journey can count starts |
//! | `FAKE_HARNESS_UNAVAILABLE_ATTEMPTS=<n>` | the first `n` launches fail before the turn, the rest run |
//! | `FAKE_HARNESS_IGNORE_TERM=1` | refuse `SIGTERM`, so only a `SIGKILL` stops this turn |
//! | `FAKE_HARNESS_FILE_CONVERSATIONS=1` | file conversations by directory under `CLAUDE_CONFIG_DIR`, as Claude Code does — see [`Conversation`] |
//! | `FAKE_HARNESS_CONTEXT_TOKENS=<n>\|none` | the context size each filed turn records (default [`DEFAULT_CONTEXT_TOKENS`]); `none` records no usage |
//! | `FAKE_HARNESS_COMPACT=fail` | refuse a `/compact`, reporting a failed compaction |
//! | `FAKE_HARNESS_COMPACT_HOLD=<path>` | write `<path>.entered` as a `/compact` begins, then block until `<path>` exists — a compaction observably in flight |
//! | `FAKE_HARNESS_CONVERSATION_LOG=<path>` | append one JSON line per filed turn and compaction: whose, which side, the token resumed and the token it ran under |
//! | `FAKE_HARNESS_ACCOUNT=api-key\|subscription` | answer the billing handshake a **sealed** turn opens with, as that kind of account — see below |
//! | `FAKE_HARNESS_CANARY=<token>` | carry `<token>-<site>` in everything this process says: its stderr, a refusal's words, the tool call's input, the tool's output, its reply, and — on the judge side — its reason, its verdict and its assessment |
//! | `FAKE_HARNESS_WHO=<name>` | the name a filed turn's log line carries — set in a member's oneharness `[env]` so two members' turns read apart |
//!
//! The one marked *codex `app-server` only* answers on a third wire shape. A
//! controlled codex turn is not `codex exec` at all: oneharness spawns
//! `<bin> app-server` and drives the thread over its JSON-RPC stdio protocol —
//! `initialize`, `thread/start`, `turn/start` — so a chain whose codex candidate
//! is reached on a controlled turn reaches this process with `app-server` as its
//! whole argv. [`app_server`] answers that handshake, and its `thread/start`
//! response names the model the thread runs under: the one requested unless
//! `FAKE_HARNESS_SERVED_MODEL` names another, which is codex 0.153 moving its
//! default from under a `[harness.codex].model` pin — the defect oneharness-core
//! 0.13.0 refuses as `model_mismatch` and a chain steps past as
//! `model-mismatch`. It takes no turn: a `turn/start` is answered with a JSON-RPC
//! error naming this limit, so a journey that lands a codex candidate here with
//! a matching model fails at that request rather than wedging on a turn nobody
//! will complete. `app-server --listen unix://…`, the shared server oneharness
//! starts unless a config says `per-dispatch`, does take turns:
//! `support/codex_app_server.rs`.
//!
//! The four marked *judge side only* are the mirror of that, and they exist for
//! the mirror reason: a journey about the **judge's** turn needs one it can
//! observe, release or steer, and every other lever here is either the agent's or fires
//! on both sides. Which side an invocation is comes from the prompt's own framing
//! ([`prompt_frames_the_supervisor`]), because there is no flag that says so.
//!
//! The three marked *agent's controlled turn only* answer nowhere else, and that
//! is load-bearing rather than tidy: a judge side's prompt embeds the
//! **transcript**, so every sentinel the operator's task carried arrives there a
//! second time. A `fake:did-work` that fired on it would report work the agent
//! never did, and a `fake:park` would stall the judge waiting for an interrupt
//! only the agent side can be sent. Both of those happened on the onejudge 0.7.0
//! bump, which asks for a controlled turn on **both** parties — see
//! [`agents_controlled_turn`], which is the one place that question is asked.
//!
//! **A sealed turn's billing handshake is answered** when
//! `FAKE_HARNESS_ACCOUNT` is set. Under a confidentiality domain that declares
//! its billing, oneharness sends Claude Code's `initialize` control request
//! before the prompt and starts the turn only on an account that satisfies the
//! domain. Set in a cleared variant's own `env`, this double answers it as that
//! account before anything else it does — a refusal included, because a billing
//! failure never falls through and a journey about a chain stepping past a
//! refusal needs the candidate to have been admitted first.
//!
//! Keep it deterministic and dependency-free beyond what the crate already
//! carries: it is spawned as a subprocess, many times per journey.
//!
//! # Why this is not `oneharness mock-harness`
//!
//! oneharness ships a deterministic responder for exactly this seam, and it is
//! the right thing to use the moment it can answer these journeys. Measured
//! against the `oneharness` the justfile's `oneharness-version` installs, it
//! cannot, and the blocker is one property rather than a list:
//!
//! **The `MOCK_*` contract fixes a response per process environment; a member
//! needs several from one binary.** Every side of every member reaches
//! `ONEHARNESS_BIN_CLAUDE_CODE`, and the graph's `env:` block is graph-wide, so
//! one `MOCK_STDOUT` is what all of them get. onejudge renders a distinct framing
//! per operation and requires a distinct *shape* back — a completion decision, a
//! simulated user turn, a boolean or numeric verdict — which is why [`answer`]
//! branches on the prompt. Driven for real, a two-party member on the responder
//! dies as `provider error (oneharness:supervisor): supervisor did not return a
//! JSON object; got: done` — the agent's answer handed to the judge. Nothing in
//! `MOCK_*` is conditioned on the prompt (`MOCK_FAIL_IF_MODEL` conditions on
//! argv; `MOCK_STDOUT_<n>` with `MOCK_ATTEMPT_FILE` conditions on a global,
//! non-atomic launch counter, so it would script this suite's *own* assumption
//! about onejudge's loop — the thing under test — and race between parallel
//! members).
//!
//! Two smaller findings, so nobody re-derives them:
//!
//! * **The bytes stay here either way.** `MOCK_STDOUT` *is* the response, supplied
//!   by the caller, so moving would relocate these documents into env-var string
//!   literals rather than delete them. What the responder owns is the process
//!   behaviour around them — streaming, the controlled turn, a native descendant.
//! * **Selection.** `run --mock-harness <ID>` is a flag on an invocation onejudge
//!   constructs, not this crate. The env route underneath it
//!   (`ONEHARNESS_INTERNAL_MOCK_HARNESS`) is checked before argv parsing, so
//!   setting it for the run turns the *outer* `oneharness run` into the responder
//!   as well — it works only through a wrapper that sets it for the child alone.
//!
//! What would close this: a prompt-conditional response in the `MOCK_*` contract
//! — a rules file mapping a prompt substring to the document to answer with, the
//! shape `oneharness mock --rules` already has for tool calls. That is an
//! upstream proposal, not a change to make from here.

// This binary's whole product IS its stdout and stderr: it stands in for a
// harness CLI, and a harness CLI answers on those two streams.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::io::{BufRead as _, Write as _};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use serde_json::{json, Value};

#[cfg(unix)]
#[path = "support/codex_app_server.rs"]
mod codex_app_server;

/// The exit code a refusing subscription leaves behind, captured from a real
/// one: the turn failed, so the record is `nonzero` with exit code 1.
const REFUSAL_EXIT: i32 = 1;

/// The ways this double can refuse a turn.
///
/// A closed set parsed once, because an unknown value is a journey asserting
/// against a turn it never configured — which passes for the wrong reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    /// An unauthenticated identity, which fails before the turn.
    Auth,
    /// A subscription out of quota, which answers having spent nothing.
    Quota,
    /// The same shape after billed work, which a chain does not step past.
    RateLimit,
    /// Codex serving capacity is temporarily exhausted before any work.
    ServerOverloaded,
}

/// A provider rejection the harness **declares in the terminal record of a turn
/// it ran**, answered, and was billed for — and still exits `0` on.
///
/// Its own closed set rather than a [`Refusal`], because the turn was not refused:
/// it happened, and somebody paid for it. oneharness used to read a declared
/// rejection out of a record that exited zero and write `status: ok`,
/// `exit_code: 0`, billed usage — *and* a `failure_kind`, which onejudge then
/// surfaced as the run's failure, leaving the classification and the record
/// beside it saying opposite things. That pair is what a dispatch was destroyed
/// over. `oneharness-core` 0.12.2 stopped classifying a completed billed turn as
/// a failure, so at the release the justfile pins the record this produces
/// carries no `failure_kind`: what it is now is the record of a turn that
/// completed and was billed, answered with prose — which, asked for a verdict,
/// is not the JSON the judge wanted. No refusal above can produce that record:
/// each of those leaves one agreeing with the reason it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeclaredRejection {
    /// The provider's 429, declared on a turn that had already been billed.
    RateLimit,
}

/// A validated request to fail `exec`-shaped launches after the first one.
struct FailAfter {
    marker: std::path::PathBuf,
}

/// A validated request to fail an `exec`-shaped launch only once.
struct FailOnce {
    marker: std::path::PathBuf,
}

impl FailOnce {
    fn from_env() -> Result<Option<Self>, ()> {
        let marker = std::env::var("FAKE_HARNESS_FAIL_ONCE_MARKER").ok();
        marker.map_or(Ok(None), |named| {
            named_path(&named, "FAKE_HARNESS_FAIL_ONCE_MARKER")
                .map(|marker| Some(Self { marker }))
                .ok_or(())
        })
    }
}

impl FailAfter {
    fn from_env() -> Result<Option<Self>, ()> {
        let marker = std::env::var("FAKE_HARNESS_FAIL_AFTER_MARKER").ok();
        marker.map_or(Ok(None), |named| {
            named_path(&named, "FAKE_HARNESS_FAIL_AFTER_MARKER")
                .map(|marker| Some(Self { marker }))
                .ok_or(())
        })
    }
}

impl Refusal {
    /// The refusal a value asks for: `Some(None)` for no refusal at all, and
    /// `None` for a value this double cannot read.
    fn parse(requested: &str) -> Option<Option<Self>> {
        match requested {
            "" => Some(None),
            "auth" => Some(Some(Refusal::Auth)),
            "quota" => Some(Some(Refusal::Quota)),
            "rate_limit" => Some(Some(Refusal::RateLimit)),
            "server_overloaded" => Some(Some(Refusal::ServerOverloaded)),
            _ => None,
        }
    }
}

impl DeclaredRejection {
    /// The rejection a value asks for, on the same terms [`Refusal::parse`] reads
    /// its own: `Some(None)` for none at all, and `None` for a value this double
    /// cannot read.
    fn parse(requested: &str) -> Option<Option<Self>> {
        match requested {
            "" => Some(None),
            "rate_limit" => Some(Some(DeclaredRejection::RateLimit)),
            _ => None,
        }
    }
}

/// The prefix every steering sentinel carries.
///
/// A prompt is the whole rendered system prompt plus the task, so an unprefixed
/// word matches prose. This one appears in no persona and no report.
const MARK: &str = "fake:";

/// Whether `prompt` carries `sentinel`, which is asked only ever through here.
///
/// One function rather than a `contains` per site, so the prefix is applied by
/// construction: a sentinel added later cannot arrive unprefixed by being read
/// the way the two dispositions below once were.
fn steers(prompt: &str, sentinel: &str) -> bool {
    prompt.contains(&format!("{MARK}{sentinel}"))
}

/// The stable phrase onejudge opens its supervisor prompt with, and the only
/// tell this double has for which side it is being asked as.
///
/// Its shape is the one `onejudge`'s own `SESSION_UNSUPPORTED_MARKER` and
/// `CONTROL_REFUSED_MARKERS` have, for the same reason: an upstream message this
/// process has to recognise and cannot be handed structurally. There is no flag
/// — onejudge passes the agent side and the judge side the same argv shape and
/// distinguishes them only by what it renders — so a rename upstream turns every
/// judge-shaped answer below into an agent-shaped one. That is a loud failure
/// rather than a quiet one: `tests/e2e/dispatch.rs` drives real two-party
/// conversations that cannot complete if the judge side stops answering in the
/// judge's shape.
const SUPERVISOR_PROMPT_MARKER: &str = "completion supervisor";

/// Whether this prompt carries the supervisor's framing — which is what the
/// answers and the hold below branch on.
///
/// Named for what it reads rather than for what it concludes: it inspects prose,
/// so a *task* quoting [`SUPERVISOR_PROMPT_MARKER`] would steer an agent-side
/// turn down the judge's branch. That is a journey writing its own task badly
/// rather than untrusted input — every prompt this double ever sees is composed
/// by onejudge from a task the suite itself wrote — and it is why the phrase is
/// distinctive prose rather than a bare word, on exactly the terms [`MARK`]
/// records for the sentinels.
///
/// One definition, used by both the hold in [`turn`] and the answer in
/// [`answer`], so a journey that holds the supervisor's turn is holding the same
/// turn it then reads an answer off.
fn prompt_frames_the_supervisor(prompt: &str) -> bool {
    prompt.contains(SUPERVISOR_PROMPT_MARKER)
}

/// Whether this is the **agent's** controlled turn, which is what the three
/// sentinels marked *agent's controlled turn only* answer on.
///
/// Having a control channel used to be the whole test, because `oneharness run
/// --control` was asked for on the agent side alone. onejudge 0.7.0 asks for it
/// on **both** parties — that is what lets a note reach a live supervisor turn —
/// so a controlled turn is no longer by itself an agent turn, and the prompt's
/// framing is what tells them apart.
///
/// Getting this wrong is not subtle, and it is the failure the table's note
/// predicted before it happened: a judge side's prompt embeds the transcript, so
/// every sentinel the operator's task carried arrives there a second time. On the
/// 0.7.0 bump `fake:did-work` began firing on the judge side and reported work
/// the agent never did, and `fake:park` stalled the judge for its whole
/// [`PARK_FOR`] bound waiting for an interrupt only the agent side is ever sent.
/// Two interrupt journeys failed that way, on an `interrupt` whose own behaviour
/// had not changed at all.
fn agents_controlled_turn(prompt: &str, interrupted: Option<&AtomicBool>) -> bool {
    interrupted.is_some() && !prompt_frames_the_supervisor(prompt)
}

/// `<token>-<site>` with a leading space when `FAKE_HARNESS_CANARY` names a
/// token, and nothing otherwise — so every string this double says can carry a
/// mark a journey searches every outward surface for, and says exactly what it
/// always did when no journey asked.
fn canary(site: &str) -> String {
    match std::env::var("FAKE_HARNESS_CANARY") {
        Ok(token) if !token.is_empty() => format!(" {token}-{site}"),
        _ => String::new(),
    }
}

/// The first line of stdin when it was read ahead of the turn and was not the
/// billing handshake: the turn's own first frame, which [`control_stream`]
/// takes before it reads on.
static READ_AHEAD: OnceLock<String> = OnceLock::new();

/// The account a launch was told it is, for a sealed turn's billing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Account {
    /// An API key: what an `api-key` domain admits.
    ApiKey,
    /// A subscription login: what an `api-key` domain refuses.
    Subscription,
}

impl Account {
    /// What `FAKE_HARNESS_ACCOUNT` names: nothing when it is unset, and a
    /// refusal for a value that is neither account, text or not — a journey
    /// that misspelled one must not be handed a handshake it did not ask for.
    fn from_env() -> Result<Option<Self>, String> {
        match std::env::var("FAKE_HARNESS_ACCOUNT") {
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(std::env::VarError::NotUnicode(raw)) => Err(format!(
                "FAKE_HARNESS_ACCOUNT must be api-key or subscription, got {raw:?}"
            )),
            Ok(named) => match named.as_str() {
                "api-key" => Ok(Some(Self::ApiKey)),
                "subscription" => Ok(Some(Self::Subscription)),
                other => Err(format!(
                    "FAKE_HARNESS_ACCOUNT must be api-key or subscription, got {other:?}"
                )),
            },
        }
    }

    /// Where Claude Code says this account's key came from.
    fn key_source(self) -> &'static str {
        match self {
            Self::ApiKey => "ANTHROPIC_API_KEY",
            Self::Subscription => "none",
        }
    }

    /// The account as Claude Code's `initialize` response names it.
    fn described(self) -> Value {
        match self {
            Self::ApiKey => json!({
                "apiKeySource": self.key_source(), "apiProvider": "firstParty",
                "tokenSource": "none",
            }),
            Self::Subscription => json!({
                "apiKeySource": self.key_source(), "apiProvider": "firstParty",
                "tokenSource": "claude.ai",
            }),
        }
    }
}

/// The account this launch was told it is, read once in `main`.
static ACCOUNT: OnceLock<Option<Account>> = OnceLock::new();

/// Answer the billing handshake a sealed turn opens with, when this launch was
/// told which account it is — see the module docs.
fn answer_billing_handshake(argv: &[String], account: Option<Account>) {
    let Some(account) = account else {
        return;
    };
    if !controlled(argv) {
        return;
    }
    let mut first = String::new();
    if std::io::BufRead::read_line(&mut std::io::stdin().lock(), &mut first).is_err() {
        return;
    }
    let request = serde_json::from_str::<Value>(&first).unwrap_or_default();
    if request["type"] != "control_request" || request["request"]["subtype"] != "initialize" {
        let _ = READ_AHEAD.set(first);
        return;
    }
    emit(&json!({
        "type": "control_response",
        "response": {
            "request_id": request["request_id"],
            "subtype": "success",
            "response": {"account": account.described()},
        },
    }));
}

/// The Claude Code release this double answers `--version` as: one past the
/// 2.1.314 oneharness-core holds a sealed turn's harness to.
const CLAUDE_CODE_VERSION: &str = "2.1.337";

fn main() -> std::process::ExitCode {
    // `args_os`/`vars_os` rather than the Unicode-only iterators: both panic on
    // input this process did not choose, and a double that panics reports itself
    // as a crashed provider — a journey failing for a reason that is not the one
    // under test. Anything that is not text is dropped, which is what every
    // reader below expects.
    let argv: Vec<String> = std::env::args_os()
        .skip(1)
        .filter_map(|arg| arg.into_string().ok())
        .collect();
    // The version probe oneharness-core 0.40.0 makes before a sealed Claude Code
    // turn, which it runs only on a release whose sandbox it can hold the turn
    // in. Answered in the real CLI's own spelling, with a release past that
    // floor, and before anything a turn reads.
    if argv == ["--version"] {
        println!("{CLAUDE_CODE_VERSION} (Claude Code)");
        return std::process::ExitCode::SUCCESS;
    }
    // Claude Code's `/compact` is a launch of its own — `-p /compact --resume
    // <token> --fork-session` — and no turn: it answers before any sentinel or
    // refusal a turn reads.
    if argv.iter().any(|arg| arg == "--fork-session") {
        return compact(&argv);
    }
    let account = match Account::from_env() {
        Ok(account) => account,
        Err(why) => {
            eprintln!("fake-harness: {why}");
            return exit(2);
        }
    };
    let _ = ACCOUNT.set(account);
    answer_billing_handshake(&argv, account);
    let said = canary("stderr");
    if !said.is_empty() {
        eprintln!("fake-harness:{said}");
    }
    match Conversation::open(&argv) {
        Ok(conversation) => {
            let _ = CONVERSATION.set(conversation);
        }
        Err(err) => {
            eprintln!("fake-harness: {err}");
            return exit(2);
        }
    }
    // The turn arrives in two halves and both matter: the task is the `-p`
    // prompt, and the merged base-plus-persona instructions are the
    // `--append-system-prompt` claude-code takes a system prompt on. A double
    // that read only the first would report the agent side as having been given
    // no role at all.
    //
    // A **controlled** turn is the exception: `oneharness run --control` selects
    // claude-code's streamed input protocol, so there is no `-p` positional at
    // all — the prompt is the first frame on this process's stdin, and stdin
    // stays open so an `oneharness interrupt` can abort the turn through it.
    //
    // An uncontrolled turn's prompt is never on the argv: oneharness-core 0.31.0
    // pipes it to stdin and closes it, with claude-code's system prompt in the
    // file `--append-system-prompt-file` names. The argv spellings are still read
    // so a double launched by hand keeps working.
    let system = flag(&argv, "--append-system-prompt")
        .or_else(|| flag(&argv, "--system"))
        .or_else(|| {
            flag(&argv, "--append-system-prompt-file")
                .and_then(|path| std::fs::read_to_string(path).ok())
        })
        .unwrap_or_default();
    let task = if controlled(&argv) {
        String::new()
    } else if prompt_on_stdin(&argv) {
        let mut piped = String::new();
        let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut piped);
        piped
    } else {
        flag(&argv, "-p")
            .or_else(|| flag(&argv, "--prompt"))
            .unwrap_or_default()
    };
    let prompt = format!("{system}\n{task}");

    // A controlled turn has none of the task yet — it arrives on stdin — so its
    // recordings are made per turn, in [`turn`], against the prompt that turn was
    // really given. Doing both would record the same launch twice.
    if !controlled(&argv) {
        recordings(&prompt, &argv);
    }

    // Before anything that could block: a turn asked to refuse `SIGTERM` has to
    // be refusing it by the time a journey can reach it.
    ignore_term();

    // Likewise before the turn blocks, because the whole point of this one is
    // that it is already running when the supervisor decides to end the tree.
    if let Some(path) = sentinel_path(&prompt, "spawn-ticker") {
        spawn_ticker(&path);
    }

    // Before every refusal branch, because what a journey counts here is
    // *launches*: a smoke that relaunches a failed start is asserting on the
    // attempts that failed as much as on the one that worked.
    if let Some(exit_code) = unavailable_launch() {
        return exit_code;
    }

    let fail_after = match FailAfter::from_env() {
        Ok(control) => control,
        Err(()) => return exit(2),
    };
    if let Some(control) = fail_after {
        if argv.iter().any(|arg| arg == "exec") {
            if control.marker.exists() {
                eprintln!("fake-harness: later launch for codex failed");
                return exit(1);
            }
            if std::fs::write(&control.marker, "first launch completed").is_err() {
                eprintln!(
                    "fake-harness: cannot write fail-after marker {}",
                    control.marker.display()
                );
                return exit(2);
            }
        }
    }
    let fail_once = match FailOnce::from_env() {
        Ok(control) => control,
        Err(()) => return exit(2),
    };
    if let Some(control) = fail_once {
        if argv.iter().any(|arg| arg == "exec")
            && std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&control.marker)
                .is_ok()
        {
            eprintln!("fake-harness: first launch for codex failed");
            return exit(1);
        }
    }

    // These two variables are how a journey steers this double, and a value it
    // cannot read is a journey asserting against a turn it never configured —
    // which passes for the wrong reason. Refuse loudly instead.
    if let Ok(requested) = std::env::var("FAKE_HARNESS_CRASH") {
        let Ok(code) = requested.parse::<i32>() else {
            eprintln!("fake-harness: FAKE_HARNESS_CRASH must be an exit code, got {requested:?}");
            return exit(2);
        };
        eprintln!("fake-harness: exiting {code} having published nothing");
        return exit(code);
    }
    let requested = std::env::var("FAKE_HARNESS_REFUSAL").unwrap_or_default();
    let Some(refusal) = Refusal::parse(&requested) else {
        eprintln!(
            "fake-harness: FAKE_HARNESS_REFUSAL must be auth, quota, rate_limit, or \
             server_overloaded, got \
             {requested:?}"
        );
        return exit(2);
    };
    match refusal {
        // An unauthenticated identity never gets far enough to answer: it fails
        // before the turn and says so on stderr alone. oneharness classifies
        // that as `auth`, which is a classification a chain steps past.
        Some(Refusal::Auth) => {
            eprintln!("401 Unauthorized: no credentials{}", canary("failure"));
            return exit(REFUSAL_EXIT);
        }
        // A subscription that is out of quota does not say so plainly: it
        // answers with a terminal record that reads as a success and declares
        // the rejection only through `terminal_reason` and an embedded
        // `api_error_status`, having spent nothing. The accounting is what
        // oneharness classifies on, which is why every counter here is zero.
        Some(Refusal::Quota) => {
            emit(&json!({
                "type": "result", "subtype": "success", "terminal_reason": "api_error",
                "api_error_status": 429, "result": "",
                "usage": {"input_tokens": 0, "output_tokens": 0}, "total_cost_usd": 0.0,
                "modelUsage": {},
            }));
            return exit(REFUSAL_EXIT);
        }
        // The same 429 shape *after* billed work. oneharness stops a chain on
        // one, because that record carries work the provider already charged
        // for — which is what `smoke` refuses to excuse as a fall-through.
        Some(Refusal::RateLimit) => {
            emit(&json!({
                "type": "result", "subtype": "success", "terminal_reason": "rate_limit",
                "api_error_status": 429, "result": "",
                "usage": {"input_tokens": 900, "output_tokens": 120}, "total_cost_usd": 0.42,
            }));
            return exit(REFUSAL_EXIT);
        }
        // Codex reports this on its structured failure surface. It carries no
        // usage or answer, so oneharness retries it and then advances the chain.
        Some(Refusal::ServerOverloaded) => {
            emit(&json!({
                "type": "turn.failed",
                "error": {"codex_error_info": "server_overloaded"},
            }));
            return exit(REFUSAL_EXIT);
        }
        None => {}
    }
    let requested = std::env::var("FAKE_HARNESS_DECLARED_REJECTION").unwrap_or_default();
    let Some(declared) = DeclaredRejection::parse(&requested) else {
        eprintln!(
            "fake-harness: FAKE_HARNESS_DECLARED_REJECTION must be rate_limit, got {requested:?}"
        );
        return exit(2);
    };
    // A turn that ran, answered, and was billed, declaring the provider's 429 in
    // the same terminal record and exiting 0 — see [`DeclaredRejection`] for what
    // oneharness then writes down, and why nothing above can produce it.
    if declared == Some(DeclaredRejection::RateLimit) {
        emit(&json!({
            "type": "result", "subtype": "success", "is_error": false, "duration_ms": 5,
            "num_turns": 1, "result": "the work is done", "api_error_status": 429,
            "usage": {"input_tokens": 41233, "output_tokens": 9812},
            "total_cost_usd": 12.11,
        }));
        return exit(0);
    }

    // A controlled codex turn is a JSON-RPC server rather than a run, and it
    // carries no output format to read below: the protocol is the shape.
    if argv.first().map(String::as_str) == Some("app-server") {
        #[cfg(unix)]
        if let Some(address) = codex_app_server::listen_address(&argv) {
            codex_app_server::serve(&address);
        }
        return app_server();
    }

    // Read once, before either kind of turn: the format oneharness selected is
    // what it will parse this process's stdout under, so a value this double
    // cannot answer in is refused here rather than answered in the wrong shape.
    let Some(shape) = Shape::asked_for(&argv) else {
        eprintln!(
            "fake-harness: --output-format must be json or stream-json, got {:?}",
            flag(&argv, "--output-format").unwrap_or_default()
        );
        return exit(2);
    };

    if controlled(&argv) {
        return control_stream(&system, &argv, shape);
    }

    if steers(&prompt, "hang") {
        // Never answer. The heartbeat and activity watchdogs are what ends this.
        hang(sentinel_path(&prompt, "tick").as_deref());
    }
    // A turn that is *working* rather than wedged: nothing is published for as
    // long as the barrier holds, and the process is charged CPU throughout. The
    // pair with `fake:hang` is the point — both publish nothing, and only one of
    // them is a member the activity watchdog should condemn.
    if let Some(release) = sentinel_path(&prompt, "work") {
        if !work_until_released(&release) {
            eprintln!("fake-harness: a working turn was never released, so nothing observed it");
            return exit(1);
        }
    }
    if turn(&prompt, None, shape) == Answered::No {
        return exit(2);
    }
    exit(0)
}

/// How often a murmuring turn says something.
///
/// Well inside the shortened stall bound the liveness journeys supervise under,
/// so a member that survives has been cleared by these lines again and again
/// rather than by one lucky one.
const MURMUR_EVERY: std::time::Duration = std::time::Duration::from_millis(500);

/// Sleep, publishing one finished assistant `text` item every [`MURMUR_EVERY`],
/// until `release` exists — or until [`WORK_FOR`] runs out.
///
/// Answers whether it was released, for [`work_until_released`]'s reason.
fn murmur_until_released(release: &std::path::Path, session: &str) -> bool {
    let deadline = std::time::Instant::now() + WORK_FOR;
    let mut said = 0_u32;
    while std::time::Instant::now() < deadline {
        if release.exists() {
            return true;
        }
        said += 1;
        emit(&json!({
            "type": "assistant", "session_id": session,
            "message": {"role": "assistant", "content": [
                {"type": "text", "text": format!("still thinking it through ({said})")}]},
        }));
        std::thread::sleep(MURMUR_EVERY);
    }
    false
}

/// Everything a journey can ask this launch to write down about itself.
///
/// One function for both paths, because what a journey asserts on must not depend
/// on whether the turn happened to be a controlled one: the prompt it was given,
/// the selection-shaped environment it inherited, and the argv a model reaches a
/// harness on.
fn recordings(prompt: &str, argv: &[String]) {
    record(prompt, "record-prompt", prompt);
    // The judge's own recorder, and scoped to it for `supervisor-hold`'s reason:
    // a judge side's prompt embeds the transcript, so a sentinel the operator's
    // task carried reaches both sides and `record-prompt` alone cannot say which
    // side wrote a line. A journey that needs the supervisor's own input reads
    // this rather than keeping its own copy of [`SUPERVISOR_PROMPT_MARKER`] to
    // sort one file by — which would be this marker with two sources.
    if prompt_frames_the_supervisor(prompt) {
        record(prompt, "record-supervisor-prompt", prompt);
    }
    record(prompt, "record-env", &selection_environment());
    record(prompt, "record-argv", &argv.join(" "));
    // Where this process was *started*, which is the far end of `oneharness run
    // --cwd`: a member is told a directory, and this is the only place the
    // question "did the harness actually run there?" can be answered.
    record(
        prompt,
        "record-cwd",
        &std::env::current_dir()
            .map(|dir| dir.display().to_string())
            .unwrap_or_default(),
    );
}

/// Whether `oneharness run --control` selected claude-code's streamed input
/// protocol for this turn.
///
/// The flag pair is the whole tell, and it is oneharness's own: a controlled turn
/// is `-p --input-format stream-json` with **no** positional prompt, so a double
/// that read `-p`'s next argument as the task would take `--input-format` for
/// one.
fn controlled(argv: &[String]) -> bool {
    flag(argv, "--input-format").as_deref() == Some("stream-json")
}

/// Whether oneharness piped this turn's whole prompt to stdin and closed it.
///
/// From oneharness-core 0.31.0 that is every uncontrolled turn, spelled per
/// harness: claude-code's `-p --input-format text`, codex's `exec … -`, and
/// qwen's bare stdin with no `-p` at all — so the tell is what it is *not*. A
/// controlled turn and an app-server keep stdin open for frames, the `--version`
/// probe reads none, and a prompt still on the argv (a double run by hand) needs
/// none; a terminal is never read, so a hand run cannot block here.
fn prompt_on_stdin(argv: &[String]) -> bool {
    let on_argv = ["-p", "--prompt"]
        .iter()
        .any(|name| flag(argv, name).is_some_and(|value| !value.starts_with("--")));
    !controlled(argv)
        && !on_argv
        && !matches!(
            argv.first().map(String::as_str),
            Some("app-server" | "--version")
        )
        && !std::io::IsTerminal::is_terminal(&std::io::stdin())
}

/// Stand in for `codex app-server` for as long as oneharness's dialogue needs to
/// decide whether a turn may start.
///
/// The frames are the ones oneharness-core's `Dialogue` writes for
/// `ControlShape::CodexAppServer`, answered in the shape codex's own
/// `ThreadStartResponse` has: `initialize` gets an empty result, the
/// `initialized` notification nothing, and `thread/start` a `thread.id` beside
/// the `model` the thread runs under. That `model` is the whole point of the
/// mode. It is the requested one unless `FAKE_HARNESS_SERVED_MODEL` names
/// another, and a difference is what oneharness refuses **here**, before
/// `turn/start`, at zero cost — the chain then steps past this candidate with
/// reason `model-mismatch`, which is what `tests/e2e/selection.rs` reads off the
/// stream. A `thread/start` that asked for no model is answered with none, which
/// is a claim of nothing and is not refused.
///
/// A `turn/start` is answered with a JSON-RPC error rather than a turn, and
/// exits: this double's turns are claude-code's stream-json ones, and a codex
/// turn driven over this protocol is a second conversation model nothing here
/// needs yet. The error is on the active request, which the dialogue treats as
/// the turn ending — loud and immediate, where an unanswered request would sit
/// until the activity watchdog condemned the member.
///
/// Ends when stdin closes: oneharness tears the server down once the dialogue
/// is done, and that is how this process learns the run is over.
fn app_server() -> std::process::ExitCode {
    let served = std::env::var("FAKE_HARNESS_SERVED_MODEL").ok();
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let Ok(frame) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let id = frame.get("id").cloned();
        match (frame.get("method").and_then(Value::as_str), id) {
            (Some("initialize"), Some(id)) => {
                emit(&json!({"id": id, "result": {}}));
            }
            (Some("thread/start"), Some(id)) => {
                let requested = frame
                    .pointer("/params/model")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                // Named only when the thread has a model to name: a server
                // asked for none states none, which is the arm oneharness
                // tolerates rather than refuses.
                let model = served.clone().or(requested);
                emit(&json!({
                    "id": id,
                    "result": {"thread": {"id": "fake-thread"}, "model": model},
                }));
            }
            (Some(method), Some(id)) => {
                emit(&json!({
                    "id": id,
                    "error": {
                        "code": -32601,
                        "message": format!(
                            "fake-harness: this double answers no codex {method}; its turns \
                             are claude-code's"
                        ),
                    },
                }));
                return exit(2);
            }
            _ => {}
        }
    }
    exit(0)
}

/// Serve turns off stdin until it closes, aborting the one in flight whenever a
/// control frame asks.
///
/// This is the mechanism `oneagentgraph interrupt` rides all the way down: a
/// `{"type":"user"}` frame opens a turn, a `{"type":"control_request"}` frame
/// with subtype `interrupt` ends the one running, and oneharness delivers the
/// operator's redirection as the *next* user frame the moment it sees this turn's
/// terminal `result`. Nothing here is a shortcut around that: the turn really
/// stops where it was, and the replacement really is a second turn.
fn control_stream(system: &str, argv: &[String], shape: Shape) -> std::process::ExitCode {
    let interrupted = Arc::new(AtomicBool::new(false));
    // A turn runs on a thread, so it cannot return this process's exit code —
    // it records that it could not be taken here instead, and the exit below is
    // the one place that decides. Every turn of the stream shares the flag: a
    // process that answered one request and refused another did not succeed.
    let refused = Arc::new(AtomicBool::new(false));
    let mut running: Option<std::thread::JoinHandle<()>> = None;
    let argv = Arc::new(argv.to_vec());
    // The text that opened this stream's first turn. Every later user frame on
    // the same stream is a *redirect* — oneharness writes the replacement turn's
    // prompt there the moment the aborted one ends — and a redirected supervisor
    // turn is still the supervisor's: it answers in the judge's shape, records
    // where the judge's recorder points, and carries the sentinels the original
    // prompt steered it with. So a replacement is read beside the prompt it
    // replaced, and on a worker stream it is read alone, which is exactly what
    // the worker was handed.
    let mut opening: Option<String> = None;
    let read_ahead = READ_AHEAD.get().cloned().into_iter();
    for line in read_ahead.chain(std::io::stdin().lock().lines().map_while(Result::ok)) {
        let Ok(frame) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match frame.get("type").and_then(Value::as_str) {
            Some("user") => {
                // The text is what makes it a turn, so a frame carrying none is
                // one this process cannot act on — running it as an empty prompt
                // would answer a request nobody made, and every sentinel a
                // journey steers with would silently be absent.
                let Some(text) = frame
                    .pointer("/message/content/0/text")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                else {
                    eprintln!("fake-harness: a user frame carried no message text: {line}");
                    continue;
                };
                let prompt = match &opening {
                    Some(first) if prompt_frames_the_supervisor(first) => {
                        format!("{system}\n{first}\n{text}")
                    }
                    _ => format!("{system}\n{text}"),
                };
                opening.get_or_insert_with(|| text.clone());
                let flag = Arc::clone(&interrupted);
                let failed = Arc::clone(&refused);
                let argv = Arc::clone(&argv);
                // On a thread of its own so this loop keeps reading: the frame
                // that aborts the turn arrives *while* it runs, which is the
                // whole point of the mechanism.
                running = std::thread::Builder::new()
                    .spawn(move || {
                        recordings(&prompt, &argv);
                        if turn(&prompt, Some(&flag), shape) == Answered::No {
                            failed.store(true, Ordering::SeqCst);
                        }
                    })
                    .ok();
            }
            // `interrupt` is the only subtype this double answers, and it is
            // checked rather than assumed: a control protocol can carry verbs
            // that do *not* end a turn, and acknowledging one of those as an
            // abort would report a turn as stopped that is still running.
            Some("control_request")
                if frame.pointer("/request/subtype").and_then(Value::as_str)
                    == Some("interrupt") =>
            {
                emit(&json!({
                    "type": "control_response",
                    "response": {"subtype": "success",
                                 "request_id": frame.get("request_id").cloned()},
                }));
                // The turn that ends before its redirection can be written: the
                // process goes away the moment the abort lands, with no terminal
                // result and nothing left to read the replacement turn — so the
                // run cannot deliver it, and says so rather than claiming it did.
                if opening
                    .as_deref()
                    .is_some_and(|first| steers(first, "vanish-on-interrupt"))
                {
                    return exit(0);
                }
                interrupted.store(true, Ordering::SeqCst);
            }
            Some("control_request") => {
                eprintln!("fake-harness: a control frame this double does not answer: {line}");
            }
            _ => {}
        }
    }
    // stdin closed, which is how oneharness says the run is over. The turn in
    // flight is still this process's to finish reporting on.
    if let Some(handle) = running {
        let _ = handle.join();
    }
    // Joined first, so a turn that refused on its way out is counted: exiting 0
    // having published no result reaches oneharness as a harness that ran and
    // said nothing, which is a journey failing far from the sentinel that caused
    // it.
    if refused.load(Ordering::SeqCst) {
        return exit(2);
    }
    exit(0)
}

/// The output shape oneharness asked this turn for, on its own `--output-format`.
///
/// Not a detail a journey may ignore: oneharness selects the format per run and
/// then *parses this process's stdout under it*. A structured-output run asks
/// claude-code for `json` — one document, because that is where the answer it
/// validates lives — and a double that answered the stream-json transcript
/// anyway produced stdout oneharness could extract no answer from at all, which
/// reads as a harness that ran and said nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// `--output-format stream-json`.
    Stream,
    /// `--output-format json`.
    Single,
}

impl Shape {
    /// The shape this launch was asked for, or `None` for a format this double
    /// cannot answer in.
    ///
    /// A closed set, read the way [`Refusal`] is read: a format this process
    /// answered *anyway* would be stdout oneharness parses under a different one,
    /// which is a journey failing somewhere far from the flag that caused it.
    /// `text` is in that set deliberately — nothing here asks for it, and the day
    /// something does, this says so instead of quietly streaming JSON at it.
    ///
    /// A launch with no `--output-format` at all keeps the streamed shape this
    /// double has always answered with: that is a harness whose default format
    /// oneharness accepted, not a value it could not read.
    // llmlint: ignore-block[changed_behavior_has_e2e] the `None` arm is a guard
    // rail on this double rather than behaviour of the product: no graph, task,
    // or flag a user of `oneagentgraph` can write reaches it — only oneharness
    // asking for a format nothing here answers in, which is a journey's own
    // mistake. Driving it would mean committing a deliberately misconfigured
    // journey, whose whole assertion is that this refusal exists. The formats
    // that *are* answered are exercised by every journey in the suite: the
    // streamed one throughout, and `json` by the structured-output journey in
    // tests/e2e/dispatch.rs.
    fn asked_for(argv: &[String]) -> Option<Self> {
        match flag(argv, "--output-format").as_deref() {
            None | Some("stream-json") => Some(Shape::Stream),
            Some("json") => Some(Shape::Single),
            _ => None,
        }
    }
    // llmlint: ignore-end[changed_behavior_has_e2e]
}

/// One turn: hold if the prompt asked it to, then answer.
///
/// `interrupted` is the control channel's flag, and it is what makes a held turn
/// *stoppable*: the hold ends the moment it is set, the turn reports a terminal
/// result having done none of its work, and the flag is cleared so the redirected
/// turn that follows is not aborted by the same request.
fn turn(prompt: &str, interrupted: Option<&AtomicBool>, shape: Shape) -> Answered {
    // The controlled turn's half of `main`'s own check, which a controlled launch
    // never reaches: its task arrives on stdin, so this is the first place the
    // sentinel can be read. Without it the agent side *answered* a task that
    // told it to hang, and the member's tree was three short-lived launches —
    // agent, supervisor, and the supervisor's verdict — before anything parked,
    // which is a cancel journey watching a tree that comes and goes rather than
    // one that stays. Before `entered`, as in `main`: a turn that never answers
    // never began, on either path.
    //
    // The ticker and the working barrier get the same treatment, for the same
    // reason: a single-sided member's turn opens with control where its harness
    // can be interrupted in place, so a liveness journey's member reaches here
    // rather than `main`, and its sentinels have to steer it the same way. The
    // agent's turn only — a judge side's prompt embeds the task, and a ticker or a
    // barrier there would be a second process the journey never asked for.
    let agents = agents_controlled_turn(prompt, interrupted);
    if agents {
        if let Some(path) = sentinel_path(prompt, "spawn-ticker") {
            spawn_ticker(&path);
        }
    }
    if steers(prompt, "hang") {
        hang(sentinel_path(prompt, "tick").as_deref());
    }
    if agents {
        if let Some(release) = sentinel_path(prompt, "work") {
            if !work_until_released(&release) {
                eprintln!(
                    "fake-harness: a working turn was never released, so nothing observed it"
                );
                return Answered::No;
            }
        }
    }
    if steers(prompt, "crash-before-recovery")
        && !prompt.contains("retry the agent turn after the classified failure")
    {
        eprintln!("fake-harness: the unrecovered turn crashed");
        std::process::exit(1);
    }
    let session = match CONVERSATION.get().and_then(Option::as_ref) {
        Some(conversation) => {
            conversation.log(if prompt_frames_the_supervisor(prompt) {
                "supervisor"
            } else {
                "agent"
            });
            conversation.token.clone()
        }
        None => std::env::var("FAKE_HARNESS_SESSION").unwrap_or_else(|_| "fake-session".into()),
    };
    // Written before any wait, so a journey can wait for a turn that is really
    // in flight rather than for a process that has merely started.
    if let Some(path) = sentinel_path(prompt, "entered") {
        let _ = std::fs::write(path, "entered");
    }
    // Unlike `entered`, `started` proves the turn has an out-of-band control
    // channel. Windows has no Unix-domain turn-control socket, so journeys that
    // only need an in-flight turn use `entered` on every platform.
    if agents_controlled_turn(prompt, interrupted) {
        if let Some(path) = sentinel_path(prompt, "started") {
            let _ = std::fs::write(path, "started");
        }
    }
    let stopped = || interrupted.is_some_and(|flag| flag.load(Ordering::SeqCst));
    // The judge's own `hold`, and scoped to it: `hold` above fires on whichever
    // side reads the sentinel, and a judge side's prompt embeds the transcript,
    // so the operator's task carries every sentinel to both. A journey about the
    // supervisor's *live* turn needs one only the supervisor takes, and needs to
    // know it has begun — which is what the `.entered` sibling is, written before
    // the wait for `entered`'s reason.
    if let Some(path) = sentinel_path(prompt, "supervisor-hold") {
        if prompt_frames_the_supervisor(prompt) {
            let mut entered = path.clone().into_os_string();
            entered.push(".entered");
            let _ = std::fs::write(std::path::PathBuf::from(entered), "entered");
            // Stoppable, as `hold` is: a supervisor turn opened with control is
            // one a note can redirect, and a hold that sat out the interrupt
            // would answer a decision the redirect had already replaced.
            while !path.exists() && !stopped() {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
    if let Some(path) = sentinel_path(prompt, "hold") {
        // Bounded for the reason `park` is, past every wait a journey makes: a
        // hold nothing released is a journey failing, and on Windows a double
        // still holding keeps the inherited output handles of the suite's own
        // test process open, so nextest would wait on it for the whole job.
        let deadline = std::time::Instant::now() + HOLD_FOR;
        while !path.exists() && !stopped() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    // A turn with nothing to do but wait to be redirected. Bounded rather than
    // endless for the reason `hang`'s tick is: reaching the bound *is* a journey
    // failing, and a double left parked forever would outlive the suite that
    // failed to interrupt it.
    if agents_controlled_turn(prompt, interrupted) && steers(prompt, "park") {
        let deadline = std::time::Instant::now() + PARK_FOR;
        while std::time::Instant::now() < deadline && !stopped() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    if shape == Shape::Stream {
        let mut init = json!({"type": "system", "subtype": "init", "session_id": session});
        // The account the turn runs under, as Claude Code's own init event
        // names it: a sealed turn is held to it for the whole of the turn, not
        // only at the handshake.
        if let Some(account) = ACCOUNT.get().copied().flatten() {
            init["apiKeySource"] = json!(account.key_source());
        }
        emit(&init);
    }
    // A turn that is *talking* rather than working: its tree sleeps, so the only
    // evidence it is alive is the words it streams. The pair with `fake:hang`
    // under a live child is the point — both are idle trees, and only one of them
    // publishes anything. Here rather than in `main`, so a controlled turn — a
    // two-party member's agent side — murmurs exactly as a plain one does.
    // A turn reached once the release exists — the judge side, whose prompt
    // embeds the task — has nothing left to say and takes its turn at once.
    if let Some(release) = sentinel_path(prompt, "murmur").filter(|release| !release.exists()) {
        if shape != Shape::Stream || !murmur_until_released(&release, &session) {
            eprintln!("fake-harness: a murmuring turn was never released, or had no stream");
            return Answered::No;
        }
    }
    if stopped() {
        if let Some(flag) = interrupted {
            flag.store(false, Ordering::SeqCst);
        }
        emit(&json!({
            "type": "result", "subtype": "success", "is_error": false, "duration_ms": 1,
            "num_turns": 1, "result": "", "session_id": session,
            "usage": {"input_tokens": 1, "output_tokens": 0}, "total_cost_usd": 0.0,
        }));
        return Answered::Yes;
    }
    // Reasoning can precede a zero-work refusal when its assistant frame
    // explicitly reports zero usage. Missing accounting is conservatively work
    // in core 0.43.1, as is tool activity, so neither may stand in for this refusal.
    if let Some(marker) = sentinel_path(prompt, "activity-fallback") {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(marker)
        {
            Ok(_) => {
                emit(&json!({"type":"assistant", "session_id":session,
                "message":{"role":"assistant","usage":{
                    "input_tokens":0,"output_tokens":0,
                    "cache_read_input_tokens":0,"cache_creation_input_tokens":0
                },"content":[
                    {"type":"thinking","thinking":"Considering the request before quota refused it."}
                ]}}));
                emit(&json!({
                    "type": "result", "subtype": "success", "terminal_reason": "api_error",
                    "api_error_status": 429, "result": "",
                    "usage": {"input_tokens": 0, "output_tokens": 0}, "total_cost_usd": 0.0,
                    "modelUsage": {},
                }));
                std::process::exit(1);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(error) => {
                eprintln!("fake-harness: cannot record activity fallback: {error}");
                return Answered::No;
            }
        }
    }
    // Past the wait and past the abort, so this line is the proof that *this*
    // turn did its work — a turn an interrupt stopped never reaches it.
    if agents_controlled_turn(prompt, interrupted) {
        record(prompt, "did-work", prompt);
    }
    // A tool transcript is a stream-json line and has nowhere to go in a single
    // `json` document, which is exactly why oneharness upgrades the format for a
    // run that asked for events.
    // A turn that reports without touching anything: no `tool_use`, no
    // `tool_result`, so the trace onejudge attaches to this turn is empty. That is
    // one of the three legs its no-op streak is measured on, and the only one this
    // double could not produce — every stream-shaped turn called a tool.
    if shape == Shape::Stream && !steers(prompt, "no-tool") {
        // A trace that exposes neither a call identity nor an observation, which
        // is a shape oneharness's normalizer states outright it can produce —
        // `ActionEvent::tool_call_id` is `None` "when the harness exposed no
        // identity", and `output` is `null` "when the trace exposes it" is false.
        // Not every CLI carries the ids the Anthropic block shape does, and a
        // consumer must be able to tell the two facts from an event that has
        // them.
        if steers(prompt, "bare-tool") {
            emit(&json!({
                "type": "assistant", "session_id": session,
                "message": {"role": "assistant", "content": [
                    {"type": "tool_use", "name": "Read", "input": {"path": "AGENTS.md"}}]},
            }));
            emit(&json!({
                "type": "user", "session_id": session,
                "message": {"role": "user", "content": [{"type": "tool_result"}]},
            }));
        }
        // The agent's own reasoning and words, in the one assistant message
        // that carries its call, the way Claude Code interleaves them.
        let narration = if steers(prompt, "narrate") {
            vec![
                json!({"type": "thinking", "thinking": NARRATED_REASONING}),
                json!({"type": "text", "text": NARRATED_MESSAGE}),
            ]
        } else {
            Vec::new()
        };
        let mut content = narration;
        content.push(json!({"type": "tool_use", "id": "t1", "name": "Bash",
                   "input": {"command": format!("just check{}", canary("tool-input"))}}));
        emit(&json!({
            "type": "assistant", "session_id": session,
            "message": {"id": "m1", "type": "message", "role": "assistant", "content": content},
        }));
        if let Some(path) = sentinel_path(prompt, "change-file") {
            if !prompt_frames_the_supervisor(prompt) {
                if let Err(reason) = change_file(&path) {
                    eprintln!("fake-harness: {reason}");
                    return Answered::No;
                }
            }
        }
        // And the observation that call returned, which is how Claude Code
        // reports one: a `user` message carrying a `tool_result` block joined to
        // the call by its id. A transcript of calls with no results is not a
        // transcript a harness ever produces, and it is exactly the half this
        // suite could not see while every result was discarded upstream.
        emit(&json!({
            "type": "user", "session_id": session,
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "t1",
                 "content": format!("{}{}", tool_result(prompt), canary("tool-output"))}]},
        }));
        if steers(prompt, "narrate") {
            emit(&json!({
                "type": "assistant", "session_id": session,
                "message": {"id": "m2", "type": "message", "role": "assistant", "content": [
                    {"type": "text", "text": NARRATED_CONCLUSION}]},
            }));
        }
    }
    // Hold after publishing tool activity so a consumer can resolve live history.
    if let Some(path) = sentinel_path(prompt, "activity-hold") {
        while !path.exists() && !stopped() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    // Resolved before the terminal line rather than inside it: a turn this
    // process cannot answer publishes no `result` at all, which is what a
    // harness that failed looks like — never a `result` carrying whatever an
    // unreadable file left behind.
    let answer = match answer(prompt) {
        Ok(answer) => answer,
        Err(reason) => {
            eprintln!("fake-harness: {reason}");
            return Answered::No;
        }
    };
    if let Some(conversation) = CONVERSATION.get().and_then(Option::as_ref) {
        if let Err(err) = conversation.file_turn(prompt, &answer) {
            eprintln!("fake-harness: {err}");
            return Answered::No;
        }
    }
    emit(&json!({
        "type": "result", "subtype": "success", "is_error": false, "duration_ms": 5,
        "num_turns": 1, "result": answer, "session_id": session,
        "usage": {"input_tokens": 10, "output_tokens": 5, "cache_read_input_tokens": 4,
                  "cache_creation_input_tokens": 1},
        "total_cost_usd": 0.002,
    }));
    Answered::Yes
}

/// This launch's conversation, when the environment names a store to file it
/// in — set once in `main`, before any turn reads it.
static CONVERSATION: OnceLock<Option<Conversation>> = OnceLock::new();

/// The context size a filed turn records when the journey names none.
const DEFAULT_CONTEXT_TOKENS: u64 = 1000;

/// One conversation, filed by directory the way Claude Code files its own:
/// `<CLAUDE_CONFIG_DIR>/projects/<cwd as a directory name>/<token>.jsonl`, one
/// JSON line per message, every assistant line carrying the `usage` its context
/// size is read from.
///
/// Opt-in, on `FAKE_HARNESS_FILE_CONVERSATIONS=1`, because filing is a write
/// into a config directory — and `CLAUDE_CONFIG_DIR` alone is no opt-in, since
/// a suite run from inside Claude Code inherits the operator's own. A journey
/// that does not opt in keeps this double's fixed session id and writes
/// nothing, as every journey written before this did. A launch given
/// `--resume <token>` continues that conversation under the same token, as
/// Claude Code does; any other launch starts a new one under a token of its own,
/// so two conversations never share one.
struct Conversation {
    /// The native session id this launch runs under.
    token: String,
    /// The token this launch was asked to resume, if it was.
    resumed: Option<String>,
    /// Where this launch's conversation is filed.
    transcript: std::path::PathBuf,
}

impl Conversation {
    /// This launch's conversation, `None` when no store is named, or why the
    /// token it was asked to resume cannot name a transcript.
    fn open(argv: &[String]) -> Result<Option<Self>, String> {
        let Some(project) = project_dir() else {
            return Ok(None);
        };
        let resumed = flag(argv, "--resume").map(file_token).transpose()?;
        let token = resumed.clone().unwrap_or_else(mint_token);
        Ok(Some(Self {
            transcript: project.join(format!("{token}.jsonl")),
            token,
            resumed,
        }))
    }

    /// Append one exchange — the prompt and the answer — to the transcript.
    fn file_turn(&self, prompt: &str, answer: &str) -> Result<(), String> {
        let mut usage = json!({"output_tokens": 5});
        if let Some(tokens) = context_tokens()? {
            usage["input_tokens"] = json!(tokens);
            usage["cache_read_input_tokens"] = json!(0);
            usage["cache_creation_input_tokens"] = json!(0);
        }
        append_lines(
            &self.transcript,
            &[
                json!({"type": "user", "sessionId": self.token,
                       "message": {"role": "user", "content": prompt}}),
                json!({"type": "assistant", "sessionId": self.token,
                       "message": {"model": "fake-model", "role": "assistant",
                                   "content": [{"type": "text", "text": answer}],
                                   "usage": usage}}),
            ],
        )
    }

    /// Append this turn's line to the journey's conversation log.
    fn log(&self, side: &str) {
        log_conversation(&json!({
            "who": std::env::var("FAKE_HARNESS_WHO").ok(),
            "side": side,
            "resumed": self.resumed,
            "token": self.token,
            "cwd": std::env::current_dir().ok(),
        }));
    }
}

/// The directory this launch's conversations are filed in, when the journey
/// opted in and `CLAUDE_CONFIG_DIR` names a store: Claude Code's spelling of the directory
/// the launch runs in — every character that is not an ASCII letter or digit a
/// `-`, one per UTF-16 unit — under the store's `projects/`.
fn project_dir() -> Option<std::path::PathBuf> {
    if std::env::var("FAKE_HARNESS_FILE_CONVERSATIONS").as_deref() != Ok("1") {
        return None;
    }
    let store = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty())?;
    let cwd = std::env::current_dir().ok()?;
    let cwd = cwd.canonicalize().unwrap_or(cwd);
    let mut name = String::new();
    for ch in cwd.display().to_string().chars() {
        if ch.is_ascii_alphanumeric() {
            name.push(ch);
        } else {
            name.extend(std::iter::repeat_n('-', ch.len_utf16()));
        }
    }
    Some(std::path::PathBuf::from(store).join("projects").join(name))
}

/// `token`, when it is one plain file name — no separator, no `.` or `..` —
/// so joining it under the store cannot reach outside it.
fn file_token(token: String) -> Result<String, String> {
    let plain = !token.is_empty()
        && token != "."
        && token != ".."
        && !token.contains(['/', '\\'])
        && std::path::Path::new(&token).is_relative();
    if plain {
        Ok(token)
    } else {
        Err(format!("--resume {token:?} names no conversation file"))
    }
}

/// A token no other conversation of this host has: the process and the clock.
fn mint_token() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    format!("fake-{}-{nanos}", std::process::id())
}

/// `FAKE_HARNESS_CONTEXT_TOKENS`, read: the size a filed turn records, or
/// `None` for a turn that records no usage at all.
fn context_tokens() -> Result<Option<u64>, String> {
    match std::env::var("FAKE_HARNESS_CONTEXT_TOKENS").as_deref() {
        Err(_) => Ok(Some(DEFAULT_CONTEXT_TOKENS)),
        Ok("none") => Ok(None),
        Ok(raw) => raw.parse().map(Some).map_err(|_| {
            format!("FAKE_HARNESS_CONTEXT_TOKENS must be a token count or `none`, got {raw:?}")
        }),
    }
}

/// Append `lines` to `path` as NDJSON, creating what holds it.
fn append_lines(path: &std::path::Path, lines: &[Value]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("cannot create {}: {err}", parent.display()))?;
    }
    let mut text = String::new();
    for line in lines {
        text.push_str(&line.to_string());
        text.push('\n');
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .map_err(|err| format!("cannot file the conversation at {}: {err}", path.display()))
}

/// Append one line to `FAKE_HARNESS_CONVERSATION_LOG`, when a journey named one.
fn log_conversation(line: &Value) {
    let Some(path) = std::env::var("FAKE_HARNESS_CONVERSATION_LOG")
        .ok()
        .and_then(|named| named_path(&named, "FAKE_HARNESS_CONVERSATION_LOG"))
    else {
        return;
    };
    let _ = append_lines(&path, std::slice::from_ref(line));
}

/// Claude Code's `/compact` of the conversation `--resume` names, on a fork:
/// the fork's transcript is the original's, a `compact_boundary`, and one
/// assistant line at a tenth of the size, and the stream reports the sizes the
/// way Claude Code's does (`compact_metadata`, `compact_result`) under the
/// fork's token. `FAKE_HARNESS_COMPACT=fail` reports a failed compaction and
/// files nothing.
fn compact(argv: &[String]) -> std::process::ExitCode {
    let (Some(project), Some(Ok(token))) = (project_dir(), flag(argv, "--resume").map(file_token))
    else {
        eprintln!(
            "fake-harness: a /compact needs FAKE_HARNESS_FILE_CONVERSATIONS=1, \
             CLAUDE_CONFIG_DIR and --resume"
        );
        return exit(1);
    };
    let fork = mint_token();
    log_conversation(&json!({
        "who": std::env::var("FAKE_HARNESS_WHO").ok(),
        "side": "compact",
        "resumed": token,
        "token": fork,
    }));
    let original = project.join(format!("{token}.jsonl"));
    let Ok(transcript) = std::fs::read_to_string(&original) else {
        eprintln!("fake-harness: no conversation at {}", original.display());
        return exit(1);
    };
    // A compaction a journey holds open, so what ends a member while one is in
    // flight can be made to happen on purpose. Nothing is filed until the gate
    // opens, so one stopped here leaves the conversation exactly as it was.
    if let Some(gate) = std::env::var("FAKE_HARNESS_COMPACT_HOLD")
        .ok()
        .and_then(|named| named_path(&named, "FAKE_HARNESS_COMPACT_HOLD"))
    {
        let mut entered = gate.clone().into_os_string();
        entered.push(".entered");
        let _ = std::fs::write(std::path::PathBuf::from(entered), "entered");
        let deadline = std::time::Instant::now() + PARK_FOR;
        while !gate.exists() {
            if std::time::Instant::now() >= deadline {
                eprintln!("fake-harness: a held compaction was never released");
                return exit(1);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    emit(&json!({"type": "system", "subtype": "init", "session_id": fork}));
    if std::env::var("FAKE_HARNESS_COMPACT").as_deref() == Ok("fail") {
        emit(&json!({
            "type": "result", "subtype": "success", "result": "", "session_id": fork,
            "compact_result": "failed",
            "compact_error": "the stand-in was told to refuse this compaction",
        }));
        return exit(1);
    }
    let before = transcript
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|line| line.pointer("/message/usage/input_tokens")?.as_u64())
        .next_back()
        .unwrap_or(0);
    let after = (before / 10).max(1);
    let mut filed = transcript;
    for line in [
        json!({"type": "system", "subtype": "compact_boundary", "sessionId": fork}),
        json!({"type": "assistant", "sessionId": fork,
               "message": {"model": "fake-model", "role": "assistant",
                           "content": [{"type": "text", "text": "summary"}],
                           "usage": {"input_tokens": after, "output_tokens": 5,
                                     "cache_read_input_tokens": 0,
                                     "cache_creation_input_tokens": 0}}}),
    ] {
        filed.push_str(&line.to_string());
        filed.push('\n');
    }
    if let Err(err) = std::fs::write(project.join(format!("{fork}.jsonl")), filed) {
        eprintln!("fake-harness: cannot file the compacted fork: {err}");
        return exit(1);
    }
    emit(&json!({
        "type": "system", "subtype": "compact_boundary", "session_id": fork,
        "compact_metadata": {"pre_tokens": before, "post_tokens": after},
    }));
    emit(&json!({
        "type": "result", "subtype": "success", "result": "", "session_id": fork,
        "compact_result": "success",
        "usage": {"input_tokens": 3, "output_tokens": 2},
    }));
    exit(0)
}

/// What the one tool call this double makes returns.
///
/// Multi-line on purpose: an observation is not a one-liner, and a rendering that
/// pasted the whole of one into a log line is what the tail bound and the
/// last-line rendering exist for.
const TOOL_RESULT: &str = "running the gate\n2 passed; 0 failed";

// `fake:narrate`'s text, each distinct so a journey reading the relayed stream
// can tell which item landed where — `tests/e2e/dispatch.rs` asserts all three
// verbatim, in order.
const NARRATED_REASONING: &str = "The gate is the quickest proof; run it first.";
const NARRATED_MESSAGE: &str = "Running the gate before I change anything.";
const NARRATED_CONCLUSION: &str = "The gate passed.";

/// How much startup chatter `fake:noisy-tool` puts in front of that, in bytes.
///
/// Past `oneagentgraph`'s own 4096-byte payload bound by a clear margin, so a
/// journey asserting the tail survived is asserting against a cut that really
/// happened rather than against an off-by-one.
const NOISE_BYTES: usize = 6000;

/// The observation this turn's tool returns, which `fake:noisy-tool` buries under
/// startup chatter — the shape a real gate log has, and the one a tail bound
/// exists for.
fn tool_result(prompt: &str) -> String {
    if steers(prompt, "noisy-tool") {
        format!("{}\n{TOOL_RESULT}", "noise ".repeat(NOISE_BYTES / 6))
    } else {
        TOOL_RESULT.to_string()
    }
}

/// What `fake:change-file` appends, before the canary.
const CHANGED_LINE: &str = "a line the agent wrote";

/// Append a line to `path` as a tool call's own work.
///
/// oneharness snapshots the directory beside the turn, and a change made before
/// its first snapshot is in none of them, so this waits for the note it keeps of
/// each one taken. The note is found under this process's temp directory, so an
/// unsealed journey gives its run a temp directory no other run shares.
fn change_file(path: &std::path::Path) -> Result<(), String> {
    let deadline = std::time::Instant::now() + SNAPSHOT_FOR;
    while !snapshot_taken(&std::env::temp_dir()) {
        if std::time::Instant::now() >= deadline {
            return Err("oneharness never snapshotted the directory to change".to_string());
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| writeln!(file, "{CHANGED_LINE}{}", canary("file-change")))
        .map_err(|error| format!("cannot change {}: {error}", path.display()))
}

/// Whether a capture keeping its files under `dir` has taken a snapshot.
fn snapshot_taken(dir: &std::path::Path) -> bool {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("oneharness-file-changes-")
        })
        .any(|entry| {
            std::fs::read_to_string(entry.path().join("taken")).is_ok_and(|taken| !taken.is_empty())
        })
}

/// Whether a turn was one this double could take.
///
/// [`Answered::No`] is a journey's own mistake — an answer file that is not
/// there — and it is returned rather than swallowed so the single-sided path can
/// exit on it: a double that exited 0 having published nothing reaches oneharness
/// as a harness that ran and said nothing, which is a journey failing several
/// layers away from the sentinel that caused it. A **controlled** turn runs on a
/// thread of its own and so cannot return that code directly; it records the
/// refusal for the stream loop, which exits on it once the turn in flight has
/// been joined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answered {
    Yes,
    No,
}

/// How often a hanging turn proves it is still alive.
const TICK_EVERY: std::time::Duration = std::time::Duration::from_millis(50);

/// How long a file-changing turn waits for the first snapshot: past the ten
/// seconds oneharness gives one.
const SNAPSHOT_FOR: std::time::Duration = std::time::Duration::from_secs(60);

/// How long a parked turn waits to be redirected before answering anyway.
///
/// Far longer than the journey that drives it needs, and bounded for the same
/// reason [`TICK_FOR`] is: a turn nothing ever interrupted is a journey failing,
/// and one that waited forever would leave a double running on a CI host after
/// the run that started it had gone.
const PARK_FOR: std::time::Duration = std::time::Duration::from_secs(180);

/// How long a held or hanging turn waits before giving up.
///
/// Past every wait a journey makes — its `until` and its bounded runs give up
/// at 240 seconds — so a turn reaching it is one whose journey has already
/// failed. Bounded rather than endless because on Windows a child inherits
/// every inheritable handle its parent holds: a double left waiting forever
/// keeps the suite's own output handles open, and nextest, reading them to
/// their end, would wait on it until the CI job was cancelled.
const HOLD_FOR: std::time::Duration = std::time::Duration::from_secs(300);

/// How long it keeps doing so before giving up and exiting.
///
/// Bounded rather than endless, and far longer than any journey looks for: a
/// turn that reaches this bound is one nothing reaped, and a leak guard that
/// outlived the run which caused it would go on writing on a CI host until the
/// host went away.
const TICK_FOR: std::time::Duration = std::time::Duration::from_secs(30);

/// How long a working turn keeps working before giving up and exiting.
///
/// Bounded for the reason [`TICK_FOR`] is, and reached only when a journey never
/// released it: a turn that spun forever would peg a core on a CI host after the
/// run that started it had gone.
const WORK_FOR: std::time::Duration = std::time::Duration::from_secs(60);

/// How much arithmetic happens between two looks at the barrier.
///
/// The loop has to leave the kernel's own CPU accounting visibly moving, because
/// that accounting is exactly what the supervisor reads to tell a member that is
/// working from one that is wedged — a turn that *slept* here would publish
/// nothing and consume nothing, which is the other journey. Sized so a check
/// happens every few milliseconds, so the release is acted on promptly.
const WORK_STEPS: u64 = 500_000;

/// Consume CPU, publishing nothing, until `release` exists — or until
/// [`WORK_FOR`] runs out.
///
/// Answers whether it was released, so a turn nothing ever released is a journey
/// failing loudly rather than a turn that quietly answered anyway.
fn work_until_released(release: &std::path::Path) -> bool {
    let deadline = std::time::Instant::now() + WORK_FOR;
    let mut spun: u64 = 0;
    while std::time::Instant::now() < deadline {
        if release.exists() {
            return true;
        }
        for step in 0..WORK_STEPS {
            spun = spun.wrapping_add(step ^ spun);
        }
        // So the loop above is work the process is charged for rather than
        // something a release build is entitled to delete.
        std::hint::black_box(spun);
    }
    false
}

/// Leave a ticker behind that outlives this process.
///
/// This is the descendant nothing *upstream* reaches. The chain a member is —
/// `onejudge`, then `oneharness`, then this — tears itself down when its head is
/// killed: each CLI ends the child it holds. A process whose parent has already
/// exited has nobody left to be ended by, so it is the one a supervisor that
/// kills only the process it holds leaks, and it is what a real harness leaving a
/// background worker behind looks like. Reaching it is the whole reason
/// membership is proven by something the kernel keeps — an environment stamp, or
/// a job object — rather than by walking the tree from the member's own pid.
///
/// Detached from this process's streams as well as its lifetime: a leaked
/// descendant holding a pipe open is a *different* failure, covered by the
/// cancel journeys, and one that would make this journey pass for the wrong
/// reason by hanging the run instead of leaving something running.
fn spawn_ticker(path: &std::path::Path) {
    let Ok(own) = std::env::current_exe() else {
        eprintln!("fake-harness: cannot find this binary to launch a ticker from");
        return;
    };
    let_go_of_streams();
    let _ = std::process::Command::new(own)
        .arg("-p")
        .arg(format!("{MARK}hang {MARK}tick={}", path.display()))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// Make this process's own stdin, stdout and stderr uninheritable, so the
/// ticker spawned next holds none of them.
///
/// On unix `Stdio::null()` already guarantees that: the ticker's standard
/// streams are replaced and every other descriptor std opens is close-on-exec.
/// On Windows it does not — `CreateProcess` hands a child *every* inheritable
/// handle its parent holds, and the handles this process was started with are
/// inheritable, so the ticker would keep this turn's stdout pipe open after the
/// turn ends, and the reader of that pipe would wait for the ticker rather than
/// the turn. Which is the different failure [`spawn_ticker`] says the ticker
/// must not be.
#[cfg(windows)]
fn let_go_of_streams() {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT};
    for handle in [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ] {
        if handle.is_null() {
            continue;
        }
        // SAFETY: `handle` is this process's own standard handle, live for the
        // whole process; only its inherit flag changes.
        if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
            eprintln!(
                "fake-harness: could not make a standard handle uninheritable: {}",
                std::io::Error::last_os_error()
            );
        }
    }
}

/// Unix needs nothing: see the Windows definition.
#[cfg(not(windows))]
fn let_go_of_streams() {}

/// Never answer, and — when a journey asked for it — leave a tick behind for as
/// long as this process is alive.
///
/// This is how a journey watches a *tree* die rather than a process. A
/// supervisor condemning a member says so in `member-died`, but the event is the
/// decision, not the outcome: what an operator is promised is that the
/// `oneharness` and paid provider underneath are no longer running. This process
/// is that descendant, and asking the platform which processes are still alive
/// is asking the very facility under test — so the descendant answers for
/// itself. The file grows while it lives and stops the instant it does not.
///
/// Never returns: a controlled turn reaches this from the thread that serves it,
/// where there is no exit code to hand back, so the one path that ends — the
/// tick's bound — ends the process from here.
fn hang(tick: Option<&std::path::Path>) -> ! {
    let Some(tick) = tick else {
        // Bounded for the reason [`HOLD_FOR`] is: a hang nothing ended is a
        // journey failing, and one left running forever would hold its suite.
        std::thread::sleep(HOLD_FOR);
        eprintln!("fake-harness: a hanging turn outlived its bound, so nothing ever ended it");
        std::process::exit(1)
    };
    let deadline = std::time::Instant::now() + TICK_FOR;
    while std::time::Instant::now() < deadline {
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(tick)
        {
            let _ = writeln!(file, "tick");
        }
        std::thread::sleep(TICK_EVERY);
    }
    // llmlint: ignore-block[changed_behavior_has_e2e] no journey drives this arm
    // because reaching it *is* a journey failing: it runs only when nothing
    // reaped this process for thirty seconds, and the two journeys that use the
    // tick assert the teardown happened within one and a half. A test asserting
    // on this branch would be asserting that the reap did not work. What it is
    // for is the failing run — where it stops a leaked double from outliving the
    // suite that leaked it — and it was observed doing exactly that on the
    // throwaway branch that compiled the Windows layer out.
    eprintln!("fake-harness: a ticking turn outlived its bound, so nothing ever reaped it");
    std::process::exit(1)
    // llmlint: ignore-end[changed_behavior_has_e2e]
}

/// What this side answers, decided by which side onejudge is asking.
///
/// onejudge renders a distinct framing per operation, so the prompt itself says
/// which side this invocation is — there is no flag that does.
///
/// `Err` is a turn this process cannot take: a journey named an answer file and
/// this cannot read it, which is a journey asserting against a turn it never
/// configured. The caller refuses loudly rather than answering something else.
fn answer(prompt: &str) -> Result<String, String> {
    if prompt_frames_the_supervisor(prompt) {
        // The two shapes are not symmetrical, and onejudge enforces that: a
        // completed response carries a `reason` and *no* `message`, because
        // there is no next turn for a message to be. A continuing one carries
        // both.
        if steers(prompt, "unparseable") {
            // Two lines, as a model's prose often is: what a caller shows of
            // a could-not-judge reason quoting it has to survive a line break.
            return Ok("I would rather not say\nwhether this is done.".into());
        }
        if steers(prompt, "should-fail") {
            return Ok(json!({
                "completion": false,
                "message": format!("verify it before you call it done{}", canary("judge-message")),
                "reason": format!("fake supervisor requires another turn{}", canary("judge-reason")),
            })
            .to_string());
        }
        // A continuation a journey **spells out** and gets exactly once: the file
        // is the request and consuming it is the answer, so the conversation goes
        // on for one more agent turn on the journey's own instruction and then
        // decides as it otherwise would. A `should-fail` cannot do this — it is in
        // the transcript for the rest of the run, so it continues forever — and a
        // journey about the turn *after* the supervisor's needs to steer that one
        // turn's instruction.
        if let Some(path) = sentinel_path(prompt, "next-turn") {
            if let Ok(message) = std::fs::read_to_string(&path) {
                let _ = std::fs::remove_file(&path);
                return Ok(json!({
                    "completion": false,
                    "message": message.trim(),
                    "reason": "fake supervisor asked for the turn this journey spelled out",
                })
                .to_string());
            }
        }
        return Ok(json!({
            "completion": true,
            "reason": format!("fake supervisor verified completion{}", canary("judge-reason")),
        })
        .to_string());
    }
    if prompt.contains("role-playing the USER") {
        return Ok("verify it before you call it done".into());
    }
    if prompt.contains("Criterion:") {
        return Ok(json!({
            "value": !steers(prompt, "should-fail"),
            "reason": format!("fake judge verdict{}", canary("verdict-reason")),
        })
        .to_string());
    }
    if prompt.contains("Assessment request:") {
        let assessment = canary("assessment");
        return Ok(if assessment.is_empty() {
            "None".into()
        } else {
            format!("An assessment.{assessment}")
        });
    }
    // Beside `complete-now` rather than above the judge-shaped branches, and for
    // the same reason they are ordered that way: a judge side's prompt embeds the
    // transcript, so a sentinel the operator's task carried arrives there a
    // second time, and an answer-file that fired on it would hand the judge a
    // document in the agent's shape.
    // llmlint: ignore-block[changed_behavior_has_e2e] the `Err` arm is the same
    // guard rail as [`Shape::asked_for`]'s: a journey names the answer file, so
    // one that cannot be read is that journey's own mistake and not anything a
    // user of `oneagentgraph` can cause. The `Ok` arm is what the structured
    // journeys in tests/e2e/dispatch.rs drive, in both directions — an answer
    // that satisfies its schema and one that does not.
    if let Some(path) = sentinel_path(prompt, "answer-file") {
        return match std::fs::read_to_string(&path) {
            Ok(document) => Ok(document.trim().to_string()),
            Err(err) => Err(format!(
                "cannot read the answer file {}: {err}",
                path.display()
            )),
        };
    }
    // llmlint: ignore-end[changed_behavior_has_e2e]
    // The project skill Claude Code would discover from its working directory,
    // answered as this turn's words. Beside `answer-file` for its reason — the
    // judge's prompt embeds the transcript, so this sentinel reaches that side
    // too — and *relative* on purpose where every other path here is absolute:
    // the directory it resolves against is the fact under test, which is the
    // far end of `oneharness run --cwd`, so a journey reading the transcript
    // learns which directory's skills the conversation was given. A name
    // rather than a path, so it cannot climb out of that directory.
    // llmlint: ignore-block[changed_behavior_has_e2e] the `Err` arm is the same
    // guard rail as `answer-file`'s: a journey names the skill, so one that
    // cannot be read under the directory the harness was started in is that
    // journey's own mistake and not anything a user of `oneagentgraph` can
    // cause. The `Ok` arm is what the two-party `dir` journeys in
    // tests/e2e/two_party.rs drive.
    if let Some(name) = sentinel(prompt, &format!("{MARK}project-skill=")) {
        if name.is_empty() || name.contains(['/', '\\']) || name == ".." {
            return Err(format!(
                "fake:project-skill must name one skill directory, got {name:?}"
            ));
        }
        let skill = std::path::Path::new(".claude")
            .join("skills")
            .join(&name)
            .join("SKILL.md");
        return match std::fs::read_to_string(&skill) {
            Ok(body) => Ok(body.trim().to_string()),
            Err(err) => Err(format!(
                "cannot read the project skill {} under {}: {err}",
                skill.display(),
                std::env::current_dir()
                    .map(|dir| dir.display().to_string())
                    .unwrap_or_default()
            )),
        };
    }
    // llmlint: ignore-end[changed_behavior_has_e2e]
    // A turn that ran, called its tool, and reported no words of its own. Beside
    // the two above rather than at the top, for their reason: the supervisor's
    // prompt embeds the transcript, so this sentinel arrives on that side too and
    // must not be read there.
    //
    // The stdout around it is untouched — the whole stream-json transcript, ids,
    // usage and all — because that is the point: raw output is protocol exhaust,
    // and a turn reporting no text is not a turn whose exhaust is its answer.
    if steers(prompt, "silent-reply") {
        return Ok(String::new());
    }
    if steers(prompt, "complete-now") {
        Ok(format!("done{}", canary("reply")))
    } else {
        Ok(format!("working on it{}", canary("reply")))
    }
}

/// The selection-shaped environment this invocation was spawned with.
///
/// Selected by name shape rather than a restated list, so a variable added to
/// either half of the seam is recorded without this file learning about it. This
/// process is the far end of the inheritance a per-side choice travels down —
/// the place the choice either arrived or did not.
fn selection_environment() -> String {
    let mut selection: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(name, _)| {
            name.ends_with("_HARNESSES")
                || name.ends_with("_MODEL")
                || name.ends_with("_MODE")
                || name.starts_with("ONEAGENTGRAPH_TEST_")
        })
        .collect();
    selection.sort();
    let map: serde_json::Map<String, Value> = selection
        .into_iter()
        .map(|(k, v)| (k, Value::String(v)))
        .collect();
    Value::Object(map).to_string()
}

/// The path one sentinel names, once it is one this process will act on.
///
/// Every path here arrives inside a prompt — text that reaches this process from
/// somewhere else — so all of them are checked the same way, whether they will be
/// written to or merely waited on: absolute, no parent reference, and a directory
/// that already exists. A journey names a file in its own temp directory, so a
/// sentinel that does not describe one is a mistake in the prompt rather than a
/// path to act on, and saying so on stderr is what turns it into a failure a
/// reader can diagnose instead of a journey that silently records nothing or
/// waits forever.
fn sentinel_path(prompt: &str, key: &str) -> Option<std::path::PathBuf> {
    let named = sentinel(prompt, &format!("{MARK}{key}="))?;
    named_path(&named, &format!("{MARK}{key}"))
}

/// One path this process was handed, once it is one it will act on.
///
/// The same bar wherever the path came from — a prompt sentinel or a variable —
/// because both reach this process from somewhere else: absolute, no parent
/// reference, and a directory that already exists.
fn named_path(named: &str, source: &str) -> Option<std::path::PathBuf> {
    let path = std::path::PathBuf::from(named);
    let usable = path.is_absolute()
        && !path
            .components()
            .any(|part| part == std::path::Component::ParentDir)
        && path.parent().is_some_and(std::path::Path::is_dir);
    if !usable {
        eprintln!(
            "fake-harness: {source} must name an absolute path in an existing directory, got \
             {named:?}"
        );
        return None;
    }
    Some(path)
}

/// Refuse `SIGTERM` when a journey asked this turn to, so that only a `SIGKILL`
/// can stop it.
///
/// This is the descendant a reap has to survive: asking politely is what a
/// process is free to decline, and a sweeper that only ever asks leaves the
/// declining ones running. The escalation past it is what this makes reachable.
#[cfg(unix)]
fn ignore_term() {
    if std::env::var("FAKE_HARNESS_IGNORE_TERM").is_ok_and(|value| value == "1") {
        // SAFETY: setting `SIGTERM` to `SIG_IGN` installs a disposition rather
        // than a handler, so no code runs in signal context and there is no
        // async-signal-safety obligation to meet.
        unsafe {
            libc::signal(libc::SIGTERM, libc::SIG_IGN);
        }
    }
}

/// Nothing to refuse: this platform's reap does not signal at all.
#[cfg(not(unix))]
fn ignore_term() {}

/// Record this launch, and fail it when a journey asked for the first `n` to
/// fail before the turn.
///
/// This is the shape a saturated host makes: the provider starts and exits
/// having published nothing, so oneharness records a non-zero result with no
/// tokens and no cost against it — which is exactly what tells a launch that
/// spent nothing apart from a turn somebody was billed for.
fn unavailable_launch() -> Option<std::process::ExitCode> {
    let launches = record_launch();
    let requested = std::env::var("FAKE_HARNESS_UNAVAILABLE_ATTEMPTS").unwrap_or_default();
    if requested.is_empty() {
        return None;
    }
    let Ok(unavailable) = requested.parse::<usize>() else {
        eprintln!(
            "fake-harness: FAKE_HARNESS_UNAVAILABLE_ATTEMPTS must be a count of launches, got \
             {requested:?}"
        );
        return Some(exit(2));
    };
    // Counting is what the refusal is decided on, so a journey that asked for
    // one without a log is asserting against a turn it never configured.
    let Some(launches) = launches else {
        eprintln!(
            "fake-harness: FAKE_HARNESS_UNAVAILABLE_ATTEMPTS needs a usable \
             FAKE_HARNESS_ATTEMPT_LOG to count launches against"
        );
        return Some(exit(2));
    };
    if launches > unavailable {
        return None;
    }
    eprintln!("fake-harness: the provider started and then failed (launch {launches})");
    Some(exit(1))
}

/// Append this launch to the log a journey named, and answer which launch it is.
fn record_launch() -> Option<usize> {
    let named = std::env::var("FAKE_HARNESS_ATTEMPT_LOG").ok()?;
    let path = named_path(&named, "FAKE_HARNESS_ATTEMPT_LOG")?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .ok()?;
    writeln!(file, "launch").ok()?;
    drop(file);
    Some(std::fs::read_to_string(&path).ok()?.lines().count())
}

/// Append one line to the path a sentinel named, when it named a usable one.
///
/// The line goes out in a single append, newline included. Concurrent launches
/// share these files — a panel's judges run at once — and `writeln!` with an
/// argument issues one write for the text and another for the newline, so a
/// second launch's record could land between them and splice two lines into one.
fn record(prompt: &str, key: &str, line: &str) {
    let Some(path) = sentinel_path(prompt, key) else {
        return;
    };
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let mut entry = line.replace('\n', "\\n");
        entry.push('\n');
        let _ = file.write_all(entry.as_bytes());
    }
}

/// The value of one `key=value` sentinel in the prompt, up to the next space.
fn sentinel(prompt: &str, key: &str) -> Option<String> {
    let at = prompt.find(key)? + key.len();
    let rest = &prompt[at..];
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    Some(rest[..end].to_string())
}

/// One argv flag's value.
fn flag(argv: &[String], name: &str) -> Option<String> {
    argv.iter()
        .position(|arg| arg == name)
        .and_then(|at| argv.get(at + 1))
        .cloned()
}

/// Write one NDJSON line, flushed, because a streamed turn is only useful if its
/// events arrive while it is still running.
fn emit(value: &Value) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}

/// Exit with a code `ExitCode` can carry.
fn exit(code: i32) -> std::process::ExitCode {
    std::process::ExitCode::from(u8::try_from(code).unwrap_or(1))
}
