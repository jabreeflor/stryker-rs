# StrykerRS

A Rust port of [StrykerJS](https://github.com/stryker-mutator/stryker-js) powered by [`oxc`](https://oxc.rs), [`rayon`](https://github.com/rayon-rs/rayon), and [`tokio`](https://tokio.rs).

## Workspace Crates

- `crates/stryker-api` — Core domain types, `StrykerConfig` schema, `mutation-testing-report-schema` v1.0, and mutation score metrics.
- `crates/stryker-instrumenter` — 3-phase parallel `oxc` + `rayon` instrumenter implementing all 18 StrykerJS mutators, 3 mutant placers, `stryNS_9fa48`/`stryCov_9fa48`/`stryMutAct_9fa48` runtime header, `// Stryker disable/restore` directives, `AngularIgnorer`, `DisableTypeChecks`, and HTML/Vue/Svelte embedded scripts.
- `crates/stryker-core` — 4-stage execution pipeline (Prepare → Instrument & Sandbox → Dry Run → Concurrent Mutation Test), parallel hardlink/copy sandbox with `TSConfigPreprocessor` and `inPlace` backup/restore, `perTest`/`all`/`off` coverage planning, `IncrementalDiffer`, pure-Rust `CommandTestRunner`, embedded Node IPC workers for `vitest`/`jest`/`mocha`/`typescript` checker, all 8 built-in reporters, and Mutation Server Protocol v0.4.0 JSON-RPC server.
- `crates/stryker-cli` — Single self-contained `stryker-rs` binary (`run`, `init`, `serve`, `instrument`).

## Quick Start

```bash
cd stryker-rs
cargo build --release
cargo test --workspace

# Run mutation testing in a JS/TS project
./target/release/stryker-rs run --timings

# Benchmark pure instrumentation on a set of files
./target/release/stryker-rs instrument --json src/**/*.ts
```

## Benchmark Summary (StrykerJS vs StrykerRS)

Measured on Apple Silicon (median of 3 runs, `concurrency: 4`, 100% mutant & score parity across all end-to-end suites):

| Benchmark | StrykerJS | StrykerRS | Speedup | Peak RSS (JS → RS) |
|---|---:|---:|---:|---:|
| Pure TS Instrumentation (193 files, 15,478 LOC) | 754.3 ms | 9.56 ms | **78.9×** | 249.4 MB → 21.9 MB (**11.4× less**) |
| Instrumentation Cold CLI | 950 ms | 20 ms | **47.5×** | 249.4 MB → 21.9 MB |
| Incremental Re-run (Mocha, 139 mutants, 0 changes) | 1,060 ms | 70 ms | **15.1×** | 199.7 MB → 59.8 MB (**3.3× less**) |
| Mocha + `perTest` Small (3 files, 139 mutants) | 1,370 ms | 190 ms | **7.2×** | 202.9 MB → 63.0 MB (**3.2× less**) |
| Mocha + `perTest` Scaled (30 files, 1,390 mutants) | 1,870 ms | 850 ms | **2.2×** | 217.3 MB → 75.4 MB (**2.9× less**) |
| Command Runner (`node --test`, 139 mutants) | 10,510 ms | 8,620 ms | **1.22×** | 185.5 MB → 54.9 MB (**3.4× less**) |
