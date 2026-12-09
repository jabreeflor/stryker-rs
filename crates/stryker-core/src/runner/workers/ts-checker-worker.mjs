// Persistent Node IPC worker for TypeScript Checker (incremental in-memory Program).
import { createInterface } from 'node:readline';
import { createRequire } from 'node:module';
import path from 'node:path';
import fs from 'node:fs';

const cwd = process.cwd();
const requireFromCwd = createRequire(path.join(cwd, 'package.json'));

let ts = null;
let parsedConfig = null;
let originalFiles = new Map();
let overrides = new Map();
let host = null;
let oldProgram = undefined;

function send(msg) {
  process.stdout.write(JSON.stringify(msg) + '\n');
}

function initCompiler(tsconfigFile) {
  ts = requireFromCwd('typescript');
  const configPath = path.resolve(cwd, tsconfigFile || 'tsconfig.json');
  const configFile = ts.readConfigFile(configPath, ts.sys.readFile);
  if (configFile.error) {
    throw new Error(ts.flattenDiagnosticMessageText(configFile.error.messageText, '\n'));
  }
  parsedConfig = ts.parseJsonConfigFileContent(
    configFile.config,
    ts.sys,
    path.dirname(configPath),
    { noEmit: true },
    configPath,
  );
  const baseHost = ts.createCompilerHost(parsedConfig.options);
  const origGetSourceFile = baseHost.getSourceFile.bind(baseHost);
  host = {
    ...baseHost,
    getSourceFile(fileName, languageVersion, onError, shouldCreateNewSourceFile) {
      const abs = path.resolve(fileName);
      if (overrides.has(abs)) {
        return ts.createSourceFile(fileName, overrides.get(abs), languageVersion, true);
      }
      return origGetSourceFile(fileName, languageVersion, onError, shouldCreateNewSourceFile);
    },
    readFile(fileName) {
      const abs = path.resolve(fileName);
      if (overrides.has(abs)) return overrides.get(abs);
      return baseHost.readFile(fileName);
    },
  };

  for (const f of parsedConfig.fileNames) {
    const abs = path.resolve(f);
    if (fs.existsSync(abs)) {
      originalFiles.set(abs, fs.readFileSync(abs, 'utf8'));
    }
  }

  const prog = ts.createProgram({
    rootNames: parsedConfig.fileNames,
    options: parsedConfig.options,
    host,
  });
  oldProgram = prog;
  const diags = ts.getPreEmitDiagnostics(prog);
  if (diags.length > 0) {
    const msg = diags
      .slice(0, 5)
      .map((d) => ts.flattenDiagnosticMessageText(d.messageText, '\n'))
      .join('\n');
    throw new Error(`TypeScript dry-run check failed:\n${msg}`);
  }
}

function checkMutant(mutant) {
  const abs = path.resolve(cwd, mutant.fileName);
  const orig = originalFiles.get(abs);
  if (orig === undefined) {
    return { status: 'Passed' };
  }
  const [start, end] = mutant.byteRange;
  const buf = Buffer.from(orig, 'utf8');
  const mutated =
    buf.subarray(0, start).toString('utf8') +
    mutant.replacement +
    buf.subarray(end).toString('utf8');

  overrides.set(abs, mutated);
  try {
    const prog = ts.createProgram({
      rootNames: parsedConfig.fileNames,
      options: parsedConfig.options,
      host,
      oldProgram,
    });
    const diags = ts.getPreEmitDiagnostics(prog);
    if (diags.length > 0) {
      const reason = diags
        .slice(0, 3)
        .map((d) => ts.flattenDiagnosticMessageText(d.messageText, '\n'))
        .join('\n');
      return { status: 'CompileError', reason };
    }
    return { status: 'Passed' };
  } finally {
    overrides.delete(abs);
  }
}

const rl = createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  try {
    if (msg.cmd === 'init') {
      initCompiler(msg.tsconfigFile);
      send({ id: msg.id, result: { ok: true } });
    } else if (msg.cmd === 'check') {
      const results = {};
      for (const m of msg.mutants) {
        results[m.id] = checkMutant(m);
      }
      send({ id: msg.id, result: results });
    } else if (msg.cmd === 'dispose') {
      send({ id: msg.id, result: { ok: true } });
      process.exit(0);
    }
  } catch (err) {
    send({ id: msg.id, error: err?.message || String(err) });
  }
});
