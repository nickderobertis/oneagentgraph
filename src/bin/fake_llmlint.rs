//! `oneagentgraph-fake-llmlint` — the `llmlint` CLI an llmlint judge runs.
//!
//! A `kind: llmlint` judge is not a model's opinion: onejudge links no llmlint
//! crate, and its whole verdict is one `<bin> lint …` run over the worker's
//! tree, read off llmlint's documented exit codes — `0` every rule holds, `1` at
//! least one violation, `2` the run could not complete (onejudge's
//! `docs/judges.md`). The `bin` is the graph's to name, so this is the program a
//! journey names there: **an input to that capability, on the terms the
//! `pre_turn` view double states**, not a stand-in for a seam of this crate.
//! Everything around it is real — real `oneagentgraph` composes the judge list
//! onto onejudge's `judges:`, the real engine builds the panel, probes this
//! binary at plan build, spawns it per decision into the member's real process
//! group, and combines what it answered with the other judges' verdicts. What a
//! real `llmlint` would add is a paid model turn per rule, which is the one thing
//! this suite does not spend.
//!
//! Scripted through the environment, which onejudge documents its own llmlint
//! judge as inheriting, so a graph's `env:` block steers it:
//!
//! | variable | what this process does |
//! | --- | --- |
//! | `FAKE_LLMLINT_ARGV_LOG` | append each invocation's argv, one JSON array per line, so a journey reads what onejudge composed |
//! | `FAKE_LLMLINT_VERDICT` | `pass` (default): exit `0` on a summary line; `fail`: exit `1` on a findings report; `fail-once`: `fail` on the first `lint`, `pass` after, remembered in `FAKE_LLMLINT_MARKER`; `broken`: exit `2` on a stderr diagnostic |
//! | `FAKE_LLMLINT_MARKER` | the file `fail-once` records its first run in |
//! | `FAKE_LLMLINT_FINGERPRINT=garbled` | `fingerprint` exits `0` having printed a line that is not a digest |
//! | `FAKE_LLMLINT_FINGERPRINT=help-fails` | `fingerprint --help` exits `2` |
//! | `FAKE_LLMLINT_FINGERPRINT=help-blank` | `fingerprint --help` lists no option |
//! | `FAKE_LLMLINT_FINGERPRINT=help-wider` | `fingerprint --help` also lists `--strictness <LEVEL>`, an option the real one does not have |
//! | `FAKE_LLMLINT_FINGERPRINT=no-judgment` | answer as a release before `--judgment` does: `fingerprint --help` omits it, and `fingerprint --judgment` is refused as an unexpected argument with exit `2` |
//! | `FAKE_LLMLINT_VERSION` | the version this double reports, on `--version` and in its default `fingerprint` (default `0.4.3`) |
//! | `FAKE_LLMLINT_VERDICT=rules` | judge the file `lint` is handed last against the config's fixture rules: exit `1` naming every rule whose `forbid` text it contains, else `0`; exit `2` when the last argument is not a readable file — a lint over the worktree, which only a judge-only run's decision is not |
//!
//! A fixture rule is `{id, forbid}` under a config's `rules:`, and a config's
//! `plugins:` that are local paths (relative to the config naming them) are
//! configs too, read for their rules the same way — the double's stand-in for a
//! rule a real llmlint loads from a file its config includes. A plugin that is a
//! URL is a pin the double never fetches.
//!
//! With no `-c`, the config is discovered as `llmlint.yml` in the `--cwd` it
//! runs from, as the real one discovers its own.
//!
//! A config that is not a mapping (an empty or `null` document included), whose `plugins` is not a list of strings,
//! whose rule lacks a string `id` or `forbid`, or whose local plugins include
//! one another in a cycle — and a `-c` naming no path — is refused with exit `2`
//! rather than read in part.
//!
//! `fingerprint` answers as the real one does, with one line of 64 lowercase hex
//! characters: a SHA-256 over the version it reports, every `-c` config and
//! every local plugin it reaches, by content, and over the `--model`,
//! `--rationales` and `--prompt-template` content it was given — so editing a
//! rule in an included file, moving a pin, or editing the template changes it.
//! `fingerprint --judgment` answers as the real one's judgment digest does: the
//! same, less the version, and over each config as parsed rather than as
//! written, so a comment or a re-indent leaves it where it was. A config that
//! cannot be read is exit `2`, as the real one refuses. `fingerprint --help`
//! lists the options it takes in clap's layout, as the real one does.
//!
//! `--version` answers on every verdict, because that is the probe onejudge
//! makes before any turn: a `bin` that does not answer it is refused at plan
//! build, and that refusal is one of the journeys. It answers onejudge's own
//! floor — `LLMLINT_MIN_VERSION` in its `src/llmlint.rs`, 0.4.3, the first llmlint
//! whose `lint` takes the `--label` pairs onejudge 0.15.0 began passing — because
//! a probe that reads an older release refuses the judge before the journey
//! reaches what it is about. The version is the line's last word, which is
//! where onejudge reads it.

