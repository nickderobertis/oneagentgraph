# AGENTS.md

Durable instructions for anyone — human or agent — working in this repo.
Terse on purpose: this file is always-loaded context.

> `CLAUDE.md` is a symlink to this file — edit `AGENTS.md` only.

## What this is

`oneagentgraph` composes agents into a **graph**, prepares each member's launch,
and merges their outputs into **one NDJSON event stream**. It is the reusable
multi-agent layer extracted from `ai-orchestrator`: one config file and one CLI
call, usable outside that repo's opinionated workflow.

It owns **no** harness/model/fallback logic. The graph YAML names an oneharness
config file per role/side; oneharness keeps owning identity chains, fallback,
model pins, and quota classification, and onejudge keeps owning the two-party
conversation. Do not grow harness selection here.

**onejudge is a library dependency, not a CLI.** A two-party member is driven
in-process, on a thread of this process, through onejudge's own config, plan, and
streamed run driver. `oneharness run` is still a child process, and so are the
agent harness and a `judge: {command: [...]}` provider. **Prefer the library at
every new site** — a hop that stays has to name what the library does not expose,
in the code, at the site, and each of the ones that remain already does:
`src/harness_process.rs` for `oneharness run`, `src/control.rs` for
`oneagentgraph interrupt`, `src/continuation.rs` for `oneharness session
context` and `oneharness compact`, `src/host.rs` for a sealed member's own
`oneagentgraph member-host` process. Extend those rather than re-deriving them
here.

Ships as a Rust library plus the `oneagentgraph` binary, distributed on
crates.io, PyPI (`oneagentgraph-cli`), and npm (`oneagentgraph-cli`).

## The contract is the source of truth

[`docs/contract.md`](docs/contract.md) is the **approved, verbatim** contract:
the shared event envelope, the graph config schema, the CLI surface, the event
kinds, and the liveness rules. It is committed as approved and is not edited to
match the code — the code is written to match it. A change to the interface is a
proposal to the planner who owns that contract, never a unilateral edit.

`tests/contract.rs` parses the fenced blocks **out of `docs/contract.md` itself**
and drives them through the public types, so the doc and the types cannot drift.
Adding a contract type without extending that test leaves the doc unproven.

The contract is implemented: `run` resolves a graph, builds every member's
invocation before launching anything, and merges what the members publish into
one NDJSON stream.

**A sealed member publishes classification and activity only.** A member
sealed in a oneharness confidentiality domain (`src/sealed.rs`) leaves through
one rule, `sealed::outward`, applied where its emitter stamps every envelope: an
allow-list per event kind, so a payload field added later is withheld until it
is named there. Add the field to that list on purpose, never around it; nothing
of a sealed member's — a path under its live area included — is written under
the run's state directory, printed, or put in an error.

## Stack and composition

- **Product shape:** cli (a Rust library + the `oneagentgraph` binary)
- **Language(s):** rust (plus Bash provisioning, Node packaging scripts, and
  YAML/JSON/TOML config)
- **References composed:** base.md, shapes/cli.md, languages/rust.md,
  intersections/rust-cli.md, ci.md, llmlint.md, releasing.md, project-graph.md
- **Cross-repo dependencies: every one is a published version, and there is no
  git ref anywhere in the graph.** `cargo deny`'s `unknown-git = "deny"` with no
  `allow-git` beside it is what holds that, so the tree resolves from crates.io
  alone rather than from whichever host has a checkout. The `onejudge` floor is a
  floor rather than a preference — each bump of it buys a seam this crate's
  supervision is built on, and dropping below it stops compiling. The
  `oneharness-core` requirement moves **with** it, never alone: onejudge asks for
  a core release of its own, and two requirements that admit different cores
  resolve two of them, which `tests/inventory.rs` refuses — as it refuses a core
  below the seams a `kind: oneharness` turn runs on in-process. The numbers and
  the reason for each live at the dependency in `Cargo.toml`, which is also where
  the next one goes; do not copy either here.
- **Excluded, and why:** `install.sh` / a composite `action.yml` / a container
  image — the documented install surfaces are crates.io, PyPI, and npm, all of
  which *carry* the artifact rather than downloading a release asset by name, so
  there is no second asset-naming contract to drift. The GitHub Release archives
  are attached for manual download only. asdf / direnv — the committed
  `rust-toolchain.toml`, `Cargo.lock`, and `package-lock.json` already pin the
  workspace. A benchmark tier — nothing here is a hot path yet.

