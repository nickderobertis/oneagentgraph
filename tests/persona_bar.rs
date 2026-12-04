//! Every bar this crate ships demands only what a member can settle inside its
//! own run — "What a bar may demand" in `docs/persona-format.md` gives the two
//! shapes that cannot be and why. This file holds the shipped roles there, by
//! the vocabulary of that class rather than one wording of it.
//!
//! ## The audit the list was written from
//!
//! Every shipped role was read against the class, and only `engineer` carried
//! it. The rest are recorded here because "already sound" is a finding a later
//! reader needs the reason for:
//!
//! * `docs-writer` — brings no completion criterion of its own, and its review
//!   contract asks only for accuracy against the code and prose a maintainer can
//!   use. Both are readable in the run that produced them.
//! * `planner` — its bar is a property of the plan it is handed: actionable
//!   subtasks, explicit dependencies, named interfaces.
//! * `researcher` — cited sources, facts held apart from inferences, and no
//!   project file modified. The last is about what the worker itself did.
//! * `reviewer` — findings tied to specific code and ranked, each verified
//!   against that code. Verifying a claim against the source is the work, not a
//!   tier someone else runs over it afterwards.
//!
//! Every shipped role also keeps publication with whoever the task gives it to,
//! which "What a bar may demand" states beside the class above and
//! [`every_shipped_supervisor_leaves_publication_to_its_owner`] holds.

use oneagentgraph::persona::{merge, Persona, SHIPPED_PERSONAS};

/// A base bringing no supervisor and no bar of its own, so what the merge leaves
/// under `user:` is the shipped role's own bar rather than an operator's layered
/// under it.
///
/// The real [`merge`] rather than a hand-read of the YAML: what a judge is handed
/// is the merged config, and a bar that arrived some other way is not the one
/// under test.
const BARE_BASE: &str = "provider:\n  kind: oneharness\n";

struct Bar {
    persona: Option<String>,
    done_when: Option<String>,
}

impl Bar {
    fn clauses(&self) -> Vec<(&'static str, &str)> {
        [
            ("user.persona", self.persona.as_deref()),
            ("user.done_when", self.done_when.as_deref()),
        ]
        .into_iter()
        .filter_map(|(field, clause)| clause.map(|clause| (field, clause)))
        .collect()
    }
}

fn bar(name: &str, document: &str) -> Bar {
    let persona =
        Persona::parse(document, name).unwrap_or_else(|err| panic!("{name} does not load: {err}"));
    let merged = merge(BARE_BASE, "base.yaml", &persona)
        .unwrap_or_else(|err| panic!("{name} does not merge: {err}"));
    let user = merged.get("user").cloned().unwrap_or_default();
    let field = |key: &str| {
        user.get(key)
            .map(|value| {
                value
                    .as_str()
                    .unwrap_or_else(|| panic!("{name}'s `user.{key}` is not a string"))
                    .to_string()
            })
            .filter(|clause| !clause.trim().is_empty())
    };
    Bar {
        persona: field("persona"),
        done_when: field("done_when"),
    }
}

fn shipped_bars() -> Vec<(&'static str, Bar)> {
    SHIPPED_PERSONAS
        .iter()
        .map(|(name, document)| (*name, bar(name, document)))
        .collect()
}

/// Word prefixes no shipped bar may use, one group per shape.
///
/// A word naming a proof method or a check tier makes the bar decide how a
/// criterion is met, which only that criterion knows and which a role shipped to
/// an unseen repository cannot know exists. A word naming work that lands after
/// the run points at state no member can observe while it is still the one that
/// would have to satisfy it.
///
/// Matched as prefixes so every inflection is caught — `gate` has to catch
/// `gates` and `gated`. A prefix written in capitals is matched case-sensitively:
/// `CI` must find `CI` without finding `cite`, which is an ordinary word in a
/// research bar.
///
/// Three words the operator repository's own version of this list carries are
/// deliberately absent, because a *shipped* bar is not one clause shared by a
/// plan, a report, and a diff alike — it is a role, and a role's subject matter
/// is its own:
///
/// * `test` and `coverage` — an implementation role must keep demanding tests
///   that drive the real interface and coverage that does not regress. What it
///   may not do is name the tier that proves them, which is what the entries
///   below catch.
/// * `push` — every one of these bars is written in the stance of pushing the
///   worker, and the prefix cannot tell that from pushing a branch. The class it
///   would catch is already covered by `remote`, `merge`, `change request`,
///   `publish`, and `CI`.
///
/// The one paragraph allowed some of these words is a bar's publication-ownership
/// rule (see [`publication_rule`]): it names publication only to forbid asking for
/// it, so [`PUBLICATION_ACTIONS`] are lifted there and every other stem still
/// applies.
const OUT_OF_REACH: &[&str] = &[
    // Decides how a criterion is proven.
    "end to end",
    "end-to-end",
    "gate",
    "pipeline",
    "suite",
    "green",
    "check",
    "lint",
    "inspection",
    "verification",
    "enforce",
    // Points at state that arrives after the run has ended.
    "remote",
    "merge",
    "pull request",
    "change request",
    "deploy",
    "publish",
    "approve",
    "approval",
    // Both at once.
    "CI",
];

