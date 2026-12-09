//! Running a two-party member through onejudge's library, in this process.
//!
//! `docs/contract.md` says a `kind: onejudge` member is "driven in-process
//! through the onejudge library". This module is that: the effective config
//! [`crate::invoke`] wrote is loaded through onejudge's own
//! [`onejudge::cli::Config`], resolved into its own [`onejudge::cli::Plan`], and
//! driven by its own run driver
//! ([`onejudge::cli::run_plan_observing_reporting_failure`]).
//! Nothing about the conversation is re-implemented here — the loop, the
//! `done_when` re-judgement, the evals, and the report are onejudge's, exactly as
//! they were when this crate spawned its CLI.
//!
//! What is *this* crate's is everything around that call, and it is the same
//! three things a child member gets: the two watchdogs, the merged stream, and
//! the death.
//!
//! # What changes when a member is not a process
//!
//! **The whole of a turn arrives live, typed.** The sink is called with an
//! [`onejudge::Observation`] the instant the engine produces one, without the
//! round-trip through another process's stdout and back through a parser. There
//! is no reconciliation to do: a turn index is a `usize`, not a field that might
//! be missing.
//!
//! That seam is wider than the events the NDJSON hop carried, and every part of
//! it is published: the turn's opening and the instruction it answers
//! ([`crate::event::EventKind::TurnStarted`]), each tool call **and the
//! observation that answered it**
//! ([`crate::event::EventKind::TurnActivity`]), each party's own reply
//! ([`crate::event::EventKind::TurnMessage`]), that one turn's usage and
//! bounds ([`crate::event::EventKind::TurnCompleted`]), and — for a member
//! judged by a panel — what each judge of it decided about the turn
//! ([`crate::event::EventKind::JudgeDecided`]). An operator watching a live
//! dispatch reads what the agent did, what it said, and which judge sent it
//! back off the journal, rather than waiting for the settled report.
//!
//! **A failure is typed, not a stderr tail.** onejudge classifies a provider
//! failure with its own `ProviderErrorKind` — which is oneharness's normalized
//! `failure_kind` — so `member-died` carries [`crate::event::Cause`] rather than
//! the last four kilobytes of somebody's standard error. That is the whole reason
//! `member-died` changed shape.
//!
//! **A panic is this member's death, not the graph's.** The engine runs on a
//! thread and answers over an `mpsc::channel`, so a panic drops the sender and
//! the supervision loop reads `RecvTimeoutError::Disconnected` as an engine that
//! ended without answering — a `provider-failure` for this member, in a process
//! that keeps running every other one. Starting that thread cannot panic either:
//! a host that refuses one is a refused *member*. Both halves are
//! [`crate::harness`]'s too, and deliberately identical — since that conversion
//! neither member kind has a child process to crash instead.
//!
//! **A stalled member is stopped by escalation, not by one kill.** A thread
//! cannot be killed the way a process can, so a watchdog here works the way an
//! operator's `cancel --mode kill` already does, and in the same order:
//!
//! 1. Ask. The abort flag is set, and the sink answers the engine's next event
//!    with [`ControlFlow::Break`], which is onejudge's own documented
//!    short-circuit — it tears down the `oneharness run` it owns and returns.
//! 2. Reap. Every live process still stamped for this member's scratch is
//!    signalled, which is what reaches a member that is stalled *because* its
//!    harness is silent and so will never deliver the event step 1 waits for.
//!    The stamp is the one [`crate::invoke`] writes into each side's oneharness
//!    config, so it is on the harness itself.
//! 3. Give up on the thread, not on the run. If the engine has not answered by
//!    `TEARDOWN_GRACE`, the member is reported dead anyway and its thread is
//!    abandoned. A run that waited would hang on a member it has already
//!    condemned, which is the failure the watchdog exists to prevent.
//!
//! # A paced conversation
//!
//! A scheduled two-party member is **one** conversation whose turns are paced,
//! never a conversation per firing: a continued turn costs a fraction of a fresh
//! conversation, and a monitor that opens a new one every tick is the bill this
//! exists to cut. The pace rides [`JudgeLaunch::pace`] as a [`Pace`] and is held
//! by `Hold`, from inside the observation sink, at the one boundary this crate can
//! hold: the engine publishes the supervisor's `TurnClosed` through the sink
//! *before* it looks for notes again and opens the next worker turn, so a sink
//! that does not return is a conversation that does not move.
//! `hold_between_turns` — the suite's own gate at that boundary, compiled only
//! for it — is the demonstration this rests on.
//!
//! What the hold does is decided entirely here, from files the run's verbs
//! already write and one count the note relay keeps: it ends on `every`, on a
//! `trigger`, on a note offered, on the run's `stop` or the member's own
//! `cancel`, on a `cancel --mode finish` of either scope, and — for a
//! background member — on the run's quiescence; a match
//! of the schedule's own `reset_on` restarts it. It refreshes the activity clock every tick, so the
//! watchdog on the supervising thread never reads the wait as a stall, and that
//! thread's heartbeat is untouched by it.
//!
//! A hold is also when the conversation is idle, so it is when onejudge's idle
//! compaction runs ([`onejudge::IdleCompaction`], taken from the plan before the
//! engine is handed it). Which sessions, which thresholds and how a side is
//! compacted are onejudge's; what is this crate's is only *when*: once per hold,
//! as it opens, on a thread of its own so the hold keeps ticking — and a hold
//! that fires waits for it to finish before the next turn opens, while one that
//! ends the conversation cancels it first. See `Compaction`.

use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use onejudge::cli::{Config, Overrides, RunFailure, RunSummary};
use onejudge::Observation;
use serde_json::Value;

use crate::event::{
    bound_text, Cause, Emitter, EventKind, FallbackAdvanced, MemberDied, Origin, Party, Role,
    TurnCompleted, TurnStarted, MAX_PAYLOAD_TEXT_BYTES,
};
use crate::invoke::JudgeLaunch;
use crate::member::{
    activity, as_payload, payload, settle_report, settle_report_judged, unstartable, Bounds, Death,
    Heartbeat, Outcome, Rule, Stall, HEARTBEAT_INTERVAL,
};
#[cfg(feature = "test-doubles")]
use crate::member::{FixtureGate, FIXTURE_HOLD};

/// How long a condemned member's engine is given to answer the teardown before
/// its thread is abandoned and the member reported dead regardless.
///
/// Long enough for onejudge's own escalation — it closes the harness runner's
/// stdout, signals it, and kills it — to run to its end, and short enough that a
/// watchdog is still a watchdog.
const TEARDOWN_GRACE: Duration = Duration::from_secs(5);

/// How often the teardown re-reaps while it waits.
///
/// Repeated on purpose: a chain that steps to another candidate after the first
/// was reaped starts a new harness process, and one that is not reaped in turn is
/// a paid turn the member was already condemned for.
const TEARDOWN_POLL: Duration = Duration::from_millis(100);

/// How often a [`Hold`] looks for what ends it.
///
/// The run's own clock ticks at this rate too, so a trigger reaches a held
/// conversation as promptly as it reaches a single-sided member's clock.
const HOLD_TICK: Duration = Duration::from_millis(100);

/// The pace a scheduled two-party member's one conversation runs at.
///
/// What rides [`JudgeLaunch::pace`]: the schedule's `every`, resolved where the
/// schema is known, and whether this member is background —
/// which decides whether the run's quiescence ends its conversation at the next
/// hold. The first delay is not here: `start_after` is the run's clock's, exactly
/// as it is for a single-sided member, and the conversation opens when that clock
/// fires it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pace {
    /// The hold between turns, counted from the moment the supervisor closes a
    /// turn with a next instruction.
    pub every: Duration,
    /// Whether the run's quiescence ends this conversation at its next hold —
    /// what a background member's hold answers, and what a foreground one's
    /// never does, because a foreground member is what keeps the run from
    /// quiescing.
    pub background: bool,
}

/// Why a hold ended the conversation instead of opening the next turn.
///
/// Written by the sink at the moment it breaks and read by [`finish`] once the
/// engine has answered, so the settle names what really happened rather than
/// re-deriving it from a report that says only `stopped_early`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ended {
    /// The run's `stop` or this member's own `cancel` arrived during the hold.
    Stopped,
    /// The last foreground member finished during the hold, and this member is
    /// background: the run has nothing left to hold it open for.
    Quiescent,
    /// The run's `finish` or this member's own arrived: the turn live when it
    /// did closed, or the hold it found ended, and no further turn opened.
    Finished,
}

/// What a paced conversation's hold shares with the supervising thread.
///
/// A stop file is read by both threads: by the hold, which ends the conversation
/// on it, and by [`supervise`], which condemns a member whose engine is blocked
/// and could never read it. Which one saw the stop first used to decide how the
/// member died — `provider-failure` when the hold did, `signalled` when the
/// supervisor did — so one operator's `cancel` was recorded two ways depending
/// on a race between two polls. This is what lets the supervisor defer to a hold
/// that is going to end the conversation itself.
struct HoldState {
    /// Why the hold ended the conversation, when it did — read by [`finish`].
    ended: Mutex<Option<Ended>>,
    /// The supervisor's words for the turn a finish let close, which the engine
    /// appends to its transcript only once the sink lets the conversation go
    /// on — so a finish answering that turn's close would drop them from the
    /// report it keeps. Read by [`finish`], which appends them itself.
    finished_reply: Mutex<Option<String>>,
    /// Whether the conversation is at its hold. Set **before** the supervisor
    /// turn that opens the hold is published, so anyone who saw that turn on the
    /// stream and then stopped the run finds it set; cleared when the hold opens
    /// the next turn.
    holding: AtomicBool,
    /// How a hold restarts: `cron-reset` published first, counted after.
    restart: crate::resets::Restart,
    /// The suite's lever for the order the race used to lose: a hold that will
    /// not act on a stop until the supervisor has written this file on seeing
    /// the same stop. Read off the task by [`HOLD_STOP_UNTIL_SEEN`].
    #[cfg(feature = "test-doubles")]
    stop_seen: Option<PathBuf>,
    /// The suite's lever for the instant a hold expires: a hold whose `every`
    /// has elapsed pauses there, before it publishes `cron-fired` or opens the
    /// turn, until the gate appears. Read off the task by [`HOLD_AT_EXPIRY`].
    #[cfg(feature = "test-doubles")]
    at_expiry: Option<FixtureGate>,
}

impl HoldState {
    fn new(task: &str) -> Self {
        Self {
            ended: Mutex::new(None),
            finished_reply: Mutex::new(None),
            holding: AtomicBool::new(false),
            restart: crate::resets::Restart::of(task),
            #[cfg(feature = "test-doubles")]
            stop_seen: FixtureGate::parse(task, HOLD_STOP_UNTIL_SEEN).map(|gate| gate.gate),
            #[cfg(feature = "test-doubles")]
            at_expiry: FixtureGate::parse(task, HOLD_AT_EXPIRY),
        }
    }

    /// Record why the conversation is ending, for [`finish`] to read.
    fn end(&self, ended: Ended) {
        *self
            .ended
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(ended);
    }

    /// Record that a finish ended the conversation at a turn's close, keeping
    /// the supervisor's words for that turn when it was the supervisor's.
    fn finish_after(&self, reply: Option<String>) {
        *self
            .finished_reply
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = reply;
        self.end(Ended::Finished);
    }

