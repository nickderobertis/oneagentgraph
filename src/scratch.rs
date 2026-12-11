//! Scratch ownership, and reaping what a member left behind.
//!
//! The rules themselves — the ownership lock, descendant reaping, and the
//! successor contract — are stated once, in `docs/contract.md`'s liveness
//! sentence, and are not restated here: a copy of a contract is a copy that
//! drifts, and `tests/contract.rs` gates the document against this crate's own
//! constants rather than against prose. What this module adds is *why* each is
//! shaped the way it is. All three are ported from ai-orchestrator intact, and
//! each exists because a simpler rule destroyed live work:
//!
//! * **A recorded pid is not an identity.** This host's pid counter completes a
//!   full cycle in under a day while one member holds a recorded pid for the
//!   length of a turn, so a remembered number is a *slot*. Every pid this module
//!   acts on is carried as a [`ProcessIdentity`] — the number paired with the
//!   kernel's start token for the process holding it — and re-checked
//!   immediately before each signal.
//! * **A recorded pid cannot decide a sweep.** The pid inside a member's scratch
//!   dies the moment the member's own process does, while the run is still
//!   reaping its tree and reading its report out of that same directory. So a
//!   sweeper reclaims a directory only when a *non-blocking exclusive* kernel
//!   lock on [`OWNER_LOCK_FILE`] is granted — the kernel's own answer to "can
//!   anything still be using this?", spelled `flock` on POSIX and `LockFileEx`
//!   on Windows — **and** the recorded identity no longer names a live process.
//!   Anything the proof does not clear is retained, not removed.
//! * **Ownership of a descendant is proven, not inferred.** The kernel fixes a
//!   process's environment at `exec`, so [`SCRATCH_ENV`] is a stamp no
//!   descendant can shed — including one reparented to init, which no walk from
//!   the member's own pid would ever reach.
//!
//! Both proofs are per-platform, and neither is `/proc`. Linux reads the start
//! token out of `/proc/<pid>/stat` and the stamp out of `/proc/<pid>/environ`;
//! Darwin has no `/proc` at all and answers the same two questions through
//! `libproc` and `KERN_PROCARGS2`. Reading the Linux path on Darwin is not a
//! degraded answer but a wrong one — every identity reports dead, so no
//! directory is ever pinned and a live run's scratch is free for the taking.
//!
//! Windows has none of the four POSIX facilities the rules were written on, so
//! each is answered by the equivalent that preserves the same safety property:
//!
//! | rule | POSIX | Windows |
//! | --- | --- | --- |
//! | ownership lock | `flock(LOCK_EX \| LOCK_NB)` | `LockFileEx(EXCLUSIVE \| FAIL_IMMEDIATELY)` |
//! | start token | `/proc/<pid>/stat`, `libproc` | `GetProcessTimes` creation time |
//! | tree membership | an environment stamp fixed at `exec` | a job object every child joins |
//! | teardown | `SIGTERM`, grace, `SIGKILL` | a cancel token, grace, `TerminateJobObject` |
//!
//! The first two are the same guarantee by another name. The other two are the
//! two places the guarantee is *not* identical, and a consumer supervising on
//! Windows should know which:
//!
//! * **The ask is not a signal.** `SIGTERM`-then-`SIGKILL` is an ask followed by
//!   a compulsion, and nothing sent to a job object can be declined — so what
//!   asks on Windows is the caller's own cancel token, and `reap_after_cancel`
//!   is where it is given the grace POSIX spends between its two signals. What a
//!   caller of [`reap`] is promised — nothing stamped for this scratch is still
//!   running when it returns — is unchanged.
//! * **A group is created by its launcher**, not fixed at `exec`. So a scratch
//!   nobody launched into has no group to find, and [`stamped_for`] reports
//!   nothing rather than guessing — the direction that retains a directory
//!   rather than killing something still using it.
//!
//! On a platform that is neither, there is no kernel lock to degrade *to*: a
//! claim is granted on the directory's own existence, and taking it proves
//! nothing, so [`reclaimable`] retains every directory and reaping falls back to
//! the child the supervisor holds. That is the safe direction of each answer —
//! nothing is reported live that cannot be *proven* live, and nothing is
//! reclaimed or killed on an unproven one.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::Duration;

use crate::error::Error;
use crate::liveness::OWNER_LOCK_FILE;

/// The variable every member process is launched with, naming the scratch
/// directory it belongs to.
///
/// This is the ownership evidence teardown asks for: the kernel fixes an
/// environment at `exec`, so a descendant cannot shed it, and it is what reaches
/// one whose parent has already exited.
pub const SCRATCH_ENV: &str = "ONEAGENTGRAPH_SCRATCH_DIR";

/// The prefix every scratch directory this crate creates carries, so a sweep can
/// tell its own leavings from a neighbour's work.
pub const SCRATCH_PREFIX: &str = "oneagentgraph-";

/// How long an ask is given to be answered before the tree is compelled to end.
///
/// One period per teardown, both platforms, and never twice. Short, because
/// everything it is spent on has already been asked to stop, and long enough
/// that an engine polling its cancel token answers well inside it instead of
/// being destroyed mid-turn — which is the only reason a compulsion waits at
/// all.
#[cfg(any(unix, windows))]
const GRACE: Duration = Duration::from_millis(200);

/// What the caller has already done about this tree before asking for it to end.
///
/// Carried in rather than assumed, because the two platforms do not make the ask
/// in the same layer — see [`reap_after_cancel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ask {
    Nothing,
    Cancelled,
}

/// A pid paired with the kernel's start token for the process holding it.
///
/// Two processes that reuse one number never share a start token, so this
/// answers "is that still the same process?" — the question a bare pid cannot.
// llmlint: ignore-block[invalid_states_unrepresentable] both fields are
// deliberately unvalidated, because this type is a *record* of two numbers read
// back off disk rather than a claim about them. The pair is the whole of
// `owner.lock`'s format — `docs/contract.md` names it "pid-with-start-token" —
// and narrowing either field would change a serialized contract to describe a
// state nothing acts on. Nothing here trusts a value: the only reader is
// [`is_live`], which asks the kernel for the token `pid` holds *now* and
// compares, so an out-of-range pid and an absent token both answer "not live"
// by the same path a stale one does. That is also the direction that retains a
// directory rather than reclaiming one still in use, and
// `an_identity_answers_for_the_process_it_was_taken_from` holds it against a
// pid that cannot exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProcessIdentity {
    /// The process id.
    pub pid: i32,
    /// The kernel's start token for the process that held it when this identity
    /// was taken.
    pub start_token: u64,
}
// llmlint: ignore-end[invalid_states_unrepresentable]

/// A scratch directory this process owns for as long as it holds the handle.
///
/// The lock is released, and the directory removed, when this value is dropped —
/// which is also the instant a sweeper's non-blocking acquisition starts
/// succeeding.
#[derive(Debug)]
pub struct Owned {
    path: PathBuf,
    lock: Option<File>,
    keep: bool,
}

impl Owned {
    /// Claim `path` as scratch, creating it and recording who owns it.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidConfig`] when the directory or its lock cannot be
    /// created, or when something else already holds the lock.
    pub fn claim(path: impl Into<PathBuf>) -> Result<Self, Error> {
        let path = path.into();
        std::fs::create_dir_all(&path).map_err(|err| {
            Error::InvalidConfig(format!("cannot create scratch {}: {err}", path.display()))
        })?;
        let lock_path = path.join(OWNER_LOCK_FILE);
        let mut lock = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&lock_path)
            .map_err(|err| {
                Error::InvalidConfig(format!("cannot open {}: {err}", lock_path.display()))
            })?;
        if !try_lock_exclusive(&lock) {
            return Err(Error::InvalidConfig(format!(
                "{} is already owned by a live process",
                path.display()
            )));
        }
        let identity = own_identity();
        let _ = writeln!(lock, "{} {}", identity.pid, identity.start_token);
        let _ = lock.flush();
        Ok(Self {
            path,
            lock: Some(lock),
            keep: false,
        })
    }

    /// Where the scratch is.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Keep the directory on drop instead of removing it.
    ///
    /// A detached run hands its scratch to the process that outlives it — the
    /// successor contract — so the launcher must not take it away on the way
    /// out.
    pub fn keep(&mut self) {
        self.keep = true;
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        self.lock.take();
        if !self.keep {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

/// Whether a scratch directory can be reclaimed, and why not when it cannot.
///
/// `Ok(())` means both proofs cleared: nothing holds the lock, and the recorded
/// identity no longer names a live process. Everything else is retained with the
/// reason, because a sweep that guesses destroys live work and its evidence.
///
/// # Errors
///
/// The reason the directory is retained, phrased for an operator reading a sweep
/// report.
pub fn reclaimable(path: &Path) -> Result<(), String> {
    let lock_path = path.join(OWNER_LOCK_FILE);
    let Ok(lock) = File::open(&lock_path) else {
        // A directory predating the lock, or one whose lock cannot be opened on
        // its own terms — symlinked, unreadable. Neither authorizes removal.
        return Err(format!(
            "{} has no readable {OWNER_LOCK_FILE}",
            path.display()
        ));
    };
    // Acquiring the lock is only evidence where the kernel backs it. Where it
    // does not, taking it says nothing about who else is working here — and
    // `Owned::claim` is granted for exactly that reason, so reading its success
    // as "nobody holds this" would let a sweep delete a live run's scratch. The
    // two questions want opposite answers from the same missing facility: a
    // claim proceeds, a sweep does not.
    if !LOCK_PROVES_OWNERSHIP {
        return Err(format!(
            "{} cannot be proven unused on this platform, so it is retained",
            path.display()
        ));
    }
    if !try_lock_exclusive(&lock) {
        return Err(format!("{} is still locked by its owner", path.display()));
    }
    match recorded_identity(&lock_path) {
        Some(identity) if is_live(identity) => Err(format!(
            "{} records pid {} which is still that process",
            path.display(),
            identity.pid
        )),
        _ => Ok(()),
    }
}

/// One member's process tree, grouped so that it can be torn down whole.
///
/// The tree is what has to end, not the child this process happens to hold: a
/// member is `onejudge`, which spawns `oneharness`, which spawns the paid
/// provider — and killing the first leaves the other two running, still holding
/// the pipes this supervisor is reading and still billing whoever owns the
/// subscription.
///
/// The two platforms prove membership by opposite means, and a [`Group`] is the
/// one seam that hides the difference:
///
/// * **POSIX** — the group *is* the [`SCRATCH_ENV`] stamp. The kernel fixes an
///   environment at `exec`, so every descendant carries it whether or not its
///   parent is still alive, and joining is nothing more than carrying the stamp
///   into the spawn.
/// * **Windows** — the group is a **job object**. There is no environment a
///   sweeper can read out of another process here, and no process group to
///   signal; a job is the kernel's own answer to "everything this process
///   started", it holds a descendant whose parent has already exited, and
///   `TerminateJobObject` ends the whole tree at once.
///
/// Dropping a group is *not* nothing on Windows: the job is created
/// `KILL_ON_JOB_CLOSE`, so a supervisor that panics or is killed outright takes
/// its member's tree with it rather than leaking a paid harness.
#[derive(Debug)]
pub struct Group {
    /// The scratch this group belongs to, which is also its name.
    scratch: PathBuf,
    /// What the platform holds the group open with.
    inner: platform::Group,
}

impl Group {
    /// Open the group `scratch` names, creating whatever proves membership.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidConfig`] when the platform's grouping facility cannot be
    /// created. A member launched outside its group is one a cancel cannot
    /// reach, so this refuses rather than proceeding ungrouped.
    pub fn open(scratch: &Path) -> Result<Self, Error> {
        // What every process of the group is stamped with: a sealed member's
        // scratch is inside its domain's live area, and that is the directory
        // its processes answer for. The platform's group is opened under the
        // same directory, because it is the one [`work`] and [`reap`] look a
        // group up by: on Windows the group is a job named after it, and one
        // named after the state directory instead left a sealed member's tree
        // where neither could find it — its stall never condemned and its
        // leftovers never reaped.
        let stamp = crate::sealed::stamp(scratch);
        Ok(Self {
            inner: platform::Group::open(&stamp)?,
            scratch: stamp,
        })
    }

    /// Spawn `command` inside this group, so everything it starts joins too.
    ///
    /// # Errors
    ///
    /// Whatever [`Command::spawn`] reports, and — on a platform that has to put
    /// the child in the group *before* it runs — the failure to do so. A child
    /// that started but could not be grouped is killed rather than returned.
    pub fn spawn(&self, command: &mut Command) -> std::io::Result<Child> {
        self.prepare(command)?;
        let mut child = command.spawn()?;
        match self.adopt(&child) {
            Ok(_) => Ok(child),
            // A member running unsupervised is worse than one that never
            // started: a harness no cancel can reach keeps billing.
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(err)
            }
        }
    }

    /// The half of joining a group that has to happen *before* the fork.
    ///
    /// Split out of [`Group::spawn`] because a caller that does not own the
    /// `spawn` call needs the same two moments in the same order —
    /// [`crate::judge`] hands them to onejudge's `SpawnHook`, whose two methods
    /// are exactly this split, for exactly this reason.
    ///
    /// The [`SCRATCH_ENV`] stamp is applied here rather than by each caller
    /// because on POSIX the stamp **is** the group: a command that reaches the
    /// kernel without it is outside the group no matter what this returns.
    ///
    /// # Errors
    ///
    /// Whatever the platform reports when a command cannot be configured for its
    /// group; the spawn is then refused rather than made ungrouped.
    pub(crate) fn prepare(&self, command: &mut Command) -> std::io::Result<()> {
        command.env(SCRATCH_ENV, self.scratch.display().to_string());
        self.inner.prepare(command)
    }

    /// The half that has to happen *after* the process exists, answering the
    /// name of the group it was placed in.
    ///
    /// The name is the scratch directory, which is what a group is called on
    /// both platforms — [`stamped_for`] and [`reap`] take exactly this string,
    /// so a record of it is a record something else can act on.
    ///
    /// For a caller that spawned the child itself — [`Group::spawn`], and
    /// [`crate::judge`]'s hook, where onejudge starts a bare `oneharness run`
    /// this crate is the first to contain. It owns the moment that child starts
    /// running, and it is handing over a process nobody else has claimed.
    ///
    /// A caller that only *observes* somebody else's spawn wants [`Group::join`],
    /// and the two differ by more than the resume — see there.
    ///
    /// # Errors
    ///
    /// Whatever the platform reports when a live process cannot be put in the
    /// group. The caller kills the child rather than running it ungrouped.
    pub(crate) fn adopt(&self, child: &Child) -> std::io::Result<String> {
        self.inner.attach(child)?;
        self.inner.start(child)?;
        Ok(self.scratch.display().to_string())
    }

    /// [`Group::adopt`] for a child **another supervisor has already contained**,
    /// and without the resume: the process joins this group and is left exactly
    /// as it was found.
    ///
    /// What a spawn *hook* wants, and every harness a `kind: oneharness` member
    /// runs arrives through one: oneharness spawns it into containment of its
    /// own and hands this crate the still-suspended child. Two things follow from
    /// that, and both are Windows-only.
    ///
    /// A caller that did not start the child does not own the moment it runs, so
    /// resuming here would race the spawner's own thread enumeration — which is
    /// the resume this does not do.
    ///
    /// And a child that is already in a job cannot simply be added to a second
    /// one: the assignment *nests*, so the group's own job would become a child
    /// of the spawner's, and a job has exactly one parent. The platform therefore
    /// gives each such child a job of its own, recorded for this scratch
    /// alongside the group's. Nothing about the group's name changes — every job
    /// a second process may open is still derived from this directory.
    ///
    /// # Errors
    ///
    /// Whatever the platform reports when a live process cannot be put in the
    /// group. The caller refuses the member rather than running it ungrouped.
    pub(crate) fn join(&self, child: &Child) -> std::io::Result<String> {
        self.inner.join(child)?;
        Ok(self.scratch.display().to_string())
    }

    /// Terminate every live process in this group, and say how many.
    pub fn terminate(&self) -> usize {
        self.inner.terminate(&self.scratch)
    }

    /// [`Group::terminate`], running `between` at the moment after the group's
    /// membership is read and before its job is ended.
    ///
    /// Exists for the suite alone: a process that starts in that window is the
    /// case the terminate has to cover, and nothing else can hold the window open.
    #[cfg(all(windows, feature = "test-doubles"))]
    ///
    /// Answers the count [`Group::terminate`] would, and the processes the
    /// group's own job still lists the instant the terminate returned: read here
    /// because a reader that goes through the record gives them time to finish.
    #[must_use]
    pub fn terminate_pausing(&self, between: &dyn Fn()) -> (usize, Vec<u32>) {
        self.inner.terminate_pausing(between)
    }
}

/// The identity a scratch directory's lock file records.
///
/// A lock file is external input — a scratch directory is on disk, and anything
/// with write access to it can put a number here — so the pid is range-checked
/// rather than merely parsed. Only a *positive* pid names a process on either
/// platform, and the two ways a non-positive one would be read are both bad: on
/// POSIX a negative pid is how `kill` addresses a whole process group, and on
/// Windows it would be widened into an unrelated but perfectly real pid. Neither
/// path is reachable from here today — this identity only ever reaches
/// [`is_live`] — but the number is rejected at the boundary rather than trusted
/// to stay unreachable.
///
/// The shape is checked as strictly as the number. [`Owned::claim`] writes
/// exactly two fields, so a file carrying anything after them is one this crate
/// did not write — and reading the first two numbers out of it anyway would take
/// a stranger's word for who owns the directory.
///
/// A record that fails any of this proves nothing about a live process, which
/// leaves the lock as the only proof; see [`reclaimable`] for what that decides.
//
// llmlint: ignore-block[changed_behavior_has_e2e] the range check has no journey
// because no journey can reach it. Its only caller is [`reclaimable`], which
// `oneagentgraph sweep` does drive end to end — but only over lock files this
// crate itself wrote, and `Owned::claim` cannot write one of these. Reaching it
// through the verb would mean forging a lock file in a swept directory and
// asserting that nothing happened, which is a unit test with a subprocess
// wrapped around it rather than a journey. What the boundary is worth holding is
// held below — both that a non-positive record is refused and that the refusal
// is a range check rather than a blanket one — and the sweep journeys in
// tests/e2e/liveness.rs hold what an operator can actually reach.
fn recorded_identity(lock_path: &Path) -> Option<ProcessIdentity> {
    let recorded = std::fs::read_to_string(lock_path).ok()?;
    let mut parts = recorded.split_whitespace();
    let pid: i32 = parts.next()?.parse().ok()?;
    let start_token = parts.next()?.parse().ok()?;
    if pid <= 0 || parts.next().is_some() {
        return None;
    }
    Some(ProcessIdentity { pid, start_token })
}
// llmlint: ignore-end[changed_behavior_has_e2e]

/// Which slots of a zeroed `proc_listallpids` buffer hold pids: every non-zero
/// one, read to the buffer's end.
///
/// This is the decision Darwin's listing needs made, separated from the call so
/// it is proven on every host rather than only on the one that can make it. No
/// length from the call's return value reaches it — see `platform::all_pids` for
/// why. A slot the kernel did not fill still holds the `0` it was zeroed to, and
/// `0` is no process any signal may name, so dropping it drops nothing real.
#[cfg_attr(
    not(target_vendor = "apple"),
    allow(
        dead_code,
        reason = "only Darwin's listing calls this outside its tests"
    )
)]
fn listed_pids(buffer: &[std::ffi::c_int]) -> Vec<i32> {
    buffer.iter().copied().filter(|pid| *pid > 0).collect()
}

