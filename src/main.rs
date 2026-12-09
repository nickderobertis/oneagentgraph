//! The `oneagentgraph` binary.
//!
//! Every verb `docs/contract.md` lists, and the exit codes it assigns them: `0`
//! every member settled successfully, `1` a member failed or died, `2` invalid
//! config — plus `3`, which only `interrupt` answers with and which is a *fact*
//! rather than a failure (there was no controllable turn in flight). Nothing here
//! does the work — each verb parses its arguments, resolves where the run state
//! lives, and hands off to the library.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use oneagentgraph::cli::{
    CancelArgs, Cli, Command, HistoryArgs, HistoryCommand, InterruptArgs, MemberArgs, OutputFormat,
    PersonaArgs, PersonaCommand, RenderArgs, RunArgs, SmokeArgs, SweepArgs, ValidateArgs,
};
use oneagentgraph::config::GraphConfig;
use oneagentgraph::control::Delivery;
use oneagentgraph::error::{
    Error, EXIT_INVALID_CONFIG, EXIT_MEMBER_FAILED, EXIT_NO_CONTROLLABLE_TURN, EXIT_SUCCESS,
};
use oneagentgraph::event::{Emitter, EventFilter, EventKind, Labels, TurnInterrupted};
use oneagentgraph::persona::{Persona, PERSONA_TEMPLATE};
use oneagentgraph::render::Text;
use oneagentgraph::resolve::Resolver;
use oneagentgraph::scratch::{Owned, SCRATCH_PREFIX};
use oneagentgraph::{config, health, history, judge_only, run, smoke, sweep};

/// Where run state lives unless the environment says otherwise.
const STATE_DIR_ENV: &str = "ONEAGENTGRAPH_STATE_DIR";

/// The `oneharness` binary a run drives, overridable so a test — or a host with
/// a pinned install — can name its own.
///
/// There is no companion for `onejudge`: `docs/contract.md` runs that one through
/// its library, so no build of this crate has a `onejudge` binary to point at.
const ONEHARNESS_BIN_ENV: &str = "ONEAGENTGRAPH_ONEHARNESS_BIN";

fn main() -> ExitCode {
    let cli = Cli::parse();
    // `vars()` panics on an environment this process did not choose: one
    // variable that is not UTF-8 would take down every verb, including the ones
    // that never read the environment. Every consumer here wants a `String`, so
    // a name or value that is not one is a variable this crate cannot act on
    // and drops, rather than a reason to abort.
    let env: BTreeMap<String, String> = std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    match dispatch(cli.command, &env) {
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(err) => {
            eprintln!("oneagentgraph: {err}");
            ExitCode::from(u8::try_from(exit_for(&err)).unwrap_or(1))
        }
    }
}

/// The exit code one failure carries.
fn exit_for(err: &Error) -> i32 {
    match err {
        Error::InvalidConfig(_) => EXIT_INVALID_CONFIG,
        Error::MemberFailed { .. } => EXIT_MEMBER_FAILED,
        // `Error` is `#[non_exhaustive]`, so a variant added later still exits
        // with a code rather than failing to compile this dispatch — and it
        // exits `1`, the contract's "a member failed or died", because a failure
        // this build cannot name is not one it can call an invalid config.
        _ => EXIT_MEMBER_FAILED,
    }
}

/// Run one command, returning the code it exits with.
fn dispatch(command: Command, env: &BTreeMap<String, String>) -> Result<i32, Error> {
    match command {
        Command::Run(args) => run_graph(*args, env),
        Command::Validate(args) => validate(&args, env),
        Command::Trigger(args) => signal(&args, env, run::Signal::Trigger),
        Command::Cancel(args) => cancel(&args, env),
        Command::Interrupt(args) => interrupt(&args, env),
        Command::History(args) => show_history(&args, env),
        Command::Health => {
            let report = health::read()?;
            println!(
                "{}",
                serde_json::to_string_pretty(&report).unwrap_or_default()
            );
            Ok(EXIT_SUCCESS)
        }
        Command::Smoke(args) => run_smoke(&args, env),
        Command::Sweep(args) => sweep_scratch(&args, env),
        Command::Persona(args) => persona(&args),
        Command::Render(args) => render(&args),
        Command::MemberHost(args) => oneagentgraph::host::serve(&args.spec, env),
    }
}

