mod compare;
mod stack;

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(version, about = "Focus stacking")]
struct Cli {
    /// Worker threads (default: all cores)
    #[arg(long, global = true)]
    threads: Option<usize>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Stack images or camera raws
    Stack(Box<stack::Args>),
    /// Compare two images: MAE, RMSE, PSNR and an optional difference image
    Compare(compare::Args),
    /// Serve stackrr's tools to AI agents over MCP (stdin and stdout)
    Mcp(stackrr_mcp::Args),
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Some(t) = cli.threads {
        rayon::ThreadPoolBuilder::new().num_threads(t).build_global()?;
    }
    match cli.command {
        Command::Stack(a) => stack::run(*a),
        Command::Compare(a) => compare::run(a),
        Command::Mcp(a) => stackrr_mcp::run(a),
    }
}