## Command surface

`just --list` is the index; do not hand-roll equivalents. `just check` is the
deterministic gate and `just gate` is the complete pre-push bar — `check` plus
the diff-scoped llmlint tier — and a change is not done until `gate` is green.
`deps-check`, `msrv`, `lint-windows`, and `release-probe-check` sit outside both
because each needs something a clean clone does not have — a network advisory
database, a second toolchain, a cross compiler, the public registries; CI covers
all four as jobs of their own. The `screenshots*` recipes sit outside for a
different reason — they are informational, and `.github/workflows/visual-docs.yml`
is the gate for them. No Git hooks are installed by `just bootstrap`; capture
and baseline refresh remain manual commands. `screenshots/AGENTS.md` owns the
rest. Holding `release-targets.toml` to its schema is
*not* one of them: `onevcs` is a dev-dependency, so its reader is linked into
`tests/release_declaration.rs` and runs inside `check`, offline, on every leg.

The repo-wide verbs delegate to **Nx**, which fans a uniformly-named target out
across every project; what a target *does* stays with its project. Never loop
over projects by hand in a recipe, and declare a cross-project dependency in the
consuming `project.json` — an undeclared one silently drops that project out of
`nx affected`, so a pull request runs a gate that never touched it. The crate's
suite is split into Nx test-tier projects (unit, contract, e2e, repo tooling,
judged lint)
under one Cargo package, with one 95% coverage floor merged across the
instrumented tiers by `oneagentgraph:coverage`.
`msrv` and `deps-check` run through repo-level Nx targets
(`oneagentgraph-workspace:msrv`, `:deps-check`) that no `check` depends on.

**The judged tier is memoized, because the judge is not deterministic.**
`just lint-llm-diff` runs llmlint itself as a cached Nx target keyed on the tracked
tree, the resolved base commit, and `llmlint fingerprint`, so a pass replays only
for the same tree, base, and judge, and Nx never caches a failure; what you read is
llmlint's and Nx's own output. `--skip-nx-cache` re-judges.

## Invariants (non-negotiable)

- **Coverage is enforced at 95% line coverage.** `just check` fails below it.
  Lower the bar only with the reason written here.
- **Tests are realistic — never mock the layer under test.** Drive the compiled
  binary as a subprocess and assert on exit code, stdout, and stderr; assemble
  the real package around the real binary. An in-process `main()` call is not an
  e2e, and every journey it covers runs inside `just check` rather than behind
  `#[ignore]`.
- **One seam may be faked, and only one:** the paid harness process, at
  oneharness's own `ONEHARNESS_BIN_<ID>` binary override. Everything else in a
  journey is real — this binary and `oneharness` as subprocesses, and the real
  onejudge engine linked into the binary under test.
- **Validate external input at its trust boundary.** Graph configs and event
  envelopes are external input: the schema structs reject unknown fields, so a
  typo fails loudly instead of being silently dropped.
- **Secrets never enter the tree.** `gh-secrets.json` names the required secrets
  and where they come from; the values live in the platform secret store.

When a journey lands, its real e2e lands with it.

## Commits, releases, and merging

**Squash-merge only**, auto-merge on, head branches deleted on merge. The PR
title becomes the squash subject and the PR body the squash message, so the PR
title *is* the release-driving commit and is linted against Conventional Commits
as a required check. PRs follow `.github/pull_request_template.md` (terse
**What** / **Why**).

`.github/CODEOWNERS` routes review, and each nested `AGENTS.md` owns the rules
for the tree it sits in; this file keeps only what is true repo-wide.

Branch protection on `main` requires **every** gating job in `ci.yml`, each
matrix leg by its rendered name, with linear history, no force-pushes, and admins
able to override. Apply it with the create-repo skill's
`setup_github_governance.py`, passing every context, and **re-apply it whenever a
job or a matrix is added or renamed** — GitHub holds the required set, nothing
reconciles it against the workflow, and a leg nobody required is advisory, which
auto-merge lands straight past. Three jobs are deliberately **not** required:
`sweep` (it runs on the release PR alone), `install-documented` (it runs on
`main` alone), and `notignored.yml`'s suppression comment (advisory by design,
and skipped on fork pull requests, which cannot write a comment).