/// `oneagentgraph render`: a stored journal through the same [`Text`] writer
/// `run --output text` streams through, so the two views cannot say different
/// things about one envelope.
fn render(args: &RenderArgs) -> Result<i32, Error> {
    use std::io::Write as _;
    let mut text = Text::new(std::io::stdout().lock());
    let copied = match &args.file {
        Some(path) => std::fs::File::open(path)
            .and_then(|mut journal| std::io::copy(&mut journal, &mut text))
            .map_err(|err| format!("cannot read {}: {err}", path.display())),
        None => std::io::copy(&mut std::io::stdin().lock(), &mut text)
            .map_err(|err| format!("cannot read stdin: {err}")),
    };
    copied
        .and_then(|_| text.flush().map_err(|err| format!("cannot write: {err}")))
        .map_err(Error::InvalidConfig)?;
    Ok(EXIT_SUCCESS)
}

/// The task this invocation names, from whichever flag carries it.
///
/// One reader for both the foreground run and the `--detach` preflight: the
/// detached child is handed these same flags, so a preflight that resolved the
/// task differently would be checking a different invocation than the one it
/// goes on to launch.
fn requested_task(args: &RunArgs) -> Result<Option<String>, Error> {
    match (&args.task, &args.task_file) {
        (Some(_), Some(_)) => Err(Error::InvalidConfig(
            "--task and --task-file both name the task; give exactly one".into(),
        )),
        (Some(text), None) => Ok(Some(text.clone())),
        (None, Some(path)) => Ok(Some(std::fs::read_to_string(path).map_err(|err| {
            Error::InvalidConfig(format!("cannot read --task-file {}: {err}", path.display()))
        })?)),
        (None, None) => Ok(None),
    }
}

/// The filter this invocation names, from a file or straight off the argv.
///
/// A spec that starts with `{` is the document itself — the shape `onepipeline`
/// passes through when it runs this binary — and anything else is a path to one.
/// Inline is read as JSON, which is what a caller composing one line of argv
/// writes; a file is read as YAML, of which JSON is a subset, so a filter kept
/// beside a graph is written the same way it would be written *inside* that
/// graph's `events.filter`.
///
/// One reader for both the foreground run and the `--detach` preflight, for the
/// same reason [`requested_task`] is one: the child is handed the same flag, so
/// a preflight that read it differently would be checking another invocation.
fn requested_filter(args: &RunArgs) -> Result<Option<EventFilter>, Error> {
    let Some(spec) = &args.event_filter else {
        return Ok(None);
    };
    let filter: EventFilter = if spec.trim_start().starts_with('{') {
        serde_json::from_str(spec)
            .map_err(|err| Error::InvalidConfig(format!("--event-filter is not a filter: {err}")))?
    } else {
        let document = std::fs::read_to_string(spec).map_err(|err| {
            Error::InvalidConfig(format!("cannot read --event-filter {spec}: {err}"))
        })?;
        oneagentgraph::yaml::from_str(&document)
            .map_err(|err| Error::InvalidConfig(format!("{spec} is not a filter: {err}")))?
    };
    // Named here as well as inside the run: `--detach` reports a started run
    // without ever reaching `run::run`, and a spec it could not honour must be
    // the exit 2 it is rather than a child that dies out of sight.
    filter
        .validate()
        .map_err(|why| Error::InvalidConfig(format!("`--event-filter`: {why}")))?;
    Ok(Some(filter))
}

/// `--continues` and `--compact-above-tokens`, parsed: the run id is held to the
/// alphabet a run id is minted in before it is joined onto the state directory.
fn requested_continues(args: &RunArgs) -> Result<Option<run::Continues>, Error> {
    args.continues
        .as_deref()
        .map(|raw| {
            Ok(run::Continues {
                run: run::RunId::parse(raw)
                    .map_err(|err| Error::InvalidConfig(format!("`--continues`: {err}")))?,
                compact_above_tokens: args.compact_above_tokens,
            })
        })
        .transpose()
}

/// `oneagentgraph run`.
fn run_graph(args: RunArgs, env: &BTreeMap<String, String>) -> Result<i32, Error> {
    if args.judge_only {
        return judge_only(&args, env);
    }
    let task = requested_task(&args)?;
    let request = run::Request {
        graph: config::ConfigRef(args.graph.clone()),
        task,
        filter: requested_filter(&args)?,
        dir: args.dir.clone().unwrap_or_else(|| PathBuf::from(".")),
        labels: args
            .label
            .iter()
            .map(|raw| run::parse_label(raw))
            .collect::<Result<Vec<_>, _>>()?,
        overrides: args
            .set
            .iter()
            .map(|raw| run::parse_set(raw))
            .collect::<Result<Vec<_>, _>>()?,
        state_dir: state_dir(env),
        oneharness_bin: oneharness_bin(env),
        follow_events: args.follow_events.clone(),
        continues: requested_continues(&args)?,
    };
    if args.detach {
        return detach(&args, env);
    }
    let sink: Box<dyn std::io::Write + Send> = match args.output {
        OutputFormat::Json => Box::new(std::io::stdout()),
        OutputFormat::Text => Box::new(Text::new(std::io::stdout())),
    };
    run::run(&request, sink, env)
}