// The report IS stdout and a diagnostic IS stderr: onejudge hands the first to
// the worker verbatim and classifies a failed run off the second.
#![allow(clippy::print_stdout, clippy::print_stderr)]

use std::io::Write as _;

/// What this run of the double was asked to conclude.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Pass,
    Fail,
    FailOnce,
    Broken,
    Rules,
}

impl Verdict {
    /// Read the verdict, refusing a spelling nobody documented rather than
    /// passing on it: a journey whose graph has a typo in it would otherwise
    /// assert green against a judge that never failed anything.
    fn from_env() -> Result<Self, String> {
        match std::env::var("FAKE_LLMLINT_VERDICT").as_deref() {
            Err(_) | Ok("pass") => Ok(Verdict::Pass),
            Ok("fail") => Ok(Verdict::Fail),
            Ok("fail-once") => Ok(Verdict::FailOnce),
            Ok("broken") => Ok(Verdict::Broken),
            Ok("rules") => Ok(Verdict::Rules),
            Ok(other) => Err(format!(
                "FAKE_LLMLINT_VERDICT must be pass, fail, fail-once, broken, or rules; got \
                 {other:?}"
            )),
        }
    }
}

/// How `fingerprint` answers, as `FAKE_LLMLINT_FINGERPRINT` says — see the
/// table above.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FingerprintMode {
    /// Unset: as the real one does.
    Faithful,
    /// `garbled`.
    Garbled,
    /// `help-fails`.
    HelpFails,
    /// `help-blank`.
    HelpBlank,
    /// `help-wider`.
    HelpWider,
    /// `no-judgment`.
    NoJudgment,
}

impl FingerprintMode {
    /// Read the mode, refusing a spelling nobody documented, as [`Verdict`] does.
    fn from_env() -> Result<Self, String> {
        match std::env::var("FAKE_LLMLINT_FINGERPRINT") {
            Err(std::env::VarError::NotPresent) => Ok(Self::Faithful),
            Ok(mode) => match mode.as_str() {
                "garbled" => Ok(Self::Garbled),
                "help-fails" => Ok(Self::HelpFails),
                "help-blank" => Ok(Self::HelpBlank),
                "help-wider" => Ok(Self::HelpWider),
                "no-judgment" => Ok(Self::NoJudgment),
                other => Err(format!(
                    "FAKE_LLMLINT_FINGERPRINT must be garbled, help-fails, help-blank, \
                     help-wider, or no-judgment; got {other:?}"
                )),
            },
            Err(std::env::VarError::NotUnicode(raw)) => {
                Err(format!("FAKE_LLMLINT_FINGERPRINT {raw:?} is not UTF-8"))
            }
        }
    }
}

