//! Role-addressed notes: an update to one party's task, carried from outside a
//! run into the two-party conversation that is having it.
//!
//! `interrupt` redirects the turn an operator addresses, and that is the whole of
//! what it can do. A note is routed instead: it is offered to the member itself,
//! the one thing that knows which side of its conversation is live, and it
//! reaches either party — the worker's turn or the judge's.
//!
//! # The shapes are onejudge's, not this crate's
//!
//! [`Addressee`], [`Delivery`], [`Note`], [`Accepted`] and [`Undelivered`] are
//! **re-exports** of [`onejudge::note`], which declares them — the note contract
//! of the two-party conversation that receives them, the message
//! `agent.note@1`. Nothing about them is declared here, and that is deliberate —
//! a second declaration is a shape that drifts, and a note that satisfies the
//! copy is still refused by the conversation it was written for.
//!
//! # The routing is onejudge's
//!
//! Which side of a member is live is a fact only the engine driving it has, so
//! this crate does not decide it. The engine's own end of the channel
//! ([`onejudge::note::NoteInbox`]) goes onto the [`onejudge::cli::Plan`]
//! [`crate::judge`] drives, and what it does with a note is the contract's:
//!
//! * **A live turn of the party it is addressed to, opened with control** — the
//!   turn is aborted and redirected, and its replacement opens with the note:
//!   [`Accepted::Interrupted`], naming that party. Only a [`Delivery::Interrupt`]
//!   note (the default) does this.
//! * **Any other live turn** — a [`Delivery::TurnEnd`] note, a turn opened
//!   without control, a note for the other party, a redirect oneharness refused —
//!   the note waits for that turn to end and reaches the turn after it:
//!   [`Accepted::AtTurnEnd`].
//! * **A supervisor decision that completes with the note in hand** —
//!   [`Accepted::JudgedWith`]: the work was passed with it, and there was no next
//!   worker turn to deliver it into.
//! * **Between turns** — the next turn to open takes it: [`Accepted::Queued`].
//! * **The conversation is over** — [`Undelivered`], naming which. Never a silent
//!   acceptance.
//!
//! The engine takes a note out of its inbox only when it is about to present it,
//! so until then the note is the caller's to take back — which is what
//! [`NoteOffer::withdraw`], [`NoteWithdrawer::withdraw`] and
//! [`NoteOffer::wait_until`] rest on.
//!
//! # The transport: an offer, carried in by the member's relay
//!
//! A note is offered by a *different process* from the one running the member —
//! `oneagentgraph`'s own API, against a run's state directory. The two meet at the
//! member's notes spool (`Endpoint`), the bus inbox's [`Spool`] backend, which
//! carries one `Request` at a time: offer this note, wait for that offer's answer
//! (with or without a deadline), take that offer back.
//!
//! The member's `Relay` — one thread of the member's process — services them. It
//! offers each note into the conversation's inbox **in process**, with the bus's
//! own [`onemessagebus::Sender::offer`], and answers the caller that the note is
//! admitted only once it is: the note is then in the onejudge inbox, untaken. It
//! holds that in-process [`onemessagebus::Offer`] for the caller, so the wait, the
//! deadline and the withdrawal the caller asks for are the bus's own — taking a
//! note and taking it back never both succeed — rather than anything this crate
//! re-implements.
//!
//! The relay keeps that offer in its book for the offer's whole life, a wait in
//! flight included: the wait looks for the answer through the bus's
//! non-consuming `Offer::try_answer` rather than taking the offer out to block
//! on it. So a withdrawal arriving while a wait is in flight — from a
//! [`NoteWithdrawer`] on another thread of the caller's process — still reaches
//! the offer, and the wait it overtook answers [`NoteDelivery::Withdrawn`].
//!
//! It is a relay rather than the spool bound straight onto the engine's inbox for
//! the things only the member process can do with an offer: give it an id the
//! run's stream names it by, publish what became of it there (`note-admitted`,
//! `turn-interrupted`, `note-withdrawn`), count it as offered so a paced
//! conversation holding between turns opens the turn that will take it, and keep
//! the record `Deliveries` attributes a turn from.
//!
//! Every answer is also written down in the member's scratch ([`OFFERS_DIR`])
//! before it is given, so a caller that asks after the member has settled — when
//! nothing services the spool any more — still reads what became of its note
//! rather than a refusal that would be untrue of a note already delivered.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use onemessagebus::{Closed, Delivered, Disposition, Inbox, Message, SchemaId, Unanswered};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::event::{
    CronFired, Emitter, EventKind, NoteAccepted, NoteAdmitted, NoteWithdrawn, TurnInterrupted,
    UndeliveredReason, WithdrawnReason,
};
use crate::member::as_payload;

pub use onejudge::note::{
    Accepted, Addressee, Criterion, DeliveredNote, Delivery, Note, NoteRefused, NoteText, Party,
    Undelivered,
};
pub use onemessagebus::Spool;

/// The directory a two-party member binds inside its own scratch to receive
/// notes for the conversation's life — a sibling of
/// [`crate::control::CONTROL_FILE`].
pub const NOTES_DIR: &str = "notes";

/// The directory beside [`NOTES_DIR`] where a member writes down what became of
/// each offer, one file per offer, before it answers the caller.
pub const OFFERS_DIR: &str = "note-offers";

/// The shape every document in a member's spool is written under: the bus
/// spool's own, refused by number when a build that knew more wrote it.
pub const NOTE_SCHEMA_VERSION: u32 = onemessagebus::SPOOL_SCHEMA_VERSION;

/// The shape of one offer's written-down answer in [`OFFERS_DIR`]. A file naming
/// another version is not read, and the caller is answered from the spool alone.
const SETTLED_SCHEMA_VERSION: u32 = 1;

/// How often the [`Relay`] looks for a request when none is waiting, which is
/// also how soon it notices it is asked to stop.
const RELAY_POLL: Duration = Duration::from_millis(50);

/// How often a wait in flight looks for its offer's answer. The engine's answer
/// arrives with nothing to wake the wait, so it is looked for; a withdrawal or a
/// turn's announcement that settles the offer wakes the wait at once.
const ANSWER_POLL: Duration = Duration::from_millis(20);

/// How long a member's end waits for its relay to stop taking requests.
const STOP_BOUND: Duration = Duration::from_secs(2);

/// How long a member's end waits for the offers it holds to be answered before it
/// closes its spool. Every wait returns at once on the ordinary path — the
/// conversation's inbox is closed by then, which answers every note in it — so
/// this bound is met only by a member condemned with a redirect in flight.
const SETTLE_BOUND: Duration = Duration::from_secs(5);

/// How long a worker turn being announced waits for a note already handed to the
/// conversation to be answered, before it is announced without one.
///
/// The engine answers a note it takes *before* it announces the turn that
/// carries it, and the turn being announced looks for that answer itself
/// ([`Book::probe`]) — or, for a note a caller's wait holds, lets that wait's
/// thread report it — so the wait is that moment, and this bound
/// is only ever reached by a note that arrived after the engine last looked,
/// which the announced turn does not carry.
const DELIVERY_SETTLE: Duration = Duration::from_secs(1);

/// The longest offer id a member accepts — the id names a file.
const MAX_OFFER_ID: usize = 128;

/// What became of one note.
///
/// None is interchangeable with another and none is an exit code: a caller reads
/// the [`Accepted`] to know *when* the addressee sees it, the [`Undelivered`] to
/// know it never will, [`NoteDelivery::Expired`] to know its own deadline passed
/// with the note untaken, and [`NoteDelivery::Withdrawn`] to know a
/// [`NoteWithdrawer`] took it back — and, for either of the last two, that no
/// turn ever will take it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteDelivery {
    /// The conversation took it.
    Accepted(Accepted),
    /// It was not delivered.
    Undelivered(Undelivered),
    /// The deadline [`NoteOffer::wait_until`] was given passed with the note
    /// still untaken, so it was withdrawn: it was never presented, and never
    /// will be.
    Expired,
    /// A [`NoteWithdrawer`] took the note back before any turn took it — while
    /// this wait was in flight, or before it began: it was never presented, and
    /// never will be.
    Withdrawn,
}

/// What offering one note answered: it is in the member's conversation inbox,
/// or it never got there.
#[derive(Debug)]
pub enum NoteOffered {
    /// The note sits in the member's onejudge inbox, untaken; the offer is how
    /// its sender waits for it or takes it back.
    Admitted(NoteOffer),
    /// It was not admitted, and this is why.
    Undelivered(Undelivered),
}

/// One admitted note: what waits for its answer, or takes it back.
///
/// Taking it and withdrawing it never both succeed and never both fail — that is
/// the bus's own guarantee for the in-process offer the member holds, carried to
/// this process over the member's spool. Dropping one withdraws nothing: the
/// note stays offered, and what became of it is still published on the run's
/// stream.
#[derive(Debug)]
pub struct NoteOffer {
    id: OfferId,
    state: OfferState,
}

#[derive(Debug)]
enum OfferState {
    /// Held by the member's relay, reached through the spool in this scratch.
    Relayed { scratch: PathBuf },
    /// Answered already, by a member that has no offer to hold: a run started by
    /// a build whose endpoint took a bare note, or a single-sided member whose one
    /// lever answered at once. There is nothing to take back.
    Answered(NoteDelivery),
}

impl NoteOffer {
    /// An offer whose answer is already known, with nothing to take back.
    pub(crate) fn answered(delivery: NoteDelivery) -> Self {
        Self {
            id: OfferId::mint(),
            state: OfferState::Answered(delivery),
        }
    }

    /// This offer's id: unique per offer within the run, and the id the run's
    /// `note-admitted`, `turn-interrupted` and `note-withdrawn` events name it by.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id.0
    }

    /// Block until the conversation has answered the note.
    ///
    /// # Errors
    ///
    /// None today; the `Result` is the room a later reason to fail the wait
    /// itself — rather than to answer about the note — needs. Every answer about
    /// the note, its not having been delivered included, is a [`NoteDelivery`].
    pub fn wait(self) -> Result<NoteDelivery, crate::error::Error> {
        Ok(match self.state {
            OfferState::Answered(delivery) => delivery,
            OfferState::Relayed { scratch } => {
                let asked = ask(
                    &scratch,
                    Request::Wait {
                        offer: self.id.clone(),
                    },
                );
                resolve(&scratch, &self.id, asked)
            }
        })
    }

    /// [`wait`](Self::wait), withdrawing the note if it is still untaken at
    /// `deadline`: then the answer is [`NoteDelivery::Expired`] and no turn ever
    /// takes it. A note taken before the deadline is waited on past it, and its
    /// answer returned however late it comes.
    ///
    /// # Errors
    ///
    /// As [`wait`](Self::wait).
    pub fn wait_until(self, deadline: Instant) -> Result<NoteDelivery, crate::error::Error> {
        Ok(match self.state {
            OfferState::Answered(delivery) => delivery,
            OfferState::Relayed { scratch } => {
                // Named as an instant on the clock both processes read, never as
                // a span: a span would restart when the member received it, and
                // the time the request spent crossing the spool would extend the
                // deadline the caller set.
                // A deadline past what the wall clock can represent is one no
                // caller lives to see, so it is asked as the latest instant the
                // wire can name rather than allowed to overflow the clock.
                let left = deadline.saturating_duration_since(Instant::now());
                let asked = ask(
                    &scratch,
                    Request::WaitUntil {
                        offer: self.id.clone(),
                        deadline_unix_ms: SystemTime::now()
                            .checked_add(left)
                            .map_or(u64::MAX, unix_millis),
                    },
                );
                resolve(&scratch, &self.id, asked)
            }
        })
    }

    /// Take the note back: `Ok` only when no turn had taken it, and then none
    /// ever will.
    ///
    /// # Errors
    ///
    /// This offer, still able to [`wait`](Self::wait) for its answer, when a turn
    /// took the note first — or when that cannot be established, which reads as
    /// taken.
    pub fn withdraw(self) -> Result<(), Self> {
        match self.withdrawer().withdraw() {
            Ok(()) => Ok(()),
            Err(NotWithdrawn { .. }) => Err(self),
        }
    }

    /// What takes this note back from another thread while this offer's
    /// [`wait`](Self::wait) or [`wait_until`](Self::wait_until) blocks on it.
    #[must_use]
    pub fn withdrawer(&self) -> NoteWithdrawer {
        NoteWithdrawer {
            id: self.id.clone(),
            scratch: match &self.state {
                OfferState::Relayed { scratch } => Some(scratch.clone()),
                OfferState::Answered(_) => None,
            },
        }
    }
}

/// Takes one admitted note back, from any thread of the offering process — a
/// wait on its [`NoteOffer`] in flight or not.
///
/// It holds nothing of the offer's but its id and its member's address, so a
/// clone is the same withdrawer and every clone races the conversation for the
/// same note: at most one withdrawal of it ever succeeds, and none does once a
/// turn has taken it.
#[derive(Debug, Clone)]
pub struct NoteWithdrawer {
    id: OfferId,
    /// The member's scratch, or `None` for an offer answered as it was made,
    /// which has nothing left to take back.
    scratch: Option<PathBuf>,
}