/// How long one tick of Darwin's CPU counters is: `numer / denom` nanoseconds,
/// the shape `mach_timebase_info` reports it in.
///
/// `proc_taskinfo` charges CPU in Mach absolute-time ticks rather than in
/// nanoseconds. The two agree on Intel, where a tick is one nanosecond, and
/// nowhere else: at Apple Silicon's 24 MHz a tick is 125/3 ns, and reading it as
/// one nanosecond charged a worker spinning a whole core about 2.4% of one. That
/// is what classed it idle (see `platform::timebase` for where it comes from).
#[cfg_attr(
    not(target_vendor = "apple"),
    allow(
        dead_code,
        reason = "only Darwin's CPU reading calls this outside its tests"
    )
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Timebase {
    numer: NonZeroU64,
    denom: NonZeroU64,
}

#[cfg_attr(
    not(target_vendor = "apple"),
    allow(
        dead_code,
        reason = "only Darwin's CPU reading calls this outside its tests"
    )
)]
impl Timebase {
    /// The timebase of a counter that ticks `hz` times a second, in lowest
    /// terms, or `None` for a frequency no counter can have.
    fn of_frequency(hz: u64) -> Option<Self> {
        const NANOS_PER_SECOND: u64 = 1_000_000_000;
        let (mut a, mut b) = (NANOS_PER_SECOND, hz);
        while b != 0 {
            (a, b) = (b, a % b);
        }
        // `a` divides both, so neither quotient is zero unless `hz` was.
        Some(Self {
            numer: NonZeroU64::new(NANOS_PER_SECOND / a)?,
            denom: NonZeroU64::new(hz / a)?,
        })
    }

    /// `ticks` of this timebase, in whole microseconds.
    ///
    /// Widened before multiplying, because a lifetime's CPU total times a
    /// numerator overflows a `u64` long before the microseconds it stands for
    /// do. A total too large for a `u64` even as microseconds saturates, as every
    /// other sum in this reading does.
    fn micros(self, ticks: u64) -> u64 {
        let micros = u128::from(ticks) * u128::from(self.numer.get())
            / (u128::from(self.denom.get()) * 1_000);
        u64::try_from(micros).unwrap_or(u64::MAX)
    }
}

#[cfg(unix)]
mod platform {
    #[cfg(target_vendor = "apple")]
    use std::ffi::c_int;
    use std::fs::File;
    use std::os::unix::io::AsRawFd as _;

    use super::ProcessIdentity;