/// `oneagentgraph run --judge-only`: one member's judge side over `--input`,
/// streaming the run as `run` does and exiting with the verdict — or, with
/// `--bar-fingerprint`, the digest of the bar it would judge against, alone.
///
/// Every refusal before the judgement starts exits 2, which is both the
/// contract's invalid-config code and the judge-only "could not judge".
fn judge_only(args: &RunArgs, env: &BTreeMap<String, String>) -> Result<i32, Error> {
    let target = judge_only::Target {
        graph: config::ConfigRef(args.graph.clone()),
        member: run::MemberName::parse(
            args.member
                .as_deref()
                .expect("clap requires --member with --judge-only"),
        )?,
        persona: args.persona.clone(),
        overrides: args
            .set
            .iter()
            .map(|raw| run::parse_set(raw))
            .collect::<Result<Vec<_>, _>>()?,
        dir: args.dir.clone().unwrap_or_else(|| PathBuf::from(".")),
    };
    if args.bar_fingerprint {
        println!("{}", judge_only::bar_fingerprint(&target, env)?);
        return Ok(EXIT_SUCCESS);
    }
    let input = match args.input.as_deref() {
        None => {
            return Err(Error::InvalidConfig(
                "--judge-only needs --input PATH (or `-` for stdin), or --bar-fingerprint".into(),
            ))
        }
        Some("-") => {
            let mut text = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin().lock(), &mut text)
                .map_err(|err| Error::InvalidConfig(format!("cannot read --input -: {err}")))?;
            judge_only::Input::Text(text)
        }
        Some(path) => judge_only::Input::File(PathBuf::from(path)),
    };
    let request = judge_only::Request {
        target,
        input,
        artifacts: args.artifact.clone(),
        task: requested_task(args)?,
        labels: args
            .label
            .iter()
            .map(|raw| run::parse_label(raw))
            .collect::<Result<Vec<_>, _>>()?,
        filter: requested_filter(args)?,
        state_dir: state_dir(env),
        oneharness_bin: oneharness_bin(env),
    };
    let sink: Box<dyn std::io::Write + Send> = match args.output {
        OutputFormat::Json => Box::new(std::io::stdout()),
        OutputFormat::Text => Box::new(Text::new(std::io::stdout())),
    };
    let judged = judge_only::run(&request, sink, env)?;
    match &judged.verdict {
        judge_only::Verdict::Pass => {}
        judge_only::Verdict::Fail { findings } => {
            eprintln!(
                "oneagentgraph: {} failed its bar ({}):",
                request.target.member, judged.bar_fingerprint
            );
            for finding in findings.iter() {
                eprintln!("  - {finding}");
            }
        }
        judge_only::Verdict::CouldNotJudge { reason } => {
            eprintln!(
                "oneagentgraph: {} could not judge the input: {reason}",
                request.target.member
            );
        }
    }
    Ok(judged.verdict.exit_code())
}

