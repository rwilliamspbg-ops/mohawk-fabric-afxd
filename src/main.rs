mod cli;
mod log;
mod protocol;
mod stats;
mod transport;

fn main() -> std::process::ExitCode {
    cli::run()
}