fn main() -> std::process::ExitCode {
    // An argument that is not text is refused rather than dropped: what onejudge
    // composed is the whole of what a journey reads off the log below, and an
    // argv with a hole in it would read as onejudge having composed less.
    let argv: Result<Vec<String>, _> = std::env::args_os()
        .skip(1)
        .map(std::ffi::OsString::into_string)
        .collect();
    let argv = match argv {
        Ok(argv) => argv,
        Err(raw) => {
            eprintln!("fake-llmlint: argument {raw:?} is not UTF-8");
            return std::process::ExitCode::from(2);
        }
    };
    if let Ok(path) = std::env::var("FAKE_LLMLINT_ARGV_LOG") {
        let line = serde_json::to_string(&argv).expect("an argv serializes");
        let appended = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .and_then(|mut log| writeln!(log, "{line}"));
        if appended.is_err() {
            eprintln!("fake-llmlint: cannot append to {path}");
            return std::process::ExitCode::from(2);
        }
    }
    // Read before anything branches on it, so a misspelled mode is refused
    // rather than read as the default and leaving its journey asserting green
    // against a path it never took.
    let fingerprint_mode = match FingerprintMode::from_env() {
        Ok(mode) => mode,
        Err(why) => {
            eprintln!("fake-llmlint: {why}");
            return std::process::ExitCode::from(2);
        }
    };
    if argv.first().map(String::as_str) == Some("--version") {
        println!("llmlint {}", version());
        return std::process::ExitCode::SUCCESS;
    }
    if argv.first().map(String::as_str) == Some("fingerprint") {
        if argv.iter().any(|arg| arg == "--help") {
            return match fingerprint_mode {
                FingerprintMode::HelpFails => {
                    eprintln!("fake-llmlint: this release cannot describe `fingerprint`");
                    std::process::ExitCode::from(2)
                }
                FingerprintMode::HelpBlank => {
                    println!("Usage: llmlint fingerprint");
                    std::process::ExitCode::SUCCESS
                }
                FingerprintMode::HelpWider => {
                    print!("{FINGERPRINT_HELP}{WIDER_OPTION}");
                    std::process::ExitCode::SUCCESS
                }
                FingerprintMode::NoJudgment => {
                    print!("{}", without_judgment(FINGERPRINT_HELP));
                    std::process::ExitCode::SUCCESS
                }
                FingerprintMode::Faithful | FingerprintMode::Garbled => {
                    print!("{FINGERPRINT_HELP}");
                    std::process::ExitCode::SUCCESS
                }
            };
        }
        if fingerprint_mode == FingerprintMode::NoJudgment
            && argv.iter().any(|arg| arg == "--judgment")
        {
            // clap's own refusal of a flag the release does not have.
            eprintln!("error: unexpected argument '--judgment' found");
            return std::process::ExitCode::from(2);
        }
        return match fingerprint(&argv) {
            // A digest that is not one: what a broken release would print, and
            // what the reader of this output has to refuse.
            Ok(_) if fingerprint_mode == FingerprintMode::Garbled => {
                println!("NOT-A-DIGEST");
                std::process::ExitCode::SUCCESS
            }
            Ok(digest) => {
                println!("{digest}");
                std::process::ExitCode::SUCCESS
            }
            Err(why) => {
                eprintln!("fake-llmlint: {why}");
                std::process::ExitCode::from(2)
            }
        };
    }
    if argv.first().map(String::as_str) != Some("lint") {
        eprintln!("fake-llmlint: expected `lint` or `--version`, got {argv:?}");
        return std::process::ExitCode::from(2);
    }
    let verdict = match Verdict::from_env() {
        Ok(verdict) => verdict,
        Err(why) => {
            eprintln!("fake-llmlint: {why}");
            return std::process::ExitCode::from(2);
        }
    };
    let verdict = match verdict {
        // The first `lint` run is remembered by creating the marker; every run
        // that finds it already there passes.
        Verdict::FailOnce => {
            let Ok(marker) = std::env::var("FAKE_LLMLINT_MARKER") else {
                eprintln!("fake-llmlint: fail-once needs FAKE_LLMLINT_MARKER");
                return std::process::ExitCode::from(2);
            };
            // Only "it is already there" means a run came before this one; a
            // marker that cannot be created for any other reason is a journey
            // steering this double through a path it cannot use, refused
            // rather than read as a second run that passes.
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&marker)
            {
                Ok(_) => Verdict::Fail,
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Verdict::Pass,
                Err(err) => {
                    eprintln!("fake-llmlint: cannot create FAKE_LLMLINT_MARKER {marker}: {err}");
                    return std::process::ExitCode::from(2);
                }
            }
        }
        other => other,
    };
    match verdict {
        Verdict::Pass => {
            println!("Evaluated 3 rules over 2 files.");
            println!("0 violations, 3 rules hold");
            std::process::ExitCode::SUCCESS
        }
        Verdict::Fail => {
            println!("Evaluated 3 rules over 2 files.");
            println!();
            println!("src/lib.rs: no_todo — a TODO was left in the change");
            println!("  fake finding: the double was told to fail this run");
            println!();
            println!("1 violation, 2 rules hold");
            std::process::ExitCode::from(1)
        }
        Verdict::Broken => {
            eprintln!("fake-llmlint: the judge harness is unreachable");
            std::process::ExitCode::from(2)
        }
        Verdict::Rules => match broken_rules(&argv) {
            Ok(broken) if broken.is_empty() => {
                println!("0 violations, every fixture rule holds");
                std::process::ExitCode::SUCCESS
            }
            Ok(broken) => {
                for line in &broken {
                    println!("{line}");
                }
                println!();
                println!("{} violation(s)", broken.len());
                std::process::ExitCode::from(1)
            }
            Err(why) => {
                eprintln!("fake-llmlint: {why}");
                std::process::ExitCode::from(2)
            }
        },
        Verdict::FailOnce => unreachable!("resolved above"),
    }
}

