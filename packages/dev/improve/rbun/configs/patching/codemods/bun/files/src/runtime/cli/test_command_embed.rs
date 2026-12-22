//! `bun:test` for an embedding host, which has no `bun test` command line.
//!
//! rbun adds this file and mounts it as `test_command::embed` (see
//! `codemod.ts`). It is a child of `test_command` because the reporter has
//! fields that are private to that module.

use core::cell::{Cell, OnceCell, RefCell};

use bun_core::Output;
use bun_jsc::virtual_machine::VirtualMachine;
use bun_options_types::context::TestOptions;

use super::{
    CommandLineReporter, ReportersConfig, TestCommand, exit_is_requested, skip_exit_listeners,
};
use crate::test_runner::bun_test;
use crate::test_runner::jest::{self, Summary, TestRunner};
use crate::test_runner::snapshot::Snapshots;

/// What a run found, for the caller to report.
pub(crate) struct Outcome {
    pub(crate) summary: Summary,
    pub(crate) unhandled_errors: u32,
    pub(crate) failed: bool,
}

/// A reporter with the options that `bun test` has without any flag.
pub(crate) fn create_reporter() -> &'static CommandLineReporter {
    let options = TestOptions::default();
    Box::leak(Box::new(CommandLineReporter {
        jest: TestRunner {
            default_timeout_ms: options.default_timeout_ms,
            concurrent: options.concurrent,
            concurrent_test_glob: None,
            run_todo: options.run_todo,
            only: options.only,
            bail: options.bail,
            max_concurrency: options.max_concurrency,
            randomize: options.randomize,
            // `describe.shuffle` needs a seed even when the run is not randomized.
            seed: bun_core::fast_random() as u32,
            retry: options.retry,
            resets_before_each_test: options.resets_before_each_test,
            environment: options.environment,
            coverage_skips_test_files: options.coverage.skip_test_files,
            reports_to_junit: false,
            filter_regex: None,
            snapshots: RefCell::new(Snapshots::init(options.update_snapshots)),
            bun_test_root: bun_test::BunTestRoot::init(),
            current_file: jest::CurrentFile::default(),
            file_ids: Cell::default(),
            default_timeout_override: Cell::new(u32::MAX),
            vi_config: Cell::default(),
            vi_config_of_preload: Cell::default(),
            unhandled_errors_between_tests: Cell::new(0),
            summary: Cell::default(),
            node_test_used: Cell::new(false),
            environment_is_left: Cell::new(false),
        },
        repeat_count: options.repeat_count.max(1),
        last_printed_dot: Cell::new(false),
        worker: OnceCell::new(),
        failures_to_repeat_buf: Cell::default(),
        skips_to_repeat_buf: Cell::default(),
        todos_to_repeat_buf: Cell::default(),
        reporters: ReportersConfig {
            dots: options.reporters.dots,
            only_failures: options.reporters.only_failures || Output::is_ai_agent(),
            junit: Cell::new(None),
        },
        reporter_outfile: None,
        timings: Cell::new(None),
        update_timings: false,
        is_shard: false,
    }))
}

/// Run one file, then end the run as `TestCommand::exec` does, up to but not
/// including the exit of the process.
pub(crate) fn run_file(
    reporter: &'static CommandLineReporter,
    vm: &VirtualMachine,
    path: &[u8],
) -> crate::Result<Outcome> {
    vm.run_with_api_lock(|| {
        TestCommand::run(
            reporter,
            vm,
            path,
            bun_test::FirstLast {
                first: true,
                last: true,
            },
        )
    })?;

    let inline_snapshots_written = reporter
        .jest
        .with_snapshots(Snapshots::write_inline_snapshots)
        .unwrap_or(false);
    let snapshot_file_written = reporter
        .jest
        .with_snapshots(Snapshots::write_snapshot_file)
        .is_ok();

    let summary = reporter.summary();
    let unhandled_errors = reporter.jest.unhandled_errors_between_tests.get();
    let failed = summary.fail > 0
        || unhandled_errors > 0
        || !inline_snapshots_written
        || !snapshot_file_written;

    vm.exit_handler.exit_code.set(u8::from(failed));
    vm.exit_handler
        .skip_exit_listeners
        .set(skip_exit_listeners(reporter));
    vm.exit_handler.requested.set(exit_is_requested());
    vm.run_with_api_lock(|| vm.on_exit());
    // An `exit` listener can still fail a run that passed.
    let failed = failed || vm.exit_handler.exit_code.get() != 0;

    Ok(Outcome {
        summary,
        unhandled_errors,
        failed,
    })
}
