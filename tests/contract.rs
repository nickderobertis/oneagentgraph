//! The committed contract drives the public types.
//!
//! Every fixture here is read out of `docs/contract.md` at compile time rather
//! than copied beside it, so the document and this crate's wire shapes cannot
//! drift: edit one without the other and this suite fails.
//!
//! The document's JSON example is a *shape* illustration — four of its scalars
//! are angle-bracketed placeholders or an alternation of the legal values — so
//! the envelope test substitutes exactly those four, asserting each placeholder
//! is still there before it does. A doc edit that renames a placeholder fails
//! here rather than silently skipping the substitution.

use std::collections::{BTreeMap, BTreeSet};

use oneagentgraph::cli::{MinAgeHours, DEFAULT_MIN_AGE_HOURS};
use oneagentgraph::config::{
    AgentSide, ConfigRef, GraphConfig, JudgeSide, Member, OneharnessMember, OnejudgeMember,
    PreTurn, Schedule, ScheduledNote, DEFAULT_PRE_TURN_SECONDS, FIRST_BACKGROUND_VERSION,
    FIRST_EVENT_FILTER_VERSION, FIRST_IDLE_COMPACT_VERSION, FIRST_PERSONA_CATALOG_VERSION,
    FIRST_PRE_TURN_VERSION, FIRST_REQUIRED_SKILLS_VERSION, FIRST_SCHEDULED_NOTE_VERSION,
    FIRST_SCHEMA_VERSION, FIRST_START_AFTER_VERSION, MAX_PRE_TURN_COMMANDS, MAX_PRE_TURN_SECONDS,
    SCHEMA_VERSION,
};
use oneagentgraph::error::{
    Error, EXIT_INVALID_CONFIG, EXIT_MEMBER_FAILED, EXIT_NO_CONTROLLABLE_TURN, EXIT_SUCCESS,
};
use oneagentgraph::event::{
    session_label, Artifact, AttemptedCandidate, Cause, ConversationCompacted,
    ConversationContinued, CronFired, CronReset, Dimensions, Disposition, Envelope, EventFilter,
    EventKind, FallbackAdvanced, JudgeVerdict, Labels, MatchFields, Matcher, MemberDied,
    MemberStarted, NoteAccepted, NoteAdmitted, NoteWithdrawn, OneharnessSession, Origin, Party,
    PreTurnContext, PreTurnOutcome, ResetCause, Role, Runner, Source, TurnActivity, TurnCompleted,
    TurnInterrupted, TurnMessage, TurnStarted, UndeliveredReason, Usage, VerdictWord,
    WithdrawnReason, ENVELOPE_VERSION, MAX_ACTIVITY_DETAIL_CHARS, MAX_PAYLOAD_TEXT_BYTES,
    MAX_SESSION_CHARS, ONEHARNESS_SESSION_ARTIFACT, SESSION_LABEL, SOURCE_WORD,
};
use oneagentgraph::judge_only::{Finding, FindingParts, UnmetDecision};
use oneagentgraph::liveness::{
    BACKGROUND_ENV, DEFAULT_HEARTBEAT_TIMEOUT, DEFAULT_STALL_TIMEOUT, HEARTBEAT_TIMEOUT_ENV,
    OWNER_LOCK_FILE, STALL_TIMEOUT_ENV,
};
use oneagentgraph::run::{CancelMode, RunId, Started};
use oneagentgraph::scratch::WORKING_PERCENT_OF_A_CORE;
use oneagentgraph::sweep::{
    families, Document, DOCUMENT_SCHEMA_VERSION, RUNS_FAMILY, TEMP_FAMILY, VERB,
};
use serde_json::{json, Value};

/// The approved contract itself.
const CONTRACT: &str = include_str!("../docs/contract.md");
/// The package-front example must name the same current graph schema.
const README: &str = include_str!("../README.md");

/// Every variant of [`EventKind`], so the doc-derived list below is checked in
/// both directions: a kind the document forgets, and a kind the crate forgets.
const ALL_EVENT_KINDS: &[EventKind] = &[
    EventKind::GraphStarted,
    EventKind::MemberStarted,
    EventKind::ConversationContinued,
    EventKind::ConversationCompacted,
    EventKind::PreTurnContext,
    EventKind::TurnStarted,
    EventKind::TurnActivity,
    EventKind::TurnMessage,
    EventKind::TurnCompleted,
    EventKind::JudgeDecided,
    EventKind::TurnInterrupted,
    EventKind::NoteAdmitted,
    EventKind::NoteWithdrawn,
    EventKind::MemberHeartbeat,
    EventKind::FallbackAdvanced,
    EventKind::OneharnessSession,
    EventKind::MemberDied,
    EventKind::CronFired,
    EventKind::CronReset,
    EventKind::MemberSettled,
    EventKind::JudgeVerdict,
    EventKind::GraphSettled,
];

/// The fenced blocks in the contract carrying the given info string. The CLI
/// usage block carries none, so an empty `language` selects it — which means the
/// scanner has to track whether it is *inside* a block rather than matching the
/// opening fence, or every closing fence would open an unlabelled one.
fn fenced_blocks(language: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut open: Option<String> = None;
    let mut body = String::new();
    for line in CONTRACT.lines() {
        match &open {
            Some(info) => {
                if line.trim_end() == "```" {
                    if info == language {
                        blocks.push(std::mem::take(&mut body));
                    }
                    body.clear();
                    open = None;
                } else {
                    body.push_str(line);
                    body.push('\n');
                }
            }
            None => {
                if let Some(info) = line.trim_end().strip_prefix("```") {
                    open = Some(info.trim().to_string());
                    body.clear();
                }
            }
        }
    }
    assert!(open.is_none(), "unterminated ``` block in docs/contract.md");
    blocks
}

/// The one fenced block in the contract carrying the given info string.
fn fenced_block(language: &str) -> String {
    let blocks = fenced_blocks(language);
    assert_eq!(
        blocks.len(),
        1,
        "expected exactly one ```{language} block in docs/contract.md, found {}",
        blocks.len()
    );
    blocks.into_iter().next().expect("one block")
}

/// Every `` `backticked` `` token in the contract.
fn backticked() -> Vec<String> {
    backticked_in(CONTRACT)
}

/// The same, over one passage of it.
fn backticked_in(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('`') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find('`') else { break };
        out.push(rest[..close].to_string());
        rest = &rest[close + 1..];
    }
    out
}

/// Replace one placeholder scalar in the doc's envelope example, asserting it
/// was there to replace.
fn substitute(example: &mut Value, field: &str, placeholder: &str, concrete: Value) {
    let slot = example
        .get_mut(field)
        .unwrap_or_else(|| panic!("the envelope example has no `{field}` field"));
    assert_eq!(
        slot,
        &Value::String(placeholder.to_string()),
        "the envelope example's `{field}` placeholder moved; update this substitution"
    );
    *slot = concrete;
}

/// The doc's envelope example with its four placeholder scalars made concrete.
fn envelope_example() -> Value {
    let mut example: Value =
        serde_json::from_str(&fenced_block("json")).expect("the envelope example is not JSON");
    substitute(
        &mut example,
        "ts",
        "<RFC3339, millisecond, UTC>",
        json!("2026-08-07T12:34:56.789Z"),
    );
    substitute(
        &mut example,
        "stream",
        "<unique id per producing process>",
        json!("oneagentgraph-4f2a"),
    );
    substitute(
        &mut example,
        "source",
        "<producing library>",
        json!(SOURCE_WORD),
    );
    substitute(
        &mut example,
        "kind",
        "<event kind>",
        json!("member-started"),
    );
    example
}

#[test]
fn the_documented_envelope_round_trips_through_the_public_type() {
    let example = envelope_example();

    let envelope: Envelope =
        serde_json::from_value(example.clone()).expect("the documented envelope does not parse");

    assert_eq!(envelope.v, ENVELOPE_VERSION);
    assert_eq!(envelope.seq, 42);
    assert_eq!(envelope.source, Source::from(SOURCE_WORD));
    assert_eq!(envelope.kind, EventKind::MemberStarted);
    assert_eq!(envelope.labels.run_id.as_deref(), Some("R"));
    assert_eq!(envelope.labels.round, Some(2));
    assert_eq!(envelope.labels.node.as_deref(), Some("service"));
    assert_eq!(envelope.labels.step.as_deref(), Some("implement"));
    assert_eq!(envelope.labels.member.as_deref(), Some("worker"));
    assert_eq!(envelope.labels.persona.as_deref(), Some("engineer"));
    assert!(envelope.labels.extra.is_empty(), "no extras in the example");
    assert!(
        envelope.payload.is_empty(),
        "the example's payload is empty"
    );
    assert_eq!(
        envelope.artifacts,
        vec![Artifact {
            id: "a-91".to_string(),
            kind: "log".to_string(),
            bytes: 21_400,
        }]
    );

    let round_tripped = serde_json::to_value(&envelope).expect("the envelope does not serialize");
    assert_eq!(
        round_tripped, example,
        "serializing the parsed envelope must reproduce the documented shape"
    );
}

#[test]
fn free_form_labels_survive_a_round_trip_beside_the_reserved_ones() {
    let mut example = envelope_example();
    example["labels"]["workstream"] = json!("contract");

    let envelope: Envelope =
        serde_json::from_value(example.clone()).expect("an extra label must be accepted");
    assert_eq!(
        envelope.labels.extra.get("workstream"),
        Some(&json!("contract")),
        "an unreserved label belongs in `extra`, not dropped"
    );
    assert_eq!(
        serde_json::to_value(&envelope).expect("serializes"),
        example,
        "an enricher's extra label must come back out unrewritten"
    );
}

#[test]
fn an_envelope_with_an_unknown_field_is_rejected() {
    let mut example = envelope_example();
    example["stage"] = json!("verify");

    let error = serde_json::from_value::<Envelope>(example)
        .expect_err("an unknown envelope field must not be silently dropped");
    assert!(
        error.to_string().contains("stage"),
        "the error should name the offending field, got: {error}"
    );
}

#[test]
fn the_documented_source_is_the_open_word_this_crate_stamps_one_of() {
    assert!(
        CONTRACT
            .contains("this crate stamps exactly one of them, `agentgraph` (`event::SOURCE_WORD`)"),
        "the contract no longer says which word this crate stamps where this test reads it"
    );
    assert_eq!(SOURCE_WORD, "agentgraph");

    // Open: a sibling's word reads back as itself rather than being refused,
    // which is what lets a filter naming one cross into this crate untouched.
    for name in ["agentgraph", "vcs", "pipeline", "a-library-not-yet-written"] {
        let source: Source = serde_json::from_value(json!(name))
            .unwrap_or_else(|_| panic!("source `{name}` does not parse"));
        assert_eq!(source.as_str(), name);
        assert_eq!(
            serde_json::to_value(&source).expect("serializes"),
            json!(name)
        );
    }
}

/// Every liveness rule this build can die by.
///
/// The one other closed set the contract spells in kebab case, so it has to be
/// separated from the event kinds below — and asserting it here is what makes the
/// separation honest rather than a filter that quietly drops a kind.
const ALL_RULES: &[oneagentgraph::member::Rule] = &[
    oneagentgraph::member::Rule::Unstartable,
    oneagentgraph::member::Rule::Signalled,
    oneagentgraph::member::Rule::ProviderFailure,
    oneagentgraph::member::Rule::Heartbeat,
    oneagentgraph::member::Rule::Activity,
];

#[test]
fn the_documented_rules_are_the_ones_a_member_can_die_by() {
    let documented: BTreeSet<String> = backticked()
        .into_iter()
        .filter(|token| ALL_RULES.iter().any(|rule| rule.as_str() == token))
        .collect();
    let taken: BTreeSet<String> = ALL_RULES
        .iter()
        .map(|rule| rule.as_str().to_string())
        .collect();
    assert_eq!(
        documented, taken,
        "the contract and this build disagree about the liveness rules a member dies by"
    );
    for rule in ALL_RULES {
        assert_eq!(
            oneagentgraph::member::Rule::named(rule.as_str()),
            Some(*rule),
            "a documented rule this build cannot read back is one a run record cannot carry"
        );
    }
}

#[test]
fn the_event_kinds_paragraph_names_exactly_the_event_kind_variants() {
    // The kinds are the kebab-case-with-a-dash tokens in the contract's
    // backticks; the payload fields beside them (`rule`, `cause`, `detail`,
    // `exit_code`, `stderr_tail`) are single words or snake_case. The liveness
    // rules are the one other kebab-case set, and they are checked against this
    // build in `the_documented_rules_are_the_ones_a_member_can_die_by` above —
    // so excluding them here drops nothing unproven.
    let documented: BTreeSet<String> = backticked()
        .into_iter()
        .filter(|token| {
            token.contains('-')
                && token.chars().all(|c| c.is_ascii_lowercase() || c == '-')
                && !token.starts_with('-')
                && !token.ends_with('-')
                && !ALL_RULES.iter().any(|rule| rule.as_str() == token)
                // A sealed interrupt's outcomes are the one other kebab-case
                // set, held to this build by
                // `the_documented_sealed_members_are_what_this_build_declares`.
                && token != "no-turn"
        })
        .collect();

    let implemented: BTreeSet<String> = ALL_EVENT_KINDS
        .iter()
        .map(|kind| {
            serde_json::to_value(kind)
                .expect("serializes")
                .as_str()
                .expect("a string")
                .to_string()
        })
        .collect();

    assert_eq!(
        documented, implemented,
        "every documented event kind must be a variant, and every variant documented"
    );
    for name in &documented {
        let kind: EventKind = serde_json::from_value(json!(name))
            .unwrap_or_else(|_| panic!("documented kind `{name}` does not parse"));
        assert_eq!(
            serde_json::to_value(kind).expect("serializes"),
            json!(name),
            "`{name}` must round-trip"
        );
    }
}

#[test]
fn a_turn_activity_payload_carries_the_documented_call_or_observation() {
    assert!(
        CONTRACT.contains(
            "one tool call, the observation answering one, or one of the agent's own finished \
             `message` or `reasoning` items: kind, name, 160-char detail, the `output` a result \
             returned — or, for a `message` or `reasoning` item, its text, with no `name` and no \
             `tool_call_id` — the `tool_call_id` joining a call and its result, and the `index`, \
             which counts every kind, so tool calls are counted by `kind` rather than by `index`"
        ),
        "the contract no longer describes the turn-activity payload this test pins"
    );

    let call = TurnActivity {
        domain: None,
        chars: None,
        category: None,
        transcript: None,
        kind: "tool_call".to_string(),
        name: Some("Bash".to_string()),
        detail: Some("cargo test --locked".to_string()),
        truncated: false,
        output: None,
        output_truncated: false,
        tool_call_id: Some("t1".to_string()),
        index: 0,
    };
    assert_eq!(
        serde_json::to_value(&call).expect("serializes"),
        json!({"kind": "tool_call", "name": "Bash", "detail": "cargo test --locked",
               "tool_call_id": "t1", "index": 0}),
        "an untruncated call must carry neither truncation flag, and no `output`"
    );

    // The observation answering it: no name of its own, joined by the same id.
    // `name` is serialized as `null` rather than omitted, so a consumer meets one
    // shape whichever kind of activity it reads.
    let result = TurnActivity {
        transcript: None,
        kind: "tool_result".to_string(),
        name: None,
        detail: Some(String::new()),
        output: Some(String::new()),
        ..call.clone()
    };
    assert_eq!(
        serde_json::to_value(&result).expect("serializes"),
        json!({"kind": "tool_result", "name": Value::Null, "detail": "", "output": "",
               "tool_call_id": "t1", "index": 0}),
        "an observation that was genuinely empty must be distinguishable from an absent one"
    );

    // A harness that exposed no identity for the call **omits** the field rather
    // than nulling it, which is where it differs from `name`: a party that could
    // not be named is a fact about the event, an identity nobody published is
    // nothing to say.
    let anonymous = TurnActivity {
        transcript: None,
        tool_call_id: None,
        ..call.clone()
    };
    let serialized = serde_json::to_value(&anonymous).expect("serializes");
    assert!(
        !serialized
            .as_object()
            .expect("an object")
            .contains_key("tool_call_id"),
        "an identity nobody published was written as one: {serialized}"
    );
    assert_eq!(
        serde_json::from_value::<TurnActivity>(serialized).expect("parses"),
        anonymous,
        "an omitted identity must read back as absent"
    );
    assert!(
        carries_name(&anonymous) && carries_name(&result),
        "`name` must stay on the wire whether or not the event has one"
    );

    // The agent's own words: their own kind, their text in `output`, no name and
    // no call identity — never a tool call — and an `index` that counts them, so
    // the call after them is not at the next index a count of calls would give.
    let words = TurnActivity {
        transcript: None,
        kind: "message".to_string(),
        name: None,
        detail: Some(String::new()),
        output: Some("Running the gate first.".to_string()),
        tool_call_id: None,
        index: 1,
        ..call.clone()
    };
    let serialized = serde_json::to_value(&words).expect("serializes");
    assert_eq!(
        serialized,
        json!({"kind": "message", "name": Value::Null, "detail": "",
               "output": "Running the gate first.", "index": 1}),
        "the agent's words must read as themselves, not as a call"
    );
    assert_eq!(
        serde_json::from_value::<TurnActivity>(serialized).expect("parses"),
        words
    );

    let cut = TurnActivity {
        transcript: None,
        detail: Some("x".repeat(MAX_ACTIVITY_DETAIL_CHARS)),
        truncated: true,
        output: Some("y".repeat(MAX_PAYLOAD_TEXT_BYTES)),
        output_truncated: true,
        ..call
    };
    let serialized = serde_json::to_value(&cut).expect("serializes");
    assert_eq!(
        (&serialized["truncated"], &serialized["output_truncated"]),
        (&json!(true), &json!(true)),
        "a payload cut to its bound must say so, per field"
    );
    assert_eq!(
        serde_json::from_value::<TurnActivity>(serialized).expect("parses"),
        cut,
        "the turn-activity payload must round-trip"
    );
}

/// Whether one activity payload writes a `name` key at all — it must, whether or
/// not the event has one, so a consumer meets a single shape.
fn carries_name(activity: &TurnActivity) -> bool {
    serde_json::to_value(activity)
        .expect("serializes")
        .as_object()
        .expect("an object")
        .contains_key("name")
}

/// `turn-started` names the turn, who takes it, what it was asked, and when it
/// began — the four the contract lists.
#[test]
fn a_turn_started_payload_names_the_turn_and_what_it_answers() {
    assert!(
        CONTRACT.contains(
            "`turn-started` (`turn`, the `role` that takes it — `assistant`, `user` or `system` \
             — the `instruction` that turn answers, and `started_at`)"
        ),
        "the contract no longer describes the turn-started payload this test pins"
    );
    // The closed set of parties, held against the only thing that mints one.
    assert_eq!(
        [Party::Assistant, Party::User, Party::System].map(Party::as_str),
        ["assistant", "user", "system"],
        "a party this build publishes is not one the contract names"
    );

    let started = TurnStarted {
        domain: None,
        transcript: None,
        turn: 3,
        role: "assistant".to_string(),
        instruction: Some("verify it before you call it done".to_string()),
        instruction_truncated: false,
        started_at: "2026-08-21T09:15:02.847Z".to_string(),
        origin: None,
    };
    assert_eq!(
        serde_json::to_value(&started).expect("serializes"),
        json!({"turn": 3, "role": "assistant",
               "instruction": "verify it before you call it done",
               "started_at": "2026-08-21T09:15:02.847Z"}),
        "an unbounded instruction must not carry a truncation flag"
    );
    let cut = TurnStarted {
        transcript: None,
        instruction_truncated: true,
        ..started.clone()
    };
    let serialized = serde_json::to_value(&cut).expect("serializes");
    assert_eq!(serialized["instruction_truncated"], json!(true));
    assert_eq!(
        serde_json::from_value::<TurnStarted>(serialized).expect("parses"),
        cut
    );

    // The whole of what a stamped instruction adds, and the whole of what an
    // unstamped one keeps.
    let stamped = TurnStarted {
        transcript: None,
        origin: Some(Origin::Delivered),
        ..started.clone()
    };
    assert_eq!(
        serde_json::to_value(&stamped).expect("serializes")["origin"],
        json!("delivered")
    );
    assert_eq!(
        serde_json::from_value::<TurnStarted>(serde_json::to_value(&stamped).expect("serializes"))
            .expect("parses"),
        stamped
    );
    assert_unstamped::<TurnStarted>(&started);
}