/// `oneagentgraph run --detach`: relaunch this same binary without `--detach`,
/// print `{run_id, events_path, pid}`, and exit 0.
///
/// The child is the run; this process only reports where to watch it. It is
/// spawned with its stream discarded rather than inherited, because the caller
/// has been handed a path to the same events and a terminal that closes must not
/// take the run with it.
fn detach(args: &RunArgs, env: &BTreeMap<String, String>) -> Result<i32, Error> {
    // Before anything is spawned. The child writes its record and *then* builds
    // every member's invocation, so a graph that cannot run — an unpairable
    // model, a persona that will not load — produces a record and dies. Waiting
    // only for a record to appear would report that as a started run: `{run_id,
    // …}` on stdout and exit 0, for a config the contract gives exit 2.
    let overrides = args
        .set
        .iter()
        .map(|raw| run::parse_set(raw))
        .collect::<Result<Vec<_>, _>>()?;
    // Against the task this invocation actually carries, not a stand-in: the
    // child is handed the same flags, so a taskless `--detach` is the same
    // invalid config the foreground run exits 2 for — and reporting it as a
    // started run on stdout is the exact failure this preflight exists for.
    let task = requested_task(args)?;
    // For the same reason: a `--event-filter` naming a file that is not there,
    // or a matcher that could match nothing, is an invalid invocation whichever
    // side of the fork runs it.
    requested_filter(args)?;
    preflight(
        &args.graph,
        &overrides,
        RunEnvironment::Read,
        env,
        task.as_deref(),
    )?;

    let state = state_dir(env);
    let before: Vec<run::RunId> = history::list(&state)
        .into_iter()
        .map(|r| r.run_id)
        .collect();
    let executable = std::env::current_exe()
        .map_err(|err| Error::InvalidConfig(format!("cannot find this binary: {err}")))?;
    let mut command = std::process::Command::new(executable);
    command.arg("run").arg(&args.graph);
    if let Some(task) = &args.task {
        command.args(["--task", task]);
    }
    if let Some(path) = &args.task_file {
        command.arg("--task-file").arg(path);
    }
    if let Some(dir) = &args.dir {
        command.arg("--dir").arg(dir);
    }
    for label in &args.label {
        command.args(["--label", label]);
    }
    for set in &args.set {
        command.args(["--set", set]);
    }
    if let Some(spec) = &args.event_filter {
        command.args(["--event-filter", spec]);
    }
    if let Some(path) = &args.follow_events {
        command.arg("--follow-events").arg(path);
    }
    if let Some(run) = &args.continues {
        command.args(["--continues", run]);
    }
    if let Some(threshold) = args.compact_above_tokens {
        command.args(["--compact-above-tokens", &threshold.to_string()]);
    }
    let child = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|err| Error::InvalidConfig(format!("cannot detach: {err}")))?;

    // The run id is the child's to mint, so it is read back from the state
    // directory rather than guessed here — a guess would be a second source for
    // an identifier the record already owns.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if let Some(record) = history::list(&state)
            .into_iter()
            .find(|record| !before.contains(&record.run_id))
        {
            println!(
                "{}",
                serde_json::to_string(&run::Started {
                    run_id: record.run_id,
                    events_path: record.events_path,
                    pid: child.id(),
                })
                .unwrap_or_default()
            );
            return Ok(EXIT_SUCCESS);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    Err(Error::InvalidConfig(
        "the detached run did not record itself; check the graph with `oneagentgraph validate`"
            .into(),
    ))
}

/// The task `validate` checks a member's invocation against.
///
/// `validate` is given a graph and nothing else, and a graph is not invalid for
/// lacking prose nobody has typed yet — so a stand-in stands in for the one a
/// run would carry. This is the *only* caller entitled to one: a `--detach`
/// preflight knows the real task, and substituting here is how a taskless run
/// was reported as started.
const VALIDATE_TASK: &str = "validate: no task is run";

/// `oneagentgraph validate`.
///
/// Everything `run` does short of launching: the graph parses, its schema holds,
/// its `deps` can be satisfied, and **every member's invocation is built** — so a
/// persona the crate cannot read, a base the merge cannot compose with, and a
/// model paired with a chain of two harness families are all found here rather
/// than after a paid turn has been spent on the members that did start.
fn validate(args: &ValidateArgs, env: &BTreeMap<String, String>) -> Result<i32, Error> {
    let graph = preflight(
        &args.graph,
        &[],
        RunEnvironment::Ignore,
        env,
        Some(VALIDATE_TASK),
    )?;
    println!("{}: {} member(s) OK", graph.name, graph.members.len());
    Ok(EXIT_SUCCESS)
}

/// Whether a preflight reads what the run's *environment* says about the graph
/// — `ONEAGENTGRAPH_BACKGROUND` — beside the flags it was handed.
///
/// A `--detach` preflight does, because the child it launches inherits that
/// environment and would refuse on it out of sight; `validate` does not, because
/// it is asked about a document rather than about a run, and takes no `--set`
/// for the same reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunEnvironment {
    /// Apply what the environment says, before the flags.
    Read,
    /// Check the document and the flags alone.
    Ignore,
}