/// Whether `clause` uses `stem` at the start of a word, in any inflection.
///
/// A word boundary and an open suffix rather than a bare substring search: a
/// search that got either wrong would fail a bar that is fine or pass one that is
/// not.
fn uses(clause: &str, stem: &str) -> bool {
    let cased = stem.chars().any(|letter| letter.is_ascii_uppercase());
    let haystack = if cased {
        clause.to_string()
    } else {
        clause.to_lowercase()
    };
    let needle = if cased {
        stem.to_string()
    } else {
        stem.to_lowercase()
    };
    haystack.match_indices(&needle).any(|(at, _)| {
        haystack[..at]
            .chars()
            .next_back()
            .is_none_or(|before| !before.is_alphanumeric())
    })
}

/// `clause` with every run of whitespace collapsed to one space.
///
/// A bar is a wrapped block scalar, so `pull request` and `end to end` are as
/// likely to arrive with a newline through the middle as with a space; a search
/// over the raw text would miss exactly the multi-word demands it exists to
/// catch.
fn flowing(clause: &str) -> String {
    clause.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn out_of_reach(clause: &str) -> Vec<&'static str> {
    let paragraphs: Vec<String> = paragraphs(clause).map(flowing).collect();
    OUT_OF_REACH
        .iter()
        .copied()
        .filter(|stem| {
            paragraphs.iter().any(|paragraph| {
                uses(paragraph, stem)
                    && !(PUBLICATION_ACTIONS.contains(stem) && is_publication_rule(paragraph))
            })
        })
        .collect()
}

/// `clause` split on its blank lines, which is how a block-scalar bar separates
/// one rule from the next.
fn paragraphs(clause: &str) -> impl Iterator<Item = &str> {
    clause
        .split("\n\n")
        .filter(|paragraph| !paragraph.trim().is_empty())
}

/// Words that make a paragraph a publication-ownership rule rather than a demand:
/// it is about publication, it forbids asking for it, and it names the task as
/// the only thing that can grant it. A paragraph demanding a merge lacks the
/// forbidding half, so it gets no exemption from [`OUT_OF_REACH`].
const PUBLICATION_RULE_MARKERS: &[&str] = &[
    "publication",
    "never ask",
    "unless the task",
    "expressly grant",
    "accept",
];

/// The publication a supervisor's task may reserve for someone else, each of
/// which a publication-ownership rule must name so none is left implicitly
/// allowed. Only these out-of-reach stems are lifted inside the rule.
const PUBLICATION_ACTIONS: &[&str] = &["push", "merge", "change request", "publish"];

fn is_publication_rule(flowing_paragraph: &str) -> bool {
    PUBLICATION_RULE_MARKERS
        .iter()
        .all(|marker| uses(flowing_paragraph, marker))
}

/// The paragraph of `clause` that is its publication-ownership rule, if any.
fn publication_rule(clause: &str) -> Option<String> {
    paragraphs(clause)
        .map(flowing)
        .find(|paragraph| is_publication_rule(paragraph))
}

/// The publication actions `clause`'s ownership rule leaves unnamed, or `None`
/// when it carries no such rule at all.
fn unnamed_publication_actions(clause: &str) -> Option<Vec<&'static str>> {
    publication_rule(clause).map(|rule| {
        PUBLICATION_ACTIONS
            .iter()
            .copied()
            .filter(|action| !uses(&rule, action))
            .collect()
    })
}

#[test]
fn no_shipped_bar_uses_a_word_from_the_out_of_reach_vocabulary() {
    for (name, bar) in shipped_bars() {
        for (field, clause) in bar.clauses() {
            let found = out_of_reach(clause);
            assert!(
                found.is_empty(),
                "personas/{name}.yaml's `{field}` uses {found:?}, so a role shipped to a \
                 repository this crate has never seen either decides how a criterion is proven or \
                 points at state that arrives after the run ends. State it in the task's own \
                 acceptance criteria instead:\n{clause}"
            );
        }
    }
}