/// Every value the field takes, in the one spelling a consumer reads it by.
///
/// Held against [`Origin::as_str`], which is the only thing that mints one, so a
/// value renamed here is a compile-and-test failure rather than a spelling nobody
/// notices.
#[test]
fn an_origin_names_the_three_authors_a_turn_can_have_and_no_fourth() {
    for (origin, wire) in [
        (Origin::Task, "task"),
        (Origin::Supervisor, "supervisor"),
        (Origin::Delivered, "delivered"),
    ] {
        assert_eq!(origin.as_str(), wire);
        assert_eq!(
            serde_json::to_value(origin).expect("serializes"),
            json!(wire)
        );
        assert_eq!(
            serde_json::from_value::<Origin>(json!(wire)).expect("parses"),
            origin
        );
    }
    // Absent is not a fourth value, so nothing else parses into one: a consumer
    // meeting a spelling this build has not heard of has no origin, never a
    // defaulted one.
    assert!(serde_json::from_value::<Origin>(json!("operator")).is_err());
}

/// A payload whose `origin` is absent writes no key for it and reads back with
/// none — the two halves of what keeps this addition non-breaking.
///
/// The serialized side is what makes an envelope from a producer that never sets
/// the field byte-identical to one written before it existed; the parsed side is
/// what makes an older producer's envelope readable by a newer consumer, which
/// `deny_unknown_fields` would otherwise be the whole story about.
fn assert_unstamped<T>(unstamped: &T)
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let serialized = serde_json::to_value(unstamped).expect("serializes");
    assert_eq!(
        serialized.as_object().expect("an object").get("origin"),
        None,
        "an unstamped payload wrote an origin key: {serialized}"
    );
    assert_eq!(
        &serde_json::from_value::<T>(serialized).expect("parses"),
        unstamped,
        "a payload with no origin did not round-trip"
    );
}

/// `turn-message` carries one party's own words, attributed to the turn and the
/// role a consumer renders them under.
#[test]
fn a_turn_message_payload_carries_one_partys_own_words() {
    assert!(
        CONTRACT.contains(
            "`turn-message` (one party's own words for a turn: `turn`, `role`, \
                           `text`)"
        ),
        "the contract no longer describes the turn-message payload this test pins"
    );

    let message = TurnMessage {
        domain: None,
        chars: None,
        transcript: None,
        turn: 1,
        role: "assistant".to_string(),
        text: Some("done".to_string()),
        truncated: false,
        origin: None,
    };
    assert_eq!(
        serde_json::to_value(&message).expect("serializes"),
        json!({"turn": 1, "role": "assistant", "text": "done"})
    );
    let cut = TurnMessage {
        transcript: None,
        text: Some("x".repeat(MAX_PAYLOAD_TEXT_BYTES)),
        truncated: true,
        ..message.clone()
    };
    let serialized = serde_json::to_value(&cut).expect("serializes");
    assert_eq!(serialized["truncated"], json!(true));
    assert_eq!(
        serde_json::from_value::<TurnMessage>(serialized).expect("parses"),
        cut
    );

    let stamped = TurnMessage {
        transcript: None,
        origin: Some(Origin::Supervisor),
        ..message.clone()
    };
    assert_eq!(
        serde_json::to_value(&stamped).expect("serializes")["origin"],
        json!("supervisor")
    );
    assert_eq!(
        serde_json::from_value::<TurnMessage>(serde_json::to_value(&stamped).expect("serializes"))
            .expect("parses"),
        stamped
    );
    assert_unstamped::<TurnMessage>(&message);
}

#[test]
fn a_turn_completed_payload_carries_one_turns_own_usage() {
    assert!(
        CONTRACT.contains(
            "`turn-completed` (**one turn**: `turn`, `role`, `started_at`, `finished_at`, and \
             that turn's own usage — input/output tokens, cache reads and writes, cost in USD)"
        ),
        "the contract no longer describes the turn-completed payload this test pins"
    );

    let completed = TurnCompleted {
        domain: None,
        turn: 2,
        role: "user".to_string(),
        usage: Usage {
            input_tokens: Some(12_000),
            output_tokens: Some(900),
            cache_read_tokens: Some(8_000),
            cache_write_tokens: Some(1_500),
            cost_usd: Some(0.42),
        },
        started_at: "2026-08-21T09:15:02.847Z".to_string(),
        finished_at: "2026-08-21T09:16:11.002Z".to_string(),
    };
    let serialized = serde_json::to_value(&completed).expect("serializes");
    assert_eq!(
        serialized,
        json!({"turn": 2, "role": "user", "usage": {
            "input_tokens": 12_000,
            "output_tokens": 900,
            "cache_read_tokens": 8_000,
            "cache_write_tokens": 1_500,
            "cost_usd": 0.42,
        },
        "started_at": "2026-08-21T09:15:02.847Z",
        "finished_at": "2026-08-21T09:16:11.002Z"})
    );
    assert_eq!(
        serde_json::from_value::<TurnCompleted>(serialized).expect("parses"),
        completed
    );

    // A provider that reported nothing leaves an empty object, never zeroes: a
    // turn that cost nothing is a different fact from one nobody accounted for.
    let unreported = TurnCompleted {
        usage: Usage::default(),
        ..completed
    };
    assert_eq!(
        serde_json::to_value(&unreported).expect("serializes")["usage"],
        json!({})
    );
}

/// The declared usage is field for field with the object this crate actually
/// publishes, and declares nothing the wire has never carried.
///
/// Both directions, against **both** upstreams whose accounting reaches this
/// stream: onejudge hands a two-party member's per-turn usage over, oneharness a
/// single-sided member's, and the two are the same shape. Driven through their
/// own serialization rather than a restated field list, so a rename upstream
/// fails here — and the struct literal below fails to *compile* if a field is
/// added on this side, which is the direction that let `duration` sit in the
/// contract for a release without ever being on the wire.
#[test]
fn the_declared_usage_is_field_for_field_with_what_this_crate_publishes() {
    let mine = Usage {
        input_tokens: Some(12_000),
        output_tokens: Some(900),
        cache_read_tokens: Some(8_000),
        cache_write_tokens: Some(1_500),
        cost_usd: Some(0.42),
    };
    let keys = |value: &Value| -> BTreeSet<String> {
        value
            .as_object()
            .expect("an object")
            .keys()
            .cloned()
            .collect()
    };
    let ours = serde_json::to_value(&mine).expect("serializes");

    let judged = serde_json::to_value(onejudge::Usage {
        input_tokens: Some(12_000),
        output_tokens: Some(900),
        cache_read_tokens: Some(8_000),
        cache_write_tokens: Some(1_500),
        cost_usd: Some(0.42),
    })
    .expect("serializes");
    assert_eq!(
        keys(&ours),
        keys(&judged),
        "the declared usage no longer describes onejudge's own"
    );
    assert_eq!(
        ours, judged,
        "a figure this crate re-spells is a figure a consumer cannot join"
    );

    let harnessed = serde_json::to_value(oneharness_core::domain::signals::Usage {
        input_tokens: Some(12_000),
        output_tokens: Some(900),
        cache_read_tokens: Some(8_000),
        cache_write_tokens: Some(1_500),
        cost_usd: Some(0.42),
    })
    .expect("serializes");
    assert_eq!(
        keys(&ours),
        keys(&harnessed),
        "the declared usage no longer describes oneharness's own"
    );

    // And a figure nobody reported is absent rather than zero.
    assert_eq!(
        serde_json::to_value(Usage::default()).expect("serializes"),
        json!({})
    );
}

/// `turn-interrupted` carries the four fields the contract names, and `reason`
/// is present exactly when the redirection did not land — a served interrupt that
/// carried one would let a consumer read a success as a refusal.
#[test]
fn a_turn_interrupted_payload_names_the_member_and_whether_it_landed() {
    assert!(
        CONTRACT.contains(
            "(`member`, `delivered`, `input_bytes`, and the `reason` a delivery that did not land \
             names)"
        ),
        "the contract no longer describes the turn-interrupted payload this test pins"
    );

    let delivered = TurnInterrupted {
        outcome: None,
        domain: None,
        member: "worker".to_string(),
        delivered: true,
        input_bytes: 31,
        reason: None,
        truncated: false,
        offer: None,
        accepted: None,
        party: None,
    };
    let serialized = serde_json::to_value(&delivered).expect("serializes");
    assert_eq!(
        serialized,
        json!({"member": "worker", "delivered": true, "input_bytes": 31})
    );
    assert_eq!(
        serde_json::from_value::<TurnInterrupted>(serialized).expect("parses"),
        delivered
    );

    let refused = TurnInterrupted {
        outcome: None,
        domain: None,
        member: "worker".to_string(),
        delivered: false,
        input_bytes: 0,
        reason: Some("the member is between turns".to_string()),
        truncated: false,
        offer: None,
        accepted: None,
        party: None,
    };
    let serialized = serde_json::to_value(&refused).expect("serializes");
    assert_eq!(serialized["reason"], json!("the member is between turns"));
    assert_eq!(
        serde_json::from_value::<TurnInterrupted>(serialized).expect("parses"),
        refused
    );
}

/// The three note payloads are exactly what the contract shows, each driven
/// through the type this build publishes — and an answer to an offered note
/// carries `accepted` and `party` only when it was accepted, so a turn-end
/// delivery and an interrupted one read apart on `accepted` while `delivered`
/// stays the boolean every consumer already reads.
/// The scheduled-note payload fields — `scheduled_note`, `undelivered`, `cause`
/// — and the two new withdrawal reasons are what the contract shows, each
/// driven through the type this build publishes and parsed back; and a payload
/// naming none of them serializes exactly as it did before they existed.
#[test]
fn the_documented_scheduled_note_payloads_round_trip_and_older_shapes_are_unchanged() {
    let documented = |name: &str| -> Value {
        serde_json::from_str(&fenced_block(name)).unwrap_or_else(|err| panic!("{name}: {err}"))
    };

    let admitted: NoteAdmitted = serde_json::from_value(documented("json note-admitted-scheduled"))
        .expect("a scheduled note-admitted parses");
    assert_eq!(admitted.scheduled_note.as_deref(), Some("progress-report"));
    assert_eq!(
        serde_json::to_value(&admitted).expect("serializes"),
        documented("json note-admitted-scheduled")
    );
    let unscheduled: NoteAdmitted =
        serde_json::from_value(documented("json note-admitted")).expect("parses");
    assert_eq!(unscheduled.scheduled_note, None);
    assert!(
        serde_json::to_value(&unscheduled)
            .expect("serializes")
            .get("scheduled_note")
            .is_none(),
        "a caller's note gained a key an older consumer would not expect"
    );

    let withdrawn: NoteWithdrawn =
        serde_json::from_value(documented("json note-withdrawn-scheduled")).expect("parses");
    assert_eq!(withdrawn.reason, WithdrawnReason::Superseded);
    assert_eq!(withdrawn.scheduled_note.as_deref(), Some("progress-report"));
    assert_eq!(
        withdrawn.offer, admitted.offer,
        "the two examples name one copy"
    );
    assert_eq!(
        serde_json::to_value(&withdrawn).expect("serializes"),
        documented("json note-withdrawn-scheduled")
    );

    let fired: CronFired =
        serde_json::from_value(documented("json cron-fired-undelivered")).expect("parses");
    assert_eq!(fired.scheduled_note.as_deref(), Some("progress-report"));
    assert_eq!(
        fired.undelivered,
        Some(UndeliveredReason::ConversationCompleted)
    );
    assert_eq!(
        serde_json::to_value(&fired).expect("serializes"),
        documented("json cron-fired-undelivered")
    );
    for (undelivered, reason, word) in [
        (
            oneagentgraph::note::Undelivered::ConversationCompleted {
                completion_reason: "done".to_string(),
            },
            UndeliveredReason::ConversationCompleted,
            "conversation-completed",
        ),
        (
            oneagentgraph::note::Undelivered::MemberSettled {
                outcome: "capped".to_string(),
            },
            UndeliveredReason::MemberSettled,
            "member-settled",
        ),
        (
            oneagentgraph::note::Undelivered::NoConversation {
                reason: "never ran".to_string(),
            },
            UndeliveredReason::NoConversation,
            "no-conversation",
        ),
    ] {
        assert_eq!(UndeliveredReason::of(&undelivered), reason);
        assert_eq!(
            serde_json::to_value(reason).expect("serializes"),
            json!(word)
        );
        // Unbackticked, as the contract writes every payload word that is
        // kebab-case and not an event kind — `accepted`'s among them.
        assert!(
            CONTRACT.contains(word),
            "the contract does not name the `{word}` refusal"
        );
    }

    let reset: CronReset =
        serde_json::from_value(documented("json cron-reset-caused")).expect("parses");
    let cause = ResetCause {
        source: "pipeline".to_string(),
        kind: "planner-surfaced".to_string(),
        seq: 42,
        stream: "pipeline-run-1".to_string(),
    };
    assert_eq!(reset.cause.as_ref(), Some(&cause));
    assert_eq!(
        serde_json::to_value(&reset).expect("serializes"),
        documented("json cron-reset-caused")
    );
    // The cause names the envelope it came from by the words it arrived with.
    let foreign: Envelope = serde_json::from_value(json!({
        "v": 1, "ts": "2026-11-08T00:00:00.000Z", "stream": "pipeline-run-1", "seq": 42,
        "source": "pipeline", "kind": "planner-surfaced", "labels": {}, "payload": {}
    }))
    .expect("another producer's envelope reads");
    assert_eq!(ResetCause::of(&foreign), cause);

    // A member's own firing, and a reset naming no cause, are what they always
    // were on the wire.
    assert_eq!(
        serde_json::to_value(CronFired::default()).expect("serializes"),
        json!({})
    );
    assert_eq!(
        serde_json::to_value(CronReset::default()).expect("serializes"),
        json!({})
    );
    for field in ["scheduled_note", "undelivered", "cause", "seq", "stream"] {
        assert!(
            CONTRACT.contains(&format!("`{field}`")),
            "the contract no longer names `{field}`"
        );
    }
}

/// A run names the stream it follows through `run::Request::follow_events` and
/// `--follow-events`.
#[test]
fn a_run_names_the_stream_it_follows() {
    use clap::Parser as _;
    let request = oneagentgraph::run::Request {
        graph: ConfigRef("./graph.yaml".to_string()),
        task: None,
        dir: std::path::PathBuf::from("."),
        labels: Vec::new(),
        overrides: Vec::new(),
        filter: None,
        state_dir: std::path::PathBuf::from("/state"),
        oneharness_bin: "oneharness".to_string(),
        follow_events: Some(std::path::PathBuf::from("/runs/pipeline/events.jsonl")),
        continues: None,
    };
    assert_eq!(
        request.follow_events.as_deref(),
        Some(std::path::Path::new("/runs/pipeline/events.jsonl"))
    );
    assert!(
        CONTRACT.contains("`run::Request::follow_events: Option<PathBuf>`"),
        "the contract no longer names the request's field"
    );

    let cli = oneagentgraph::cli::Cli::try_parse_from([
        "oneagentgraph",
        "run",
        "./graph.yaml",
        "--follow-events",
        "/runs/pipeline/events.jsonl",
    ])
    .expect("the flag parses");
    let oneagentgraph::cli::Command::Run(args) = cli.command else {
        panic!("a run")
    };
    assert_eq!(
        args.follow_events.as_deref(),
        Some(std::path::Path::new("/runs/pipeline/events.jsonl"))
    );
    assert!(fenced_block("").contains("[--follow-events PATH]"));
}

/// A run names the earlier run it continues, and every continuing member says
/// how its agent side started: the request field, the two flags and the
/// payload are the ones the contract declares, field for field and type for
/// type, and the documented example reads back through the payload type.
#[test]
fn the_documented_continuation_surface_is_the_one_this_build_exports() {
    use clap::Parser as _;
    use oneagentgraph::run::Continues;

    let earlier = RunId::parse("node-scope-1792401955594-3399723").expect("a run id");
    let request = oneagentgraph::run::Request {
        graph: ConfigRef("./graph.yaml".to_string()),
        task: None,
        dir: std::path::PathBuf::from("."),
        labels: Vec::new(),
        overrides: Vec::new(),
        filter: None,
        state_dir: std::path::PathBuf::from("/state"),
        oneharness_bin: "oneharness".to_string(),
        follow_events: None,
        continues: Some(Continues {
            run: earlier.clone(),
            compact_above_tokens: Some(150_000),
        }),
    };
    // Destructured whole, so a field the contract does not name — or one it
    // names with another type — fails to compile here.
    let Some(Continues {
        run,
        compact_above_tokens,
    }) = request.continues
    else {
        panic!("the request continues a run")
    };
    let (_, _): (RunId, Option<u64>) = (run, compact_above_tokens);
    assert!(CONTRACT.contains("`run::Request::continues: Option<Continues>`"));
    let declared = fenced_block("rust continues");
    assert!(declared.contains(
        "pub struct Continues { pub run: RunId, pub compact_above_tokens: Option<u64> }"
    ));
    assert!(declared.contains(
        "pub struct ConversationContinued { pub member: String, pub from_run: RunId, pub \
         status: String, pub reason: Option<String>, pub context_tokens: Option<u64>, pub \
         context_tokens_after: Option<u64> }"
    ));

    let documented: Value = serde_json::from_str(&fenced_block("json conversation-continued"))
        .expect("the documented payload is JSON");
    let payload: ConversationContinued =
        serde_json::from_value(documented.clone()).expect("the documented payload reads");
    let ConversationContinued {
        member,
        from_run,
        status,
        reason,
        context_tokens,
        context_tokens_after,
        truncated,
        domain,
    } = payload.clone();
    let _: Option<String> = domain;
    let _: (
        String,
        RunId,
        String,
        Option<String>,
        Option<u64>,
        Option<u64>,
        bool,
    ) = (
        member,
        from_run,
        status.clone(),
        reason,
        context_tokens,
        context_tokens_after,
        truncated,
    );
    assert_eq!(
        serde_json::to_value(&payload).expect("serializes"),
        documented
    );
    // The three statuses are the constants this build writes, and the
    // paragraph names exactly those.
    let paragraph = CONTRACT
        .lines()
        .find(|line| line.starts_with("- **Continuing an earlier run.**"))
        .expect("the contract declares continuing a run");
    let words = backticked_in(paragraph);
    for status in [
        oneagentgraph::event::CONTINUED,
        oneagentgraph::event::COMPACTED,
        oneagentgraph::event::FRESH,
    ] {
        assert!(
            words.contains(&status.to_string()),
            "`{status}` is undocumented"
        );
    }
    assert!(
        words.contains(&status),
        "the example's status is not a documented one"
    );
    assert_eq!(
        EventKind::from_wire("conversation-continued"),
        Some(EventKind::ConversationContinued)
    );

    let parsed = oneagentgraph::cli::Cli::try_parse_from([
        "oneagentgraph",
        "run",
        "./graph.yaml",
        "--continues",
        earlier.as_str(),
        "--compact-above-tokens",
        "150000",
    ])
    .expect("the flags parse");
    let oneagentgraph::cli::Command::Run(args) = parsed.command else {
        panic!("a run")
    };
    assert_eq!(args.continues.as_deref(), Some(earlier.as_str()));
    assert_eq!(args.compact_above_tokens, Some(150_000));
    assert!(
        oneagentgraph::cli::Cli::try_parse_from([
            "oneagentgraph",
            "run",
            "./graph.yaml",
            "--compact-above-tokens",
            "150000",
        ])
        .is_err(),
        "a threshold without --continues parsed"
    );
    assert!(fenced_block("").contains("[--continues RUN_ID [--compact-above-tokens N]]"));
}

