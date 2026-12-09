// Persistent Node IPC worker for Vitest programmatic API (NDJSON over stdin/stdout).
import { createInterface } from 'node:readline';
import { createRequire } from 'node:module';
import path from 'node:path';
import fs from 'node:fs';
import { pathToFileURL } from 'node:url';

const cwd = process.cwd();
const workerId = process.env.STRYKER_MUTATOR_WORKER || String(process.pid);
const requireFromCwd = createRequire(path.join(cwd, 'package.json'));

let vitestCtx = null;
let setupFilePath = null;

function send(msg) {
  process.stdout.write(JSON.stringify(msg) + '\n');
}

function escapeRegExp(s) {
  return s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

async function importVitestNode() {
  try {
    const resolved = requireFromCwd.resolve('vitest/node');
    return await import(pathToFileURL(resolved).href);
  } catch {
    return await import('vitest/node');
  }
}

function writeSetupFile() {
  setupFilePath = path.join(cwd, `.stryker-vitest-setup-${workerId}.mjs`);
  const setupCode = `
import { beforeAll, beforeEach, afterEach, afterAll, inject } from 'vitest';

const nsName = inject('strykerNamespace') || '__stryker__';
const mode = inject('strykerMode') || 'dry-run';
const activeMutant = inject('strykerActiveMutant');
const mutantActivation = inject('strykerMutantActivation') || 'runtime';
const hitLimit = inject('strykerHitLimit');
const coverageAnalysis = inject('strykerCoverageAnalysis') || 'perTest';

const ns = globalThis[nsName] || (globalThis[nsName] = {});
if (mode === 'dry-run') {
  ns.activeMutant = undefined;
  ns.hitLimit = undefined;
  ns.hitCount = undefined;
} else {
  ns.hitLimit = hitLimit;
  ns.hitCount = hitLimit !== undefined && hitLimit !== null ? 0 : undefined;
  if (mutantActivation === 'static') {
    ns.activeMutant = activeMutant;
  } else {
    ns.activeMutant = undefined;
  }
}

beforeAll(() => {
  if (mode === 'mutant') {
    ns.activeMutant = activeMutant;
    ns.hitCount = hitLimit !== undefined && hitLimit !== null ? 0 : undefined;
  }
});

beforeEach((ctx) => {
  if (mode === 'dry-run' && coverageAnalysis === 'perTest') {
    const file = ctx.task?.file?.filepath || '';
    const fullName = getFullTaskName(ctx.task);
    ns.currentTestId = file + '#' + fullName;
  }
});

afterEach(() => {
  if (mode === 'dry-run') {
    ns.currentTestId = undefined;
  }
});

afterAll((suite) => {
  if (mode === 'dry-run' && coverageAnalysis !== 'off') {
    suite.meta.mutantCoverage = ns.mutantCoverage;
  }
  if (mode === 'mutant') {
    suite.meta.hitCount = ns.hitCount;
    ns.activeMutant = undefined;
  }
});

function getFullTaskName(task) {
  const parts = [];
  let cur = task;
  while (cur && cur.type !== 'file') {
    if (cur.name) parts.unshift(cur.name);
    cur = cur.suite;
  }
  return parts.join(' ');
}
`;
  fs.writeFileSync(setupFilePath, setupCode, 'utf8');
  return setupFilePath;
}

function collectTasks(tasks, filepath, out) {
  for (const t of tasks || []) {
    if (t.type === 'test' || t.type === 'custom') {
      const fullName = getFullName(t);
      const id = `${filepath}#${fullName}`;
      let status = 'Success';
      if (t.result?.state === 'fail') status = 'Failed';
      else if (t.result?.state === 'skip' || t.mode === 'skip' || t.mode === 'todo') status = 'Skipped';
      const errMsg = t.result?.errors?.map((e) => e.message || String(e)).join('\n');
      out.push({
        id,
        name: fullName,
        status,
        timeSpentMs: Math.round(t.result?.duration || 0),
        fileName: filepath,
        startPosition: t.location ? { line: Math.max(0, t.location.line - 1), column: t.location.column || 0 } : undefined,
        failureMessage: errMsg || undefined,
      });
    } else if (t.tasks) {
      collectTasks(t.tasks, filepath, out);
    }
  }
}

function getFullName(task) {
  const parts = [];
  let cur = task;
  while (cur && cur.type !== 'file') {
    if (cur.name) parts.unshift(cur.name);
    cur = cur.suite;
  }
  return parts.join(' ');
}

function mergeCoverage(target, src) {
  if (!src) return;
  if (src.static) {
    for (const [k, v] of Object.entries(src.static)) {
      target.static[k] = (target.static[k] || 0) + v;
    }
  }
  if (src.perTest) {
    for (const [tid, map] of Object.entries(src.perTest)) {
      const dest = target.perTest[tid] || (target.perTest[tid] = {});
      for (const [k, v] of Object.entries(map)) {
        dest[k] = (dest[k] || 0) + v;
      }
    }
  }
}

async function ensureVitest(configOpts) {
  if (vitestCtx) return vitestCtx;
  const { createVitest } = await importVitestNode();
  const setupPath = writeSetupFile();

  // Redirect console output inside worker so stdout stays clean NDJSON
  const silent = { write() {} };
  vitestCtx = await createVitest(
    'test',
    {
      root: cwd,
      config: configOpts?.configFile,
      watch: false,
      reporters: [],
      coverage: { enabled: false },
      includeTaskLocation: true,
      maxConcurrency: 1,
      fileParallelism: false,
      pool: 'forks',
      silent: true,
    },
    {
      server: { middlewareMode: true },
    },
  );

  for (const project of vitestCtx.projects) {
    const existing = project.config.setupFiles || [];
    project.config.setupFiles = [setupPath, ...existing];
  }
  return vitestCtx;
}

async function handleDryRun(req) {
  const ctx = await ensureVitest(req.vitestConfig);
  ctx.provide('strykerNamespace', '__stryker__');
  ctx.provide('strykerMode', 'dry-run');
  ctx.provide('strykerActiveMutant', undefined);
  ctx.provide('strykerMutantActivation', 'runtime');
  ctx.provide('strykerHitLimit', undefined);
  ctx.provide('strykerCoverageAnalysis', req.coverageAnalysis || 'perTest');

  for (const project of ctx.projects) {
    project.config.testNamePattern = undefined;
    project.config.bail = req.disableBail ? 0 : 1;
  }

  await ctx.start(req.testFiles && req.testFiles.length > 0 ? req.testFiles : undefined);
  const files = ctx.state.getFiles();
  const tests = [];
  const mergedCov = { static: {}, perTest: {} };
  let hasCov = false;

  for (const f of files) {
    collectTasks(f.tasks, f.filepath, tests);
    if (f.meta?.mutantCoverage) {
      hasCov = true;
      mergeCoverage(mergedCov, f.meta.mutantCoverage);
    }
  }

  return {
    status: 'Complete',
    tests,
    mutantCoverage: req.coverageAnalysis !== 'off' && hasCov ? mergedCov : undefined,
  };
}

async function handleMutantRun(req) {
  const ctx = await ensureVitest(req.vitestConfig);
  ctx.provide('strykerNamespace', '__stryker__');
  ctx.provide('strykerMode', 'mutant');
  ctx.provide('strykerActiveMutant', req.activeMutantId);
  ctx.provide('strykerMutantActivation', req.mutantActivation || 'runtime');
  ctx.provide('strykerHitLimit', req.hitLimit ?? undefined);
  ctx.provide('strykerCoverageAnalysis', 'off');

  let filterFiles = undefined;
  let pattern = undefined;
  if (req.testFilter && req.testFilter.length > 0) {
    const fileSet = new Set();
    const names = [];
    for (const tid of req.testFilter) {
      const hashIdx = tid.indexOf('#');
      if (hashIdx !== -1) {
        fileSet.add(tid.slice(0, hashIdx));
        names.push(escapeRegExp(tid.slice(hashIdx + 1)));
      } else {
        names.push(escapeRegExp(tid));
      }
    }
    if (fileSet.size > 0) filterFiles = [...fileSet];
    if (names.length > 0) pattern = new RegExp('(?:' + names.join('|') + ')\\s*$');
  }

  for (const project of ctx.projects) {
    project.config.testNamePattern = pattern;
    project.config.bail = req.disableBail ? 0 : 1;
  }

  await ctx.start(filterFiles);
  const files = ctx.state.getFiles();
  const tests = [];
  let maxHitCount = 0;
  for (const f of files) {
    collectTasks(f.tasks, f.filepath, tests);
    if (typeof f.meta?.hitCount === 'number' && f.meta.hitCount > maxHitCount) {
      maxHitCount = f.meta.hitCount;
    }
  }

  return {
    dryRun: { status: 'Complete', tests },
    hitCount: maxHitCount,
  };
}

const rl = createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', async (line) => {
  if (!line.trim()) return;
  let msg;
  try {
    msg = JSON.parse(line);
  } catch (err) {
    send({ id: 0, error: String(err) });
    return;
  }

  try {
    if (msg.cmd === 'dryRun') {
      const result = await handleDryRun(msg);
      send({ id: msg.id, result });
    } else if (msg.cmd === 'mutantRun') {
      const result = await handleMutantRun(msg);
      send({ id: msg.id, result });
    } else if (msg.cmd === 'dispose') {
      if (vitestCtx) await vitestCtx.close();
      if (setupFilePath && fs.existsSync(setupFilePath)) fs.unlinkSync(setupFilePath);
      send({ id: msg.id, result: { ok: true } });
      process.exit(0);
    }
  } catch (err) {
    send({ id: msg.id, error: err?.stack || String(err) });
  }
});
