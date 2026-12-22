//! `ohm`: build, test and run PCI Express devices.
//!
//! Each command works on the chip, or package, in the current directory or
//! the nearest one above it; `-C DIR` starts somewhere else.

mod agent;
mod base;
mod commands;
mod console;
mod deps;
mod dev;
mod driver;
mod glue;
mod image;
mod kit;
mod kube;
mod lab;
mod new;
mod project;
mod ui;
mod up;
mod vm;
mod watch;

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use project::Project;
use std::ffi::OsString;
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
    /// Boot the chip's lab, or find it running, make each of the chip's
    /// resources live in it, and update each as it changes
    Up {
        /// The tap the chip's Ethernet port, if it has one, connects to
        #[arg(long, default_value = TAP)]
        tap: String,
        /// Arguments for the chip's server, such as plusargs: +serial=0002
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Power the lab off; its disks stay in target/lab
    Down,
    /// Run a shell command in the lab, as root
    Exec {
        /// The command, its words joined with spaces, as ssh joins them
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Run kubectl in the lab
    Kubectl {
        /// kubectl's arguments
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Show why a resource failed, a pod's logs, or with none named the
    /// lab's console
    Logs {
        /// The resource, as image.tensor0, or the pod, as kubectl logs
        /// names it: deploy/tensor0-mnist
        pod: Option<String>,
        /// Keep showing them as they are written
        #[arg(short, long)]
        follow: bool,
    },
    /// Manage the lab
    #[command(subcommand)]
    Lab(LabCmd),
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

#[derive(Subcommand)]
enum LabCmd {
    /// Power the lab off and throw its disks away
    Reset,
    /// The lab's supervisor, which `ohm up` starts
    #[command(hide = true)]
    Serve {
        /// The registry's address on the host
        #[arg(long)]
        registry: String,
        /// The chip's server
        #[arg(long)]
        server: PathBuf,
        /// Arguments for the server
        #[arg(last = true)]
        args: Vec<OsString>,
    },
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(e) => {
            ui::error(&format!("{e:#}"));
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    let kit = kit::locate()?;
    let dir = match cli.dir {
        Some(dir) => dir,
        None => std::env::current_dir()?,
    };
    let project = || Project::open(&kit, &dir);
    let chip = || project::chip(&dir);
    let done = |result: Result<()>| result.map(|()| ExitCode::SUCCESS);
    match cli.command {
        Cmd::Up { tap, args } => {
            let project = project()?;
            let mut server: Vec<OsString> = project.tap(&tap).into_iter().map(Into::into).collect();
            server.extend(args.into_iter().map(Into::into));
            done(up::run(&kit, &project, &server))
        }
        Cmd::Down => done(lab::down(&chip()?)),
        Cmd::Exec { command } => lab::exec(&chip()?, &command.join(" ")),
        Cmd::Kubectl { args } => lab::kubectl(&chip()?, &args),
        Cmd::Logs { pod, follow } => lab::logs(&chip()?, pod.as_deref(), follow),
        Cmd::Lab(LabCmd::Reset) => done(lab::reset(&chip()?)),
        Cmd::Lab(LabCmd::Serve {
            registry,
            server,
            args,
        }) => done(lab::serve(&kit, &project()?, &server, &registry, &args)),
        Cmd::New(new) => done(new::run(&kit, &dir, &new)),
        Cmd::Check => done(commands::check(&kit, &project()?)),
        Cmd::Test { args } => done(commands::test(&kit, &project()?, &args)),
        Cmd::Build => done(commands::build(&kit, &project()?)),
        Cmd::Dev { tap, trace, args } => done(dev::run(&kit, &project()?, &tap, trace, &args)),
        Cmd::E2e { tap, bin } => done(commands::e2e(&kit, &project()?, &tap, bin)),
        Cmd::Synth => done(commands::synth(&kit, &project()?)),
        Cmd::Docs => done(commands::docs(&kit, &project()?)),
        Cmd::Dist => done(commands::dist(&kit, &project()?)),
        Cmd::Add(add) => done(deps::add(&kit, &dir, &add)),
        Cmd::Remove { name } => done(deps::remove(&kit, &dir, &name)),
        Cmd::Tree => done(deps::tree(&kit, &dir)),
        Cmd::Update { name } => done(deps::update(&kit, &dir, name.as_deref())),
        Cmd::Toolchain(command) => done(commands::toolchain(&kit, command)),
    }
}

/// Runs `command`, and fails if it does.
fn status(command: &mut Command) -> Result<()> {
    let program = command.get_program().to_string_lossy().into_owned();
    let status = command.status().with_context(|| program.clone())?;
    ensure!(status.success(), "{program} failed ({status})");
    Ok(())
}
