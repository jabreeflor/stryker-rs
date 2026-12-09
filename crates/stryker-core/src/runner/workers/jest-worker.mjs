// Persistent Node IPC worker for Jest programmatic API (NDJSON over stdin/stdout).
import { createInterface } from 'node:readline';
import { createRequire } from 'node:module';
import path from 'node:path';
import fs from 'node:fs';

const cwd = process.cwd();
const workerId = process.env.STRYKER_MUTATOR_WORKER || String(process.pid);
const requireFromCwd = createRequire(path.join(cwd, 'package.json'));

let jestMod = null;
let envWrapperPath = null;

function send(msg) {
  process.stdout.write(JSON.stringify(msg) + '\n');
}

function escapeRegExp(s) {
  return s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

function ensureEnvWrapper() {
  if (envWrapperPath && fs.existsSync(envWrapperPath)) return envWrapperPath;
  envWrapperPath = path.join(cwd, `.stryker-jest-env-${workerId}.cjs`);
  const code = `
const NodeEnvironment = require('jest-environment-node').default || require('jest-environment-node');

class StrykerJestEnvironment extends NodeEnvironment {
  constructor(config, context) {
    super(config, context);
    const shared = (globalThis.__strykerShared__ = globalThis.__strykerShared__ || {
      mutantCoverage: { static: {}, perTest: {} },
    });
    this.global.__stryker__ = shared;
  }

  handleTestEvent(event) {
    const shared = globalThis.__strykerShared__;
    if (!shared) return;
    if (event.name === 'test_start' && shared.__coverageMode === 'perTest') {
      const parts = [];
      let cur = event.test;
      while (cur && cur.parent && cur.name !== 'ROOT_DESCRIBE_BLOCK') {
        parts.unshift(cur.name);
        cur = cur.parent;
      }
      shared.currentTestId = parts.join(' ');
    } else if (event.name === 'test_done') {
      shared.currentTestId = undefined;
    }
  }
}

module.exports = StrykerJestEnvironment;
`;
  fs.writeFileSync(envWrapperPath, code, 'utf8');
  return envWrapperPath;
}

async function runJest({ mode, coverageAnalysis, activeMutantId, hitLimit, testFilter, disableBail }) {
  if (!jestMod) {
    jestMod = requireFromCwd('jest');
  }
  const envPath = ensureEnvWrapper();
  const shared = (globalThis.__strykerShared__ = {
    activeMutant: mode === 'mutant' ? activeMutantId : undefined,
    hitLimit: mode === 'mutant' ? (hitLimit ?? undefined) : undefined,
    hitCount: mode === 'mutant' && hitLimit != null ? 0 : undefined,
    currentTestId: undefined,
    mutantCoverage: { static: {}, perTest: {} },
    __coverageMode: mode === 'dry-run' ? coverageAnalysis : 'off',
  });

  if (mode === 'mutant' && activeMutantId != null) {
    process.env.__STRYKER_ACTIVE_MUTANT__ = String(activeMutantId);
  } else {
    delete process.env.__STRYKER_ACTIVE_MUTANT__;
  }

  const cliArgs = {
    runInBand: true,
    silent: true,
    passWithNoTests: true,
    collectCoverage: false,
    testLocationInResults: true,
    testEnvironment: envPath,
    reporters: [],
  };

  if (testFilter && testFilter.length > 0) {
    cliArgs.testNamePattern = testFilter.map((id) => `^${escapeRegExp(id)}$`).join('|');
  }

  const { results } = await jestMod.runCLI(cliArgs, [cwd]);
  delete process.env.__STRYKER_ACTIVE_MUTANT__;

  const tests = [];
  for (const tr of results.testResults || []) {
    for (const ar of tr.testResults || []) {
      const status = ar.status === 'passed' ? 'Success' : ar.status === 'failed' ? 'Failed' : 'Skipped';
      tests.push({
        id: ar.fullName,
        name: ar.fullName,
        status,
        timeSpentMs: Math.round(ar.duration || 0),
        fileName: tr.testFilePath,
        startPosition: ar.location
          ? { line: Math.max(0, ar.location.line - 1), column: ar.location.column || 0 }
          : undefined,
        failureMessage: ar.failureMessages?.join('\n') || undefined,
      });
    }
  }

  if (mode === 'dry-run') {
    return {
      status: 'Complete',
      tests,
      mutantCoverage: coverageAnalysis !== 'off' ? shared.mutantCoverage : undefined,
    };
  }
  return {
    dryRun: { status: 'Complete', tests },
    hitCount: shared.hitCount,
  };
}

const rl = createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', async (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  try {
    if (msg.cmd === 'dryRun') {
      const result = await runJest({ mode: 'dry-run', ...msg });
      send({ id: msg.id, result });
    } else if (msg.cmd === 'mutantRun') {
      const result = await runJest({ mode: 'mutant', ...msg });
      send({ id: msg.id, result });
    } else if (msg.cmd === 'dispose') {
      if (envWrapperPath && fs.existsSync(envWrapperPath)) fs.unlinkSync(envWrapperPath);
      send({ id: msg.id, result: { ok: true } });
      process.exit(0);
    }
  } catch (err) {
    send({ id: msg.id, error: err?.stack || String(err) });
  }
});
