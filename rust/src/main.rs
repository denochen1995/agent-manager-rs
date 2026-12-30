mod ansi;
mod config;
mod inbox;
mod quota;
mod status;
mod store;
mod tmux;
mod ui;

use anyhow::Result;
use clap::{Parser, Subcommand};
use config::{config_dir, CliRegistry};
use store::Store;
use tmux::TmuxDriver;

#[derive(Parser)]
#[command(name = "agent-manager-rs", version, about = "Rust TUI multiplexer for AI coding agents")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// List configured agent CLIs and whether they are installed locally
    Clis,
    /// List active managed sessions
    Sessions,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let registry = CliRegistry::load_default()?;

    if let Some(Commands::Clis) = cli.command {
        for c in registry.list() {
            let status = if c.installed { "installed" } else { "missing" };
            println!("{} {:<12} {:<16} [{}]", c.icon, c.id, c.label, status);
        }
        return Ok(());
    }

    let tmux = TmuxDriver::default();
    let db_path = config_dir().map(|d| d.join("state.db"));
    let store = Store::open(db_path)?;

    match cli.command {
        Some(Commands::Clis) => unreachable!(),
        Some(Commands::Sessions) => {
            let live = tmux.list_sessions();
            for s in store.list_active_sessions()? {
                let alive = live.contains(&s.tmux_session);
                println!("{} {} ({}) alive={}", s.id, s.name, s.tool, alive);
            }
            Ok(())
        }
        None => ui::run_tui(registry, tmux, store),
    }
}