/// A bar carrying the demand in wording that shares nothing with the sentence
/// removed from `engineer` still trips [`OUT_OF_REACH`], and trips the prefixes
/// that name why — asserted as the exact set, so a matcher that stopped finding
/// one of them fails here rather than quietly narrowing the guard.
///
/// The vocabulary is a proxy for the class and not a decision procedure for it:
/// what it buys over comparing against a literal bar is that a demand put back in
/// fresh words still has to avoid every one of these to get through.
#[test]
fn a_demand_reworded_from_the_one_engineer_carried_is_still_caught() {
    let reworded = concat!(
        "name: lead\n",
        "user:\n",
        "  persona: |\n",
        "    Hold the work open until the repository's whole verification pipeline has run over\n",
        "    the finished tree, and until the branch is on the remote with its change request\n",
        "    approved.\n",
        "  done_when: \"the suite is green and every gate the project enforces has passed\"\n",
    );
    let bar = bar("reworded", reworded);
    assert_eq!(
        out_of_reach(bar.persona.as_deref().expect("a stance")),
        [
            "pipeline",
            "verification",
            "remote",
            "change request",
            "approve"
        ],
        "the guard stopped recognising a reworded demand about state after the run"
    );
    assert_eq!(
        out_of_reach(bar.done_when.as_deref().expect("a criterion")),
        ["gate", "suite", "green", "enforce"],
        "the guard stopped recognising a reworded demand about how a criterion is proven"
    );

    // The two edges the prefixes rest on, stated rather than left to the shipped
    // bars that happen to exercise them: an inflection is caught, and a word that
    // merely starts with the same letters is not.
    assert!(uses("every gated tier", "gate") && uses("the CI run", "CI"));
    assert!(!uses("cite a specific source", "CI") && !uses("a delegated tier", "gate"));
}

/// Every shipped supervisor keeps publication with whoever the task gives it to:
/// it judges the work this run produced, never asks the worker to push, open or
/// merge a change request, or publish otherwise unless the task expressly grants
/// it, and accepts finished work without that step. A dispatch whose supervisor
/// asked for a pull request its lifecycle was reserved to open is what this
/// guards (oneagentgraph#309).
///
/// Held as the rule's vocabulary in the merged bar rather than end to end, for
/// the reason [`the_engineer_bar_still_demands_what_it_is_for`] gives: an e2e
/// would assert on a scripted judge, which proves the script, not the bar. Every
/// shipped role carries it, including those whose deliverable is a plan, a
/// review, or findings — each is a worker's output that a supervisor could ask
/// to have published.
#[test]
fn every_shipped_supervisor_leaves_publication_to_its_owner() {
    let gaps: Vec<String> = shipped_bars()
        .into_iter()
        .filter_map(|(name, bar)| {
            let stance = bar
                .persona
                .unwrap_or_else(|| panic!("personas/{name}.yaml hands its judge no stance"));
            match unnamed_publication_actions(&stance) {
                None => Some(format!(
                    "personas/{name}.yaml: no paragraph of `user.persona` uses every one of \
                     {PUBLICATION_RULE_MARKERS:?}"
                )),
                Some(unnamed) if !unnamed.is_empty() => Some(format!(
                    "personas/{name}.yaml: its publication-ownership rule never names {unnamed:?}"
                )),
                Some(_) => None,
            }
        })
        .collect();
    assert!(
        gaps.is_empty(),
        "a shipped supervisor may ask its worker to publish what the task reserved for someone \
         else:\n{}",
        gaps.join("\n")
    );
}

/// The rule is recognised by its vocabulary, not one wording; a rule missing an
/// action is reported as missing it; and a paragraph that mentions publication
/// while demanding it gets no exemption from [`OUT_OF_REACH`].
#[test]
fn the_publication_rule_is_recognised_by_its_vocabulary_alone() {
    let reworded = "Judge only what this run produced.\n\n\
        Publication is never yours to order: never ask the worker to push, open or merge a \
        change request, or publish, unless the task expressly grants it; accept finished work.";
    assert_eq!(unnamed_publication_actions(reworded), Some(vec![]));
    assert!(out_of_reach(reworded).is_empty());

    let partial = "Leave publication alone: never ask the worker to push or publish unless the \
        task expressly grants it, and accept finished work.";
    assert_eq!(
        unnamed_publication_actions(partial),
        Some(vec!["merge", "change request"])
    );

    let demand = "Hold publication open until the change request is merged and the branch is \
        on the remote.";
    assert_eq!(unnamed_publication_actions(demand), None);
    assert_eq!(out_of_reach(demand), ["remote", "merge", "change request"]);

    let smuggled = "Publication is never yours to order: never ask the worker to push unless \
        the task expressly grants it; accept work only once CI is green on the remote.";
    assert_eq!(out_of_reach(smuggled), ["green", "remote", "CI"]);
}