    /// Take a non-blocking exclusive `flock`, reporting whether it was granted.
    ///
    /// `flock` is an interruptible call, so a signal delivered while it runs
    /// answers `EINTR` — "ask again", not "somebody else holds this". Reporting
    /// that as contention is how a busy host makes a free directory look owned,
    /// and this crate is one that runs many processes at once. Only a real
    /// refusal is a refusal.
    pub fn try_lock_exclusive(file: &File) -> bool {
        loop {
            // SAFETY: `flock` takes a file descriptor this process owns for the
            // lifetime of the borrow, and reports failure through its return
            // value.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return true;
            }
            if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return false;
            }
        }
    }

    /// Every live process carrying `stamp`, **or a scratch below it**, as its
    /// scratch directory.
    ///
    /// This is the evidence, not a heuristic: the kernel fixes an environment at
    /// `exec`, so a descendant reparented to init still answers for the member
    /// that started it.
    ///
    /// The "or below" is what makes a *run* answerable for its members. A member
    /// is stamped with its own scratch, `<run>/members/<name>`, and nothing is
    /// ever stamped with the run directory itself — so an exact match asked
    /// `cancel RUN --mode kill` to find processes that by construction do not exist,
    /// and it reported a cancelled run while every member kept going. The
    /// comparison is on path components, not bytes: `<run>-2` is not below
    /// `<run>`.
    pub fn stamped_for(stamp: &str) -> Vec<ProcessIdentity> {
        let prefix = format!("{}=", super::SCRATCH_ENV);
        let mut found: Vec<ProcessIdentity> = enumerate(&prefix, stamp);
        found.sort();
        found
    }

    /// The kernel's start token for `pid`: a value fixed when that process
    /// started, so a recycled number carries a different one.
    ///
    /// `None` means this platform cannot prove the identity — see [`is_live`]
    /// for what a caller does with that.
    #[cfg(target_os = "linux")]
    pub fn start_token(pid: i32) -> Option<u64> {
        // Field 22 of `/proc/<pid>/stat`, the jiffies since boot at which the
        // process started. Parsed from after the last `)` because field 2 is the
        // executable name in parentheses and may itself contain spaces and
        // parentheses.
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let tail = &stat[stat.rfind(')')? + 1..];
        tail.split_whitespace().nth(19)?.parse().ok()
    }

    /// How much CPU `pid` has been charged so far, **in microseconds**.
    ///
    /// One unit on every platform, because the rule this feeds is a rate — see
    /// [`Work::worked`] — and a rate has to be in something. Which unit
    /// matters less than that all three agree on it: microseconds is finer than
    /// the threshold can resolve over any window this is sampled at, so the two
    /// platforms counting below it round away nothing the rule can see, and the
    /// one counting above it converts exactly.
    #[cfg(target_os = "linux")]
    pub fn consumed(pid: i32) -> Option<u64> {
        // Fields 14 and 15 of `/proc/<pid>/stat`: the user and system time this
        // process has been charged, in the kernel's own ticks. Parsed from after
        // the last `)` for the reason [`start_token`] gives — field 2 is an
        // executable name that may itself contain spaces and parentheses.
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let tail = &stat[stat.rfind(')')? + 1..];
        let mut fields = tail.split_whitespace();
        let user: u64 = fields.nth(11)?.parse().ok()?;
        let system: u64 = fields.next()?.parse().ok()?;
        Some(
            user.saturating_add(system)
                .saturating_mul(micros_per_tick()?),
        )
    }

    /// How long one of those ticks is, asked of the platform rather than assumed.
    ///
    /// It is a hundred per second on every ordinary Linux build, but it is an
    /// ABI constant of the *platform* rather than of the kernel — 1024 on alpha,
    /// and settable elsewhere — so it is read. A platform that will not answer,
    /// or answers something a tick cannot be, yields no reading rather than one
    /// in a unit nobody checked: an unreadable process counts as nothing, exactly
    /// as it does when `/proc` cannot be parsed, and that is the direction that
    /// still condemns a wedged member.
    // llmlint: ignore-block[changed_behavior_has_e2e] no journey can reach the
    // refusal below: `sysconf(_SC_CLK_TCK)` is a constant of any host that can
    // run this suite. It degrades to the reading-less path a `/proc` parse
    // failure already takes, which the journeys do cover.
    #[cfg(target_os = "linux")]
    fn micros_per_tick() -> Option<u64> {
        // SAFETY: `sysconf` reads a constant of the running platform into its
        // return value; nothing is borrowed and nothing is written.
        let per_second = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok()?;
        (1..=1_000_000)
            .contains(&per_second)
            .then(|| 1_000_000 / per_second)
    }
    // llmlint: ignore-end[changed_behavior_has_e2e]

    /// The same reading from `libproc`, for the platform with no `/proc` to read
    /// it out of.
    ///
    /// `proc_taskinfo` counts in Mach absolute-time ticks, converted here
    /// through the host's timebase — see [`timebase`]. A tick is at most tens of
    /// nanoseconds, which is precise enough to see the bookkeeping wake-ups of an otherwise parked harness — a resolution the
    /// Linux counter does not have. That difference is why this reading is no
    /// longer compared for *equality* anywhere: a rule that asked whether the
    /// number moved at all read the same idle member as busy here and idle
    /// there, and coarsening this counter to hide that was calibrating a rule
    /// whose shape was wrong. [`Work::worked`] asks how *fast* it moved
    /// instead, and this reports the same microseconds every platform does.
    #[cfg(target_vendor = "apple")]
    pub fn consumed(pid: i32) -> Option<u64> {
        let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
        let size = c_int::try_from(std::mem::size_of::<libc::proc_taskinfo>()).ok()?;
        // SAFETY: `proc_pidinfo` fills at most `size` bytes of the buffer, which
        // is a live `proc_taskinfo` this frame owns, and reports how many it
        // wrote. A short write is rejected below rather than read.
        let written = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTASKINFO,
                0,
                std::ptr::from_mut(&mut info).cast(),
                size,
            )
        };
        if written != size {
            return None;
        }
        Some(timebase()?.micros(info.pti_total_user.saturating_add(info.pti_total_system)))
    }

    /// The rate `proc_taskinfo`'s counters tick at, read once per process.
    ///
    /// Read from `hw.tbfrequency` rather than from `mach_timebase_info`, because
    /// only the first describes those counters in every process that can read
    /// them. The counters are the kernel's own: XNU fills `pti_total_user` and
    /// `pti_total_system` from its recount totals in native absolute-time units
    /// (`fill_taskprocinfo`, `osfmk/kern/bsd_kern.c`), whatever architecture the
    /// asking process was built for. `mach_timebase_info` describes the asking
    /// process's *own* clock, and under Rosetta that clock is translated: Apple's
    /// "Addressing architectural differences in your macOS code" says the value
    /// `mach_absolute_time` returns "is different for native and translated
    /// processes", so an x86_64 build there would be handed a timebase for a
    /// clock the counters do not tick in. `hw.tbfrequency` is answered by
    /// `sysctl_tbfrequency` (`bsd/kern/kern_mib.c`), which returns the hardware
    /// timebase frequency with no branch on the caller — 24 MHz on Apple
    /// Silicon, native or translated, and 1 GHz on Intel, where a tick is a
    /// nanosecond.
    ///
    /// A host that will not answer yields no reading rather than one in a unit
    /// nobody checked, for the reason `micros_per_tick` gives on Linux.
    // llmlint: ignore-block[changed_behavior_has_e2e] no journey can reach the
    // refusal below: `hw.tbfrequency` is a constant of any Darwin host that can
    // run this suite. It degrades to the reading-less path a failed
    // `proc_pidinfo` already takes.
    #[cfg(target_vendor = "apple")]
    fn timebase() -> Option<super::Timebase> {
        static TIMEBASE: std::sync::OnceLock<Option<super::Timebase>> = std::sync::OnceLock::new();
        *TIMEBASE.get_or_init(|| {
            let mut hz: u64 = 0;
            let mut size = std::mem::size_of::<u64>();
            // SAFETY: `sysctlbyname` writes at most `size` bytes into `hz`, a
            // live `u64` this frame owns, and reports how many it wrote in
            // `size`; a short write is rejected below rather than read. The name
            // is a NUL-terminated literal, and nothing is written to the kernel.
            let status = unsafe {
                libc::sysctlbyname(
                    c"hw.tbfrequency".as_ptr(),
                    std::ptr::from_mut(&mut hz).cast(),
                    &mut size,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if status != 0 || size != std::mem::size_of::<u64>() {
                return None;
            }
            super::Timebase::of_frequency(hz)
        })
    }
    // llmlint: ignore-end[changed_behavior_has_e2e]

    /// No CPU accounting to be had here, so a member's silence is judged by its
    /// stream alone — the behaviour every platform had before this reading
    /// existed.
    #[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
    pub fn consumed(_pid: i32) -> Option<u64> {
        None
    }

    /// Read independently twice: enumeration, exec-time argument reads and
    /// identity reads can each miss a live process for one look. No membership
    /// survives this call, and only a successfully read start token is returned.
    #[cfg(any(target_os = "linux", target_vendor = "apple"))]
    fn enumerate(prefix: &str, stamp: &str) -> Vec<ProcessIdentity> {
        let mut found = Vec::new();
        for _ in 0..2 {
            for pid in read_pids() {
                let Some(block) = read_args(pid) else {
                    continue;
                };
                if carries(&block, prefix, stamp) {
                    if let Some(start_token) = read_start_token(pid) {
                        found.push(ProcessIdentity { pid, start_token });
                    }
                }
            }
        }
        found.sort();
        found.dedup();
        found
    }

    #[cfg(target_os = "linux")]
    fn all_pids() -> Vec<i32> {
        std::fs::read_dir("/proc")
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.file_name().to_string_lossy().parse().ok())
            .collect()
    }

    #[cfg(target_os = "linux")]
    fn process_args(pid: i32) -> Option<Vec<u8>> {
        std::fs::read(format!("/proc/{pid}/environ")).ok()
    }

    #[cfg(any(target_os = "linux", target_vendor = "apple"))]
    fn read_pids() -> Vec<i32> {
        let pids = all_pids();
        #[cfg(feature = "test-doubles")]
        let pids: Vec<i32> = pids
            .into_iter()
            .filter(|pid| {
                !super::activity_fixture::miss(*pid, super::activity_fixture::Kind::Enumeration)
            })
            .collect();
        #[cfg(test)]
        let pids: Vec<i32> = pids
            .into_iter()
            .filter(|pid| !miss(*pid, Miss::Enumeration))
            .collect();
        pids
    }

    #[cfg(any(target_os = "linux", target_vendor = "apple"))]
    fn read_args(pid: i32) -> Option<Vec<u8>> {
        #[cfg(all(
            feature = "test-doubles",
            any(target_os = "linux", target_vendor = "apple")
        ))]
        if super::activity_fixture::miss(pid, super::activity_fixture::Kind::Arguments) {
            return None;
        }
        #[cfg(test)]
        if miss(pid, Miss::Arguments) {
            return None;
        }
        process_args(pid)
    }

    #[cfg(any(target_os = "linux", target_vendor = "apple"))]
    fn read_start_token(pid: i32) -> Option<u64> {
        #[cfg(all(
            feature = "test-doubles",
            any(target_os = "linux", target_vendor = "apple")
        ))]
        if super::activity_fixture::miss(pid, super::activity_fixture::Kind::StartToken) {
            return None;
        }
        #[cfg(test)]
        if miss(pid, Miss::StartToken) {
            return None;
        }
        start_token(pid)
    }

    #[cfg(all(test, any(target_os = "linux", target_vendor = "apple")))]
    #[derive(Clone, Copy, PartialEq)]
    enum Miss {
        Arguments,
        StartToken,
        Enumeration,
    }

    #[cfg(all(test, any(target_os = "linux", target_vendor = "apple")))]
    std::thread_local! {
        static MISS: std::cell::Cell<Option<(i32, Miss)>> = const { std::cell::Cell::new(None) };
        static ON_MISS: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    }

    #[cfg(all(test, any(target_os = "linux", target_vendor = "apple")))]
    fn miss(pid: i32, kind: Miss) -> bool {
        MISS.with(|slot| {
            if slot.get() == Some((pid, kind)) {
                slot.set(None);
                ON_MISS.with(|callback| {
                    if let Some(exit) = callback.borrow_mut().take() {
                        exit();
                    }
                });
                true
            } else {
                false
            }
        })
    }

    /// The kernel's start token for `pid`, from `libproc`: the wall-clock time
    /// at which that process started, in microseconds.
    ///
    /// Darwin has no `/proc`, and reading the Linux path here is what reported
    /// every identity as dead — a scratch directory nobody could pin, because
    /// the proof it rests on was never available.
    #[cfg(target_vendor = "apple")]
    pub fn start_token(pid: i32) -> Option<u64> {
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = c_int::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
        // SAFETY: `proc_pidinfo` fills at most `size` bytes of the buffer, which
        // is a live `proc_bsdinfo` this frame owns, and reports how many it
        // wrote. A short write is rejected below rather than read.
        let written = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                std::ptr::from_mut(&mut info).cast(),
                size,
            )
        };
        if written != size {
            return None;
        }
        // Both halves, because the seconds alone cannot separate two runs of a
        // recycled number inside one second — which is exactly the window a
        // busy host recycles pids in.
        Some(
            info.pbi_start_tvsec
                .saturating_mul(1_000_000)
                .saturating_add(info.pbi_start_tvusec),
        )
    }

    /// Every pid on the host, as `libproc` reports them.
    ///
    /// The answer's *length* is deliberately not taken from what the call
    /// returns. Apple's `libproc.c` (xnu, `libsyscall/wrappers/libproc/libproc.c`)
    /// returns `numpids / sizeof(int)` — a count of pids — yet both that reading
    /// and "the bytes those pids fill" are in circulation, as `onevcs` notes on
    /// its own `live_pids` (`crates/onevcs/src/processes.rs`). The two differ by
    /// four: dividing the count by `size_of::<i32>()` again is what kept only the
    /// newest quarter of a listing the kernel writes newest first, so a
    /// long-lived stamped tree fell out of sight once enough newer processes
    /// existed, and `launchd` never appeared at all. Neither reading is settled
    /// here: the buffer is sized from the larger one, zeroed before the call, and
    /// handed whole to [`super::listed_pids`], which keeps the slots the kernel
    /// filled.
    #[cfg(target_vendor = "apple")]
    fn all_pids() -> Vec<i32> {
        // SAFETY: a null buffer asks `proc_listallpids` for the size it needs
        // rather than writing anything.
        let needed = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        let Ok(needed) = usize::try_from(needed) else {
            return Vec::new();
        };
        // One slot per unit of the larger reading, and room to spare, because
        // processes start between the two calls and the kernel silently leaves
        // out what does not fit.
        let mut pids = vec![0 as c_int; needed + 64];
        let Ok(size) = c_int::try_from(std::mem::size_of_val(pids.as_slice())) else {
            return Vec::new();
        };
        // SAFETY: the buffer is `size` bytes of live, owned, zeroed memory, and
        // the call borrows it for its duration alone.
        let filled = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
        if filled < 0 {
            return Vec::new();
        }
        super::listed_pids(&pids)
    }

    /// One process's `KERN_PROCARGS2` block, when this process may read it.
    ///
    /// A process owned by another user answers `EPERM`, which is not an error
    /// worth reporting: it cannot be one this run stamped.
    #[cfg(target_vendor = "apple")]
    fn process_args(pid: i32) -> Option<Vec<u8>> {
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        let mut needed: libc::size_t = 0;
        // SAFETY: a null output buffer asks for the size the answer needs. `mib`
        // is a live array of the length passed alongside it.
        let sized = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                3,
                std::ptr::null_mut(),
                std::ptr::from_mut(&mut needed),
                std::ptr::null_mut(),
                0,
            )
        };
        if sized != 0 || needed == 0 {
            return None;
        }
        let mut block = vec![0u8; needed];
        // SAFETY: `block` is `needed` bytes of live, owned, initialised memory,
        // and `needed` is updated to what was actually written.
        let read = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                3,
                block.as_mut_ptr().cast(),
                std::ptr::from_mut(&mut needed),
                std::ptr::null_mut(),
                0,
            )
        };
        if read != 0 {
            return None;
        }
        block.truncate(needed);
        Some(block)
    }

    /// No way to prove an identity here, so none is claimed. [`is_live`] reports
    /// nothing live, which retains a directory rather than reclaiming one that
    /// may still be in use.
    #[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
    pub fn start_token(_pid: i32) -> Option<u64> {
        None
    }

    /// No way to enumerate a stamped process here, so reaping falls back to the
    /// child this process holds directly.
    #[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
    fn enumerate(_prefix: &str, _stamp: &str) -> Vec<ProcessIdentity> {
        Vec::new()
    }

    /// Whether a block of null-separated `KEY=VALUE` strings stamps this scratch.
    ///
    /// Shared by the two platforms that can read one; a platform that cannot
    /// enumerate a process's environment never asks.
    #[cfg(any(target_os = "linux", target_vendor = "apple"))]
    fn carries(block: &[u8], prefix: &str, stamp: &str) -> bool {
        block
            .split(|byte| *byte == 0)
            .any(|var| at_or_below(var, prefix.as_bytes(), stamp.as_bytes()))
    }

    /// Whether one `KEY=VALUE` pair names `stamp` or a path below it.
    fn at_or_below(var: &[u8], prefix: &[u8], stamp: &[u8]) -> bool {
        let Some(value) = var.strip_prefix(prefix) else {
            return false;
        };
        value == stamp || (value.starts_with(stamp) && value.get(stamp.len()) == Some(&b'/'))
    }

    /// Signal one identity, but only while it is still itself.
    ///
    /// The revalidation is not belt-and-braces: the ordinary outcome of a
    /// `SIGTERM` is that the process exits, which frees its number during the
    /// grace period before the `SIGKILL` — so a second signal sent on the
    /// strength of the first check would be aimed at a number the kernel was
    /// free to hand to somebody else.
    pub fn signal(identity: ProcessIdentity, sig: i32) -> bool {
        if !super::is_live(identity) {
            return false;
        }
        // SAFETY: `kill` takes a pid and a signal number and reports failure
        // through its return value; it cannot invalidate anything this process
        // holds.
        unsafe { libc::kill(identity.pid, sig) == 0 }
    }

    /// An `flock` here is the kernel's own answer to "is anything still using
    /// this?", so acquiring one is evidence a sweeper may act on.
    pub const LOCK_PROVES_OWNERSHIP: bool = true;

    /// `SIGTERM`, then `SIGKILL` for whatever ignored it.
    const TERM: i32 = libc::SIGTERM;
    /// The signal nothing survives.
    const KILL: i32 = libc::SIGKILL;

    /// Ask every target to stop, then kill whatever declined.
    ///
    /// Each signal revalidates the identity, so a member that shut itself down
    /// on the first is never sent a second, and a number its exit released is
    /// never signalled at all.
    ///
    /// The caller's own ask is not read: `SIGTERM` is one of the same kind, made
    /// here whether or not the caller made one, so the [`super::GRACE`] below is
    /// already this teardown's only one.
    pub fn terminate(
        _scratch: &std::path::Path,
        targets: &[ProcessIdentity],
        _asked: super::Ask,
    ) -> usize {
        let mut signalled = 0;
        for identity in targets {
            if signal(*identity, TERM) {
                signalled += 1;
            }
        }
        std::thread::sleep(super::GRACE);
        for identity in targets {
            signal(*identity, KILL);
        }
        signalled
    }

    /// A member's process tree, which here is just its [`super::SCRATCH_ENV`]
    /// stamp: the kernel fixes an environment at `exec`, so a descendant is in
    /// the group by construction and there is nothing to create or hold open.
    #[derive(Debug)]
    pub struct Group;

    impl Group {
        /// Nothing to open: the stamp is applied by the caller's `Command`.
        pub fn open(_scratch: &std::path::Path) -> Result<Self, crate::error::Error> {
            Ok(Self)
        }

        /// Nothing to configure: the caller's stamp is the whole membership.
        pub fn prepare(&self, _command: &mut std::process::Command) -> std::io::Result<()> {
            Ok(())
        }

        /// Nothing to do to a live process either — it was in the group the
        /// moment it `exec`ed, and it cannot be moved out of one.
        pub fn attach(&self, _child: &std::process::Child) -> std::io::Result<()> {
            Ok(())
        }

        /// The same nothing, and for a stronger reason: a stamp is not a claim
        /// anybody else's containment competes with, so a child another
        /// supervisor already owns carries this group's membership too.
        pub fn join(&self, _child: &std::process::Child) -> std::io::Result<()> {
            Ok(())
        }

        /// Nothing to start: a POSIX child is running from its `exec`, so the
        /// suspend/resume window Windows needs does not exist here.
        pub fn start(&self, _child: &std::process::Child) -> std::io::Result<()> {
            Ok(())
        }

        /// Reap everything still stamped for this scratch.
        pub fn terminate(&self, scratch: &std::path::Path) -> usize {
            super::reap(scratch)
        }
    }

    #[cfg(test)]
    mod tests {
        use std::time::Instant;

        use super::{at_or_below, terminate};
        use crate::scratch::{Ask, GRACE};

        #[cfg(any(target_os = "linux", target_vendor = "apple"))]
        struct Worker(std::process::Child);

        #[cfg(any(target_os = "linux", target_vendor = "apple"))]
        impl Worker {
            fn spawn(scratch: &std::path::Path) -> Self {
                Self(
                    std::process::Command::new("sh")
                        .args(["-c", "while :; do :; done"])
                        .env(crate::scratch::SCRATCH_ENV, scratch)
                        .spawn()
                        .expect("spawn stamped worker"),
                )
            }

            fn exit(&mut self) {
                self.0.kill().expect("kill worker");
                self.0.wait().expect("reap worker");
            }
        }

        #[cfg(any(target_os = "linux", target_vendor = "apple"))]
        impl Drop for Worker {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        #[cfg(any(target_os = "linux", target_vendor = "apple"))]
        fn transient_miss(kind: super::Miss) {
            let scratch = tempfile::tempdir().unwrap();
            let worker = std::rc::Rc::new(std::cell::RefCell::new(Worker::spawn(scratch.path())));
            let pid = i32::try_from(worker.borrow().0.id()).unwrap();
            // Wait for exec to install the stamp before injecting the read miss.
            let deadline = Instant::now() + std::time::Duration::from_secs(5);
            while !super::stamped_for(scratch.path().to_str().unwrap())
                .iter()
                .any(|identity| identity.pid == pid)
            {
                assert!(Instant::now() < deadline, "worker never became visible");
                std::thread::yield_now();
            }
            super::MISS.with(|slot| slot.set(Some((pid, kind))));
            let found = super::stamped_for(scratch.path().to_str().unwrap());
            assert!(
                found.iter().any(|identity| identity.pid == pid),
                "a single read miss dropped the live worker: {found:?}"
            );
            super::MISS.with(|slot| assert!(slot.get().is_none(), "miss was not exercised"));
            let exiting = std::rc::Rc::clone(&worker);
            super::ON_MISS.with(|callback| {
                *callback.borrow_mut() = Some(Box::new(move || exiting.borrow_mut().exit()));
            });
            super::MISS.with(|slot| slot.set(Some((pid, kind))));
            assert!(
                super::stamped_for(scratch.path().to_str().unwrap()).is_empty(),
                "an exited worker remained visible"
            );
            super::MISS.with(|slot| assert!(slot.get().is_none(), "exit miss was not exercised"));
            super::ON_MISS.with(|callback| assert!(callback.borrow().is_none()));
        }

        #[cfg(any(target_os = "linux", target_vendor = "apple"))]
        #[test]
        fn transient_arguments_miss_keeps_live_worker_but_not_exited_worker() {
            transient_miss(super::Miss::Arguments);
        }

        #[cfg(any(target_os = "linux", target_vendor = "apple"))]
        #[test]
        fn transient_start_token_miss_keeps_live_worker_but_not_exited_worker() {
            transient_miss(super::Miss::StartToken);
        }

        #[cfg(any(target_os = "linux", target_vendor = "apple"))]
        #[test]
        fn transient_enumeration_miss_keeps_live_worker_but_not_exited_worker() {
            transient_miss(super::Miss::Enumeration);
        }

        /// One grace period, whatever the caller asked first: the `SIGTERM` this
        /// makes is already the ask, so a cancelled teardown waits exactly as
        /// long as an unasked one.
        ///
        /// The half of the rule POSIX can be red for — a wait added here on top
        /// of the one below would be the same period spent twice, on every
        /// teardown a watchdog runs.
        #[test]
        fn a_cancelled_teardown_waits_the_same_one_grace_an_unasked_one_does() {
            for asked in [Ask::Cancelled, Ask::Nothing] {
                let started = Instant::now();
                // No target to signal, and a path nothing here reads — the
                // stamp is what this platform acts on. What is measured is the
                // escalation's own wait, not what it waits on.
                assert_eq!(
                    terminate(std::path::Path::new("/nonexistent"), &[], asked),
                    0
                );
                let waited = started.elapsed();
                assert!(
                    waited >= GRACE && waited < GRACE * 2,
                    "{asked:?} waited {waited:?}, which is not this teardown's one grace period"
                );
            }
        }

        /// A scratch nobody has launched anything into is a tree that cannot be
        /// **found**, and the activity watchdog may not read that as a tree that
        /// did nothing.
        ///
        /// The half of the rule POSIX can be red for. Membership here is the
        /// stamp the kernel fixes at `exec`, so a member that has spawned nothing
        /// yet is carried by no process at all — the same blind window Windows
        /// has for its own reason, and the one every member is silent through
        /// while it starts.
        #[test]
        fn a_scratch_nobody_has_launched_into_is_not_a_tree_proven_idle() {
            let dir = tempfile::tempdir().expect("tempdir");

            assert!(
                super::stamped_for(&dir.path().display().to_string()).is_empty(),
                "a scratch nobody launched into named a live process"
            );
            assert!(
                crate::scratch::work(dir.path()).is_none(),
                "a tree nobody could find was reported as one charged no CPU"
            );
            assert!(
                !crate::member::condemns_a_silent_member(dir.path()),
                "a member with no tree to ask was condemned for the answer nobody gave"
            );
        }

        /// The live listing names `launchd`, pid 1: the oldest process on every
        /// Darwin host, and so the last one `allproc` lists.
        ///
        /// Load-independent on purpose. Keeping only a quarter of the listing
        /// drops its oldest three quarters however few processes a host runs, so
        /// this is red for that defect on an idle machine as much as a busy one.
        #[cfg(target_vendor = "apple")]
        #[test]
        fn the_live_listing_names_launchd() {
            let pids = super::all_pids();
            assert!(
                pids.contains(&1),
                "launchd is missing from a listing of {} pids",
                pids.len()
            );
        }

        /// A stamped long-lived child stays visible to the activity rule after
        /// the host has started a batch of processes newer than it.
        ///
        /// A listing that kept only its newest part would lose the child once
        /// enough newer processes existed; how many that takes depends on the
        /// host, which is why [`the_live_listing_names_launchd`] is the gate and
        /// this is its companion.
        #[cfg(target_vendor = "apple")]
        #[test]
        fn a_stamped_child_stays_visible_behind_newer_processes() {
            use std::process::{Child, Command};

            let dir = tempfile::tempdir().expect("tempdir");
            let stamp = dir.path().display().to_string();
            let mut stamped = Command::new("sleep")
                .arg("600")
                .env(crate::scratch::SCRATCH_ENV, &stamp)
                .spawn()
                .expect("spawn the stamped child");
            let mut newer: Vec<Child> = (0..256)
                .map(|_| {
                    Command::new("sleep")
                        .arg("600")
                        .spawn()
                        .expect("spawn a newer process")
                })
                .collect();

            let found = super::stamped_for(&stamp);
            let work = crate::scratch::work(dir.path());

            for child in newer.iter_mut().chain(std::iter::once(&mut stamped)) {
                let _ = child.kill();
                let _ = child.wait();
            }
            let pid = i32::try_from(stamped.id()).expect("a pid fits an i32");
            assert!(
                found.iter().any(|identity| identity.pid == pid),
                "the stamped child {pid} was not found behind 256 newer processes: {found:?}"
            );
            assert!(
                work.is_some(),
                "the stamped tree was invisible to the activity rule"
            );
        }

        /// A child spinning a whole core for a measured wall interval is charged
        /// at least half that interval in CPU.
        ///
        /// Half, because a shared runner may deschedule the spin for some of the
        /// interval, and because the defect this guards against is nowhere near
        /// it: reading Apple Silicon's 24 MHz ticks as nanoseconds charged a full
        /// spin about 2.4% of its wall time, which fails this by a factor of
        /// twenty. Gated to arm64 because that is the only Mac whose tick is not
        /// a nanosecond — on Intel the old reading was already right.
        #[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
        #[test]
        fn a_spinning_child_is_charged_at_least_half_its_wall_time_in_cpu() {
            use std::process::Command;
            use std::time::{Duration, Instant};

            let started = Instant::now();
            let mut spinning = Command::new("/bin/sh")
                .args(["-c", "while :; do :; done"])
                .spawn()
                .expect("spawn the spinning child");
            std::thread::sleep(Duration::from_secs(2));
            let pid = i32::try_from(spinning.id()).expect("a pid fits an i32");
            let charged = super::consumed(pid);
            let wall = started.elapsed();
            let _ = spinning.kill();
            let _ = spinning.wait();

            let charged = charged.expect("the spinning child's CPU could not be read");
            let wall = u64::try_from(wall.as_micros()).expect("the interval fits a u64");
            assert!(
                charged >= wall / 2,
                "a child spinning for {wall}µs was charged {charged}µs of CPU, under half — \
                 the counters were not converted through the host's timebase"
            );
        }

        /// The comparison is on path components. A sibling run whose name merely
        /// starts with this one's is not below it — and what this answers is
        /// which processes to kill, so the cost of getting it wrong is reaping
        /// another run's members.
        #[test]
        fn a_stamp_below_this_scratch_matches_and_a_sibling_does_not() {
            let key = b"ONEAGENTGRAPH_SCRATCH_DIR=";
            let run = b"/state/node-1";
            for below in [
                &b"ONEAGENTGRAPH_SCRATCH_DIR=/state/node-1"[..],
                &b"ONEAGENTGRAPH_SCRATCH_DIR=/state/node-1/members/worker"[..],
            ] {
                assert!(at_or_below(below, key, run), "{below:?}");
            }
            for outside in [
                &b"ONEAGENTGRAPH_SCRATCH_DIR=/state/node-12"[..],
                &b"ONEAGENTGRAPH_SCRATCH_DIR=/state/node-1x/members/worker"[..],
                &b"ONEAGENTGRAPH_SCRATCH_DIR=/state/node"[..],
                &b"ONEAGENTGRAPH_SCRATCH=/state/node-1"[..],
                &b"PATH=/state/node-1"[..],
            ] {
                assert!(!at_or_below(outside, key, run), "{outside:?}");
            }
        }
    }
}

