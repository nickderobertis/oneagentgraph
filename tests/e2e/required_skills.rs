//! A two-party member's `required_skills` — the repository skills its worker
//! must use — against the compiled binary and real onejudge turns.
//!
//! From graph schema version 13 a `kind: onejudge` member names them, in the
//! graph or per run through `--set`. What each journey asserts is read off what
//! the run leaves an operator: the prompt the doubled harness was really
//! handed, the member's own onejudge report, the effective config the member
//! ran under, and the run's exit code, stream and stderr.

// llmlint: ignore-file[e2e_not_mocked] the declaration every journey file
// carries, for the reason tests/e2e/support.rs gives: the paid harness process
// is the one sanctioned double, replaced at oneharness's own
// `ONEHARNESS_BIN_<ID>` seam. Real oneagentgraph composes the member's config,
// the real onejudge engine it links locates each skill and runs the
// conversation, and the real oneharness delivers each skill to the double.

// llmlint: ignore-file[expensive_tests_stay_behind_their_own_edge] this crate
// has exactly one e2e target, and every journey file is a module of it, by the
// design AGENTS.md states. Each journey here is at most one short conversation
// of the doubled harness, and the refusals run no turn at all.

// llmlint: ignore-file[tests_mirror_real_usage] the report is read at the path
// the run's own `member-settled` published and the effective config from the
// run's state directory, which is where the contract tells an operator each
// is; the double's recordings are read because the stream cannot hold what a
// harness was handed, and that is the assertion.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::support::{fake_harness, graph_with, Run, Workspace, BASE, FAKE_HARNESS_KEY, NO_ENV};

const RUN_E2E_BODY: &str = "Drive the compiled binary; never call main in process.";

const MIGRATE_BODY: &str = "Every migration ships with the query that reverses it.";

/// Plant skill `name` under `root`, in the skills directory `skills_root`
/// names — one of the two a skill is looked for in.
fn plant_skill(root: &Path, skills_root: &str, name: &str, body: &str) -> PathBuf {
    let dir = skills_root
        .split('/')
        .fold(root.to_path_buf(), |path, part| path.join(part))
        .join(name);
    std::fs::create_dir_all(&dir).expect("the skill directory");
    let skill_md = dir.join("SKILL.md");
    std::fs::write(
        &skill_md,
        format!("---\nname: {name}\ndescription: a skill\n---\n{body}\n"),
    )
    .expect("the skill");
    skill_md
}

/// The default two-party graph under schema `version`, with `member_lines`
/// added to the worker.
fn graph(version: u32, member_lines: &str) -> String {
    graph_with(
        &format!(
            concat!(
                "version: {version}\nname: node-scope\n",
                "env: {{}}\n",
                "members:\n  worker:\n    kind: onejudge\n",
                "    base_config: ./base.yaml\n    persona: engineer\n",
                "    agent:\n      oneharness_config: ./oneharness.toml\n",
                "    judge:\n      oneharness_config: ./oneharness.judge.toml\n",
                "    mode: bypass\n{member_lines}",
            ),
            version = version,
            member_lines = member_lines,
        ),
        &[(FAKE_HARNESS_KEY, fake_harness())],
    )
}

/// A workspace whose graph declares the current schema, whose worker's every
/// turn records the prompt it was handed at the first path returned, and whose
/// task — returned third — records each supervisor prompt at the second.
///
/// The worker's recorder rides the standing system prompt, which reaches every
/// agent turn and never the judge; the supervisor's rides the task, which every
/// supervisor prompt embeds.
fn recording_workspace() -> (Workspace, PathBuf, PathBuf, String) {
    let workspace = Workspace::new();
    let (worker, supervisor) = (
        workspace.at("worker-prompts"),
        workspace.at("supervisor-prompts"),
    );
    workspace.write(
        "base.yaml",
        &graph_with(
            BASE,
            &[(
                "system_prompt",
                format!(
                    "Standing bar: verify before you claim done. fake:record-prompt={}",
                    worker.display()
                ),
            )],
        ),
    );
    workspace.graph(&graph(oneagentgraph::config::SCHEMA_VERSION, ""));
    let task = format!(
        "fake:complete-now ship the retry. fake:record-supervisor-prompt={}",
        supervisor.display()
    );
    (workspace, worker, supervisor, task)
}

fn run(workspace: &Workspace, task: &str, extra: &[&str]) -> Run {
    let dir = workspace.dir().display().to_string();
    let mut args = vec!["run", "./graph.yaml", "--task", task, "--dir", &dir];
    args.extend_from_slice(extra);
    workspace.run_with(&args, NO_ENV)
}