/// `reset_on` is the one way a clock restarts, and the contract says the other
/// way is gone: a `Schedule` is built from every field it has — `resettable`
/// is not among them — `run::Signal` is matched exhaustively with `Trigger` its
/// one variant, `reset-timer` is no subcommand the parser knows, and the
/// contract states the removal rather than documenting any of them as current.
#[test]
fn reset_on_is_the_one_way_a_clock_restarts() {
    use clap::Parser as _;
    // Every field a schedule has. A field added back is a field this literal
    // no longer names, which fails to compile here.
    let schedule = Schedule {
        every: 60,
        start_after: None,
        reset_on: Some(surfaced()),
    };
    let read: Schedule = oneagentgraph::yaml::from_str(
        "{every: 60, reset_on: {include: [{source: pipeline, kind: planner-surfaced}]}}",
    )
    .expect("a schedule restarting on `reset_on` reads");
    assert_eq!(read, schedule);
    let refused = oneagentgraph::yaml::from_str::<Schedule>("{every: 60, resettable: true}")
        .expect_err("`resettable` was removed");
    assert!(
        refused.to_string().contains("`resettable`") && refused.to_string().contains("`reset_on`"),
        "{refused}"
    );

    // Exhaustive: a variant added back is an arm this match lacks, which fails
    // to compile here.
    let suffix = |signal: oneagentgraph::run::Signal| match signal {
        oneagentgraph::run::Signal::Trigger => signal.as_str(),
    };
    assert_eq!(suffix(oneagentgraph::run::Signal::Trigger), "trigger");

    let unknown =
        oneagentgraph::cli::Cli::try_parse_from(["oneagentgraph", "reset-timer", "R", "worker"])
            .expect_err("`reset-timer` was removed");
    assert_eq!(unknown.kind(), clap::error::ErrorKind::InvalidSubcommand);

    let usage = fenced_block("");
    assert!(
        !usage.contains("reset-timer"),
        "the contract's CLI block still documents `reset-timer`"
    );
    let config = fenced_block("yaml");
    assert!(
        !config.contains("resettable: "),
        "the contract's graph schema still declares `resettable`"
    );
    for removal in [
        "A `schedule` declaring `resettable`",
        "refused by `oneagentgraph validate` and `oneagentgraph run` before anything is built",
        "naming `reset_on` as its replacement",
        "`config::Schedule` has no `resettable` field",
        "The verb `oneagentgraph reset-timer` is removed",
        "`run::Signal::Reset` is removed with it",
        "a run no longer watches the `<member>.reset` signal file",
    ] {
        assert!(
            CONTRACT.contains(removal),
            "the contract no longer states the removal: {removal:?}"
        );
    }
}

/// The judge-only surface the contract documents is the one the parser takes:
/// both documented shapes parse into the fields the binary reads, the exit codes
/// the document assigns are the library's, and the event it names the digest on
/// is the one the run publishes it on.
#[test]
fn the_documented_judge_only_surface_is_the_one_the_binary_parses() {
    use clap::Parser as _;
    let usage = fenced_block("");
    assert!(
        usage.contains("[--judge-only --member NAME (--input PATH|- [--artifact PATH]... | --bar-fingerprint) [--persona NAME|PATH]]"),
        "the contract's CLI block no longer spells the judge-only flags"
    );
    let parse = |argv: &[&str]| {
        let cli = oneagentgraph::cli::Cli::try_parse_from(argv)
            .unwrap_or_else(|err| panic!("{argv:?}: {err}"));
        let oneagentgraph::cli::Command::Run(args) = cli.command else {
            panic!("a run")
        };
        args
    };
    let judged = parse(&[
        "oneagentgraph",
        "run",
        "g.yaml",
        "--judge-only",
        "--member",
        "worker",
        "--input",
        "-",
        "--artifact",
        "a.md",
        "--artifact",
        "b",
        "--persona",
        "reviewer",
    ]);
    assert!(judged.judge_only && !judged.bar_fingerprint);
    assert_eq!(judged.member.as_deref(), Some("worker"));
    assert_eq!(judged.input.as_deref(), Some("-"));
    assert_eq!(judged.persona.as_deref(), Some("reviewer"));
    assert_eq!(judged.artifact.len(), 2);
    let digest = parse(&[
        "oneagentgraph",
        "run",
        "g.yaml",
        "--judge-only",
        "--member",
        "worker",
        "--persona",
        "./p.yaml",
        "--bar-fingerprint",
    ]);
    assert!(digest.bar_fingerprint && digest.input.is_none());
    for refused in [
        &[
            "oneagentgraph",
            "run",
            "g.yaml",
            "--judge-only",
            "--input",
            "x",
        ][..],
        &[
            "oneagentgraph",
            "run",
            "g.yaml",
            "--member",
            "w",
            "--input",
            "x",
        ][..],
        &[
            "oneagentgraph",
            "run",
            "g.yaml",
            "--judge-only",
            "--member",
            "w",
            "--detach",
        ][..],
        &[
            "oneagentgraph",
            "run",
            "g.yaml",
            "--judge-only",
            "--member",
            "w",
            "--follow-events",
            "e",
        ][..],
        &[
            "oneagentgraph",
            "run",
            "g.yaml",
            "--judge-only",
            "--member",
            "w",
            "--input",
            "x",
            "--bar-fingerprint",
        ][..],
    ] {
        assert!(
            oneagentgraph::cli::Cli::try_parse_from(refused).is_err(),
            "{refused:?} parsed"
        );
    }
    use oneagentgraph::judge_only::{EXIT_COULD_NOT_JUDGE, EXIT_FAIL, EXIT_PASS};
    for (code, meaning) in [
        (EXIT_PASS, "the judge side declared the bar met"),
        (EXIT_FAIL, "it judged the input and found it short"),
        (EXIT_COULD_NOT_JUDGE, "it could not judge"),
    ] {
        assert!(
            CONTRACT.contains(&format!("**{code}** {meaning}")),
            "the contract no longer gives exit {code} as {meaning:?}"
        );
    }
    assert!(CONTRACT.contains("plus `bar_fingerprint` on a judge-only run's, and on no other"));
}

/// The documented graph's scheduled note and `reset_on` are schema 11's, and the
/// same document declaring schema 10 is refused by the field's name.
#[test]
fn the_documented_scheduled_notes_and_reset_on_require_schema_eleven() {
    assert_eq!(FIRST_SCHEDULED_NOTE_VERSION, 11);
    let documented = fenced_block("yaml");
    let older = documented.replace(&format!("version: {SCHEMA_VERSION}\n"), "version: 10\n");
    let graph: GraphConfig = oneagentgraph::yaml::from_str(&older).expect("parses");
    let err = oneagentgraph::config::validate(&graph)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("requires graph schema version 11")
            && (err.contains("`scheduled_notes`") || err.contains("`schedule.reset_on`")),
        "{err}"
    );
}

/// The documented graph's `idle_compact` is schema 12's, and the same document
/// declaring schema 11 is refused by the field's name.
#[test]
fn the_documented_idle_compact_requires_schema_twelve() {
    assert_eq!(FIRST_IDLE_COMPACT_VERSION, 12);
    let documented = fenced_block("yaml");
    let graph: GraphConfig = oneagentgraph::yaml::from_str(&documented).expect("parses");
    let Some(Member::Onejudge(worker)) = graph.members.get("worker") else {
        panic!("the documented worker is two-party")
    };
    assert!(worker.idle_compact.is_some(), "the example sets the field");
    let older = documented.replace(&format!("version: {SCHEMA_VERSION}\n"), "version: 11\n");
    let graph: GraphConfig = oneagentgraph::yaml::from_str(&older).expect("parses");
    let err = oneagentgraph::config::validate(&graph)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("requires graph schema version 12") && err.contains("`idle_compact`"),
        "{err}"
    );
    let bullet = CONTRACT
        .lines()
        .find(|line| line.starts_with("- From `version: 12`"))
        .expect("the contract declares version 12");
    for word in [
        "idle_compact",
        "agent_above_tokens",
        "supervisor_above_tokens",
        "schedule",
    ] {
        assert!(
            bullet.contains(&format!("`{word}`")),
            "`{word}` is undocumented"
        );
    }
}

/// The documented graph's `required_skills` is schema 13's, and the contract states the field as this build declares it: its type and
/// default, its `--set` path, the check its names are held to, the key it
/// becomes in the effective config, and that a persona cannot set it. The same
/// document declaring schema 12 is refused by the field's name, and a schema-12
/// document naming none still loads.
#[test]
fn the_documented_required_skills_require_schema_thirteen() {
    assert_eq!(FIRST_REQUIRED_SKILLS_VERSION, 13);
    let documented = fenced_block("yaml");
    let current = format!("version: {SCHEMA_VERSION}\n");
    assert!(documented.starts_with(&current), "{documented}");
    let graph: GraphConfig = oneagentgraph::yaml::from_str(&documented).expect("parses");
    let Some(Member::Onejudge(worker)) = graph.members.get("worker") else {
        panic!("the documented worker is two-party")
    };
    assert_eq!(worker.required_skills, ["run-e2e", "migrate"]);
    for name in &worker.required_skills {
        oneharness_core::skills::validate_name(name).expect("the example names real skill names");
    }

    let older = documented.replace(&current, "version: 12\n");
    let mut graph: GraphConfig = oneagentgraph::yaml::from_str(&older).expect("parses");
    let err = oneagentgraph::config::validate(&graph)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("requires graph schema version 13") && err.contains("`required_skills`"),
        "{err}"
    );
    let Some(Member::Onejudge(worker)) = graph.members.get_mut("worker") else {
        panic!("the documented worker is two-party")
    };
    worker.required_skills.clear();
    // The one field of the documented graph that postdates schema 13.
    if let Some(Member::Oneharness(reporter)) = graph.members.get_mut("reporter") {
        reporter.domain = None;
    }
    assert_eq!(graph.version, 12);
    oneagentgraph::config::validate(&graph).expect("a schema-12 graph naming none still loads");

    // A name the Agent Skills rule refuses is refused when the graph loads.
    let misnamed = documented.replace("[run-e2e, migrate]", "[Run_E2E]");
    let graph: GraphConfig = oneagentgraph::yaml::from_str(&misnamed).expect("parses");
    let err = oneagentgraph::config::validate(&graph)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("`required_skills`") && err.contains("skill name `Run_E2E` is invalid"),
        "{err}"
    );

    assert!(fenced_block("rust required-skills")
        .contains("pub required_skills: Vec<String>   // on OnejudgeMember; default empty"));
    let bullet = CONTRACT
        .lines()
        .find(|line| line.starts_with("- From `version: 13`"))
        .expect("the contract declares version 13");
    for stated in [
        "`required_skills`",
        "`--set members.<name>.required_skills=<JSON array of strings>`",
        "`run::Request::overrides`",
        "`oneharness_core::skills::validate_name`",
        "A persona cannot set it",
        "`run --judge-only`",
    ] {
        assert!(bullet.contains(stated), "{stated} is undocumented");
    }
    assert!(
        oneagentgraph::persona::MEMBER_OWNED
            .iter()
            .any(|(key, _)| *key == "required_skills"),
        "the contract says a persona cannot set it, and this build lets one"
    );
}

/// The documented `conversation-compacted` payload is the one this build
/// publishes, field for field, and the statuses the contract names are exactly
/// the ones it publishes, spelled as onejudge spells them.
#[test]
fn the_documented_conversation_compacted_payload_is_the_one_this_build_publishes() {
    let declared = fenced_block("rust idle-compact");
    assert!(declared.contains("pub idle_compact: Option<onejudge::IdleCompact>"));
    assert!(declared.contains(
        "pub struct ConversationCompacted { pub member: String, pub side: \
         onejudge::CompactionSide, pub judge: Option<String>, pub session: Option<String>, pub \
         status: onejudge::CompactionStatus, pub context_tokens: Option<u64>, pub \
         context_tokens_after: Option<u64>, pub reason: Option<String> }"
    ));

    let documented: Value = serde_json::from_str(&fenced_block("json conversation-compacted"))
        .expect("the documented payload is JSON");
    let payload: ConversationCompacted =
        serde_json::from_value(documented.clone()).expect("the documented payload reads");
    let ConversationCompacted {
        member,
        side,
        judge,
        session,
        status,
        context_tokens,
        context_tokens_after,
        reason,
        truncated,
        domain,
    } = payload.clone();
    let _: Option<String> = domain;
    // Each field at the type the contract declares it with.
    let _: String = member;
    let _: onejudge::CompactionSide = side;
    let _: Option<String> = judge;
    let _: onejudge::CompactionStatus = status;
    let _: (Option<u64>, Option<u64>) = (context_tokens, context_tokens_after);
    let _: Option<String> = reason;
    let _: bool = truncated;
    assert_eq!(
        serde_json::to_value(&payload).expect("serializes"),
        documented
    );
    assert_eq!(
        session.as_deref(),
        Some(onejudge::agent_session_name("node-scope-1792401955594-3399723-worker").as_str()),
        "the example names the agent side's session as onejudge derives it"
    );
    assert_eq!(
        EventKind::from_wire("conversation-compacted"),
        Some(EventKind::ConversationCompacted)
    );

    // The kind's entry in the event-kinds paragraph names every field and every
    // published status, and the bullet names the ones that are not published.
    let (_, entry) = CONTRACT
        .split_once("`conversation-compacted` (")
        .expect("the contract lists conversation-compacted");
    let entry = entry
        .split_once("), `pre-turn-context`")
        .expect("one entry")
        .0;
    let words = backticked_in(entry);
    for field in [
        "member",
        "side",
        "judge",
        "session",
        "status",
        "context_tokens",
        "context_tokens_after",
        "reason",
    ] {
        assert!(
            words.contains(&field.to_string()),
            "`{field}` is undocumented"
        );
    }
    for published in ConversationCompacted::PUBLISHED {
        let spelled = serde_json::to_value(published).expect("serializes");
        let spelled = spelled.as_str().expect("a word").to_string();
        assert!(words.contains(&spelled), "`{spelled}` is undocumented");
    }
    let documented_statuses: Vec<&String> = words
        .iter()
        .filter(|word| serde_json::from_value::<onejudge::CompactionStatus>(json!(word)).is_ok())
        .collect();
    assert_eq!(
        documented_statuses.len(),
        ConversationCompacted::PUBLISHED.len(),
        "the paragraph names a status this build does not publish: {documented_statuses:?}"
    );
    for side in [
        onejudge::CompactionSide::Agent,
        onejudge::CompactionSide::Supervisor,
    ] {
        let spelled = serde_json::to_value(side).expect("serializes");
        assert!(words.contains(&spelled.as_str().expect("a word").to_string()));
    }
    let bullet = CONTRACT
        .lines()
        .find(|line| line.starts_with("- From `version: 12`"))
        .expect("the contract declares version 12");
    // Named in plain text rather than backticked: every backticked kebab-case
    // token in the contract is read as an event kind.
    let silent: Vec<String> = [
        onejudge::CompactionStatus::UnderThreshold,
        onejudge::CompactionStatus::UnknownSize,
    ]
    .into_iter()
    .map(|status| {
        let spelled = serde_json::to_value(status).expect("serializes");
        spelled.as_str().expect("a word").to_string()
    })
    .collect();
    assert!(
        bullet.contains(&format!(
            "a side onejudge reports {} or {} publishes nothing",
            silent[0], silent[1]
        )),
        "the statuses that publish nothing are not named so"
    );
}

#[test]
fn the_documented_note_payloads_are_the_ones_this_build_publishes() {
    let admitted: NoteAdmitted =
        serde_json::from_str(&fenced_block("json note-admitted")).expect("note-admitted parses");
    assert_eq!(
        admitted.addressee,
        oneagentgraph::note::Addressee::Supervisor
    );
    assert_eq!(
        serde_json::to_value(&admitted).expect("serializes"),
        serde_json::from_str::<Value>(&fenced_block("json note-admitted")).expect("JSON")
    );

    let withdrawn: NoteWithdrawn =
        serde_json::from_str(&fenced_block("json note-withdrawn")).expect("note-withdrawn parses");
    assert_eq!(withdrawn.reason, WithdrawnReason::Expired);
    assert_eq!(
        withdrawn.offer, admitted.offer,
        "the two examples name one offer"
    );
    for (reason, word) in [
        (WithdrawnReason::Expired, "expired"),
        (WithdrawnReason::Withdrawn, "withdrawn"),
        (WithdrawnReason::Reset, "reset"),
        (WithdrawnReason::Superseded, "superseded"),
    ] {
        assert_eq!(
            serde_json::to_value(reason).expect("serializes"),
            json!(word)
        );
        assert!(
            CONTRACT.contains(&format!("`{word}`")),
            "the contract does not name the `{word}` reason"
        );
    }

    let documented: Value =
        serde_json::from_str(&fenced_block("json turn-interrupted-note")).expect("JSON");
    let answered: TurnInterrupted =
        serde_json::from_value(documented.clone()).expect("the documented answer parses");
    assert_eq!(answered.accepted, Some(NoteAccepted::AtTurnEnd));
    assert_eq!(answered.party, Some(oneagentgraph::note::Party::Worker));
    assert_eq!(answered.offer.as_deref(), Some(admitted.offer.as_str()));
    assert_eq!(
        serde_json::to_value(&answered).expect("serializes"),
        documented
    );
    for (accepted, word) in [
        (NoteAccepted::Queued, "queued"),
        (NoteAccepted::Interrupted, "interrupted"),
        (NoteAccepted::AtTurnEnd, "at-turn-end"),
        (NoteAccepted::JudgedWith, "judged-with"),
    ] {
        assert_eq!(
            serde_json::to_value(accepted).expect("serializes"),
            json!(word)
        );
        assert!(
            CONTRACT.contains(word),
            "the contract does not name the `{word}` answer"
        );
    }

    // An interrupt, which offers nothing, gains no field.
    let interrupt = TurnInterrupted {
        outcome: None,
        domain: None,
        member: "worker".to_string(),
        delivered: true,
        input_bytes: 3,
        reason: None,
        truncated: false,
        offer: None,
        accepted: None,
        party: None,
    };
    assert_eq!(
        serde_json::to_value(&interrupt).expect("serializes"),
        json!({"member": "worker", "delivered": true, "input_bytes": 3})
    );
}

/// The offer surface the contract states is the one this build exports,
/// signature for signature: each documented item is bound to the exact type the
/// contract gives it, so a drift in either is a compile failure here.
#[test]
fn the_documented_offer_surface_is_the_one_this_build_exports() {
    use oneagentgraph::control::{
        self, NotWithdrawn, Note, NoteDelivery, NoteOffer, NoteOffered, NoteWithdrawer,
    };
    let _: fn(
        &std::path::Path,
        &RunId,
        &oneagentgraph::run::MemberName,
        &Note,
        &str,
    ) -> Result<NoteOffered, Error> = control::offer_note;
    let _: fn(
        &std::path::Path,
        &RunId,
        &oneagentgraph::run::MemberName,
        &Note,
        &str,
    ) -> Result<NoteDelivery, Error> = control::note;
    let _: fn(&NoteOffer) -> &str = NoteOffer::id;
    let _: fn(NoteOffer) -> Result<NoteDelivery, Error> = NoteOffer::wait;
    let _: fn(NoteOffer, std::time::Instant) -> Result<NoteDelivery, Error> = NoteOffer::wait_until;
    let _: fn(NoteOffer) -> Result<(), NoteOffer> = NoteOffer::withdraw;
    let _: fn(&NoteOffer) -> NoteWithdrawer = NoteOffer::withdrawer;
    let _: fn(&NoteWithdrawer) -> &str = NoteWithdrawer::id;
    let _: fn(&NoteWithdrawer) -> Result<(), NotWithdrawn> = NoteWithdrawer::withdraw;
    // A withdrawer is handed to another thread while the offer's wait blocks
    // this one, so these bounds are the surface rather than a convenience.
    fn shareable<T: Clone + Send + Sync + std::fmt::Debug + 'static>() {}
    fn an_error<T: std::error::Error + Send + Sync + 'static>() {}
    shareable::<NoteWithdrawer>();
    an_error::<NotWithdrawn>();
    for delivery in [NoteDelivery::Expired, NoteDelivery::Withdrawn] {
        assert!(matches!(
            delivery,
            NoteDelivery::Expired | NoteDelivery::Withdrawn
        ));
    }
    for item in [
        "pub fn offer_note(state_dir: &Path, run_id: &RunId, member: &MemberName, note: &Note, \
         oneharness_bin: &str) -> Result<NoteOffered, Error>;",
        "pub enum NoteOffered { Admitted(NoteOffer), Undelivered(Undelivered) }",
        "pub fn wait_until(self, deadline: std::time::Instant) -> Result<NoteDelivery, Error>;",
        "pub fn withdraw(self) -> Result<(), NoteOffer>;",
        "pub fn withdrawer(&self) -> NoteWithdrawer;",
        "pub struct NoteWithdrawer { /* opaque: Clone + Send + Sync + Debug */ }",
        "pub fn withdraw(&self) -> Result<(), NotWithdrawn>;",
        "pub struct NotWithdrawn { /* opaque */ }",
        "pub enum NoteDelivery { Accepted(Accepted), Undelivered(Undelivered), Expired, Withdrawn }",
    ] {
        assert!(
            fenced_block("rust").contains(item),
            "the contract no longer states `{item}`"
        );
    }
}

