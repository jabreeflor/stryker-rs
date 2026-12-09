// Micro-benchmark harness for StrykerJS @stryker-mutator/instrumenter
import fs from 'node:fs';
import { performance } from 'node:perf_hooks';
import { Instrumenter } from '../stryker-js/packages/instrumenter/dist/src/index.js';
import { createParser } from '../stryker-js/packages/instrumenter/dist/src/parsers/index.js';
import { print } from '../stryker-js/packages/instrumenter/dist/src/printers/index.js';
import { transform } from '../stryker-js/packages/instrumenter/dist/src/transformers/index.js';

const files = process.argv.slice(2);
const t0 = performance.now();
const inputs = files.map((f) => ({
  name: f,
  mutate: true,
  content: fs.readFileSync(f, 'utf8'),
}));
const readMs = performance.now() - t0;

const noopLogger = {
  debug() {},
  info() {},
  warn() {},
  error() {},
  isDebugEnabled() { return false; },
  isTraceEnabled() { return false; },
  trace() {},
  fatal() {},
};

const t1 = performance.now();
const instrumenter = new Instrumenter(noopLogger, createParser, print, transform);
const res = await instrumenter.instrument(inputs, {
  plugins: null,
  excludedMutations: [],
  ignorers: [],
});
const instrumentMs = performance.now() - t1;
const totalMs = performance.now() - t0;

console.log(JSON.stringify({
  files: res.files.length,
  mutants: res.mutants.length,
  readMs: Number(readMs.toFixed(2)),
  instrumentMs: Number(instrumentMs.toFixed(2)),
  totalMs: Number(totalMs.toFixed(2)),
}));