impl NoteWithdrawer {
    /// The id of the offer this takes back — its [`NoteOffer::id`].
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id.0
    }

    /// Take the note back: `Ok` exactly when no turn had taken it, and then none
    /// ever presents it, a wait on its offer answers [`NoteDelivery::Withdrawn`],
    /// and the run's stream carries one `note-withdrawn` with reason
    /// `withdrawn`.
    ///
    /// # Errors
    ///
    /// [`NotWithdrawn`] when a turn took the note first; when the offer was
    /// already answered, expired or withdrawn; or when the member can no longer
    /// be asked — each of which leaves the note's fate to its offer's wait.
    pub fn withdraw(&self) -> Result<(), NotWithdrawn> {
        let Some(scratch) = &self.scratch else {
            return Err(NotWithdrawn {
                reason: "the offer was answered as it was made, so there is nothing to take back"
                    .to_string(),
            });
        };
        match ask(
            scratch,
            Request::Withdraw {
                offer: self.id.clone(),
            },
        ) {
            Ok(Reply::Withdrawn) => Ok(()),
            Ok(Reply::Taken) => Err(NotWithdrawn {
                reason: "a turn took the note first, or the offer was already answered, expired \
                         or withdrawn"
                    .to_string(),
            }),
            Ok(other) => Err(NotWithdrawn {
                reason: format!("the member answered the withdrawal with {other:?}"),
            }),
            Err(undelivered) => Err(NotWithdrawn {
                reason: format!("the member can no longer be asked: {undelivered}"),
            }),
        }
    }
}

/// Why a [`NoteWithdrawer::withdraw`] took nothing back. The note's fate is then
/// whatever its offer's wait answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotWithdrawn {
    reason: String,
}

impl std::fmt::Display for NotWithdrawn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the note was not withdrawn: {}", self.reason)
    }
}

impl std::error::Error for NotWithdrawn {}

/// `at`, in milliseconds since the Unix epoch: how a deadline crosses from the
/// caller's process to the member's.
///
/// The wall clock, because it is the one clock two processes on one host can
/// name the same instant on without a handshake — an `Instant` means nothing
/// outside the process that took it. A step of that clock between the two reads
/// moves the deadline by the step; that is the price of naming an instant at all,
/// and it is bounded by the clock rather than by how long the request took.
fn unix_millis(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH).map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
}

/// One offer's id, as a caller mints it and a member names its events and its
/// written-down answer by.
///
/// Checked as it arrives, because it crosses a trust boundary — the member reads
/// it out of a spool any process can write into — and names a file in the
/// member's scratch: letters, digits and `-`, starting with a letter or digit, at
/// most [`MAX_OFFER_ID`] long.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "String", into = "String")]
pub(crate) struct OfferId(String);

impl OfferId {
    /// A fresh id: the instant, this process, and a count within it, so two
    /// offers from one run — or from two processes offering into it — never share
    /// one.
    fn mint() -> Self {
        static MINTED: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        Self(format!(
            "note-{nanos}-{}-{}",
            std::process::id(),
            MINTED.fetch_add(1, Ordering::SeqCst)
        ))
    }
}

impl TryFrom<String> for OfferId {
    type Error = String;

    fn try_from(id: String) -> Result<Self, String> {
        let shaped = !id.is_empty()
            && id.len() <= MAX_OFFER_ID
            && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && !id.starts_with('-');
        if shaped {
            Ok(Self(id))
        } else {
            Err(format!(
                "{id:?} is not an offer id: 1 to {MAX_OFFER_ID} ASCII letters, digits and `-`, \
                 not starting with `-`"
            ))
        }
    }
}

impl From<OfferId> for String {
    fn from(id: OfferId) -> Self {
        id.0
    }
}

impl std::fmt::Display for OfferId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// What a caller asks of a member's note spool: the message
/// `oneagentgraph.note-request@1`.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Request {
    /// Admit `note` to the conversation's inbox, as offer `offer`.
    Offer {
        /// The id the offer is known by from here on.
        offer: OfferId,
        /// The note.
        note: Note,
    },
    /// Answer once the conversation has.
    Wait {
        /// Which offer.
        offer: OfferId,
    },
    /// As [`Request::Wait`], withdrawing the note if it is still untaken at
    /// `deadline_unix_ms`.
    WaitUntil {
        /// Which offer.
        offer: OfferId,
        /// The deadline, in milliseconds since the Unix epoch — see
        /// [`unix_millis`] for why that clock.
        deadline_unix_ms: u64,
    },
    /// Take the note back, if no turn has taken it.
    Withdraw {
        /// Which offer.
        offer: OfferId,
    },
}

impl Message for Request {
    const SCHEMA: SchemaId = SchemaId::literal("oneagentgraph", "note-request", 1);
}

/// What a member answers one [`Request`] with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Reply {
    /// The note is in the conversation's inbox, untaken.
    Admitted,
    /// The conversation took it.
    Accepted(Accepted),
    /// It was not delivered.
    Undelivered(Undelivered),
    /// The deadline passed with it untaken; it was withdrawn.
    Expired,
    /// It was taken back before any turn took it.
    Withdrawn,
    /// A turn took it first, or it was already answered, expired or withdrawn:
    /// there is nothing to take back.
    Taken,
    /// The member holds no such offer.
    Refused {
        /// Why.
        reason: String,
    },
}

impl Disposition for Reply {}

/// One offer's answer, as the member writes it down in [`OFFERS_DIR`].
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settled {
    schema_version: u32,
    reply: Reply,
}

/// Offer `note` to the conversation running in `scratch`, and answer whether it
/// is in.
///
/// Which protocol the member's endpoint speaks is read off the schema its spool
/// declares rather than assumed: a run started by a build whose endpoint took a
/// bare note is still delivered to — answered when it is, with nothing to take
/// back.
pub(crate) fn offer(scratch: &Path, note: &Note) -> NoteOffered {
    let address = scratch.join(NOTES_DIR);
    if !address.is_dir() {
        return NoteOffered::Undelivered(no_endpoint());
    }
    // llmlint: ignore-block[changed_behavior_has_e2e] an endpoint that takes a
    // bare note is bound only by a build before the offer protocol, so the run
    // this branch reaches is one an earlier *release* started — a journey would
    // have to run that release inside the suite. What it does is
    // `an_endpoint_that_takes_a_bare_note_is_still_delivered_to` below, driven
    // across a real spool into a real conversation inbox.
    if Spool::declared(&address).ok().flatten() == Some(Note::SCHEMA) {
        return match submit(scratch, note) {
            Ok(accepted) => {
                NoteOffered::Admitted(NoteOffer::answered(NoteDelivery::Accepted(accepted)))
            }
            Err(undelivered) => NoteOffered::Undelivered(undelivered),
        };
    }
    // llmlint: ignore-end[changed_behavior_has_e2e]
    let offer = OfferId::mint();
    match ask(
        scratch,
        Request::Offer {
            offer: offer.clone(),
            note: note.clone(),
        },
    ) {
        Ok(Reply::Admitted) => NoteOffered::Admitted(NoteOffer {
            id: offer,
            state: OfferState::Relayed {
                scratch: scratch.to_path_buf(),
            },
        }),
        Ok(Reply::Undelivered(undelivered)) | Err(undelivered) => {
            NoteOffered::Undelivered(undelivered)
        }
        Ok(other) => NoteOffered::Undelivered(Undelivered::NoConversation {
            reason: format!(
                "the member answered the offer with {other:?} rather than admitting it"
            ),
        }),
    }
}

/// Hand `note` to the conversation running in `scratch`, and answer what became
/// of it: an offer, waited on.
///
/// # Errors
///
/// [`Undelivered`], for a note the conversation did not take: it had already
/// completed, it had ended, or nothing ever took it.
pub fn submit(scratch: &Path, note: &Note) -> Result<Accepted, Undelivered> {
    submit_within(scratch, note, onemessagebus::SPOOL_WAIT)
}

/// [`submit`], with the wait made a parameter so a test can drive the deadline
/// itself rather than sitting out the real one.
fn submit_within(scratch: &Path, note: &Note, wait: Duration) -> Result<Accepted, Undelivered> {
    let address = scratch.join(NOTES_DIR);
    // Said in this crate's words rather than the backend's, because the caller
    // asked about a member rather than a directory.
    if !address.is_dir() {
        return Err(no_endpoint());
    }
    if Spool::declared(&address).ok().flatten() == Some(Request::SCHEMA) {
        return match offer(scratch, note) {
            NoteOffered::Admitted(offer) => match offer.wait() {
                Ok(NoteDelivery::Accepted(accepted)) => Ok(accepted),
                Ok(NoteDelivery::Undelivered(undelivered)) => Err(undelivered),
                // An offer waited on without a deadline never expires; a reading
                // that says otherwise is a member answering out of turn.
                Ok(NoteDelivery::Expired) | Err(_) => Err(Undelivered::NoConversation {
                    reason: "the member answered a wait with no deadline as expired".to_string(),
                }),
                // Only a withdrawer can take a note back, and this offer never
                // left this call to have one made for it.
                Ok(NoteDelivery::Withdrawn) => Err(Undelivered::NoConversation {
                    reason: "the note was withdrawn before any turn took it".to_string(),
                }),
            },
            NoteOffered::Undelivered(undelivered) => Err(undelivered),
        };
    }
    Spool::connect_within::<Note, Accepted>(address, wait)
        .send(note.clone())
        .map_err(Undelivered::from)
}

/// The refusal for a member that binds no note endpoint.
fn no_endpoint() -> Undelivered {
    Undelivered::NoConversation {
        reason: "this member binds no note endpoint: only a two-party member's own thread does, \
                 and this run recorded none for it"
            .to_string(),
    }
}

/// Send one request into the member's spool and read its answer.
fn ask(scratch: &Path, request: Request) -> Result<Reply, Undelivered> {
    Spool::connect::<Request, Reply>(scratch.join(NOTES_DIR))
        .send(request)
        .map_err(Undelivered::from)
}

/// What one wait answered, read back as a [`NoteDelivery`].
///
/// The member's own answer first; and where there is none — the member settled,
/// and its spool takes no more — what it wrote down before it went, which is the
/// truth about a note it had already answered.
fn resolve(scratch: &Path, offer: &OfferId, asked: Result<Reply, Undelivered>) -> NoteDelivery {
    if let Ok(reply) = &asked {
        if let Some(delivery) = delivery_of(reply) {
            return delivery;
        }
    }
    if let Some(delivery) = read_settled(scratch, offer).as_ref().and_then(delivery_of) {
        return delivery;
    }
    NoteDelivery::Undelivered(match asked {
        Err(undelivered) => undelivered,
        Ok(Reply::Refused { reason }) => Undelivered::NoConversation { reason },
        Ok(other) => Undelivered::NoConversation {
            reason: format!("the member answered a wait with {other:?}"),
        },
    })
}

/// The delivery a reply answers, when it answers one.
fn delivery_of(reply: &Reply) -> Option<NoteDelivery> {
    match reply {
        Reply::Accepted(accepted) => Some(NoteDelivery::Accepted(accepted.clone())),
        Reply::Undelivered(undelivered) => Some(NoteDelivery::Undelivered(undelivered.clone())),
        Reply::Expired => Some(NoteDelivery::Expired),
        Reply::Withdrawn => Some(NoteDelivery::Withdrawn),
        Reply::Admitted | Reply::Taken | Reply::Refused { .. } => None,
    }
}

/// Where one offer's answer is written down.
fn settled_path(scratch: &Path, offer: &OfferId) -> PathBuf {
    scratch.join(OFFERS_DIR).join(format!("{offer}.json"))
}

/// The answer a member wrote down for `offer`, if it wrote one this build reads.
fn read_settled(scratch: &Path, offer: &OfferId) -> Option<Reply> {
    let raw = std::fs::read_to_string(settled_path(scratch, offer)).ok()?;
    let settled: Settled = serde_json::from_str(&raw).ok()?;
    (settled.schema_version == SETTLED_SCHEMA_VERSION).then_some(settled.reply)
}