/// The same four proofs on Windows, which has none of the POSIX facilities they
/// were written on.
///
/// Two of the four map across exactly, and are the same guarantee by another
/// name: `LockFileEx` is a kernel byte-range lock the way `flock` is a kernel
/// file lock, and a process's `GetProcessTimes` creation time is fixed when it
/// starts the way a Linux start jiffy or a Darwin start microsecond is. Both are
/// refused to a process that is not the owner and survive a recycled pid.
///
/// The other two cannot be expressed the same way, and this is exactly what
/// differs:
///
/// * **There is no environment stamp a sweeper can read.** A process's
///   environment lives in its own address space here, reachable only by reading
///   another process's memory through an undocumented structure. So membership
///   is proven by a **job object** instead — the kernel's own record of
///   "everything this process started". A job holds a descendant whose parent
///   has already exited, exactly as the `exec`-fixed stamp does, and it is
///   stronger in one respect: a descendant cannot leave a job, whereas a
///   descendant that re-`exec`s with a scrubbed environment sheds a stamp. It is
///   weaker in another: a job is created *by the launcher*, so a scratch nobody
///   launched into — one left by a build that predates this, or by a crash
///   between creating the directory and creating the job — has no job to find,
///   and `stamped_for` reports nothing rather than guessing. That direction
///   retains rather than kills, which is the safe one.
/// * **There is no signal to decline.** `SIGTERM`-then-`SIGKILL` is an ask
///   followed by a compulsion, and Windows has only the compulsion:
///   `TerminateJobObject` ends the whole tree at once and cannot be refused. The
///   safety property — nothing stamped for this scratch is still running when
///   the reap returns — holds identically; what a member loses is the chance to
///   shut itself down cleanly first. The e2e journey named for a descendant
///   that refuses to stop is POSIX-only for that reason: its subject is the
///   escalation, and here there is nothing to escalate past.
///
/// A job is created `KILL_ON_JOB_CLOSE`, so the tree also dies with the
/// supervisor that launched it — a leaked paid harness is what the whole rule
/// exists to prevent, and a supervisor killed outright cannot run a reap.
#[cfg(windows)]
mod platform {
    use std::ffi::c_void;
    use std::fs::File;
    use std::os::windows::ffi::OsStrExt as _;
    use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
    use std::os::windows::process::CommandExt as _;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command};

    use sha2::{Digest as _, Sha256};
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_MORE_DATA, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
        WAIT_TIMEOUT,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        LockFileEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, SYNCHRONIZE,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation,
        JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation, OpenJobObjectW,
        QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_BASIC_PROCESS_ID_LIST,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::SystemServices::{JOB_OBJECT_QUERY, JOB_OBJECT_TERMINATE};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, OpenThread, ResumeThread, WaitForSingleObject,
        CREATE_SUSPENDED, PROCESS_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
    };

    use super::ProcessIdentity;
    use crate::error::Error;

    /// The file, inside a scratch directory, naming the job object that scratch's
    /// process tree belongs to.
    ///
    /// A job object is reachable by name, and this is where the name is written —
    /// the thing that lets a *second* process (an operator's `cancel --mode kill`)
    /// find the tree a first one launched. It sits beside `owner.lock` for the
    /// same reason: the scratch directory is the run's own record of itself.
    const OWNER_JOB_FILE: &str = "owner.job";

    /// How far below a scratch a walk looks for a group's record.
    ///
    /// A run's own layout puts a member's scratch at `<run>/members/<name>`, two
    /// levels down, and the harnesses working under it put arbitrary trees below
    /// that. The bound is what keeps `cancel` on a run whose members have been
    /// writing for an hour from walking their output; nothing this crate creates
    /// records a group deeper than that.
    const RECORD_DEPTH: usize = 4;

    /// The byte a claim is taken on: one byte, at an offset no `owner.lock` will
    /// ever reach.
    ///
    /// A Windows byte-range lock is *mandatory* where `flock` is advisory, so
    /// locking the bytes the record is written in would make the record itself
    /// unreadable to everyone but the owner — and the record is the second half
    /// of the proof, which a sweeper has to read while the first half is still
    /// held. Locking past the end of the file instead, which the API explicitly
    /// permits, keeps the lock a pure semaphore: mutual exclusion between
    /// claimants, and no bearing on anybody reading the file.
    const CLAIM_OFFSET_HIGH: u32 = 0x8000_0000;

    /// Take a non-blocking exclusive byte-range lock, reporting whether it was
    /// granted.
    pub fn try_lock_exclusive(file: &File) -> bool {
        let mut overlapped: windows_sys::Win32::System::IO::OVERLAPPED =
            unsafe { std::mem::zeroed() };
        overlapped.Anonymous.Anonymous.OffsetHigh = CLAIM_OFFSET_HIGH;
        // SAFETY: the handle is one this process owns for the lifetime of the
        // borrow, and `overlapped` is a live structure this frame owns carrying
        // the offset the range starts at. Failure is reported through the
        // return value.
        unsafe {
            LockFileEx(
                file.as_raw_handle() as HANDLE,
                LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                0,
                1,
                0,
                &raw mut overlapped,
            ) != 0
        }
    }

    /// The kernel's start token for `pid`: the wall-clock time that process
    /// started, in 100-nanosecond ticks, which a recycled number never repeats.
    ///
    /// `None` for a pid this process cannot open — one that has exited, or one
    /// belonging to another user, neither of which this run could have launched.
    /// A process that has *finished* but whose handle somebody still holds also
    /// answers `None`: its creation time is still readable, so the wait below is
    /// what separates "still that process" from "was that process".
    pub fn start_token(pid: i32) -> Option<u64> {
        // Checked rather than `as`: a lossy widening turns a number that names
        // no process into one that may name a real and unrelated one.
        let pid = u32::try_from(pid).ok()?;
        // SAFETY: `OpenProcess` takes a pid and reports failure with a null
        // handle; nothing is borrowed.
        let handle =
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, pid) };
        if handle.is_null() {
            return None;
        }
        // SAFETY: `handle` is a live process handle this frame owns until the
        // `CloseHandle` below, and every out-parameter is a live local.
        let (running, times) = unsafe {
            let running = WaitForSingleObject(handle, 0) == WAIT_TIMEOUT;
            let mut created = std::mem::zeroed();
            let mut exited = std::mem::zeroed();
            let mut kernel = std::mem::zeroed();
            let mut user = std::mem::zeroed();
            let read = GetProcessTimes(
                handle,
                &raw mut created,
                &raw mut exited,
                &raw mut kernel,
                &raw mut user,
            );
            CloseHandle(handle);
            (running, (read != 0).then_some(created))
        };
        if !running {
            return None;
        }
        let created = times?;
        Some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }

    /// How much CPU `pid` has been charged so far, **in microseconds**.
    ///
    /// The same call [`start_token`] reads a creation time out of, asked for the
    /// other two times it returns. `FILETIME` counts hundred-nanosecond ticks;
    /// the unit every platform reports in is microseconds, for the reason the
    /// Linux reading gives — [`Work::worked`] judges a rate, and a rate is
    /// in something.
    pub fn consumed(pid: i32) -> Option<u64> {
        // Checked rather than `as`, for the reason [`start_token`] gives: a lossy
        // widening turns a number that names no process into one that may name a
        // real and unrelated one.
        let pid = u32::try_from(pid).ok()?;
        // SAFETY: `OpenProcess` takes a pid and reports failure with a null
        // handle; nothing is borrowed.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return None;
        }
        // SAFETY: `handle` is a live process handle this frame owns until the
        // `CloseHandle` below, and every out-parameter is a live local.
        let times = unsafe {
            let mut created = std::mem::zeroed();
            let mut exited = std::mem::zeroed();
            let mut kernel = std::mem::zeroed();
            let mut user = std::mem::zeroed();
            let read = GetProcessTimes(
                handle,
                &raw mut created,
                &raw mut exited,
                &raw mut kernel,
                &raw mut user,
            );
            CloseHandle(handle);
            (read != 0).then_some((kernel, user))
        };
        let (kernel, user) = times?;
        const TICKS_PER_MICRO: u64 = 10;
        Some(ticks(kernel).saturating_add(ticks(user)) / TICKS_PER_MICRO)
    }

    /// One `FILETIME` as the single number its two halves are.
    fn ticks(time: windows_sys::Win32::Foundation::FILETIME) -> u64 {
        (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
    }

    /// Every live process in the group `stamp` names, **or in one below it**.
    ///
    /// The "or below" is what makes a *run* answerable for its members: a member
    /// is grouped under its own scratch, `<run>/members/<name>`, and nothing is
    /// ever grouped under the run directory itself — so `cancel RUN --mode kill` has
    /// to reach a group recorded beneath the one it was given.
    pub fn stamped_for(stamp: &str) -> Vec<ProcessIdentity> {
        // Asking, not acting: a handle opened for `JOB_OBJECT_QUERY` alone
        // cannot terminate the tree it reports on, so a reader that is only ever
        // meant to enumerate cannot become a teardown by mistake.
        let mut found: Vec<ProcessIdentity> = groups_under(Path::new(stamp), JOB_OBJECT_QUERY)
            .into_iter()
            .flat_map(|job| pids_in(job.as_raw()))
            .filter_map(|pid| {
                let pid = i32::try_from(pid).ok()?;
                Some(ProcessIdentity {
                    pid,
                    start_token: start_token(pid)?,
                })
            })
            .collect();
        found.sort();
        found.dedup();
        found
    }

    /// Terminate every group at or below `scratch`, and say how many of the
    /// targets they held.
    ///
    /// Two steps as on POSIX, made in two layers rather than with two signals:
    /// nothing sent to a job object can be declined, so the ask is the caller's
    /// cancel token — see [`super::reap_after_cancel`] — and the wait before
    /// [`TerminateJobObject`] is what makes it an ask at all. A caller that asked
    /// nothing waits for nothing.
    ///
    /// A group holding this process is left alone — a reap that took its own
    /// supervisor down would lose the report it exists to write.
    pub fn terminate(scratch: &Path, targets: &[ProcessIdentity], asked: super::Ask) -> usize {
        // llmlint: ignore-block[changed_behavior_has_e2e] no envelope this crate
        // publishes tells a condemned member that finished recording its last
        // turn from one that did not — the death reads the same either way — so
        // what is asserted is the gap, by the timing test below.
        if asked == super::Ask::Cancelled {
            std::thread::sleep(super::GRACE);
        }
        // llmlint: ignore-end[changed_behavior_has_e2e]
        let own = std::process::id();
        let mut ended = 0;
        for job in groups_under(scratch, JOB_OBJECT_QUERY | JOB_OBJECT_TERMINATE) {
            let pids = pids_in(job.as_raw());
            if pids.contains(&own) {
                continue;
            }
            // SAFETY: `job` is a live job handle this frame owns; failure is
            // reported through the return value and there is nothing to do
            // about a job that has already gone.
            if end_and_wait(job.as_raw(), &pids, &|| ()) {
                ended += targets
                    .iter()
                    .filter(|identity| {
                        u32::try_from(identity.pid).is_ok_and(|pid| pids.contains(&pid))
                    })
                    .count();
            }
        }
        ended
    }

    /// A job object is the kernel's own answer to "is anything still using
    /// this?" being asked of a *lock*, and `LockFileEx` is that answer for the
    /// lock itself — so acquiring one is evidence a sweeper may act on.
    pub const LOCK_PROVES_OWNERSHIP: bool = true;

    /// One member's process tree, as the job objects holding it.
    #[derive(Debug)]
    pub struct Group {
        /// The job every process this crate is the first to contain belongs to.
        /// Closing it terminates whatever is left, because the job is
        /// `KILL_ON_JOB_CLOSE`.
        job: Job,
        /// The directory this group is named after, which every name below is
        /// derived from.
        scratch: PathBuf,
        /// One job apiece for the children that arrived **already inside another
        /// supervisor's** — see [`Group::join`]. Held open for the reason `job`
        /// is: the last handle going away is what ends the tree.
        adopted: std::sync::Mutex<Vec<Job>>,
        /// Where the job names are recorded, removed with the group so a name
        /// that no longer resolves is not left behind for a sweeper to open.
        record: PathBuf,
    }

    impl Group {
        /// Create the job `scratch` names and record it there.
        pub fn open(scratch: &Path) -> Result<Self, Error> {
            let job = create(&job_name(scratch)).map_err(|err| {
                Error::InvalidConfig(format!(
                    "cannot create the job object for {}: {err}",
                    scratch.display(),
                ))
            })?;
            let record = scratch.join(OWNER_JOB_FILE);
            std::fs::write(&record, job_name(scratch)).map_err(|err| {
                Error::InvalidConfig(format!("cannot write {}: {err}", record.display()))
            })?;
            Ok(Self {
                job,
                scratch: scratch.to_path_buf(),
                adopted: std::sync::Mutex::new(Vec::new()),
                record,
            })
        }

        /// Ask for the child suspended, so it cannot run before it is in the
        /// job.
        ///
        /// Suspended and then assigned, rather than assigned after the fact: a
        /// child that runs for even an instant outside the job can start a
        /// descendant outside it too, and that descendant is the thing no cancel
        /// would ever reach.
        pub fn prepare(&self, command: &mut Command) -> std::io::Result<()> {
            command.creation_flags(CREATE_SUSPENDED);
            Ok(())
        }

        /// Put a child **nobody else has contained** in this group's own job,
        /// leaving it suspended.
        //
        // llmlint: ignore-block[changed_behavior_has_e2e] there is no journey
        // for the failure arms because there is no input that reaches them: a
        // job this process created a moment ago refusing its own child, a job
        // object the kernel will not create, or a suspended process with no
        // resumable thread, are kernel failures rather than anything a caller can
        // ask for, and no seam this crate sanctions fakes Win32. The reachable
        // half — that a member which *is* grouped is torn down whole, by a
        // cancel, a watchdog, or its launcher dying — is covered in
        // tests/e2e/liveness.rs. What these arms decide is the direction of an
        // unreachable failure, and the callers make it the safe one: a child that
        // started but could not be put in a job is killed rather than returned,
        // because returning it would leave a paid harness running that no cancel
        // could ever find.
        pub fn attach(&self, child: &Child) -> std::io::Result<()> {
            assign(self.job.as_raw(), child)
        }

        /// Put a child **another supervisor has already contained** in a job of
        /// its own, recorded for this scratch, leaving it suspended.
        ///
        /// A job of its own rather than this group's, and that is a Win32 rule
        /// rather than a preference. Assigning a process that already belongs to
        /// a job **nests**: the job it is assigned to becomes a *child* of the one
        /// it was in, and a job has exactly one parent. So this group's own job
        /// can take one already-contained child and no more — a second assignment
        /// asks it for a second parent, and the kernel refuses. That is not a
        /// corner: oneharness creates a fresh job per spawn, so a member whose
        /// fallback chain steps to a second candidate is exactly the second
        /// assignment, and the refusal there cancelled the run and lost the step
        /// past.
        ///
        /// Each of these jobs is `KILL_ON_JOB_CLOSE` like the group's, so the
        /// nesting works the way the containment wants in both directions: the
        /// harness sits in oneharness's job *and* in one of this member's, and
        /// either side's teardown ends it.
        ///
        /// The name is derived from **this directory** and numbered, never
        /// minted, so a second process still computes every name it may open
        /// rather than reading one out of a file — see [`groups_under`].
        pub fn join(&self, child: &Child) -> std::io::Result<()> {
            let mut adopted = self
                .adopted
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let name = sibling_name(&self.scratch, adopted.len());
            let job = create(&name)?;
            assign(job.as_raw(), child)?;
            // Recorded before the handle is kept, so the failure direction stays
            // the safe one: a job this frame still owns is closed on the way out,
            // and `KILL_ON_JOB_CLOSE` ends the child that no reap could have
            // found.
            record(&self.record, &name)?;
            adopted.push(job);
            Ok(())
        }

        /// Let a child this group's own [`Group::spawn`] started run.
        pub fn start(&self, child: &Child) -> std::io::Result<()> {
            resume(child.id())
        }
        // llmlint: ignore-end[changed_behavior_has_e2e]

        /// End this group's whole tree — its own job, and every one it adopted a
        /// separately-contained child into.
        pub fn terminate(&self, _scratch: &Path) -> usize {
            let adopted = self
                .adopted
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::iter::once(&self.job)
                .chain(adopted.iter())
                .map(|job| end(job.as_raw(), &|| ()))
                .sum()
        }

        /// [`Group::terminate`](super::Group::terminate) with its window held
        /// open, for the suite.
        #[cfg(feature = "test-doubles")]
        pub fn terminate_pausing(&self, between: &dyn Fn()) -> (usize, Vec<u32>) {
            let adopted = self
                .adopted
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let jobs = || std::iter::once(&self.job).chain(adopted.iter());
            let ended = jobs().map(|job| end(job.as_raw(), between)).sum();
            (
                ended,
                jobs().flat_map(|job| pids_in(job.as_raw())).collect(),
            )
        }
    }

    /// Create a `KILL_ON_JOB_CLOSE` job object under `name`.
    fn create(name: &str) -> std::io::Result<Job> {
        let wide = wide(name);
        // SAFETY: `wide` is a live, null-terminated wide string for the duration
        // of the call; failure is reported with a null handle.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), wide.as_ptr()) };
        let job = Job::own(job).ok_or_else(std::io::Error::last_os_error)?;
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `limits` is a live, fully initialised structure of exactly the
        // size passed alongside it, and the class named is the one it is.
        let set = unsafe {
            SetInformationJobObject(
                job.as_raw(),
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&limits).cast(),
                u32::try_from(std::mem::size_of_val(&limits)).unwrap_or(u32::MAX),
            )
        };
        if set == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(job)
    }

    /// Put one live process in one job.
    fn assign(job: HANDLE, child: &Child) -> std::io::Result<()> {
        // SAFETY: the child handle is live for the borrow, and the job is one
        // this group owns; failure is reported through the return value.
        let assigned = unsafe { AssignProcessToJobObject(job, child.as_raw_handle() as HANDLE) };
        if assigned == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// Add one more job name to a group's record, on a line of its own.
    fn record(path: &Path, name: &str) -> std::io::Result<()> {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new().append(true).open(path)?;
        write!(file, "\n{name}")
    }

    /// End one job, and say how many processes it held.
    fn end(job: HANDLE, between: &dyn Fn()) -> usize {
        let pids = pids_in(job);
        if !end_and_wait(job, &pids, between) {
            return 0;
        }
        pids.len()
    }

    /// The longest [`end_and_wait`] waits for a terminated job to be over.
    ///
    /// Reached only by a process the kernel cannot finish — a thread stuck in a
    /// driver — and a teardown that hung on one would lose the report it exists
    /// to write. Nothing about an ordinary teardown spends it.
    const END_BOUND: std::time::Duration = std::time::Duration::from_secs(5);

    /// Terminate `job` and return once it is over, answering whether it is.
    ///
    /// A `false` has been said on stderr, and the caller counts nothing as ended.
    fn end_and_wait(job: HANDLE, pids: &[u32], between: &dyn Fn()) -> bool {
        match drain(job, pids, between) {
            Ok(()) => true,
            // llmlint: ignore-block[changed_behavior_has_e2e] every reason that
            // reaches this arm is a kernel refusal or a process the kernel cannot
            // finish, and no seam this crate sanctions fakes Win32. The journeys
            // that matter are the ordinary ones,
            // a_group_has_ended_every_process_by_the_time_terminate_returns and
            // a_group_has_ended_processes_started_during_terminate.
            Err(reason) => {
                eprintln!("oneagentgraph: a process group was not confirmed over: {reason}");
                false
            } // llmlint: ignore-end[changed_behavior_has_e2e]
        }
    }

    /// End `job` and wait for it to be empty, then for its processes to be gone.
    ///
    /// `TerminateJobObject` only *begins* termination, so its return says nothing
    /// about what is still running. The job's own count of active processes does,
    /// and unlike a list taken beforehand it includes a descendant that started a
    /// moment before the job was ended. It is what ends the wait.
    ///
    /// A job can read empty a moment before a process handle is signalled, so
    /// handles are held as well: from `pids`, opened while those numbers still
    /// name these processes, and from each listing made while waiting.
    fn drain(job: HANDLE, pids: &[u32], between: &dyn Fn()) -> Result<(), String> {
        let mut held = std::collections::BTreeMap::new();
        hold(pids, &mut held);
        between();
        // Read again, as near the end as it can be: the caller's list is older
        // than anything that joined since, and the job's count below covers what
        // still joins after this.
        hold(&pids_in(job), &mut held);
        terminate_job(job)?;
        let deadline = std::time::Instant::now() + END_BOUND;
        loop {
            let active = active_processes(job)?;
            if active == 0 {
                break;
            }
            if std::time::Instant::now() >= deadline {
                return Err(format!(
                    "{active} process(es) still active {}s after the job was ended",
                    END_BOUND.as_secs()
                ));
            }
            // Ended again, for a process that joined after the last call.
            terminate_job(job)?;
            hold(&pids_in(job), &mut held);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        for (pid, process) in held {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let millis = u32::try_from(left.as_millis()).unwrap_or(u32::MAX);
            // SAFETY: `process` is a live handle owned by this frame.
            match unsafe { WaitForSingleObject(process.as_raw_handle() as HANDLE, millis) } {
                WAIT_OBJECT_0 => {}
                WAIT_TIMEOUT => {
                    return Err(format!("process {pid} had not exited inside the bound"));
                }
                _ => {
                    return Err(format!(
                        "waiting for process {pid} failed: {}",
                        std::io::Error::last_os_error()
                    ));
                }
            }
        }
        Ok(())
    }

    fn hold(pids: &[u32], held: &mut std::collections::BTreeMap<u32, OwnedHandle>) {
        for pid in pids {
            if held.contains_key(pid) {
                continue;
            }
            // SAFETY: `OpenProcess` takes a pid and reports failure with a null
            // handle.
            let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, *pid) };
            if handle.is_null() {
                // Not proof the process has exited: only `ERROR_INVALID_PARAMETER`
                // says the pid is gone, and a process this cannot open may be
                // running. Either way it holds the job's active count up until
                // it has ended, which is what [`drain`] waits on.
                continue;
            }
            // SAFETY: non-null is a handle this frame now solely owns.
            held.insert(*pid, unsafe { OwnedHandle::from_raw_handle(handle.cast()) });
        }
    }

    fn terminate_job(job: HANDLE) -> Result<(), String> {
        // SAFETY: the job is a live handle the caller holds; failure is reported
        // through the return value.
        if unsafe { TerminateJobObject(job, 1) } == 0 {
            return Err(format!(
                "the job could not be ended: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    }

    fn active_processes(job: HANDLE) -> Result<u32, String> {
        let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `info` is a live, zeroed structure of exactly the size passed
        // alongside it, and the class named is the one it is read back as.
        let queried = unsafe {
            QueryInformationJobObject(
                job,
                JobObjectBasicAccountingInformation,
                std::ptr::from_mut(&mut info).cast(),
                u32::try_from(std::mem::size_of_val(&info)).unwrap_or(u32::MAX),
                std::ptr::null_mut(),
            )
        };
        if queried == 0 {
            return Err(format!(
                "the job could not be queried: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(info.ActiveProcesses)
    }

    impl Drop for Group {
        fn drop(&mut self) {
            // The handle closing is what terminates the stragglers, so the
            // record has to go first: a name still on disk after the job behind
            // it is gone is one a sweeper would open and find nothing in.
            let _ = std::fs::remove_file(&self.record);
        }
    }

    /// The name of the job object a scratch directory's tree belongs to.
    ///
    /// Derived from the path rather than minted, so two processes reach the same
    /// job without having to agree on anything but the directory — and digested
    /// rather than spelled, because a path carries separators an object name
    /// cannot and runs past the length one may be. `Local\` scopes it to this
    /// logon session, which is as far as a run and a `cancel` for it ever are
    /// from each other.
    fn job_name(scratch: &Path) -> String {
        let digest = Sha256::digest(scratch.display().to_string().as_bytes());
        format!("Local\\{}{digest:x}", super::SCRATCH_PREFIX)
    }

    /// What separates a scratch directory's own job name from the index of one
    /// of its siblings.
    ///
    /// A character no digest produces and no object namespace reads as anything
    /// — unlike `\`, which would make each sibling a *directory* below the name
    /// rather than a name of its own.
    const SIBLING_MARK: char = '#';

    /// The name of the `index`th job recorded for a scratch directory beyond its
    /// own — the ones [`Group::join`] mints for children another supervisor had
    /// already contained.
    ///
    /// Derived from the directory exactly as [`job_name`] is, so the rule a
    /// reader applies stays "a name this directory computes" rather than "a name
    /// somebody wrote down".
    fn sibling_name(scratch: &Path, index: usize) -> String {
        format!("{}{SIBLING_MARK}{index}", job_name(scratch))
    }

    /// The most job names one record is read as carrying.
    ///
    /// Not a limit anybody meets: a member records one name per harness that
    /// arrived already contained, which is one per candidate of its fallback
    /// chain. What the bound is for is the *read* — `owner.job` is a file in a
    /// scratch directory, so a reader that took its length on trust would open a
    /// handle per line somebody else appended.
    const MAX_RECORDED_GROUPS: usize = 1024;

    /// One string as the null-terminated wide buffer the Win32 API takes.
    fn wide(text: &str) -> Vec<u16> {
        std::ffi::OsStr::new(text)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    /// Every group recorded at or below `root`, opened for `access` and no more.
    ///
    /// The rights are the caller's to name because they are not the same:
    /// enumerating a tree and ending one are different acts, and a handle that
    /// could do both is one an enumeration could end a member's tree through.
    ///
    /// A record naming a job nothing holds open any more simply does not open,
    /// which is the same answer as an empty group: that tree is gone.
    ///
    /// Every name a group is opened under is **derived from the directory**,
    /// never taken from the file. `owner.job` is a file in a scratch directory —
    /// a trust boundary like any other, and one whose content would otherwise
    /// decide what `TerminateJobObject` is aimed at, so a record somebody else
    /// wrote would point a `cancel` at any job object this user can open. What
    /// the file is for is saying *how many* groups were recorded here and letting
    /// an operator read which; what it may not do is choose. A line that is
    /// neither the name this directory computes nor one of that name's numbered
    /// siblings is not this crate's, and is skipped rather than opened.
    fn groups_under(root: &Path, access: u32) -> Vec<Job> {
        let mut found = Vec::new();
        let mut walking = vec![(root.to_path_buf(), 0usize)];
        while let Some((dir, depth)) = walking.pop() {
            for name in recorded_names(&dir) {
                let name = wide(&name);
                // SAFETY: `name` is a live, null-terminated wide string for the
                // duration of the call; failure is reported with a null handle.
                let job = unsafe { OpenJobObjectW(access, 0, name.as_ptr()) };
                found.extend(Job::own(job));
            }
            if depth >= RECORD_DEPTH {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    walking.push((entry.path(), depth + 1));
                }
            }
        }
        found
    }

    /// Every job name `dir`'s record carries that `dir` itself derives — its own
    /// name, or one of that name's numbered siblings — each at most once.
    ///
    /// The whole of the trust boundary [`groups_under`] describes, in one place
    /// so there is one rule rather than one per reader.
    fn recorded_names(dir: &Path) -> Vec<String> {
        let Ok(recorded) = std::fs::read_to_string(dir.join(OWNER_JOB_FILE)) else {
            return Vec::new();
        };
        let base = job_name(dir);
        let mut names: Vec<String> = recorded
            .lines()
            .take(MAX_RECORDED_GROUPS)
            .map(str::trim)
            .filter(|line| derived_from(line, &base))
            .map(str::to_owned)
            .collect();
        // A name recorded twice would open twice, and a teardown counting per
        // job would report the same tree's processes as ended more than once.
        names.sort();
        names.dedup();
        names
    }

    /// Whether `line` is a name the directory behind `base` computes: `base`
    /// itself, or `base` followed by the mark and a decimal index.
    fn derived_from(line: &str, base: &str) -> bool {
        let Some(rest) = line.strip_prefix(base) else {
            return false;
        };
        rest.is_empty()
            || rest.strip_prefix(SIBLING_MARK).is_some_and(|index| {
                !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit())
            })
    }

    /// Every process id one job holds.
    fn pids_in(job: HANDLE) -> Vec<u32> {
        // Room for a member's whole tree in one call; the loop below grows to
        // whatever the kernel says it actually needs.
        let mut capacity = 64usize;
        for _ in 0..8 {
            // A `usize` buffer rather than a byte one, because the structure
            // this is read back as is pointer-aligned and a `Vec<u8>` is not.
            let mut buffer: Vec<usize> = vec![0; 2 + capacity];
            let bytes = u32::try_from(std::mem::size_of_val(buffer.as_slice())).unwrap_or(u32::MAX);
            let list = buffer
                .as_mut_ptr()
                .cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>();
            // SAFETY: `list` points at `bytes` bytes of live, zeroed, correctly
            // aligned memory this frame owns, and the class named is the one the
            // buffer is read back as.
            let queried = unsafe {
                QueryInformationJobObject(
                    job,
                    JobObjectBasicProcessIdList,
                    list.cast(),
                    bytes,
                    std::ptr::null_mut(),
                )
            };
            // SAFETY: the call fills the header even when it reports the buffer
            // was too small, which is what the retry below reads.
            let (assigned, listed) = unsafe {
                (
                    (*list).NumberOfAssignedProcesses as usize,
                    (*list).NumberOfProcessIdsInList as usize,
                )
            };
            // SAFETY: `listed` is the count the kernel wrote, which is bounded
            // by the capacity it was given.
            let pids = unsafe {
                std::slice::from_raw_parts(
                    (&raw const (*list).ProcessIdList).cast::<usize>(),
                    listed,
                )
            };
            let pids: Vec<u32> = pids
                .iter()
                .filter_map(|pid| u32::try_from(*pid).ok())
                .collect();
            if queried != 0 {
                return pids;
            }
            // SAFETY: reading the thread-local last error borrows nothing.
            if unsafe { GetLastError() } != ERROR_MORE_DATA {
                return Vec::new();
            }
            capacity = assigned.max(capacity * 2) + 8;
        }
        Vec::new()
    }

    /// Let a suspended process run.
    ///
    /// A process created suspended has exactly one thread, but it is reached
    /// through the thread table rather than through the [`Child`] — std does not
    /// keep the thread handle `CreateProcess` returned, and the alternative is
    /// not spawning through std at all.
    fn resume(pid: u32) -> std::io::Result<()> {
        // A snapshot of every thread on the host races the host: a thread table
        // that changed while it was being copied answers `ERROR_BAD_LENGTH`,
        // which is "ask again" rather than a failure. This process starts many
        // members at once, which is exactly when that happens.
        let mut snapshot = INVALID_HANDLE_VALUE;
        for _ in 0..16 {
            // SAFETY: the snapshot is a kernel handle this frame owns; failure
            // is reported with `INVALID_HANDLE_VALUE`.
            snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
            if snapshot != INVALID_HANDLE_VALUE {
                break;
            }
        }
        if snapshot == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
        entry.dwSize = u32::try_from(std::mem::size_of::<THREADENTRY32>()).unwrap_or(u32::MAX);
        let mut resumed = false;
        // SAFETY: `entry` is a live structure of the size it declares, and the
        // walk stops when the enumerator says there is nothing more.
        unsafe {
            let mut more = Thread32First(snapshot, &raw mut entry) != 0;
            while more {
                if entry.th32OwnerProcessID == pid {
                    let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                    if !thread.is_null() {
                        resumed |= ResumeThread(thread) != u32::MAX;
                        CloseHandle(thread);
                    }
                }
                more = Thread32Next(snapshot, &raw mut entry) != 0;
            }
            CloseHandle(snapshot);
        }
        if resumed {
            Ok(())
        } else {
            Err(std::io::Error::other(format!(
                "the member started suspended and could not be resumed (pid {pid})"
            )))
        }
    }

    #[cfg(test)]
    mod tests {
        use std::time::Instant;

        use super::{
            derived_from, job_name, recorded_names, sibling_name, terminate, Group, OWNER_JOB_FILE,
        };
        use crate::scratch::{Ask, GRACE};

        /// A teardown that follows a cancel waits the grace out before the job
        /// object ends anything; one that follows nothing does not wait at all.
        ///
        /// Timed, because the gap *is* the behaviour — a teardown that returns
        /// inside the engine's poll interval destroys a member instead of
        /// stopping it.
        #[test]
        fn a_cancelled_teardown_waits_the_grace_out_and_an_unasked_one_does_not() {
            // Nothing under it to compel: what is measured is the wait before.
            let dir = tempfile::tempdir().expect("tempdir");

            let started = Instant::now();
            assert_eq!(terminate(dir.path(), &[], Ask::Cancelled), 0);
            let asked = started.elapsed();

            let started = Instant::now();
            assert_eq!(terminate(dir.path(), &[], Ask::Nothing), 0);
            let unasked = started.elapsed();

            assert!(
                asked >= GRACE,
                "a cancel was compelled after {asked:?}, inside its own engine's poll interval"
            );
            assert!(
                unasked < GRACE,
                "a teardown nobody asked for waited {unasked:?} for an answer that was never coming"
            );
        }

        /// A group its launcher has not started anything into is a tree that
        /// cannot be **found**, and the activity watchdog may not read that as a
        /// tree that did nothing.
        ///
        /// The half of the rule Windows was red for, and it was red every run.
        /// Membership here is a job object its launcher creates, so a member's
        /// tree does not exist until its first spawn — while a two-party member
        /// spends seconds starting three CLIs and publishes nothing. Folded to a
        /// reading of zero, two looks agreed it was idle and it was condemned
        /// before it had a conversation at all.
        #[test]
        fn a_group_nobody_has_launched_into_is_not_a_tree_proven_idle() {
            let dir = tempfile::tempdir().expect("tempdir");
            let group = Group::open(dir.path()).expect("a group");

            assert!(
                super::stamped_for(&dir.path().display().to_string()).is_empty(),
                "a group nobody launched into named a live process"
            );
            assert!(
                crate::scratch::work(dir.path()).is_none(),
                "a tree nobody could find was reported as one charged no CPU"
            );
            assert!(
                !crate::member::condemns_a_silent_member(dir.path()),
                "a member still starting its tree was condemned for its silence"
            );

            drop(group);
        }

        /// The names a group writes down are the ones the directory it sits in
        /// derives, so a reader that trusts nothing in the file still opens them.
        #[test]
        fn a_group_records_names_its_own_directory_derives() {
            let dir = tempfile::tempdir().expect("tempdir");
            let group = Group::open(dir.path()).expect("a group");
            // What `join` appends, without a live child to assign: the point
            // under test is the rule a reader applies to the record.
            super::record(
                &dir.path().join(OWNER_JOB_FILE),
                &sibling_name(dir.path(), 0),
            )
            .expect("a recorded sibling");

            assert_eq!(
                recorded_names(dir.path()),
                vec![job_name(dir.path()), sibling_name(dir.path(), 0)],
                "a group's own record did not read back as its own names"
            );
            drop(group);
        }

        /// A record naming a job this directory does not derive is skipped, not
        /// opened: the file says *that* a group is here, never *which*.
        #[test]
        fn a_name_this_directory_does_not_derive_is_skipped() {
            let dir = tempfile::tempdir().expect("tempdir");
            let base = job_name(dir.path());
            std::fs::write(
                dir.path().join(OWNER_JOB_FILE),
                format!("Local\\somebody-elses-job\n{base}\n{base}#notanindex\n{base}#1"),
            )
            .expect("a record");

            assert_eq!(
                recorded_names(dir.path()),
                vec![base.clone(), format!("{base}#1")],
                "a record chose a name the directory does not compute"
            );
            // And the rule itself, on the three ways a line can miss.
            assert!(derived_from(&base, &base));
            assert!(derived_from(&format!("{base}#12"), &base));
            assert!(!derived_from(&format!("{base}#"), &base));
            assert!(!derived_from(&format!("{base}-1"), &base));
            assert!(!derived_from("Local\\other", &base));
        }
    }

    /// One job object handle, closed when it goes out of scope.
    ///
    /// Closing is not bookkeeping here: the job is `KILL_ON_JOB_CLOSE`, so the
    /// last handle going away is what ends the tree.
    #[derive(Debug)]
    struct Job(OwnedHandle);

    impl Job {
        /// Take ownership of a handle a Win32 call returned, if it returned one.
        fn own(handle: HANDLE) -> Option<Self> {
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                return None;
            }
            // SAFETY: the handle came straight from a call that returns
            // ownership of it, and nothing else holds it.
            Some(Self(unsafe { OwnedHandle::from_raw_handle(handle.cast()) }))
        }

        fn as_raw(&self) -> HANDLE {
            self.0.as_raw_handle().cast::<c_void>()
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    use std::fs::File;

    use super::ProcessIdentity;

    /// Without a kernel lock there is no answer to "is anything still using
    /// this?", so the claim degrades to the directory's own existence and a
    /// sweeper is told to keep it.
    pub fn try_lock_exclusive(_file: &File) -> bool {
        true
    }

    /// No start token to be had here, so every identity carries `0` and none is
    /// ever reported live — which retains a directory rather than removing one
    /// still in use, the safe direction.
    pub fn start_token(_pid: i32) -> Option<u64> {
        None
    }

    /// No way to enumerate a member's tree here, so reaping falls back to the
    /// child the supervisor holds directly.
    pub fn stamped_for(_stamp: &str) -> Vec<ProcessIdentity> {
        Vec::new()
    }

    /// No CPU accounting either, so a member's silence is judged by its stream
    /// alone.
    pub fn consumed(_pid: i32) -> Option<u64> {
        None
    }

    /// Nothing is torn down through an unproven handle, so there is nothing for
    /// an ask to be given time to answer either.
    pub fn terminate(
        _scratch: &std::path::Path,
        _targets: &[ProcessIdentity],
        _asked: super::Ask,
    ) -> usize {
        0
    }

    /// Taking the lock here proves nothing: [`try_lock_exclusive`] always
    /// grants it, so a sweeper reading that as "nobody holds this" would
    /// reclaim a directory a live run is working in. Ownership degrades to the
    /// directory's own existence, and a sweeper is told to keep it.
    pub const LOCK_PROVES_OWNERSHIP: bool = false;

    /// Nothing groups a process tree here, so a group is the child alone.
    #[derive(Debug)]
    pub struct Group;

    impl Group {
        /// Nothing to open.
        pub fn open(_scratch: &std::path::Path) -> Result<Self, crate::error::Error> {
            Ok(Self)
        }

        /// Nothing to configure: there is no group to put the child in.
        pub fn prepare(&self, _command: &mut std::process::Command) -> std::io::Result<()> {
            Ok(())
        }

        /// Nothing to attach either, for the same reason.
        pub fn attach(&self, _child: &std::process::Child) -> std::io::Result<()> {
            Ok(())
        }

        /// Nothing to join either, for the same reason.
        pub fn join(&self, _child: &std::process::Child) -> std::io::Result<()> {
            Ok(())
        }

        /// Nothing was suspended, so nothing has to be started.
        pub fn start(&self, _child: &std::process::Child) -> std::io::Result<()> {
            Ok(())
        }

        /// Nothing provable to terminate.
        pub fn terminate(&self, _scratch: &std::path::Path) -> usize {
            0
        }
    }
}

pub use platform::stamped_for;
use platform::{try_lock_exclusive, LOCK_PROVES_OWNERSHIP};

/// This process's own identity.
///
/// Written once rather than per platform: what differs between them is only how
/// a start token is read. A platform that cannot read one leaves the `0` below,
/// which no real token ever equals — so an identity taken there is never
/// mistaken for a live process.
#[must_use]
pub fn own_identity() -> ProcessIdentity {
    // A pid past `i32::MAX` is reachable on Windows and would wrap to a negative
    // number, which [`recorded_identity`] rejects on the way back in. `0` names
    // no process on either platform, so such a run is judged by its lock alone
    // rather than by a number that would read as somebody else's.
    let pid = i32::try_from(std::process::id()).unwrap_or(0);
    ProcessIdentity {
        pid,
        start_token: platform::start_token(pid).unwrap_or(0),
    }
}

/// Whether `identity` still names the process it was taken from.
///
/// A platform that cannot answer for a token answers `None` here, which is never
/// equal to a recorded token — so an identity is reported live only where it can
/// be *proven* live, and a sweeper on such a platform falls back to the lock,
/// which is the independent half of the same proof.
#[must_use]
pub fn is_live(identity: ProcessIdentity) -> bool {
    platform::start_token(identity.pid).is_some_and(|token| token == identity.start_token)
}

/// One observation of the work under a scratch: how much CPU every live process
/// stamped for it has been charged between them, in microseconds.
///
/// Compared, never read. Two observations are a *rate* — see
/// [`worked`](Self::worked) — which is the whole of what [`work`] is
/// for.
///
/// One number rather than a process-by-process record, because the question is
/// about the tree rather than about any process in it, and a second signal is a
/// second thing to be sure of. A process that starts, or ends, is not tracked as
/// membership — it registers here as the CPU it was charged arriving in the
/// total or leaving it.
///
/// Opaque on purpose, and that is the invariant rather than a preference: a
/// comparison is only meaningful between two readings taken the same way of the
/// same stamp, and a caller that could name its own number could make an idle
/// tree compare as a busy one — the direction that spares a wedged member
/// forever. [`work`] is the only way to obtain one.
///
/// Not comparable for equality, and that is deliberate too: "the number moved"
/// was the rule once, and it is the one this replaces.
#[derive(Debug, Clone, Copy)]
pub struct Work(u64);

/// The share of one core a member's tree has to be charged, over the window
/// actually observed, before it counts as working — as a percentage.
///
/// Public because `docs/contract.md` states it and `tests/contract.rs` gates the
/// two against each other; this is the declaration, the document quotes it, and
/// neither can move without the other.
///
/// A rate rather than "the reading moved", because *moved* is a question about
/// the platform's accounting resolution — ten-millisecond ticks on Linux,
/// nanoseconds on macOS — which the same parked harness answers differently on
/// each. Coarsening the finer counter until they agreed was a calibration, and a
/// constant that makes a parked harness look idle on a quiet runner is one a
/// loaded runner can exceed.
///
/// The populations a rate separates are four orders of magnitude apart on every
/// platform. Measured here over ten seconds each: a parked process is charged
/// 0 µs/s; one waking every half-second — a harness with a heartbeat, the
/// noisiest thing a wedged tree holds — 121 µs/s, 0.012% of a core; a spin loop
/// 987,678 µs/s, 98.8%. One percent sits eighty times above the first pair and a
/// hundred times below the second, and load closes neither margin: a process
/// that is not running is not charged, and a spinning one would need a hundred
/// runnable threads per core to fall this far.
//
// llmlint: ignore-block[changed_behavior_has_e2e] the populations either side of
// this number have real journeys; the boundary itself has none, because holding a
// process at it for a whole bound is a verdict that flips with runner load — the
// flakiness this rate removes. It is covered either side in
// `member::tests::a_tree_is_judged_by_how_fast_it_is_charged_cpu`.
pub const WORKING_PERCENT_OF_A_CORE: u64 = 1;
// llmlint: ignore-end[changed_behavior_has_e2e]

impl Work {
    /// Whether the tree was working between this observation and `later`, taken
    /// `over` a window of wall-clock time.
    ///
    /// The comparison is a rate — CPU charged against wall time elapsed — held
    /// against [`WORKING_PERCENT_OF_A_CORE`]. It is the *magnitude* of the change
    /// rather than its sign, because a process leaving the tree takes its whole
    /// lifetime's CPU out of the total: a member whose child just finished a
    /// second of work is a member that was working, and a total that fell says
    /// so as plainly as one that rose.
    ///
    /// A window of nothing is no evidence of anything, and answers `false` —
    /// which condemns rather than spares. Every caller's window is at least one
    /// probe interval wide.
    #[must_use]
    pub fn worked(self, later: Self, over: Duration) -> bool {
        let charged = self.0.abs_diff(later.0);
        let window = u64::try_from(over.as_micros()).unwrap_or(u64::MAX);
        charged > window * WORKING_PERCENT_OF_A_CORE / 100
    }

    /// A reading this crate's own tests supply, so the rule can be driven over a
    /// sequence of observations without a real process to take them from.
    ///
    /// `#[cfg(test)]` is what keeps the invariant above true where it matters:
    /// no shipped build has a second way to make one, so no caller can hand the
    /// watchdog a number of its own choosing.
    #[cfg(test)]
    pub(crate) const fn of_micros(micros: u64) -> Self {
        Self(micros)
    }
}

/// A read-boundary fixture for the subprocess liveness journey. It withholds
/// one kernel read and records the very observation returned to Stall, rather
/// than taking a second observation that might hide a lost tree. Like the turn
/// boundary fixtures, it exists only in the suite's non-default build.
#[cfg(all(
    feature = "test-doubles",
    any(target_os = "linux", target_vendor = "apple")
))]
pub(crate) mod activity_fixture {
    use super::ProcessIdentity;

    #[derive(Clone, Copy, PartialEq, serde::Deserialize, serde::Serialize)]
    #[serde(rename_all = "kebab-case")]
    pub(crate) enum Kind {
        Arguments,
        StartToken,
        Enumeration,
    }

    #[derive(serde::Deserialize, serde::Serialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        pid: i32,
        miss: Kind,
    }

    struct Reading {
        request: Request,
        path: std::path::PathBuf,
        injected: bool,
        visible: bool,
    }

    std::thread_local! {
        static READING: std::cell::RefCell<Option<Reading>> = const { std::cell::RefCell::new(None) };
    }

    pub(crate) fn begin() {
        let request = std::env::var_os("ONEAGENTGRAPH_FIXTURE_ACTIVITY_READ")
            .map(std::path::PathBuf::from)
            .and_then(|path| {
                let request: Request = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
                if request.pid <= 0 {
                    return None;
                }
                std::fs::remove_file(&path).ok()?;
                Some(Reading {
                    request,
                    path,
                    injected: false,
                    visible: false,
                })
            });
        READING.with(|slot| *slot.borrow_mut() = request);
    }

    pub(crate) fn miss(pid: i32, kind: Kind) -> bool {
        READING.with(|slot| {
            let mut slot = slot.borrow_mut();
            let Some(reading) = slot.as_mut() else {
                return false;
            };
            if !reading.injected && reading.request.pid == pid && reading.request.miss == kind {
                reading.injected = true;
                true
            } else {
                false
            }
        })
    }

    pub(crate) fn membership(stamped: &[ProcessIdentity]) {
        READING.with(|slot| {
            if let Some(reading) = slot.borrow_mut().as_mut() {
                reading.visible = stamped
                    .iter()
                    .any(|identity| identity.pid == reading.request.pid);
            }
        });
    }

    pub(crate) fn end(found: bool) -> std::io::Result<()> {
        READING.with(|slot| {
            if let Some(reading) = slot.borrow_mut().take() {
                let report = serde_json::json!({
                    "pid": reading.request.pid, "miss": reading.request.miss,
                    "injected": reading.injected, "visible": reading.visible, "found": found,
                });
                let pending = reading.path.with_extension("pending");
                std::fs::write(&pending, report.to_string())?;
                std::fs::rename(pending, reading.path.with_extension("observed"))?;
            }
            Ok(())
        })
    }
}

/// Observe the work under `scratch` as it stands right now — or `None`, when
/// there is no tree there to ask.
///
/// The evidence is the same the reap and the sweep rest on — the stamp the
/// kernel fixed at `exec`, or the job object that stands in for it — so this
/// reaches a descendant whose parent has already exited, which is exactly the
/// process a supervisor's own view of its child cannot see.
///
/// **Nothing stamped answers `None`, not zero**, because a tree has to be
/// *found* before it can be read and the two are different facts. Membership on
/// neither platform spans a member's whole life: on POSIX the stamp is fixed at
/// `exec`, so it exists only while some process carries it, and on Windows the
/// group is a job object, which enumerates only the processes in it right now.
/// So a member has no tree to be asked about both before its first spawn and in
/// any gap between two of them — a round driven as a succession of children has
/// one every time a child exits. Folding that to `0` reported a tree nobody
/// could ask as a tree charged no CPU, which is how a member still starting its
/// CLIs was condemned, on Windows, before it had said anything.
///
/// What may be concluded from `None` is nothing at all, and that includes
/// nothing about the tree before it: a reading is of the processes stamped at
/// the moment it was taken, and a successor starts its own accounting at zero,
/// so two readings across a gap are of two populations. [`crate::member::Stall`]
/// is the caller that acts on this, and it states what it does with both.
///
/// A tree that *is* found and is charged nothing is a different answer and keeps
/// the old one: `Some(0)`, which is exactly the wedged member this watchdog
/// exists for.
#[must_use]
pub fn work(scratch: &Path) -> Option<Work> {
    let stamped = stamped_for(&crate::sealed::stamp(scratch).display().to_string());
    #[cfg(all(
        feature = "test-doubles",
        any(target_os = "linux", target_vendor = "apple")
    ))]
    activity_fixture::membership(&stamped);
    if stamped.is_empty() {
        return None;
    }
    Some(Work(
        stamped
            .into_iter()
            // A process this build cannot read counts as nothing, which is the
            // same answer a platform with no accounting at all gives: it makes a
            // tree look *less* busy, and the direction that errs is the one that
            // still condemns a wedged member.
            .filter_map(|identity| platform::consumed(identity.pid))
            .fold(0u64, u64::saturating_add),
    ))
}

