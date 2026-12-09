pub mod command;
pub mod node_worker;

use anyhow::Result;
use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use stryker_api::{
    CheckResult, DryRunOptions, DryRunResult, Mutant, MutantRunOptions, MutantRunResult,
    StrykerConfig, TestRunnerCapabilities,
};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait TestRunner: Send + Sync {
    fn capabilities(&self) -> TestRunnerCapabilities;
    fn dry_run<'a>(&'a mut self, options: DryRunOptions) -> BoxFuture<'a, Result<DryRunResult>>;
    fn mutant_run<'a>(
        &'a mut self,
        options: MutantRunOptions,
    ) -> BoxFuture<'a, Result<MutantRunResult>>;
    fn dispose<'a>(&'a mut self) -> BoxFuture<'a, Result<()>>;
}

pub trait Checker: Send + Sync {
    fn init<'a>(&'a mut self) -> BoxFuture<'a, Result<()>>;
    fn check<'a>(
        &'a mut self,
        mutants: Vec<Mutant>,
    ) -> BoxFuture<'a, Result<HashMap<String, CheckResult>>>;
    fn dispose<'a>(&'a mut self) -> BoxFuture<'a, Result<()>>;
}

pub fn create_test_runner(
    config: &StrykerConfig,
    working_dir: PathBuf,
    temp_dir: PathBuf,
    worker_id: usize,
) -> Box<dyn TestRunner> {
    match config.test_runner.as_str() {
        "vitest" => Box::new(node_worker::NodeIpcTestRunner::new(
            node_worker::NodeRunnerKind::Vitest,
            working_dir,
            temp_dir,
            worker_id,
            config.clone(),
        )),
        "jest" => Box::new(node_worker::NodeIpcTestRunner::new(
            node_worker::NodeRunnerKind::Jest,
            working_dir,
            temp_dir,
            worker_id,
            config.clone(),
        )),
        "mocha" => Box::new(node_worker::NodeIpcTestRunner::new(
            node_worker::NodeRunnerKind::Mocha,
            working_dir,
            temp_dir,
            worker_id,
            config.clone(),
        )),
        _ => Box::new(command::CommandTestRunner::new(
            config.command_runner.command.clone(),
            working_dir,
        )),
    }
}

pub fn create_checker(
    name: &str,
    config: &StrykerConfig,
    project_root: PathBuf,
    temp_dir: PathBuf,
    worker_id: usize,
) -> Option<Box<dyn Checker>> {
    match name {
        "typescript" => Some(Box::new(node_worker::TypescriptNodeChecker::new(
            project_root,
            temp_dir,
            worker_id,
            config.tsconfig_file.clone(),
        ))),
        _ => None,
    }
}
