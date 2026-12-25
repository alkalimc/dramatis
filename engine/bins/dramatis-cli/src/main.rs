//! Maintainer surface for a corpus.
//!
//!   inspect    what does this corpus contain, and what does it require of a reader
//!   search     run the pipeline and show what came back
//!   people     who, by their own units, knows about a topic
//!   evaluate   score retrieval against the structural benchmark, per family and per stratum
//!   calibrate  fit the confidence bands on a slice of that benchmark
//!   bench      measure latency and resident memory on this machine
//!   leaks      run the memory-visibility leak checks on a synthetic world and count failures
//!   chat       talk to the corpus's persons from the terminal
//!
//! `bench` is a measurement wearing a CLI: latency and resident memory are budgets that
//! cannot be settled on paper.

mod chat;
use anyhow::Context;
use anyhow::Result;
use clap::Parser;
use retrieval_cli::Host;
use std::path::Path;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "dramatis-cli",
    version,
    about = "Terminal chat client and corpus CLI: chat, inspect, search and evaluate",
    after_help = concat!(
        "dramatis ",
        env!("CARGO_PKG_VERSION"),
        ", made by ",
        env!("CARGO_PKG_AUTHORS"),
        ", ",
        env!("CARGO_PKG_LICENSE"),
        "\n",
        env!("CARGO_PKG_REPOSITORY")
    )
)]
struct Cli {
    /// Path to the corpus. Defaults to $DRAMATIS_FOLIO.
    #[arg(long, short, global = true)]
    folio: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(clap::Subcommand)]
enum Command {
    /// Talk to the corpus's persons in a line-based REPL (needs an endpoints file and a key).
    Chat(chat::Args),
    /// Run the world crate's memory-visibility leak checks on a synthetic world and count
    /// the failing ones. Exits non-zero when any fails.
    Leaks {
        /// Write the count as JSON here.
        #[arg(long)]
        json: Option<PathBuf>,
    },
    #[command(flatten)]
    Retrieval(retrieval_cli::Command),
}

fn main() -> Result<()> {
    #[cfg(windows)]
    retrieval_cli::console();
    let cli = Cli::parse();
    let command = match cli.command {
        Command::Chat(args) => return chat::run(cli.folio, args),
        Command::Leaks { json } => return leaks(json.as_deref()),
        Command::Retrieval(command) => command,
    };
    retrieval_cli::run(
        command,
        cli.folio,
        Host {
            name: env!("CARGO_PKG_NAME"),
            folio_env: "DRAMATIS_FOLIO",
            suite_env: "DRAMATIS_SUITE",
        },
    )
}

fn leaks(json_out: Option<&Path>) -> Result<()> {
    let outcomes = world::leakcheck::run();
    for o in &outcomes {
        match &o.failure {
            None => println!("ok    {}", o.point),
            Some(why) => println!("FAIL  {}: {why}", o.point),
        }
    }
    let failing = world::leakcheck::leaks(&outcomes);
    println!(
        "\nvisibility.leaks {failing} of {} checks failing",
        outcomes.len()
    );
    if let Some(out) = json_out {
        let payload = serde_json::json!({ "keys": { "visibility.leaks": failing } });
        std::fs::write(out, serde_json::to_string_pretty(&payload)? + "\n")
            .with_context(|| format!("writing {}", out.display()))?;
    }
    anyhow::ensure!(failing == 0, "{failing} leak check(s) failing");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::error::ErrorKind;

    #[test]
    fn version_flag_prints_the_package_version() {
        let Err(e) = Cli::try_parse_from(["dramatis-cli", "--version"]) else {
            panic!("--version should stop parsing");
        };
        assert_eq!(e.kind(), ErrorKind::DisplayVersion);
        assert_eq!(
            e.to_string().trim(),
            format!("dramatis-cli {}", env!("CARGO_PKG_VERSION"))
        );
    }
}