/// Write `offer`'s answer down, beside its final name and renamed onto it, so a
/// caller reading it never reads half of one.
///
/// Best-effort: an answer that could not be written is still given, and only a
/// caller that asks after the member has gone loses it — that caller is then
/// answered from the spool's own close, which names how the member ended.
// llmlint: ignore-block[changed_behavior_has_e2e] the failing arms are the host
// refusing a write inside the member's own scratch, which this run created and
// owns: no graph, task or config reaches them. What they decide — the live
// caller is still answered, and a late one falls back to the close — is driven by
// `an_unwritable_answer_store_still_answers_the_live_caller` below, which
// occupies the store's path so the write really fails.
fn write_settled(scratch: &Path, offer: &OfferId, reply: &Reply) {
    let dir = scratch.join(OFFERS_DIR);
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let Ok(rendered) = serde_json::to_string(&Settled {
        schema_version: SETTLED_SCHEMA_VERSION,
        reply: reply.clone(),
    }) else {
        return;
    };
    let partial = dir.join(format!("{offer}.json.partial"));
    if std::fs::write(&partial, rendered).is_ok() {
        let _ = std::fs::rename(&partial, settled_path(scratch, offer));
    }
}
// llmlint: ignore-end[changed_behavior_has_e2e]

/// What a member with **no conversation** is handed instead: the addressed role,
/// then the note's own text, unchanged.
///
/// A single-sided `kind: oneharness` member has one party and one lever, so a
/// note to it falls through to [`crate::control::interrupt`] — see
/// [`crate::control::offer_note`]. There is no conversation layer to frame it, so
/// the frame is written here, and it says the one thing the two-party framing
/// exists to say: whose task this update belongs to.
#[must_use]
pub(crate) fn framed(note: &Note) -> String {
    format!(
        "— run note (addressed to: {}) —\n{}\n\n{}",
        note.addressee.as_str(),
        "The following update was delivered to this member's task; act on it.",
        note.text
    )
}

/// The inbox a member's relay takes requests from.
type Requests = Inbox<Request, Reply>;

/// Where one member receives notes: its own request inbox, bound over a spool in
/// its scratch for the conversation's life.
///
/// A directory rather than a socket, and that is the one deviation from the
/// approved contract's wording: the record still names the endpoint by path, and
/// the two ends still meet nowhere else, but a member of this crate runs on
/// Windows too — where a unix domain socket is exactly why [`crate::control`]
/// already reports *no controllable turn* — and a note seam that existed on one
/// platform only would be a delivery an operator could not rely on.
pub(crate) struct Endpoint {
    requests: Arc<Requests>,
    spool: Spool,
    relayed: Arc<Relayed>,
    scratch: PathBuf,
}

impl Endpoint {
    /// Bind this member's endpoint, the way its thread does before its plan is
    /// built.
    ///
    /// [`None`] when the spool cannot be bound, which is a member with no note
    /// endpoint — reported to a caller as one rather than failing a run that is
    /// otherwise fine, exactly as a control record that could not be written is.
    #[must_use]
    pub(crate) fn bind(scratch: &Path) -> Option<Self> {
        let requests = Requests::new();
        let spool = Spool::bind(scratch.join(NOTES_DIR), &requests).ok()?;
        Some(Self {
            requests: Arc::new(requests),
            spool,
            relayed: Arc::default(),
            scratch: scratch.to_path_buf(),
        })
    }

    /// Where it is — the spool's address as the backend states it, which is what
    /// a member's control record names.
    #[must_use]
    pub(crate) fn address(&self) -> &Path {
        self.spool.address()
    }

    /// The record the relay keeps of the notes it handed over, for
    /// [`Deliveries`].
    #[must_use]
    pub(crate) fn relayed(&self) -> Arc<Relayed> {
        Arc::clone(&self.relayed)
    }
}

/// What the [`Relay`] has handed to the conversation: how many notes are with it
/// unanswered, and how many it took.
#[derive(Default)]
pub(crate) struct Relayed {
    state: Mutex<Handed>,
    answered: Condvar,
    /// The offers behind the count, once the relay is open: what a turn being
    /// announced asks whether the engine has answered, so a note is counted
    /// when the engine answers it rather than when its caller next waits.
    book: OnceLock<Weak<Book>>,
}

#[derive(Debug, Default)]
struct Handed {
    /// Notes handed to the conversation and not yet answered.
    in_flight: usize,
    /// Notes the conversation accepted into a worker turn it has yet to
    /// announce — see [`opens_a_later_turn`].
    taken: usize,
}

impl Relayed {
    fn handing(&self) {
        self.lock().in_flight += 1;
    }

    fn answered(&self, accepted: bool) {
        let mut state = self.lock();
        state.in_flight = state.in_flight.saturating_sub(1);
        if accepted {
            state.taken += 1;
        }
        drop(state);
        self.answered.notify_all();
    }

    fn lock(&self) -> MutexGuard<'_, Handed> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many notes the conversation has taken, once every note it was handed
    /// has been answered — or once [`DELIVERY_SETTLE`] says the one still out is
    /// not an answer this moment is waiting on.
    ///
    /// Each look first settles every held offer the engine has already answered
    /// ([`Book::probe`]), so a note nobody is waiting on is counted for the turn
    /// that carries it, not for whichever turn is announced after its caller
    /// finally waits.
    fn taken(&self, within: Duration) -> usize {
        let deadline = Instant::now() + within;
        loop {
            if let Some(book) = self.book.get().and_then(Weak::upgrade) {
                book.probe();
            }
            let state = self.lock();
            let left = deadline.saturating_duration_since(Instant::now());
            if state.in_flight == 0 || left.is_zero() {
                return state.taken;
            }
            drop(
                self.answered
                    .wait_timeout(state, left.min(RELAY_POLL))
                    .unwrap_or_else(PoisonError::into_inner),
            );
        }
    }
}

/// The conversation's own record of what it has taken, read at each worker turn
/// this graph announces — what lets [`crate::judge`] stamp
/// [`crate::event::Origin::Delivered`] on exactly the turn that received a note.
///
/// Authoritative rather than inferred. The engine answers a note it takes
/// *before* it pushes the note onto the transcript and announces the turn that
/// opens on it — as the first turn's opening message, as the next turn's, or in
/// front of the supervisor's own words — and the relay counts that answer. A turn
/// being announced waits for any note already handed over to be answered, so the
/// count names every note that turn carries and none it does not. A note the
/// conversation refused is never counted. Nothing about the *text* is consulted:
/// a note's words can legitimately occur in the task or in a supervisor's prose,
/// and reading their presence as a delivery would stamp an unrelated turn as the
/// operator's.
///
/// One per member, owned by the sink that announces its turns; a member with no
/// note seam holds no record and attributes nothing.
pub(crate) struct Deliveries {
    relayed: Option<Arc<Relayed>>,
    /// How many of the record's notes a turn has already been stamped for.
    attributed: usize,
}

impl Deliveries {
    /// The record behind a member's [`Endpoint`]. `None` is a member with no note
    /// seam, for which nothing is ever delivered.
    pub(crate) fn of(relayed: Option<Arc<Relayed>>) -> Self {
        Self {
            relayed,
            attributed: 0,
        }
    }

    /// Whether the worker turn being announced now carries a note taken since
    /// the last one this was asked about.
    ///
    /// Asked once per worker turn, in the order the engine announces them, which
    /// is what makes the answer exact: every note the record has gained since
    /// the last turn rides this one, and is counted as attributed so the next
    /// turn is judged on its own deliveries alone.
    pub(crate) fn carried_by_this_turn(&mut self) -> bool {
        let Some(relayed) = &self.relayed else {
            return false;
        };
        let taken = relayed.taken(DELIVERY_SETTLE);
        let fresh = taken > self.attributed;
        self.attributed = taken;
        fresh
    }
}

/// One admitted note the relay holds for its caller.
struct Held {
    note: Note,
    custody: Custody,
}

/// Where the relay's in-process handle on one held offer is, and whether a
/// caller's wait is on it — one value, so no wait is ever on an offer whose
/// handle has gone.
enum Custody {
    /// In the book, with no caller's wait on it.
    Idle(onemessagebus::Offer<Accepted>),
    /// In the book with a caller's wait on it. Kept here rather than taken out
    /// to block on, so a withdrawal still reaches it; a second wait is refused,
    /// and a member that is ending leaves it to the wait already on it.
    Waited(onemessagebus::Offer<Accepted>),
    /// Taken out by a member that is ending, which settles it on a thread of
    /// its own.
    Settling,
}

impl Custody {
    /// The handle, while the book still holds it.
    fn handle(&mut self) -> Option<&mut onemessagebus::Offer<Accepted>> {
        match self {
            Custody::Idle(handle) | Custody::Waited(handle) => Some(handle),
            Custody::Settling => None,
        }
    }

    /// Put a caller's wait on it: `false` when one is already there. One on an
    /// offer being settled is let through, and reads what that settles.
    fn wait(&mut self) -> bool {
        match std::mem::replace(self, Custody::Settling) {
            Custody::Idle(handle) => *self = Custody::Waited(handle),
            Custody::Waited(handle) => {
                *self = Custody::Waited(handle);
                return false;
            }
            Custody::Settling => {}
        }
        true
    }

    /// Take a caller's wait back off it, once nothing is left to answer it.
    fn unwait(&mut self) {
        if let Custody::Waited(handle) = std::mem::replace(self, Custody::Settling) {
            *self = Custody::Idle(handle);
        }
    }

    /// Take the offer back if no turn has taken it: `true` when it was, and the
    /// entry is then the caller's to record; `false`, leaving the custody as it
    /// was, when a turn had or the handle is not here to ask.
    fn withdraw(&mut self) -> bool {
        type Offer = onemessagebus::Offer<Accepted>;
        let (handle, kept): (Offer, fn(Offer) -> Custody) =
            match std::mem::replace(self, Custody::Settling) {
                Custody::Idle(handle) => (handle, Custody::Idle),
                Custody::Waited(handle) => (handle, Custody::Waited),
                Custody::Settling => return false,
            };
        match handle.withdraw() {
            Ok(()) => true,
            Err(handle) => {
                *self = kept(handle);
                false
            }
        }
    }
}

/// What a member's [`Book`] guards: the offers it holds, and every answer it has
/// given.
#[derive(Default)]
struct Ledger {
    held: HashMap<OfferId, Held>,
    /// Every answer given, kept beside the one written down in [`OFFERS_DIR`] so
    /// a wait an answer overtook — a withdrawal, or a turn being announced that
    /// settled it first — reads it even where the write failed.
    // llmlint: ignore-block[changed_behavior_has_e2e] what this adds over the
    // written-down answer shows only where the host refuses a write inside the
    // member's own scratch, which no graph, task or config reaches — the same
    // reason `write_settled` carries. It is driven by
    // `a_withdrawal_reaches_its_wait_where_the_answer_store_is_unwritable` below,
    // which occupies the store's path so the write really fails, through a real
    // spool and relay into a real conversation inbox.
    answered: HashMap<OfferId, Reply>,
    // llmlint: ignore-end[changed_behavior_has_e2e]
    /// The offers the run's own clock made for a member's scheduled note, and
    /// that note's id — what every event about such an offer names besides it.
    scheduled: HashMap<OfferId, ScheduledNoteId>,
}

/// Every offer a member holds, and what it does as each is answered: write the
/// answer down, publish it, and count it.
struct Book {
    scratch: PathBuf,
    emitter: Emitter,
    relayed: Arc<Relayed>,
    ledger: Mutex<Ledger>,
    /// Notified whenever an offer is answered, for an [`Ending`] waiting on them
    /// and for a wait an answer from elsewhere overtook.
    emptied: Condvar,
}

impl Book {
    fn lock(&self) -> MutexGuard<'_, Ledger> {
        self.ledger.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether `offer` was ever made to this member.
    fn knows(&self, offer: &OfferId) -> bool {
        let ledger = self.lock();
        ledger.held.contains_key(offer)
            || ledger.answered.contains_key(offer)
            || settled_path(&self.scratch, offer).exists()
    }

    /// The answer `offer` was given — in memory first, because the copy in
    /// [`OFFERS_DIR`] is best-effort and may never have been written.
    fn answer(&self, offer: &OfferId) -> Option<Reply> {
        let given = self.lock().answered.get(offer).cloned();
        given.or_else(|| read_settled(&self.scratch, offer))
    }

    /// Every offer no wait is on, taken out to settle.
    fn idle(&self) -> Vec<(OfferId, onemessagebus::Offer<Accepted>, Note)> {
        self.lock()
            .held
            .iter_mut()
            .filter_map(|(id, entry)| {
                match std::mem::replace(&mut entry.custody, Custody::Settling) {
                    Custody::Idle(handle) => Some((id.clone(), handle, entry.note.clone())),
                    kept => {
                        entry.custody = kept;
                        None
                    }
                }
            })
            .collect()
    }

    /// `offer` is answered `reply`, under the book's lock: written down first,
    /// so a caller that reads it after the member has gone reads this; then
    /// remembered and let go. What it is answered is announced once the lock is
    /// let go.
    fn record(&self, ledger: &mut Ledger, offer: &OfferId, reply: &Reply) {
        write_settled(&self.scratch, offer, reply);
        ledger.held.remove(offer);
        ledger.answered.insert(offer.clone(), reply.clone());
    }

    fn settle(&self, offer: &OfferId, note: &Note, reply: &Reply) {
        self.record(&mut self.lock(), offer, reply);
        self.announce(offer, note, reply);
    }