/// Everything `run` does short of launching, without reporting anything.
///
/// Shared with `--detach`, which must not answer `{run_id, …}` and exit 0 for a
/// graph that cannot run: the child writes its record *before* it builds member
/// invocations, so a failure past that point would otherwise reach the caller as
/// a started run. The contract gives that case exit 2, and this is where the
/// parent earns it.
fn preflight(
    graph_ref: &str,
    overrides: &[run::Override],
    environment: RunEnvironment,
    env: &BTreeMap<String, String>,
    task: Option<&str>,
) -> Result<GraphConfig, Error> {
    let mut resolver = Resolver::new();
    let reference = config::ConfigRef(graph_ref.to_string());
    let document = resolver.resolve(&reference, None)?.clone();
    // Parsed loosely, overridden, and only then read as a graph, through the
    // reader `run` itself uses. Checking the document as written would pass a `--set`
    // that names nothing, and `--detach` forwards those to the child.
    let graph = run::read_graph(&document.content, graph_ref, |parsed| {
        if environment == RunEnvironment::Read {
            run::apply_background_env(parsed, env)?;
        }
        run::apply_overrides(parsed, overrides)
    })?;
    config::validate(&graph)?;
    // Which domain each member is sealed in, read against the graph document's
    // own directory — and the refusal of a member that cannot be held to one.
    let domains = oneagentgraph::sealed::validate(&graph, document.base_dir.as_deref())?;
    run::ready_order(&graph)?;

    // The generated configs go to a directory that is thrown away: what is being
    // checked is that they *can* be generated, not what they say. The task is
    // the caller's to supply, because the two callers mean different things by
    // its absence — see [`VALIDATE_TASK`].
    // Removed when this claim drops, on the way out of *every* path rather than
    // only the one that reaches the end: a refusal is the common case here, and
    // a `validate` that leaked a directory per failed attempt would be one of
    // the things a sweep exists to clean up after.
    let scratch = tempdir(env, "validate")?;
    for (name, member) in &graph.members {
        let member_scratch = scratch.path().join(name);
        let context = oneagentgraph::invoke::Context {
            domain: domains.get(name).and_then(Option::as_ref),
            dir: Path::new("."),
            scratch: &member_scratch,
            graph_dir: document.base_dir.as_deref(),
            personas: graph.personas.as_deref(),
            task,
            task_text: oneagentgraph::config::TaskText::under(graph.version),
            session: "validate",
            oneharness_bin: &oneharness_bin(env),
            background: graph.is_background(name),
        };
        oneagentgraph::invoke::build(member, &context, &mut resolver)
            .map_err(|err| Error::InvalidConfig(format!("member {name:?}: {err}")))?;
    }
    Ok(graph)
}

/// `oneagentgraph trigger`: leave the run a signal to pick up.
fn signal(
    args: &MemberArgs,
    env: &BTreeMap<String, String>,
    kind: run::Signal,
) -> Result<i32, Error> {
    let member = run::MemberName::parse(&args.member)?;
    let run_id = run::RunId::parse(&args.run)?;
    run::signal(&state_dir(env), &run_id, &member, kind)?;
    println!("{}: {} {}", args.run, args.member, kind.as_str());
    Ok(EXIT_SUCCESS)
}

use std::path::Path;

/// `oneagentgraph cancel`.
fn cancel(args: &CancelArgs, env: &BTreeMap<String, String>) -> Result<i32, Error> {
    let scope = match args.member.as_deref() {
        Some(named) => run::CancelScope::member(named)?,
        None => run::CancelScope::run(),
    };
    let state = state_dir(env);
    let record = history::show(&state, &args.run)?;
    if let Some(named) = &args.member {
        record.require_member(named)?;
    }
    let root = state.join(&record.run_id);
    // One implementation serves this command and the live library handle, so a
    // change to signal scope or process-tree reaping cannot land on only one.
    let mode: run::CancelMode = args.mode.into();
    let reaped = run::cancel(&root, &record.run_id, &scope, mode)?;
    println!(
        "{}: cancelled{}{}",
        args.run,
        args.member
            .as_ref()
            .map(|m| format!(" member {m}"))
            .unwrap_or_default(),
        if mode == run::CancelMode::Kill {
            format!(", {reaped} process(es) signalled")
        } else {
            String::new()
        }
    );
    Ok(EXIT_SUCCESS)
}

/// `oneagentgraph interrupt`: redirect a member's in-flight turn.
///
/// `cancel`'s sibling, addressed the same way and through the same plumbing — the
/// run record says which members exist, and the member's own scratch is where the
/// run wrote down where its turn is addressed. What differs is the intent: `cancel`
/// ends a turn and the worker's accumulated context goes with it, and this
/// redirects one that keeps running.
///
/// The addressing and the delivery are [`oneagentgraph::control::interrupt`],
/// which a library caller reaches the same way; what this verb adds is the two
/// halves only a process has — the exit code, and the event. Every outcome
/// publishes one `turn-interrupted`, including the ones that did not land: a
/// verb that stayed quiet unless it worked would leave "the lever was pulled and
/// nothing happened" visible only in an exit code.
fn interrupt(args: &InterruptArgs, env: &BTreeMap<String, String>) -> Result<i32, Error> {
    let member = run::MemberName::parse(&args.member)?;
    let input = redirection(args)?;
    let run_id = run::RunId::parse(&args.run)?;
    let bytes = input.as_ref().map_or(0, |text| text.len() as u64);
    let delivery = oneagentgraph::control::interrupt(
        &state_dir(env),
        &run_id,
        &member,
        input.as_deref(),
        &oneharness_bin(env),
    )?;

    // A sealed member's interrupt is published as its classification: the words
    // an unsealed one carries can quote the interrupt process's own output.
    let sealed = oneagentgraph::control::sealed_domain(&state_dir(env), &run_id, &member)
        .map(|domain| (domain, delivery.outcome()));
    let (code, reason) = match delivery {
        Delivery::Delivered => (EXIT_SUCCESS, None),
        Delivery::NoTurn(reason) => (EXIT_NO_CONTROLLABLE_TURN, Some(reason)),
        Delivery::Failed(reason) => (EXIT_MEMBER_FAILED, Some(reason)),
        // A redirection oneharness would not take is an argument this caller got
        // wrong, and nothing was ever delivered — so it refuses like every other
        // bad argument, before any event claims a lever was pulled.
        Delivery::Invalid(reason) => {
            // Published for a sealed member, whose run did take the request
            // before the redirection was refused: the outcome is the whole of
            // what an observer of the run is told.
            if sealed.is_some() {
                publish(
                    &run_id,
                    member.as_str(),
                    bytes,
                    Some(reason.clone()),
                    sealed.as_ref(),
                );
            }
            return Err(Error::InvalidConfig(format!("--input: {reason}")));
        }
    };
    publish(
        &run_id,
        member.as_str(),
        bytes,
        reason.clone(),
        sealed.as_ref(),
    );
    // Exit 3 is a fact rather than an error, so it says so on stdout with the
    // event; only a delivery that was attempted and failed is a diagnostic.
    if code == EXIT_MEMBER_FAILED {
        eprintln!(
            "oneagentgraph: {}: could not interrupt member {member}: {}",
            args.run,
            reason.unwrap_or_default()
        );
    }
    Ok(code)
}

