//! `cardbox_arm`: ARM64 virtual machines on Macs with Apple Silicon, from the
//! command line. The manager starts it for every machine it runs.

mod cd_prompt;
mod cli;
mod host_audio;
mod terminal;

fn main() -> std::process::ExitCode {
    env_logger::init();
    match cli::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            std::process::ExitCode::FAILURE
        }
    }
}
