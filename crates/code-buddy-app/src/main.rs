use std::process::ExitCode;

use code_buddy_app::control_socket::{
    CliCommand, cli_usage_text, parse_cli_args, run_health_cli, run_mcp_stdio,
};
use code_buddy_app::{LaunchOptions, launch_app_with_options};

/// Standard POSIX CLI usage exit code returned on invalid flags or arguments.
const EXIT_CODE_USAGE: u8 = 2;

fn main() -> ExitCode {
    match parse_cli_args(std::env::args()) {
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
                eprintln!("code-buddy mcp error: {err}");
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