    /// Publish and count an answer already written down and let go of.
    fn announce(&self, offer: &OfferId, note: &Note, reply: &Reply) {
        self.publish(offer, note, reply);
        self.relayed.answered(match reply {
            Reply::Accepted(accepted) => opens_a_later_turn(accepted),
            _ => false,
        });
        self.emptied.notify_all();
    }

    /// Settle every held offer the engine has already answered, without waiting
    /// and without taking any offer out of the book.
    ///
    /// Looked in place under the book's lock, through the bus's non-consuming
    /// `try_answer`: an offer still untaken keeps every guarantee it had, so a
    /// withdrawal or a deadline racing this still settles it atomically. One
    /// that answered is written down and dropped from the book before the lock
    /// is let go, so a wait or a withdrawal arriving next reads the recorded
    /// answer rather than settling it a second time. A wait in flight on one it
    /// settles reads that answer too.
    fn probe(&self) {
        let answered: Vec<(OfferId, Note, Reply)> = {
            let mut ledger = self.lock();
            let answered: Vec<(OfferId, Note, Reply)> = ledger
                .held
                .iter_mut()
                .filter_map(|(id, entry)| {
                    let reply = reply_of(entry.custody.handle()?.try_answer()?);
                    Some((id.clone(), entry.note.clone(), reply))
                })
                .collect();
            for (offer, _, reply) in &answered {
                self.record(&mut ledger, offer, reply);
            }
            answered
        };
        for (offer, note, reply) in &answered {
            self.announce(offer, note, reply);
        }
    }

    /// Wait for `offer`'s answer — withdrawing it at `deadline`, if there is
    /// one and it is still untaken then — and answer what became of it.
    ///
    /// The offer stays in the book throughout, looked at through the bus's
    /// non-consuming `try_answer` every [`ANSWER_POLL`], so a withdrawal arriving
    /// meanwhile still reaches it; and every look is made under the book's lock,
    /// so the two never act on the offer at once. Whatever answers it elsewhere
    /// — a withdrawal, a turn being announced — wakes this wait, which then
    /// answers what was recorded.
    fn awaited(&self, offer: &OfferId, deadline: Option<Instant>) -> Reply {
        let mut ledger = self.lock();
        loop {
            let Some(entry) = ledger.held.get_mut(offer) else {
                let given = ledger.answered.get(offer).cloned();
                drop(ledger);
                return given
                    .or_else(|| read_settled(&self.scratch, offer))
                    .unwrap_or_else(|| Reply::Refused {
                        reason: format!("offer {offer} was let go of unanswered"),
                    });
            };
            let note = entry.note.clone();
            let mut reply = None;
            if let Some(handle) = entry.custody.handle() {
                if let Some(outcome) = handle.try_answer() {
                    reply = Some(reply_of(outcome));
                } else if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                    // Past the deadline every look tries the withdrawal again,
                    // rather than giving the deadline up on the first refusal: a
                    // turn that took the note to read it and handed it back has
                    // left it untaken, and the bus's own deadline would expire it
                    // at that hand-back.
                    // llmlint: ignore-block[changed_behavior_has_e2e] a refusal
                    // here happens only when the deadline falls inside onejudge's
                    // instant of holding a note to read its delivery before
                    // handing it back, which nothing outside the member's process
                    // can hold open — a journey cannot aim a deadline into it.
                    // `a_note_handed_back_after_its_deadline_expires_then` below
                    // holds a real conversation inbox's take past the deadline
                    // and hands the note back, and the wait expires it then.
                    if entry.custody.withdraw() {
                        reply = Some(Reply::Expired);
                    }
                    // llmlint: ignore-end[changed_behavior_has_e2e]
                }
            }
            if let Some(reply) = reply {
                self.record(&mut ledger, offer, &reply);
                drop(ledger);
                self.announce(offer, &note, &reply);
                return reply;
            }
            let look = deadline.map_or(ANSWER_POLL, |deadline| {
                deadline
                    .saturating_duration_since(Instant::now())
                    .clamp(Duration::from_millis(1), ANSWER_POLL)
            });
            ledger = self
                .emptied
                .wait_timeout(ledger, look)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Take `offer` back, if no turn has taken it, and answer whether it was.
    ///
    /// Under the book's lock, so a wait in flight on the offer never looks at it
    /// mid-withdrawal; that wait is woken, and answers what this recorded.
    fn withdraw(&self, offer: &OfferId) -> Reply {
        if self.withdraw_as(offer, WithdrawnReason::Withdrawn) {
            Reply::Withdrawn
        } else {
            Reply::Taken
        }
    }

    /// Take `offer` back, if no turn has taken it, publishing `reason` as why:
    /// `true` when it was taken back.
    ///
    /// The one withdrawal, whoever asks for it — a caller through the spool, or
    /// a scheduled note's clock superseding or resetting its own copy — so the
    /// guarantee is the bus's either way: a note taken back is one no turn ever
    /// presents.
    fn withdraw_as(&self, offer: &OfferId, reason: WithdrawnReason) -> bool {
        let mut ledger = self.lock();
        let Some(entry) = ledger.held.get_mut(offer) else {
            return false;
        };
        if !entry.custody.withdraw() {
            return false;
        }
        self.record(&mut ledger, offer, &Reply::Withdrawn);
        drop(ledger);
        self.publish_withdrawn(offer, reason);
        self.relayed.answered(false);
        self.emptied.notify_all();
        true
    }

    /// Whether `offer` is still held unanswered: settled first, so an offer the
    /// engine has answered is not counted. An offer a turn has taken but not yet
    /// answered — a supervisor deciding with it in hand — counts as unanswered;
    /// the engine answers that one before it closes the turn, so no hold ever
    /// starts while one is outstanding.
    fn unanswered(&self, offer: &OfferId) -> bool {
        self.probe();
        self.lock().held.contains_key(offer)
    }

    /// Publish that `offer` was taken back, and why.
    fn publish_withdrawn(&self, offer: &OfferId, reason: WithdrawnReason) {
        let scheduled_note = self
            .lock()
            .scheduled
            .get(offer)
            .map(|id| id.as_str().to_string());
        self.emitter.emit(
            EventKind::NoteWithdrawn,
            as_payload(&NoteWithdrawn {
                domain: None,
                member: self.emitter.member().unwrap_or_default().to_string(),
                offer: offer.to_string(),
                reason,
                scheduled_note,
            }),
        );
    }
    /// Publish what became of `offer` on the run's own stream.
    ///
    /// A caller learns the disposition from its own wait; this is the *run's*
    /// record of it, so an operator reading the journal sees a note arrive and
    /// land without having sent it.
    fn publish(&self, offer: &OfferId, note: &Note, reply: &Reply) {
        let member = self.emitter.member().unwrap_or_default().to_string();
        let interrupted = |delivered: bool, reason: Option<String>, accepted: Option<&Accepted>| {
            let (accepted, party) = accepted.map_or((None, None), |accepted| {
                let (word, party) = NoteAccepted::of(accepted);
                (Some(word), party)
            });
            as_payload(&TurnInterrupted {
                outcome: None,
                domain: None,
                member: member.clone(),
                delivered,
                input_bytes: note.text.as_str().len() as u64,
                reason,
                truncated: false,
                offer: Some(offer.to_string()),
                accepted,
                party,
            })
        };
        let scheduled_note = self
            .lock()
            .scheduled
            .get(offer)
            .map(|id| id.as_str().to_string());
        let withdrawn = |reason: WithdrawnReason| {
            as_payload(&NoteWithdrawn {
                domain: None,
                member: member.clone(),
                offer: offer.to_string(),
                reason,
                scheduled_note: scheduled_note.clone(),
            })
        };
        let (kind, payload) = match reply {
            Reply::Accepted(accepted) => (
                EventKind::TurnInterrupted,
                interrupted(true, None, Some(accepted)),
            ),
            Reply::Undelivered(undelivered) => (
                EventKind::TurnInterrupted,
                interrupted(false, Some(undelivered.to_string()), None),
            ),
            Reply::Expired => (
                EventKind::NoteWithdrawn,
                withdrawn(WithdrawnReason::Expired),
            ),
            Reply::Withdrawn => (
                EventKind::NoteWithdrawn,
                withdrawn(WithdrawnReason::Withdrawn),
            ),
            Reply::Admitted | Reply::Taken | Reply::Refused { .. } => return,
        };
        self.emitter.emit(kind, payload);
    }

    /// Wait up to `bound` for every offer to be answered.
    fn drained(&self, bound: Duration) {
        let ledger = self.lock();
        let _ = self
            .emptied
            .wait_timeout_while(ledger, bound, |ledger| !ledger.held.is_empty())
            .unwrap_or_else(PoisonError::into_inner);
    }
}

/// Where a member's relay is in its life: serving, asked to stop, or stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Phase {
    /// Taking requests.
    #[default]
    Serving,
    /// Asked to stop; it takes no request after the one in hand.
    Stopping,
    /// It has stopped, and takes nothing more.
    Stopped,
}

/// A member's relay's [`Phase`], and the wait for it to stop.
#[derive(Default)]
struct Stop {
    phase: Mutex<Phase>,
    changed: Condvar,
}

impl Stop {
    fn lock(&self) -> MutexGuard<'_, Phase> {
        self.phase.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn stopping(&self) -> bool {
        *self.lock() != Phase::Serving
    }

    fn stopped(&self) {
        *self.lock() = Phase::Stopped;
        self.changed.notify_all();
    }