/// The redirection this invocation carries, from whichever flag names it.
fn redirection(args: &InterruptArgs) -> Result<Option<String>, Error> {
    let text = match (&args.input, &args.input_file) {
        (Some(_), Some(_)) => {
            return Err(Error::InvalidConfig(
                "--input and --input-file both name the redirection; give at most one".into(),
            ))
        }
        (Some(text), None) => text.clone(),
        (None, Some(path)) => std::fs::read_to_string(path).map_err(|err| {
            Error::InvalidConfig(format!(
                "cannot read --input-file {}: {err}",
                path.display()
            ))
        })?,
        (None, None) => return Ok(None),
    };
    // Refused here rather than passed on: a blank redirection stops the turn and
    // says nothing, which is `cancel` spelled the long way round and not what the
    // caller asked for.
    if text.trim().is_empty() {
        return Err(Error::InvalidConfig(
            "--input is blank, so it would redirect the turn at nothing; send no --input to only \
             stop it"
                .into(),
        ));
    }
    Ok(Some(text))
}

/// Publish this interrupt as the contract's event, on this process's own stream.
///
/// Its own stream id and its own `seq`, because the envelope's `stream` is "a
/// unique id per producing process" and this *is* one — the run holds its events
/// file open and writes at its own offset, so a second writer appending there
/// would overwrite the line the run wrote next.
fn publish(
    run_id: &run::RunId,
    member: &str,
    input_bytes: u64,
    reason: Option<String>,
    sealed: Option<&(config::DomainName, oneagentgraph::event::InterruptOutcome)>,
) {
    let emitter = Emitter::new(
        format!("{run_id}-interrupt-{}", std::process::id()),
        Box::new(std::io::stdout()),
    )
    .with_labels(Labels {
        run_id: Some(run_id.to_string()),
        member: Some(member.to_string()),
        ..Labels::default()
    });
    let emitter = match sealed {
        Some((domain, _)) => emitter.sealed_in(domain),
        None => emitter,
    };
    let payload = TurnInterrupted {
        outcome: sealed.map(|(_, outcome)| *outcome),
        domain: None,
        member: member.to_string(),
        delivered: reason.is_none(),
        input_bytes,
        reason,
        truncated: false,
        offer: None,
        accepted: None,
        party: None,
    };
    emitter.emit(
        EventKind::TurnInterrupted,
        match serde_json::to_value(&payload) {
            Ok(serde_json::Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        },
    );
}

/// `oneagentgraph history`.
fn show_history(args: &HistoryArgs, env: &BTreeMap<String, String>) -> Result<i32, Error> {
    let state = state_dir(env);
    match &args.command {
        Some(HistoryCommand::Show { id }) => {
            let record = history::show(&state, id)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&record).unwrap_or_default()
            );
        }
        None => {
            let records = history::list(&state);
            let selected: Vec<_> = match &args.run {
                Some(run) => records
                    .into_iter()
                    .filter(|r| r.run_id.as_str() == run)
                    .collect(),
                None => records,
            };
            for record in &selected {
                println!(
                    "{}\t{}\t{}",
                    record.run_id,
                    record
                        .exit_code
                        .map_or_else(|| "running".into(), |code| code.to_string()),
                    record.name
                );
            }
            if selected.is_empty() {
                if let Some(run) = &args.run {
                    return Err(Error::InvalidConfig(format!("no run {run:?}")));
                }
            }
        }
    }
    Ok(EXIT_SUCCESS)
}