/// Every config the argv names — `-c PATH`, `-cPATH`, `-c=PATH`, `--config
/// PATH`, `--config=PATH` — refusing a flag that names no path. Naming none,
/// the config is discovered as `llmlint.yml` in the `--cwd` it lints from, so
/// which directory a run is pointed at decides which rules it reads.
fn configs(argv: &[String]) -> Result<Vec<std::path::PathBuf>, String> {
    let mut found = Vec::new();
    let mut args = argv.iter();
    while let Some(arg) = args.next() {
        if arg == "-c" || arg == "--config" {
            let path = args
                .next()
                .ok_or_else(|| format!("{arg} names no config path"))?;
            found.push(std::path::PathBuf::from(path));
        } else if let Some(path) = arg
            .strip_prefix("--config=")
            .or_else(|| arg.strip_prefix("-c="))
            .or_else(|| arg.strip_prefix("-c").filter(|rest| !rest.is_empty()))
        {
            found.push(std::path::PathBuf::from(path));
        }
    }
    if found.is_empty() {
        if let Some(cwd) = value_of(argv, "--cwd") {
            let discovered = std::path::Path::new(cwd).join("llmlint.yml");
            if discovered.is_file() {
                found.push(discovered);
            }
        }
    }
    Ok(found)
}

/// One fixture config, read and checked: its local plugins, resolved against
/// its own directory, and its rules as `(id, forbid)`.
struct Fixture {
    text: String,
    /// The config as parsed, which a judgment digest reads instead of `text`.
    document: serde_json::Value,
    plugins: Vec<std::path::PathBuf>,
    rules: Vec<(String, String)>,
}

/// Read one fixture config, refusing a shape it does not document — a
/// `plugins` that is not a list of strings, or a rule without a string `id`
/// and `forbid` — rather than judging with part of it dropped.
fn fixture(path: &std::path::Path) -> Result<Fixture, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|err| format!("cannot read config {}: {err}", path.display()))?;
    let document: serde_json::Value = oneagentgraph::yaml::from_str(&text)
        .map_err(|err| format!("{} is not YAML: {err}", path.display()))?;
    let refused = |what: &str| format!("{}: {what}", path.display());
    if !document.is_object() {
        return Err(refused("a config must be a mapping"));
    }
    // Absent is empty; present is a list, and `null` is not one.
    let list = |key: &str| match document.get(key) {
        None => Ok(Vec::new()),
        Some(serde_json::Value::Array(items)) => Ok(items.clone()),
        Some(_) => Err(refused(&format!("`{key}` must be a list"))),
    };
    let dir = path
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default();
    let mut plugins = Vec::new();
    for plugin in list("plugins")? {
        let plugin = plugin
            .as_str()
            .ok_or_else(|| refused("every `plugins` entry must be a string"))?;
        if !plugin.starts_with("https://") && !plugin.starts_with("http://") {
            plugins.push(dir.join(plugin));
        }
    }
    let mut rules = Vec::new();
    for rule in list("rules")? {
        let field = |name: &str| rule.get(name).and_then(serde_json::Value::as_str);
        let (Some(id), Some(forbid)) = (field("id"), field("forbid")) else {
            return Err(refused("every rule must carry a string `id` and `forbid`"));
        };
        rules.push((id.to_string(), forbid.to_string()));
    }
    Ok(Fixture {
        text,
        document,
        plugins,
        rules,
    })
}

/// Each config `configs` reaches — the named ones, then every local plugin
/// they name, depth first.
///
/// A plugin that reaches a config already on its own path is refused: an
/// include cycle has no fixed set of rules to judge with.
fn reached(configs: &[std::path::PathBuf]) -> Result<Vec<Fixture>, String> {
    let mut out = Vec::new();
    // Each config still to read, with the chain of includes that reached it.
    let mut pending: Vec<(std::path::PathBuf, Vec<std::path::PathBuf>)> = configs
        .iter()
        .rev()
        .map(|path| (path.clone(), Vec::new()))
        .collect();
    while let Some((path, mut chain)) = pending.pop() {
        let identity = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if chain.contains(&identity) {
            return Err(format!("{} includes itself", path.display()));
        }
        let read = fixture(&path)?;
        chain.push(identity);
        pending.extend(
            read.plugins
                .iter()
                .rev()
                .map(|plugin| (plugin.clone(), chain.clone())),
        );
        out.push(read);
    }
    Ok(out)
}

