# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.23.0](https://github.com/nickderobertis/oneagentgraph/compare/v0.22.1...v0.23.0) - 2027-01-01

### Fixed

- *(deps)* [**breaking**] link the oneharness-core and onejudge that record how a Codex turn starts ([#369](https://github.com/nickderobertis/oneagentgraph/pull/369))

## [0.22.1](https://github.com/nickderobertis/oneagentgraph/compare/v0.22.0...v0.22.1) - 2027-01-01

### Fixed

- *(deps)* link the onejudge and oneharness-core that record file changes ([#367](https://github.com/nickderobertis/oneagentgraph/pull/367))

## [0.22.0](https://github.com/nickderobertis/oneagentgraph/compare/v0.21.2...v0.22.0) - 2026-12-24

### Fixed

- *(deps)* [**breaking**] link the onejudge that shows every judge its images labelled with their paths ([#360](https://github.com/nickderobertis/oneagentgraph/pull/360))

## [0.21.2](https://github.com/nickderobertis/oneagentgraph/compare/v0.21.1...v0.21.2) - 2026-12-22

### Fixed

- *(deps)* link the oneharness-core that reads a domain's network setting ([#355](https://github.com/nickderobertis/oneagentgraph/pull/355))

## [0.21.1](https://github.com/nickderobertis/oneagentgraph/compare/v0.21.0...v0.21.1) - 2026-12-14

### Fixed

- *(judge-only)* adopt the onejudge that presents judged documents as the material under evaluation ([#348](https://github.com/nickderobertis/oneagentgraph/pull/348))

## [0.21.0](https://github.com/nickderobertis/oneagentgraph/compare/v0.20.1...v0.21.0) - 2026-12-13

### Fixed

- *(deps)* [**breaking**] adopt corrected Claude evidence across graph members ([#343](https://github.com/nickderobertis/oneagentgraph/pull/343))

## [0.20.1](https://github.com/nickderobertis/oneagentgraph/compare/v0.20.0...v0.20.1) - 2026-12-13

### Fixed

- *(deps)* link the onejudge and oneharness-core that resume a sealed session across turns ([#340](https://github.com/nickderobertis/oneagentgraph/pull/340))

## [0.20.0](https://github.com/nickderobertis/oneagentgraph/compare/v0.19.1...v0.20.0) - 2026-12-12

### Added

- *(judge-only)* [**breaking**] digest only what reaches the judge into the bar fingerprint ([#335](https://github.com/nickderobertis/oneagentgraph/pull/335))

### Fixed

- *(sealed)* run oneagentgraph's sealed members and their proofs on Windows ([#332](https://github.com/nickderobertis/oneagentgraph/pull/332))

## [0.19.1](https://github.com/nickderobertis/oneagentgraph/compare/v0.19.0...v0.19.1) - 2026-12-10

### Fixed

- *(deps)* require the onejudge and oneharness-core releases that carry domain export ([#327](https://github.com/nickderobertis/oneagentgraph/pull/327))

## [0.19.0](https://github.com/nickderobertis/oneagentgraph/compare/v0.18.0...v0.19.0) - 2026-12-09

### Added

- *(sealed)* [**breaking**] run sealed members and emit only their activity shape ([#324](https://github.com/nickderobertis/oneagentgraph/pull/324))

## [0.18.0](https://github.com/nickderobertis/oneagentgraph/compare/v0.17.0...v0.18.0) - 2026-12-08

### Added

- *(run)* [**breaking**] carry a two-party member's required repository skills into its onejudge conversation ([#322](https://github.com/nickderobertis/oneagentgraph/pull/322))

## [0.17.0](https://github.com/nickderobertis/oneagentgraph/compare/v0.16.1...v0.17.0) - 2026-12-04

### Added

- *(cli)* [**breaking**] remove cancel's deprecated --kill flag in favour of --mode kill ([#317](https://github.com/nickderobertis/oneagentgraph/pull/317))

## [0.16.1](https://github.com/nickderobertis/oneagentgraph/compare/v0.16.0...v0.16.1) - 2026-12-04

### Fixed

- *(personas)* keep shipped supervisors inside the task's publication authority ([#315](https://github.com/nickderobertis/oneagentgraph/pull/315))

## [0.16.0](https://github.com/nickderobertis/oneagentgraph/compare/v0.15.0...v0.16.0) - 2026-12-04

### Added

- *(run)* [**breaking**] deprecate the `--kill` flag, in favour of a `--mode` flag on cancel that also adds a finish stop ([#313](https://github.com/nickderobertis/oneagentgraph/pull/313))

## [0.15.0](https://github.com/nickderobertis/oneagentgraph/compare/v0.14.1...v0.15.0) - 2026-12-02

### Added

- *(schedule)* [**breaking**] compact a paused two-party member's conversation on either side through onejudge ([#307](https://github.com/nickderobertis/oneagentgraph/pull/307))

## [0.14.1](https://github.com/nickderobertis/oneagentgraph/compare/v0.14.0...v0.14.1) - 2026-12-02

### Added

- *(judge-only)* report a judge-only run's verdict and findings as a structured envelope ([#305](https://github.com/nickderobertis/oneagentgraph/pull/305))

## [0.14.0](https://github.com/nickderobertis/oneagentgraph/compare/v0.13.3...v0.14.0) - 2026-11-30

### Added

- *(run)* [**breaking**] continue an earlier run's worker conversations in a new run ([#301](https://github.com/nickderobertis/oneagentgraph/pull/301))

## [0.13.3](https://github.com/nickderobertis/oneagentgraph/compare/v0.13.2...v0.13.3) - 2026-11-30

### Fixed

- *(deps)* link oneharness-core 0.36 and the onejudge release built on it ([#299](https://github.com/nickderobertis/oneagentgraph/pull/299))

## [0.13.2](https://github.com/nickderobertis/oneagentgraph/compare/v0.13.1...v0.13.2) - 2026-11-18

### Fixed

- *(deps)* link the onejudge and oneharness-core that read the Codex git-check setting ([#293](https://github.com/nickderobertis/oneagentgraph/pull/293))

## [0.13.1](https://github.com/nickderobertis/oneagentgraph/compare/v0.13.0...v0.13.1) - 2026-11-16

### Fixed

- *(personas)* have engineer keep committed tests for durable behaviour and prove one-off work once ([#290](https://github.com/nickderobertis/oneagentgraph/pull/290))

## [0.13.0](https://github.com/nickderobertis/oneagentgraph/compare/v0.12.1...v0.13.0) - 2026-11-11

### Added

- *(schedule)* [**breaking**] remove resettable and the reset-timer verb ([#280](https://github.com/nickderobertis/oneagentgraph/pull/280))

## [0.12.1](https://github.com/nickderobertis/oneagentgraph/compare/v0.12.0...v0.12.1) - 2026-11-11

### Fixed

- *(member)* prove a beat stays fresh without reading scheduler latency ([#281](https://github.com/nickderobertis/oneagentgraph/pull/281))

## [0.12.0](https://github.com/nickderobertis/oneagentgraph/compare/v0.11.4...v0.12.0) - 2026-11-11

### Fixed

- *(deps)* [**breaking**] build on onemessagebus 0.11 and the onejudge and onevcs releases built on it ([#277](https://github.com/nickderobertis/oneagentgraph/pull/277))

## [0.11.4](https://github.com/nickderobertis/oneagentgraph/compare/v0.11.3...v0.11.4) - 2026-11-10

### Added

- run only a graph member's judge side as an option of run ([#275](https://github.com/nickderobertis/oneagentgraph/pull/275))

## [0.11.3](https://github.com/nickderobertis/oneagentgraph/compare/v0.11.2...v0.11.3) - 2026-11-09

### Fixed

- keep a reset scheduled note's next firing a whole interval after the reset ([#272](https://github.com/nickderobertis/oneagentgraph/pull/272))

## [0.11.2](https://github.com/nickderobertis/oneagentgraph/compare/v0.11.1...v0.11.2) - 2026-11-09

### Fixed

- make the cron-chain and group-reap journeys pass reliably on Windows ([#269](https://github.com/nickderobertis/oneagentgraph/pull/269))

## [0.11.1](https://github.com/nickderobertis/oneagentgraph/compare/v0.11.0...v0.11.1) - 2026-11-09

### Fixed

- deliver a scheduled supervisor note exactly once on macOS ([#266](https://github.com/nickderobertis/oneagentgraph/pull/266))

## [0.11.0](https://github.com/nickderobertis/oneagentgraph/compare/v0.10.0...v0.11.0) - 2026-11-09

### Fixed

- *(deps)* [**breaking**] build on onemessagebus 0.10 and the onejudge and onevcs releases built on it ([#264](https://github.com/nickderobertis/oneagentgraph/pull/264))

## [0.10.0](https://github.com/nickderobertis/oneagentgraph/compare/v0.9.3...v0.10.0) - 2026-11-08

### Added

- *(schedule)* [**breaking**] scheduled notes, and reset_on clocks that follow an outside event stream ([#259](https://github.com/nickderobertis/oneagentgraph/pull/259))

## [0.9.3](https://github.com/nickderobertis/oneagentgraph/compare/v0.9.2...v0.9.3) - 2026-11-08

### Fixed

- never read a graph run's state half-replaced on Windows ([#257](https://github.com/nickderobertis/oneagentgraph/pull/257))

## [0.9.2](https://github.com/nickderobertis/oneagentgraph/compare/v0.9.1...v0.9.2) - 2026-11-08

### Fixed

- never read a graph run's state half-written ([#252](https://github.com/nickderobertis/oneagentgraph/pull/252))

## [0.9.1](https://github.com/nickderobertis/oneagentgraph/compare/v0.9.0...v0.9.1) - 2026-10-28

### Fixed

- *(scratch)* keep a live process whose arguments could not be read on one look ([#244](https://github.com/nickderobertis/oneagentgraph/pull/244))

## [0.9.0](https://github.com/nickderobertis/oneagentgraph/compare/v0.8.0...v0.9.0) - 2026-10-25

### Fixed

- *(test)* make the panel worker config journey parse its environment report on Windows ([#240](https://github.com/nickderobertis/oneagentgraph/pull/240))
- [**breaking**] run a member's worker side under its own config through onejudge's worker_config ([#237](https://github.com/nickderobertis/oneagentgraph/pull/237))

## [0.8.0](https://github.com/nickderobertis/oneagentgraph/compare/v0.7.1...v0.8.0) - 2026-10-23

### Added

- [**breaking**] point turn records at the durable transcript instead of copying its content ([#230](https://github.com/nickderobertis/oneagentgraph/pull/230))

## [0.7.1](https://github.com/nickderobertis/oneagentgraph/compare/v0.7.0...v0.7.1) - 2026-10-22

### Fixed

- *(graph)* end a member's command provider when its graph stops ([#228](https://github.com/nickderobertis/oneagentgraph/pull/228))

## [0.7.0](https://github.com/nickderobertis/oneagentgraph/compare/v0.6.0...v0.7.0) - 2026-10-20

### Added

- [**breaking**] let a note offer be withdrawn while its answer is waited on ([#223](https://github.com/nickderobertis/oneagentgraph/pull/223))

## [0.6.0](https://github.com/nickderobertis/oneagentgraph/compare/v0.5.14...v0.6.0) - 2026-10-19

### Added

- [**breaking**] offer notes with admission, a deadline and withdrawal, interrupting either party ([#220](https://github.com/nickderobertis/oneagentgraph/pull/220))

## [0.5.13](https://github.com/nickderobertis/oneagentgraph/compare/v0.5.12...v0.5.13) - 2026-10-16

### Fixed

- *(deps)* link onejudge and the oneharness-core that shares one Codex app-server across dispatches ([#211](https://github.com/nickderobertis/oneagentgraph/pull/211))

## [0.5.11](https://github.com/nickderobertis/oneagentgraph/compare/v0.5.10...v0.5.11) - 2026-10-15

### Fixed

- *(deps)* update rustls past RUSTSEC-2026-0346 and -0347 ([#207](https://github.com/nickderobertis/oneagentgraph/pull/207))

## [0.5.10](https://github.com/nickderobertis/oneagentgraph/compare/v0.5.9...v0.5.10) - 2026-10-14

### Fixed

- *(deps)* read and write graphs with serde-saphyr and link the sibling releases that do ([#203](https://github.com/nickderobertis/oneagentgraph/pull/203))

## [0.5.8](https://github.com/nickderobertis/oneagentgraph/compare/v0.5.7...v0.5.8) - 2026-10-13

### Fixed

- *(deps)* link onejudge and the oneharness-core that launches Codex with plugins off ([#198](https://github.com/nickderobertis/oneagentgraph/pull/198))

## [0.5.7](https://github.com/nickderobertis/oneagentgraph/compare/v0.5.6...v0.5.7) - 2026-10-13

### Fixed

- *(hooks)* remove CI-duplicated pre-push checks ([#196](https://github.com/nickderobertis/oneagentgraph/pull/196))

## [0.5.6](https://github.com/nickderobertis/oneagentgraph/compare/v0.5.5...v0.5.6) - 2026-10-10

### Added

- *(graph)* pass onejudge settings through a member's judge list ([#185](https://github.com/nickderobertis/oneagentgraph/pull/185))

## [0.5.5](https://github.com/nickderobertis/oneagentgraph/compare/v0.5.4...v0.5.5) - 2026-09-30

### Fixed

- *(deps)* link onejudge and a core whose history never scans ([#173](https://github.com/nickderobertis/oneagentgraph/pull/173))

## [0.5.4](https://github.com/nickderobertis/oneagentgraph/compare/v0.5.3...v0.5.4) - 2026-09-30

### Added

- *(deps)* adopt layered oneharness config, message events, and onejudge's judge posture and text output ([#171](https://github.com/nickderobertis/oneagentgraph/pull/171))

### Fixed

- *(scratch)* convert Apple CPU ticks through the Mach timebase ([#166](https://github.com/nickderobertis/oneagentgraph/pull/166))

## [0.5.2](https://github.com/nickderobertis/oneagentgraph/compare/v0.5.1...v0.5.2) - 2026-09-24

### Fixed

- *(scratch)* enumerate every pid on macOS, not the newest quarter ([#160](https://github.com/nickderobertis/oneagentgraph/pull/160))

## [0.5.1](https://github.com/nickderobertis/oneagentgraph/compare/v0.5.0...v0.5.1) - 2026-09-23

### Added

- *(docs)* capture the CLI surface as hash-gated terminal screenshots ([#155](https://github.com/nickderobertis/oneagentgraph/pull/155))

## [0.5.0](https://github.com/nickderobertis/oneagentgraph/compare/v0.4.10...v0.5.0) - 2026-09-22

### Added

- *(event)* [**breaking**] own the event vocabulary and send notes through onejudge ([#152](https://github.com/nickderobertis/oneagentgraph/pull/152))

## [0.4.10](https://github.com/nickderobertis/oneagentgraph/compare/v0.4.9...v0.4.10) - 2026-09-22

### Added

- *(deps)* link the oneharness core that resolves an extends chain ([#150](https://github.com/nickderobertis/oneagentgraph/pull/150))

## [0.4.9](https://github.com/nickderobertis/oneagentgraph/compare/v0.4.8...v0.4.9) - 2026-09-21

### Fixed

- *(deps)* link the generic onemessagebus release and the onejudge that links it ([#145](https://github.com/nickderobertis/oneagentgraph/pull/145))

## [0.4.8](https://github.com/nickderobertis/oneagentgraph/compare/v0.4.7...v0.4.8) - 2026-09-21

### Added

- *(member)* report an exhausted fallback chain with every candidate's error, and heartbeat from a supervisor thread ([#142](https://github.com/nickderobertis/oneagentgraph/pull/142))

## [0.4.7](https://github.com/nickderobertis/oneagentgraph/compare/v0.4.6...v0.4.7) - 2026-09-20

### Added

- *(sweep)* report the sweep as JSON with owned families, and take a decimal age floor ([#140](https://github.com/nickderobertis/oneagentgraph/pull/140))

## [0.4.6](https://github.com/nickderobertis/oneagentgraph/compare/v0.4.5...v0.4.6) - 2026-09-20

### Added

- *(deps)* link the oneharness-core that writes a per-run pointer line and the onejudge that links it ([#133](https://github.com/nickderobertis/oneagentgraph/pull/133))

### Fixed

- *(deps)* relink `oneharness-core` 0.17.0 and `onejudge` 0.13.3 together, so a `kind: oneharness` member's in-process turn runs on the core that writes a per-run history pointer line (`ONEHARNESS_HISTORY_POINTER_FILE`) and a two-party member's sides link the same core; `tests/inventory.rs` holds `io::history::read_pointers` / `domain::history::HistoryPointer` as a floor and `tests/e2e/session.rs` reads the line back through the real graph

## [0.4.5](https://github.com/nickderobertis/oneagentgraph/compare/v0.4.4...v0.4.5) - 2026-09-18

### Added

- *(smoke)* ask oneharness for JSON explicitly and pin the CLI that accepts it ([#129](https://github.com/nickderobertis/oneagentgraph/pull/129))

## [0.4.4](https://github.com/nickderobertis/oneagentgraph/compare/v0.4.3...v0.4.4) - 2026-09-17

### Fixed

- *(deps)* relink oneharness-core and onejudge for the overload fallback ([#124](https://github.com/nickderobertis/oneagentgraph/pull/124))

## [0.4.3](https://github.com/nickderobertis/oneagentgraph/compare/v0.4.2...v0.4.3) - 2026-09-17

### Fixed

- *(deps)* link the onemessagebus release without the onejudge codec and onejudge protocol v8 ([#119](https://github.com/nickderobertis/oneagentgraph/pull/119))

## [0.4.2](https://github.com/nickderobertis/oneagentgraph/compare/v0.4.1...v0.4.2) - 2026-09-14

### Changed

- *(event)* take the envelope, the filter, the emitter and the note transport from onemessagebus ([#115](https://github.com/nickderobertis/oneagentgraph/pull/115))

## [0.4.1](https://github.com/nickderobertis/oneagentgraph/compare/v0.4.0...v0.4.1) - 2026-09-14

### Added

- *(deps)* link the onejudge that names the artifacts a judge reads ([#111](https://github.com/nickderobertis/oneagentgraph/pull/111))

## [0.4.0](https://github.com/nickderobertis/oneagentgraph/compare/v0.3.19...v0.4.0) - 2026-09-13

### Added

- *(graph)* [**breaking**] let a two-party member stack several judges, and publish which judge decided what ([#106](https://github.com/nickderobertis/oneagentgraph/pull/106))

## [0.3.19](https://github.com/nickderobertis/oneagentgraph/compare/v0.3.18...v0.3.19) - 2026-09-12

### Added

- *(graph)* schedule and dir on a two-party member, paced one turn per interval, both kinds held to one setting list ([#101](https://github.com/nickderobertis/oneagentgraph/pull/101))

## [0.3.18](https://github.com/nickderobertis/oneagentgraph/compare/v0.3.17...v0.3.18) - 2026-09-12

### Added

- *(graph)* declare which members are background, and settle a run once only background members survive ([#99](https://github.com/nickderobertis/oneagentgraph/pull/99))

## [0.3.17](https://github.com/nickderobertis/oneagentgraph/compare/v0.3.16...v0.3.17) - 2026-09-11

### Fixed

- *(deps)* link the oneharness-core and onejudge that run a controlled codex turn under its own model ([#97](https://github.com/nickderobertis/oneagentgraph/pull/97))

## [0.3.16](https://github.com/nickderobertis/oneagentgraph/compare/v0.3.15...v0.3.16) - 2026-09-11

### Added

- *(event)* say who authored each turn a member publishes ([#95](https://github.com/nickderobertis/oneagentgraph/pull/95))

## [0.3.15](https://github.com/nickderobertis/oneagentgraph/compare/v0.3.14...v0.3.15) - 2026-08-30

### Added

- route a role-addressed note to whichever side of a member is live ([#92](https://github.com/nickderobertis/oneagentgraph/pull/92))

## [0.3.14](https://github.com/nickderobertis/oneagentgraph/compare/v0.3.13...v0.3.14) - 2026-08-29

### Fixed

- reconcile a member death against the record beside it, and narrow the terminal-blocker escape ([#90](https://github.com/nickderobertis/oneagentgraph/pull/90))

## [0.3.13](https://github.com/nickderobertis/oneagentgraph/compare/v0.3.12...v0.3.13) - 2026-08-29

### Changed

- *(release)* declare release targets in the canonical release-targets.toml ([#87](https://github.com/nickderobertis/oneagentgraph/pull/87))

## [0.3.12](https://github.com/nickderobertis/oneagentgraph/compare/v0.3.11...v0.3.12) - 2026-08-28

### Fixed

- *(deps)* adopt onejudge 0.6.1 and prove settle_on_noop reaches the loop ([#84](https://github.com/nickderobertis/oneagentgraph/pull/84))

## [0.3.11](https://github.com/nickderobertis/oneagentgraph/compare/v0.3.10...v0.3.11) - 2026-08-26

### Fixed

- *(deps)* adopt the published oneharness-core and onejudge ([#81](https://github.com/nickderobertis/oneagentgraph/pull/81))

## [0.3.10](https://github.com/nickderobertis/oneagentgraph/compare/v0.3.9...v0.3.10) - 2026-08-25

### Fixed

- link the current oneharness-core and onejudge, and resolve one turn engine ([#79](https://github.com/nickderobertis/oneagentgraph/pull/79))

## [0.3.9](https://github.com/nickderobertis/oneagentgraph/compare/v0.3.8...v0.3.9) - 2026-08-23

### Added

- run scripts before an agent's turn and inject their output into its context ([#77](https://github.com/nickderobertis/oneagentgraph/pull/77))

## [0.3.8](https://github.com/nickderobertis/oneagentgraph/compare/v0.3.7...v0.3.8) - 2026-08-23

### Fixed

- stop the activity rule condemning a member while it writes its report ([#75](https://github.com/nickderobertis/oneagentgraph/pull/75))

## [0.3.7](https://github.com/nickderobertis/oneagentgraph/compare/v0.3.6...v0.3.7) - 2026-08-23

### Fixed

- make the judged tier replay one verdict per tree, base and judge configuration ([#73](https://github.com/nickderobertis/oneagentgraph/pull/73))

## [0.3.6](https://github.com/nickderobertis/oneagentgraph/compare/v0.3.5...v0.3.6) - 2026-08-21

### Fixed

- *(events)* publish tool results, live turn text and per-turn usage instead of dropping them ([#71](https://github.com/nickderobertis/oneagentgraph/pull/71))

## [0.3.5](https://github.com/nickderobertis/oneagentgraph/compare/v0.3.4...v0.3.5) - 2026-08-20

### Fixed

- *(personas)* hold a dispatch to what it can prove from inside its own run ([#69](https://github.com/nickderobertis/oneagentgraph/pull/69))

## [0.3.4](https://github.com/nickderobertis/oneagentgraph/compare/v0.3.3...v0.3.4) - 2026-08-19

### Fixed

- *(sweep)* stop a coverage report reading as a promise about the whole host ([#67](https://github.com/nickderobertis/oneagentgraph/pull/67))

## [0.3.3](https://github.com/nickderobertis/oneagentgraph/compare/v0.3.2...v0.3.3) - 2026-08-19

### Added

- publish the conversation behind a member's turns ([#65](https://github.com/nickderobertis/oneagentgraph/pull/65))

## [0.3.2](https://github.com/nickderobertis/oneagentgraph/compare/v0.3.1...v0.3.2) - 2026-08-19

### Fixed

- a member whose tree cannot be found is not a member proven idle ([#62](https://github.com/nickderobertis/oneagentgraph/pull/62))

## [0.3.1](https://github.com/nickderobertis/oneagentgraph/compare/v0.3.0...v0.3.1) - 2026-08-19

### Fixed

- leave a cancelled tree its grace before Windows ends the job ([#59](https://github.com/nickderobertis/oneagentgraph/pull/59))

## [0.3.0](https://github.com/nickderobertis/oneagentgraph/compare/v0.2.19...v0.3.0) - 2026-08-18

### Added

- [**breaking**] make a persona a onejudge config fragment ([#54](https://github.com/nickderobertis/oneagentgraph/pull/54))

## [0.2.19](https://github.com/nickderobertis/oneagentgraph/compare/v0.2.18...v0.2.19) - 2026-08-17

### Fixed

- anchor every written path through one helper, not three joins ([#52](https://github.com/nickderobertis/oneagentgraph/pull/52))

## [0.2.18](https://github.com/nickderobertis/oneagentgraph/compare/v0.2.17...v0.2.18) - 2026-08-16

### Added

- drive a single-sided member's turn through the oneharness library ([#50](https://github.com/nickderobertis/oneagentgraph/pull/50))

## [0.2.16](https://github.com/nickderobertis/oneagentgraph/compare/v0.2.15...v0.2.16) - 2026-08-16

### Fixed

- let a member's oneharness config decide its own run ([#46](https://github.com/nickderobertis/oneagentgraph/pull/46))

## [0.2.15](https://github.com/nickderobertis/oneagentgraph/compare/v0.2.14...v0.2.15) - 2026-08-15

### Documentation

- write down the blocked oneharness-run boundary inventory, and pin the cwd invariant ([#44](https://github.com/nickderobertis/oneagentgraph/pull/44))

## [0.2.14](https://github.com/nickderobertis/oneagentgraph/compare/v0.2.13...v0.2.14) - 2026-08-15

### Fixed

- *(persona)* dispatch repo-local personas and keep the shared bar ([#42](https://github.com/nickderobertis/oneagentgraph/pull/42))

## [0.2.13](https://github.com/nickderobertis/oneagentgraph/compare/v0.2.12...v0.2.13) - 2026-08-15

### Added

- filter a run's merged event stream, from the graph or the CLI ([#40](https://github.com/nickderobertis/oneagentgraph/pull/40))

## [0.2.11](https://github.com/nickderobertis/oneagentgraph/compare/v0.2.10...v0.2.11) - 2026-08-14

### Added

- compose a member task from the graph's, and defer a cron turn ([#37](https://github.com/nickderobertis/oneagentgraph/pull/37))

### Fixed

- judge a member's tree by a CPU rate, and serialize every graph fixture ([#34](https://github.com/nickderobertis/oneagentgraph/pull/34))

## [0.2.10](https://github.com/nickderobertis/oneagentgraph/compare/v0.2.9...v0.2.10) - 2026-08-13

### Added

- scope a single-sided member's task, dir and liveness ([#32](https://github.com/nickderobertis/oneagentgraph/pull/32))

## [0.2.9](https://github.com/nickderobertis/oneagentgraph/compare/v0.2.8...v0.2.9) - 2026-08-13

### Added

- expose liveness reset and interrupt as library calls ([#30](https://github.com/nickderobertis/oneagentgraph/pull/30))

## [0.2.8](https://github.com/nickderobertis/oneagentgraph/compare/v0.2.7...v0.2.8) - 2026-08-13

### Added

- let a library caller start, watch and cancel a graph ([#27](https://github.com/nickderobertis/oneagentgraph/pull/27))

## [0.2.7](https://github.com/nickderobertis/oneagentgraph/compare/v0.2.6...v0.2.7) - 2026-08-13

### Changed

- call oneharness as a library, drop the hand-rolled fake ([#24](https://github.com/nickderobertis/oneagentgraph/pull/24))

## [0.2.6](https://github.com/nickderobertis/oneagentgraph/compare/v0.2.5...v0.2.6) - 2026-08-12

### Fixed

- let the smoke turn run on codex, and never block on stdin ([#22](https://github.com/nickderobertis/oneagentgraph/pull/22))

## [0.2.5](https://github.com/nickderobertis/oneagentgraph/compare/v0.2.4...v0.2.5) - 2026-08-12

### Fixed

- make deps mean runs-only-if, and let cron drive chains ([#20](https://github.com/nickderobertis/oneagentgraph/pull/20))

## [0.2.4](https://github.com/nickderobertis/oneagentgraph/compare/v0.2.3...v0.2.4) - 2026-08-12

### Fixed

- let --set populate an absent schema-known optional field ([#18](https://github.com/nickderobertis/oneagentgraph/pull/18))

## [0.2.3](https://github.com/nickderobertis/oneagentgraph/compare/v0.2.2...v0.2.3) - 2026-08-12

### Added

- redirect a member's in-flight turn with an interrupt verb ([#15](https://github.com/nickderobertis/oneagentgraph/pull/15))

## [0.2.2](https://github.com/nickderobertis/oneagentgraph/compare/v0.2.1...v0.2.2) - 2026-08-09

### Added

- expose scratch reclamation as an operator verb ([#13](https://github.com/nickderobertis/oneagentgraph/pull/13))

## [0.2.1](https://github.com/nickderobertis/oneagentgraph/compare/v0.2.0...v0.2.1) - 2026-08-09

### Added

- hold the liveness and scratch-ownership guarantees on Windows ([#5](https://github.com/nickderobertis/oneagentgraph/pull/5))

## [0.2.0](https://github.com/nickderobertis/oneagentgraph/compare/v0.1.1...v0.2.0) - 2026-08-09

### Added

- [**breaking**] drive onejudge as a library instead of a CLI subprocess ([#9](https://github.com/nickderobertis/oneagentgraph/pull/9))

## [0.1.1](https://github.com/nickderobertis/oneagentgraph/compare/v0.1.0...v0.1.1) - 2026-08-08

### Added

- port e2e suite and implement the oneagentgraph contract ([#3](https://github.com/nickderobertis/oneagentgraph/pull/3))

## [0.1.0](https://github.com/nickderobertis/oneagentgraph/releases/tag/v0.1.0) - 2026-08-08

### Added

- bootstrap the repo and lay the contract down interface-only

### Fixed

- close the llmlint buildout findings
- close the llmlint findings the first full-tree run surfaced
# Changelog

All notable changes to this project are documented here.

This file is maintained by [release-plz](https://release-plz.dev/) from
Conventional Commits — do not edit it by hand.