/// The member's onejudge report, read from where its settle said it is.
fn report(run: &Run) -> Value {
    let settled = run.of_kind("member-settled");
    assert_eq!(settled.len(), 1, "{:?}\n{}", run.kinds(), run.stderr);
    let path = settled[0]["payload"]["report_path"]
        .as_str()
        .expect("member-settled names its report")
        .to_string();
    serde_json::from_str(&std::fs::read_to_string(&path).expect("the report is stored"))
        .expect("the report is JSON")
}

/// The two skills a run names per run reach both sides of the conversation:
/// the doubled harness is handed each skill's own text on the worker's turn,
/// the member's onejudge report records both as located and delivered, the
/// supervisor is pointed at each `SKILL.md`, and the effective config the
/// member ran under carries the list.
#[test]
fn skills_named_per_run_reach_the_worker_and_the_members_report_records_them() {
    let (workspace, worker_prompts, supervisor_prompts, task) = recording_workspace();
    // One under each directory a skill is looked for in.
    let run_e2e = plant_skill(&workspace.dir(), ".agents/skills", "run-e2e", RUN_E2E_BODY);
    let migrate = plant_skill(&workspace.dir(), ".claude/skills", "migrate", MIGRATE_BODY);

    let run = run(
        &workspace,
        &task,
        &[
            "--set",
            r#"members.worker.required_skills=["run-e2e","migrate"]"#,
        ],
    );
    run.expect_code(0);

    let handed = std::fs::read_to_string(&worker_prompts).expect("the worker's turn was recorded");
    for (name, body) in [("run-e2e", RUN_E2E_BODY), ("migrate", MIGRATE_BODY)] {
        assert!(
            handed.contains(&format!("<required-skill name=\"{name}\"")) && handed.contains(body),
            "the harness was not handed the skill `{name}`: {handed}"
        );
    }
    assert!(
        handed.find(RUN_E2E_BODY) < handed.find(MIGRATE_BODY),
        "the skills did not arrive in the order the run named them: {handed}"
    );

    let report = report(&run);
    let recorded = report["required_skills"]
        .as_array()
        .unwrap_or_else(|| panic!("the report records no required skills: {report}"));
    let names: Vec<&str> = recorded
        .iter()
        .map(|skill| skill["name"].as_str().expect("a skill's name"))
        .collect();
    assert_eq!(names, ["run-e2e", "migrate"], "{report}");
    for (skill, planted) in recorded.iter().zip([&run_e2e, &migrate]) {
        let located = PathBuf::from(skill["skill_md"].as_str().expect("its SKILL.md"));
        assert_eq!(
            std::fs::canonicalize(&located).expect("the located skill exists"),
            std::fs::canonicalize(planted).expect("the planted skill exists"),
            "{skill}"
        );
        let deliveries = skill["deliveries"].as_array().expect("its deliveries");
        assert!(
            deliveries.iter().any(|delivery| delivery["turn"] == 1),
            "the report records no delivery on the worker's first turn: {skill}"
        );
    }

    let judged = std::fs::read_to_string(&supervisor_prompts).expect("the supervisor decided");
    for skill in recorded {
        // The double records a prompt on one line, so its JSON-escaped spelling
        // is not needed: a path is matched as onejudge wrote it.
        let skill_md = skill["skill_md"].as_str().expect("its SKILL.md");
        assert!(
            judged.contains(skill_md),
            "the supervisor was not pointed at {skill_md}: {judged}"
        );
    }

    let effective: Value =
        oneagentgraph::yaml::from_str(&workspace.member_file("worker", "onejudge.yaml"))
            .expect("the effective config is YAML");
    assert_eq!(
        effective["required_skills"],
        serde_json::json!(["run-e2e", "migrate"])
    );
}