    /// Ask the relay to stop, and wait up to `bound` for it to.
    fn halt(&self, bound: Duration) {
        let mut phase = self.lock();
        if *phase == Phase::Serving {
            *phase = Phase::Stopping;
        }
        let _ = self
            .changed
            .wait_timeout_while(phase, bound, |phase| *phase != Phase::Stopped)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

/// The member's thread that carries what its spool receives into the
/// conversation's own inbox, and answers the caller with what it said.
///
/// On a thread of its own because it services a caller from another process
/// while the member's supervision loop keeps its watchdogs; and every wait it is
/// asked for runs on a thread of *its* own, because a wait blocks until the
/// conversation answers — for a supervisor-side delivery, until that party's
/// re-taken decision comes back — and the relay keeps serving other offers
/// meanwhile.
pub(crate) struct Relay {
    requests: Arc<Requests>,
    notes: onejudge::note::Notes,
    book: Arc<Book>,
    offered: Arc<AtomicU64>,
    stop: Arc<Stop>,
    /// The gate a journey's task asked a wait's answer to be held at — see
    /// [`Relay::holding_answers`], which is compiled only for the suite.
    #[cfg(feature = "test-doubles")]
    answers_held: Option<crate::member::FixtureGate>,
}

/// The marker a journey puts in its **task** to have every wait's answer held,
/// once known and published, at the gate it names — see
/// [`Relay::holding_answers`]. In the task, with the prefix every fixture of
/// this crate's carries, for `crate::judge`'s `HOLD_BETWEEN_TURNS` reason.
#[cfg(feature = "test-doubles")]
pub(crate) const HOLD_WAIT_ANSWER: &str = "oneagentgraph-fixture:hold-wait-answer=";

impl Relay {
    /// Open the relay for a member's `endpoint`, and the [`Ending`] its
    /// supervisor closes it with.
    ///
    /// `offered` is counted up once per note admitted — see [`Relay::admit`] — so
    /// a conversation held between turns can see a note arrive and open the turn
    /// that will take it.
    pub(crate) fn open(
        endpoint: Endpoint,
        notes: onejudge::note::Notes,
        emitter: &Emitter,
        offered: Arc<AtomicU64>,
        scheduled: Option<Arc<ScheduledNotes>>,
    ) -> (Self, Ending) {
        let Endpoint {
            requests,
            spool,
            relayed,
            scratch,
        } = endpoint;
        let book = Arc::new(Book {
            scratch,
            emitter: emitter.clone(),
            relayed,
            ledger: Mutex::default(),
            emptied: Condvar::new(),
        });
        let _ = book.relayed.book.set(Arc::downgrade(&book));
        // The run's own clocks offer through the same book and the same inbox,
        // and a copy one of them held before the conversation opened goes in
        // now — before the engine is started, so before its first turn.
        if let Some(scheduled) = &scheduled {
            scheduled.open(notes.clone(), Arc::clone(&book));
        }
        let stop = Arc::new(Stop::default());
        let relay = Self {
            requests: Arc::clone(&requests),
            notes,
            book: Arc::clone(&book),
            offered,
            stop: Arc::clone(&stop),
            #[cfg(feature = "test-doubles")]
            answers_held: None,
        };
        let ending = Ending {
            requests,
            spool,
            book,
            stop,
            scheduled,
        };
        (relay, ending)
    }

    /// This relay, holding every wait's answer at `gate` — a test-only pause,
    /// compiled only under `test-doubles` like every fixture of this crate's.
    ///
    /// Held after the answer is known, recorded and published, and before the
    /// caller's wait is given it, so a journey can read what became of a note
    /// off the run's stream and see, rather than infer, that the wait on it has
    /// not returned yet. Nothing the suite may fake sits between those two
    /// steps: both are this relay's own, one statement apart. Writes the gate's
    /// `.entered` sibling on reaching it, and holds every answer while the gate
    /// is absent.
    #[cfg(feature = "test-doubles")]
    pub(crate) fn holding_answers(mut self, gate: Option<crate::member::FixtureGate>) -> Self {
        self.answers_held = gate;
        self
    }

    /// Serve requests until this member's spool closes or its end asks the relay
    /// to stop. The thread body.
    pub(crate) fn serve(self) {
        while !self.stop.stopping() && self.requests.closed().is_none() {
            let Some(delivered) = self.requests.take_within(RELAY_POLL) else {
                continue;
            };
            match delivered.message().clone() {
                Request::Offer { offer, note } => self.admit(offer, note, delivered),
                Request::Wait { offer } => self.answer_once_answered(&offer, None, delivered),
                Request::WaitUntil {
                    offer,
                    deadline_unix_ms,
                } => {
                    let left = Duration::from_millis(
                        deadline_unix_ms.saturating_sub(unix_millis(SystemTime::now())),
                    );
                    // The deadline arrives off the spool from another process,
                    // so one this host's monotonic clock cannot represent is
                    // read as none rather than allowed to panic the relay: it is
                    // past any instant the wait could reach.
                    self.answer_once_answered(&offer, Instant::now().checked_add(left), delivered);
                }
                Request::Withdraw { offer } => self.withdraw(&offer, delivered),
            }
        }
        self.stop.stopped();
    }

    /// Offer `note` into the conversation's inbox, and answer that it is in.
    fn admit(&self, offer: OfferId, note: Note, delivered: Delivered<Request, Reply>) {
        if self.book.knows(&offer) {
            delivered.answer(Reply::Refused {
                reason: format!("offer {offer} was already made to this member"),
            });
            return;
        }
        match self.notes.offer(note.clone()) {
            Ok(handle) => {
                self.book.relayed.handing();
                self.book.lock().held.insert(
                    offer.clone(),
                    Held {
                        note: note.clone(),
                        custody: Custody::Idle(handle),
                    },
                );
                // On the stream before the caller hears it is in, so nothing the
                // caller does next — and no answer the note later gets — can come
                // ahead of it; and before it is counted, so a hold the count
                // ends is ended by a note the stream already says is in.
                self.book.emitter.emit(
                    EventKind::NoteAdmitted,
                    as_payload(&NoteAdmitted {
                        domain: None,
                        member: self.book.emitter.member().unwrap_or_default().to_string(),
                        addressee: note.addressee,
                        offer: offer.to_string(),
                        scheduled_note: None,
                    }),
                );
                // Said before the caller is answered, because during a paced
                // conversation's hold between turns the engine takes nothing
                // until the hold ends — and the hold ends on exactly this: a note
                // offered. A count rather than a flag, so two notes in one hold
                // are two arrivals rather than one.
                self.offered.fetch_add(1, Ordering::SeqCst);
                delivered.answer(Reply::Admitted);
            }
            // The conversation refuses a note only once it can take no more.
            Err(refused) => {
                let reply = Reply::Undelivered(Undelivered::from(refused));
                write_settled(&self.book.scratch, &offer, &reply);
                self.book.publish(&offer, &note, &reply);
                delivered.answer(reply);
            }
        }
    }

    /// Wait for `offer`'s answer — until `deadline`, if there is one — on a
    /// thread of its own, and answer the caller with it.
    fn answer_once_answered(
        &self,
        offer: &OfferId,
        deadline: Option<Instant>,
        delivered: Delivered<Request, Reply>,
    ) {
        {
            let mut ledger = self.book.lock();
            match ledger.held.get_mut(offer).map(|entry| entry.custody.wait()) {
                Some(true) => {}
                Some(false) => {
                    drop(ledger);
                    delivered.answer(Reply::Refused {
                        reason: format!("the answer to offer {offer} is already being waited on"),
                    });
                    return;
                }
                None => {
                    drop(ledger);
                    delivered.answer(self.book.answer(offer).unwrap_or_else(|| Reply::Refused {
                        reason: format!("this member holds no offer {offer}"),
                    }));
                    return;
                }
            }
        }
        let book = Arc::clone(&self.book);
        let key = offer.clone();
        #[cfg(feature = "test-doubles")]
        let held = self.answers_held.clone();
        let waiting = std::thread::Builder::new().spawn(move || {
            let reply = book.awaited(&key, deadline);
            #[cfg(feature = "test-doubles")]
            if let Some(gate) = held {
                let _ = std::fs::write(&gate.entered, "entered");
                let bound = Instant::now() + crate::member::FIXTURE_HOLD;
                while !gate.gate.exists() && Instant::now() < bound {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            delivered.answer(reply);
        });
        // llmlint: ignore-block[changed_behavior_has_e2e] a host that refused
        // this member one more thread, which no graph, task or config asks for and
        // no seam this crate sanctions fakes. The caller's request went with the
        // refused spawn, so the caller is answered by its request being let go;
        // the offer stays in the book with no wait on it, still withdrawable, and
        // settled as the member ends.
        if waiting.is_err() {
            if let Some(entry) = self.book.lock().held.get_mut(offer) {
                entry.custody.unwait();
            }
        }
        // llmlint: ignore-end[changed_behavior_has_e2e]
    }

    /// Take `offer` back, if no turn has taken it.
    fn withdraw(&self, offer: &OfferId, delivered: Delivered<Request, Reply>) {
        delivered.answer(self.book.withdraw(offer));
    }
}

/// Whether a note accepted this way is carried into a worker turn the engine has
/// yet to announce — the turns [`Deliveries`] attributes.
///
/// A note the next turn opens on ([`Accepted::Queued`]), one handed over at a
/// turn's end — to the worker's next turn, or to the supervisor and on with its
/// response — and one that redirected the supervisor's decision all ride a worker
/// turn still to come. One that redirected the **worker's** live turn does not:
/// the replacement opens inside that turn, on the turn already announced, so
/// counting it would stamp the *next* turn — the supervisor's words — as a
/// delivery it never carried. Nor does one the supervisor passed the work with,
/// which no later turn carries at all.
fn opens_a_later_turn(accepted: &Accepted) -> bool {
    match accepted {
        Accepted::Queued | Accepted::AtTurnEnd { .. } => true,
        Accepted::Interrupted { party } => *party == Party::Supervisor,
        Accepted::JudgedWith { .. } => false,
    }
}

fn reply_of(outcome: Result<Accepted, onemessagebus::Undelivered>) -> Reply {
    match outcome {
        Ok(accepted) => Reply::Accepted(accepted),
        Err(undelivered) => Reply::Undelivered(Undelivered::from(undelivered)),
    }
}

/// Block on one in-process offer, until `deadline` if there is one, and read its
/// outcome as a [`Reply`].
fn awaited(handle: onemessagebus::Offer<Accepted>, deadline: Option<Instant>) -> Reply {
    match deadline {
        None => match handle.wait() {
            Ok(accepted) => Reply::Accepted(accepted),
            Err(undelivered) => Reply::Undelivered(Undelivered::from(undelivered)),
        },
        Some(deadline) => match handle.wait_until(deadline) {
            Ok(accepted) => Reply::Accepted(accepted),
            Err(Unanswered::Expired) => Reply::Expired,
            Err(Unanswered::Undelivered(undelivered)) => {
                Reply::Undelivered(Undelivered::from(undelivered))
            }
            Err(other) => Reply::Undelivered(Undelivered::NoConversation {
                reason: other.to_string(),
            }),
        },
    }
}

/// A two-party member's scheduled notes, as the run's own clocks offer them into
/// its conversation — the in-process twin of the spool a caller offers through.
///
/// The clock that fires a note lives on the run's thread, from the moment the
/// member's wave is reached; the conversation it offers into opens later, or
/// never, and ends before the clock does. This is where the two meet, and it
/// holds the conversation's state across both ends of its life:
///
/// * **Before it opens**, a firing is *held* under an offer id minted then: one
///   copy per note, a later firing withdrawing the earlier `superseded`, admitted
///   under that same id when the conversation opens and before its first turn
///   ([`ScheduledNotes::open`]).
/// * **While it is open**, a firing is offered into the conversation's own
///   inbox as onejudge's [`Delivery::TurnEnd`] note with no criterion, through
///   the member's [`Book`] like a caller's note — so every answer, withdrawal and
///   attribution is the one a caller's note gets — and `note-admitted` is
///   published *before* anything is let see it: a hold reads
///   [`has_unanswered`](ScheduledNotes::has_unanswered), and a turn's opening waits on
///   [`pass`](ScheduledNotes::pass). One copy of a note is ever outstanding: an
///   earlier copy still untaken is withdrawn `superseded` first.
/// * **Once it has ended**, a firing offers nothing and says why, in onejudge's
///   own refusal.
pub(crate) struct ScheduledNotes {
    seam: Mutex<Seam>,
    /// Held across one admission, from the offer to its `note-admitted`; passed
    /// through by the sink before a turn's opening is published, so a turn that
    /// takes a note is never on the stream ahead of the note's admission.
    barrier: Mutex<()>,
}

/// Where a member's conversation is, as its scheduled notes see it.
enum Conversation {
    /// Not open yet: a firing is held.
    Waiting,
    /// Open: a firing is offered into its inbox, through its book.
    Open {
        notes: onejudge::note::Notes,
        book: Arc<Book>,
    },
    /// Over: a firing is refused with this.
    Ended(Undelivered),
}

struct Seam {
    conversation: Conversation,
    /// Each note's one outstanding copy, by the note's id.
    copies: HashMap<ScheduledNoteId, Copy>,
}

/// One note's outstanding copy.
enum Copy {
    /// Fired before the conversation opened; admitted when it does, under the
    /// offer id it was held with.
    Held(OfferId, Note),
    /// Admitted as this offer — untaken until its book says otherwise.
    Admitted(OfferId),
}

/// A scheduled note's `id`, as `config::validate` checked it — the only way to
/// hold one is from the validated declaration, so a copy is never keyed by text
/// that skipped that check.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct ScheduledNoteId(String);

impl ScheduledNoteId {
    pub(crate) fn of(note: &crate::config::ScheduledNote) -> Self {
        Self(note.id.clone())
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

/// What one firing of a scheduled note did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fired {
    /// Offered into the conversation's inbox, or held for it to open.
    Offered,
    /// The conversation is over, and nothing was offered: the clock stops.
    Undelivered,
}

impl Default for ScheduledNotes {
    fn default() -> Self {
        Self {
            seam: Mutex::new(Seam {
                conversation: Conversation::Waiting,
                copies: HashMap::new(),
            }),
            barrier: Mutex::new(()),
        }
    }
}

impl ScheduledNotes {
    fn lock(&self) -> MutexGuard<'_, Seam> {
        self.seam.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The note `id` would be offered as: its text for `addressee`, delivered
    /// only at a turn's end, binding nothing.
    ///
    /// # Errors
    ///
    /// [`crate::note::NoteRefused`] for a blank text, which `validate` refuses
    /// first.
    pub(crate) fn note(addressee: Addressee, text: &str) -> Result<Note, NoteRefused> {
        Ok(Note::new(addressee, text)?.with_delivery(Delivery::TurnEnd))
    }

    /// One firing of note `id`, published on `emitter` as `cron-fired` and
    /// offered, held, or refused as the conversation's state decides.
    pub(crate) fn fire(&self, id: &ScheduledNoteId, note: &Note, emitter: &Emitter) -> Fired {
        let _admitting = self.barrier.lock().unwrap_or_else(PoisonError::into_inner);
        let mut seam = self.lock();
        let fired = |undelivered: Option<&Undelivered>| {
            emitter.emit(
                EventKind::CronFired,
                as_payload(&CronFired {
                    domain: None,
                    scheduled_note: Some(id.as_str().to_string()),
                    undelivered: undelivered.map(UndeliveredReason::of),
                }),
            );
        };
        match &seam.conversation {
            Conversation::Ended(refusal) => {
                fired(Some(refusal));
                Fired::Undelivered
            }
            Conversation::Waiting => {
                if let Some(Copy::Held(earlier, _)) = seam.copies.remove(id) {
                    withdrawn_held(&earlier, id, WithdrawnReason::Superseded, emitter);
                }
                fired(None);
                seam.copies
                    .insert(id.clone(), Copy::Held(OfferId::mint(), note.clone()));
                Fired::Offered
            }
            Conversation::Open { notes, book } => {
                let (notes, book) = (notes.clone(), Arc::clone(book));
                // One copy outstanding: an earlier one no turn has taken is
                // replaced, and one a turn took stands as its own delivery.
                if let Some(Copy::Admitted(earlier)) = seam.copies.remove(id) {
                    book.withdraw_as(&earlier, WithdrawnReason::Superseded);
                }
                match notes.offer(note.clone()) {
                    Ok(handle) => {
                        fired(None);
                        let offer = admitted(&book, id, note, handle, emitter, OfferId::mint());
                        seam.copies.insert(id.clone(), Copy::Admitted(offer));
                        Fired::Offered
                    }
                    Err(refused) => {
                        let refusal = Undelivered::from(refused);
                        fired(Some(&refusal));
                        seam.conversation = Conversation::Ended(refusal);
                        Fired::Undelivered
                    }
                }
            }
        }
    }

    /// The conversation opened: every held copy is admitted, in id order, before
    /// its first turn — the engine has not been started yet.
    fn open(&self, notes: onejudge::note::Notes, book: Arc<Book>) {
        let _admitting = self.barrier.lock().unwrap_or_else(PoisonError::into_inner);
        let mut seam = self.lock();
        let mut held: Vec<(ScheduledNoteId, OfferId, Note)> = seam
            .copies
            .iter()
            .filter_map(|(id, copy)| match copy {
                Copy::Held(offer, note) => Some((id.clone(), offer.clone(), note.clone())),
                Copy::Admitted(_) => None,
            })
            .collect();
        held.sort_by(|a, b| a.0.cmp(&b.0));
        seam.copies.clear();
        for (id, offer, note) in held {
            match notes.offer(note.clone()) {
                Ok(handle) => {
                    let offer = admitted(&book, &id, &note, handle, &book.emitter, offer);
                    seam.copies.insert(id, Copy::Admitted(offer));
                }
                // An inbox that refuses before its engine has started is one
                // nothing will ever read; the next firing says so.
                Err(refused) => {
                    seam.conversation = Conversation::Ended(Undelivered::from(refused));
                    return;
                }
            }
        }
        seam.conversation = Conversation::Open { notes, book };
    }

    /// The conversation is over, and every later firing is refused with
    /// `refusal`. A copy still held for an opening that never came goes with it.
    pub(crate) fn end(&self, refusal: &Undelivered) {
        let mut seam = self.lock();
        if !matches!(seam.conversation, Conversation::Ended(_)) {
            seam.conversation = Conversation::Ended(refusal.clone());
        }
        seam.copies
            .retain(|_, copy| matches!(copy, Copy::Admitted(_)));
    }

    /// Whether any scheduled note's copy is admitted and still unanswered — at a
    /// hold, that is a copy no turn has taken (see [`Book::unanswered`]), which
    /// is what a hold that would start now skips itself for, so the next turn
    /// opens with the note.
    pub(crate) fn has_unanswered(&self) -> bool {
        let seam = self.lock();
        let Conversation::Open { book, .. } = &seam.conversation else {
            return false;
        };
        seam.copies.values().any(|copy| match copy {
            Copy::Admitted(offer) => book.unanswered(offer),
            Copy::Held(..) => false,
        })
    }

    /// Note `id`'s clock restarted: its untaken copy, admitted or still held,
    /// is withdrawn and published as `reason`.
    pub(crate) fn withdraw_untaken(
        &self,
        id: &ScheduledNoteId,
        reason: WithdrawnReason,
        emitter: &Emitter,
    ) {
        let mut seam = self.lock();
        let book = match &seam.conversation {
            Conversation::Open { book, .. } => Some(Arc::clone(book)),
            _ => None,
        };
        match seam.copies.remove(id) {
            Some(Copy::Admitted(offer)) => {
                if let Some(book) = book {
                    book.withdraw_as(&offer, reason);
                }
            }
            Some(Copy::Held(offer, _)) => withdrawn_held(&offer, id, reason, emitter),
            None => {}
        }
    }

    /// Let a turn's opening through once no admission is half-published.
    pub(crate) fn pass(&self) {
        drop(self.barrier.lock().unwrap_or_else(PoisonError::into_inner));
    }
}

/// Publish that a copy held for a conversation not yet open was taken back. No
/// book has it and no `note-admitted` named it, so its offer is named here first.
fn withdrawn_held(
    offer: &OfferId,
    id: &ScheduledNoteId,
    reason: WithdrawnReason,
    emitter: &Emitter,
) {
    emitter.emit(
        EventKind::NoteWithdrawn,
        as_payload(&NoteWithdrawn {
            domain: None,
            member: emitter.member().unwrap_or_default().to_string(),
            offer: offer.to_string(),
            reason,
            scheduled_note: Some(id.as_str().to_string()),
        }),
    );
}

/// Put one scheduled note's admitted `offer` in `book`, publishing its
/// `note-admitted` first, and answer the offer's id.
fn admitted(
    book: &Book,
    id: &ScheduledNoteId,
    note: &Note,
    handle: onemessagebus::Offer<Accepted>,
    emitter: &Emitter,
    offer: OfferId,
) -> OfferId {
    book.emitter.emit(
        EventKind::NoteAdmitted,
        as_payload(&NoteAdmitted {
            domain: None,
            member: emitter.member().unwrap_or_default().to_string(),
            addressee: note.addressee,
            offer: offer.to_string(),
            scheduled_note: Some(id.as_str().to_string()),
        }),
    );
    book.relayed.handing();
    let mut ledger = book.lock();
    ledger.scheduled.insert(offer.clone(), id.clone());
    ledger.held.insert(
        offer.clone(),
        Held {
            note: note.clone(),
            custody: Custody::Idle(handle),
        },
    );
    offer
}

/// How a member's supervisor closes its note seam.
///
/// Every half matters. The relay stops taking requests; every offer it holds is
/// answered and written down; what is still queued is answered; and the close is
/// what refuses a request that arrives after this — which a caller then answers
/// from what was written down.
pub(crate) struct Ending {
    requests: Arc<Requests>,
    /// The spool's binding, held for the conversation's life: dropping it is
    /// what unbinds the endpoint.
    spool: Spool,
    book: Arc<Book>,
    stop: Arc<Stop>,
    /// The member's scheduled notes, which are refused from here on with the
    /// conversation's own reason.
    scheduled: Option<Arc<ScheduledNotes>>,
}

impl Ending {
    /// The spool this member bound, which is what its control record names.
    pub(crate) fn endpoint(&self) -> &Path {
        self.spool.address()
    }

    /// This member takes no more notes, and `refusal` is what every later one
    /// gets — the conversation's own reason, so a caller reads *completed* and
    /// *ended* apart rather than being told only that it was too late.
    pub(crate) fn end(&self, refusal: &Undelivered) {
        if let Some(scheduled) = &self.scheduled {
            scheduled.end(refusal);
        }
        self.stop.halt(STOP_BOUND);
        // Every offer nobody is waiting on is answered now, on threads of their
        // own so a member condemned with a redirect in flight cannot hold its
        // supervisor here: the conversation's answer if it gave one, and the
        // member's end if the note was never taken.
        for (offer, handle, note) in self.book.idle() {
            let book = Arc::clone(&self.book);
            let refusal = refusal.clone();
            let key = offer.clone();
            let settling = std::thread::Builder::new().spawn(move || {
                let reply = match awaited(handle, Some(Instant::now())) {
                    Reply::Expired => Reply::Undelivered(refusal),
                    reply => reply,
                };
                book.settle(&key, &note, &reply);
            });
            // llmlint: ignore-block[changed_behavior_has_e2e] a host that refused
            // this member one more thread as it ended, which no graph, task or
            // config asks for and no seam this crate sanctions fakes. The offer
            // went with the refused spawn and is answered by the close below; the
            // book stops holding it so the end is not held for it.
            if settling.is_err() {
                self.book.lock().held.remove(&offer);
                self.book.relayed.answered(false);
            }
            // llmlint: ignore-end[changed_behavior_has_e2e]
        }
        self.book.drained(SETTLE_BOUND);
        // What the relay had not reached is answered here rather than left for
        // its caller to time out on.
        while let Some(delivered) = self.requests.take() {
            let reply = match delivered.message().clone() {
                Request::Offer { offer, note } => {
                    let reply = Reply::Undelivered(refusal.clone());
                    write_settled(&self.book.scratch, &offer, &reply);
                    self.book.publish(&offer, &note, &reply);
                    reply
                }
                Request::Wait { offer } | Request::WaitUntil { offer, .. } => self
                    .book
                    .answer(&offer)
                    .unwrap_or_else(|| Reply::Undelivered(refusal.clone())),
                // Every offer is answered by now, so there is nothing left to
                // take back — a note already withdrawn included.
                Request::Withdraw { .. } => Reply::Taken,
            };
            delivered.answer(reply);
        }
        self.requests.close(Closed::from(refusal));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::Labels;

    /// Where a relay's events land, for a test to read back.
    #[derive(Clone, Default)]
    struct Recorder(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Recorder {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Recorder {
        /// Every envelope of `kind` written so far.
        fn of_kind(&self, kind: &str) -> Vec<serde_json::Value> {
            let written = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            String::from_utf8_lossy(&written)
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .filter(|event| event["kind"] == kind)
                .collect()
        }
    }

    /// An emitter labelled for one member, writing into `recorder`.
    fn emitter(recorder: &Recorder) -> Emitter {
        Emitter::new("stream", Box::new(recorder.clone())).with_labels(Labels {
            member: Some("worker".to_string()),
            ..Labels::default()
        })
    }

    fn note(addressee: Addressee) -> Note {
        Note::new(addressee, "the migration has to be reversible").expect("a note")
    }

    /// One member's seam, bound in `scratch` and relaying into a **real**
    /// conversation inbox the test plays the engine's part on.
    struct Member {
        ending: Ending,
        relayed: Arc<Relayed>,
        conversation: onejudge::note::NoteInbox,
        recorder: Recorder,
        offered: Arc<AtomicU64>,
    }

    fn member(scratch: &Path) -> Member {
        let endpoint = Endpoint::bind(scratch).expect("an endpoint");
        let relayed = endpoint.relayed();
        let (notes, conversation) = onejudge::note::Notes::channel();
        let recorder = Recorder::default();
        let offered = Arc::new(AtomicU64::new(0));
        let (relay, ending) = Relay::open(
            endpoint,
            notes,
            &emitter(&recorder),
            Arc::clone(&offered),
            None,
        );
        std::thread::spawn(move || relay.serve());
        Member {
            ending,
            relayed,
            conversation,
            recorder,
            offered,
        }
    }

    fn admitted(scratch: &Path, note: &Note) -> NoteOffer {
        match offer(scratch, note) {
            NoteOffered::Admitted(offer) => offer,
            NoteOffered::Undelivered(undelivered) => panic!("not admitted: {undelivered}"),
        }
    }

    /// An offer is answered `Admitted` once the note is in the conversation's
    /// inbox and published as such — and its wait reads the conversation's own
    /// answer, published once, written down, and counted.
    #[test]
    fn an_offer_is_admitted_before_it_is_answered_and_its_wait_reads_the_conversations_answer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let member = member(dir.path());
        let offer = admitted(dir.path(), &note(Addressee::Worker));
        let id = offer.id().to_string();

        let admissions = member.recorder.of_kind("note-admitted");
        assert_eq!(admissions.len(), 1, "admission was not published once");
        assert_eq!(admissions[0]["payload"]["offer"], id.as_str());
        assert_eq!(admissions[0]["payload"]["addressee"], "worker");
        assert_eq!(member.offered.load(Ordering::SeqCst), 1);
        assert!(member.recorder.of_kind("turn-interrupted").is_empty());

        let delivered = member
            .conversation
            .take_within(Duration::from_secs(10))
            .expect("the note is in the conversation's inbox");
        assert_eq!(delivered.message(), &note(Addressee::Worker));
        delivered.answer(Accepted::Queued);

        assert_eq!(
            offer.wait().expect("a wait answers"),
            NoteDelivery::Accepted(Accepted::Queued)
        );
        let answered = member.recorder.of_kind("turn-interrupted");
        assert_eq!(answered.len(), 1);
        assert_eq!(answered[0]["payload"]["offer"], id.as_str());
        assert_eq!(answered[0]["payload"]["accepted"], "queued");
        assert_eq!(answered[0]["payload"]["delivered"], true);
        assert_eq!(member.relayed.taken(Duration::ZERO), 1);
        let offer_id = OfferId::try_from(id).expect("a minted id is one");
        assert_eq!(
            read_settled(dir.path(), &offer_id),
            Some(Reply::Accepted(Accepted::Queued)),
            "the answer was not written down before it was given"
        );
    }

    /// A note no turn takes before its deadline **expires**: withdrawn by the
    /// bus in the same moment, so the conversation never finds it, and published
    /// as `note-withdrawn` with reason `expired`.
    #[test]
    fn a_note_untaken_at_its_deadline_expires_and_the_conversation_never_finds_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let member = member(dir.path());
        let offer = admitted(dir.path(), &note(Addressee::Worker));
        let id = offer.id().to_string();
        assert_eq!(
            offer
                .wait_until(Instant::now() + Duration::from_millis(200))
                .expect("a wait answers"),
            NoteDelivery::Expired
        );
        assert!(
            member.conversation.take().is_none(),
            "an expired note was still in the conversation's inbox"
        );
        let withdrawn = member.recorder.of_kind("note-withdrawn");
        assert_eq!(withdrawn.len(), 1);
        assert_eq!(withdrawn[0]["payload"]["offer"], id.as_str());
        assert_eq!(withdrawn[0]["payload"]["reason"], "expired");
        assert_eq!(member.relayed.taken(Duration::ZERO), 0);
    }

    /// A deadline off the spool as late as the wire can name is a wait with no
    /// deadline, never a relay that dies converting it: the conversation's answer
    /// still arrives, and the relay still serves the next request.
    #[test]
    fn a_deadline_past_any_clock_waits_like_no_deadline_and_the_relay_lives_on() {
        let dir = tempfile::tempdir().expect("tempdir");
        let member = member(dir.path());
        let offer = admitted(dir.path(), &note(Addressee::Worker));
        let id = OfferId::try_from(offer.id().to_string()).expect("a minted id is one");
        let scratch = dir.path().to_path_buf();
        let asked = {
            let id = id.clone();
            std::thread::spawn(move || {
                ask(
                    &scratch,
                    Request::WaitUntil {
                        offer: id,
                        deadline_unix_ms: u64::MAX,
                    },
                )
            })
        };
        let delivered = member
            .conversation
            .take_within(Duration::from_secs(10))
            .expect("the note is in the conversation's inbox");
        delivered.answer(Accepted::Queued);
        assert_eq!(
            asked.join().expect("the asking thread"),
            Ok(Reply::Accepted(Accepted::Queued))
        );

        let next = admitted(dir.path(), &note(Addressee::Worker));
        next.withdraw()
            .expect("the relay still serves a withdrawal");
    }

    /// The note protocol's wire forms and the written-down answer, held to a
    /// committed golden rather than only to a round trip through today's types:
    /// a member started by an older build answers a caller from this one over
    /// these bytes, and a late caller reads an answer an older member wrote, so a
    /// change to either shape under an unchanged schema version fails here.
    /// Each golden value must read as its type and write back byte-for-byte, and
    /// the golden must carry every request and reply variant — the matches below
    /// are exhaustive, so a new variant cannot ship without a golden entry.
    #[test]
    fn the_note_wire_and_its_written_down_answer_match_the_committed_golden() {
        fn request_tag(request: &Request) -> &'static str {
            match request {
                Request::Offer { .. } => "offer",
                Request::Wait { .. } => "wait",
                Request::WaitUntil { .. } => "wait_until",
                Request::Withdraw { .. } => "withdraw",
            }
        }
        fn reply_tag(reply: &Reply) -> &'static str {
            match reply {
                Reply::Admitted => "admitted",
                Reply::Accepted(_) => "accepted",
                Reply::Undelivered(_) => "undelivered",
                Reply::Expired => "expired",
                Reply::Withdrawn => "withdrawn",
                Reply::Taken => "taken",
                Reply::Refused { .. } => "refused",
            }
        }
        let golden: serde_json::Value =
            serde_json::from_str(include_str!("../tests/golden/note-wire.v1.json"))
                .expect("the golden is JSON");
        let mut requests = std::collections::BTreeSet::new();
        for value in golden["requests"].as_array().expect("requests") {
            let request: Request = serde_json::from_value(value.clone()).expect("a request");
            assert_eq!(&serde_json::to_value(&request).expect("serializes"), value);
            requests.insert(request_tag(&request));
        }
        assert_eq!(
            requests.into_iter().collect::<Vec<_>>(),
            ["offer", "wait", "wait_until", "withdraw"]
        );
        let mut replies = std::collections::BTreeSet::new();
        for value in golden["replies"].as_array().expect("replies") {
            let reply: Reply = serde_json::from_value(value.clone()).expect("a reply");
            assert_eq!(&serde_json::to_value(&reply).expect("serializes"), value);
            replies.insert(reply_tag(&reply));
        }
        assert_eq!(
            replies.into_iter().collect::<Vec<_>>(),
            [
                "accepted",
                "admitted",
                "expired",
                "refused",
                "taken",
                "undelivered",
                "withdrawn"
            ]
        );
        for value in golden["settled"].as_array().expect("settled") {
            let settled: Settled = serde_json::from_value(value.clone()).expect("a settled");
            assert_eq!(settled.schema_version, SETTLED_SCHEMA_VERSION);
            assert_eq!(&serde_json::to_value(&settled).expect("serializes"), value);
        }
        assert_eq!(Request::SCHEMA.to_string(), "oneagentgraph.note-request@1");
    }

    /// A note withdrawn before any turn takes it is gone — and one a turn has
    /// taken cannot be withdrawn: the offer comes back to be waited on, and a
    /// note that redirected the worker's own live turn is not counted as one a
    /// later turn carries.
    #[test]
    fn a_withdrawal_succeeds_only_for_a_note_no_turn_has_taken() {
        let dir = tempfile::tempdir().expect("tempdir");
        let member = member(dir.path());

        let untaken = admitted(dir.path(), &note(Addressee::Worker));
        let id = untaken.id().to_string();
        untaken.withdraw().expect("an untaken note withdraws");
        assert!(member.conversation.take().is_none());
        let withdrawn = member.recorder.of_kind("note-withdrawn");
        assert_eq!(withdrawn.len(), 1);
        assert_eq!(withdrawn[0]["payload"]["offer"], id.as_str());
        assert_eq!(withdrawn[0]["payload"]["reason"], "withdrawn");

        let taken = admitted(dir.path(), &note(Addressee::Worker));
        let delivered = member
            .conversation
            .take_within(Duration::from_secs(10))
            .expect("the second note is in the inbox");
        let taken = taken
            .withdraw()
            .expect_err("a note a turn has taken was withdrawn");
        delivered.answer(Accepted::Interrupted {
            party: Party::Worker,
        });
        assert_eq!(
            taken.wait().expect("a wait answers"),
            NoteDelivery::Accepted(Accepted::Interrupted {
                party: Party::Worker
            })
        );
        assert_eq!(
            member.relayed.taken(Duration::ZERO),
            0,
            "a note that redirected the live worker turn was counted for a later one"
        );
    }

    /// Wait for `offer`'s answer on a thread of its own, returning once the
    /// member's relay has that wait in hand — the book marks the offer waited on
    /// only as the relay takes the request — so what the test does next races
    /// the wait itself rather than the request's trip across the spool.
    fn waiting_in_hand(
        member: &Member,
        offer: NoteOffer,
        deadline: Option<Instant>,
    ) -> std::thread::JoinHandle<NoteDelivery> {
        let id = OfferId::try_from(offer.id().to_string()).expect("a minted id");
        let waiting = std::thread::spawn(move || {
            match deadline {
                None => offer.wait(),
                Some(deadline) => offer.wait_until(deadline),
            }
            .expect("a wait answers")
        });
        let bound = Instant::now() + Duration::from_secs(10);
        while !member
            .ending
            .book
            .lock()
            .held
            .get(&id)
            .is_some_and(|held| matches!(held.custody, Custody::Waited(_)))
        {
            assert!(Instant::now() < bound, "the wait never reached the relay");
            std::thread::sleep(Duration::from_millis(5));
        }
        waiting
    }

    /// A withdrawer reaches a note while its offer's wait is in flight — with no
    /// deadline, or one that has not passed — and that wait answers `Withdrawn`:
    /// never `Expired`, never `Undelivered`. The withdrawal is published once, and
    /// the conversation never finds the note.
    #[test]
    fn a_withdrawer_takes_a_note_back_while_its_wait_is_in_flight() {
        let dir = tempfile::tempdir().expect("tempdir");
        let member = member(dir.path());
        for deadline in [None, Some(Instant::now() + Duration::from_secs(600))] {
            let offer = admitted(dir.path(), &note(Addressee::Worker));
            let id = offer.id().to_string();
            let withdrawer = offer.withdrawer();
            assert_eq!(withdrawer.id(), id, "a withdrawer names another offer");
            let waiting = waiting_in_hand(&member, offer, deadline);
            withdrawer
                .withdraw()
                .expect("an untaken note was not taken back while its wait was in flight");
            assert_eq!(
                waiting.join().expect("the waiting thread"),
                NoteDelivery::Withdrawn,
                "a wait with deadline {deadline:?} did not read the withdrawal"
            );
            let withdrawn: Vec<_> = member
                .recorder
                .of_kind("note-withdrawn")
                .into_iter()
                .filter(|event| event["payload"]["offer"] == id.as_str())
                .collect();
            assert_eq!(withdrawn.len(), 1, "the withdrawal was not published once");
            assert_eq!(withdrawn[0]["payload"]["reason"], "withdrawn");
            assert_eq!(withdrawn[0]["payload"]["member"], "worker");
        }
        assert!(
            member.conversation.take().is_none(),
            "a withdrawn note was still in the conversation's inbox"
        );
        assert_eq!(member.relayed.taken(Duration::ZERO), 0);
    }

    /// Once a withdrawer has succeeded, a wait begun afterwards answers
    /// `Withdrawn`, and no second withdrawal — through the same withdrawer or a
    /// clone of it — succeeds or publishes again.
    #[test]
    fn a_note_is_withdrawn_once_and_a_later_wait_reads_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let member = member(dir.path());
        let offer = admitted(dir.path(), &note(Addressee::Worker));
        let withdrawer = offer.withdrawer();
        let clone = withdrawer.clone();
        withdrawer.withdraw().expect("an untaken note withdraws");
        withdrawer
            .withdraw()
            .expect_err("one note was withdrawn twice through one withdrawer");
        let refused = clone
            .withdraw()
            .expect_err("one note was withdrawn twice through a clone");
        assert!(
            refused.to_string().contains("already answered"),
            "{refused}"
        );
        assert_eq!(
            offer.wait().expect("a wait answers"),
            NoteDelivery::Withdrawn
        );
        assert_eq!(member.recorder.of_kind("note-withdrawn").len(), 1);
    }

    /// A withdrawer takes nothing back from an offer already answered — accepted
    /// by the conversation, or expired at its deadline — and publishes nothing.
    #[test]
    fn a_withdrawer_refuses_an_offer_already_answered_or_expired() {
        let dir = tempfile::tempdir().expect("tempdir");
        let member = member(dir.path());

        let accepted = admitted(dir.path(), &note(Addressee::Worker));
        let withdrawer = accepted.withdrawer();
        member
            .conversation
            .take_within(Duration::from_secs(10))
            .expect("the note reaches the conversation")
            .answer(Accepted::Queued);
        assert_eq!(
            accepted.wait().expect("a wait answers"),
            NoteDelivery::Accepted(Accepted::Queued)
        );
        withdrawer
            .withdraw()
            .expect_err("an accepted note was taken back");

        let expiring = admitted(dir.path(), &note(Addressee::Worker));
        let withdrawer = expiring.withdrawer();
        assert_eq!(
            expiring
                .wait_until(Instant::now() + Duration::from_millis(100))
                .expect("a wait answers"),
            NoteDelivery::Expired
        );
        withdrawer
            .withdraw()
            .expect_err("an expired note was taken back");
        let withdrawn = member.recorder.of_kind("note-withdrawn");
        assert_eq!(withdrawn.len(), 1, "only the expiry is a withdrawal");
        assert_eq!(withdrawn[0]["payload"]["reason"], "expired");
    }

    /// A note a turn takes while its wait is in flight is that turn's: a
    /// withdrawer is refused, the wait reads the conversation's answer, and
    /// nothing says the note was withdrawn.
    #[test]
    fn a_withdrawer_is_refused_once_a_turn_took_the_note_its_wait_is_on() {
        let dir = tempfile::tempdir().expect("tempdir");
        let member = member(dir.path());
        let offer = admitted(dir.path(), &note(Addressee::Worker));
        let withdrawer = offer.withdrawer();
        let waiting = waiting_in_hand(&member, offer, None);
        let delivered = member
            .conversation
            .take_within(Duration::from_secs(10))
            .expect("the note reaches the conversation");
        withdrawer
            .withdraw()
            .expect_err("a note a turn holds was taken back");
        delivered.answer(Accepted::Interrupted {
            party: Party::Worker,
        });
        assert_eq!(
            waiting.join().expect("the waiting thread"),
            NoteDelivery::Accepted(Accepted::Interrupted {
                party: Party::Worker
            })
        );
        withdrawer
            .withdraw()
            .expect_err("an answered note was taken back");
        assert!(member.recorder.of_kind("note-withdrawn").is_empty());
    }

    /// Once the member has settled there is nothing a withdrawer can take back,
    /// and the offer's wait still reads the answer the member recorded as it
    /// ended.
    #[test]
    fn a_withdrawer_after_the_member_settled_is_refused_and_the_wait_reads_its_record() {
        let dir = tempfile::tempdir().expect("tempdir");
        let member = member(dir.path());
        let offer = admitted(dir.path(), &note(Addressee::Worker));
        let withdrawer = offer.withdrawer();
        member
            .conversation
            .take_within(Duration::from_secs(10))
            .expect("the note reaches the conversation")
            .answer(Accepted::Queued);
        member.ending.end(&Undelivered::MemberSettled {
            outcome: "the conversation ended".to_string(),
        });
        withdrawer
            .withdraw()
            .expect_err("a settled member gave a note back");
        assert_eq!(
            offer.wait().expect("a wait answers"),
            NoteDelivery::Accepted(Accepted::Queued)
        );
        assert!(member.recorder.of_kind("note-withdrawn").is_empty());
    }

    /// A withdrawal that overtakes a wait still reaches that wait when the
    /// member cannot write answers down: the wait reads the answer the member
    /// keeps in memory, not the store's absence.
    #[test]
    fn a_withdrawal_reaches_its_wait_where_the_answer_store_is_unwritable() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join(OFFERS_DIR), "occupied").expect("occupy the store");
        let member = member(dir.path());
        let offer = admitted(dir.path(), &note(Addressee::Worker));
        let withdrawer = offer.withdrawer();
        let waiting = waiting_in_hand(&member, offer, None);
        withdrawer.withdraw().expect("an untaken note withdraws");
        assert_eq!(
            waiting.join().expect("the waiting thread"),
            NoteDelivery::Withdrawn
        );
    }

    /// A deadline that passes while a turn holds the note only to read it is
    /// not given up: when that turn hands the note back untaken, the wait
    /// withdraws it then and answers `Expired`, as the bus's own deadline would.
    #[test]
    fn a_note_handed_back_after_its_deadline_expires_then() {
        let dir = tempfile::tempdir().expect("tempdir");
        let member = member(dir.path());
        let offer = admitted(dir.path(), &note(Addressee::Worker));
        let id = offer.id().to_string();
        let held = member
            .conversation
            .take_within(Duration::from_secs(10))
            .expect("the note reaches the conversation");
        let deadline = Instant::now() + Duration::from_millis(50);
        let waiting = waiting_in_hand(&member, offer, Some(deadline));
        while Instant::now() < deadline + 4 * ANSWER_POLL {
            std::thread::sleep(ANSWER_POLL);
        }
        held.release();
        assert_eq!(
            waiting.join().expect("the waiting thread"),
            NoteDelivery::Expired,
            "a note handed back past its deadline was not expired"
        );
        assert!(member.conversation.take().is_none());
        let withdrawn = member.recorder.of_kind("note-withdrawn");
        assert_eq!(withdrawn.len(), 1);
        assert_eq!(withdrawn[0]["payload"]["offer"], id.as_str());
        assert_eq!(withdrawn[0]["payload"]["reason"], "expired");
    }

    /// An offer answered as it was made — by an endpoint that takes a bare note
    /// — has nothing for a withdrawer to take back.
    #[test]
    fn a_withdrawer_of_an_offer_answered_as_it_was_made_is_refused() {
        let offer = NoteOffer::answered(NoteDelivery::Accepted(Accepted::Queued));
        let withdrawer = offer.withdrawer();
        assert_eq!(withdrawer.id(), offer.id());
        withdrawer
            .withdraw()
            .expect_err("an offer answered as it was made was taken back");
    }

    /// Every acceptance survives the spool and relay to the caller unchanged, and
    /// is counted for a later worker turn exactly when one carries it.
    #[test]
    fn every_disposition_survives_the_relay_and_is_counted_only_where_a_later_turn_carries_it() {
        let dispositions = [
            (Accepted::Queued, true),
            (
                Accepted::Interrupted {
                    party: Party::Worker,
                },
                false,
            ),
            (
                Accepted::Interrupted {
                    party: Party::Supervisor,
                },
                true,
            ),
            (
                Accepted::AtTurnEnd {
                    party: Party::Worker,
                },
                true,
            ),
            (
                Accepted::AtTurnEnd {
                    party: Party::Supervisor,
                },
                true,
            ),
            (
                Accepted::JudgedWith {
                    completion_reason: "passed with the note in hand".to_string(),
                },
                false,
            ),
        ];
        let dir = tempfile::tempdir().expect("tempdir");
        let member = member(dir.path());
        let mut counted = 0;
        for (disposition, carried) in &dispositions {
            let offer = admitted(dir.path(), &note(Addressee::Both));
            member
                .conversation
                .take_within(Duration::from_secs(10))
                .expect("a note reaches the conversation")
                .answer(disposition.clone());
            assert_eq!(
                offer.wait().expect("a wait answers"),
                NoteDelivery::Accepted(disposition.clone()),
                "{disposition:?} did not survive the relay"
            );
            counted += usize::from(*carried);
            assert_eq!(
                member.relayed.taken(Duration::ZERO),
                counted,
                "{disposition:?} was counted wrongly"
            );
        }
    }

    /// A member that ends answers every offer it holds before its spool closes,
    /// and writes each answer down — so a caller asking after it has gone reads
    /// what became of its note rather than a refusal. An offer made after the end
    /// is refused with the end's own reason.
    #[test]
    fn a_member_that_ends_answers_every_offer_it_holds_and_a_late_caller_reads_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let member = member(dir.path());
        let answered = admitted(dir.path(), &note(Addressee::Worker));
        let untaken = admitted(dir.path(), &note(Addressee::Worker));
        member
            .conversation
            .take_within(Duration::from_secs(10))
            .expect("the first note reaches the conversation")
            .answer(Accepted::Queued);
        let refusal = Undelivered::ConversationCompleted {
            completion_reason: "its supervisor judged the task complete".to_string(),
        };
        member.ending.end(&refusal);

        assert_eq!(
            answered.wait().expect("a wait answers"),
            NoteDelivery::Accepted(Accepted::Queued),
            "a note the conversation answered was reported otherwise once the member ended"
        );
        assert_eq!(
            untaken.wait().expect("a wait answers"),
            NoteDelivery::Undelivered(refusal.clone()),
            "a note nothing took was not refused with the member's end"
        );
        match offer(dir.path(), &note(Addressee::Worker)) {
            NoteOffered::Undelivered(late) => assert_eq!(late, refusal),
            NoteOffered::Admitted(_) => panic!("a member that ended admitted a note"),
        }
        assert_eq!(member.ending.endpoint(), dir.path().join(NOTES_DIR));
    }

