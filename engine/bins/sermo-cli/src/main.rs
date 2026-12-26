//! Optional terminal-only build for systems without a desktop webview.

use clap::Parser;

#[derive(Parser)]
#[command(
    name = "sermo-cli",
    version,
    subcommand_required = true,
    about = "Terminal chat client and corpus CLI: chat, inspect, search and evaluate",
    after_help = concat!(
        "sermo-cli ",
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
    #[command(flatten)]
    terminal: sermo_cli::Terminal,
}

fn main() -> anyhow::Result<()> {
    Cli::parse().terminal.run(env!("CARGO_PKG_NAME"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::error::ErrorKind;

    #[test]
    fn version_flag_prints_the_package_version() {
        let Err(e) = Cli::try_parse_from(["sermo-cli", "--version"]) else {
            panic!("--version should stop parsing");
        };
        assert_eq!(e.kind(), ErrorKind::DisplayVersion);
        assert_eq!(
            e.to_string().trim(),
            format!("sermo-cli {}", env!("CARGO_PKG_VERSION"))
        );
    }
}
