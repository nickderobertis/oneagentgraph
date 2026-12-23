// Where every budget this repository declares is measured in CI, and where its
// saved report goes, so the `budget-results` job in ci.yml can collect it.
//
// `sources` holds one entry per budgets file. A budget the file's command
// measures names the Nx target that runs it, the report that target saves, the
// `just` recipes CI reaches it through and the ci.yml jobs that run those
// recipes and upload the report as `budget-check-results-<job>`. A budget CI
// does not measure is under `notMeasured`, with its reason. `audit` compares
// this list with the repository's own budgets files, workflows and Nx targets
// and returns every way the two have drifted; `.github/tests/graph.test.mjs`
// holds it at none.
import { readFileSync } from 'node:fs';
import { join, basename } from 'node:path';
import { execFileSync } from 'node:child_process';
import { parse } from 'yaml';
import { root, workflows } from './workflow-graph.mjs';

export const collector = {workflow: '.github/workflows/ci.yml', job: 'budget-results'};
export const artifactPrefix = 'budget-check-results-';
export const sources = [
  {
    file: '.github/budgets.yaml',
    budgets: ['oneagentgraph-macos-jobs-per-run', 'oneagentgraph-macos-runs-per-change'],
    target: 'github-workflows:budgets',
    report: 'budget-reports/github-workflows.json',
    // `github-workflows:check` depends on `budgets`, and both gate recipes run `check`.
    recipes: ['check', 'check-affected'],
    jobs: ['gate', 'sweep'],
    elsewhere: {
      '.github/workflows/release.yml:test': 'it re-checks the tagged commit the release pull request already measured in its gate and sweep, in a run no collector reads',
    },
  },
  {
    file: 'pool-maintenance/budgets.yaml',
    budgets: ['oneagentgraph-pool-maintenance-seconds'],
    target: 'pool-maintenance:budgets-release',
    report: 'budget-reports/pool-maintenance.json',
    // The measurement builds the repository twice, so only the release pull
    // request's sweep runs it; every other run lists it as not measured.
    recipes: ['pool-maintenance-budget'],
    jobs: ['sweep'],
  },
];