    /// An answer the member cannot write down is still given to the caller that
    /// is waiting; only a caller that asks after the member has gone loses it, and
    /// is answered from the spool's close instead.
    #[test]
    fn an_unwritable_answer_store_still_answers_the_live_caller() {
        let dir = tempfile::tempdir().expect("tempdir");
        // A file where the store's directory goes: every write into it fails.
        std::fs::write(dir.path().join(OFFERS_DIR), "occupied").expect("occupy the store");
        let member = member(dir.path());
        let live = admitted(dir.path(), &note(Addressee::Worker));
        let late = admitted(dir.path(), &note(Addressee::Worker));
        let id = OfferId::try_from(late.id().to_string()).expect("a minted id");
        member
            .conversation
            .take_within(Duration::from_secs(10))
            .expect("the live note reaches the conversation")
            .answer(Accepted::Queued);
        assert_eq!(
            live.wait().expect("a wait answers"),
            NoteDelivery::Accepted(Accepted::Queued),
            "a caller waiting was not answered because the answer could not be written"
        );
        let refusal = Undelivered::MemberSettled {
            outcome: "the member was condemned by its activity watchdog".to_string(),
        };
        member.ending.end(&refusal);
        assert_eq!(read_settled(dir.path(), &id), None);
        assert_eq!(
            late.wait().expect("a wait answers"),
            NoteDelivery::Undelivered(refusal),
            "a late caller was not answered from the member's close"
        );
    }

