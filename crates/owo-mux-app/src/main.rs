use std::process::ExitCode;

use owo_mux_app::agent_shim::{
    AGENT_WRAP_SUBCOMMAND, CLAUDE_HOOK_SUBCOMMAND, CLAUDE_STATUSLINE_SUBCOMMAND, run_agent_wrapper,
    run_claude_hook, run_claude_statusline,
};
use owo_mux_app::control_socket::{
    CliCommand, HEADLESS_ENV, SOCKET_PATH_ENV, cli_usage_text, parse_cli_args,
    resolve_launch_env_overrides,
};
use owo_mux_app::{LaunchOptions, launch_app_with_options};

/// Standard POSIX CLI usage exit code returned on invalid flags or arguments.
const EXIT_CODE_USAGE: u8 = 2;

fn main() -> ExitCode {
    let raw_args: Vec<String> = std::env::args().collect();
    if raw_args.get(1).map(String::as_str) == Some(AGENT_WRAP_SUBCOMMAND) {
        let err = run_agent_wrapper(raw_args.get(2..).unwrap_or_default());
        eprintln!("owo-mux {AGENT_WRAP_SUBCOMMAND}: {err}");
        return ExitCode::from(127);
    }
    if raw_args.get(1).map(String::as_str) == Some(CLAUDE_HOOK_SUBCOMMAND) {
        run_claude_hook(raw_args.get(2..).unwrap_or_default());
        return ExitCode::SUCCESS;
    }
    if raw_args.get(1).map(String::as_str) == Some(CLAUDE_STATUSLINE_SUBCOMMAND) {
        run_claude_statusline();
        return ExitCode::SUCCESS;
    }

    match parse_cli_args(raw_args) {
        Ok(CliCommand::LaunchApp {
            allow_orchestrate,
            headless,
            socket_path,
        }) => {
            let env_socket = std::env::var(SOCKET_PATH_ENV).ok();
            let env_headless = std::env::var(HEADLESS_ENV).ok();
            let (socket_path, headless) = resolve_launch_env_overrides(
                socket_path,
                headless,
                env_socket.as_deref(),
                env_headless.as_deref(),
            );
            launch_app_with_options(LaunchOptions {
                allow_orchestrate,
                headless,
                socket_path,
            });
            ExitCode::SUCCESS
        }
        Ok(CliCommand::Help) => {
            println!("{}", cli_usage_text());
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}\n\n{}", cli_usage_text());
            ExitCode::from(EXIT_CODE_USAGE)
        }
    }
}
