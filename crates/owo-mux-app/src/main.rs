use std::process::ExitCode;

use owo_mux_app::agent_shim::{
    AGENT_WRAP_SUBCOMMAND, CLAUDE_HOOK_SUBCOMMAND, CLAUDE_STATUSLINE_SUBCOMMAND,
    run_agent_wrapper, run_claude_hook, run_claude_statusline,
};
use owo_mux_app::control_socket::{
    CliCommand, cli_usage_text, format_cli_error_json, format_ctl_error_json, parse_cli_args,
    run_ctl_cli, run_health_cli, run_mcp_stdio, run_watch_stage_cli,
};
use owo_mux_app::{LaunchOptions, launch_app_with_options};

/// Standard POSIX CLI usage exit code returned on invalid flags or arguments.
const EXIT_CODE_USAGE: u8 = 2;

fn main() -> ExitCode {
    let raw_args: Vec<String> = std::env::args().collect();
    let is_ctl_invocation = raw_args.get(1).map(String::as_str) == Some("ctl");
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
            socket_path,
        }) => {
            launch_app_with_options(LaunchOptions {
                allow_orchestrate,
                socket_path,
            });
            ExitCode::SUCCESS
        }
        Ok(CliCommand::Mcp {
            allow_orchestrate,
            socket_path,
            config_path,
        }) => match run_mcp_stdio(allow_orchestrate, socket_path, config_path) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("owo-mux mcp error: {err}");
                ExitCode::FAILURE
            }
        },
        Ok(CliCommand::Health { socket_path }) => {
            let report = run_health_cli(socket_path);
            println!("{}", report.to_json().to_json_string());
            if report.status.is_healthy() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Ok(CliCommand::Ctl {
            command,
            socket_path,
        }) => match run_ctl_cli(command, socket_path) {
            Ok(payload) => {
                println!("{}", payload.to_json_string());
                ExitCode::SUCCESS
            }
            Err(err) => {
                println!("{}", format_ctl_error_json(&err).to_json_string());
                ExitCode::FAILURE
            }
        },
        Ok(CliCommand::WatchStage {
            session_id,
            socket_path,
        }) => match run_watch_stage_cli(session_id, socket_path) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                println!("{}", format_ctl_error_json(&err).to_json_string());
                ExitCode::FAILURE
            }
        },
        Ok(CliCommand::Help) => {
            println!("{}", cli_usage_text());
            ExitCode::SUCCESS
        }
        Err(err) if is_ctl_invocation => {
            println!("{}", format_cli_error_json(&err).to_json_string());
            ExitCode::from(EXIT_CODE_USAGE)
        }
        Err(err) => {
            eprintln!("error: {err}\n\n{}", cli_usage_text());
            ExitCode::from(EXIT_CODE_USAGE)
        }
    }
}