**Releases are fully automated; the only human action is merging a PR.**
`release-plz` is the single version driver: it opens a release PR, and merging it
tags `vX.Y.Z` and cuts the GitHub Release. That Release — created with a PAT,
because a tag from the default `GITHUB_TOKEN` triggers nothing — fires
`release.yml`, which builds the archives, wheels, and npm packages and publishes
them. **Nothing else writes a version:** maturin reads it from `Cargo.toml` via
`dynamic = ["version"]` and `scripts/npm-build.mjs` stamps it from the same
place.

**Where each sweep runs follows from that release model.** Releases batch: every
merge since the last release waits behind the one release-plz release PR, and
that PR's merge commit is what ships. So a commit is gated once at the scope it
needs. A pull request and a push to `main` both run the **affected** tier —
the pull request from its merge base, the push from the commit it replaced
(`github.event.before`, handed to `scripts/nx-affected.sh` as
`ONEAGENTGRAPH_NX_BASE_SHA`), and either one fails closed to every project when
no base can be derived. The **full** `run-many` sweep runs once, on the release
PR, in `ci.yml`'s `sweep` job — not a required context and needed by none, since
the required `gate` already holds the merge. `release.yml`'s `test` job then
runs `just check` again on the tagged commit, and it stays on purpose: a Release
cut by hand in the GitHub UI is a supported fallback that fires the same
workflow on a commit no release PR swept, and that job is the only gate such a
release passes before it publishes.

**What this repository releases is declared, so a consumer can wait on it.**
`release-targets.toml` at the root names one registry-qualified identifier per
*consumable* artifact — `crate:oneagentgraph`, `pypi:oneagentgraph-cli`,
`npm:oneagentgraph-cli`. It is written against the canonical release-target
schema, which `onevcs`'s `docs/contract.md` defines and every repository in this
stack writes against, so **no field in it is this repository's own**: a shape this
repository needs and the schema cannot express is a proposal to that contract's
owner, never a field invented here. The crate and the command line are separate targets
because they have already been at separate versions: a host pinned the CLI
release that added a producer and got an older linked crate that emitted nothing.
The per-platform npm packages are *covered* by the launcher rather than declared —
nothing depends on one by name. `scripts/release-probe.sh` answers one identifier
with the version that registry serves now, with **nothing** when it has never
served it, and with a non-zero exit when it could establish neither; those last
two are different answers and collapsing them is the worst thing this can get
wrong, because a consumer holds forever on one and launches on the other.
`npm/test/release-targets.test.mjs` derives the published set from the release
configuration itself and fails on drift in either direction, over a checkout it
drifts on purpose as well as over this one; and
`tests/release_declaration.rs` hands the document to `onevcs`'s own reader — the
one implementation of that schema — against a refusal as well as a pass. **The
schema is never restated here.** A copy of those rules living in this repository
is the duplication the shared format exists to remove: the copy drifts, and a
document that passes it is still refused by the tool that reads it. Everything in
this tree that *reads* the declaration reads it as a consumer does, with a
standard TOML parser (`npm/test/support/declaration.mjs`) and no opinion about
what it may say.

**A release is checked from outside once it lands.** `published-smoke.yml` runs
when `release.yml` *completes* — not on a schedule — and installs what the
registries serve the way the README tells users to. It has no pull request to
turn red, so its `report` job opens one issue here and comments on it each
further failure; that job checks the repository out because
`scripts/report-workflow-failure.sh` lives in it, and both halves of its
create-or-comment behaviour are driven in `just check` by
`npm/test/report-workflow-failure.test.mjs`.

Bump policy, **pre-1.0**: `feat` → minor, `feat!` / `BREAKING CHANGE` → minor (a
breaking change pre-1.0 is not yet a major), `fix` / `perf` / `refactor` /
`build` → patch, and `chore` / `docs` / `ci` / `test` / `style` → no release.

## After the main task

Two standing goals beyond the ask: (1) engineer the context for next time — a
real e2e for any journey a bug slipped through, a script for a step done by
hand, a terse note here for what the code doesn't show; (2) keep the repo and
its environment clean and reproducible. Fold either in when it is the
lowest-error path; otherwise propose it. Skip busywork.