// Nx reads project.json as JSON with comments; strip them outside strings.
const jsonc = text => JSON.parse(text.replace(/("(?:\\.|[^"\\])*")|\/\/[^\n]*|\/\*[\s\S]*?\*\//g, (match, string) => string ?? ''));
const fixtureDirs = new Set(['fixture', 'fixtures', '__fixtures__', 'testdata', 'conformance']);

// Everything `audit` compares the list with, read from this checkout.
export function repository() {
  const tracked = execFileSync('git', ['ls-files', '--cached', '--others', '--exclude-standard'], {cwd: root, encoding: 'utf8'}).trim().split('\n');
  const yaml = path => parse(readFileSync(join(root, path), 'utf8'));
  const budgetFiles = Object.fromEntries(tracked
    .filter(path => basename(path) === 'budgets.yaml' && !path.split('/').some(dir => fixtureDirs.has(dir)) && !path.split('/').includes('node_modules'))
    .map(path => [path, (yaml(path).budgets ?? []).map(budget => ({id: budget.id, labels: budget.labels ?? []}))]));
  const defaults = JSON.parse(readFileSync(join(root, 'nx.json'), 'utf8')).targetDefaults ?? {};
  const targets = {};
  for (const path of tracked.filter(path => basename(path) === 'project.json' && !path.split('/').includes('node_modules'))) {
    const project = jsonc(readFileSync(join(root, path), 'utf8'));
    for (const [name, spec] of Object.entries(project.targets ?? {})) targets[`${project.name}:${name}`] = {...defaults[name], ...spec};
  }
  const justfile = readFileSync(join(root, 'justfile'), 'utf8');
  const recipes = new Set([...justfile.matchAll(/^@?([A-Za-z0-9_-]+)(?:\s[^:\n]*)?:(?!=)/gm)].map(match => match[1]));
  return {budgetFiles, workflows: workflows(), targets, recipes};
}

const invokes = (run, recipe) => new RegExp(`(^|[\\s;&|(])just\\s+${recipe.replace(/[-]/g, '\\-')}(?=$|[\\s;&|)])`, 'm').test(run ?? '');
const glob = pattern => new RegExp(`^${pattern.split('*').map(part => part.replace(/[.+?^$()|[\]{}\\]/g, '\\$&')).join('.*')}$`);
const always = condition => /\balways\(\)/.test(String(condition ?? ''));

// Every job that runs one of these recipes, as `<workflow path>:<job>`, with the
// index of its first such step.
function runners(docs, recipes) {
  const found = new Map();
  for (const {path, doc} of docs) for (const [id, job] of Object.entries(doc.jobs ?? {})) {
    const at = (job.steps ?? []).findIndex(step => recipes.some(recipe => invokes(step.run, recipe)));
    if (at >= 0) found.set(`${path}:${id}`, at);
  }
  return found;
}

// Every way the list and the repository disagree, one sentence each.
export function audit({budgetFiles, workflows: docs, targets, recipes}, list = sources) {
  const problems = [];
  const listed = new Map(list.map(entry => [entry.file, entry]));
  for (const file of Object.keys(budgetFiles)) if (!listed.has(file)) problems.push(`${file} is a budgets file the list does not name`);
  for (const entry of list) {
    const held = budgetFiles[entry.file];
    if (!held) { problems.push(`the list names ${entry.file}, which is no budgets file here`); continue; }
    const measured = entry.budgets ?? [];
    const notMeasured = entry.notMeasured ?? {};
    for (const {id} of held) if (!measured.includes(id) && !(id in notMeasured)) problems.push(`${id} in ${entry.file} is missing from the list`);
    for (const id of [...measured, ...Object.keys(notMeasured)]) if (!held.some(budget => budget.id === id)) problems.push(`the list names ${id}, which ${entry.file} does not hold`);
    for (const [id, reason] of Object.entries(notMeasured)) if (!String(reason ?? '').trim()) problems.push(`${id} is listed as not measured without a reason`);
    if (!measured.length) continue;
    const target = targets[entry.target];
    if (!target) { problems.push(`${entry.file}'s target ${entry.target} does not exist`); continue; }
    const command = String(target.command ?? '');
    if (!command.includes(`--save-results ${entry.report}`)) problems.push(`${entry.target} no longer saves its report to ${entry.report}`);
    for (const label of [...command.matchAll(/--label\s+(\S+)/g)].map(match => match[1])) {
      for (const id of measured) if (!held.find(budget => budget.id === id).labels.includes(label)) problems.push(`${entry.target} selects --label ${label}, so it does not measure ${id}`);
    }
    if (target.cache === true && !(target.outputs ?? []).some(output => `${entry.report}/`.startsWith(`${output.replace('{workspaceRoot}/', '').replace(/\/$/, '')}/`))) {
      problems.push(`${entry.target} is cached by Nx but its outputs do not name ${entry.report}, so a cached run would not restore it`);
    }
    for (const recipe of entry.recipes ?? []) if (!recipes.has(recipe)) problems.push(`the justfile has no recipe ${recipe} for ${entry.target}`);
    const found = runners(docs, entry.recipes ?? []);
    const collected = new Set([...found.keys()].filter(key => key.startsWith(`${collector.workflow}:`)).map(key => key.slice(collector.workflow.length + 1)));
    for (const job of collected) if (!entry.jobs.includes(job)) problems.push(`${collector.workflow}:${job} runs ${entry.target} but the list does not name it`);
    for (const job of entry.jobs) {
      if (!collected.has(job)) { problems.push(`the list names ${job} for ${entry.target}, but no ${collector.workflow} job of that name runs ${entry.recipes.join(' or ')}`); continue; }
      const steps = docs.find(w => w.path === collector.workflow).doc.jobs[job].steps;
      const at = found.get(`${collector.workflow}:${job}`);
      const upload = steps.findIndex((step, index) => index > at && String(step.uses ?? '').startsWith('actions/upload-artifact@') && step.with?.name === `${artifactPrefix}${job}`);
      if (upload < 0) { problems.push(`${job} does not upload ${entry.report} as ${artifactPrefix}${job} after measuring`); continue; }
      const paths = String(steps[upload].with.path ?? '').split('\n').map(path => path.trim()).filter(Boolean);
      if (!paths.some(path => path === entry.report || `${entry.report}`.startsWith(`${path.replace(/\/$/, '')}/`))) problems.push(`${job}'s ${artifactPrefix}${job} upload does not hold ${entry.report}`);
      if (!always(steps[upload].if)) problems.push(`${job}'s ${artifactPrefix}${job} upload is skipped after a failure: it needs if: always()`);
    }
    for (const key of found.keys()) if (!key.startsWith(`${collector.workflow}:`) && !String(entry.elsewhere?.[key] ?? '').trim()) problems.push(`${key} runs ${entry.target} outside ${collector.workflow} and the list gives no reason it is not collected`);
  }
  return problems;
}

// Every way the collecting job departs from what it must be.
export function auditCollector(docs, list = sources) {
  const problems = [];
  const doc = docs.find(w => w.path === collector.workflow)?.doc;
  const job = doc?.jobs?.[collector.job];
  if (!job) return [`${collector.workflow} has no ${collector.job} job`];
  const needs = [].concat(job.needs ?? []);
  for (const measuring of new Set(list.flatMap(entry => entry.budgets?.length ? entry.jobs : []))) if (!needs.includes(measuring)) problems.push(`${collector.job} does not run after ${measuring}`);
  if (String(job.if ?? '').trim() !== 'always()') problems.push(`${collector.job} must run whatever its predecessors did: if: always()`);
  const permissions = JSON.stringify(Object.entries(job.permissions ?? {}).sort());
  if (permissions !== JSON.stringify([['actions', 'read'], ['contents', 'read'], ['pull-requests', 'write']])) problems.push(`${collector.job} holds ${permissions}, not contents: read, actions: read and pull-requests: write alone`);
  const steps = job.steps ?? [];
  for (const step of steps) if (step.run) problems.push(`${collector.job} runs a command of its own: ${step.run}`);
  const action = steps.find(step => String(step.uses ?? '').startsWith('nickderobertis/onebudgetspec-github-action@'));
  if (!action) return [...problems, `${collector.job} does not use onebudgetspec-github-action`];
  if (String(action.with?.['collect-only']) !== 'true') problems.push(`${collector.job} is not collect-only`);
  const pattern = action.with?.['saved-results-artifacts'];
  for (const measuring of new Set(list.flatMap(entry => entry.budgets?.length ? entry.jobs : []))) {
    if (!pattern || !glob(String(pattern)).test(`${artifactPrefix}${measuring}`)) problems.push(`${collector.job} does not read ${artifactPrefix}${measuring}`);
  }
  for (const {path, doc: other} of docs) for (const [id, spec] of Object.entries(other.jobs ?? {})) {
    if (path === collector.workflow && [].concat(spec.needs ?? []).includes(collector.job)) problems.push(`${path}:${id} waits for ${collector.job}`);
  }
  return problems;
}