/// The value the argv gives `flag`, as `flag VALUE` or `flag=VALUE`.
fn value_of<'a>(argv: &'a [String], flag: &str) -> Option<&'a str> {
    let prefix = format!("{flag}=");
    argv.iter().enumerate().find_map(|(at, arg)| {
        if arg == flag {
            argv.get(at + 1).map(String::as_str)
        } else {
            arg.strip_prefix(&prefix)
        }
    })
}

/// The double's `fingerprint`: SHA-256 over the version it reports, every
/// config reached, by content, and over the `--model` and the
/// `--prompt-template`'s content when given. Under `--judgment`, the version
/// is left out and each config is taken as parsed.
fn fingerprint(argv: &[String]) -> Result<String, String> {
    use sha2::{Digest as _, Sha256};
    let judgment = argv.iter().any(|arg| arg == "--judgment");
    let mut hasher = Sha256::new();
    if judgment {
        hasher.update(b"fake-llmlint judgment\n");
    } else {
        hasher.update(format!("fake-llmlint {}\n", version()).as_bytes());
    }
    let mut take = |part: &str| {
        hasher.update(part.len().to_le_bytes());
        hasher.update(part.as_bytes());
    };
    for read in reached(&configs(argv)?)? {
        if judgment {
            take(&read.document.to_string());
        } else {
            take(&read.text);
        }
    }
    take(value_of(argv, "--model").unwrap_or(""));
    take(if argv.iter().any(|arg| arg == "--rationales") {
        "rationales"
    } else {
        ""
    });
    if let Some(template) = value_of(argv, "--prompt-template") {
        take(
            &std::fs::read_to_string(template)
                .map_err(|err| format!("cannot read --prompt-template {template}: {err}"))?,
        );
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// What `fingerprint --help` lists: the subset of the real `llmlint
/// fingerprint --help` this double reads, in its own words and layout —
/// `tests/judged-lint/lint_llm_diff.rs` holds every option line of it to the
/// installed llmlint, so the double cannot list an option the real one lacks.
const FINGERPRINT_HELP: &str = include_str!("llmlint-fingerprint-help.txt");

/// The version this double reports — `FAKE_LLMLINT_VERSION`, else onejudge's
/// own floor (see the module docs).
fn version() -> String {
    std::env::var("FAKE_LLMLINT_VERSION").unwrap_or_else(|_| "0.4.3".to_string())
}

/// `help` without its `--judgment` option and the lines describing it — what
/// a release before that flag lists.
fn without_judgment(help: &str) -> String {
    let mut kept = String::new();
    let mut skipping = false;
    for line in help.lines() {
        if line.trim_start().starts_with('-') {
            skipping = line.trim_start().starts_with("--judgment");
        }
        if !skipping {
            kept.push_str(line);
            kept.push('\n');
        }
    }
    kept
}

/// An option a later llmlint might list, which `help-wider` adds to the help —
/// so a journey can show that what is forwarded follows the help as listed.
const WIDER_OPTION: &str =
    "\n      --strictness <LEVEL>\n          How strictly each rule is held\n";

/// Each finding the fixture rules make against the file `lint` was handed.
fn broken_rules(argv: &[String]) -> Result<Vec<String>, String> {
    let rules: Vec<(String, String)> = reached(&configs(argv)?)?
        .into_iter()
        .flat_map(|read| read.rules)
        .collect();
    // The material is the one positional onejudge appends after every option,
    // the caller's `args` included, in a judge-only run — always last. These
    // fixture rules judge only that, so a lint whose last argument is not a
    // readable file (a lint over the worktree, which no `rules` journey runs)
    // could not complete rather than finding nothing.
    let file = argv.last().map(String::as_str).unwrap_or_default();
    let text = std::fs::read_to_string(file).map_err(|err| {
        format!("`rules` judges the file onejudge appends last, and cannot read {file:?}: {err}")
    })?;
    Ok(rules
        .iter()
        .filter(|(_, forbid)| text.contains(forbid.as_str()))
        .map(|(id, forbid)| format!("{file}: {id} — the file contains {forbid:?}"))
        .collect())
}