/// A list the graph itself wrote reaches the conversation as a `--set` one
/// does, and a `--set` replaces it whole; a member naming none composes an
/// effective config with no `required_skills` key at all.
#[test]
fn a_graphs_own_list_is_delivered_and_a_run_replaces_it_whole() {
    let (workspace, worker_prompts, _, task) = recording_workspace();
    plant_skill(&workspace.dir(), ".claude/skills", "run-e2e", RUN_E2E_BODY);
    plant_skill(&workspace.dir(), ".claude/skills", "migrate", MIGRATE_BODY);
    let current = oneagentgraph::config::SCHEMA_VERSION;

    workspace.graph(&graph(current, "    required_skills: [run-e2e]\n"));
    let written = run(&workspace, &task, &[]);
    written.expect_code(0);
    let handed = std::fs::read_to_string(&worker_prompts).expect("recorded");
    assert!(handed.contains(RUN_E2E_BODY), "{handed}");
    assert!(!handed.contains(MIGRATE_BODY), "{handed}");

    std::fs::remove_file(&worker_prompts).expect("the first run's recording");
    let replaced = run(
        &workspace,
        &task,
        &["--set", r#"members.worker.required_skills=["migrate"]"#],
    );
    replaced.expect_code(0);
    let handed = std::fs::read_to_string(&worker_prompts).expect("recorded");
    assert!(handed.contains(MIGRATE_BODY), "{handed}");
    assert!(!handed.contains(RUN_E2E_BODY), "{handed}");
    let names: Vec<Value> = report(&replaced)["required_skills"]
        .as_array()
        .expect("the report records the run's list")
        .iter()
        .map(|skill| skill["name"].clone())
        .collect();
    assert_eq!(names, ["migrate"]);

    workspace.graph(&graph(current, ""));
    let none = run(&workspace, &task, &[]);
    none.expect_code(0);
    assert!(
        !workspace
            .member_file("worker", "onejudge.yaml")
            .contains("required_skills"),
        "a member naming no skills composed a `required_skills` key"
    );
}

/// A list the member's base config names stands for a member naming none, and
/// a member's own list replaces it rather than adding to it.
#[test]
fn a_base_configs_own_list_stands_until_the_member_names_one() {
    let (workspace, worker_prompts, _, task) = recording_workspace();
    plant_skill(&workspace.dir(), ".claude/skills", "run-e2e", RUN_E2E_BODY);
    plant_skill(&workspace.dir(), ".claude/skills", "migrate", MIGRATE_BODY);
    let base = workspace.read("base.yaml");
    workspace.write("base.yaml", &format!("{base}required_skills: [run-e2e]\n"));
    let names = |run: &Run| -> Vec<Value> {
        report(run)["required_skills"]
            .as_array()
            .expect("the report records the conversation's skills")
            .iter()
            .map(|skill| skill["name"].clone())
            .collect()
    };

    let inherited = run(&workspace, &task, &[]);
    inherited.expect_code(0);
    assert_eq!(names(&inherited), ["run-e2e"]);
    let handed = std::fs::read_to_string(&worker_prompts).expect("recorded");
    assert!(handed.contains(RUN_E2E_BODY), "{handed}");

    std::fs::remove_file(&worker_prompts).expect("the first run's recording");
    let replaced = run(
        &workspace,
        &task,
        &["--set", r#"members.worker.required_skills=["migrate"]"#],
    );
    replaced.expect_code(0);
    assert_eq!(names(&replaced), ["migrate"]);
    let handed = std::fs::read_to_string(&worker_prompts).expect("recorded");
    assert!(
        handed.contains(MIGRATE_BODY) && !handed.contains(RUN_E2E_BODY),
        "{handed}"
    );
}

/// A run naming a skill its worktree lacks ends before the worker's first
/// turn: no harness is launched and no turn opens, and the member's death
/// names the skill that was not found.
#[test]
fn a_skill_the_worktree_lacks_ends_the_run_before_the_workers_first_turn() {
    let (workspace, worker_prompts, supervisor_prompts, task) = recording_workspace();
    plant_skill(&workspace.dir(), ".claude/skills", "run-e2e", RUN_E2E_BODY);

    let run = run(
        &workspace,
        &task,
        &[
            "--set",
            r#"members.worker.required_skills=["run-e2e","migrate"]"#,
        ],
    );
    run.expect_code(1);

    assert!(
        run.of_kind("turn-started").is_empty(),
        "a turn opened: {}",
        run.stdout
    );
    assert!(
        !worker_prompts.exists() && !supervisor_prompts.exists(),
        "a harness was launched for a run whose skill is missing"
    );
    let died = run.of_kind("member-died");
    assert_eq!(died.len(), 1, "{:?}\n{}", run.kinds(), run.stderr);
    let said = died[0]["payload"].to_string();
    assert!(
        said.contains("skill `migrate` was not found"),
        "the death does not name the missing skill: {said}"
    );
    let outcome = workspace.record()["members"]["worker"].to_string();
    assert!(outcome.contains("died"), "{outcome}");
}

/// A name breaking the Agent Skills name rule is refused when the graph loads
/// — written in the graph or named by `--set`, by `validate` as by `run` — and
/// a list on a document declaring the schema before the field is refused by the
/// field's name. Nothing starts: the refusal is exit 2 with an empty stream.
#[test]
fn a_misnamed_skill_and_an_older_schema_are_refused_when_the_graph_loads() {
    let (workspace, _, _, task) = recording_workspace();
    let current = oneagentgraph::config::FIRST_REQUIRED_SKILLS_VERSION;

    for misnamed in ["Run-E2E", "run_e2e", "-migrate", "run--e2e", ""] {
        let set = format!(r#"members.worker.required_skills=["{misnamed}"]"#);
        let run = run(&workspace, &task, &["--set", &set]);
        run.expect_code(2);
        assert!(
            run.stderr.contains("`required_skills`")
                && run
                    .stderr
                    .contains(&format!("skill name `{misnamed}` is invalid")),
            "{misnamed:?}: {}",
            run.stderr
        );
        assert!(run.stdout.is_empty(), "{misnamed:?}: {}", run.stdout);
    }

    workspace.graph(&graph(current, "    required_skills: [Run-E2E]\n"));
    let validated = workspace.run(&["validate", "./graph.yaml"]);
    validated.expect_code(2);
    assert!(
        validated.stderr.contains("skill name `Run-E2E` is invalid"),
        "{}",
        validated.stderr
    );

    workspace.graph(&graph(current - 1, "    required_skills: [run-e2e]\n"));
    let older = run(&workspace, &task, &[]);
    older.expect_code(2);
    assert!(
        older.stderr.contains("`required_skills`")
            && older
                .stderr
                .contains(&format!("requires graph schema version {current}")),
        "{}",
        older.stderr
    );

    // A list where the field takes one, or nothing at all.
    workspace.graph(&graph(current, "    required_skills: [run-e2e]\n"));
    let not_a_list = run(
        &workspace,
        &task,
        &["--set", "members.worker.required_skills=migrate"],
    );
    not_a_list.expect_code(2);
    assert!(
        not_a_list.stderr.contains("not a list"),
        "{}",
        not_a_list.stderr
    );
}

/// A persona naming `required_skills` refuses the run before a paid turn,
/// naming the file, the key, and where the list belongs instead.
#[test]
fn a_persona_naming_required_skills_refuses_the_run() {
    let (workspace, _, _, task) = recording_workspace();
    plant_skill(&workspace.dir(), ".claude/skills", "run-e2e", RUN_E2E_BODY);
    workspace.write(
        "roles/lead.yaml",
        "system_prompt: You lead.\nrequired_skills: [run-e2e]\n",
    );
    workspace.graph(
        &graph(oneagentgraph::config::SCHEMA_VERSION, "")
            .replace("persona: engineer", "persona: ./roles/lead.yaml"),
    );

    let run = run(&workspace, &task, &[]);
    run.expect_code(2);
    for named in [
        "roles/lead.yaml",
        "`required_skills` is not a persona key",
        "the member's own `required_skills:`",
    ] {
        assert!(run.stderr.contains(named), "{named}: {}", run.stderr);
    }
    assert!(run.stdout.is_empty(), "{}", run.stdout);
}

/// A judge-only run of the member carries the list too: the judge side is
/// pointed at the skill's `SKILL.md`, and the bar fingerprint — the digest of
/// what a verdict is judged against — moves when the list does and is the
/// fingerprint it always was for a member naming none.
#[test]
fn a_judge_only_run_of_the_member_carries_the_list() {
    let (workspace, worker_prompts, supervisor_prompts, task) = recording_workspace();
    let skill_md = plant_skill(&workspace.dir(), ".claude/skills", "run-e2e", RUN_E2E_BODY);
    workspace.write("plan.md", "The plan: migrate the store in three steps.\n");
    let dir = workspace.dir().display().to_string();
    let set = r#"members.worker.required_skills=["run-e2e"]"#;
    let judge_only = |extra: &[&str]| {
        let mut args = vec![
            "run",
            "./graph.yaml",
            "--judge-only",
            "--member",
            "worker",
            "--dir",
            &dir,
        ];
        args.extend_from_slice(extra);
        workspace.run(&args)
    };

    let judged = judge_only(&["--input", "./plan.md", "--task", &task, "--set", set]);
    judged.expect_code(0);
    assert!(!worker_prompts.exists(), "an agent turn ran");
    let handed = std::fs::read_to_string(&supervisor_prompts).expect("the judge decided");
    let located = std::fs::canonicalize(&skill_md).expect("the planted skill");
    assert!(
        handed.contains(&located.display().to_string())
            || handed.contains(&skill_md.display().to_string()),
        "the judge was not pointed at the required skill: {handed}"
    );

    let fingerprint = |extra: &[&str]| {
        let mut args = vec!["--bar-fingerprint"];
        args.extend_from_slice(extra);
        let run = judge_only(&args);
        run.expect_code(0);
        run.stdout.trim().to_string()
    };
    let none = fingerprint(&[]);
    assert_eq!(
        none,
        fingerprint(&["--set", "members.worker.required_skills=[]"]),
        "an empty list moved the bar"
    );
    assert_ne!(
        none,
        fingerprint(&["--set", set]),
        "the list is not in the bar"
    );
}
