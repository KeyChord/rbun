//! One-shot host for Bun's upstream runtime tests.
//!
//! `--rbun-test-file` enters the native embedded `bun:test` runner. Direct
//! script and `-e` forms enter the ordinary runtime so upstream tests that
//! spawn `bunExe()` continue to exercise rbun instead of the reference Bun
//! executable. Package-manager/build commands are intentionally unsupported.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::thread;

use rbun::{Module, Object, Runtime, RuntimeOptions};

const JS_STACK_SIZE: usize = 16 * 1024 * 1024;

struct Invocation {
    smol: bool,
    action: Action,
}

enum Action {
    Test(PathBuf),
    Eval(String, Vec<OsString>),
    Run(PathBuf, Vec<OsString>),
}

fn main() {
    rbun::run_internal_process_mode();

    let invocation = match parse_invocation() {
        Ok(invocation) => invocation,
        Err(message) => {
            eprintln!("rbun-test-host: {message}");
            std::process::exit(2);
        }
    };
    let cwd = match canonical_cwd() {
        Ok(cwd) => cwd,
        Err(error) => {
            eprintln!("rbun-test-host: {error}");
            std::process::exit(2);
        }
    };

    let worker = thread::Builder::new()
        .name("rbun-upstream-test-js".into())
        .stack_size(JS_STACK_SIZE)
        .spawn(move || run(invocation, cwd));
    let result = match worker {
        Ok(worker) => worker
            .join()
            .unwrap_or_else(|_| Err("the JavaScript thread panicked".into())),
        Err(error) => Err(format!("cannot start the JavaScript thread: {error}")),
    };
    match result {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("rbun-test-host: {error}");
            std::process::exit(1);
        }
    }
}

fn parse_invocation() -> Result<Invocation, String> {
    let mut args = std::env::args_os().skip(1).peekable();
    let smol = args.next_if(|arg| arg == "--smol").is_some();
    Ok(Invocation { smol, action: parse_action(args)? })
}

fn parse_action(mut args: impl Iterator<Item = OsString>) -> Result<Action, String> {
    let usage = "usage: rbun-test-host [--smol] (--rbun-test-file <file> | -e <code> | [run] <script>)";
    let mut first = args.next().ok_or(usage)?;
    if first == "run" {
        first = args.next().ok_or(usage)?;
    }
    if first == "--rbun-test-file" {
        let file = args
            .next()
            .ok_or_else(|| "--rbun-test-file requires a path".to_string())?;
        if args.next().is_some() {
            return Err("--rbun-test-file accepts exactly one path".into());
        }
        return Ok(Action::Test(canonical_file(file)?));
    }
    if first == "-e" || first == "--eval" {
        let code = args
            .next()
            .ok_or_else(|| "-e/--eval requires JavaScript source".to_string())?
            .to_string_lossy()
            .into_owned();
        return Ok(Action::Eval(code, args.collect()));
    }
    let subcommands = ["test", "install", "i", "add", "update", "pm", "build", "x", "create"];
    if subcommands.iter().any(|subcommand| first == *subcommand) || first.as_encoded_bytes().starts_with(b"-") {
        return Err(format!("{first:?} is for Bun's own CLI, which rbun does not embed"));
    }
    Ok(Action::Run(canonical_file(first)?, args.collect()))
}

fn canonical_file(path: impl AsRef<Path>) -> Result<PathBuf, String> {
    path.as_ref()
        .canonicalize()
        .map_err(|error| format!("cannot resolve {}: {error}", path.as_ref().display()))
}

fn canonical_cwd() -> Result<PathBuf, String> {
    std::env::current_dir()
        .and_then(|path| path.canonicalize())
        .map_err(|error| format!("cannot resolve current directory: {error}"))
}

fn run(invocation: Invocation, cwd: PathBuf) -> Result<i32, String> {
    let options = RuntimeOptions { cwd, smol: invocation.smol, ..RuntimeOptions::default() };
    match invocation.action {
        Action::Test(file) => {
            let runtime = Runtime::new_test_with(options).map_err(|error| error.to_string())?;
            let result = runtime
                .run_test_file(file)
                .map_err(|error| error.to_string())?;
            if std::env::var_os("RBUN_TEST_RESULT_JSON").is_some() {
                eprintln!(
                    "RBUN_TEST_RESULT {}",
                    serde_json::json!({
                        "pass": result.pass,
                        "fail": result.fail,
                        "skip": result.skip,
                        "todo": result.todo,
                        "expectations": result.expectations,
                        "files": result.files,
                        "unhandledErrors": result.unhandled_errors,
                    })
                );
            }
            Ok(i32::from(!result.passed()))
        }
        Action::Eval(code, arguments) => {
            let mut exec_arguments: Vec<OsString> = Vec::new();
            if options.smol {
                exec_arguments.push("--smol".into());
            }
            exec_arguments.extend(["-e".into(), code.clone().into()]);
            let runtime = program(RuntimeOptions {
                entrypoint: Some(options.cwd.join("[eval]")),
                arguments,
                exec_arguments,
                ..options
            })?;
            runtime
                .run_eval_source(code)
                .map_err(|error| error.to_string())?;
            runtime.finish_process()
        }
        Action::Run(file, arguments) => {
            let specifier = file.to_string_lossy().into_owned();
            let exec_arguments = if options.smol { vec!["--smol".into()] } else { Vec::new() };
            let runtime = program(RuntimeOptions {
                entrypoint: Some(file),
                arguments,
                exec_arguments,
                ..options
            })?;
            runtime.with(|ctx| {
                let main = Module::import(&ctx, &specifier).and_then(|promise| promise.finish::<Object>());
                if let Err(error) = main {
                    // As Bun prints it: with the source around it.
                    ctx.report_error(error);
                }
            });
            runtime.finish_process()
        }
    }
}

fn program(options: RuntimeOptions) -> Result<Runtime, String> {
    Runtime::new_with(options).map_err(|error| error.to_string())
}