/// Terminate every live process this scratch still holds — the member's own
/// process and everything it started, whether or not their parents are still
/// alive.
///
/// For a caller with nothing outstanding for the tree to answer. One that has
/// already asked — set the engine's cancel token — wants this module's
/// `reap_after_cancel` instead.
///
/// Returns how many were signalled. What "signalled" means is the platform's:
/// POSIX asks with `SIGTERM`, waits out the grace, and `SIGKILL`s whatever
/// declined; Windows terminates the job object the tree belongs to. Both end
/// with the same guarantee — nothing stamped for this scratch is still running —
/// which is the property the rule is for.
pub fn reap(scratch: &Path) -> usize {
    reap_with(scratch, Ask::Nothing)
}

/// [`reap`] for a caller that has already set the engine's cancel token.
///
/// The token is a real ask on both platforms — `oneharness_core` polls it on
/// atomics, with no signal involved — so what it needs is time to be answered,
/// which is the whole of what this adds. A member given it finishes the turn it
/// was stopped in and records what it did; one whose tree is destroyed inside
/// that first poll leaves an operator reading back a stall with no account of it
/// at all.
///
/// Exactly one [`GRACE`] separates the ask from the kill on either platform.
/// POSIX already spends it between its own `SIGTERM` and `SIGKILL`, so this
/// changes nothing there; Windows, whose job object is a compulsion with no ask
/// of its own, spends it here. A teardown that reaps again while waiting for its
/// engine calls [`reap`] for the second and later ones: the ask has already had
/// its answer time, and paying for it per poll would spend the run's patience
/// instead.
pub(crate) fn reap_after_cancel(scratch: &Path) -> usize {
    reap_with(scratch, Ask::Cancelled)
}

