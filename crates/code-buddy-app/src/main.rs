use std::process::ExitCode;

use code_buddy_app::control_socket::{CliCommand, cli_usage_text, parse_cli_args, run_mcp_stdio};
use code_buddy_app::{LaunchOptions, launch_app_with_options};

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
        Ok(CliCommand::Help) => {
            println!("{}", cli_usage_text());
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!(
                "error: {err}

{}",
                cli_usage_text()
            );
            ExitCode::from(2)
        }
    }
}