/// `oneagentgraph smoke`.
fn run_smoke(args: &SmokeArgs, env: &BTreeMap<String, String>) -> Result<i32, Error> {
    // Kept rather than removed on the way out: a smoke that failed is one an
    // operator reads the harness's own leavings out of, and taking them away
    // would leave them the exit code alone. It is claimed scratch, so `sweep`
    // can prove it dead and reclaim it later — which is what a throwaway
    // directory nobody is left holding needs to be.
    let mut scratch;
    let dir = match &args.dir {
        Some(dir) => dir.clone(),
        None => {
            scratch = tempdir(env, "smoke")?;
            scratch.keep();
            scratch.path().to_path_buf()
        }
    };
    std::fs::create_dir_all(&dir)
        .map_err(|err| Error::InvalidConfig(format!("cannot create {}: {err}", dir.display())))?;
    ensure_git_worktree(&dir)?;
    let verdict = smoke::run(&oneharness_bin(env), &dir)?;
    for candidate in &verdict.fell_through {
        println!(
            "smoke: fell through {} ({}); the chain handed the turn on",
            candidate.identity,
            candidate.reason.as_str()
        );
    }
    // The retry is reported rather than smoothed over: a host that needed two
    // starts to record one turn is healthy now and worth knowing about, and the
    // operator is the only one who can act on it.
    if verdict.attempts > 1 {
        println!(
            "smoke: passed via {} after {} attempts",
            verdict.ran, verdict.attempts
        );
    } else {
        println!("smoke: passed via {}", verdict.ran);
    }
    Ok(EXIT_SUCCESS)
}

/// Make the smoke's working directory acceptable to harnesses which require a
/// trusted repository.
///
/// An existing worktree, including a caller-supplied subdirectory of one, is
/// left alone. A standalone directory becomes its own empty repository. Doing
/// this at the shared working-directory boundary keeps harness-specific flags
/// out of a command whose chain may select any identity.
fn ensure_git_worktree(dir: &std::path::Path) -> Result<(), Error> {
    let inside = std::process::Command::new("git")
        .args(["rev-parse", "--is-inside-work-tree"])
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|err| {
            Error::InvalidConfig(format!("cannot inspect {} with git: {err}", dir.display()))
        })?;
    if inside.status.success() && inside.stdout == b"true\n" {
        return Ok(());
    }

    let initialized = std::process::Command::new("git")
        .arg("init")
        .arg("--quiet")
        .arg(dir)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|err| {
            Error::InvalidConfig(format!(
                "cannot initialize {} as a git repository: {err}",
                dir.display()
            ))
        })?;
    if initialized.status.success() {
        Ok(())
    } else {
        Err(Error::InvalidConfig(format!(
            "cannot initialize {} as a git repository: {}",
            dir.display(),
            String::from_utf8_lossy(&initialized.stderr).trim()
        )))
    }
}

/// `oneagentgraph sweep`.
///
/// The roots come from the same environment every other verb reads, so a sweep
/// answers for the run state this install actually uses rather than for a host's
/// defaults. Exit 0 whatever it finds: a family it could not examine is a
/// *reported* fact, not a refusal — the report names it, and an operator acting
/// on that is the whole point of the verb.
///
/// One report, rendered the way `--format` asks: the lines an operator reads,
/// or one JSON object a program reads the same lists and totals from.
fn sweep_scratch(args: &SweepArgs, env: &BTreeMap<String, String>) -> Result<i32, Error> {
    let families = sweep::families(state_dir(env), temp_root(env));
    let mode = if args.dry_run {
        sweep::Mode::Report
    } else {
        sweep::Mode::Reclaim
    };
    let report = sweep::sweep(
        &families,
        mode,
        args.min_age_hours.as_duration(),
        std::time::SystemTime::now(),
    );
    match args.format {
        OutputFormat::Text => {
            for line in report.lines() {
                println!("{line}");
            }
        }
        OutputFormat::Json => println!(
            "{}",
            serde_json::to_string_pretty(&report.document()).unwrap_or_default()
        ),
    }
    Ok(EXIT_SUCCESS)
}

/// The directory this crate leaves its throwaway scratch in.
///
/// `TMPDIR` first, so a caller can point one invocation somewhere with room on
/// it — and so `sweep` looks in the same place the invocation that made the
/// scratch did.
fn temp_root(env: &BTreeMap<String, String>) -> PathBuf {
    env.get("TMPDIR")
        .map_or_else(std::env::temp_dir, PathBuf::from)
}