fn reap_with(scratch: &Path, asked: Ask) -> usize {
    // A sealed member's processes are stamped with its scratch inside the
    // domain's live area, so that is the stamp they are found by.
    let stamp = crate::sealed::stamp(scratch);
    let owned = stamped_for(&stamp.display().to_string());
    let own = own_identity();
    let targets: Vec<_> = owned
        .into_iter()
        .filter(|identity| *identity != own)
        .collect();
    // Nothing to compel, so nothing to wait for either: an ask is only worth a
    // grace period while there is still something under this scratch to answer
    // it.
    if targets.is_empty() {
        return 0;
    }
    platform::terminate(&stamp, &targets, asked)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The lock is the sweeper's proof: while a claim is held the directory is
    /// retained, and the instant it is dropped the directory is gone with it.
    #[test]
    fn a_held_claim_is_never_reclaimable() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = root.path().join("oneagentgraph-run-1");
        let owned = Owned::claim(&path).expect("claim");
        assert_eq!(owned.path(), path);
        let retained = reclaimable(&path).unwrap_err();
        assert!(retained.contains(&path.display().to_string()), "{retained}");
        // Retained on every platform, for reasons that are not the same one: a
        // kernel lock is proof a sweeper can act on, and a platform without one
        // has none to offer — so it keeps the directory rather than guessing.
        #[cfg(any(unix, windows))]
        assert!(retained.contains("still locked by its owner"), "{retained}");
        #[cfg(not(any(unix, windows)))]
        assert!(retained.contains("cannot be proven unused"), "{retained}");
        drop(owned);
        assert!(!path.exists(), "a released claim left its scratch behind");
    }

    /// A directory kept past its claim — the successor contract — survives the
    /// launcher, and its lock is free for the successor to claim in turn. That
    /// is the whole of the contract: the launcher sheds the directory, and the
    /// process meant to outlive it claims one it is then judged by.
    #[test]
    fn a_kept_claim_outlives_its_launcher_for_a_successor_to_claim() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = root.path().join("oneagentgraph-detached");
        let mut owned = Owned::claim(&path).expect("claim");
        owned.keep();
        drop(owned);
        assert!(path.exists(), "a kept claim was removed with its launcher");
        let successor = Owned::claim(&path).expect("a successor can claim what was kept");
        assert_eq!(successor.path(), path);
    }

    /// Two claims on one directory cannot both be granted, so a second run
    /// cannot adopt scratch a live one is working in.
    ///
    /// Held wherever the kernel backs the lock — an `flock` on POSIX, a
    /// `LockFileEx` byte range on Windows — and both refuse a second acquisition
    /// even from the process already holding the first, which is what makes this
    /// assertable in one process.
    #[cfg(any(unix, windows))]
    #[test]
    fn a_second_claim_on_one_directory_is_refused() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = root.path().join("oneagentgraph-contended");
        let _first = Owned::claim(&path).expect("claim");
        let err = Owned::claim(&path).unwrap_err();
        assert!(
            err.to_string().contains("already owned by a live process"),
            "{err}"
        );
    }

    /// A directory with no readable lock is retained rather than removed:
    /// nothing about it was proven, and proving nothing must remove nothing.
    #[test]
    fn a_directory_with_no_lock_is_retained() {
        let root = tempfile::tempdir().expect("tempdir");
        let path = root.path().join("predates-the-lock");
        std::fs::create_dir_all(&path).expect("mkdir");
        let retained = reclaimable(&path).unwrap_err();
        assert!(retained.contains("no readable owner.lock"), "{retained}");
    }

    /// A lock recorded by a process that is still itself pins the directory,
    /// even once the lock has been released — the two proofs are independent.
    #[cfg(any(unix, windows))]
    #[test]
    fn a_live_recorded_identity_pins_the_directory() {
        let root = tempfile::tempdir().expect("tempdir");
        let own = own_identity();

        // Each case gets its own directory rather than rewriting one lock file
        // in place. A kernel lock is held by an *open handle*, and rewriting a
        // file this process has already opened and closed makes the second
        // acquisition depend on the first's close having been observed — which
        // is a race the test would lose occasionally and the code never runs.
        let recorded = |name: &str, record: &str| {
            let path = root.path().join(name);
            std::fs::create_dir_all(&path).expect("mkdir");
            std::fs::write(path.join(OWNER_LOCK_FILE), record).expect("write");
            path
        };

        let live = recorded("live", &format!("{} {}\n", own.pid, own.start_token));
        let retained = reclaimable(&live).unwrap_err();
        assert!(retained.contains("still that process"), "{retained}");

        // The same pid with a start token nobody holds is a recycled number, and
        // recycling is exactly what the token exists to see through.
        let recycled = recorded("recycled", &format!("{} 1\n", own.pid));
        assert_eq!(reclaimable(&recycled), Ok(()));

        // An unparseable record proves nothing about a live process, so the lock
        // is the only proof left — and it is free.
        let torn = recorded("torn", "not a record\n");
        assert_eq!(reclaimable(&torn), Ok(()));
    }

    /// A lock file is external input, so a record this crate would never have
    /// written is refused at the boundary rather than carried into a platform
    /// call.
    ///
    /// The direction matters as much as the refusal. A rejected record leaves the
    /// kernel lock as the only proof, and here that lock is free — so these are
    /// reclaimable, which is the answer for a directory nothing can be shown to
    /// be using. What must never happen is the other reading: a non-positive pid
    /// treated as an identity, which is `kill`'s whole-process-group address on
    /// POSIX and widens into an unrelated live pid on Windows.
    #[test]
    fn a_lock_recording_no_identity_this_crate_would_write_is_refused() {
        let root = tempfile::tempdir().expect("tempdir");
        for (name, record) in [
            ("negative", "-1 1\n"),
            ("group", "-4242 1\n"),
            ("zero", "0 1\n"),
            // The shape, not just the number: `claim` writes two fields, so a
            // third is a file somebody else wrote.
            ("trailing", "4242 99 someone-elses-record\n"),
            ("second-line", "4242 99\n7 7\n"),
        ] {
            let path = root.path().join(name);
            std::fs::create_dir_all(&path).expect("mkdir");
            std::fs::write(path.join(OWNER_LOCK_FILE), record).expect("write");
            assert_eq!(
                recorded_identity(&path.join(OWNER_LOCK_FILE)),
                None,
                "{record:?}"
            );
            assert_eq!(reclaimable(&path), Ok(()), "{record:?}");
        }

        // And the boundary is a check, not a blanket refusal: the record `claim`
        // actually writes still reads back as the identity it names.
        let path = root.path().join("positive");
        std::fs::create_dir_all(&path).expect("mkdir");
        std::fs::write(path.join(OWNER_LOCK_FILE), "4242 99\n").expect("write");
        assert_eq!(
            recorded_identity(&path.join(OWNER_LOCK_FILE)),
            Some(ProcessIdentity {
                pid: 4242,
                start_token: 99
            })
        );
    }

    /// A scratch that cannot be created, or whose lock cannot be opened, is a
    /// refusal naming the path — a run that proceeded without ownership would
    /// have nothing to hold against a sweep.
    #[test]
    fn a_scratch_that_cannot_be_claimed_names_its_path() {
        let root = tempfile::tempdir().expect("tempdir");
        let blocked = root.path().join("not-a-directory");
        std::fs::write(&blocked, "").expect("write");
        let err = Owned::claim(blocked.join("child")).unwrap_err();
        assert!(err.to_string().contains("cannot create scratch"), "{err}");
    }

    /// Darwin's listing, recorded in the kernel's shape: `allproc` walked newest
    /// first, so `launchd` (pid 1, the oldest process) is the last pid filled,
    /// followed by the zeroed slots the kernel had no process for.
    ///
    /// Every filled pid is kept, the oldest included, and no spare slot is —
    /// read from the buffer alone, because the call's return value is a count
    /// that was once divided by four again and kept only the newest quarter.
    #[test]
    fn every_pid_darwin_filled_is_listed_down_to_launchd_and_no_spare_slot_is() {
        let filled: [std::ffi::c_int; 9] = [7311, 7309, 6002, 4410, 812, 377, 96, 88, 1];
        let mut buffer = filled.to_vec();
        buffer.extend([0; 64]);

        assert_eq!(listed_pids(&buffer), filled.to_vec());
        assert!(listed_pids(&[0; 64]).is_empty());
    }

    /// A `numer / denom` ns timebase, spelled the way `mach_timebase_info`
    /// reports one.
    fn timebase(numer: u64, denom: u64) -> Timebase {
        Timebase {
            numer: NonZeroU64::new(numer).expect("a non-zero numerator"),
            denom: NonZeroU64::new(denom).expect("a non-zero denominator"),
        }
    }

    /// One second of CPU on an Intel Mac: `hw.tbfrequency` is 1 GHz, a tick is
    /// a nanosecond, and the timebase is the 1/1 the old reading assumed.
    #[test]
    fn an_intel_timebase_reads_a_tick_as_a_nanosecond() {
        let intel = Timebase::of_frequency(1_000_000_000).expect("a 1 GHz timebase");
        assert_eq!(intel, timebase(1, 1));
        assert_eq!(intel.micros(1_000_000_000), 1_000_000);
        assert_eq!(intel.micros(1_999), 1);
    }

    /// One second of CPU on Apple Silicon is 24 million ticks of its 24 MHz
    /// timebase, 125/3 ns each — and has to read as one second, not the 24 ms
    /// (2.4% of a core) that treating a tick as a nanosecond produced.
    #[test]
    fn an_apple_silicon_timebase_reads_a_second_of_ticks_as_a_second() {
        let apple = Timebase::of_frequency(24_000_000).expect("a 24 MHz timebase");
        assert_eq!(apple, timebase(125, 3));
        assert_eq!(apple.micros(24_000_000), 1_000_000);
        assert_eq!(apple.micros(24), 1);
        assert_eq!(apple.micros(23), 0);
    }

    /// An x86_64 build under Rosetta reads the same kernel counters a native
    /// one does, so its second of CPU is still 24 million native ticks. Its own
    /// `mach_timebase_info` describes the translated clock instead, and reading
    /// the counters through that would be the 1/1 defect again; the host's
    /// `hw.tbfrequency` is not translated, and converts them correctly.
    #[test]
    fn a_rosetta_process_converts_native_ticks_by_the_host_frequency() {
        let native_ticks_in_a_second = 24_000_000;
        let translated_view = timebase(1, 1);
        let host = Timebase::of_frequency(24_000_000).expect("a 24 MHz timebase");

        assert_eq!(host.micros(native_ticks_in_a_second), 1_000_000);
        assert_eq!(translated_view.micros(native_ticks_in_a_second), 24_000);
    }

    /// A lifetime's total times the numerator is past `u64::MAX` long before
    /// the microseconds are, and neither may wrap: the product is exact, and
    /// a total that does not fit even as microseconds saturates.
    #[test]
    fn a_large_tick_total_neither_wraps_nor_loses_its_value() {
        let apple = Timebase::of_frequency(24_000_000).expect("a 24 MHz timebase");
        assert_eq!(apple.micros(u64::MAX), u64::MAX / 24);
        let one_hertz = Timebase::of_frequency(1).expect("a 1 Hz timebase");
        assert_eq!(one_hertz.micros(u64::MAX), u64::MAX);
        assert_eq!(Timebase::of_frequency(0), None);
    }

    /// This process is stamped for nothing, so a sweep of an unstamped scratch
    /// signals nothing — and never itself.
    #[test]
    fn reaping_an_unstamped_scratch_signals_nothing() {
        let root = tempfile::tempdir().expect("tempdir");
        assert_eq!(reap(root.path()), 0);
        assert!(stamped_for("/no/such/scratch").is_empty());
    }

    /// This process's own identity is live by construction; a pid that cannot
    /// exist is not.
    #[cfg(any(unix, windows))]
    #[test]
    fn an_identity_answers_for_the_process_it_was_taken_from() {
        assert!(is_live(own_identity()));
        assert!(!is_live(ProcessIdentity {
            pid: -1,
            start_token: 0
        }));
    }
}