    /// The supervisor's words for the turn a finish let close, if it was one.
    fn finished_reply(&self) -> Option<String> {
        self.finished_reply
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Why the hold ended the conversation, if it did.
    fn ended(&self) -> Option<Ended> {
        *self
            .ended
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The engine's answer to a stop the supervisor saw while the conversation
    /// is at its hold.
    ///
    /// The hold reads the same stop within one [`HOLD_TICK`] and ends the
    /// conversation on it, so the engine answers, and that answer is what the
    /// member's outcome is decided from — exactly as when the hold saw the stop
    /// first. `None` when the hold opened a turn instead, when the engine is gone,
    /// or when no answer came inside [`TEARDOWN_GRACE`]; the caller then condemns
    /// the member as it would mid-turn.
    fn answer_to_stop(&self, rx: &mpsc::Receiver<Answer>) -> Option<Answer> {
        let deadline = Instant::now() + TEARDOWN_GRACE;
        while self.holding.load(Ordering::SeqCst) && Instant::now() < deadline {
            match rx.recv_timeout(TEARDOWN_POLL) {
                Ok(answer) => return Some(answer),
                Err(mpsc::RecvTimeoutError::Disconnected) => return None,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
        None
    }
}

/// The marker a journey puts in its **task** to make a hold act on a stop only
/// once the supervisor has seen it too, naming the file the supervisor writes
/// when it does. In the task for [`HOLD_BETWEEN_TURNS`]'s reason, and with the
/// same prefix.
#[cfg(feature = "test-doubles")]
const HOLD_STOP_UNTIL_SEEN: &str = "oneagentgraph-fixture:hold-stop-until-seen=";

/// The marker a journey puts in its **task** to pause a hold at the instant its
/// `every` elapses, naming the gate file it will release — the one boundary at
/// which a scheduled note admitted "at the same instant" a hold expires can be
/// made to happen on purpose rather than by luck. In the task for
/// [`HOLD_STOP_UNTIL_SEEN`]'s reason, and with the same prefix.
#[cfg(feature = "test-doubles")]
const HOLD_AT_EXPIRY: &str = "oneagentgraph-fixture:hold-at-expiry=";

/// The pace, held: the state one paced conversation's sink keeps between
/// observations, and the hold it takes at the boundary.
///
/// A hold is taken on the **supervisor's** close, and only when that turn carried
/// a next instruction. onejudge's own documented shape is what tells the two
/// apart — a supervisor turn that continues publishes `Message(User)` and then
/// `TurnClosed(User)`, while one that completes or settles publishes the close
/// with no message between — so nothing is asked of the engine that it does not
/// already say. A turn that closed on a completion is followed by no worker
/// turn, and holding there would be a wait before nothing. So is a supervisor
/// turn at the turn cap: onejudge takes one only to hand the judge a note the last
/// worker turn took, and it may speak there, but no worker turn follows it.
struct Hold {
    pace: Pace,
    /// The conversation's turn cap, as the plan the engine is driven from has it.
    turn_cap: usize,
    /// The member's scratch, which is where the signal directory is derived from
    /// — the same derivation [`cancellation_requested`] makes.
    scratch: PathBuf,
    /// Whether the supervisor turn now open said anything: `true` from its
    /// `Message` until its `TurnClosed`.
    continued: bool,
    /// The note relay's count of notes offered, read against
    /// [`Self::seen_offered`] each tick.
    offered: Arc<AtomicU64>,
    /// How many offered notes this hold has already seen — so a note that
    /// arrived and was delivered into an earlier turn does not end a later hold.
    seen_offered: u64,
    /// What this hold shares with the supervising thread.
    state: Arc<HoldState>,
    /// The member's run-time clocks: its schedule's `reset_on` subscription,
    /// and its scheduled notes — see [`crate::scheduled`].
    clocks: Option<Arc<crate::scheduled::MemberClocks>>,
    /// onejudge's idle compaction, when the effective config set a threshold on
    /// either side.
    compaction: Option<Compaction>,
}

impl Hold {
    fn new(
        pace: Pace,
        turn_cap: usize,
        scratch: &Path,
        offered: Arc<AtomicU64>,
        state: Arc<HoldState>,
        compaction: Option<Compaction>,
    ) -> Self {
        Self {
            pace,
            turn_cap,
            scratch: scratch.to_path_buf(),
            continued: false,
            offered,
            seen_offered: 0,
            state,
            clocks: crate::scheduled::of(scratch),
            compaction,
        }
    }

    /// Whether a scheduled note's copy is admitted and still untaken — a hold
    /// that would start now is skipped, and the next turn opens with it.
    fn note_untaken(&self) -> bool {
        self.clocks
            .as_ref()
            .and_then(|clocks| clocks.notes.as_ref())
            .is_some_and(|notes| notes.has_unanswered())
    }

    /// The `reset_on` match this member's schedule has not read yet.
    fn reset_on(&self) -> Option<crate::event::ResetCause> {
        self.clocks
            .as_ref()
            .and_then(|clocks| clocks.schedule_reset.as_ref())
            .and_then(crate::resets::ResetOn::take)
    }

    /// Whether `observation` is the supervisor's close that opens a hold.
    fn opens_hold(&self, observation: &Observation<'_>) -> bool {
        self.continued
            && matches!(observation, Observation::TurnClosed(closed)
                if matches!(closed.role, onejudge::Role::User) && closed.turn < self.turn_cap)
    }

    /// Mark the conversation as at its hold, **before** the observation that
    /// opens it is published — see [`HoldState::holding`].
    fn announce(&self, observation: &Observation<'_>) {
        if self.opens_hold(observation) {
            self.state.holding.store(true, Ordering::SeqCst);
        }
    }

    /// Note one observation, and hold at the boundary when it is the one.
    ///
    /// Returns what the sink answers the engine with: `Continue` for every
    /// observation that is not the boundary and for a hold that ended in the
    /// next turn, `Break` for a hold that ended the conversation.
    fn observe(
        &mut self,
        observation: &Observation<'_>,
        emitter: &Emitter,
        activity: &AtomicU64,
        started: Instant,
        abort: &AtomicBool,
    ) -> ControlFlow<()> {
        match observation {
            Observation::TurnOpened(opened) if matches!(opened.role, onejudge::Role::User) => {
                self.continued = false;
            }
            Observation::Message(message) if matches!(message.role, onejudge::Role::User) => {
                self.continued = true;
            }
            Observation::TurnClosed(_) if self.opens_hold(observation) => {
                self.continued = false;
                return self.hold(emitter, activity, started, abort);
            }
            _ => {}
        }
        ControlFlow::Continue(())
    }

    /// Wait out `every` before the next worker turn, or end the hold early on
    /// what the contract says ends it.
    fn hold(
        &mut self,
        emitter: &Emitter,
        activity: &AtomicU64,
        started: Instant,
        abort: &AtomicBool,
    ) -> ControlFlow<()> {
        let signals = signal_dir(&self.scratch);
        let name = self
            .scratch
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let stop = signals.join("stop");
        let own_stop = signals.join(format!("{name}.stop"));
        let trigger = signals.join(format!("{name}.trigger"));
        let quiescent = signals.join(crate::run::QUIESCENT_FILE);
        // Measured against `elapsed` rather than as a deadline, for the reason
        // `crate::run::cron` gives: the span comes from a document, and an
        // `Instant + Duration` panics on a sum the platform cannot represent.
        let mut counting_since = crate::clock::SpanStart::now();
        #[cfg(feature = "test-doubles")]
        let mut deaf_since = None;
        // A scheduled note admitted while the turn before was live and still
        // untaken: the hold is skipped, and the next turn opens with it.
        if self.note_untaken() {
            self.seen_offered = self.offered.load(Ordering::SeqCst);
            self.state.holding.store(false, Ordering::SeqCst);
            emitter.emit(EventKind::CronFired, serde_json::Map::new());
            return ControlFlow::Continue(());
        }
        // The conversation is idle from here until the next turn opens, so this
        // is when its sides are compacted — off this loop, which keeps reading
        // what ends the hold while the compaction runs. After the skip above, so
        // a hold the next turn opens through at once compacts nothing.
        //
        // llmlint: ignore-block[changed_behavior_has_e2e] that ordering has no
        // journey of its own: a hold is skipped only for a scheduled note admitted
        // while the turn before was live and still untaken at its close, a race
        // `tests/e2e/scheduled_notes.rs` reaches only through its own fixture
        // gates, and a journey adding a held compaction to it would assert one
        // `return` above one statement. The skip itself is that file's to drive;
        // every compaction a hold does start is `tests/e2e/idle_compact.rs`'s.
        let mut compacting = self
            .compaction
            .as_mut()
            .and_then(|compaction| compaction.start(&name));
        // llmlint: ignore-end[changed_behavior_has_e2e]
        // Whether this hold has fired, and waits only for its compaction.
        let mut fired = false;
        loop {
            std::thread::sleep(HOLD_TICK);
            // The wait is the schedule's, not silence: the activity watchdog on
            // the supervising thread reads this clock, and a hold longer than
            // the stall bound is still a member doing what it was asked.
            activity.store(elapsed_millis(started), Ordering::SeqCst);
            // A compaction that finished is reported as soon as it has, rather
            // than when the hold ends.
            if compacting.as_ref().is_some_and(InFlight::is_finished) {
                if let Some(done) = compacting.take() {
                    done.finish(emitter);
                }
            }
            // A watchdog that condemned this member — the heartbeat one, since
            // the activity one cannot while this refreshes — is answered as the
            // engine would be answered mid-turn: by stopping.
            if abort.load(Ordering::SeqCst) {
                cancel(compacting, emitter);
                return ControlFlow::Break(());
            }
            // A stop beats everything else that landed in the same tick, for
            // the reason the run's clock reads it after its sleep: a trigger
            // beside a cancel must not win the member a paid turn.
            if stop.exists() || own_stop.exists() {
                #[cfg(feature = "test-doubles")]
                if self.deaf_to_stop(&mut deaf_since) {
                    continue;
                }
                cancel(compacting, emitter);
                self.end(Ended::Stopped);
                return ControlFlow::Break(());
            }
            // A finish ends the hold as a stop does — no turn is live to wait
            // for — but is read here alone and never by the supervising thread,
            // so nothing condemns the member for it.
            if crate::run::finish_requested(&self.scratch) {
                cancel(compacting, emitter);
                self.end(Ended::Finished);
                return ControlFlow::Break(());
            }
            if self.pace.background && quiescent.exists() {
                cancel(compacting, emitter);
                self.end(Ended::Quiescent);
                return ControlFlow::Break(());
            }
            // Read only until the hold fires: a `reset_on` match that lands
            // while a fired hold waits on its compaction stays in the schedule's
            // subscription, and restarts the next hold, as a match landing
            // mid-turn does.
            //
            // llmlint: ignore-block[changed_behavior_has_e2e] that deferral is
            // the existing mid-turn path, which
            // `tests/e2e/two_party.rs`'s
            // `a_reset_on_match_left_mid_turn_is_honoured_at_the_next_hold`
            // drives: a two-party hold reads the subscription here alone, so a match
            // during the wait is held exactly as one during a turn is. A journey of
            // its own would need a compaction held open across a second program's
            // surfaced envelope to assert the same `take` one hold later.
            if !fired {
                // The hold in progress, restarted by a match of the schedule's
                // own `reset_on`, naming the envelope that caused it.
                if let Some(cause) = self.reset_on() {
                    counting_since = self.state.restart.announce(
                        emitter,
                        as_payload(&crate::event::CronReset {
                            domain: None,
                            scheduled_note: None,
                            cause: Some(cause),
                        }),
                    );
                    continue;
                }
                // llmlint: ignore-end[changed_behavior_has_e2e]
                let offered = self.offered.load(Ordering::SeqCst);
                fired = if trigger.exists() {
                    let _ = std::fs::remove_file(&trigger);
                    true
                } else if offered != self.seen_offered || self.note_untaken() {
                    // A note is delivered into the next turn to open, so the
                    // turn opens now rather than after `every`: a manager's note
                    // to a paced monitor is never held for the cadence, and nor
                    // is a scheduled one.
                    true
                } else {
                    // Read once, so the fixture pauses at exactly the expiry
                    // this tick acts on.
                    let expired = counting_since.elapsed() >= self.pace.every;
                    #[cfg(feature = "test-doubles")]
                    if expired {
                        self.pause_at_expiry();
                    }
                    expired
                };
                if !fired {
                    continue;
                }
                self.seen_offered = offered;
            }
            // The next turn resumes each side through its session name, which a
            // compaction in flight is about to rebind: a hold that fired keeps
            // ticking — reading what ends it, as above — until the compaction
            // has finished, and opens the turn only then. One wait for every
            // cause of a firing — an `every`, a trigger, a note — because all
            // three set `fired` here; `tests/e2e/idle_compact.rs` holds a
            // compaction open across each of them, and stops a member whose
            // hold fired while it waits.
            if compacting.is_some() {
                continue;
            }
            self.state.holding.store(false, Ordering::SeqCst);
            emitter.emit(EventKind::CronFired, serde_json::Map::new());
            return ControlFlow::Continue(());
        }
    }

    /// Hold at the instant this hold expired, while [`HOLD_AT_EXPIRY`] says so:
    /// the gate's `.entered` sibling is written, and nothing happens until the
    /// gate appears or [`FIXTURE_HOLD`] passes.
    #[cfg(feature = "test-doubles")]
    fn pause_at_expiry(&self) {
        let Some(gate) = self.state.at_expiry.as_ref() else {
            return;
        };
        let _ = std::fs::write(&gate.entered, "entered");
        let deadline = Instant::now() + FIXTURE_HOLD;
        while !gate.gate.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn end(&self, ended: Ended) {
        self.state.end(ended);
    }

    /// Whether [`HOLD_STOP_UNTIL_SEEN`] still holds this hold deaf to a stop:
    /// until the supervisor has written the file it names, bounded by
    /// [`FIXTURE_HOLD`] from the first stop this hold ignored.
    #[cfg(feature = "test-doubles")]
    fn deaf_to_stop(&self, since: &mut Option<Instant>) -> bool {
        let Some(seen) = self.state.stop_seen.as_ref() else {
            return false;
        };
        let since = since.get_or_insert_with(Instant::now);
        !seen.exists() && since.elapsed() < FIXTURE_HOLD
    }
}

/// onejudge's idle compaction of one paced conversation, run at its holds.
///
/// The handle is onejudge's ([`onejudge::cli::Plan::idle_compaction`]): it
/// knows which session and config list each side runs under and holds each to
/// its threshold, and its [`run`](onejudge::IdleCompaction::run) never fails.
/// What this adds is the hold's part — once per hold, on a helper thread — and
/// what reaches the stream: one [`crate::event::ConversationCompacted`] per side
/// whose status is [`published`](crate::event::ConversationCompacted::PUBLISHED),
/// except a `skipped` side after the first run, which would otherwise repeat a
/// configuration that cannot take effect at every pause. No outcome fails the
/// member: the conversation goes on to its next turn whatever this reports.
struct Compaction {
    handle: onejudge::IdleCompaction,
    /// Whether a run has already reported its `skipped` sides.
    skipped_reported: bool,
}

impl Compaction {
    /// The plan's handle, when it has a side to compact.
    fn of(handle: onejudge::IdleCompaction) -> Option<Self> {
        handle.is_configured().then_some(Self {
            handle,
            skipped_reported: false,
        })
    }

    /// Start one run for `member` on a thread of its own.
    ///
    /// `None` when the host refused the thread: that hold compacts nothing,
    /// which is the conversation running exactly as it would without the
    /// setting, rather than a member killed over its housekeeping.
    fn start(&mut self, member: &str) -> Option<InFlight> {
        let cancel = Arc::new(AtomicBool::new(false));
        let handle = self.handle.clone();
        let flag = Arc::clone(&cancel);
        // llmlint: ignore-block[changed_behavior_has_e2e] the `None` this `?`
        // returns has no journey, for the reason the engine thread's own refusal
        // in [`run`] gives: only a host refusing this process one more thread
        // reaches it, which no graph, task or config asks for and no seam this
        // crate sanctions fakes. What it decides is the safe direction — the
        // member goes on uncompacted, exactly as `a_graph_with_no_threshold_
        // anywhere_reads_and_compacts_nothing` drives a member with no setting.
        let thread = std::thread::Builder::new()
            .spawn(move || handle.run(&flag))
            .ok()?;
        // llmlint: ignore-end[changed_behavior_has_e2e]
        let report_skipped = !self.skipped_reported;
        self.skipped_reported = true;
        Some(InFlight {
            member: member.to_string(),
            cancel,
            thread,
            report_skipped,
        })
    }
}

/// One run of [`Compaction`] in flight.
struct InFlight {
    member: String,
    /// The flag handed to [`onejudge::IdleCompaction::run`].
    cancel: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<Vec<onejudge::SideCompaction>>,
    /// Whether this run reports `skipped` sides — the conversation's first.
    report_skipped: bool,
}

impl InFlight {
    fn is_finished(&self) -> bool {
        self.thread.is_finished()
    }

    /// Wait for the run to return, and publish what it reports, in its order.
    fn finish(self, emitter: &Emitter) {
        // A panic in the handle is onejudge's bug, and the conversation goes on
        // regardless: nothing is reported for a run that never returned.
        //
        // llmlint: ignore-block[changed_behavior_has_e2e] no journey drives the
        // panic: `IdleCompaction::run` is documented never to panic on a
        // harness's behaviour, so nothing a graph, task or harness double can do
        // reaches it, and forcing one would mean replacing the engine whose
        // contract it is. The arm decides only that the member goes on, which
        // every journey in `tests/e2e/idle_compact.rs` that settles shows.
        let outcomes = self.thread.join().unwrap_or_default();
        // llmlint: ignore-end[changed_behavior_has_e2e]
        for outcome in &outcomes {
            if outcome.status == onejudge::CompactionStatus::Skipped && !self.report_skipped {
                continue;
            }
            if let Some(event) =
                crate::event::ConversationCompacted::published(&self.member, outcome)
            {
                emitter.emit(EventKind::ConversationCompacted, as_payload(&event));
            }
        }
    }
}

/// Cancel a compaction in flight, if there is one, and publish what it came to
/// — onejudge leaves a cancelled side's conversation exactly as it was.
fn cancel(compacting: Option<InFlight>, emitter: &Emitter) {
    if let Some(compacting) = compacting {
        compacting.cancel.store(true, Ordering::SeqCst);
        compacting.finish(emitter);
    }
}

/// The run's signal directory, derived from a member's scratch.
///
/// The scratch is `<run>/members/<name>`, so the run is two levels up and its
/// signals sit beside `members` — the same shape [`crate::run`] creates and
/// `cancel` and `trigger` write into.
fn signal_dir(scratch: &Path) -> PathBuf {
    scratch
        .parent()
        .and_then(Path::parent)
        .map(|root| root.join(crate::run::SIGNAL_DIR))
        .unwrap_or_default()
}

/// Tells a member's scheduled notes its conversation is over, on whichever path
/// [`run`] leaves by — the conversation's own refusal reached them first when it
/// ended normally, and this is the end for one that never opened or was
/// abandoned.
struct ScheduledClosing(Option<Arc<crate::note::ScheduledNotes>>);

impl Drop for ScheduledClosing {
    fn drop(&mut self) {
        if let Some(scheduled) = &self.0 {
            scheduled.end(&crate::note::Undelivered::MemberSettled {
                outcome: "the member's conversation is over".to_string(),
            });
        }
    }
}

/// Run one two-party member to its end, publishing every envelope it produces.
#[must_use]
pub fn run(launch: &JudgeLaunch, emitter: &Emitter, bounds: Bounds, scratch: &Path) -> Outcome {
    // The group is opened before the plan is driven for the same reason
    // `crate::member` opens one before it spawns: it is what the spawns go
    // *into*. Here they are not this module's spawns to make — onejudge starts
    // `oneharness` for each side of each turn — so the group is handed to it as
    // a hook instead, and the failure direction is identical. A member that
    // could not be grouped is refused rather than started, because a paid
    // harness no cancel can reach is worse than a member that never ran.
    //
    // llmlint: ignore-block[changed_behavior_has_e2e] this arm has no journey
    // for the reason `crate::member`'s twin does not: opening a group takes no
    // input, and the only ways it fails are the kernel refusing a job object or
    // a scratch this run created moments ago having become unwritable. Both are
    // host failures rather than requests. The reachable half — that both sides
    // of a two-party member land in the group, and that a cancel reaps them
    // through it — is `tests/e2e/liveness.rs`.
    let group = match crate::scratch::Group::open(scratch) {
        Ok(group) => Arc::new(group),
        Err(err) => {
            let reason = err.to_string();
            emitter.emit(EventKind::MemberDied, as_payload(&unstartable(&reason)));
            return Outcome::Unstartable(reason);
        }
    };
    // llmlint: ignore-end[changed_behavior_has_e2e]

    // The member's scheduled notes, when it declares any: their clocks run on
    // the run's own threads, and this conversation is what they offer into —
    // from the moment it opens below until it ends, which the guard makes sure
    // they hear of on every path out of here, a refusal included.
    let scheduled = crate::scheduled::of(scratch).and_then(|clocks| clocks.notes.clone());
    let _closing = ScheduledClosing(scheduled.clone());

    // The note endpoint is bound before the plan is built, because the engine's
    // end of the conversation's channel goes *on* that plan. A member that could
    // not bind one runs exactly as it did before notes existed: no inbox, and
    // nothing able to send to it.
    let endpoint = crate::note::Endpoint::bind(scratch);
    let (notes, inbox) = match endpoint {
        Some(_) => {
            let (notes, inbox) = onejudge::note::Notes::channel();
            (Some(notes), Some(inbox))
        }
        None => (None, None),
    };

    // How the agent side starts, decided before the plan is read — a continued
    // conversation is named in the config the plan comes from — and before the
    // provisional address below, which names the session the decision chose.
    let agent_session = match launch.continuation.as_ref() {
        Some(continuation) => continue_or_start_fresh(continuation, launch, emitter, &group),
        None => onejudge::agent_session_name(&launch.session),
    };

    let plan = match plan(launch) {
        Ok(plan) => {
            let plan = plan.with_spawn_hook(Arc::new(MemberSpawn {
                group: Arc::clone(&group),
            }));
            // Which side of this conversation is live is a fact only the engine
            // driving it has, so the routing is onejudge's rather than this
            // crate's: a note arriving during the worker's turn reopens that turn
            // carrying it *before* the supervisor is consulted — which is how the
            // judge receives it together with the worker's response — and one
            // arriving while the supervisor is deciding re-takes that decision
            // with the note in hand. See [`crate::note`].
            match inbox {
                Some(inbox) => plan.with_notes(inbox),
                None => plan,
            }
        }
        Err(reason) => {
            emitter.emit(EventKind::MemberDied, as_payload(&unstartable(&reason)));
            return Outcome::Unstartable(reason);
        }
    };

    // Before the plan is driven, because the turn an operator wants to redirect
    // is the one in flight and onejudge reports `control` only on the *finished*
    // run. Every value here is this crate's own — see [`crate::control`] — and
    // the report replaces it with oneharness's authoritative answer at
    // [`finish`], which is also where an ask that was refused becomes the reason
    // `interrupt` reports.
    let address = crate::control::Address {
        session: agent_session,
        session_dir: None,
        cwd: launch.worktree.clone(),
    };
    // The judge side asks for a controllable turn of its own — see
    // `crate::invoke::ASK_FOR_CONTROL` — so its address is written down beside
    // the agent's, on the session onejudge threads that side's turns under.
    let supervisor = crate::control::Address {
        session: onejudge::supervisor_session_name(&launch.session),
        session_dir: None,
        cwd: launch.worktree.clone(),
    };
    // The record names the endpoint bound above — the spool's address as the
    // backend states it — so a caller that reads the record and offers a note
    // has somewhere to offer it into.
    crate::control::write_parties(
        scratch,
        &crate::control::Turn::Open {
            address: address.clone(),
        },
        Some(&crate::control::Turn::Open {
            address: supervisor,
        }),
        endpoint.as_ref().map(crate::note::Endpoint::address),
    );

    // onejudge's idle compaction, taken before the plan is handed to the run
    // driver and once the spawn hook is on it, so the verbs a compaction spawns
    // go into this member's group as its turns' do. Only a paced conversation is
    // ever held, so only one is ever compacted.
    let compaction = launch
        .pace
        .as_ref()
        .and_then(|_| Compaction::of(plan.idle_compaction()));
    let turn_cap = plan.settings.max_turns as usize;
    let activity = Arc::new(AtomicU64::new(0));
    let abort = Arc::new(AtomicBool::new(false));
    let started = Instant::now();
    let (tx, rx) = mpsc::channel();
    // The note relay's count of notes offered, which a hold reads — see
    // [`Hold`] — and what the hold shares with the supervisor, [`HoldState`].
    let offered = Arc::new(AtomicU64::new(0));
    let state = Arc::new(HoldState::new(&launch.task));

    let relayed = endpoint.as_ref().map(crate::note::Endpoint::relayed);
    // Opened before the engine is started, not after: a scheduled note that
    // fired before this conversation opened is admitted as the relay opens, and
    // it has to be in the inbox before the first turn is.
    let relay = match (endpoint, notes) {
        (Some(endpoint), Some(notes)) => Some(crate::note::Relay::open(
            endpoint,
            notes,
            emitter,
            Arc::clone(&offered),
            scheduled.clone(),
        )),
        _ => None,
    };

    let engine = {
        let (emitter, activity, abort) =
            (emitter.clone(), Arc::clone(&activity), Arc::clone(&abort));
        let (finishing, ended) = (scratch.to_path_buf(), Arc::clone(&state));
        // The conversation's own delivery record, read as each turn is
        // announced, so the turn that received a caller's note is published as
        // a delivery rather than as the supervising side's own words — see
        // [`crate::note::Deliveries`].
        let mut deliveries = crate::note::Deliveries::of(relayed);
        let scheduled = scheduled.clone();
        // The pace this member's schedule asked for, if it asked for one.
        let mut hold = launch.pace.clone().map(|pace| {
            Hold::new(
                pace,
                turn_cap,
                scratch,
                Arc::clone(&offered),
                Arc::clone(&state),
                compaction,
            )
        });
        // The gate this run's task asked for, if it asked for one — see
        // [`hold_between_turns`], which is compiled only for the suite.
        #[cfg(feature = "test-doubles")]
        let mut gate: Option<FixtureGate> = None;
        // And the gate at a worker turn's opening — see [`hold_turn_open`].
        #[cfg(feature = "test-doubles")]
        let mut opening: Option<FixtureGate> = None;
        // `Builder`, not `thread::spawn`: a host that cannot give this run one
        // more thread is a recoverable refusal, and the plain spawn answers it by
        // panicking — which would take the whole graph down over one member. A
        // run of many members is exactly where that limit is met. The same choice
        // [`crate::harness`] makes, because since that conversion both member
        // kinds put their engine on a thread of this one process.
        std::thread::Builder::new().spawn(move || {
            let mut journal = TurnJournal::default();
            // The supervisor's words for the live turn, once it has given them
            // — kept for a finish that answers that turn's close.
            let mut spoken: Option<String> = None;
            let mut sink = |observation: &Observation<'_>| {
                activity.store(elapsed_millis(started), Ordering::SeqCst);
                // A turn's opening waits out a scheduled note's admission in
                // progress, so the note a turn takes is admitted on the stream
                // before the turn that takes it is.
                if let (Some(scheduled), Observation::TurnOpened(_)) = (&scheduled, observation) {
                    scheduled.pass();
                }
                if let Some(hold) = hold.as_ref() {
                    hold.announce(observation);
                }
                journal.observe(observation, &emitter, &mut deliveries);
                #[cfg(feature = "test-doubles")]
                hold_between_turns(observation, &mut gate);
                #[cfg(feature = "test-doubles")]
                hold_turn_open(observation, &mut opening);
                // A finish lets the live turn close and answers that close, of
                // either party, before the engine opens the next turn — and
                // before a hold would wait for one.
                match observation {
                    Observation::TurnOpened(_) => spoken = None,
                    Observation::Message(message)
                        if matches!(message.role, onejudge::Role::User) =>
                    {
                        spoken = Some(message.text.to_owned());
                    }
                    Observation::TurnClosed(closed) if crate::run::finish_requested(&finishing) => {
                        let reply = matches!(closed.role, onejudge::Role::User)
                            .then(|| spoken.take())
                            .flatten();
                        ended.finish_after(reply);
                        return ControlFlow::Break(());
                    }
                    _ => {}
                }
                // After the observation is published and before the engine is
                // answered: a `TurnClosed` that opens a hold is on the stream
                // before the wait it opens, and the wait decides the answer.
                if let Some(hold) = hold.as_mut() {
                    if hold
                        .observe(observation, &emitter, &activity, started, &abort)
                        .is_break()
                    {
                        return ControlFlow::Break(());
                    }
                }
                if abort.load(Ordering::SeqCst) {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            };
            let answer = onejudge::cli::run_plan_observing_reporting_failure(plan, &mut sink)
                .map_err(Box::new);
            journal.opening(&emitter, None);
            // A send that fails means the supervisor already condemned this
            // member and stopped listening; the engine still tore itself down on
            // the way here, which is what that teardown was waiting for.
            let _ = tx.send(answer);
        })
    };
    // llmlint: ignore-block[changed_behavior_has_e2e] this arm has no journey
    // because no input a user can give reaches it: it is taken only when the OS
    // refuses a thread, which is a host resource limit rather than anything a
    // graph, a task or a config can ask for, and no seam this crate sanctions
    // fakes `pthread_create`. What it decides is the direction of an unreachable
    // failure, and it is the safe one — nothing was spawned, so the member is
    // refused rather than reported as running.
    if let Err(err) = engine {
        let reason = format!("cannot start this member's engine thread: {err}");
        emitter.emit(EventKind::MemberDied, as_payload(&unstartable(&reason)));
        return Outcome::Unstartable(reason);
    }
    // llmlint: ignore-end[changed_behavior_has_e2e]

    // On a thread of its own, because `Notes::send` blocks until the conversation
    // has disposed of the note — for a supervisor-side delivery, until its
    // re-taken decision comes back. Relaying from the supervision loop below
    // would put a judge invocation between two heartbeats.
    //
    // llmlint: ignore-block[changed_behavior_has_e2e] the `None` arm is a host
    // that refused this run one more thread, the same unreachable refusal the
    // engine thread's own arm above records and for the same reason: no graph,
    // task or config asks for it, and no seam this crate sanctions fakes
    // `pthread_create`. What it decides is that the member runs on without a note
    // relay rather than being killed over one, and every note offered to it is
    // then answered by the endpoint's own close. The reachable half — a relay
    // that carries notes into the conversation — is `tests/e2e/note.rs`.
    let ending = match relay {
        Some((relay, ending)) => {
            // The answer hold a journey's task asked for, if it asked for one.
            #[cfg(feature = "test-doubles")]
            let relay = relay.holding_answers(FixtureGate::parse(
                &launch.task,
                crate::note::HOLD_WAIT_ANSWER,
            ));
            match std::thread::Builder::new().spawn(move || relay.serve()) {
                Ok(_) => Some(ending),
                Err(_) => None,
            }
        }
        None => None,
    };
    // llmlint: ignore-end[changed_behavior_has_e2e]
    // Started once the engine is, and kept by a thread of its own for
    // `Heartbeat`'s reason. The task is read for the suite's fixtures only.
    let heartbeat = Heartbeat::start(scratch, started, &launch.task);
    let bar = launch
        .judge_only
        .as_ref()
        .map(|judging| &judging.bar_fingerprint);
    supervise(
        &rx, &abort, emitter, bounds, scratch, started, &activity, ending, &state, heartbeat, bar,
    )
}

/// The marker a journey puts in its **task** to ask for that pause, naming the
/// gate file it will release.
///
/// In the task rather than in this process's environment, so the lever is the one
/// every other journey already uses: a conversation is steered by the prose it is
/// given, and `tests/e2e/note.rs` holds a live turn open with the harness
/// double's own `fake:` sentinels in exactly the same way. Its own prefix, so no
/// sentinel of the double's can collide with it.
#[cfg(feature = "test-doubles")]
const HOLD_BETWEEN_TURNS: &str = "oneagentgraph-fixture:hold-between-turns=";

/// A test-only pause at the one conversation boundary a journey cannot otherwise
/// hold: after a turn has closed and before the next one opens.
///
/// Behind the non-default `test-doubles` feature, which is where this crate
/// already keeps what only the suite needs, so a consumer's build has no trace of
/// it and no production path can reach it.
///
/// It exists because that boundary is real and unreachable from outside. onejudge
/// answers [`crate::note::Accepted::Queued`] only for a note offered with **no
/// turn live**, and no seam a journey has holds the conversation there: the one
/// process this suite may fake is the harness, and a harness runs *inside* a
/// turn, so it cannot hold the gap between two. The engine's own
/// `NoteInbox::begin` runs before the first turn opens, and every later gap is
/// closed by its `take_notes` a few statements later. This sink is the only code
/// that runs in that window, because the engine publishes the closing turn
/// through it before looking for notes again.
///
/// Held on the **supervisor's** close and no other: it is the gap before the next
/// *worker* turn opens, which is the turn a queued note is delivered into. The
/// agent's own close is followed immediately by a `take_notes` that would take
/// the note as a live-turn delivery instead, which is a different journey.
///
/// Asked for by [`HOLD_BETWEEN_TURNS`] in the conversation's own task, which is
/// read off the first turn's instruction and remembered in `gate` as a checked
/// [`FixtureGate`] — the text is turned into paths once, there, rather than at
/// each use. On reaching the boundary this writes the gate's `.entered` sibling
/// and waits for the gate itself to appear.
#[cfg(feature = "test-doubles")]
fn hold_between_turns(observation: &Observation<'_>, gate: &mut Option<FixtureGate>) {
    match observation {
        // The task is the first turn's instruction, so the marker arrives here
        // rather than through anything this process was started with.
        Observation::TurnOpened(opened) => {
            if gate.is_none() {
                *gate = FixtureGate::parse(opened.instruction, HOLD_BETWEEN_TURNS);
            }
        }
        Observation::TurnClosed(closed) if matches!(closed.role, onejudge::Role::User) => {
            let Some(gate) = gate.as_ref() else {
                return;
            };
            let _ = std::fs::write(&gate.entered, "entered");
            let deadline = Instant::now() + FIXTURE_HOLD;
            while !gate.gate.exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        _ => {}
    }
}

/// The marker a journey puts in its **task** to ask for [`hold_turn_open`]'s
/// pause, naming the gate file it will release. In the task for
/// [`HOLD_BETWEEN_TURNS`]'s reason, and with the same prefix.
#[cfg(feature = "test-doubles")]
const HOLD_TURN_OPEN: &str = "oneagentgraph-fixture:hold-turn-open=";

/// A test-only pause at a worker turn's opening: after the engine has taken the
/// notes queued for that turn, and before the turn has a lever a note could
/// interrupt it through.
///
/// Compiled only under `test-doubles`, for [`hold_between_turns`]'s reason. It
/// exists because a note that interrupts a live worker turn is taken the moment
/// it is offered: the engine's watch over the turn is already waiting on the
/// inbox, and the pinned oneharness answers the redirect as soon as it has
/// written the abort, before the harness reads a byte of it. So no seam this
/// suite may fake can hold that note between its admission and its answer, and a
/// journey that has to have its answer *waited on* before the interruption lands
/// has nowhere to stand. The engine publishes a worker turn's `TurnOpened`
/// through this sink after its `take_notes` and before it builds that watch, so
/// a note offered while this holds is taken by neither: it stays untaken until
/// the turn opens, and then interrupts it.
///
/// Holds every worker turn that opens while the gate is absent, writing the
/// gate's `.entered` sibling first; the first turn's instruction is the task, so
/// the gate is read off it there, before the first hold.
#[cfg(feature = "test-doubles")]
fn hold_turn_open(observation: &Observation<'_>, gate: &mut Option<FixtureGate>) {
    let Observation::TurnOpened(opened) = observation else {
        return;
    };
    if !matches!(opened.role, onejudge::Role::Assistant) {
        return;
    }
    if gate.is_none() {
        *gate = FixtureGate::parse(opened.instruction, HOLD_TURN_OPEN);
    }
    let Some(gate) = gate.as_ref() else {
        return;
    };
    let _ = std::fs::write(&gate.entered, "entered");
    let deadline = Instant::now() + FIXTURE_HOLD;
    while !gate.gate.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Watch a member's engine to its end: the two watchdogs, and the answer.
///
/// Split from [`run`] for [`crate::harness::run`]'s reason, which is now this
/// module's too: the panic containment both members rely on can only be driven
/// against a real thread that really panics — see
/// [`tests::a_panicking_engine_kills_its_own_member_and_not_the_process`].
// Eleven values, none derivable from another: where the answer arrives, the
// lever that stops the engine, where the events go, the bounds, the member's
// scratch, the two halves of the activity clock, how this member's note seam is
// closed, what a hold shares with this loop, the beat the heartbeat rule reads,
// and the bar fingerprint a judge-only settle carries.
#[allow(clippy::too_many_arguments)]
fn supervise(
    rx: &mpsc::Receiver<Answer>,
    abort: &Arc<AtomicBool>,
    emitter: &Emitter,
    bounds: Bounds,
    scratch: &Path,
    started: Instant,
    activity: &Arc<AtomicU64>,
    ending: Option<crate::note::Ending>,
    hold: &HoldState,
    mut heartbeat: Heartbeat,
    bar: Option<&crate::judge_only::BarFingerprint>,
) -> Outcome {
    // Published far more rarely than the beat is refreshed, for the reason
    // `crate::member` gives: a stream that is mostly heartbeats buries the events
    // it exists to carry.
    let publish_every = (bounds.heartbeat / 4).max(HEARTBEAT_INTERVAL * 2);
    let mut published = Instant::now();
    let mut stall = Stall::new(bounds.stall, started);
    let answered = |answer: Answer| {
        // Before the settle, because the settle is what makes the record say
        // this member is over: a note already in the spool is answered by the
        // conversation that could not take it rather than left for a caller to
        // time out on.
        if let Some(ending) = ending.as_ref() {
            ending.end(&terminal_refusal(&answer, emitter.domain().is_some()));
        }
        finish(
            answer,
            emitter,
            scratch,
            ending.as_ref().map(crate::note::Ending::endpoint),
            hold.ended(),
            hold.finished_reply(),
            bar,
        )
    };
    loop {
        match rx.recv_timeout(HEARTBEAT_INTERVAL) {
            Ok(answer) => return answered(answer),
            // A sender dropped without an answer means the engine thread
            // panicked: this member's failure, not the graph's.
            //
            // llmlint: ignore-block[changed_behavior_has_e2e] nothing a graph,
            // task or config can ask for makes `onejudge` panic, so this arm has
            // no journey; forcing one would mean replacing the engine it
            // protects. Covered by
            // `tests::a_panicking_engine_kills_its_own_member_and_not_the_process`.
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return died(
                    emitter,
                    Rule::ProviderFailure,
                    Cause::Unclassified,
                    "the onejudge engine ended without answering",
                );
            }
            // llmlint: ignore-end[changed_behavior_has_e2e]
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        // A command provider may block without publishing another observation.
        // The sink and paced hold cannot notice its stop in that state. Observe
        // the same stop files here and keep reaping during bounded teardown,
        // including processes the engine starts while an earlier turn unwinds.
        if cancellation_requested(scratch) {
            #[cfg(feature = "test-doubles")]
            if let Some(seen) = hold.stop_seen.as_ref() {
                let _ = std::fs::write(seen, "seen");
            }
            // A conversation at its hold is not blocked: the hold ends it on this
            // same stop, and the member's outcome is the one it gets when the hold
            // sees the stop first — see [`HoldState`].
            if let Some(answer) = hold.answer_to_stop(rx) {
                return answered(answer);
            }
            if let Some(ending) = ending.as_ref() {
                ending.end(&crate::note::Undelivered::MemberSettled {
                    outcome: "the member was cancelled".to_string(),
                });
            }
            return condemn(rx, abort, emitter, Rule::Signalled, scratch);
        }
        // The suite's lever for a loop delayed past the bound; a no-op outside it.
        heartbeat.hold_turn_loop();
        let now = Instant::now();
        // llmlint: ignore-block[changed_behavior_has_e2e] the two `end` calls below
        // add no behaviour of their own: they close the note seam on the paths
        // where a *condemned* member never reaches the answer above, so a note in
        // its spool is refused rather than left for its caller to time out on.
        // What they do is `crate::note::Ending::end`, driven across a real spool
        // by that module's
        // `a_member_that_stops_taking_notes_refuses_them_rather_than_accepting_one`,
        // and the watchdogs that reach them are driven by `tests/e2e/liveness.rs`.
        // A journey joining the two would have to send a note into a member and
        // then wedge it for a whole watchdog bound — thirty minutes by default —
        // to assert a refusal both halves already assert.
        // Read off the beat rather than off this loop's own lateness, for
        // `crate::harness::supervise`'s reason: a late loop is not a dead member.
        if heartbeat.since_last() > bounds.heartbeat {
            if let Some(ending) = ending.as_ref() {
                ending.end(&crate::note::Undelivered::MemberSettled {
                    outcome: "the member was condemned by its heartbeat watchdog".to_string(),
                });
            }
            return condemn(rx, abort, emitter, Rule::Heartbeat, scratch);
        }
        if now.duration_since(published) >= publish_every {
            published = now;
            emitter.emit(EventKind::MemberHeartbeat, payload([]));
        }
        if stall.condemns(activity.load(Ordering::SeqCst), scratch) {
            if let Some(ending) = ending.as_ref() {
                ending.end(&crate::note::Undelivered::MemberSettled {
                    outcome: "the member was condemned by its activity watchdog".to_string(),
                });
            }
            return condemn(rx, abort, emitter, Rule::Activity, scratch);
        }
        // llmlint: ignore-end[changed_behavior_has_e2e]
    }
}

/// The answer the engine thread sends back.
type Answer = Result<RunSummary, Box<RunFailure>>;

/// The refusal every note that arrives after this member is over will get.
///
/// Named for what it answers rather than for the happy path through it: a
/// conversation the supervisor *passed* is only one of the ways to get here, and
/// a failed one and one that merely settled reach it too. Which of them it was is
/// the part a caller acts on — a passed conversation needs no relaunch and the
/// note is a follow-up, while one that ended may well be worth starting again —
/// so the reason carried is the supervisor's own where it gave one: a `done_when`
/// it re-judged, or the settled reason a loop that ended without a completion
/// decision records.
///
/// A **sealed** conversation's refusal is its classification alone, because
/// it is written to the member's note spool under the run's state directory and
/// answered to a caller outside the domain: a failure is "its conversation
/// failed" without onejudge's own words, and a `done_when` decision is not
/// quoted, since its criterion is withheld everywhere a sealed member
/// publishes. Both are the domain's, kept in its store with the member's death
/// and report. A sealed report's `settled_reason` is already one of onejudge's
/// fixed classifications, so it is answered as it is.
fn terminal_refusal(answer: &Answer, sealed: bool) -> crate::note::Undelivered {
    let Ok(summary) = answer else {
        let Err(failure) = answer else {
            unreachable!("the arm above")
        };
        return crate::note::Undelivered::MemberSettled {
            outcome: if sealed {
                "its conversation failed".to_string()
            } else {
                format!("its conversation failed: {}", failure.error)
            },
        };
    };
    let why = summary
        .done_when
        .as_ref()
        .filter(|_| !sealed)
        .map(|done| {
            format!(
                "its supervisor judged {:?} {}",
                done.criterion,
                if done.satisfied {
                    "satisfied"
                } else {
                    "unsatisfied"
                }
            )
        })
        .or_else(|| summary.report.settled_reason.clone())
        .unwrap_or_else(|| {
            if summary.completed {
                "its conversation completed".to_string()
            } else {
                "its conversation ended without completing".to_string()
            }
        });
    // The two are not interchangeable to a caller: a conversation the supervisor
    // *passed* needs no relaunch and a note against it is a follow-up, while one
    // that merely ended may well be worth starting again.
    if summary.completed {
        crate::note::Undelivered::ConversationCompleted {
            completion_reason: why,
        }
    } else {
        crate::note::Undelivered::MemberSettled { outcome: why }
    }
}

/// Place every process onejudge starts in this member's group, including both
/// backends of a split, so cancellation and reaping reach the whole member.
struct MemberSpawn {
    /// The group every process onejudge starts for this member joins.
    group: Arc<crate::scratch::Group>,
}

impl onejudge::SpawnHook for MemberSpawn {
    fn spawning(
        &self,
        command: &mut std::process::Command,
        _context: &onejudge::SpawnContext<'_>,
    ) -> std::io::Result<()> {
        self.group.prepare(command)
    }

    fn spawned(
        &self,
        child: &std::process::Child,
        _context: &onejudge::SpawnContext<'_>,
    ) -> std::io::Result<Option<String>> {
        self.group.adopt(child).map(Some)
    }
}

/// Resolve the member's effective config into onejudge's own plan.
///
/// Every step here is the one `onejudge run` itself takes, in the same order:
/// the file is parsed, a config-file `skill:` is rebased against the config's own
/// directory — through [`crate::anchor`] — the `ONEJUDGE_*` environment is
/// applied, and the run's task beats it. What this adds is the last line, and it
/// is what replaces changing directory: a conversation with no skill directory of
/// its own is anchored to this member's worktree by *name*, and onejudge puts that
/// name on the agent side's `oneharness run --cwd` — so the member works in the
/// directory the graph was given without any member touching the process's own
/// working directory.
///
/// What it no longer has to carry is the agent side's config: that rides
/// the provider's `worker_config`, which lets this remain
/// the operator's directory rather than the member's scratch.
fn plan(launch: &JudgeLaunch) -> Result<onejudge::cli::Plan, String> {
    let text = std::fs::read_to_string(&launch.config)
        .map_err(|err| format!("cannot read {}: {err}", launch.config.display()))?;
    let mut config = Config::from_yaml(&text).map_err(|err| err.to_string())?;
    if let Some(named) = config.skill.take() {
        config.skill = Some(crate::anchor::anchored_path(launch.config.parent(), &named));
    }
    config
        .apply(Overrides::from_env(|key| std::env::var(key).ok()).map_err(|err| err.to_string())?);
    config.apply(Overrides {
        task: Some(launch.task.clone()),
        ..Overrides::default()
    });
    // A judge-only run's `--artifact`s replace the bar's own, as onejudge's
    // `--artifact` does — applied last, so they beat `ONEJUDGE_ARTIFACTS` too.
    if let Some(judging) = launch
        .judge_only
        .as_ref()
        .filter(|j| !j.artifacts.is_empty())
    {
        config.apply(Overrides {
            artifacts: Some(judging.artifacts.clone()),
            ..Overrides::default()
        });
    }
    let mut plan = config.into_plan().map_err(|err| err.to_string())?;
    if plan.conversation.skill.dir == "." {
        plan.conversation.skill.dir = launch.worktree.display().to_string();
    }
    // The judge side alone, once, over the material — onejudge's own
    // judge-only mode, reached through the same plan a normal run drives.
    if let Some(judging) = &launch.judge_only {
        plan = plan.with_judge_input(judging.input.clone());
    }
    Ok(plan)
}

/// Content locations and a pending opening for this conversation's live turn.
#[derive(Default)]
struct TurnJournal {
    pending: Option<TurnStarted>,
    worker: Option<crate::event::Transcript>,
    judge: Option<crate::event::Transcript>,
    /// How many characters the worker's last finished words ran to, on a sealed
    /// conversation — the count its reply is published with.
    said: Option<u64>,
}

impl TurnJournal {
    fn opening(&mut self, emitter: &Emitter, reference: Option<&crate::event::Transcript>) {
        if let Some(mut opened) = self.pending.take() {
            if let Some(reference) = reference {
                opened.transcript = Some(reference.clone());
                opened.instruction = None;
                opened.instruction_truncated = false;
            }
            emitter.emit(EventKind::TurnStarted, as_payload(&opened));
        }
    }

    fn observe(
        &mut self,
        observation: &Observation<'_>,
        emitter: &Emitter,
        deliveries: &mut crate::note::Deliveries,
    ) {
        match observation {
            Observation::TurnOpened(opened) => {
                self.opening(emitter, None);
                if matches!(party(opened.role), Party::Assistant) {
                    self.worker = None;
                } else {
                    self.judge = None;
                }
                let mut head = MAX_PAYLOAD_TEXT_BYTES.min(opened.instruction.len());
                while !opened.instruction.is_char_boundary(head) {
                    head -= 1;
                }
                self.pending = Some(TurnStarted {
                    domain: None,
                    transcript: None,
                    turn: opened.turn as u64,
                    role: party(opened.role).as_str().to_string(),
                    instruction: Some(opened.instruction[..head].to_string()),
                    instruction_truncated: head < opened.instruction.len(),
                    started_at: opened.started_at.clone(),
                    origin: opening_origin(opened, deliveries),
                });
            }
            Observation::HistoryBegun(begun) => {
                let reference = crate::event::Transcript {
                    history_dir: begun.history_dir.to_string(),
                    history_project: begun.history_project.to_string(),
                    history_session: begun.history_session.to_string(),
                    history_id: *begun.history_id,
                };
                if !reference.available() {
                    self.opening(emitter, None);
                    if matches!(party(begun.role), Party::Assistant) {
                        self.worker = None;
                    } else {
                        self.judge = None;
                    }
                    return;
                }
                reference.announce(
                    emitter,
                    if matches!(party(begun.role), Party::Assistant) {
                        Role::Agent
                    } else {
                        Role::Judge
                    },
                    begun.turn as u64,
                    begun.harness_id.to_string(),
                );
                self.opening(emitter, Some(&reference));
                if matches!(party(begun.role), Party::Assistant) {
                    self.worker = Some(reference);
                } else {
                    self.judge = Some(reference);
                }
            }
            Observation::JudgeDecided(_) => {
                // A panel composes its continuation from its judges' decisions.
                // That composed text has no harness run of its own, even when
                // one of the panel's judges wrote a transcript.
                self.opening(emitter, None);
                self.judge = None;
                ingest_referenced(observation, emitter, deliveries, None, None);
            }
            _ => {
                self.opening(emitter, None);
                // What the worker's turn said, counted: a sealed turn's own
                // finished words arrive as a `message` event carrying
                // oneharness's count of them, and the turn's reply — whose text
                // onejudge withholds — is published with the last one.
                let said = match observation {
                    Observation::Action(action) if action.event.kind == "message" => {
                        self.said = action.event.chars;
                        None
                    }
                    Observation::Message(message)
                        if matches!(party(message.role), Party::Assistant) =>
                    {
                        self.said.take()
                    }
                    _ => None,
                };
                let reference = match observation {
                    Observation::Message(message)
                        if !matches!(party(message.role), Party::Assistant) =>
                    {
                        self.judge.as_ref()
                    }
                    _ => self.worker.as_ref(),
                };
                ingest_referenced(observation, emitter, deliveries, reference, said);
            }
        }
    }
}

/// Turn one live observation into the envelope that carries it.
///
/// Total over the seam: every observation onejudge produces is either published
/// or, for a judge's own tool event, deliberately not — see its arm — and
/// nothing is dropped for being unnamed. The turn index no longer has to be
/// inferred from an event that moved past it — the engine opens and closes each
/// turn itself, so what a consumer reads is the conversation's own structure
/// rather than this crate's reconstruction of it.
#[cfg(test)]
fn ingest(
    observation: &Observation<'_>,
    emitter: &Emitter,
    deliveries: &mut crate::note::Deliveries,
) {
    ingest_referenced(observation, emitter, deliveries, None, None);
}

/// [`ingest`], against the history a turn's content is referenced in, and — for
/// a sealed member's message, whose text onejudge withholds — the count of the
/// words that turn said, where the engine reported one.
fn ingest_referenced(
    observation: &Observation<'_>,
    emitter: &Emitter,
    deliveries: &mut crate::note::Deliveries,
    transcript: Option<&crate::event::Transcript>,
    said: Option<u64>,
) {
    // A sealed conversation's observations arrive as their outward shape. A
    // tool event reaches this seam twice — as `Tool`, which keeps its kind and
    // order alone, and as `Action`, oneharness's own shape of it, which also
    // carries the category and the count — so a sealed member publishes each
    // event from `Action`, and the `Tool` copy of it is the one left out.
    let sealed = emitter.domain().is_some();
    match observation {
        Observation::HistoryBegun(_) => {}
        Observation::TurnOpened(opened) => {
            // Head-bounded: `bound_text` keeps a tail, so a field that keeps
            // its opening trims to the same constant on a character boundary
            // first and counts that trim as a cut.
            let mut head = MAX_PAYLOAD_TEXT_BYTES.min(opened.instruction.len());
            while !opened.instruction.is_char_boundary(head) {
                head -= 1;
            }
            let (instruction, cut) = bound_text(&opened.instruction[..head]);
            let instruction_truncated = cut || head < opened.instruction.len();
            emitter.emit(
                EventKind::TurnStarted,
                as_payload(&TurnStarted {
                    domain: None,
                    transcript: None,
                    turn: opened.turn as u64,
                    role: party(opened.role).as_str().to_string(),
                    instruction: Some(instruction),
                    instruction_truncated,
                    started_at: opened.started_at.clone(),
                    origin: opening_origin(opened, deliveries),
                }),
            );
        }
        Observation::Tool(_) if sealed => {}
        Observation::Tool(event) => {
            // Through the payload builder both member kinds share — see
            // [`crate::member::activity`].
            let event = event.event;
            emitter.emit(
                EventKind::TurnActivity,
                as_payload(
                    &activity(
                        &event.kind,
                        if event.kind == "tool_result" {
                            None
                        } else {
                            event.name.as_deref()
                        },
                        event.input.as_ref(),
                        event.output.as_deref(),
                        event.tool_call_id.as_deref(),
                        event.index,
                    )
                    .reference(transcript),
                ),
            );
        }
        Observation::Action(action) => {
            // The worker's harness reports every normalized event here, a tool
            // event included — and that one already went out as `Tool` above,
            // so only the agent's own `message` and `reasoning` items are
            // relayed from here: as `turn-activity` under their own kind,
            // exactly as a single-sided member relays them, never as a tool
            // call.
            let event = action.event;
            if sealed || !event.is_tool_activity() {
                let mut published = activity(
                    &event.kind,
                    event.name.as_deref(),
                    event.input.as_ref(),
                    event.output.as_deref(),
                    event.tool_call_id.as_deref(),
                    event.index,
                )
                .reference(transcript);
                if sealed {
                    published.category = event
                        .category
                        .and_then(|category| serde_json::to_value(category).ok())
                        .and_then(|category| category.as_str().map(str::to_string));
                    published.chars = event.chars;
                }
                emitter.emit(EventKind::TurnActivity, as_payload(&published));
            }
        }
        // A judge's own tool events are not relayed: `turn-activity` names no
        // party, so a consumer would read the judge's work as the worker's.
        // They still stamp the activity clock, at the sink, like every other
        // observation.
        Observation::JudgeTool(_) => {}
        Observation::Message(message) => {
            // Head-bounded, on the same terms as the instruction above.
            let mut head = MAX_PAYLOAD_TEXT_BYTES.min(message.text.len());
            while !message.text.is_char_boundary(head) {
                head -= 1;
            }
            let (text, cut) = bound_text(&message.text[..head]);
            let truncated = cut || head < message.text.len();
            emitter.emit(
                EventKind::TurnMessage,
                as_payload(&crate::event::TurnMessage {
                    domain: None,
                    chars: said.filter(|_| sealed),
                    transcript: transcript.cloned(),
                    turn: message.turn as u64,
                    role: party(message.role).as_str().to_string(),
                    text: transcript.is_none().then_some(text),
                    truncated: transcript.is_none() && truncated,
                    // The supervising side's own words are the one thing this
                    // event carries that this graph generated; the agent's are
                    // the agent's, and none of the three values names them.
                    origin: matches!(party(message.role), Party::User)
                        .then_some(Origin::Supervisor),
                }),
            );
        }
        Observation::TurnClosed(closed) => {
            emitter.emit(
                EventKind::TurnCompleted,
                as_payload(&TurnCompleted {
                    domain: None,
                    turn: closed.turn as u64,
                    role: party(closed.role).as_str().to_string(),
                    usage: closed.usage.map(usage).unwrap_or_default(),
                    started_at: closed.started_at.clone(),
                    finished_at: closed.finished_at.clone(),
                }),
            );
        }
        Observation::JudgeDecided(decided) => {
            emitter.emit(
                EventKind::JudgeDecided,
                as_payload(&crate::event::JudgeDecided {
                    domain: None,
                    turn: decided.turn as u64,
                    judge: decided.judge.to_string(),
                    kind: decided.kind.to_string(),
                    decision: decided.decision.as_str().to_string(),
                    reason: decided.reason.to_string(),
                    truncated: false,
                }),
            );
        }
    }
}

/// Who authored the message a turn is opening on.
///
/// The three answers this graph can give, and it is the only party that can give
/// any of them: it composed the task, it runs the supervising side, and it owns
/// the delivery path a caller hands text to. A consumer reading the published
/// envelope has none of that.
///
/// The order is what makes it right. A delivery is checked first, because the
/// engine hands a note to the worker by *pushing it onto the transcript* — as the
/// first turn's opening message, as the next turn's, or in front of the
/// supervisor's own words — so a turn that carries one would otherwise read as
/// the task or as the supervisor's, which is exactly the confusion this field
/// exists to end. Only then is the opening turn the composed task and every later
/// one the supervisor's last instruction. Whether a delivery rides this turn is
/// the conversation's own record, never the instruction's text — see
/// [`crate::note::Deliveries`] for why the text is no evidence.
///
/// A **supervisor** turn opens on the worker's own last reply, which is none of
/// the three, so it is left absent rather than attributed: a consumer reads that
/// as unknown, and unknown is true. The record is consulted for worker turns
/// only, because those are the turns a delivery is handed into.
fn opening_origin(
    opened: &onejudge::TurnOpened<'_>,
    deliveries: &mut crate::note::Deliveries,
) -> Option<Origin> {
    if !matches!(party(opened.role), Party::Assistant) {
        return None;
    }
    if deliveries.carried_by_this_turn() {
        return Some(Origin::Delivered);
    }
    if opened.turn <= 1 {
        return Some(Origin::Task);
    }
    Some(Origin::Supervisor)
}

/// One party of the conversation, as this crate's own closed set.
///
/// Total, so there is no fallback that could put a party on the wire that is not
/// one — and a variant added upstream is a compile error here rather than an
/// event nobody can attribute. The unit test below holds each arm against
/// onejudge's own serialization, so the two spellings cannot drift.
fn party(role: onejudge::Role) -> Party {
    match role {
        onejudge::Role::Assistant => Party::Assistant,
        onejudge::Role::User => Party::User,
        onejudge::Role::System => Party::System,
    }
}

/// One turn's accounting, field for field with onejudge's own.
///
/// Spelled out rather than round-tripped through JSON so a field added upstream
/// is a compile error here rather than a figure silently dropped.
fn usage(usage: &onejudge::Usage) -> crate::event::Usage {
    let onejudge::Usage {
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
        cost_usd,
    } = *usage;
    crate::event::Usage {
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
        cost_usd,
    }
}

/// Settle or condemn a member whose engine answered.
///
/// `held` is why a paced conversation's hold ended it, when one did: the engine
/// then answers with a report that says only `stopped_early`, and what that
/// stop *was* is this crate's to say. A stop is the cancel it is, reported as a
/// cancel ends a conversation mid-turn; the run's quiescence is the member's own
/// settled outcome, never a failure, so a run whose foreground work succeeded
/// still exits 0.
fn finish(
    answer: Answer,
    emitter: &Emitter,
    scratch: &Path,
    notes: Option<&Path>,
    held: Option<Ended>,
    finished_reply: Option<String>,
    bar: Option<&crate::judge_only::BarFingerprint>,
) -> Outcome {
    match answer {
        Ok(summary) => {
            // Published before the verdict, not conditionally on it: which
            // subscription to restore is exactly what an operator needs, and a
            // chain records every candidate it stepped past whether or not a
            // later one ran.
            publish_attribution(emitter, summary.report.telemetry.as_ref());
            record_control(&summary.report, scratch, notes);
            match held.filter(|_| summary.report.stopped_early) {
                Some(Ended::Stopped) => died(
                    emitter,
                    Rule::ProviderFailure,
                    Cause::Cancelled,
                    "the conversation was stopped at its hold between turns",
                ),
                Some(Ended::Finished) => {
                    // The supervisor turn the finish let close is the
                    // transcript's last word, as the engine would have recorded
                    // it had it gone on — and not twice, should it ever do so.
                    let mut report = summary.report;
                    if let Some(reply) = finished_reply {
                        let message = onejudge::Message::user(reply);
                        if report.transcript.messages.last() != Some(&message) {
                            report.transcript.messages.push(message);
                        }
                    }
                    died(
                        emitter,
                        Rule::ProviderFailure,
                        Cause::Cancelled,
                        &crate::member::finished(
                            &serde_json::to_value(&report).unwrap_or(Value::Null),
                            scratch,
                        ),
                    )
                }
                Some(Ended::Quiescent) => {
                    // The report is onejudge's own, with the settle's reason in
                    // the field onejudge keeps for a conversation that ended
                    // without a completion decision — so an operator reading the
                    // artifact sees why the transcript stops where it does.
                    let mut report = summary.report;
                    report.settled_reason = Some(
                        "the run settled with only background members left, so this paced \
                         conversation ended at its hold rather than opening another turn"
                            .to_string(),
                    );
                    let document = serde_json::to_value(&report).unwrap_or(Value::Null);
                    settle_report(emitter, &document, true, scratch)
                }
                None => {
                    let completed = onejudge::cli::exit_code(&summary) == 0;
                    let document = serde_json::to_value(&summary.report).unwrap_or(Value::Null);
                    settle_report_judged(emitter, &document, completed, scratch, bar)
                }
            }
        }
        Err(failure) => {
            // The one place harness attribution for a *failed* run is reachable
            // at all: a run that produced no report used to reach a supervisor
            // with nothing said about which identity refused.
            publish_attribution(emitter, failure.telemetry.as_ref());
            // The stop files are the supervisor's authoritative cancellation
            // request. Do not infer it from the provider process's exit shape:
            // POSIX reports a signal while Windows job termination reports an
            // ordinary nonzero exit, and onejudge consequently classifies the
            // same operator action differently on the two platforms.
            if cancellation_requested(scratch) {
                return died(
                    emitter,
                    Rule::ProviderFailure,
                    Cause::Cancelled,
                    &failure.error.to_string(),
                );
            }
            // A producer's classification is read against the record oneharness
            // wrote beside it before it becomes the cause of a death — see
            // [`reconcile`].
            let cause = provider_cause(&failure);
            let detail = failure.error.to_string();
            match reconcile(cause, turn_record(failure.telemetry.as_ref())) {
                Reconciled::Completed(record) => carried(
                    emitter,
                    &format!(
                        "the provider classified this turn {}, but {record}, so the turn it \
                         describes is carried rather than published as a death — {detail}",
                        cause.as_str()
                    ),
                    failure.telemetry.as_ref(),
                    scratch,
                ),
                Reconciled::Disputed(record) => died(
                    emitter,
                    Rule::ProviderFailure,
                    cause,
                    &format!("{detail} — classified {}, while {record}", cause.as_str()),
                ),
                Reconciled::Unchallenged => died(emitter, Rule::ProviderFailure, cause, &detail),
            }
        }
    }
}

/// How a producer's classification stands against the harness record beside it.
///
/// A `member-died` is the one event a supervisor destroys finished work on, and
/// this crate publishes one on a *classification* — a single field a producer
/// filled in. oneharness writes the whole record for that turn next to it, and a
/// dispatch was lost to the two disagreeing: a node was killed on a
/// `rate_limit` while the record for the same turn read `status: ok`,
/// `exit_code: 0` and billed usage of twelve dollars. `crate::smoke` already
/// refuses a candidate whose record does not back the reason it names; this is
/// that same judgement, applied where it costs a node rather than a probe.
enum Reconciled {
    /// The record describes a turn that ran to completion and was billed, so
    /// there is no death to publish whatever the classification says. Carries
    /// the record's own words for the settle that replaces it.
    Completed(String),
    /// The record and the classification disagree some other way. The death is
    /// published with its cause unchanged — swallowing one would be the opposite
    /// mistake — and names the record too, so a reader sees the disagreement
    /// rather than only the verdict.
    Disputed(String),
    /// Nothing in the record contradicts the classification: it names the same
    /// failure, or there is no record to read. The death is published as it was
    /// classified.
    Unchallenged,
}

/// Judge one classification against the harness record for the same turn.
fn reconcile(cause: Cause, record: Option<&onejudge::CandidateAttempt>) -> Reconciled {
    let Some(record) = record else {
        return Reconciled::Unchallenged;
    };
    // oneharness's own status token for a candidate that ran to completion, and
    // the exit code of a process that did. Both, plus accounting that says the
    // provider was charged, is a turn somebody paid for and got.
    if record.status == "ok" && record.exit_code == Some(0) && billed(record) {
        return Reconciled::Completed(describe(record));
    }
    let named = record
        .failure_kind
        .as_deref()
        .map(onejudge::ProviderErrorKind::classify)
        .map(Cause::from);
    if named == Some(cause) {
        return Reconciled::Unchallenged;
    }
    Reconciled::Disputed(describe(record))
}

/// The harness record for the invocation a failure was classified on.
///
/// The last attribution that names any candidate is the invocation that failed —
/// telemetry is in invocation order — and within it the candidate that *ran* is
/// the turn, falling back to the last one attempted when a chain reached none.
fn turn_record(telemetry: Option<&onejudge::Telemetry>) -> Option<&onejudge::CandidateAttempt> {
    let attribution = telemetry?
        .attribution
        .iter()
        .rev()
        .find(|attribution| !attribution.candidates.is_empty())?;
    attribution
        .candidates
        .iter()
        .find(|candidate| candidate.ran)
        .or_else(|| attribution.candidates.last())
}

/// Whether this record's accounting says the provider billed real work.
///
/// Judged by oneharness's **own** predicate — the one its quota classifier and
/// its fallback chain share, and the one `crate::smoke` holds a candidate to —
/// rather than a second reading of it here. The mapping is spelled out field by
/// field so a signal added upstream is a compile error rather than a figure
/// silently dropped from the judgement.
fn billed(record: &onejudge::CandidateAttempt) -> bool {
    record.usage.as_ref().is_some_and(|usage| {
        let onejudge::Usage {
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            cost_usd,
        } = *usage;
        oneharness_core::domain::signals::Usage {
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            cost_usd,
        }
        .reports_billed_work()
    })
}

/// The record's own three facts, in the words a reader needs beside a
/// classification: what oneharness called the attempt, what the process exited,
/// and what it was billed.
fn describe(record: &onejudge::CandidateAttempt) -> String {
    let usage = record
        .usage
        .as_ref()
        .and_then(|usage| serde_json::to_string(usage).ok())
        .unwrap_or_else(|| "none".to_string());
    format!(
        "the harness's own record for that turn says status {}, exit code {}, usage {usage}",
        record.status,
        record
            .exit_code
            .map_or_else(|| "none".to_string(), |code| code.to_string()),
    )
}

/// Carry a turn the harness record says completed, instead of killing the member
/// over a classification that record contradicts.
///
/// A `member-settled` with `completed: false`, which `docs/contract.md` is
/// explicit is how a member that failed its task is distinguished from one that
/// died. The artifact is a real onejudge report, carrying the reconciliation in
/// onejudge's own `settled_reason` — the field that already exists for a run that
/// ended without a completion decision — and the telemetry the record was read
/// from, so an operator can see the turn that was paid for.
fn carried(
    emitter: &Emitter,
    why: &str,
    telemetry: Option<&onejudge::Telemetry>,
    scratch: &Path,
) -> Outcome {
    let mut report =
        onejudge::Report::new(onejudge::Transcript::default(), Vec::new(), None, false);
    report.settled_reason = Some(why.to_string());
    report.telemetry = telemetry.cloned();
    let document = serde_json::to_value(&report).unwrap_or(Value::Null);
    settle_report(emitter, &document, false, scratch)
}

/// Whether this member's run or the member itself was explicitly stopped.
fn cancellation_requested(scratch: &Path) -> bool {
    let Some(name) = scratch.file_name() else {
        return false;
    };
    let signals = signal_dir(scratch);
    signals.join("stop").exists()
        || signals
            .join(format!("{}.stop", name.to_string_lossy()))
            .exists()
}

/// Decide how a continuing run's member starts its agent side, publish it, and
/// answer the session that side's turns are threaded under.
///
/// A continued member names the recorded session in its onejudge config as
/// `agent_session:`; a member that starts fresh runs exactly as one with nothing
/// to continue does, under [`onejudge::agent_session_name`]. Naming it is the
/// last thing that could fail, so a config that cannot be rewritten is a fresh
/// start too, and the published event says so rather than claiming a
/// continuation the turn will not make.
fn continue_or_start_fresh(
    continuation: &crate::continuation::Continuation,
    launch: &JudgeLaunch,
    emitter: &Emitter,
    group: &crate::scratch::Group,
) -> String {
    let mut outcome = crate::continuation::decide(
        continuation,
        crate::continuation::Member {
            worktree: &launch.worktree,
            agent_config: &launch.agent_config,
        },
        group,
    );
    // llmlint: ignore-block[changed_behavior_has_e2e] the `Err` arm is the
    // member's own effective config, which this run wrote into its scratch
    // moments ago, becoming unreadable or unwritable — a host failure no graph
    // or request asks for, and no seam this crate sanctions fakes. What it
    // decides is the safe direction, a fresh start that says why; the reachable
    // half, a continued member whose config names the session, is
    // `tests/e2e/continues.rs`.
    if let Some(session) = outcome.session() {
        if let Err(why) = crate::continuation::name_agent_session(&launch.config, session) {
            outcome = crate::continuation::Outcome::Fresh {
                reason: format!(
                    "the earlier conversation could not be named in this member's config: {why}"
                ),
                context_tokens: outcome.context_tokens(),
            };
        }
    }
    // llmlint: ignore-end[changed_behavior_has_e2e]
    emitter.emit(
        EventKind::ConversationContinued,
        as_payload(&outcome.event(continuation)),
    );
    outcome.session().map_or_else(
        || onejudge::agent_session_name(&launch.session),
        str::to_string,
    )
}

/// Replace this member's provisional control record with what its report says.
///
/// This is the first moment the process learns whether the ask was honored at
/// all: onejudge reports `control` only on the finished run, so a member that
/// spent its whole life on a harness with no lever looked addressable until now.
/// The address is taken *from the report* rather than kept, because that is the
/// one that names oneharness's own store directory — and a `control: null` is the
/// contract's exit-3 case, carrying the reason `control_unavailable` gave.
fn record_control(report: &onejudge::Report, scratch: &Path, notes: Option<&Path>) {
    let turn = control_turn(
        report.control.as_ref(),
        report.control_unavailable.as_deref(),
        "this member's report named no controllable turn",
    );
    let supervisor = control_turn(
        report.supervisor_control.as_ref(),
        report.supervisor_control_unavailable.as_deref(),
        "this member's report named no controllable supervisor turn",
    );
    crate::control::write_parties(scratch, &turn, Some(&supervisor), notes);
}

/// One side's control, as its report block and its refusal state it.
fn control_turn(
    address: Option<&onejudge::ControlAddress>,
    unavailable: Option<&str>,
    unstated: &str,
) -> crate::control::Turn {
    match address {
        Some(address) => crate::control::Turn::Open {
            address: crate::control::Address {
                session: address.session.clone(),
                session_dir: Some(PathBuf::from(&address.session_dir)),
                cwd: PathBuf::from(&address.cwd),
            },
        },
        None => crate::control::Turn::Unavailable {
            reason: unavailable.unwrap_or(unstated).to_string(),
        },
    }
}

/// The classified cause of a failed run.
fn provider_cause(failure: &RunFailure) -> Cause {
    match &failure.error {
        onejudge::cli::CliError::Engine(error) => {
            error.kind().map_or(Cause::Unclassified, Cause::from)
        }
        // A config or IO failure named no provider kind, because no provider ran.
        _ => Cause::Unclassified,
    }
}

/// Publish what this member's telemetry attributes: every candidate its chains
/// stepped past, and the oneharness conversation each invocation wrote down.
///
/// A two-party member has one chain per side per turn, and onejudge's telemetry
/// keeps them apart — which is why `role` and `turn` are on both payloads.
/// Nothing like this was reachable while this hop was a subprocess: onejudge's
/// report carries no `fallback` block, so a two-party member published no
/// `fallback-advanced` at all and an operator had to read the identity out of a
/// harness's own history.
///
/// `attribution` is also the only place a *failed* run says either thing, which
/// is why both ride it. The sibling `telemetry.sessions` is not a substitute for
/// the session pointer: a `SessionLink` exists only where the harness exposed a
/// native continuation id, and the agent side of a claude-code dispatch exposes
/// none — so a member's own turns would be exactly the ones missing from it,
/// while `attribution` carries a history id for every one of them.
fn publish_attribution(emitter: &Emitter, telemetry: Option<&onejudge::Telemetry>) {
    let Some(telemetry) = telemetry else {
        return;
    };
    for attribution in &telemetry.attribution {
        for candidate in &attribution.fell_through {
            let advanced = FallbackAdvanced {
                domain: None,
                identity: candidate.harness.clone(),
                reason: candidate.reason.clone(),
                role: Some(Role::from(attribution.role)),
                turn: Some(u64::from(attribution.turn_index)),
                truncated: false,
            };
            emitter.emit(EventKind::FallbackAdvanced, as_payload(&advanced));
        }
    }
}

/// Stop a member a watchdog condemned, then report it.
///
/// The escalation this module's own documentation describes: ask, reap, and give
/// up on the thread rather than on the run. The reap is
/// [`crate::scratch::reap_after_cancel`], which is what leaves the ask a moment
/// to be answered.
fn condemn(
    rx: &mpsc::Receiver<Answer>,
    abort: &AtomicBool,
    emitter: &Emitter,
    rule: Rule,
    scratch: &Path,
) -> Outcome {
    abort.store(true, Ordering::SeqCst);
    let deadline = Instant::now() + TEARDOWN_GRACE;
    // llmlint: ignore-block[changed_behavior_has_e2e] [`crate::harness`]'s twin
    // of this line carries the reason: the wait is Windows-only and is asserted
    // at the platform seam.
    let mut reaped = crate::scratch::reap_after_cancel(scratch);
    // llmlint: ignore-end[changed_behavior_has_e2e]
    while Instant::now() < deadline {
        match rx.recv_timeout(TEARDOWN_POLL) {
            // The engine tore itself down and answered. What it says is evidence
            // — the chain it attempted above all — but the member is still dead
            // by the rule that condemned it, not settled by a report it only
            // produced because it was stopped.
            Ok(answer) => {
                let telemetry = match &answer {
                    Ok(summary) => summary.report.telemetry.clone(),
                    Err(failure) => failure.telemetry.clone(),
                };
                publish_attribution(emitter, telemetry.as_ref());
                return died(
                    emitter,
                    rule,
                    Cause::Cancelled,
                    &format!(
                        "the {} rule condemned this member; its engine tore down {reaped} \
                         process(es) and stopped",
                        rule.as_str()
                    ),
                );
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => reaped += crate::scratch::reap(scratch),
        }
    }
    died(
        emitter,
        rule,
        Cause::Cancelled,
        &format!(
            "the {} rule condemned this member; {reaped} process(es) were signalled and its \
             engine did not answer inside {}s, so the run gave up on it",
            rule.as_str(),
            TEARDOWN_GRACE.as_secs()
        ),
    )
}

/// Report a member that died, and say which rule found it and what caused it.
fn died(emitter: &Emitter, rule: Rule, cause: Cause, detail: &str) -> Outcome {
    let (detail, truncated) = bound_text(detail.trim());
    let payload = MemberDied {
        domain: None,
        rule: rule.as_str().to_string(),
        cause,
        detail,
        truncated,
        // A member this process ran in-library was never a process of its own, so
        // it has none of the three facts one leaves behind.
        exit_code: None,
        disposition: None,
        stderr_tail: None,
        // A two-party member's chains are per side and per turn, and each
        // candidate they step past is a `fallback-advanced` of its own; the
        // aggregate is a single-sided chain's — see `crate::harness`.
        candidates: Vec::new(),
    };
    emitter.emit(EventKind::MemberDied, as_payload(&payload));
    Outcome::Died(Death { rule, payload })
}

/// Milliseconds since the member started, as the watchdogs count them.
fn elapsed_millis(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::json;

    use super::*;
    use crate::event::{Envelope, MAX_PAYLOAD_TEXT_BYTES};
    use onejudge::StreamEvent;

    /// The instruction a journey writes to ask for the between-turns hold,
    /// naming `gate`.
    #[cfg(feature = "test-doubles")]
    fn asking_for(gate: &Path) -> String {
        format!(
            "fake:should-fail {HOLD_BETWEEN_TURNS}{} do the work",
            gate.display()
        )
    }

    /// The gate a journey really names is accepted, and both paths the fixture
    /// touches come back derived from it.
    ///
    /// The accepted shape is what every run of
    /// `note::a_note_offered_between_turns_is_held_for_the_next_one_and_arrives_carrying_its_role`
    /// drives end to end: a file in the workspace that journey has already made.
    /// What is pinned here is the pair, because the `.entered` sibling used to be
    /// rebuilt where it was written and is now derived once, beside the gate.
    #[cfg(feature = "test-doubles")]
    #[test]
    fn the_gate_a_journey_names_is_accepted_with_the_sibling_derived_beside_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let gate = dir.path().join("between-turns");

        let parsed = FixtureGate::parse(&asking_for(&gate), HOLD_BETWEEN_TURNS)
            .expect("a gate a journey really names");

        assert_eq!(parsed.gate, gate, "the gate is not the file the task named");
        assert_eq!(
            parsed.entered,
            dir.path().join("between-turns.entered"),
            "the sibling is not beside the gate"
        );
        // The marker is cut at whitespace, so the prose after it is not part of
        // the path — the failure that would put " do the work" in a file name.
        assert!(
            !parsed.gate.to_string_lossy().contains(' '),
            "the gate swallowed the prose after it: {parsed:?}"
        );
    }

    /// A task naming no gate asks for no hold, which is every ordinary run.
    #[cfg(feature = "test-doubles")]
    #[test]
    fn a_task_that_asks_for_no_hold_names_no_gate() {
        assert_eq!(
            FixtureGate::parse("fake:complete-now: ordinary work", HOLD_BETWEEN_TURNS),
            None
        );
    }

    /// Each path this refuses, refused — and refused as *no hold* rather than as
    /// a failure, because a fixture that failed runs over prose would break the
    /// suite it exists to serve.
    ///
    /// A path assembled from text is text until something checks it, and every
    /// case here is one this fixture would otherwise have written a file beside:
    /// a relative gate resolves against the hosting process's directory rather
    /// than the journey's workspace, and a `..` component walks out of it.
    #[cfg(feature = "test-doubles")]
    #[test]
    fn a_gate_this_fixture_will_not_write_beside_is_refused_as_no_hold() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir
            .path()
            .ancestors()
            .last()
            .expect("every path has a root")
            .to_path_buf();

        for (why, gate) in [
            // Relative: this runs on a thread of a process whose directory is
            // deliberately not the journey's, so it would resolve elsewhere.
            ("a relative path", PathBuf::from("between-turns")),
            (
                "a parent-directory component",
                dir.path().join("..").join("between-turns"),
            ),
            // A root has no file name, so there is no sibling to write beside it.
            ("no file name", root),
            (
                "a parent that does not exist",
                dir.path().join("absent").join("between-turns"),
            ),
        ] {
            assert_eq!(
                FixtureGate::parse(&asking_for(&gate), HOLD_BETWEEN_TURNS),
                None,
                "{why} was accepted as a gate: {}",
                gate.display()
            );
        }
    }

    /// A sink a test can read its own events back out of.
    #[derive(Clone, Default)]
    struct Recorder(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Recorder {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("recorder").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Recorder {
        fn events(&self) -> Vec<Envelope> {
            let raw = self.0.lock().expect("recorder").clone();
            String::from_utf8(raw)
                .expect("utf-8")
                .lines()
                .map(|line| serde_json::from_str(line).expect("an envelope"))
                .collect()
        }
    }

    fn recorded() -> (Emitter, Recorder) {
        let recorder = Recorder::default();
        (Emitter::new("s", Box::new(recorder.clone())), recorder)
    }

    /// One workspace holding an effective onejudge config the member can run.
    fn workspace(body: &str) -> (tempfile::TempDir, JudgeLaunch) {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = dir.path().join(crate::invoke::ONEJUDGE_CONFIG_FILE);
        std::fs::write(&config, body).expect("config");
        let launch = JudgeLaunch {
            config,
            task: "do the thing".to_string(),
            worktree: dir.path().to_path_buf(),
            agent_config: dir.path().join(crate::invoke::AGENT_CONFIG_FILE),
            session: "run-1-worker".to_string(),
            pace: None,
            judge_only: None,
            continuation: None,
        };
        (dir, launch)
    }

    const EFFECTIVE: &str = concat!(
        "provider:\n  kind: oneharness\n  bin: oneharness\n  stream: true\n",
        "system_prompt: preamble\n",
        "user:\n  persona: lead\n  done_when: done\n  max_turns: 4\n",
    );

    /// The conversation is anchored to the member's own worktree by *name*.
    ///
    /// This is what replaces changing directory: the directory onejudge takes
    /// from the conversation is the one it puts on the agent side's
    /// `oneharness run --cwd`, so it is where the member's harness really works.
    /// What no longer rides it is the agent side's config — see the provider's `worker_config`.
    #[test]
    fn a_member_s_conversation_is_anchored_to_its_own_worktree() {
        let (dir, launch) = workspace(EFFECTIVE);
        let plan = plan(&launch).expect("a plan");
        assert_eq!(
            plan.conversation.skill.dir,
            dir.path().display().to_string(),
            "a member that did not name its worktree would inherit the process's own"
        );
        // The run's task reaches the conversation, and the config's own settings
        // survive resolution.
        assert_eq!(plan.conversation.input, "do the thing");
        assert_eq!(plan.done_when.as_deref(), Some("done"));
    }

    /// A config that names its own skill directory keeps it: that is onejudge's
    /// own meaning for the field, and overriding it would run the harness
    /// somewhere its author did not ask for.
    #[test]
    fn a_config_that_names_a_skill_directory_keeps_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let skill = dir.path().join("skills").join("greeter");
        std::fs::create_dir_all(&skill).expect("skill dir");
        std::fs::write(skill.join("SKILL.md"), "Greet warmly.\n").expect("skill");
        let (_held, mut launch) = workspace(&format!("{EFFECTIVE}skill: skills/greeter\n"));
        // The config is rebased against its own directory, as `onejudge run` does,
        // so move it beside the skill.
        let config = dir.path().join(crate::invoke::ONEJUDGE_CONFIG_FILE);
        std::fs::copy(&launch.config, &config).expect("copy");
        launch.config = config;
        launch.worktree = dir.path().to_path_buf();

        let plan = plan(&launch).expect("a plan");
        // Compared as a *path*, not as a string: the claim is that the plan names
        // *this* directory, and canonicalizing both says so while still failing
        // if the plan names one that does not exist at all.
        assert_eq!(
            std::fs::canonicalize(&plan.conversation.skill.dir)
                .expect("the plan named a directory that is not there"),
            std::fs::canonicalize(&skill).expect("the skill directory"),
        );
        // The config's own preamble first, then the skill's body — onejudge's
        // composition, carried through untouched.
        assert_eq!(
            plan.conversation.skill.instructions,
            "preamble\n\nGreet warmly."
        );
    }

    /// A `skill:` that names its own root is loaded from there, whatever directory
    /// the effective config naming it sits in.
    ///
    /// That directory is a real temporary one because only a base carrying a drive
    /// prefix is one a `join` could re-root `/graphs/api` under. onejudge's refusal
    /// is what names the path back, since a skill directory at the filesystem root
    /// is one no run can read; the relative half of the rule is
    /// [`a_config_that_names_a_skill_directory_keeps_it`].
    #[test]
    fn a_skill_that_names_its_own_root_is_not_re_rooted_under_the_config() {
        let (_dir, launch) = workspace(&format!("{EFFECTIVE}skill: /graphs/api\n"));
        let err = plan(&launch).unwrap_err();
        assert!(err.contains("skill `/graphs/api`"), "{err}");
    }

    /// A config this build cannot resolve is a member that never started, named
    /// as that rather than launched into a run nothing can drive.
    #[test]
    fn a_config_that_cannot_resolve_refuses_before_anything_runs() {
        let (_dir, missing) = workspace(EFFECTIVE);
        let mut absent = missing.clone();
        absent.config = absent.config.with_file_name("nowhere.yaml");
        assert!(plan(&absent).unwrap_err().contains("cannot read"));

        let (_dir, malformed) = workspace("provider: [not, a, mapping]\n");
        assert!(!plan(&malformed).unwrap_err().is_empty());

        let (_dir, mut taskless) = workspace(EFFECTIVE);
        taskless.task = String::new();
        assert!(plan(&taskless).unwrap_err().contains("no task"));

        // And the refusal reaches the stream as a death, not as a settle.
        let (emitter, recorder) = recorded();
        let outcome = run(&absent, &emitter, Bounds::default(), _dir.path());
        assert!(matches!(outcome, Outcome::Unstartable(_)), "{outcome:?}");
        let kinds: Vec<_> = recorder
            .events()
            .into_iter()
            .map(|event| event.kind)
            .collect();
        assert_eq!(kinds, vec![EventKind::MemberDied]);
    }

    fn call() -> onejudge::ToolEvent {
        onejudge::ToolEvent {
            kind: "tool_call".into(),
            name: Some("bash".into()),
            input: Some(json!({"command": "just check", "n": 3})),
            output: None,
            index: 0,
            tool_call_id: Some("t1".into()),
        }
    }

    /// The worker's own reasoning and words reach the stream live, as
    /// `turn-activity` under their own kinds, while a tool event the engine hands
    /// over twice — as `Tool` and again as `Action` — is published once, and a
    /// judge's own tool event, which `turn-activity` could only misattribute to
    /// the worker, not at all.
    #[test]
    fn a_workers_words_are_relayed_as_themselves_and_a_tool_only_once() {
        let (emitter, recorder) = recorded();
        let said = onejudge::ActionEvent {
            kind: "message".into(),
            name: None,
            input: None,
            output: Some("Running the gate first.".into()),
            index: 0,
            tool_call_id: None,
            started_at: None,
            finished_at: None,
            duration_ms: None,
            status: None,
            timing_source: None,
            category: None,
            chars: None,
        };
        let reasoned = onejudge::ActionEvent {
            kind: "reasoning".into(),
            output: Some("The gate is the quickest proof.".into()),
            index: 1,
            ..said.clone()
        };
        let called = onejudge::ActionEvent {
            kind: "tool_call".into(),
            name: Some("bash".into()),
            input: Some(json!({"command": "just check"})),
            output: None,
            index: 2,
            tool_call_id: Some("t1".into()),
            ..said.clone()
        };
        let tool = call();
        let mut deliveries = crate::note::Deliveries::of(None);
        for observation in [
            Observation::Action(onejudge::TurnAction {
                turn: 1,
                event: &reasoned,
            }),
            Observation::Action(onejudge::TurnAction {
                turn: 1,
                event: &said,
            }),
            Observation::Tool(StreamEvent {
                turn: 1,
                event: &tool,
            }),
            Observation::Action(onejudge::TurnAction {
                turn: 1,
                event: &called,
            }),
            Observation::JudgeTool(onejudge::JudgeTool {
                turn: 1,
                judge: "reviewer",
                event: &tool,
            }),
        ] {
            ingest(&observation, &emitter, &mut deliveries);
        }

        let events = recorder.events();
        assert!(
            events
                .iter()
                .all(|event| event.kind == EventKind::TurnActivity),
            "{events:?}"
        );
        let kinds: Vec<_> = events
            .iter()
            .map(|event| event.payload["kind"].clone())
            .collect();
        assert_eq!(
            kinds,
            vec![json!("reasoning"), json!("message"), json!("tool_call")],
            "{events:?}"
        );
        for words in &events[..2] {
            assert_eq!(words.payload["name"], Value::Null);
            assert_eq!(words.payload["detail"], json!(""));
            assert!(!words.payload.contains_key("tool_call_id"), "{words:?}");
        }
        assert_eq!(
            events[1].payload["output"],
            json!("Running the gate first.")
        );
        assert_eq!(events[2].payload["name"], json!("bash"));
    }

    /// The whole of a turn reaches the stream: its opening and what it was asked,
    /// each tool call, the party's own reply, and the turn's own cost and bounds.
    ///
    /// Every one of these is an observation this crate already received and threw
    /// away one line into `ingest`, which is why a view built on the journal could
    /// not show what the agent did or what it said.
    #[test]
    fn a_whole_turn_reaches_the_stream_as_it_happens() {
        let (emitter, recorder) = recorded();
        let call = call();
        let usage = onejudge::Usage {
            input_tokens: Some(900),
            output_tokens: Some(120),
            cache_read_tokens: None,
            cache_write_tokens: None,
            cost_usd: Some(0.42),
        };
        for observation in [
            Observation::TurnOpened(onejudge::TurnOpened {
                turn: 1,
                role: onejudge::Role::Assistant,
                instruction: "write the thing",
                started_at: "2026-08-21T09:15:02.847Z".into(),
            }),
            Observation::Tool(StreamEvent {
                turn: 1,
                event: &call,
            }),
            Observation::Message(onejudge::TurnMessage {
                turn: 1,
                role: onejudge::Role::Assistant,
                text: "done",
            }),
            Observation::TurnClosed(onejudge::TurnClosed {
                turn: 1,
                role: onejudge::Role::Assistant,
                usage: Some(&usage),
                started_at: "2026-08-21T09:15:02.847Z".into(),
                finished_at: "2026-08-21T09:16:11.002Z".into(),
                harness: None,
                model: None,
            }),
        ] {
            ingest(
                &observation,
                &emitter,
                &mut crate::note::Deliveries::of(None),
            );
        }

        let events = recorder.events();
        let kinds: Vec<_> = events.iter().map(|event| event.kind.clone()).collect();
        assert_eq!(
            kinds,
            vec![
                EventKind::TurnStarted,
                EventKind::TurnActivity,
                EventKind::TurnMessage,
                EventKind::TurnCompleted,
            ]
        );
        assert_eq!(events[0].payload["turn"], json!(1));
        assert_eq!(events[0].payload["role"], json!("assistant"));
        assert_eq!(events[0].payload["instruction"], json!("write the thing"));
        assert_eq!(
            events[0].payload["started_at"],
            json!("2026-08-21T09:15:02.847Z")
        );
        assert_eq!(events[1].payload["name"], json!("bash"));
        assert_eq!(events[1].payload["kind"], json!("tool_call"));
        assert_eq!(events[1].payload["detail"], json!("just check"));
        assert_eq!(events[1].payload["tool_call_id"], json!("t1"));
        assert_eq!(events[2].payload["text"], json!("done"));
        assert_eq!(events[2].payload["role"], json!("assistant"));
        // This one turn's cost, on this one turn — not a run total served once at
        // the end, which is what a journal carried before.
        assert_eq!(
            events[3].payload["usage"],
            json!({"input_tokens": 900, "output_tokens": 120, "cost_usd": 0.42})
        );
        assert_eq!(
            events[3].payload["finished_at"],
            json!("2026-08-21T09:16:11.002Z")
        );
    }

    /// Every party this crate publishes keeps onejudge's own spelling for it, so
    /// the total mapping above cannot drift from the engine it converts.
    #[test]
    fn every_party_keeps_the_spelling_the_engine_gives_it() {
        for role in [
            onejudge::Role::Assistant,
            onejudge::Role::User,
            onejudge::Role::System,
        ] {
            assert_eq!(
                serde_json::to_value(role).expect("serializes"),
                json!(party(role).as_str()),
                "onejudge renamed {role:?}"
            );
        }
    }

    /// A supervisor turn that reported no usage closes with an empty object, not
    /// with zeroes: a turn nobody accounted for is a different fact from one that
    /// cost nothing.
    #[test]
    fn a_turn_whose_provider_reported_nothing_publishes_no_figures_at_all() {
        let (emitter, recorder) = recorded();
        ingest(
            &Observation::TurnClosed(onejudge::TurnClosed {
                turn: 2,
                role: onejudge::Role::User,
                usage: None,
                started_at: "2026-08-21T09:16:11.002Z".into(),
                finished_at: "2026-08-21T09:16:12.500Z".into(),
                harness: None,
                model: None,
            }),
            &emitter,
            &mut crate::note::Deliveries::of(None),
        );
        let events = recorder.events();
        assert_eq!(events[0].payload["role"], json!("user"));
        assert_eq!(events[0].payload["usage"], json!({}));
    }

    /// A `tool_result` names no tool because it answers one already named, and it
    /// is published all the same — carrying the observation and the identity of
    /// the call it answers.
    #[test]
    fn an_observation_reaches_the_stream_with_the_identity_of_the_call_it_answers() {
        let (emitter, recorder) = recorded();
        let result = onejudge::ToolEvent {
            kind: "tool_result".into(),
            name: None,
            input: None,
            output: Some("2 passed; 0 failed".into()),
            index: 1,
            tool_call_id: Some("t1".into()),
        };
        ingest(
            &Observation::Tool(StreamEvent {
                turn: 1,
                event: &result,
            }),
            &emitter,
            &mut crate::note::Deliveries::of(None),
        );
        let events = recorder.events();
        assert_eq!(events.len(), 1, "the observation was discarded: {events:?}");
        assert_eq!(events[0].payload["kind"], json!("tool_result"));
        assert_eq!(events[0].payload["name"], Value::Null);
        assert_eq!(events[0].payload["output"], json!("2 passed; 0 failed"));
        assert_eq!(events[0].payload["tool_call_id"], json!("t1"));
        assert_eq!(events[0].payload["index"], json!(1));
        assert_eq!(events[0].payload["detail"], json!(""));
    }

    /// The three long fields are bounded from the end each is read from, at this
    /// crate's one published payload bound and each saying whether it was cut:
    /// the instruction a turn answers and the party's own reply keep their
    /// opening, an observation keeps its tail.
    ///
    /// Every text here is multi-byte behind an odd-length ASCII opening, so the
    /// bound lands *inside* a character and the two head-keeping sites have to
    /// walk back to the previous boundary. That is the case a naive slice panics
    /// on, and each site owns its own trim — so each is driven here rather than
    /// one shared helper being trusted for all three.
    #[test]
    fn each_live_text_is_bounded_from_the_end_it_is_read_from() {
        let (emitter, recorder) = recorded();
        // `é` is two bytes and `the plan is` is eleven, so every character
        // boundary past the opening is odd and the even bound falls between two.
        let long = format!("the plan is{}", "é".repeat(MAX_PAYLOAD_TEXT_BYTES));
        let asked = format!("write the thing{}", "é".repeat(MAX_PAYLOAD_TEXT_BYTES));
        let result = onejudge::ToolEvent {
            kind: "tool_result".into(),
            name: None,
            input: None,
            output: Some(format!(
                "{}the test suite failed",
                "é".repeat(MAX_PAYLOAD_TEXT_BYTES)
            )),
            index: 1,
            tool_call_id: None,
        };
        ingest(
            &Observation::TurnOpened(onejudge::TurnOpened {
                turn: 1,
                role: onejudge::Role::Assistant,
                instruction: &asked,
                started_at: "2026-08-21T09:15:02.847Z".into(),
            }),
            &emitter,
            &mut crate::note::Deliveries::of(None),
        );
        ingest(
            &Observation::Message(onejudge::TurnMessage {
                turn: 1,
                role: onejudge::Role::Assistant,
                text: &long,
            }),
            &emitter,
            &mut crate::note::Deliveries::of(None),
        );
        ingest(
            &Observation::Tool(StreamEvent {
                turn: 1,
                event: &result,
            }),
            &emitter,
            &mut crate::note::Deliveries::of(None),
        );

        let events = recorder.events();
        let instruction = events[0].payload["instruction"]
            .as_str()
            .expect("an instruction");
        assert!(instruction.starts_with("write the thing"), "{instruction}");
        assert!(
            instruction.len() < MAX_PAYLOAD_TEXT_BYTES,
            "the cut did not walk back to a boundary: {}",
            instruction.len()
        );
        assert_eq!(events[0].payload["instruction_truncated"], json!(true));

        let text = events[1].payload["text"].as_str().expect("a reply");
        assert!(text.starts_with("the plan is"), "{text}");
        assert!(
            text.len() < MAX_PAYLOAD_TEXT_BYTES,
            "the cut did not walk back to a boundary: {}",
            text.len()
        );
        assert_eq!(events[1].payload["truncated"], json!(true));

        let output = events[2].payload["output"]
            .as_str()
            .expect("an observation");
        assert!(output.ends_with("the test suite failed"), "{output}");
        assert!(output.len() <= MAX_PAYLOAD_TEXT_BYTES);
        assert_eq!(events[2].payload["output_truncated"], json!(true));
    }

    /// A text that stops exactly on the bound is served whole and says it was not
    /// cut — the boundary either side of the head-trim's walk-back.
    #[test]
    fn a_text_that_ends_on_the_bound_is_not_reported_as_cut() {
        let (emitter, recorder) = recorded();
        let exact = "é".repeat(MAX_PAYLOAD_TEXT_BYTES / 2);
        assert_eq!(exact.len(), MAX_PAYLOAD_TEXT_BYTES);
        ingest(
            &Observation::Message(onejudge::TurnMessage {
                turn: 1,
                role: onejudge::Role::Assistant,
                text: &exact,
            }),
            &emitter,
            &mut crate::note::Deliveries::of(None),
        );

        let events = recorder.events();
        assert_eq!(events[0].payload["text"], json!(exact));
        assert_eq!(
            events[0].payload.get("truncated"),
            None,
            "an uncut reply claimed a cut: {:?}",
            events[0].payload
        );
    }

    /// Every candidate each side stepped past is published, carrying the side and
    /// the turn onejudge attributed it to — which is what a two-party member could
    /// not say at all while this hop was a subprocess.
    #[test]
    fn every_candidate_a_side_stepped_past_is_published_with_its_side_and_turn() {
        let telemetry: onejudge::Telemetry = serde_json::from_value(json!({
            "wall_ms": 10, "orchestration_ms": 1,
            "agent": {}, "judge": {}, "sessions": [],
            "attribution": [
                {"role": "agent", "turn_index": 1, "ran": "codex",
                 "fell_through": [{"harness": "claude-code", "reason": "quota"}],
                 "candidates": []},
                {"role": "judge", "turn_index": 2, "ran": "claude-code",
                 "fell_through": [], "candidates": []},
            ],
        }))
        .expect("telemetry");

        let (emitter, recorder) = recorded();
        publish_attribution(&emitter, Some(&telemetry));
        let events = recorder.events();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].kind, EventKind::FallbackAdvanced);
        assert_eq!(events[0].payload["identity"], json!("claude-code"));
        assert_eq!(events[0].payload["reason"], json!("quota"));
        assert_eq!(events[0].payload["role"], json!("agent"));
        assert_eq!(events[0].payload["turn"], json!(1));

        // A run with no telemetry publishes nothing rather than an invented chain.
        let (quiet, unwritten) = recorded();
        publish_attribution(&quiet, None);
        assert!(unwritten.events().is_empty());
    }

    /// A failure onejudge classified reaches the wire as that class; one it could
    /// not classify says so rather than borrowing a class it does not have.
    #[test]
    fn a_failure_is_classified_by_onejudge_or_named_unclassified() {
        let classified = RunFailure {
            error: onejudge::cli::CliError::Engine(onejudge::Error::provider_classified(
                "respond",
                "the subscription is exhausted",
                onejudge::ProviderErrorKind::Quota,
            )),
            telemetry: None,
            processes: Vec::new(),
            judge_decisions: Vec::new(),
            sealed_report: None,
        };
        assert_eq!(provider_cause(&classified), Cause::Quota);

        let bare = RunFailure {
            error: onejudge::cli::CliError::Engine(onejudge::Error::provider("respond", "boom")),
            telemetry: None,
            processes: Vec::new(),
            judge_decisions: Vec::new(),
            sealed_report: None,
        };
        assert_eq!(provider_cause(&bare), Cause::Unclassified);

        // A config failure names no provider kind, because no provider ran.
        let config = RunFailure {
            error: onejudge::cli::CliError::Config("no task".into()),
            telemetry: None,
            processes: Vec::new(),
            judge_decisions: Vec::new(),
            sealed_report: None,
        };
        assert_eq!(provider_cause(&config), Cause::Unclassified);
    }

    /// One failed run, classified `kind`, carrying the harness record `candidate`
    /// as the telemetry of its single invocation.
    ///
    /// Built from onejudge's own JSON so the shape a real dispatch carries is the
    /// shape under test: telemetry reaches this crate as a deserialized
    /// [`onejudge::Telemetry`], and a literal assembled field by field could
    /// disagree with what the wire really holds.
    fn failed_run(kind: onejudge::ProviderErrorKind, candidate: Value) -> Answer {
        Err(Box::new(RunFailure {
            error: onejudge::cli::CliError::Engine(onejudge::Error::provider_classified(
                "respond",
                "the provider said the call was rate limited",
                kind,
            )),
            telemetry: serde_json::from_value(json!({
                "wall_ms": 1, "orchestration_ms": 0, "agent": {}, "judge": {}, "sessions": [],
                "attribution": [{"role": "agent", "turn_index": 1, "ran": "claude-code",
                                 "fell_through": [], "candidates": [candidate]}],
            }))
            .expect("telemetry"),
            processes: Vec::new(),
            judge_decisions: Vec::new(),
            sealed_report: None,
        }))
    }

    /// The record oneharness writes for a turn that ran to completion and was
    /// billed — the exact shape a dispatch was killed over.
    fn a_completed_billed_turn() -> Value {
        json!({
            "harness": "claude-code", "harness_id": "claude-code", "status": "ok",
            "available": true, "ran": true, "exit_code": 0, "duration_ms": 812_004,
            "usage": {"input_tokens": 41_233, "output_tokens": 9_812, "cost_usd": 12.11},
        })
    }

    /// A `rate_limit` classification is **not** published as a death when the
    /// harness's own record for that turn says it completed and was billed.
    ///
    /// The loss this exists for: a node settled `failed (task-failed)` on a
    /// `member-died` carrying `{"cause":"rate_limit"}` while the record beside it
    /// read `status: ok`, `exit_code: 0` and $12.11 of billed usage. One field was
    /// trusted over the whole record next to it, and two finished dispatches were
    /// destroyed. Driven through the real `finish`, on the record's real shape.
    #[test]
    fn a_classification_the_harness_record_contradicts_is_not_published_as_a_death() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (emitter, recorder) = recorded();

        let outcome = finish(
            failed_run(
                onejudge::ProviderErrorKind::RateLimit,
                a_completed_billed_turn(),
            ),
            &emitter,
            dir.path(),
            None,
            None,
            None,
            None,
        );

        assert_eq!(
            outcome,
            Outcome::Incomplete,
            "a turn the record says completed killed its member"
        );
        let kinds: Vec<_> = recorder
            .events()
            .into_iter()
            .map(|event| event.kind)
            .collect();
        assert!(
            !kinds.iter().any(|kind| *kind == EventKind::MemberDied),
            "a member died over a classification its own record contradicts: {kinds:?}"
        );
        assert!(
            kinds.iter().any(|kind| *kind == EventKind::MemberSettled),
            "{kinds:?}"
        );
        // The turn the record describes is carried, and what it was carried over
        // is on the artifact rather than left for nobody to find.
        let stored = std::fs::read_to_string(dir.path().join(crate::member::REPORT_FILE))
            .expect("the settle stored its report");
        let report: Value = serde_json::from_str(&stored).expect("a report");
        let settled = report["settled_reason"].as_str().expect("a settle reason");
        assert!(settled.contains("rate_limit"), "{settled}");
        assert!(settled.contains("status ok"), "{settled}");
        assert!(settled.contains("exit code 0"), "{settled}");
        assert!(settled.contains("12.11"), "{settled}");
    }

    /// A classification the record disagrees with some *other* way still kills
    /// the member — swallowing it would be the opposite mistake — but what is
    /// published names both, so a reader sees the disagreement rather than only
    /// the verdict.
    #[test]
    fn a_disagreement_that_is_not_a_completed_turn_names_the_record_beside_the_cause() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (emitter, recorder) = recorded();

        let outcome = finish(
            failed_run(
                onejudge::ProviderErrorKind::RateLimit,
                // Neither a completed billed turn nor a record that backs the
                // reason: oneharness called it `auth`, having spent nothing.
                json!({
                    "harness": "claude-code", "harness_id": "claude-code", "status": "nonzero",
                    "available": true, "ran": true, "exit_code": 2, "failure_kind": "auth",
                }),
            ),
            &emitter,
            dir.path(),
            None,
            None,
            None,
            None,
        );

        let Outcome::Died(death) = outcome else {
            panic!("a disputed classification did not kill its member: {outcome:?}");
        };
        // The cause is the classification, unchanged.
        assert_eq!(death.payload.cause, Cause::RateLimit);
        let detail = &death.payload.detail;
        assert!(detail.contains("rate_limit"), "{detail}");
        assert!(detail.contains("status nonzero"), "{detail}");
        assert!(detail.contains("exit code 2"), "{detail}");
        assert!(detail.contains("usage none"), "{detail}");
        assert_eq!(
            recorder
                .events()
                .into_iter()
                .filter(|event| event.kind == EventKind::MemberDied)
                .count(),
            1
        );
    }

    /// A genuine provider death still publishes its cause and its own words
    /// untouched: the reconciliation refuses a classification the record
    /// contradicts, and swallows nothing else.
    ///
    /// The record here is the one `crate::smoke` refuses to excuse — a rate limit
    /// *after* billed work, which is why it carries usage and still is not a
    /// completed turn: `status: nonzero`, and the process exited 1.
    #[test]
    fn a_provider_death_its_record_backs_is_published_unchanged() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (emitter, recorder) = recorded();

        let outcome = finish(
            failed_run(
                onejudge::ProviderErrorKind::RateLimit,
                json!({
                    "harness": "claude-code", "harness_id": "claude-code", "status": "nonzero",
                    "available": true, "ran": true, "exit_code": 1,
                    "failure_kind": "rate_limit", "failure_kind_source": "stderr",
                    "usage": {"input_tokens": 900, "cost_usd": 0.42},
                }),
            ),
            &emitter,
            dir.path(),
            None,
            None,
            None,
            None,
        );

        let Outcome::Died(death) = outcome else {
            panic!("a real provider death was swallowed: {outcome:?}");
        };
        assert_eq!(death.rule, Rule::ProviderFailure);
        assert_eq!(death.payload.cause, Cause::RateLimit);
        assert_eq!(
            death.payload.detail,
            "run failed: provider error (respond): the provider said the call was rate limited",
            "a death its record backs was rewritten"
        );
        assert!(recorder
            .events()
            .into_iter()
            .any(|event| event.kind == EventKind::MemberDied));
    }

    /// A failure with no harness record at all is published as it was classified:
    /// there is nothing beside it to reconcile against, and inventing a doubt
    /// would be the reconciliation deciding what it cannot see.
    #[test]
    fn a_failure_carrying_no_harness_record_is_published_as_classified() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (emitter, _recorder) = recorded();
        let outcome = finish(
            Err(Box::new(RunFailure {
                error: onejudge::cli::CliError::Config("no task".into()),
                telemetry: None,
                processes: Vec::new(),
                judge_decisions: Vec::new(),
                sealed_report: None,
            })),
            &emitter,
            dir.path(),
            None,
            None,
            None,
            None,
        );
        let Outcome::Died(death) = outcome else {
            panic!("a recordless failure settled: {outcome:?}");
        };
        assert_eq!(death.payload.cause, Cause::Unclassified);
        assert_eq!(death.payload.detail, "config error: no task");
    }

    /// A member whose engine thread **panics** fails that member and leaves the
    /// process it shares with every other one running.
    ///
    /// Driven through the real supervision loop with a real panicking thread —
    /// the panic drops the sender, which is what the loop reads as an engine that
    /// ended without answering. Nothing here stands in for the loop; what is
    /// substituted is the engine, because no config can make onejudge panic on
    /// demand and the containment being proven is this crate's. The twin of
    /// `crate::harness::tests::a_panicking_engine_kills_its_own_member_and_not_the_process`,
    /// because since that conversion both member kinds run their engine on a
    /// thread of this one process and a panic in either is contained the same way.
    #[test]
    fn a_panicking_engine_kills_its_own_member_and_not_the_process() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (emitter, recorder) = recorded();
        let (tx, rx) = mpsc::channel::<Answer>();
        let panicked = std::thread::spawn(move || {
            let _tx = tx;
            panic!("the engine came apart mid-turn");
        });
        assert!(panicked.join().is_err(), "the engine thread did not panic");

        let started = Instant::now();
        let outcome = supervise(
            &rx,
            &Arc::new(AtomicBool::new(false)),
            &emitter,
            Bounds::default(),
            dir.path(),
            started,
            &Arc::new(AtomicU64::new(0)),
            None,
            &HoldState::new("write the thing"),
            Heartbeat::start(dir.path(), started, "write the thing"),
            None,
        );
        let Outcome::Died(death) = outcome else {
            panic!("a panicking engine did not kill its member: {outcome:?}");
        };
        assert_eq!(death.rule, Rule::ProviderFailure);
        assert_eq!(death.payload.cause, Cause::Unclassified);
        assert!(
            death.payload.detail.contains("without answering"),
            "{death:?}"
        );
        // None of the three a child process leaves behind: this member was not one.
        assert!(death.payload.exit_code.is_none());
        assert!(death.payload.disposition.is_none());
        assert!(death.payload.stderr_tail.is_none());

        let kinds: Vec<_> = recorder
            .events()
            .into_iter()
            .map(|event| event.kind)
            .collect();
        assert_eq!(kinds, vec![EventKind::MemberDied]);
    }

