use anyhow::Result;
use chinstrap_init::cli::Cli;
use chinstrap_init::run;
use clap::Parser;
use std::io;
use tracing_subscriber::EnvFilter;

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .init();

    let cli = Cli::parse();
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut input = stdin.lock();
    let mut output = stdout.lock();

    let strict_ok = run(&cli, &mut input, &mut output)?;
    if cli.strict_self_test && !strict_ok {
        std::process::exit(1);
    }
    Ok(())
}
