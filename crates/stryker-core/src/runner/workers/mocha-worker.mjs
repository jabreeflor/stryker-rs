// Persistent Node IPC worker for Mocha programmatic API (NDJSON over stdin/stdout).
import { createInterface } from 'node:readline';
import { createRequire } from 'node:module';
import path from 'node:path';
import fs from 'node:fs';

const cwd = process.cwd();
const requireFromCwd = createRequire(path.join(cwd, 'package.json'));

let Mocha = null;
let mochaInstance = null;
let loadedEnv = false;
let currentBeforeEach = null;
let currentAfterEach = null;

function send(msg) {
  process.stdout.write(JSON.stringify(msg) + '\n');
}

function escapeRegExp(s) {
  return s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

function setBail(bail, suite) {
  suite.bail(bail);
  for (const child of suite.suites || []) {
    setBail(bail, child);
  }
}

function discoverMochaSpecs(mochaConfig) {
  if (mochaConfig?.spec && mochaConfig.spec.length > 0) {
    return mochaConfig.spec;
  }
  const testDir = path.join(cwd, 'test');
  const results = [];
  function walk(dir) {
    if (!fs.existsSync(dir)) return;
    for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, ent.name);
      if (ent.isDirectory()) walk(full);
      else if (/\.(m?js|cjs)$/.test(ent.name)) results.push(full);
    }
  }
  walk(testDir);
  return results;
}

function ensureMocha(mochaConfig) {
  if (mochaInstance) return mochaInstance;
  if (!Mocha) {
    Mocha = requireFromCwd('mocha');
  }
  mochaInstance = new Mocha({
    timeout: 0,
    reporter: function SilentReporter() {},
  });
  mochaInstance.cleanReferencesAfterRun(false);

  const specs = discoverMochaSpecs(mochaConfig);
  for (const spec of specs) {
    mochaInstance.addFile(path.isAbsolute(spec) ? spec : path.join(cwd, spec));
  }

  mochaInstance.suite.beforeEach('stryker-cov-before', function () {
    if (currentBeforeEach) currentBeforeEach(this);
  });
  mochaInstance.suite.afterEach('stryker-cov-after', function () {
    if (currentAfterEach) currentAfterEach(this);
  });
  return mochaInstance;
}

async function runMocha({
  mode,
  coverageAnalysis,
  activeMutantId,
  mutantActivation,
  hitLimit,
  testFilter,
  disableBail,
  mochaConfig,
}) {
  const mocha = ensureMocha(mochaConfig);
  const ns = (globalThis.__stryker__ = globalThis.__stryker__ || {});

  if (mode === 'dry-run') {
    ns.activeMutant = undefined;
    ns.hitLimit = undefined;
    ns.hitCount = undefined;
    ns.mutantCoverage = { static: {}, perTest: {} };
    if (coverageAnalysis === 'perTest') {
      currentBeforeEach = (ctx) => {
        ns.currentTestId = ctx.currentTest?.fullTitle();
      };
      currentAfterEach = () => {
        ns.currentTestId = undefined;
      };
    } else {
      currentBeforeEach = null;
      currentAfterEach = null;
    }
    mocha.grep(/.*/);
  } else {
    currentBeforeEach = null;
    currentAfterEach = null;
    ns.currentTestId = undefined;
    ns.hitLimit = hitLimit ?? undefined;
    ns.hitCount = hitLimit != null ? 0 : undefined;
    if (testFilter && testFilter.length > 0) {
      const pattern = testFilter.map((id) => `(^${escapeRegExp(id)}$)`).join('|');
      mocha.grep(new RegExp(pattern));
    } else {
      mocha.grep(/.*/);
    }
  }

  setBail(!disableBail, mocha.suite);

  if (!loadedEnv) {
    ns.activeMutant = mode === 'mutant' && mutantActivation === 'static' ? activeMutantId : undefined;
    await mocha.loadFilesAsync();
    loadedEnv = true;
  }

  if (mode === 'mutant') {
    ns.activeMutant = activeMutantId;
    ns.hitCount = hitLimit != null ? 0 : undefined;
  }

  const tests = [];
  await new Promise((resolve) => {
    const runner = mocha.run(() => resolve());
    runner.on('pass', (test) => {
      tests.push({
        id: test.fullTitle(),
        name: test.fullTitle(),
        status: 'Success',
        timeSpentMs: Math.round(test.duration || 0),
        fileName: test.file,
      });
    });
    runner.on('fail', (test, err) => {
      tests.push({
        id: test.fullTitle(),
        name: test.fullTitle(),
        status: 'Failed',
        timeSpentMs: Math.round(test.duration || 0),
        fileName: test.file,
        failureMessage: err?.message || String(err),
      });
    });
    runner.on('pending', (test) => {
      tests.push({
        id: test.fullTitle(),
        name: test.fullTitle(),
        status: 'Skipped',
        timeSpentMs: 0,
        fileName: test.file,
      });
    });
  });

  const hitCount = ns.hitCount;
  const cov = mode === 'dry-run' && coverageAnalysis !== 'off' ? ns.mutantCoverage : undefined;
  ns.activeMutant = undefined;
  currentBeforeEach = null;
  currentAfterEach = null;

  if (mode === 'dry-run') {
    return { status: 'Complete', tests, mutantCoverage: cov };
  }
  return { dryRun: { status: 'Complete', tests }, hitCount };
}

const rl = createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', async (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  try {
    if (msg.cmd === 'dryRun') {
      const result = await runMocha({ mode: 'dry-run', ...msg });
      send({ id: msg.id, result });
    } else if (msg.cmd === 'mutantRun') {
      const result = await runMocha({ mode: 'mutant', ...msg });
      send({ id: msg.id, result });
    } else if (msg.cmd === 'dispose') {
      send({ id: msg.id, result: { ok: true } });
      process.exit(0);
    }
  } catch (err) {
    send({ id: msg.id, error: err?.stack || String(err) });
  }
});