    /// A condemned member whose engine never answers is reported dead anyway, and
    /// the run is not left waiting on it.
    ///
    /// The rule that condemned it is what the death carries — not the report the
    /// engine might still produce — and the detail says how many processes were
    /// signalled, which is the evidence an operator reads.
    #[test]
    fn a_condemned_member_whose_engine_never_answers_is_still_reported_dead() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (emitter, recorder) = recorded();
        let abort = AtomicBool::new(false);
        // A sender that is dropped immediately: the engine is gone without an
        // answer, which is the shape a thread abandoned mid-turn leaves behind.
        let (tx, rx) = mpsc::channel::<Answer>();
        drop(tx);

        let outcome = condemn(&rx, &abort, &emitter, Rule::Activity, dir.path());
        assert!(abort.load(Ordering::SeqCst), "the engine was never asked");
        let Outcome::Died(death) = outcome else {
            panic!("a condemned member settled: {outcome:?}");
        };
        assert_eq!(death.rule, Rule::Activity);
        assert_eq!(death.payload.cause, Cause::Cancelled);
        assert!(death.payload.detail.contains("activity"), "{death:?}");
        assert!(death.payload.exit_code.is_none());
        assert!(death.payload.disposition.is_none());
        assert!(death.payload.stderr_tail.is_none());