    /// A member with no endpoint is reported rather than waited on; and an
    /// endpoint nothing has bound is waited on only as long as the bus's bound,
    /// with the note taken back on the way out.
    #[test]
    fn a_member_that_never_takes_a_note_is_reported_rather_than_waited_on() {
        let dir = tempfile::tempdir().expect("tempdir");
        match offer(dir.path(), &note(Addressee::Worker)) {
            NoteOffered::Undelivered(Undelivered::NoConversation { reason }) => {
                assert!(reason.contains("binds no note endpoint"), "{reason}");
            }
            other => panic!("a member with no endpoint was answered {other:?}"),
        }

        std::fs::create_dir(dir.path().join(NOTES_DIR)).expect("an unbound spool");
        let silent = submit_within(
            dir.path(),
            &note(Addressee::Worker),
            Duration::from_millis(50),
        )
        .expect_err("a spool nothing is serving cannot take a note");
        assert!(
            matches!(&silent, Undelivered::NoConversation { reason }
                if reason.contains("was withdrawn")),
            "{silent:?}"
        );
        let left: Vec<_> = std::fs::read_dir(dir.path().join(NOTES_DIR))
            .expect("the spool")
            .flatten()
            .collect();
        assert!(left.is_empty(), "a refused note was left in the spool");
    }