/// Narrowed, not emptied: the corrected `engineer` bar still reviews for the
/// things it exists to review for.
///
/// Every stem test above is satisfied by a bar that says nothing, so this is the
/// half that keeps the correction from being a softening. Each phrase here is one
/// the class does not object to: it names a property of the change the member
/// itself produced, not a tier that has to run over it or a place it has to reach.
///
/// The proof demands are proportionate rather than unconditional: committed,
/// real-interface tests for durable behavior, one-off proof accepted for one-off
/// work, and neither satisfied by reading alone. The bar may not say
/// `inspection` (it is in [`OUT_OF_REACH`]), so that refusal is held in the
/// words the bar can use.
///
/// Held as wording rather than end to end on purpose: what this text changes is
/// how a model judge weighs a worker's proof, and the only seam a journey may
/// fake is the harness that model runs behind — so an e2e would assert on a
/// scripted judge's verdict, which proves the script, not the bar. What this
/// crate owns is that the shipped text, as `shipped` hands it to a member, says
/// this; that is what is asserted.
#[test]
fn the_engineer_bar_still_demands_what_it_is_for() {
    let stance = flowing(
        &bar(
            "engineer",
            oneagentgraph::persona::shipped("engineer").expect("shipped"),
        )
        .persona
        .expect("engineer reviews from a stance"),
    );
    for demand in [
        "correctness",
        "validated trust boundaries",
        "backward compatibility",
        "accessibility",
        "Durable behavior — anything that runs again, or that something relies on \
         after the change lands",
        "needs a committed, realistic test: require tests that drive the real interface \
         rather than mocking the layer",
        "a failure or recovery path",
        "fail for the intended reason before passing",
        "coverage gaps it opens",
        "One-off or point-in-time work",
        "is proved by commands run once in this run",
        "accept that proof, and do not demand a committed test for such work",
        "Weigh a test's cost — its runtime, the code it adds, its maintenance, its \
         flakiness — against committing it",
        "A schema migration that replays on every fresh database is durable; a one-time \
         data backfill is not.",
        "Refuse proof by reading the change alone for either kind of work",
        "schema-version bump",
        "acceptance criteria",
        "no regression is introduced in what it touched",
    ] {
        assert!(
            stance.contains(demand),
            "personas/engineer.yaml's `user.persona` no longer demands {demand:?}, so correcting \
             what it may not demand has softened what it must:\n{stance}"
        );
    }
}

/// The worker is told the same proof policy its reviewer holds it to, so a
/// worker that writes a one-off proof is not refused for it and one that skips a
/// durable test is not surprised by the refusal. Held as wording for the reason
/// the reviewer's half above gives.
#[test]
fn the_engineer_worker_is_told_the_proof_policy_its_reviewer_holds() {
    let persona = Persona::parse(
        oneagentgraph::persona::shipped("engineer").expect("shipped"),
        "engineer",
    )
    .expect("engineer loads");
    let merged = merge(BARE_BASE, "base.yaml", &persona).expect("engineer merges");
    let prompt = flowing(
        merged
            .get("system_prompt")
            .and_then(|value| value.as_str())
            .expect("engineer briefs its worker"),
    );
    for demand in [
        "Durable behavior — anything that runs again, or that something relies on after \
         the change lands",
        "gets a committed, realistic test. Drive it through the real interface or boundary",
        "Do not mock the layer under test",
        "at least one failure or recovery path",
        "fail for the intended reason before accepting it",
        "Close coverage gaps the change opens",
        "One-off or point-in-time work",
        "is proved by commands run once in this run, with their output reported for the \
         reviewer to read",
        "its runtime, the code it adds, its maintenance, and its flakiness",
        "A schema migration that replays on every fresh database is durable; a one-time \
         data backfill is not.",
        "Neither form of proof is proof by inspection alone",
    ] {
        assert!(
            prompt.contains(demand),
            "personas/engineer.yaml's `system_prompt` no longer says {demand:?}, so the worker \
             and its reviewer no longer share one proof policy:\n{prompt}"
        );
    }
}

/// Which roles bring no completion criterion of their own, recorded as a
/// decision rather than left to whatever the files happen to say.
///
/// A role with no `user.done_when` is judged against whatever bar the base config
/// a graph names carries, which is the operator's to write and not this crate's
/// to over-reach into — so there is nothing here for the guard to read, and that
/// is the correct shape for a role whose completion is the operator's call.
/// `engineer` is deliberately one of them: its correction narrowed the stance it
/// reviews from and did not add a second bar beside the operator's.
#[test]
fn the_roles_that_bring_no_completion_criterion_of_their_own_are_recorded_here() {
    let without: Vec<&str> = shipped_bars()
        .iter()
        .filter(|(_, bar)| bar.done_when.is_none())
        .map(|(name, _)| *name)
        .collect();
    assert_eq!(
        without,
        ["docs-writer", "engineer"],
        "a shipped role gained or lost a completion criterion of its own; that decides whether \
         the operator's base bar stands alone for it, so say so here"
    );
    for (name, bar) in shipped_bars() {
        assert!(
            bar.persona.is_some(),
            "personas/{name}.yaml no longer hands its judge a stance to review from"
        );
    }
}
