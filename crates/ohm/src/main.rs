//! `ohm`: build, test and run PCI Express devices.
//!
//! Each command works on the chip, or package, in the current directory or
//! the nearest one above it; `-C DIR` starts somewhere else.

mod commands;
mod console;
mod deps;
mod dev;
mod driver;
mod glue;
mod image;
mod kit;
mod new;
mod project;
mod ui;
mod vm;

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use project::Project;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

/// The tap that omega-vmm's `tools/tap-pair.sh` makes.
const TAP: &str = "omega-tap0";

#[derive(Parser)]
#[command(
    name = "ohm",
    version,
    about = "Build, test and run PCI Express devices",
    after_help = "Each command works on the chip in the current directory; -C picks another."
)]
struct Cli {
    /// Run as if ohm was started in DIR
    #[arg(short = 'C', value_name = "DIR", global = true)]
    dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create a chip from a template
    New(new::New),
    /// Lint the chip's RTL and Rust, without building it
    Check,
    /// Run the chip's tests on a simulated root complex
    Test {
        /// Arguments for the test harness, such as a test's name
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Build the chip's server, and its driver if it has one
    Build,
    /// Boot a guest with the chip, and swap in a new build on each save
    Dev {
        /// The tap the chip's Ethernet port, if it has one, connects to
        #[arg(long, default_value = TAP)]
        tap: String,
        /// Record a VCD waveform of the chip in target/trace.vcd
        #[arg(long)]
        trace: bool,
        /// Arguments for the chip's server, such as plusargs: +serial=0002
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Boot a guest and run the chip's end-to-end check, its [chip] e2e
    E2e {
        /// The tap the chip's Ethernet port, if it has one, connects to
        #[arg(long, default_value = TAP)]
        tap: String,
        /// Test this server program, such as a release binary, instead of
        /// building one
        #[arg(long, value_name = "PROGRAM")]
        bin: Option<PathBuf>,
    },
    /// Synthesize the chip to generic gates, and report its size
    Synth,
    /// Write HTML documentation of the chip's registers
    Docs,
    /// Build a static release binary of the chip's server, in Docker
    Dist,
    /// Add a dependency to ohm.toml
    Add(deps::Add),
    /// Remove a dependency from ohm.toml
    Remove {
        /// The dependency's name
        name: String,
    },
    /// Show the package's dependencies
    Tree,
    /// Resolve git dependencies again, to the newest tags they allow
    Update {
        /// Only this dependency
        name: Option<String>,
    },
    /// Install the tools ohm uses, or show where they are
    #[command(subcommand)]
    Toolchain(commands::Toolchain),
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            ui::error(&format!("{e:#}"));
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    let kit = kit::locate()?;
    let dir = match cli.dir {
        Some(dir) => dir,
        None => std::env::current_dir()?,
    };
    let project = || Project::open(&kit, &dir);
    match cli.command {
        Cmd::New(new) => new::run(&kit, &dir, &new),
        Cmd::Check => commands::check(&kit, &project()?),
        Cmd::Test { args } => commands::test(&kit, &project()?, &args),
        Cmd::Build => commands::build(&kit, &project()?),
        Cmd::Dev { tap, trace, args } => dev::run(&kit, &project()?, &tap, trace, &args),
        Cmd::E2e { tap, bin } => commands::e2e(&kit, &project()?, &tap, bin),
        Cmd::Synth => commands::synth(&kit, &project()?),
        Cmd::Docs => commands::docs(&kit, &project()?),
        Cmd::Dist => commands::dist(&kit, &project()?),
        Cmd::Add(add) => deps::add(&kit, &dir, &add),
        Cmd::Remove { name } => deps::remove(&kit, &dir, &name),
        Cmd::Tree => deps::tree(&kit, &dir),
        Cmd::Update { name } => deps::update(&kit, &dir, name.as_deref()),
        Cmd::Toolchain(command) => commands::toolchain(&kit, command),
    }
}

/// Runs `command`, and fails if it does.
fn status(command: &mut Command) -> Result<()> {
    let program = command.get_program().to_string_lossy().into_owned();
    let status = command.status().with_context(|| program.clone())?;
    ensure!(status.success(), "{program} failed ({status})");
    Ok(())
}