/// The four exit codes `interrupt` assigns, and the one that is a *fact* rather
/// than an error — the distinction the whole verb rests on, since an operator's
/// script reads anything else as a lever that broke.
#[test]
fn the_documented_interrupt_exit_codes_are_the_ones_the_crate_declares() {
    let sentence = CONTRACT
        .lines()
        .find(|line| line.contains("Its exit codes:"))
        .expect("the contract no longer states what `interrupt` exits with");
    for (code, meaning) in [
        (EXIT_SUCCESS, "delivered"),
        (
            EXIT_NO_CONTROLLABLE_TURN,
            "the member has no controllable turn in flight",
        ),
        (EXIT_INVALID_CONFIG, "invalid arguments"),
        (
            EXIT_MEMBER_FAILED,
            "a delivery that was attempted and failed",
        ),
    ] {
        assert!(
            sentence.contains(&format!("`{code}` {meaning}")),
            "the contract's `interrupt` exit codes no longer say `{code}` {meaning}"
        );
    }
    assert!(
        CONTRACT.contains(&format!(
            "Exit `{EXIT_NO_CONTROLLABLE_TURN}` is **a fact, not an error**"
        )),
        "the contract no longer states that exit {EXIT_NO_CONTROLLABLE_TURN} is a fact"
    );
    // And every cause it can be, so an answer that says only "no turn" is a
    // document edit away from failing here.
    for cause in [
        "between turns",
        "already settled",
        "no out-of-band turn control",
        "opens no controllable turn at all",
    ] {
        assert!(
            CONTRACT.contains(cause),
            "the contract no longer names `{cause}` as an exit-{EXIT_NO_CONTROLLABLE_TURN} cause"
        );
    }
}

#[test]
fn a_fallback_advanced_payload_names_the_identity_and_the_classified_reason() {
    assert!(
        CONTRACT.contains("(identity, classified reason)"),
        "the contract no longer describes the fallback-advanced payload this test pins"
    );

    let advanced = FallbackAdvanced {
        domain: None,
        identity: "codex".to_string(),
        reason: "quota".to_string(),
        role: None,
        turn: None,
        truncated: false,
    };
    let serialized = serde_json::to_value(&advanced).expect("serializes");
    assert_eq!(
        serialized,
        json!({"identity": "codex", "reason": "quota"}),
        "a single-sided member has one side, so it stamps neither of the two-party fields"
    );
    assert_eq!(
        serde_json::from_value::<FallbackAdvanced>(serialized).expect("parses"),
        advanced
    );

    // The two fields a two-party member's telemetry adds, which the document
    // names beside the pair above.
    assert!(
        CONTRACT.contains("role: agent|judge"),
        "the contract no longer names the side a fallback-advanced is attributed to"
    );
    let attributed = FallbackAdvanced {
        role: Some(Role::Judge),
        turn: Some(3),
        ..advanced
    };
    let serialized = serde_json::to_value(&attributed).expect("serializes");
    assert_eq!(serialized["role"], json!("judge"));
    assert_eq!(serialized["turn"], json!(3));
    assert_eq!(
        serde_json::from_value::<FallbackAdvanced>(serialized).expect("parses"),
        attributed
    );
}

/// The documented pointer at one oneharness invocation's conversation, driven
/// through the public payload type and the artifact beside it.
///
/// The documented `judge-verdict` payload is the one this build publishes: it
/// reads through [`JudgeVerdict`] field for field, writes back as the same
/// document, and its verdict words and finding sources are the ones the types
/// spell. The e2e suite holds the binary to this same shape on a real run.
#[test]
fn a_judge_verdict_payload_carries_the_documented_verdict_and_findings() {
    let documented: Value = serde_json::from_str(&fenced_block("json judge-verdict"))
        .expect("the judge-verdict example is not JSON");
    let verdict: JudgeVerdict = serde_json::from_value(documented.clone())
        .expect("the documented judge-verdict payload does not parse");
    assert_eq!(verdict.member, "worker");
    assert_eq!(verdict.verdict, VerdictWord::Fail);
    assert_eq!(verdict.bar_fingerprint.len(), 64);
    assert_eq!(verdict.reason, None);
    assert!(!verdict.truncated);
    let texts: Vec<&str> = verdict.findings.iter().map(Finding::text).collect();
    assert_eq!(
        texts,
        [
            "reviewer (oneharness) continue: step two has no rollback",
            "no-tbd: step two is TBD"
        ]
    );
    assert_eq!(
        verdict.findings[0].parts(),
        FindingParts::Judge {
            judge: "reviewer",
            kind: "oneharness",
            decision: UnmetDecision::Continue,
            reason: "step two has no rollback",
        }
    );
    assert_eq!(
        verdict.findings[1].parts(),
        FindingParts::Criterion {
            criterion: "no-tbd",
            reason: "step two is TBD",
        }
    );
    // Written back exactly as documented: `reason` as `null` rather than
    // omitted, and no `truncated` on a payload nothing cut.
    assert_eq!(
        serde_json::to_value(&verdict).expect("serializes"),
        documented
    );

    // Every verdict word the contract names is one the type spells the same way
    // — quoted there as the JSON strings they are, which also keeps them out of
    // the kebab-case tokens the event-kinds test reads as kinds.
    for (word, wire) in [
        (VerdictWord::Pass, "pass"),
        (VerdictWord::Fail, "fail"),
        (VerdictWord::CouldNotJudge, "could-not-judge"),
    ] {
        assert_eq!(serde_json::to_value(word).expect("serializes"), json!(wire));
        assert!(
            CONTRACT.contains(&format!("`\"{wire}\"`")),
            "{wire} is undocumented"
        );
    }
    // A finding with a field neither source carries is refused, not dropped;
    // so is one whose text says other than its parts, and a judge finding
    // claiming `done`, which passes and so is no finding.
    let mut typo = documented.clone();
    typo["findings"][1]["judge"] = json!("reviewer");
    assert!(serde_json::from_value::<JudgeVerdict>(typo).is_err());
    let mut contradicted = documented.clone();
    contradicted["findings"][0]["reason"] = json!("something else");
    assert!(serde_json::from_value::<JudgeVerdict>(contradicted).is_err());
    let mut passing = documented;
    passing["findings"][0]["decision"] = json!("done");
    passing["findings"][0]["text"] = json!("reviewer (oneharness) done: step two has no rollback");
    assert!(serde_json::from_value::<JudgeVerdict>(passing).is_err());
}