        let events = recorder.events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, EventKind::MemberDied);
    }

    /// A condemned member whose engine *does* tear itself down still dies by the
    /// rule that condemned it — its chain is published as evidence, but a report
    /// it only produced because it was stopped is not a settle.
    #[test]
    fn a_condemned_member_that_answers_still_dies_by_its_rule() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (emitter, recorder) = recorded();
        let abort = AtomicBool::new(false);
        let (tx, rx) = mpsc::channel::<Answer>();
        tx.send(Err(Box::new(RunFailure {
            error: onejudge::cli::CliError::Engine(onejudge::Error::provider_classified(
                "respond",
                "torn down",
                onejudge::ProviderErrorKind::Cancelled,
            )),
            telemetry: serde_json::from_value(json!({
                "wall_ms": 1, "orchestration_ms": 0, "agent": {}, "judge": {}, "sessions": [],
                "attribution": [{"role": "agent", "turn_index": 1, "ran": null,
                                 "fell_through": [{"harness": "codex", "reason": "auth"}],
                                 "candidates": []}],
            }))
            .expect("telemetry"),
            processes: Vec::new(),
            judge_decisions: Vec::new(),
            sealed_report: None,
        })))
        .expect("send");

        let outcome = condemn(&rx, &abort, &emitter, Rule::Heartbeat, dir.path());
        let Outcome::Died(death) = outcome else {
            panic!("a condemned member settled: {outcome:?}");
        };
        assert_eq!(death.rule, Rule::Heartbeat);
        let kinds: Vec<_> = recorder
            .events()
            .into_iter()
            .map(|event| event.kind)
            .collect();
        assert_eq!(
            kinds,
            vec![EventKind::FallbackAdvanced, EventKind::MemberDied],
            "the chain a condemned member attempted is evidence either way"
        );
    }
}