    /// An endpoint a build before the offer protocol bound takes a bare note and
    /// answers it once: the note is still delivered, answered when it is, and
    /// there is nothing to take back.
    #[test]
    fn an_endpoint_that_takes_a_bare_note_is_still_delivered_to() {
        let dir = tempfile::tempdir().expect("tempdir");
        let inbox = onejudge::note::NoteInbox::new();
        let _spool = Spool::bind(dir.path().join(NOTES_DIR), &inbox).expect("a bare-note spool");
        let conversation = std::thread::spawn(move || {
            inbox
                .take_within(Duration::from_secs(10))
                .expect("the note reaches the conversation")
                .answer(Accepted::AtTurnEnd {
                    party: Party::Worker,
                });
            inbox
        });
        let offer = admitted(dir.path(), &note(Addressee::Worker));
        let _inbox = conversation.join().expect("the conversation");
        let offer = offer
            .withdraw()
            .expect_err("an answered note cannot be taken back");
        assert_eq!(
            offer.wait().expect("a wait answers"),
            NoteDelivery::Accepted(Accepted::AtTurnEnd {
                party: Party::Worker
            })
        );
    }

    /// An offer id is checked as it arrives — it names a file in the member's
    /// scratch — and every id this crate mints passes.
    #[test]
    fn an_offer_id_is_refused_unless_it_is_a_safe_file_name() {
        for minted in [OfferId::mint(), OfferId::mint()] {
            assert!(OfferId::try_from(minted.0.clone()).is_ok(), "{minted}");
        }
        assert_ne!(OfferId::mint(), OfferId::mint(), "two offers shared an id");
        for hostile in [
            String::new(),
            "../../escape".to_string(),
            "-leading".to_string(),
            "has space".to_string(),
            "x".repeat(MAX_OFFER_ID + 1),
        ] {
            assert!(OfferId::try_from(hostile.clone()).is_err(), "{hostile:?}");
            assert!(
                serde_json::from_value::<Request>(serde_json::json!({
                    "withdraw": {"offer": hostile}
                }))
                .is_err(),
                "a request naming {hostile:?} was read"
            );
        }
    }

    /// A turn announced while a note is with the conversation waits for its
    /// answer, so a note taken just before the announcement is attributed to the
    /// turn that carries it — and one still unanswered past the bound is not.
    #[test]
    fn a_turn_waits_for_a_note_already_handed_over_and_attributes_it_once() {
        let relayed = Arc::new(Relayed::default());
        let mut deliveries = Deliveries::of(Some(Arc::clone(&relayed)));
        assert!(
            !deliveries.carried_by_this_turn(),
            "nothing was handed over"
        );

        relayed.handing();
        let answering = {
            let relayed = Arc::clone(&relayed);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                relayed.answered(true);
            })
        };
        assert!(
            deliveries.carried_by_this_turn(),
            "the turn did not wait for the note the conversation had taken"
        );
        answering.join().expect("the answering thread");
        assert!(
            !deliveries.carried_by_this_turn(),
            "one note was attributed to two turns"
        );

        // A member with no seam attributes nothing.
        assert!(!Deliveries::of(None).carried_by_this_turn());
    }

    /// A member with no conversation is handed the addressed role too.
    #[test]
    fn a_note_to_a_member_with_no_conversation_still_names_its_addressee() {
        for addressee in [Addressee::Worker, Addressee::Supervisor, Addressee::Both] {
            let framed = framed(&note(addressee));
            assert!(
                framed.contains(&format!("addressed to: {}", addressee.as_str())),
                "{addressee:?} did not name itself: {framed}"
            );
            assert!(
                framed.contains("the migration has to be reversible"),
                "{addressee:?} did not carry the text: {framed}"
            );
        }
    }
}