/// The block is its own fenced example rather than prose, because every field on
/// it is one a consumer reads by name: the two that say *which* invocation, the
/// one that says which identity ran it, and the four that resolve the record.
#[test]
fn an_oneharness_session_payload_points_at_the_record_the_invocation_wrote() {
    let documented: Value = serde_json::from_str(&fenced_block("json oneharness-session"))
        .expect("the oneharness-session example is not JSON");

    let session: OneharnessSession = serde_json::from_value(documented.clone())
        .expect("the documented oneharness-session payload does not parse");
    assert_eq!(session.role, Role::Agent);
    assert_eq!(session.turn, 1);
    assert_eq!(session.identity, "claude-code:alternate");
    assert_eq!(
        session.session_id.as_deref(),
        Some("54e7ad34-ce6d-4979-8b4d-531b88026e15")
    );
    assert_eq!(
        serde_json::to_value(&session).expect("serializes"),
        documented,
        "serializing the parsed payload must reproduce the documented shape"
    );

    // The three path fields are the three arguments the reader takes, and the
    // document says what they compose to.
    assert!(
        CONTRACT.contains("`<history_dir>/<history_project>/<history_session>`"),
        "the contract no longer says how a session file is resolved from the payload"
    );

    // A harness that exposed no continuation id of its own leaves the field off
    // rather than carrying a null — the document says "present only when".
    let anonymous = OneharnessSession {
        session_id: None,
        ..session
    };
    let serialized = serde_json::to_value(&anonymous).expect("serializes");
    assert!(
        serialized.get("session_id").is_none(),
        "an absent continuation id reached the wire: {serialized}"
    );
    assert_eq!(
        serde_json::from_value::<OneharnessSession>(serialized).expect("parses"),
        anonymous
    );

    // The one artifact it carries, and the three published fields `Artifact` has
    // — a consumer pinned to the current release must meet no fourth.
    let documented = backticked()
        .into_iter()
        .find(|token| token.starts_with(r#"{"id": "<history_id>""#))
        .expect("the contract no longer states the oneharness-session artifact");
    let artifact: Artifact = serde_json::from_str(
        &documented
            .replace("<history_id>", &anonymous.history_id)
            .replace(
                "<the session file's size, 0 when it cannot be read>",
                "21400",
            ),
    )
    .expect("the documented artifact does not parse");
    assert_eq!(
        artifact,
        Artifact {
            id: anonymous.history_id.clone(),
            kind: ONEHARNESS_SESSION_ARTIFACT.to_string(),
            bytes: 21_400,
        },
        "the artifact id is the history id the payload names"
    );
}

/// The five kinds the contract says carry a `session` label are the five this
/// build stamps one on, and the value is the documented join of the stream and
/// the member.
///
/// Both halves, because the exclusion is what a consumer's transcript rests on: a
/// kind that gained one silently would render as a turn at the far end.
#[test]
fn the_documented_session_label_is_on_exactly_the_kinds_this_build_stamps_it_on() {
    let sentence = CONTRACT
        .split("Exactly five kinds carry it — ")
        .nth(1)
        .and_then(|rest| rest.split(" — and").next())
        .expect("the contract no longer lists the kinds carrying a session label");
    let documented: BTreeSet<String> = backticked_in(sentence).into_iter().collect();
    assert_eq!(documented.len(), 5, "{documented:?}");

    for kind in ALL_EVENT_KINDS {
        assert_eq!(
            kind.carries_session(),
            documented.contains(kind.as_str()),
            "the contract and this build disagree about whether {} carries a session",
            kind.as_str()
        );
    }

    assert!(
        CONTRACT.contains(&format!("at most {MAX_SESSION_CHARS} characters")),
        "the session bound in docs/contract.md and MAX_SESSION_CHARS disagree"
    );
    let example = backticked()
        .into_iter()
        .find(|token| token.ends_with(".worker"))
        .expect("the contract no longer shows a session value");
    let (stream, member) = example
        .rsplit_once('.')
        .expect("the documented value joins a stream and a member");
    assert_eq!(
        session_label(stream, member).as_deref(),
        Some(example.as_str()),
        "this build derives a session other than the one the contract shows"
    );
    assert_eq!(
        SESSION_LABEL, "session",
        "the label key in docs/contract.md and SESSION_LABEL disagree"
    );
    assert!(
        CONTRACT.contains("A `session` label"),
        "the contract no longer names the label key this build stamps"
    );
}

#[test]
fn a_member_died_payload_carries_every_documented_field() {
    for field in [
        "rule",
        "cause",
        "detail",
        "exit_code",
        "stderr_tail",
        "candidates",
    ] {
        assert!(
            backticked().iter().any(|token| token == field),
            "the contract no longer names the member-died field `{field}`"
        );
    }

    let exited = MemberDied {
        domain: None,
        rule: "activity-watchdog".to_string(),
        cause: Cause::Exited,
        detail: "harness failed (quota)".to_string(),
        truncated: false,
        exit_code: Some(1),
        disposition: Some(Disposition::Exited),
        stderr_tail: Some("harness failed (quota)".to_string()),
        candidates: Vec::new(),
    };
    let serialized = serde_json::to_value(&exited).expect("serializes");
    assert_eq!(
        serialized,
        json!({
            "rule": "activity-watchdog",
            "cause": "exited",
            "detail": "harness failed (quota)",
            "exit_code": 1,
            "disposition": "exited",
            "stderr_tail": "harness failed (quota)",
        }),
        "an exited member reports its code, and an uncut detail says nothing about truncation"
    );
    assert_eq!(
        serde_json::from_value::<MemberDied>(serialized).expect("parses"),
        exited
    );

    let signaled = MemberDied {
        cause: Cause::Signaled,
        exit_code: None,
        disposition: Some(Disposition::Signaled),
        detail: "x".repeat(MAX_PAYLOAD_TEXT_BYTES),
        truncated: true,
        ..exited.clone()
    };
    let serialized = serde_json::to_value(&signaled).expect("serializes");
    assert_eq!(
        serialized["disposition"],
        json!("signaled"),
        "a signalled member has no exit code to report"
    );
    assert!(
        serialized.get("exit_code").is_none(),
        "an absent exit code is omitted rather than written as null"
    );
    assert_eq!(serialized["truncated"], json!(true));
    assert_eq!(
        serde_json::from_value::<MemberDied>(serialized).expect("parses"),
        signaled
    );

    // The shape the conversion is *for*: a member driven in this process has no
    // exit status, no disposition, and no standard error, and says why it died
    // through the two fields that answer for every member instead.
    let in_process = MemberDied {
        domain: None,
        rule: "provider-failure".to_string(),
        cause: Cause::Quota,
        detail: "provider error (respond): the subscription is exhausted".to_string(),
        truncated: false,
        exit_code: None,
        disposition: None,
        stderr_tail: None,
        candidates: Vec::new(),
    };
    let serialized = serde_json::to_value(&in_process).expect("serializes");
    assert_eq!(
        serialized,
        json!({
            "rule": "provider-failure",
            "cause": "quota",
            "detail": "provider error (respond): the subscription is exhausted",
        }),
        "a member that was never a process must not report a process's facts as null"
    );
    assert_eq!(
        serde_json::from_value::<MemberDied>(serialized).expect("parses"),
        in_process
    );
}

/// The death of an exhausted chain, driven through the documented example: the
/// cause names the chain, and `candidates` carries every candidate it attempted
/// — the identity as the chain named it, oneharness's own classification, and
/// the candidate's words — with every entry the same shape.
///
/// The block is its own fenced example because every field on it is one a
/// consumer reads by name, and the consumer is another program: onepipeline's
/// relink reads this document for the field names and this crate's enum for the
/// cause, so the two are held together here.
#[test]
fn a_member_died_for_an_exhausted_chain_carries_every_candidate_it_attempted() {
    let documented: Value = serde_json::from_str(&fenced_block("json member-died"))
        .expect("the member-died example is not JSON");
    let died: MemberDied = serde_json::from_value(documented.clone())
        .expect("the documented member-died payload does not parse");
    assert_eq!(died.cause, Cause::FallbackChainExhausted);
    assert_eq!(died.rule, "provider-failure");
    assert_eq!(
        died.candidates,
        vec![
            AttemptedCandidate {
                identity: "claude-code".to_string(),
                failure_kind: Some("auth".to_string()),
                detail: "claude-code: not logged in".to_string(),
                truncated: false,
            },
            AttemptedCandidate {
                identity: "claude-code:alternate".to_string(),
                failure_kind: Some("quota".to_string()),
                detail: "the subscription is exhausted".to_string(),
                truncated: false,
            },
        ],
        "the documented candidates are not the ones this build reads"
    );
    assert_eq!(
        serde_json::to_value(&died).expect("serializes"),
        documented,
        "serializing the parsed payload must reproduce the documented shape"
    );
    for name in ["identity", "failure_kind"] {
        assert!(
            backticked().iter().any(|token| token == name),
            "the contract no longer names the candidate field `{name}`"
        );
    }

    // A candidate oneharness could not classify carries `null`, serialized, so
    // an entry is the same shape whether or not it was classified; and a cut
    // detail says so, as every bounded text field does.
    let unclassified = AttemptedCandidate {
        identity: "codex".to_string(),
        failure_kind: None,
        detail: "x".repeat(MAX_PAYLOAD_TEXT_BYTES),
        truncated: true,
    };
    let serialized = serde_json::to_value(&unclassified).expect("serializes");
    assert_eq!(serialized["failure_kind"], Value::Null);
    assert_eq!(serialized["truncated"], json!(true));
    assert_eq!(
        serde_json::from_value::<AttemptedCandidate>(serialized).expect("parses"),
        unclassified
    );
    // And a candidate carrying a field this build does not know is refused,
    // as every payload struct refuses one.
    assert!(serde_json::from_value::<AttemptedCandidate>(json!({
        "identity": "codex", "failure_kind": null, "detail": "", "reason": "auth",
    }))
    .is_err());

    // Every other death omits the list rather than writing it empty, so the
    // shapes committed for those deaths are untouched — the golden in
    // `tests/record.rs` holds the bytes.
    let other = MemberDied {
        cause: Cause::Unclassified,
        candidates: Vec::new(),
        ..died
    };
    let serialized = serde_json::to_value(&other).expect("serializes");
    assert!(
        serialized.get("candidates").is_none(),
        "a death that was not the chain's carried a candidate list: {serialized}"
    );
    assert_eq!(
        serde_json::from_value::<MemberDied>(serialized).expect("parses"),
        other
    );
}

/// Every `cause` the contract lists is one this build takes, and every one this
/// build takes is listed — so a category added on either side fails here.
#[test]
fn the_documented_causes_are_the_ones_a_member_died_payload_takes() {
    const ALL: &[Cause] = &[
        Cause::Auth,
        Cause::RateLimit,
        Cause::ModelNotFound,
        Cause::Quota,
        Cause::Overloaded,
        Cause::Timeout,
        Cause::Cancelled,
        Cause::Spawn,
        Cause::Protocol,
        Cause::Other,
        Cause::Exited,
        Cause::Signaled,
        Cause::FallbackChainExhausted,
        Cause::Unclassified,
    ];
    let documented: BTreeSet<String> = backticked()
        .into_iter()
        .filter(|token| ALL.iter().any(|cause| cause.as_str() == token))
        .collect();
    let taken: BTreeSet<String> = ALL.iter().map(|cause| cause.as_str().to_string()).collect();
    assert_eq!(
        documented, taken,
        "the contract and this build disagree about the member-died causes"
    );
    for cause in ALL {
        let serialized = serde_json::to_value(cause).expect("serializes");
        assert_eq!(serialized, json!(cause.as_str()));
        assert_eq!(
            &serde_json::from_value::<Cause>(serialized).expect("parses"),
            cause
        );
    }
}

#[test]
fn the_failure_modes_report_which_member_and_why() {
    let invalid =
        Error::InvalidConfig("members.worker.agent: missing oneharness_config".to_string());
    assert_eq!(
        invalid.to_string(),
        "invalid config: members.worker.agent: missing oneharness_config"
    );

    let failed = Error::MemberFailed {
        member: "worker".to_string(),
        reason: "the activity watchdog fired".to_string(),
    };
    assert_eq!(
        failed.to_string(),
        "member 'worker' failed: the activity watchdog fired",
        "the summary a caller sees must name the member the stream blames"
    );
}

#[test]
fn the_documented_dispositions_are_the_ones_a_member_died_payload_takes() {
    let documented = backticked()
        .into_iter()
        .find(|token| token.starts_with("disposition:"))
        .expect("the contract no longer states the member-died dispositions");
    let values: Vec<String> = documented
        .trim_start_matches("disposition:")
        .trim()
        .split('|')
        .map(str::to_string)
        .collect();

    let parsed: Vec<Disposition> = values
        .iter()
        .map(|value| {
            serde_json::from_value(json!(value))
                .unwrap_or_else(|_| panic!("documented disposition `{value}` does not parse"))
        })
        .collect();
    assert_eq!(parsed, vec![Disposition::Exited, Disposition::Signaled]);
}

#[test]
fn the_documented_payload_bounds_are_the_ones_the_crate_declares() {
    assert!(
        CONTRACT.contains(&format!("truncate at {MAX_PAYLOAD_TEXT_BYTES} bytes")),
        "the payload text bound in docs/contract.md and MAX_PAYLOAD_TEXT_BYTES disagree"
    );
    assert!(
        CONTRACT.contains(&format!("{MAX_ACTIVITY_DETAIL_CHARS}-char detail")),
        "the turn-activity detail bound in docs/contract.md and \
         MAX_ACTIVITY_DETAIL_CHARS disagree"
    );
    assert!(
        CONTRACT.contains(&format!("\"v\": {ENVELOPE_VERSION},")),
        "the envelope version in docs/contract.md and ENVELOPE_VERSION disagree"
    );
}

#[test]
fn the_documented_exit_codes_are_the_ones_the_crate_declares() {
    assert!(
        CONTRACT.contains(&format!(
            "Exit {EXIT_SUCCESS} = every member settled successfully"
        )),
        "the success exit code in docs/contract.md and EXIT_SUCCESS disagree"
    );
    assert!(
        CONTRACT.contains(&format!("{EXIT_MEMBER_FAILED} = a member failed or died")),
        "the failure exit code in docs/contract.md and EXIT_MEMBER_FAILED disagree"
    );
    assert!(
        CONTRACT.contains(&format!("{EXIT_INVALID_CONFIG} = invalid config")),
        "the invalid-config exit code in docs/contract.md and EXIT_INVALID_CONFIG disagree"
    );
}

/// The two copies of the exit codes that live outside the contract and outside
/// the crate, tied back to the constants.
///
/// Both exist for a reason and neither can read the contract where it is used:
/// the README is the first place a reader meets the codes, and
/// `scripts/smoke-published.sh` is deliberately toolchain-free bash that holds an
/// *installed* artifact to them, on a machine with no checkout. A restated
/// number with nothing checking it is the copy that goes stale — silently, since
/// a wrong code in the smoke script means the smoke passes on the wrong
/// behavior.
#[test]
fn every_restatement_of_the_exit_codes_matches_the_crate() {
    let readme = squeeze(include_str!("../README.md"));
    let sentence = format!(
        "Exit `{EXIT_SUCCESS}` means every member settled, `{EXIT_MEMBER_FAILED}` that one \
         failed or died, `{EXIT_INVALID_CONFIG}` that the config is invalid."
    );
    assert!(
        readme.contains(&sentence),
        "README.md no longer states the exit codes the crate declares — expected: {sentence}"
    );
    // `interrupt`'s own code is restated there too, and it is the one a reader
    // most needs to be told is not a failure.
    let interrupted = format!(
        "Exit `{EXIT_NO_CONTROLLABLE_TURN}` means there was no controllable turn in flight, and \
         says which — a fact, not an error."
    );
    assert!(
        readme.contains(&interrupted),
        "README.md no longer states the exit code `interrupt` declares — expected: {interrupted}"
    );

    // The published smoke's only exit-code comparison is against the contract's
    // invalid-config code: it refuses graphs, it never runs one.
    let script = include_str!("../scripts/smoke-published.sh");
    let compared: Vec<&str> = script
        .split("-ne ")
        .skip(1)
        .map(|rest| {
            rest.split(|c: char| c.is_whitespace() || c == ']')
                .next()
                .unwrap_or_default()
        })
        .collect();
    assert!(
        !compared.is_empty(),
        "scripts/smoke-published.sh no longer compares an exit code at all"
    );
    for code in &compared {
        assert_eq!(
            *code,
            EXIT_INVALID_CONFIG.to_string(),
            "scripts/smoke-published.sh checks for exit {code}, which is not \
             EXIT_INVALID_CONFIG ({EXIT_INVALID_CONFIG}); every code it asserts must be one the \
             crate declares"
        );
    }
}

/// One block of prose as a single line, so a gate on a sentence is not a gate on
/// where the paragraph happened to wrap.
fn squeeze(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The published smoke checks an *installed* binary against the same command
/// surface this document spells, and it is toolchain-free bash that cannot read
/// the document to find it.
///
/// This is the one place the contract's CLI block is parsed. `tests/e2e/main.rs`
/// holds `--help` to the script's list rather than to this document, so the
/// document has a single reader and the two lists cannot drift apart behind a
/// second parser.
#[test]
fn the_published_smoke_checks_the_same_commands_the_contract_documents() {
    let script = include_str!("../scripts/smoke-published.sh");
    let loop_line = script
        .lines()
        .find(|line| line.trim_start().starts_with("for command in "))
        .expect("scripts/smoke-published.sh no longer loops over the command list");
    let mut checked: Vec<String> = loop_line
        .trim()
        .trim_start_matches("for command in ")
        .trim_end_matches("; do")
        .split_whitespace()
        .map(str::to_string)
        .collect();
    checked.sort();
    checked.dedup();

    let mut documented = documented_commands();
    documented.sort();
    documented.dedup();
    assert!(
        documented.len() >= 9,
        "the contract's CLI block stopped parsing: {documented:?}"
    );
    assert_eq!(
        checked, documented,
        "scripts/smoke-published.sh and docs/contract.md disagree about the command surface"
    );
}

/// Every command the contract's CLI usage block spells.
fn documented_commands() -> Vec<String> {
    // Only the usage block — the document's prose says "oneagentgraph owns no
    // harness logic", and a scan of the whole file would read `owns` as a command
    // nobody typed.
    let usage = CONTRACT
        .split("```")
        .find(|block| block.starts_with("\noneagentgraph run GRAPH"))
        .expect("the contract's CLI usage block moved");
    usage
        .lines()
        .filter_map(|line| line.strip_prefix("oneagentgraph "))
        .filter_map(|rest| rest.split_whitespace().next())
        .filter(|word| word.chars().all(|c| c.is_ascii_lowercase() || c == '-'))
        .map(str::to_string)
        .collect()
}

#[test]
fn the_documented_liveness_bounds_are_the_ones_the_crate_declares() {
    assert!(
        CONTRACT.contains(&format!(
            "default deadline {}s",
            DEFAULT_HEARTBEAT_TIMEOUT.as_secs()
        )),
        "the heartbeat deadline in docs/contract.md and DEFAULT_HEARTBEAT_TIMEOUT disagree"
    );
    assert!(
        CONTRACT.contains(&format!("default {}s", DEFAULT_STALL_TIMEOUT.as_secs())),
        "the stall deadline in docs/contract.md and DEFAULT_STALL_TIMEOUT disagree"
    );
    for name in [
        HEARTBEAT_TIMEOUT_ENV,
        STALL_TIMEOUT_ENV,
        BACKGROUND_ENV,
        OWNER_LOCK_FILE,
    ] {
        assert!(
            CONTRACT.contains(name),
            "docs/contract.md no longer names `{name}`"
        );
    }
    // The activity watchdog's other number: the share of a core below which a
    // tree counts as idle. The document states it and this build applies it, so
    // neither may move alone — a threshold nobody wrote down is the calibration
    // this rule replaced.
    assert!(
        CONTRACT.contains(&format!("{WORKING_PERCENT_OF_A_CORE}% of one core")),
        "the idle threshold in docs/contract.md and WORKING_PERCENT_OF_A_CORE disagree"
    );
}

/// The families `sweep` names, and the floor it applies, are the ones the crate
/// declares.
///
/// The document's promise is that a family is always in one of two lists, which
/// is a promise about *names*: a family the code calls something else is one an
/// operator cannot find in the report, and a floor the document states and the
/// code does not apply is a directory taken from under them. Both are gated
/// against the constants rather than restated here.
#[test]
fn the_documented_sweep_names_the_families_and_the_floor_the_crate_applies() {
    for name in [RUNS_FAMILY, TEMP_FAMILY] {
        assert!(
            CONTRACT.contains(&format!("`{name}`")),
            "docs/contract.md no longer names the `{name}` scratch family"
        );
    }
    assert!(
        CONTRACT.contains(&format!("default {DEFAULT_MIN_AGE_HOURS}")),
        "the sweep floor in docs/contract.md and DEFAULT_MIN_AGE disagree"
    );
    // The families the document names are the families the binary sweeps: a
    // third one added to the crate and not to the document would be swept
    // without ever being described.
    let named: Vec<&str> = families("state".into(), "temp".into())
        .iter()
        .map(|family| family.name.as_str())
        .collect();
    assert_eq!(named, vec![RUNS_FAMILY, TEMP_FAMILY]);
}

/// The documented `--format json` report, driven through the type the binary
/// serializes — so a field the document names and the crate does not carry, or
/// the reverse, fails here rather than in the consumer that reads it by name.
///
/// The invariant is checked on the example as well as stated by the prose: every
/// family it names is examined or carries an owner, and `not_examined` is there
/// even when empty.
#[test]
fn the_documented_sweep_report_round_trips_through_the_document_type() {
    let documented: Value = serde_json::from_str(&fenced_block("json sweep-report"))
        .expect("the sweep-report example is not JSON");
    let keys: BTreeSet<&str> = documented
        .as_object()
        .expect("a mapping")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "schema_version",
            "verb",
            "dry_run",
            "min_age_hours",
            "examined",
            "not_examined",
            "reclaimed",
            "retained",
            "totals",
        ]
        .into_iter()
        .collect::<BTreeSet<_>>()
    );

    let document: Document = serde_json::from_value(documented.clone())
        .expect("the documented sweep report does not parse");
    assert_eq!(document.schema_version, DOCUMENT_SCHEMA_VERSION);
    assert_eq!(document.verb, VERB);
    assert_eq!(
        serde_json::to_value(&document).expect("serializes"),
        documented,
        "serializing the parsed report must reproduce the documented shape"
    );

    // The example names both families the crate sweeps, as examined; a family
    // that were neither examined nor owned would be one the document lets a
    // reader forget.
    let examined: Vec<&str> = document
        .examined
        .iter()
        .map(|family| family.family.as_str())
        .collect();
    assert_eq!(examined, vec![RUNS_FAMILY, TEMP_FAMILY]);
    for family in &document.not_examined {
        assert!(
            !family.owner.is_empty(),
            "a not_examined family without an owner: {family:?}"
        );
    }
    assert!(
        documented["not_examined"].is_array(),
        "not_examined must be present as a list even when empty"
    );
    let totals = &document.totals;
    assert_eq!(
        totals.examined_directories,
        document
            .examined
            .iter()
            .map(|family| family.directories)
            .sum::<usize>()
    );
    assert_eq!(totals.reclaimed, document.reclaimed.len());
    assert_eq!(
        totals.reclaimed_bytes,
        document.reclaimed.iter().map(|dir| dir.bytes).sum::<u64>()
    );
    assert_eq!(totals.retained, document.retained.len());

    // The prose states the invariant and the floor's grammar in so many words,
    // and the grammar it states is the one the flag parses.
    assert!(
        CONTRACT.contains("every family named is either examined by this verb or carries an owner"),
        "the contract no longer states the sweep invariant"
    );
    assert!(
        CONTRACT.contains("non-negative decimal number of hours"),
        "the contract no longer states the floor's grammar"
    );
    assert_eq!(
        "0.5"
            .parse::<MinAgeHours>()
            .expect("the documented `0.5`")
            .as_duration(),
        std::time::Duration::from_secs(30 * 60)
    );
    assert!("-1".parse::<MinAgeHours>().is_err());
    assert!("abc".parse::<MinAgeHours>().is_err());
}

/// The `reset_on` filter the documented graph declares on the worker's schedule
/// and on its scheduled note: another program's envelope, by its own words.
fn surfaced() -> EventFilter {
    EventFilter {
        include: vec![Matcher {
            source: Some(Source::from("pipeline")),
            kind: Some("planner-surfaced".to_string()),
            ..Matcher::default()
        }],
        exclude: Vec::new(),
    }
}

#[test]
fn the_documented_graph_round_trips_through_the_config_schema() {
    let yaml = fenced_block("yaml");
    let graph: GraphConfig =
        oneagentgraph::yaml::from_str(&yaml).expect("the documented graph does not parse");

    assert_eq!(graph.version, SCHEMA_VERSION);
    oneagentgraph::config::validate(&graph).expect("the documented graph must validate");
    assert_eq!(graph.name, "node-scope");
    assert_eq!(graph.env.get("MY_VAR").map(String::as_str), Some("value"));
    assert_eq!(
        graph.personas.as_deref(),
        Some(std::path::Path::new("./personas"))
    );
    assert_eq!(
        graph.members.keys().collect::<Vec<_>>(),
        vec!["reporter", "worker"]
    );

    let Some(Member::Onejudge(worker)) = graph.members.get("worker") else {
        panic!("`worker` must deserialize as a onejudge member");
    };
    assert_eq!(
        worker,
        &OnejudgeMember {
            domain: None,
            base_config: ConfigRef("./onejudge.base.yaml".to_string()),
            persona: Some(ConfigRef("https://example.com/engineer.yaml".to_string())),
            task: None,
            agent: AgentSide {
                oneharness_config: ConfigRef("./oneharness.toml".to_string()),
                model: None,
                stream: true,
            },
            judge: vec![
                JudgeSide::Harness(oneagentgraph::config::JudgeHarness {
                    oneharness_config: ConfigRef("./oneharness.judge.toml".to_string()),
                    model: None,
                    label: Some("reviewer".to_string()),
                    settings: BTreeMap::from([(
                        "instructions".to_string(),
                        json!("Run the suite before you decide."),
                    )]),
                }),
                JudgeSide::Llmlint(oneagentgraph::config::JudgeLlmlint {
                    kind: oneagentgraph::config::LlmlintKind::Llmlint,
                    config: Some(std::path::PathBuf::from("./llmlint.yml")),
                    bin: None,
                    diff_base: Some("origin/main".to_string()),
                    args: Vec::new(),
                    label: None,
                    settings: Default::default(),
                }),
                JudgeSide::Command(oneagentgraph::config::JudgeCommand {
                    command: vec!["my-judge".to_string(), "--flag".to_string()],
                    label: None,
                    settings: Default::default(),
                }),
            ],
            judge_settings: BTreeMap::from([("allow_writable_judges".to_string(), json!(true))]),
            mode: "bypass".to_string(),
            max_turns: None,
            dir: Some(std::path::PathBuf::from("./api")),
            schedule: Some(Schedule {
                every: 300,
                start_after: Some(0),
                reset_on: Some(surfaced()),
            }),
            scheduled_notes: vec![ScheduledNote {
                id: "progress-report".to_string(),
                every: 1800,
                start_after: Some(1800),
                reset_on: Some(surfaced()),
                addressee: oneagentgraph::note::Addressee::Supervisor,
                text: "Write the progress report now.".to_string(),
            }],
            idle_compact: Some(onejudge::IdleCompact {
                agent_above_tokens: std::num::NonZeroU64::new(200_000),
                supervisor_above_tokens: std::num::NonZeroU64::new(400_000),
            }),
            required_skills: vec!["run-e2e".to_string(), "migrate".to_string()],
            background: Some(false),
            deps: Vec::new(),
        }
    );

    let Some(Member::Oneharness(reporter)) = graph.members.get("reporter") else {
        panic!("`reporter` must deserialize as a oneharness member");
    };
    assert_eq!(
        reporter,
        &OneharnessMember {
            domain: Some("acme".to_string()),
            oneharness_config: ConfigRef("./oneharness.toml".to_string()),
            persona: Some(ConfigRef("./reporter.yaml".to_string())),
            task: None,
            dir: None,
            schedule: Some(Schedule {
                every: 1800,
                start_after: Some(1800),
                reset_on: None,
            }),
            background: Some(true),
            pre_turn: vec![PreTurn {
                command: vec!["./views/queue-depth".to_string(), "--json".to_string()],
                label: Some("queue".to_string()),
                timeout: Some(20),
            }],
            deps: Vec::new(),
        }
    );

    let reserialized =
        oneagentgraph::yaml::to_string(&graph).expect("the graph does not serialize");
    let reparsed: GraphConfig = oneagentgraph::yaml::from_str(&reserialized)
        .expect("the serialized graph does not parse back");
    assert_eq!(reparsed, graph, "the graph schema must round-trip");
}

/// The documented `events.filter` is the shared grammar, and it decides the same
/// envelopes through the public type that the document says it does.
#[test]
fn the_documented_event_filter_is_the_grammar_the_crate_applies() {
    let graph: GraphConfig =
        oneagentgraph::yaml::from_str(&fenced_block("yaml")).expect("the documented graph parses");
    let filter = graph
        .events
        .as_ref()
        .and_then(|events| events.filter.as_ref())
        .expect("the documented graph names a filter");
    assert_eq!(
        filter,
        &EventFilter {
            include: vec![
                Matcher {
                    kind: Some("member-*".to_string()),
                    ..Matcher::default()
                },
                Matcher {
                    fields: MatchFields {
                        member: Some("worker".to_string()),
                        persona: Some("engineer".to_string()),
                        ..MatchFields::default()
                    },
                    ..Matcher::default()
                },
            ],
            exclude: vec![Matcher {
                kind: Some("turn-activity".to_string()),
                ..Matcher::default()
            }],
        }
    );
    filter.validate().expect("the documented filter is usable");

    let worker = Labels {
        member: Some("worker".to_string()),
        persona: Some("engineer".to_string()),
        ..Labels::default()
    };
    let admits = |kind: &str, labels: &Labels| {
        filter.allows(
            &Source::from(SOURCE_WORD),
            kind,
            &Dimensions::default(),
            labels,
        )
    };
    // The glob admits every kind it spans, the labels admit the member's own
    // turns, and the exclusion beats both.
    assert!(admits("member-started", &worker));
    assert!(admits("member-settled", &worker));
    assert!(admits("turn-completed", &worker));
    assert!(!admits("turn-activity", &worker));
    // A `member-*` kind still passes on an envelope carrying neither label,
    // because a matcher list is a disjunction...
    assert!(admits("member-died", &Labels::default()));
    // ...and the graph's own events, which match no matcher, do not.
    assert!(!admits("graph-started", &Labels::default()));
}

/// A graph that names no `events` block serializes without one, so a document
/// written before the block existed round-trips byte-identically — and one that
/// declares an older schema and names it anyway is refused by the block's name.
#[test]
fn the_documented_event_block_is_omitted_when_unset_and_gated_when_set() {
    let documented = fenced_block("yaml");
    let mut graph: GraphConfig =
        oneagentgraph::yaml::from_str(&documented).expect("the documented graph parses");
    graph.events = None;
    let rendered = oneagentgraph::yaml::to_string(&graph).expect("the graph serializes");
    assert!(
        !rendered.contains("events:"),
        "an absent events block must stay absent for older consumers: {rendered}"
    );

    for older in FIRST_SCHEMA_VERSION..FIRST_EVENT_FILTER_VERSION {
        let older = documented.replace(
            &format!("version: {SCHEMA_VERSION}"),
            &format!("version: {older}"),
        );
        let mut graph: GraphConfig =
            oneagentgraph::yaml::from_str(&older).expect("it still parses");
        // The documented graph's `personas` catalog postdates every schema in
        // this loop too; dropping it leaves the block as the one thing refused.
        graph.personas = None;
        let error = oneagentgraph::config::validate(&graph)
            .expect_err("the block postdates this schema version");
        assert!(error.to_string().contains("`events`"), "{error}");
        assert!(
            error.to_string().contains(&format!(
                "requires graph schema version {FIRST_EVENT_FILTER_VERSION}"
            )),
            "{error}"
        );
    }
}

/// The documented persona catalog is optional, gated on the schema that has it,
/// and omitted from a graph that names none — so a document written before it
/// existed round-trips byte-identically and keeps its old resolution rule.
#[test]
fn the_documented_persona_catalog_is_gated_and_omitted_when_unset() {
    let documented = fenced_block("yaml");
    assert!(
        documented.contains("personas: ./personas"),
        "the documented graph must show its own persona catalog"
    );
    let mut graph: GraphConfig =
        oneagentgraph::yaml::from_str(&documented).expect("the documented graph parses");
    graph.personas = None;
    let rendered = oneagentgraph::yaml::to_string(&graph).expect("the graph serializes");
    assert!(
        !rendered.contains("personas:"),
        "an absent catalog must stay absent for older consumers: {rendered}"
    );

    for older in FIRST_SCHEMA_VERSION..FIRST_PERSONA_CATALOG_VERSION {
        let older = documented.replace(
            &format!("version: {SCHEMA_VERSION}"),
            &format!("version: {older}"),
        );
        let graph: GraphConfig = oneagentgraph::yaml::from_str(&older).expect("it still parses");
        let error = oneagentgraph::config::validate(&graph)
            .expect_err("the key postdates this schema version");
        assert!(error.to_string().contains("`personas`"), "{error}");
        assert!(
            error.to_string().contains(&format!(
                "requires graph schema version {FIRST_PERSONA_CATALOG_VERSION}"
            )),
            "{error}"
        );
    }
}

/// The documented pre-turn views are optional, gated on the schema that has
/// them, and omitted from a member that declares none — so a document written
/// before they existed round-trips byte-identically and its turns are untouched.
#[test]
fn the_documented_pre_turn_views_are_gated_and_omitted_when_unset() {
    let documented = fenced_block("yaml");
    assert!(
        documented.contains("pre_turn:"),
        "the documented reporter must show its own pre-turn views"
    );
    let mut graph: GraphConfig =
        oneagentgraph::yaml::from_str(&documented).expect("the documented graph parses");
    let Some(Member::Oneharness(reporter)) = graph.members.get("reporter") else {
        panic!("reporter is oneharness")
    };
    let view = reporter
        .pre_turn
        .first()
        .expect("the reporter declares one");
    assert_eq!(view.view(), "queue");
    assert_eq!(view.seconds(), 20);
    assert!(
        view.seconds() <= MAX_PRE_TURN_SECONDS,
        "the documented view names a bound this build would refuse"
    );
    assert!(reporter.pre_turn.len() <= MAX_PRE_TURN_COMMANDS);

    // A member that declares none serializes without the key, so a graph written
    // before this existed is a document an older reader still accepts.
    let Some(Member::Oneharness(reporter)) = graph.members.get_mut("reporter") else {
        panic!("reporter is oneharness")
    };
    reporter.pre_turn.clear();
    let rendered = oneagentgraph::yaml::to_string(&graph).expect("the graph serializes");
    assert!(
        !rendered.contains("pre_turn"),
        "an absent view list must stay absent for older consumers: {rendered}"
    );

    for older in FIRST_SCHEMA_VERSION..FIRST_PRE_TURN_VERSION {
        let older = documented.replace(
            &format!("version: {SCHEMA_VERSION}"),
            &format!("version: {older}"),
        );
        let mut graph: GraphConfig =
            oneagentgraph::yaml::from_str(&older).expect("it still parses");
        // The documented graph's catalog, events block, and members' own
        // `background` postdate every schema in this loop too; dropping them
        // leaves the views as the one refusal.
        graph.personas = None;
        graph.events = None;
        drop_background(&mut graph);
        let error = oneagentgraph::config::validate(&graph)
            .expect_err("the field postdates this schema version");
        assert!(error.to_string().contains("`pre_turn`"), "{error}");
        assert!(
            error.to_string().contains(&format!(
                "requires graph schema version {FIRST_PRE_TURN_VERSION}"
            )),
            "{error}"
        );
    }
}

/// The bounds the document states are the constants this build applies, and a
/// view that names no bound gets the one the document names.
#[test]
fn the_documented_pre_turn_bounds_are_the_ones_this_build_holds_a_view_to() {
    for (stated, held) in [
        (
            format!("`timeout` defaults to {DEFAULT_PRE_TURN_SECONDS} seconds"),
            "the default bound",
        ),
        (
            format!("cannot exceed {MAX_PRE_TURN_SECONDS}"),
            "the bound ceiling",
        ),
        (
            format!(
                "bounded** at {} bytes per view",
                oneagentgraph::preturn::MAX_PRE_TURN_OUTPUT_BYTES
            ),
            "the output bound",
        ),
        (
            format!("at most {MAX_PRE_TURN_COMMANDS} views"),
            "the view ceiling",
        ),
    ] {
        assert!(
            CONTRACT.contains(&stated),
            "{held} in docs/contract.md and this build's constant disagree; the document must \
             state {stated:?}"
        );
    }
    // Every view timing out still costs less than the bound a member is
    // supervised under, which is the property that keeps this from being a way
    // to wedge one.
    assert!(
        std::time::Duration::from_secs(MAX_PRE_TURN_SECONDS * MAX_PRE_TURN_COMMANDS as u64)
            < DEFAULT_STALL_TIMEOUT
    );
    // And a view that names no bound is held to the documented default.
    assert_eq!(
        PreTurn {
            command: vec!["queue-depth".to_string()],
            label: None,
            timeout: None,
        }
        .seconds(),
        DEFAULT_PRE_TURN_SECONDS
    );
}

/// The documented `pre-turn-context` payload is the one this build publishes,
/// field for field and outcome for outcome.
#[test]
fn a_pre_turn_context_payload_carries_the_documented_view() {
    let documented = CONTRACT
        .lines()
        .find(|line| line.starts_with("Event kinds:"))
        .expect("the contract names its event kinds");
    for field in [
        "label",
        "command",
        "outcome",
        "bytes",
        "truncated",
        "detail",
    ] {
        assert!(
            documented.contains(&format!("`{field}`")),
            "the contract no longer names the `{field}` this payload carries"
        );
    }

    let captured = PreTurnContext {
        domain: None,
        label: "queue".to_string(),
        command: vec!["./views/queue-depth".to_string(), "--json".to_string()],
        outcome: PreTurnOutcome::Captured,
        bytes: 214,
        truncated: false,
        detail: None,
    };
    let wire = serde_json::to_value(&captured).expect("serializes");
    assert_eq!(wire["outcome"], json!("captured"));
    assert_eq!(wire["bytes"], json!(214));
    // Both absent rather than false/null: a view that was not cut and has
    // nothing to explain says neither, so an older consumer meets no new key.
    assert!(wire.get("truncated").is_none(), "{wire}");
    assert!(wire.get("detail").is_none(), "{wire}");
    assert_eq!(
        serde_json::from_value::<PreTurnContext>(wire).expect("reads back"),
        captured
    );

    // Every outcome the document names is one this build spells the same way.
    for outcome in [
        PreTurnOutcome::Captured,
        PreTurnOutcome::Empty,
        PreTurnOutcome::Failed,
        PreTurnOutcome::Unspawnable,
        PreTurnOutcome::TimedOut,
    ] {
        assert!(
            documented.contains(&format!("`{}`", outcome.as_str())),
            "the contract does not name the `{}` outcome this build publishes",
            outcome.as_str()
        );
        assert_eq!(
            serde_json::to_value(outcome).expect("serializes"),
            json!(outcome.as_str())
        );
    }

    // The reason a degraded view carries is bounded like every payload text
    // field, and the event is not one a consumer renders as a transcript turn.
    let cut = PreTurnContext {
        outcome: PreTurnOutcome::Failed,
        bytes: 0,
        truncated: true,
        detail: Some("x".repeat(MAX_PAYLOAD_TEXT_BYTES)),
        ..captured
    };
    let wire = serde_json::to_value(&cut).expect("serializes");
    assert_eq!(wire["truncated"], json!(true));
    assert_eq!(
        wire["detail"].as_str().map(str::len),
        Some(MAX_PAYLOAD_TEXT_BYTES)
    );
    assert!(!EventKind::PreTurnContext.carries_session());
}

/// The document's rule for telling a catalog *name* from a path or URL is the
/// crate's own [`is_persona_name`], and every form the document names is decided
/// the way it says.
#[test]
fn the_documented_persona_names_are_the_ones_the_crate_looks_up() {
    for name in ["engineer", "crozier/crozier-corpus"] {
        assert!(
            oneagentgraph::persona::is_persona_name(name),
            "the document names {name:?} as a catalog name"
        );
    }
    for reference in [
        "./roles/lead.yaml",
        "./reporter.yaml",
        "https://example.com/engineer.yaml",
    ] {
        assert!(
            !oneagentgraph::persona::is_persona_name(reference),
            "{reference:?} is a ref, not a catalog name"
        );
    }
}

#[test]
fn the_readme_graph_uses_the_current_schema_version() {
    let expected = format!("```yaml\nversion: {SCHEMA_VERSION}\n");
    assert!(
        README.contains(&expected),
        "the README graph example must begin with {expected:?}"
    );
}

/// The README's one graph example is a graph this build reads and would run:
/// parsed through the public schema and held to `validate`, so a shape shown
/// there — the judge list among them — cannot drift from the types.
#[test]
fn the_readme_graph_is_one_this_build_reads_and_validates() {
    let (_, rest) = README
        .split_once("```yaml\n")
        .expect("the README carries a fenced graph example");
    let (document, _) = rest.split_once("```").expect("the fenced example closes");
    let graph: GraphConfig =
        oneagentgraph::yaml::from_str(document).expect("the README graph does not parse");
    oneagentgraph::config::validate(&graph).expect("the README graph must validate");
    let Some(Member::Onejudge(worker)) = graph.members.get("worker") else {
        panic!("the README's worker is a two-party member");
    };
    assert_eq!(
        worker.judge.iter().map(JudgeSide::kind).collect::<Vec<_>>(),
        vec!["oneharness", "llmlint", "command"],
        "the README shows the three judge shapes, in that order"
    );
}

/// The contract documents `deps` on both member variants and both round-trip.
#[test]
fn the_documented_dependency_field_round_trips_on_both_member_kinds() {
    let document = fenced_block("yaml");
    assert_eq!(
        document.matches("deps: []").count(),
        2,
        "the documented graph must carry deps on both member variants"
    );
    let graph: GraphConfig =
        oneagentgraph::yaml::from_str(&document).expect("the documented graph parses");
    let Member::Onejudge(worker) = &graph.members["worker"] else {
        panic!("worker is onejudge")
    };
    assert!(worker.deps.is_empty());
    let Member::Oneharness(reporter) = &graph.members["reporter"] else {
        panic!("reporter is oneharness")
    };
    assert!(reporter.deps.is_empty());
    let round_trip = oneagentgraph::yaml::to_string(&graph).expect("graph serializes");
    assert!(
        !round_trip.contains("deps:"),
        "empty dependencies must remain omitted for older consumers: {round_trip}"
    );
    let reparsed: GraphConfig = oneagentgraph::yaml::from_str(&round_trip).expect("graph reparses");
    assert_eq!(reparsed, graph);
}

/// The contract documents a single-sided member's own `task` and `dir`, and a
/// member that carries neither serializes without either — so a graph document
/// written before they existed round-trips byte-identically.
///
/// The absence is the assertion that matters: these are optional fields on a
/// schema older consumers already read, and one that serialized as `task: null`
/// would be a document those consumers now reject.
#[test]
fn the_documented_member_job_fields_round_trip_and_stay_omitted_when_unset() {
    let document = fenced_block("yaml");
    for field in ["task: null", "dir: null"] {
        assert!(
            document.contains(field),
            "the documented reporter must show `{field}`"
        );
    }
    let graph: GraphConfig =
        oneagentgraph::yaml::from_str(&document).expect("the documented graph parses");
    let Member::Oneharness(reporter) = &graph.members["reporter"] else {
        panic!("reporter is oneharness")
    };
    assert_eq!(reporter.task, None);
    assert_eq!(reporter.dir, None);

    let round_trip = oneagentgraph::yaml::to_string(&graph).expect("graph serializes");
    // The reporter's own rendering rather than the whole graph's: the documented
    // worker carries a `dir` of its own from version 9, so the whole document
    // legitimately shows the key.
    let reporter_alone = oneagentgraph::yaml::to_string(reporter).expect("a member serializes");
    assert!(
        !reporter_alone.contains("task:") && !reporter_alone.contains("dir:"),
        "a member with no job of its own must serialize without either field: {reporter_alone}"
    );
    let reparsed: GraphConfig = oneagentgraph::yaml::from_str(&round_trip).expect("graph reparses");
    assert_eq!(reparsed, graph);

    // And a member that *does* carry them keeps them across the round trip,
    // which is what a consumer writing a graph document depends on.
    let carried = document.replace(
        "    task: null                        # this member's own job; usually --task instead\n",
        "    task: send one status update\n",
    );
    let carried = carried.replace(
        "    dir: null                         # this member's own directory; default the run's \
         --dir\n",
        "    dir: ./api\n",
    );
    let graph: GraphConfig =
        oneagentgraph::yaml::from_str(&carried).expect("the carried graph parses");
    let Member::Oneharness(reporter) = &graph.members["reporter"] else {
        panic!("reporter is oneharness")
    };
    assert_eq!(reporter.task.as_deref(), Some("send one status update"));
    assert_eq!(reporter.dir.as_deref(), Some(std::path::Path::new("./api")));
    let reparsed: GraphConfig =
        oneagentgraph::yaml::from_str(&oneagentgraph::yaml::to_string(&graph).expect("serializes"))
            .expect("reparses");
    assert_eq!(reparsed, graph);
}

/// Everything the documented graph carries that postdates `schedule.start_after`,
/// removed — so a document read under an older schema is refused for the field
/// that journey is about rather than for whichever newer one comes first.
fn drop_what_postdates_the_schedule(graph: &mut GraphConfig) {
    graph.events = None;
    graph.personas = None;
    for member in graph.members.values_mut() {
        match member {
            Member::Oneharness(member) => {
                member.pre_turn.clear();
                member.domain = None;
            }
            Member::Onejudge(member) => {
                member.domain = None;
                member.dir = None;
                member.schedule = None;
                member.scheduled_notes.clear();
                member.idle_compact = None;
                member.required_skills.clear();
            }
        }
    }
    drop_background(graph);
    drop_judge_settings(graph);
}

/// The documented two-party member's onejudge settings, at both levels,
/// removed — they postdate every schema before `version: 10`.
fn drop_judge_settings(graph: &mut GraphConfig) {
    for member in graph.members.values_mut() {
        if let Member::Onejudge(member) = member {
            member.judge_settings.clear();
            for judge in &mut member.judge {
                match judge {
                    JudgeSide::Harness(side) => side.settings.clear(),
                    JudgeSide::Llmlint(side) => side.settings.clear(),
                    JudgeSide::Command(side) => side.settings.clear(),
                }
            }
        }
    }
}

/// The documented members' own `background`, removed from both kinds.
fn drop_background(graph: &mut GraphConfig) {
    for member in graph.members.values_mut() {
        match member {
            Member::Onejudge(member) => member.background = None,
            Member::Oneharness(member) => member.background = None,
        }
    }
}

/// The documented `background` is on both member kinds, gated on the schema
/// that has it, read through the one function that decides what an omission
/// means, and omitted from a member that names none — so a document written
/// before it existed round-trips byte-identically and keeps the liveness it
/// was written under.
#[test]
fn the_documented_background_is_gated_and_omitted_when_unset() {
    let documented = fenced_block("yaml");
    for spelled in ["background: false", "background: true"] {
        assert!(
            documented.contains(spelled),
            "the documented graph must show `{spelled}` on a member"
        );
    }
    let graph: GraphConfig =
        oneagentgraph::yaml::from_str(&documented).expect("the documented graph parses");
    // The document says it on both kinds, and the reading agrees with what it
    // says: the two-party worker holds the run open, the scheduled reporter
    // does not.
    assert_eq!(graph.members["worker"].declared_background(), Some(false));
    assert_eq!(graph.members["reporter"].declared_background(), Some(true));
    assert!(!graph.is_background("worker"));
    assert!(graph.is_background("reporter"));

    // A member naming none: the schedule decides, on either kind — the
    // documented worker is a paced conversation from version 9, so it is a
    // pacemaker until it says otherwise, and unscheduled it holds the run open —
    // and the document round-trips without gaining a key an older consumer
    // would reject.
    let mut unset = graph.clone();
    drop_background(&mut unset);
    assert!(
        unset.is_background("worker"),
        "a scheduled two-party member naming nothing is a pacemaker"
    );
    assert!(
        unset.is_background("reporter"),
        "a scheduled member naming nothing is a pacemaker"
    );
    let mut unscheduled = unset.clone();
    match unscheduled.members.get_mut("worker").expect("worker") {
        Member::Onejudge(worker) => worker.schedule = None,
        Member::Oneharness(_) => panic!("worker is onejudge"),
    }
    assert!(
        !unscheduled.is_background("worker"),
        "an unscheduled member naming nothing holds the run open"
    );
    let rendered = oneagentgraph::yaml::to_string(&unset).expect("the graph serializes");
    assert!(
        !rendered.contains("background"),
        "an absent `background` must stay absent for older consumers: {rendered}"
    );
    let reparsed: GraphConfig = oneagentgraph::yaml::from_str(&rendered).expect("it reparses");
    assert_eq!(reparsed, unset);

    // And the explicit value overrides the default in both directions.
    let mut flipped = unscheduled.clone();
    match flipped.members.get_mut("worker").expect("worker") {
        Member::Onejudge(worker) => worker.background = Some(true),
        Member::Oneharness(_) => panic!("worker is onejudge"),
    }
    match flipped.members.get_mut("reporter").expect("reporter") {
        Member::Oneharness(reporter) => reporter.background = Some(false),
        Member::Onejudge(_) => panic!("reporter is oneharness"),
    }
    assert!(flipped.is_background("worker"));
    assert!(!flipped.is_background("reporter"));

    // Under every schema that predates the field, naming it on either kind is
    // refused by its name — and a member naming none keeps the inference those
    // documents were written under, where the scheduled reporter is background
    // and the worker, which descends from no schedule, is not.
    for older in FIRST_SCHEMA_VERSION..FIRST_BACKGROUND_VERSION {
        // The documented schedule also names a `start_after`, which the
        // schemas before version 4 refuse ahead of anything on the member;
        // read under those, it names none.
        let declared = documented
            .replacen(
                &format!("version: {SCHEMA_VERSION}"),
                &format!("version: {older}"),
                1,
            )
            .replace("start_after: 1800, ", "");
        for kind in ["worker", "reporter"] {
            let mut graph: GraphConfig =
                oneagentgraph::yaml::from_str(&declared).expect("an older graph parses");
            drop_what_postdates_the_schedule(&mut graph);
            let named = graph.members.get_mut(kind).expect("a documented member");
            match named {
                Member::Onejudge(member) => member.background = Some(false),
                Member::Oneharness(member) => member.background = Some(true),
            }
            let error = oneagentgraph::config::validate(&graph)
                .expect_err("the field postdates this schema version");
            assert!(error.to_string().contains("`background`"), "{error}");
            assert!(error.to_string().contains(kind), "{error}");
            assert!(
                error.to_string().contains(&format!(
                    "requires graph schema version {FIRST_BACKGROUND_VERSION}"
                )),
                "version {older}: {error}"
            );
        }
        let mut graph: GraphConfig =
            oneagentgraph::yaml::from_str(&declared).expect("an older graph parses");
        drop_what_postdates_the_schedule(&mut graph);
        oneagentgraph::config::validate(&graph)
            .unwrap_or_else(|err| panic!("version {older} must still validate: {err}"));
        assert!(!graph.is_background("worker"), "version {older}");
        assert!(graph.is_background("reporter"), "version {older}");
    }
}

/// The contract documents `start_after`, a schedule naming none waits `every`
/// from the schema that has it, and one written before serializes without it.
///
/// The omission is the assertion that matters twice over: it is what every
/// schedule already in a consumer's repository is, and it must both keep its old
/// meaning under its old schema and round-trip byte-identically through this
/// crate.
#[test]
fn the_documented_start_after_defaults_to_every_and_stays_omitted_when_unset() {
    let document = fenced_block("yaml");
    assert!(
        document.contains("start_after: 1800"),
        "the documented schedule must show `start_after`"
    );
    let graph: GraphConfig =
        oneagentgraph::yaml::from_str(&document).expect("the documented graph parses");
    let Member::Oneharness(reporter) = &graph.members["reporter"] else {
        panic!("reporter is oneharness")
    };
    let documented = reporter
        .schedule
        .clone()
        .expect("the reporter is scheduled");
    assert_eq!(documented.start_after, Some(1800));
    assert_eq!(documented.first_turn_after(SCHEMA_VERSION), 1800);

    // A schedule naming none: one whole interval under this schema, and the
    // document round-trips without gaining a key an older consumer would reject.
    let unset = document.replace("start_after: 1800, ", "");
    let graph: GraphConfig = oneagentgraph::yaml::from_str(&unset).expect("the graph parses");
    let Member::Oneharness(reporter) = &graph.members["reporter"] else {
        panic!("reporter is oneharness")
    };
    let inherited = reporter
        .schedule
        .clone()
        .expect("the reporter is scheduled");
    assert_eq!(inherited.start_after, None);
    assert_eq!(inherited.first_turn_after(SCHEMA_VERSION), inherited.every);
    let round_trip = oneagentgraph::yaml::to_string(&graph).expect("graph serializes");
    // The reporter's own rendering: the documented worker's schedule names
    // `start_after: 0`, which is a key it is meant to show.
    let reporter_alone = oneagentgraph::yaml::to_string(reporter).expect("a member serializes");
    assert!(
        !reporter_alone.contains("start_after"),
        "a schedule that named no start_after must serialize without one: {reporter_alone}"
    );
    let reparsed: GraphConfig = oneagentgraph::yaml::from_str(&round_trip).expect("graph reparses");
    assert_eq!(reparsed, graph);

    // The same schedule under every schema that predates the field takes its
    // first turn at t=0, which is what those documents have always done — and
    // naming the field there is refused rather than run under a delay nobody
    // asked for.
    for older in FIRST_SCHEMA_VERSION..FIRST_START_AFTER_VERSION {
        assert_eq!(inherited.first_turn_after(older), 0, "version {older}");
        let declared = unset.replacen(
            &format!("version: {SCHEMA_VERSION}"),
            &format!("version: {older}"),
            1,
        );
        let mut graph: GraphConfig =
            oneagentgraph::yaml::from_str(&declared).expect("an older graph parses");
        // The documented graph also carries an `events` block, a `personas`
        // catalog, and a member's own pre-turn views, all of which postdate
        // every schema in this loop; dropping them leaves the schedule as the
        // one thing being read under the older version.
        drop_what_postdates_the_schedule(&mut graph);
        oneagentgraph::config::validate(&graph)
            .unwrap_or_else(|err| panic!("version {older} must still validate: {err}"));
        let named = document.replacen(
            &format!("version: {SCHEMA_VERSION}"),
            &format!("version: {older}"),
            1,
        );
        let mut graph: GraphConfig =
            oneagentgraph::yaml::from_str(&named).expect("the graph parses");
        drop_what_postdates_the_schedule(&mut graph);
        let refused =
            oneagentgraph::config::validate(&graph).expect_err("start_after postdates this schema");
        assert!(
            refused.to_string().contains(&format!(
                "requires graph schema version {FIRST_START_AFTER_VERSION}"
            )),
            "version {older}: {refused}"
        );
    }

    // And `0`, the spelling that asks for the behaviour every schedule had.
    let at_once = document.replace("start_after: 1800", "start_after: 0");
    let graph: GraphConfig =
        oneagentgraph::yaml::from_str(&at_once).expect("the immediate graph parses");
    let Member::Oneharness(reporter) = &graph.members["reporter"] else {
        panic!("reporter is oneharness")
    };
    assert_eq!(
        reporter
            .schedule
            .clone()
            .expect("the reporter is scheduled")
            .first_turn_after(SCHEMA_VERSION),
        0
    );
}

/// The `member-started` payload the contract describes is the typed one this
/// build writes, for both runners and with `start_after` only where it belongs.
///
/// Asserted on the serialized event rather than on the struct: `runner` is the
/// field a consumer branches on, and the fields beside it are what that branch
/// then reads.
#[test]
fn a_member_started_payload_describes_its_runner_and_its_deferred_delay() {
    for named in [
        "runner: library|process",
        "engine",
        "config",
        "worktree",
        "program",
        "args",
        "cwd",
        "start_after",
    ] {
        assert!(
            CONTRACT.contains(&format!("`{named}`")),
            "the contract no longer names `{named}` on member-started"
        );
    }

    let library = MemberStarted {
        domain: None,
        runner: Runner::Library {
            engine: "onejudge".to_string(),
            config: "/scratch/onejudge.yaml".to_string(),
            worktree: "/scratch".to_string(),
        },
        start_after: None,
        truncated: false,
    };
    let written = serde_json::to_value(&library).expect("serializes");
    assert_eq!(
        written,
        json!({
            "runner": "library",
            "engine": "onejudge",
            "config": "/scratch/onejudge.yaml",
            "worktree": "/scratch",
        }),
        "a member taking its turn now must publish no delay, and no field of the other runner"
    );
    assert_eq!(
        serde_json::from_value::<MemberStarted>(written).expect("reads back"),
        library
    );

    let deferred = MemberStarted {
        domain: None,
        runner: Runner::Process {
            program: "oneharness".to_string(),
            args: vec![
                "run".to_string(),
                "--prompt".to_string(),
                "report".to_string(),
            ],
            cwd: "/work".to_string(),
        },
        start_after: Some(1800),
        truncated: false,
    };
    let written = serde_json::to_value(&deferred).expect("serializes");
    assert_eq!(
        written,
        json!({
            "runner": "process",
            "program": "oneharness",
            "args": ["run", "--prompt", "report"],
            "cwd": "/work",
            "start_after": 1800,
        })
    );
    assert_eq!(
        serde_json::from_value::<MemberStarted>(written).expect("reads back"),
        deferred
    );

    // A payload mixing the two runners is not a payload this build can read: a
    // consumer branching on `runner` must never meet a library member with an
    // argv.
    assert!(serde_json::from_value::<MemberStarted>(json!({
        "runner": "library",
        "engine": "onejudge",
        "config": "/scratch/onejudge.yaml",
        "worktree": "/scratch",
        "program": "oneharness",
    }))
    .is_err());
}

/// The contract documents `{task}` and its one escape, and both reach the member.
///
/// Asserted through the built invocation rather than through the expansion
/// function, because what the contract promises is what the member is *given*.
#[test]
fn the_documented_task_token_expands_into_a_members_own_task() {
    for spelling in ["`{task}`", "`{{task}}`"] {
        assert!(
            CONTRACT.contains(spelling),
            "the contract must document {spelling}"
        );
    }
    let workspace = tempfile::tempdir().expect("a workspace");
    std::fs::write(
        workspace.path().join("oneharness.toml"),
        "run_mode = \"fallback\"\nharnesses = [\"claude-code\"]\n",
    )
    .expect("a chain");
    let member: Member = oneagentgraph::yaml::from_str(concat!(
        "kind: oneharness\noneharness_config: ./oneharness.toml\n",
        "task: \"{task}\\n\\nand report it, using {{task}} to say so\"\n",
    ))
    .expect("a member");
    let scratch = workspace.path().join("scratch");
    let context = oneagentgraph::invoke::Context {
        domain: None,
        dir: workspace.path(),
        scratch: &scratch,
        graph_dir: Some(workspace.path()),
        personas: None,
        task: Some("ship the release"),
        task_text: oneagentgraph::config::TaskText::under(SCHEMA_VERSION),
        session: "s",
        oneharness_bin: "oneharness",
        background: false,
    };
    let invocation = oneagentgraph::invoke::build(
        &member,
        &context,
        &mut oneagentgraph::resolve::Resolver::new(),
    )
    .expect("the member builds");
    let oneagentgraph::invoke::Launch::Harness(launch) = invocation.launch else {
        panic!("a single-sided member is driven through the oneharness library")
    };
    assert_eq!(
        launch.prompt,
        "ship the release\n\nand report it, using {task} to say so"
    );
}

#[test]
fn a_graph_with_an_unknown_field_is_rejected() {
    let yaml = format!("{}\nnodes: []\n", fenced_block("yaml").trim_end());
    let error = oneagentgraph::yaml::from_str::<GraphConfig>(&yaml)
        .expect_err("an unknown graph field must not be silently dropped");
    assert!(
        error.to_string().contains("nodes"),
        "the error should name the offending field, got: {error}"
    );
}

#[test]
fn a_member_of_either_kind_rejects_an_unknown_field() {
    // A misspelled member field is the boundary failure a graph author actually
    // hits, and it is inside an internally-tagged enum variant — where a
    // `deny_unknown_fields` that quietly did nothing would leave the typo
    // silently dropped and the member running with a default. Both variants are
    // driven: they carry the attribute independently, so one can regress while
    // the other holds.
    let graph = fenced_block("yaml");
    for (kind, from, to, typo) in [
        ("onejudge", "    mode: bypass", "    moed: bypass", "moed"),
        ("oneharness", "    deps: []", "    dpes: []", "dpes"),
    ] {
        let yaml = graph.replace(from, to);
        assert_ne!(yaml, graph, "the contract no longer shows `{from}`");

        let error = oneagentgraph::yaml::from_str::<GraphConfig>(&yaml).expect_err(&format!(
            "a `{kind}` member's unknown field must not be silently dropped"
        ));
        assert!(
            error.to_string().contains(typo),
            "the error should name the offending `{kind}` field, got: {error}"
        );
    }
}

/// The field list serde derives for `T`, read off its own `unknown field …
/// expected one of …` error — the list `deny_unknown_fields` holds a document
/// to, and therefore the one source of what a member kind accepts.
///
/// Not a list kept in this test: a hand-maintained copy is exactly the drift
/// this gate exists to refuse, one level down.
fn serde_fields<T: serde::de::DeserializeOwned>(minimal: &str) -> BTreeSet<String> {
    let error =
        oneagentgraph::yaml::from_str::<T>(&format!("{minimal}bogus_field_for_the_gate: 1\n"))
            .err()
            .expect("a document carrying a bogus key is refused, or deny_unknown_fields is gone");
    let text = error.to_string();
    let (_, listed) = text
        .split_once("expected one of ")
        .unwrap_or_else(|| panic!("serde no longer lists the fields it expected: {text}"));
    // The YAML reader appends where in the document it stopped; the list is
    // what comes before that.
    let listed = listed.split(" at line ").next().unwrap_or(listed);
    let fields: BTreeSet<String> = listed
        .split(',')
        .map(|field| field.trim().trim_matches('`').to_string())
        .collect();
    assert!(
        fields
            .iter()
            .all(|field| !field.is_empty() && field.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')),
        "the field list read off serde carries something that is not a field: {fields:?} from {text}"
    );
    assert!(
        fields.len() > 3,
        "the field list read off serde is implausibly short: {fields:?} from {text}"
    );
    fields
}

/// The named exceptions to "a `kind: onejudge` member accepts what a `kind:
/// oneharness` member accepts", each with the reason the contract gives, held
/// as one set and reconciled against the contract's own exception paragraph.
///
/// **Why the shared-struct form was rejected, so it is not re-proposed:** one
/// flattened struct of the common settings (`#[serde(flatten)] common: Shared`
/// on each kind) would make the shared list a type rather than a gate — but
/// serde's `deny_unknown_fields` is not supported in combination with
/// `#[serde(flatten)]`, on the outer struct or on the flattened field, and that
/// attribute is the trust boundary
/// [`a_member_of_either_kind_rejects_an_unknown_field`] holds on both variants.
/// The flatten form would have cost the refusal of a typo on every member, so
/// the two structs stay two, and this gate is what holds them together.
#[test]
fn the_two_member_kinds_accept_the_same_settings_up_to_the_named_exceptions() {
    // Each exception, the kind it belongs to, and why — in this test's own
    // source, so the set is decided here and not by whichever field happens to
    // differ.
    let single_sided_only: BTreeMap<&str, &str> = BTreeMap::from([
        (
            "pre_turn",
            "the instruction a two-party member's worker turn opens on is composed by onejudge \
             (the supervisor's own last words), and this crate has no seam that prepends to it \
             without changing onejudge — the note seam is the one candidate that could lift this",
        ),
        (
            "oneharness_config",
            "a two-party member names one config per side, `agent.oneharness_config` and each \
             harness judge's `oneharness_config`: the same setting spelled per party",
        ),
    ]);
    let two_party_only: BTreeMap<&str, &str> = BTreeMap::from([
        (
            "base_config",
            "the onejudge base document is a property of a conversation",
        ),
        ("agent", "one of the two sides of a conversation"),
        (
            "judge",
            "the other side of a conversation — one judge, or a panel of them",
        ),
        (
            "mode",
            "the approval posture onejudge runs the conversation under; a single-sided member's \
             is its own oneharness config's",
        ),
        (
            "max_turns",
            "the turn ceiling of a conversation; a single-sided member has exactly one turn per \
             firing",
        ),
        (
            "judge_settings",
            "onejudge settings for the provider block a conversation's judge side composes, \
             which a single-sided member does not have",
        ),
        (
            "scheduled_notes",
            "a scheduled note is held for a turn's end, and holding a note for a turn's end \
             needs a conversation",
        ),
        (
            "idle_compact",
            "it compacts the sides of a conversation, which a single-sided member does not have",
        ),
        (
            "required_skills",
            "onejudge delivers each skill to a conversation's worker and holds it to them in its \
             judge's prompt, and a single-sided member has no judge",
        ),
    ]);

    // A judge's own `settings` is two-party-only one level down: every judge
    // shape reads it, and the single-sided member, which has no judge, does not.
    for shape in [
        "oneharness_config: ./j.toml",
        "kind: llmlint",
        "command: [c]",
    ] {
        let judge: JudgeSide =
            oneagentgraph::yaml::from_str(&format!("{shape}\nsettings: {{x: 1}}\n"))
                .unwrap_or_else(|err| panic!("{shape}: a judge reads `settings`: {err}"));
        assert_eq!(judge.settings()["x"], json!(1), "{shape}");
    }
    assert!(
        !serde_fields::<OneharnessMember>("oneharness_config: ./a.toml\n").contains("settings"),
        "a single-sided member has no judge, so no judge's `settings`"
    );

    let onejudge = serde_fields::<OnejudgeMember>(concat!(
        "base_config: ./b.yaml\nmode: bypass\n",
        "agent: {oneharness_config: ./a.toml}\njudge: {oneharness_config: ./j.toml}\n",
    ));
    let oneharness = serde_fields::<OneharnessMember>("oneharness_config: ./a.toml\n");

    // Each direction of the symmetric difference, held to its exception set —
    // and a failure names the field, because that is what whoever added it
    // needs to read.
    for (carried_by, not_by, only, exceptions) in [
        (
            "kind: oneharness",
            "kind: onejudge",
            oneharness
                .difference(&onejudge)
                .cloned()
                .collect::<BTreeSet<_>>(),
            &single_sided_only,
        ),
        (
            "kind: onejudge",
            "kind: oneharness",
            onejudge
                .difference(&oneharness)
                .cloned()
                .collect::<BTreeSet<_>>(),
            &two_party_only,
        ),
    ] {
        let named: BTreeSet<String> = exceptions
            .keys()
            .map(|field| (*field).to_string())
            .collect();
        let drifted: Vec<&String> = only.difference(&named).collect();
        assert!(
            drifted.is_empty(),
            "{drifted:?} is carried by a `{carried_by}` member and not by a `{not_by}` one, and is \
             not a named exception — either give both kinds the field, or name the exception here \
             and in docs/contract.md with its reason. The exceptions on record, with theirs: \
             {exceptions:#?}"
        );
        let lifted: Vec<&String> = named.difference(&only).collect();
        assert!(
            lifted.is_empty(),
            "{lifted:?} is named here as a `{carried_by}`-only exception but both kinds now carry \
             it — retire the exception here and in docs/contract.md"
        );
    }

    // The prose and the gate name one set: every field-shaped token the
    // contract's exception passage backticks is an exception here, and every
    // exception here is backticked there.
    let (_, passage) = CONTRACT
        .split_once("**The settings a `kind: onejudge` member accepts are now")
        .expect("the contract no longer carries the exception passage");
    let passage = passage.lines().next().expect("the passage is one bullet");
    let every_field: BTreeSet<&str> = onejudge.union(&oneharness).map(String::as_str).collect();
    let documented: BTreeSet<String> = backticked_in(passage)
        .into_iter()
        .filter(|token| every_field.contains(token.as_str()))
        .collect();
    let gated: BTreeSet<String> = single_sided_only
        .keys()
        .chain(two_party_only.keys())
        .map(|field| (*field).to_string())
        .collect();
    assert_eq!(
        documented, gated,
        "the exceptions docs/contract.md names and the ones this gate holds are not one set"
    );
}

/// The keys the contract says a graph's onejudge settings may not name are the
/// keys the code refuses, at each level, read out of the `version: 10` bullet
/// itself — and that bullet still says values pass as written, unresolved.
#[test]
fn the_documented_composed_keys_are_the_ones_the_code_refuses() {
    use oneagentgraph::config::{JUDGE_ENTRY_COMPOSED, JUDGE_SETTINGS_COMPOSED};
    let (_, bullet) = CONTRACT
        .split_once("- From `version: 10`, a graph passes **onejudge settings**")
        .expect("the contract no longer carries the version 10 bullet");
    let bullet = bullet.lines().next().expect("the bullet is one line");
    let listed = |opening: &str, closing: char| -> Vec<String> {
        let (_, rest) = bullet
            .split_once(opening)
            .unwrap_or_else(|| panic!("the bullet no longer says {opening:?}"));
        let (list, _) = rest.split_once(closing).expect("the list closes");
        backticked_in(list)
    };
    assert_eq!(
        listed("in `judge_settings`, any of", ';'),
        JUDGE_SETTINGS_COMPOSED.to_vec(),
        "docs/contract.md and config::JUDGE_SETTINGS_COMPOSED name different keys"
    );
    assert_eq!(
        listed("in a judge's `settings`, any of", '.'),
        JUDGE_ENTRY_COMPOSED.to_vec(),
        "docs/contract.md and config::JUDGE_ENTRY_COMPOSED name different keys"
    );
    assert!(
        bullet.contains("**Values are passed as written and never path-resolved**"),
        "the contract no longer says settings pass through unresolved"
    );
}

/// The two single spellings the contract's judge bullet names read as the
/// one-element list they are shorthand for, through the member they sit on —
/// which is the field that reads both spellings — and write back in the
/// mapping shape they came from rather than as a list, so a graph written
/// before the list existed is written back in the shape it was written in.
#[test]
fn the_documented_single_judge_spellings_are_the_one_element_list() {
    let documented: Vec<String> = backticked()
        .into_iter()
        .filter(|token| token.starts_with("judge: {"))
        .collect();
    assert_eq!(
        documented.len(),
        2,
        "the contract no longer shows both single-judge spellings: {documented:?}"
    );
    for spelling in &documented {
        let spelling = spelling.replace("...", "./oneharness.judge.toml");
        let member: OnejudgeMember = oneagentgraph::yaml::from_str(&format!(
            "base_config: ./b.yaml\nmode: bypass\nagent: {{oneharness_config: ./a.toml}}\n{spelling}\n"
        ))
        .unwrap_or_else(|err| panic!("the documented `{spelling}` does not parse: {err}"));
        assert_eq!(member.judge.len(), 1, "{spelling}");
        let expected = if spelling.contains("command") {
            JudgeSide::Command(oneagentgraph::config::JudgeCommand {
                command: vec!["./oneharness.judge.toml".to_string()],
                label: None,
                settings: Default::default(),
            })
        } else {
            JudgeSide::Harness(oneagentgraph::config::JudgeHarness {
                oneharness_config: ConfigRef("./oneharness.judge.toml".to_string()),
                model: None,
                label: None,
                settings: Default::default(),
            })
        };
        assert_eq!(member.judge[0], expected, "{spelling}");
        let written = oneagentgraph::yaml::to_string(&member).expect("a member serializes");
        assert!(
            written.contains("judge:\n  ") && !written.contains("judge:\n  - "),
            "one side must write back as the mapping it read from:\n{written}"
        );
    }
}

#[test]
fn an_agent_side_streams_unless_the_graph_turns_it_off() {
    assert!(
        CONTRACT.contains("stream: true                    # default true; false = report-only"),
        "the contract no longer states the streaming default this test pins"
    );

    let defaulted: AgentSide =
        oneagentgraph::yaml::from_str("oneharness_config: ./oneharness.toml\n")
            .expect("an agent side without `stream` must parse");
    assert!(defaulted.stream, "streaming is on unless turned off");

    let off: AgentSide =
        oneagentgraph::yaml::from_str("oneharness_config: ./oneharness.toml\nstream: false\n")
            .expect("an agent side with `stream: false` must parse");
    assert!(!off.stream, "report-only is what `stream: false` asks for");
}

#[test]
fn the_documented_cli_names_every_command_the_binary_accepts() {
    let usage = fenced_block("");
    for command in [
        "run",
        "validate",
        "trigger",
        "cancel",
        "interrupt",
        "history",
        "health",
        "smoke",
        "sweep",
        "persona",
    ] {
        assert!(
            usage.contains(&format!("oneagentgraph {command}")),
            "the contract's CLI block no longer documents `{command}`"
        );
    }
    for flag in [
        "--task",
        "--task-file",
        "--dir",
        "--label",
        "--set",
        "--event-filter",
        "--follow-events",
        "--continues",
        "--compact-above-tokens",
        "--output",
        "--detach",
        "--mode",
        "--dry-run",
        "--min-age-hours",
        "--format",
        "--input",
        "--input-file",
    ] {
        assert!(
            usage.contains(flag),
            "the contract's CLI block no longer documents `{flag}`"
        );
    }
}

/// `cancel --mode` names exactly `CancelMode`'s variants in lower case, each
/// mapped to its namesake, and the contract states the enum, the signal file
/// each mode writes, and that `--kill` was removed for `--mode kill`.
#[test]
fn the_documented_cancel_modes_are_the_library_modes_the_flag_maps_to() {
    use clap::ValueEnum as _;
    use oneagentgraph::cli::CancelModeArg;

    let declared = fenced_block("rust cancel");
    assert!(declared.contains("pub enum CancelMode { Stop, Kill, Finish }"));
    assert!(declared.contains(
        "pub fn cancel(root: &Path, run_id: &RunId, scope: &CancelScope, mode: CancelMode) -> \
         Result<usize, Error>;"
    ));

    // Exhaustive, so a mode added to the library and not here fails to compile
    // rather than going undocumented.
    let spelled = |mode: CancelMode| match mode {
        CancelMode::Stop => "stop",
        CancelMode::Kill => "kill",
        CancelMode::Finish => "finish",
    };
    let values: Vec<String> = CancelModeArg::value_variants()
        .iter()
        .map(|arg| {
            let name = arg
                .to_possible_value()
                .expect("a visible value")
                .get_name()
                .to_string();
            assert_eq!(spelled(CancelMode::from(*arg)), name);
            assert_eq!(CancelModeArg::from(CancelMode::from(*arg)), *arg);
            name
        })
        .collect();
    assert_eq!(values, ["stop", "kill", "finish"]);

    let usage = fenced_block("");
    assert!(usage.contains("oneagentgraph cancel RUN [MEMBER] [--mode stop|kill|finish]"));
    let paragraph = CONTRACT
        .lines()
        .find(|line| line.starts_with("**Cancel.**"))
        .expect("the contract no longer describes cancel");
    for stated in [
        "`<run>/signals/stop`",
        "`<member>.stop`",
        "`<run>/signals/finish`",
        "`<member>.finish`",
        "`cause: cancelled`",
        "defaulting to `stop`",
        "**`--kill` was removed** in favour of `--mode kill`",
    ] {
        assert!(
            paragraph.contains(stated),
            "the contract no longer states {stated}"
        );
    }
}

/// `--detach` prints `{run_id, events_path, pid}` and exits 0 — three keys the
/// contract names, and the shape a caller parses to find the run it just left
/// behind. Driven through the type so a rename here fails against the document.
#[test]
fn the_detach_answer_carries_the_three_keys_the_contract_names() {
    let sentence = CONTRACT
        .lines()
        .find(|line| line.contains("--detach` prints"))
        .expect("the contract no longer describes what --detach prints");
    for key in ["run_id", "events_path", "pid"] {
        assert!(
            sentence.contains(key),
            "the contract's --detach answer no longer names `{key}`"
        );
    }

    let started = Started {
        run_id: RunId::parse("node-scope-1786171301679-1447994").expect("a run id"),
        events_path: "/state/node-scope/events.jsonl".into(),
        pid: 1_447_994,
    };
    let rendered = serde_json::to_value(&started).expect("an answer");
    let keys: BTreeSet<&str> = rendered
        .as_object()
        .expect("a mapping")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        ["run_id", "events_path", "pid"]
            .into_iter()
            .collect::<BTreeSet<_>>()
    );
    // And it round-trips, because a caller that reads it back has to get the
    // same three values it was handed.
    assert_eq!(
        serde_json::from_value::<Started>(rendered).expect("round-trips"),
        started
    );
}

/// Where the contract names the path-valued keys a member's oneharness config
/// has anchored to its own directory.
const ANCHORED_PATHS_SENTENCE: &str = "The path-valued keys this applies to:";

/// The contract's list of anchored path keys and the crate's are one list.
///
/// The set is a contract in both directions: a key the document names and this
/// build does not anchor is a promise nothing keeps, and one this build anchors
/// without the document is a config value silently rewritten under its author.
/// Neither can be caught by the fenced-block tests above — the list is prose,
/// because it is a rule about a *neighbouring* tool's schema rather than a shape
/// of this crate's own — so it is checked here instead.
#[test]
fn the_documented_path_keys_are_the_ones_a_members_config_has_anchored() {
    let (_, rest) = CONTRACT
        .split_once(ANCHORED_PATHS_SENTENCE)
        .unwrap_or_else(|| panic!("docs/contract.md no longer says {ANCHORED_PATHS_SENTENCE:?}"));
    // The sentence alone: everything after it names what is *not* anchored.
    let sentence = rest.split_once(". ").map_or(rest, |(head, _)| head);
    let documented: BTreeSet<String> = backticked_in(sentence)
        .into_iter()
        // A key inside a table is named as its author writes it —
        // `[harness.<id>.variant.<name>] env_file` — and the key is the last word
        // of that.
        .filter_map(|token| token.split_whitespace().last().map(str::to_string))
        .collect();
    let anchored: BTreeSet<String> = oneagentgraph::invoke::ANCHORED_PATHS
        .iter()
        .copied()
        .chain(std::iter::once(
            oneagentgraph::invoke::ANCHORED_VARIANT_PATH,
        ))
        .map(str::to_string)
        .collect();
    assert_eq!(
        documented, anchored,
        "the contract and this build disagree about which paths in a member's \
         oneharness config are anchored to that config's own directory"
    );
}

#[test]
fn transcript_record_goldens_round_trip_without_content_copies() {
    let values: Vec<Value> =
        serde_json::from_str(&fenced_block("json transcript-turns")).expect("documented records");
    let mut invalid_identity = values[0].clone();
    invalid_identity["transcript"]["history_id"] = json!("not-a-uuid");
    assert!(
        serde_json::from_value::<TurnStarted>(invalid_identity).is_err(),
        "transcript identities are UUIDs"
    );
    let mut invalid_opening = values[0].clone();
    invalid_opening["transcript"]["index"] = json!(0);
    assert!(
        serde_json::from_value::<TurnStarted>(invalid_opening).is_err(),
        "opening references cannot carry activity indices"
    );
    let mut invalid_activity = values[2].clone();
    invalid_activity["transcript"]
        .as_object_mut()
        .unwrap()
        .remove("index");
    assert!(
        serde_json::from_value::<TurnActivity>(invalid_activity).is_err(),
        "activity references require an index"
    );
    let started: TurnStarted = serde_json::from_value(values[0].clone()).expect("opening");
    let message: TurnMessage = serde_json::from_value(values[1].clone()).expect("message");
    let activity: TurnActivity = serde_json::from_value(values[2].clone()).expect("activity");
    for (actual, expected) in [
        serde_json::to_value(started).unwrap(),
        serde_json::to_value(message).unwrap(),
        serde_json::to_value(activity).unwrap(),
    ]
    .into_iter()
    .zip(values)
    {
        assert_eq!(actual, expected);
        for name in [
            "instruction",
            "instruction_truncated",
            "text",
            "truncated",
            "detail",
            "output",
            "output_truncated",
        ] {
            assert!(actual.get(name).is_none(), "{name}: {actual}");
        }
    }
}

/// The contract states sealed members as this build declares them: the field
/// and its gate, the one function that answers a member's domain, that a sealed
/// member carries command judges, and every sealed payload — each documented
/// payload is what `sealed::outward` makes of a full one, and reads back
/// through the type that declares it.
#[test]
fn the_documented_sealed_members_are_what_this_build_declares() {
    use oneagentgraph::config::{member_domain, FIRST_DOMAIN_VERSION};
    use oneagentgraph::event::InterruptOutcome;
    use oneagentgraph::sealed::outward;

    assert_eq!(FIRST_DOMAIN_VERSION, 14);
    assert_eq!(SCHEMA_VERSION, FIRST_DOMAIN_VERSION);
    let documented = fenced_block("yaml");
    assert!(documented.starts_with("version: 14\n"), "{documented}");
    let graph: GraphConfig = oneagentgraph::yaml::from_str(&documented).expect("parses");
    oneagentgraph::config::validate(&graph).expect("the documented graph validates");
    assert_eq!(graph.members["reporter"].domain(), Some("acme"));
    assert_eq!(graph.members["worker"].domain(), None);
    // The same document declaring the schema before it is refused by the
    // field's name, once nothing older refuses it first.
    let mut older: GraphConfig =
        oneagentgraph::yaml::from_str(&documented.replace("version: 14\n", "version: 13\n"))
            .expect("parses");
    let err = oneagentgraph::config::validate(&older)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("`domain`") && err.contains("requires graph schema version 14"),
        "{err}"
    );
    if let Some(Member::Oneharness(reporter)) = older.members.get_mut("reporter") {
        reporter.domain = None;
    }
    oneagentgraph::config::validate(&older).expect("a schema-13 graph naming none still loads");
    // A name that is not a domain's is refused where the graph is read.
    let misnamed: GraphConfig =
        oneagentgraph::yaml::from_str(&documented.replace("domain: acme ", "domain: Acme_1 "))
            .expect("parses");
    assert!(oneagentgraph::config::validate(&misnamed)
        .unwrap_err()
        .to_string()
        .contains("is not a domain name"));

    // The declared surface, as the contract spells it.
    let surface = fenced_block("rust sealed-members");
    for declared in [
        "pub domain: Option<String>   // on OnejudgeMember and OneharnessMember; default None",
        "pub fn member_domain(graph: &GraphConfig, member: &str) -> Result<Option<String>, Error>;",
        "pub enum InterruptOutcome { Delivered, NoTurn, Failed, Invalid }",
    ] {
        assert!(surface.contains(declared), "{declared} is undocumented");
    }
    let _: fn(&GraphConfig, &str) -> Result<Option<String>, oneagentgraph::error::Error> =
        member_domain;
    // The field's own answer needs no file: a member naming a domain whose
    // config cannot be read is still asked about a member this graph has.
    assert!(member_domain(&graph, "nobody").is_err());
    for (outcome, word) in [
        (InterruptOutcome::Delivered, "delivered"),
        (InterruptOutcome::NoTurn, "no-turn"),
        (InterruptOutcome::Failed, "failed"),
        (InterruptOutcome::Invalid, "invalid"),
    ] {
        assert_eq!(serde_json::to_value(outcome).expect("serializes"), word);
        assert!(CONTRACT.contains(&format!("`{word}`")), "{word}");
    }

    let bullet = CONTRACT
        .lines()
        .find(|line| line.starts_with("- From `version: 14`"))
        .expect("the contract declares version 14");
    for stated in [
        "`domain`",
        "`--set members.<name>.domain=<name>`",
        "`oneagentgraph::config::member_domain(&GraphConfig, member) -> Result<Option<String>, Error>`",
        "`ONEHARNESS_DOMAIN`",
        "sealed sides differ: worker=acme judge[reviewer]=none",
        "an llmlint side",
        "command provider",
        "A sealed member may carry `kind: command` judges",
        "anchored to the graph document's directory",
        "`agentgraph/<member>`",
        "`Domain::inherited_live`",
        "`Domain::open_live`",
        "`LiveArea::child_env()`",
        "run one at a time",
        "(schema version 4)",
    ] {
        assert!(bullet.contains(stated), "{stated} is undocumented");
    }
    assert_eq!(oneagentgraph::control::CONTROL_SCHEMA_VERSION, 4);
    assert_eq!(oneagentgraph::sealed::SCRATCH_ROOT, "agentgraph");
    let rule = CONTRACT
        .lines()
        .find(|line| {
            line.starts_with("- **One rule for every outward string of a sealed member.**")
        })
        .expect("the contract states the rule");
    for stated in [
        "`oneagentgraph::sealed::outward`",
        "`oneharness_core::domain::shape::event`",
        "`shape::report`",
        "`sealed_report`",
        "No interrupt's words are written outside the domain",
        "`turn-completed` and `member-heartbeat` say what they always said",
    ] {
        assert!(rule.contains(stated), "{stated} is undocumented");
    }
    // The schema ids the rule says each payload moved to.
    for (kind, schema) in oneagentgraph::event::payload_schemas() {
        let moved = matches!(
            kind,
            EventKind::TurnStarted
                | EventKind::TurnMessage
                | EventKind::TurnActivity
                | EventKind::NoteAdmitted
                | EventKind::NoteWithdrawn
        );
        let version = if moved { 3 } else { 2 };
        assert!(
            schema.to_string().ends_with(&format!("@{version}")),
            "{schema}"
        );
    }

    // Each documented sealed payload is what the rule makes of a full one.
    let full = |value: Value| value.as_object().cloned().expect("a mapping");
    let sealed = |kind: EventKind, payload: Value| {
        let acme =
            oneagentgraph::config::DomainName::try_from("acme".to_string()).expect("a domain name");
        Value::Object(outward(&acme, kind, &full(payload), Vec::new()).0)
    };
    let block = |name: &str| -> Value {
        serde_json::from_str(&fenced_block(&format!("json {name}")))
            .unwrap_or_else(|err| panic!("{name} is not JSON: {err}"))
    };
    let located = serde_json::json!({
        "history_dir": "/state/oneharness/history", "history_project": "project",
        "history_session": "session",
        "history_id": "01a00d0f-c094-7660-b26c-8a53baaf9c3b",
    });
    assert_eq!(
        sealed(
            EventKind::TurnStarted,
            serde_json::json!({
                "turn": 1, "role": "assistant", "instruction": "do the confidential thing",
                "started_at": "2026-12-08T00:00:00.000Z", "origin": "task",
                "transcript": located,
            })
        ),
        block("sealed-turn-started")
    );
    assert_eq!(
        sealed(
            EventKind::TurnActivity,
            serde_json::json!({
                "kind": "tool_call", "name": "Bash", "detail": "just check", "output": "ok",
                "tool_call_id": "t1", "index": 0, "category": "shell", "chars": 21,
                "transcript": located,
            })
        ),
        block("sealed-turn-activity")
    );
    assert_eq!(
        sealed(
            EventKind::TurnMessage,
            serde_json::json!({
                "turn": 1, "role": "assistant", "text": "what the worker said", "chars": 412,
            })
        ),
        block("sealed-turn-message")
    );
    assert_eq!(
        sealed(
            EventKind::OneharnessSession,
            serde_json::json!({
                "role": "agent", "turn": 1, "identity": "claude-code:cleared",
                "session_id": "54e7ad34", "history_dir": "/state/oneharness/history",
                "history_project": "project", "history_session": "session",
                "history_id": "01a00d0f-c094-7660-b26c-8a53baaf9c3b",
            })
        ),
        block("sealed-oneharness-session")
    );
    // A view's label and argv are the graph document's own: put back from
    // what the graph declares, and never copied out of the payload.
    let view = full(serde_json::json!({
        "label": "queue", "command": ["something", "else"],
        "outcome": "failed", "bytes": 0,
        "detail": "./views/queue-depth exited 1: the queue is on fire",
    }));
    let acme =
        oneagentgraph::config::DomainName::try_from("acme".to_string()).expect("a domain name");
    let (mut shaped, _) = outward(&acme, EventKind::PreTurnContext, &view, Vec::new());
    assert!(shaped.get("label").is_none() && shaped.get("command").is_none());
    oneagentgraph::sealed::declared_view(
        &mut shaped,
        &view,
        &[(
            "queue".to_string(),
            vec!["./views/queue-depth".to_string(), "--json".to_string()],
        )],
    );
    // In the order the documented payload spells it.
    assert_eq!(Value::Object(shaped), block("sealed-pre-turn-context"));
    assert_eq!(
        sealed(
            EventKind::MemberSettled,
            serde_json::json!({
                "completed": true,
                "verdict": [{"criterion": "no-tbd", "kind": "boolean",
                             "verdict": {"value": true, "reason": "nothing is TBD"}}],
                "completion_reason": "completed",
                "report_path": "/state/run/members/worker/report.json",
                "sealed_report": "acme:onejudge/onejudge-report-18ef75b0cd77dd26-2e83c1-0",
            })
        ),
        block("sealed-member-settled")
    );
    assert_eq!(
        sealed(
            EventKind::MemberDied,
            serde_json::json!({
                "rule": "provider-failure", "cause": "fallback_chain_exhausted",
                "detail": "claude-code:first [auth], claude-code:second [quota]",
                "exit_code": 1, "stderr_tail": "401 Unauthorized",
                "candidates": [
                    {"identity": "claude-code:first", "failure_kind": "auth",
                     "detail": "claude-code: not logged in"},
                    {"identity": "claude-code:second", "failure_kind": "quota",
                     "detail": "the subscription is exhausted"},
                ],
            })
        ),
        block("sealed-member-died")
    );
    assert_eq!(
        sealed(
            EventKind::TurnInterrupted,
            serde_json::json!({
                "member": "worker", "delivered": false, "input_bytes": 48, "outcome": "failed",
                "reason": "`oneharness interrupt` answered nothing; its standard error said: no",
            })
        ),
        block("sealed-turn-interrupted")
    );
    // And each reads back, unchanged, through the type that declares it.
    fn reads_back<T: serde::de::DeserializeOwned + serde::Serialize>(documented: &Value) {
        let read: T = serde_json::from_value(documented.clone())
            .unwrap_or_else(|err| panic!("{documented} does not read: {err}"));
        assert_eq!(
            &serde_json::to_value(&read).expect("serializes"),
            documented
        );
    }
    reads_back::<oneagentgraph::event::TurnStarted>(&block("sealed-turn-started"));
    reads_back::<oneagentgraph::event::TurnActivity>(&block("sealed-turn-activity"));
    reads_back::<oneagentgraph::event::TurnMessage>(&block("sealed-turn-message"));
    reads_back::<oneagentgraph::event::OneharnessSession>(&block("sealed-oneharness-session"));
    reads_back::<oneagentgraph::event::PreTurnContext>(&block("sealed-pre-turn-context"));
    reads_back::<oneagentgraph::event::MemberDied>(&block("sealed-member-died"));
    reads_back::<oneagentgraph::event::TurnInterrupted>(&block("sealed-turn-interrupted"));
    // An unsealed payload carries none of it: no `domain`, and nothing withheld.
    let unsealed = oneagentgraph::event::TurnMessage {
        domain: None,
        chars: None,
        transcript: None,
        turn: 1,
        role: "assistant".into(),
        text: Some("what the worker said".into()),
        truncated: false,
        origin: None,
    };
    assert_eq!(
        serde_json::to_value(&unsealed).expect("serializes"),
        serde_json::json!({"turn": 1, "role": "assistant", "text": "what the worker said"})
    );
}