/// A throwaway directory for a command that needs one: a smoke that named none,
/// or the generated configs `validate` builds and discards.
///
/// `verb` is the caller's own, because the two callers leave different things
/// behind and one of them leaves it for a person to read — a directory called
/// `smoke` holding a `validate`'s discarded configs is a name that lies to
/// whoever goes looking. It also means the two can never be handed the same
/// path.
///
/// Claimed rather than merely created, and that is what makes it sweepable: an
/// `owner.lock` is the only thing that ever proves a directory is done with, so
/// scratch this crate leaves without one is scratch its own `sweep` has to
/// retain forever. The claim is released when this process exits, and the
/// identity it records is dead from that moment.
fn tempdir(env: &BTreeMap<String, String>, verb: &str) -> Result<Owned, Error> {
    let dir = temp_root(env).join(format!("{SCRATCH_PREFIX}{verb}-{}", std::process::id()));
    Owned::claim(dir)
}

/// `oneagentgraph persona`.
fn persona(args: &PersonaArgs) -> Result<i32, Error> {
    match &args.command {
        PersonaCommand::New { name } => {
            // Parsed before anything is created: the name decides the path.
            let name: oneagentgraph::persona::PersonaName =
                name.parse().map_err(Error::InvalidConfig)?;
            let path = PathBuf::from(format!("{name}.yaml"));
            if path.exists() {
                return Err(Error::InvalidConfig(format!(
                    "{} already exists",
                    path.display()
                )));
            }
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|err| {
                    Error::InvalidConfig(format!("cannot create {}: {err}", parent.display()))
                })?;
            }
            std::fs::write(&path, PERSONA_TEMPLATE).map_err(|err| {
                Error::InvalidConfig(format!("cannot write {}: {err}", path.display()))
            })?;
            println!(
                "Created {} — fill in system_prompt and user.persona, then run \
                 `oneagentgraph persona validate {}`.",
                path.display(),
                path.display()
            );
            Ok(EXIT_SUCCESS)
        }
        PersonaCommand::Validate { path } => {
            let mut failures = 0;
            for file in personas_under(path)? {
                let document = std::fs::read_to_string(&file).map_err(|err| {
                    Error::InvalidConfig(format!("cannot read {}: {err}", file.display()))
                })?;
                let name = file.display().to_string();
                // Reading the document *is* validating it: a persona is a
                // onejudge config fragment, and every rule it has to satisfy —
                // onejudge's own, and this crate's two keys — is checked on the
                // way in. There is no second pass to run here.
                if let Err(err) = Persona::parse(&document, &name) {
                    eprintln!("{err}");
                    failures += 1;
                }
            }
            if failures > 0 {
                return Err(Error::InvalidConfig(format!(
                    "{failures} persona(s) invalid"
                )));
            }
            println!("{}: OK", path.display());
            Ok(EXIT_SUCCESS)
        }
    }
}

/// Every persona a `validate` argument names: one file, or every `.yaml` under a
/// directory, skipping the `_`-prefixed template a catalog scaffolds from.
fn personas_under(path: &Path) -> Result<Vec<PathBuf>, Error> {
    if path.is_file() {
        return Ok(vec![path.to_path_buf()]);
    }
    if !path.is_dir() {
        return Err(Error::InvalidConfig(format!(
            "no persona at {}",
            path.display()
        )));
    }
    let mut found = Vec::new();
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir)
            .map_err(|err| Error::InvalidConfig(format!("cannot read {}: {err}", dir.display())))?;
        for entry in entries {
            // A catalog walk that skipped what it could not read would report
            // OK for a directory it never finished — the one answer `persona
            // validate` must never give.
            let entry = entry
                .map_err(|err| {
                    Error::InvalidConfig(format!(
                        "cannot read an entry of {}: {err}",
                        dir.display()
                    ))
                })?
                .path();
            let name = entry
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string();
            if name.starts_with('_') {
                continue;
            }
            if entry.is_dir() {
                stack.push(entry);
            } else if entry.extension().and_then(|e| e.to_str()) == Some("yaml") {
                found.push(entry);
            }
        }
    }
    found.sort();
    if found.is_empty() {
        return Err(Error::InvalidConfig(format!(
            "no personas under {}",
            path.display()
        )));
    }
    Ok(found)
}

/// Where run state lives.
fn state_dir(env: &BTreeMap<String, String>) -> PathBuf {
    env.get(STATE_DIR_ENV).map_or_else(
        || {
            env.get("HOME")
                .map_or_else(std::env::temp_dir, PathBuf::from)
                .join(".local/state/oneagentgraph/runs")
        },
        PathBuf::from,
    )
}

/// The `oneharness` binary a run drives.
fn oneharness_bin(env: &BTreeMap<String, String>) -> String {
    env.get(ONEHARNESS_BIN_ENV)
        .cloned()
        .unwrap_or_else(|| "oneharness".into())
}
