//! `ohm`: build, test and run PCI Express devices.
//!
//! Each command works on the chip, or package, in the current directory or
//! the nearest one above it; `-C DIR` starts somewhere else.

mod agent;
mod base;
mod causes;
mod check;
mod commands;
mod deps;
mod device_plugin;
mod driver;
mod fault;
mod forward;
mod glue;
mod grade;
mod image;
mod kit;
mod kube;
mod lab;
mod linux;
mod netlist;
mod new;
mod peer;
mod project;
mod synth;
mod terminal;
mod timing;
mod trace;
mod ui;
mod up;
mod watch;

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use project::Project;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

/// The tap that omega-vmm's `tools/tap-pair.sh` makes. Where there are no
/// taps, the chip's Ethernet port connects to a host of the lab's, `peer`.
const TAP: Option<&str> = if cfg!(target_os = "linux") {
    Some("omega-tap0")
} else {
    None
};

#[derive(Parser)]
#[command(
    name = "ohm",
    version = env!("OHM_VERSION"),
    about = "Build, test and run PCI Express devices",
    after_help = "Each command works on the chip in the current directory; -C picks another."
)]
struct Cli {
    /// Run as if ohm was started in DIR
    #[arg(short = 'C', value_name = "DIR", global = true)]
    dir: Option<PathBuf>,
    /// The chip in configuration NAME, of its [chip.config]
    #[arg(long, value_name = "NAME", global = true)]
    config: Option<String>,
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create a chip from a template
    New(new::New),
    /// Lint the chip's RTL and Rust, without building it
    Check,
    /// Run the chip's tests on a simulated root complex, then its checks
    /// in its lab, which runs on
    Test {
        /// Only the tests on a simulated root complex
        #[arg(long)]
        sim: bool,
        /// Build the chip from its model, model/lib.rs, and not its RTL
        #[arg(long)]
        model: bool,
        /// The tap the chip's Ethernet port, if it has one, connects to
        #[arg(long, env = "OHM_TAP", default_value = TAP)]
        tap: Option<String>,
        /// Arguments for the test harness, such as a test's name
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Run the chip's tests and checks in a lab of their own, booted for
    /// them and powered off after; exits 1 if one fails
    Ci {
        /// The tap the chip's Ethernet port, if it has one, connects to
        #[arg(long, env = "OHM_TAP", default_value = TAP)]
        tap: Option<String>,
        /// Check this server program, such as a release binary, instead of
        /// building one
        #[arg(long, value_name = "PROGRAM", conflicts_with = "model")]
        bin: Option<PathBuf>,
        /// Build the chip from its model, model/lib.rs, and not its RTL
        #[arg(long)]
        model: bool,
    },
    /// Build the chip's server, and its driver if it has one
    Build {
        /// Build the chip from its model, model/lib.rs, and not its RTL
        #[arg(long)]
        model: bool,
    },
    /// Boot the chip's lab, or find it running, make each of the chip's
    /// resources live in it, and update each as it changes
    Up {
        /// Build the chip from its model, model/lib.rs, and not its RTL
        #[arg(long)]
        model: bool,
        /// The tap the chip's Ethernet port, if it has one, connects to
        #[arg(long, env = "OHM_TAP", default_value = TAP)]
        tap: Option<String>,
        /// Arguments for each device's server, such as plusargs: +serial=0002
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Power the lab off; its disks stay in target/lab
    Down,
    /// Run a shell command in the lab, as root
    Exec {
        /// The guest: host, link 0's, or another link's, by its name
        #[arg(long, default_value = lab::HOST)]
        guest: String,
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
    /// Show why a resource failed, a check's output, a pod's logs, or with
    /// none named the lab's console
    Logs {
        /// The resource or check, as image.tensor0 or check.serve, or the
        /// pod, as kubectl logs names it: deploy/tensor0-mnist
        pod: Option<String>,
        /// Keep showing them as they are written
        #[arg(short, long)]
        follow: bool,
    },
    /// Join ports of the host's to the running lab's, until interrupted
    Forward {
        /// Each as PORT=svc/NAME:PORT, PORT=pod/NAME:PORT or PORT=PORT, the
        /// lab's own
        #[arg(required = true)]
        forwards: Vec<String>,
    },
    /// Manage the lab
    #[command(subcommand)]
    Lab(LabCmd),
    /// Synthesize the chip to generic gates, and report its size
    Synth,
    /// Estimate the chip's timing before layout, with `OpenSTA`, `sta` on the
    /// PATH
    Timing(timing::Args),
    /// Score the chip, or a changed copy of it, by its [grade]
    Grade(grade::Args),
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
        /// The lab's directory
        #[arg(long)]
        lab: PathBuf,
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
    let cli = Cli::parse();
    let grades = matches!(cli.command, Cmd::Grade(_));
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            ui::error(&format!("{e:#}"));
            if grades {
                // 1 is of a candidate that scored 0, which this one did not.
                ExitCode::from(2)
            } else {
                ExitCode::FAILURE
            }
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    let kit = kit::locate()?;
    let dir = match cli.dir {
        Some(dir) => dir,
        None => std::env::current_dir()?,
    };
    let config = cli.config.as_deref();
    let project = || Project::open(&kit, &dir, config);
    let built = |model: bool| {
        let project = project()?;
        if model {
            project.of_model(&kit)
        } else {
            Ok(project)
        }
    };
    let chip = || project::chip(&dir, config);
    let done = |result: Result<()>| result.map(|()| ExitCode::SUCCESS);
    match cli.command {
        Cmd::Up { model, tap, args } => {
            let project = built(model)?;
            done(up::run(
                &kit,
                &project,
                &server_args(&project, tap.as_deref(), args),
            ))
        }
        Cmd::Test {
            sim,
            model,
            tap,
            args,
        } => {
            let project = built(model)?;
            if sim || project.chip.resources.checks.is_empty() {
                return done(commands::test(&kit, &project, &args));
            }
            let lab = lab::Lab::of(&project.chip);
            if !lab.is_running() {
                check_tap(&project, tap.as_deref())?;
            }
            let server = server_args(&project, tap.as_deref(), Vec::new());
            Ok(passed(up::once(&kit, &project, lab, &server, None, &args)?))
        }
        Cmd::Ci { tap, bin, model } => {
            let project = built(model)?;
            check_tap(&project, tap.as_deref())?;
            let server = server_args(&project, tap.as_deref(), Vec::new());
            Ok(passed(up::ci(&kit, &project, &server, bin)?))
        }
        Cmd::Forward { forwards } => done(forward::run(&chip()?, &forwards)),
        Cmd::Down => done(lab::down(&chip()?)),
        Cmd::Exec { guest, command } => lab::exec(&chip()?, &guest, &command.join(" ")),
        Cmd::Kubectl { args } => lab::kubectl(&chip()?, &args),
        Cmd::Logs { pod, follow } => lab::logs(&chip()?, pod.as_deref(), follow),
        Cmd::Lab(LabCmd::Reset) => done(lab::reset(&chip()?)),
        Cmd::Lab(LabCmd::Serve {
            lab: dir,
            registry,
            server,
            args,
        }) => {
            let project = project()?;
            let lab = lab::Lab::new(dir, &project.chip);
            done(lab::serve(&kit, &project, &lab, &server, &registry, &args))
        }
        Cmd::New(new) => done(new::run(&kit, &dir, &new)),
        Cmd::Check => done(commands::check(&kit, project()?)),
        Cmd::Build { model } => done(commands::build(&kit, &built(model)?)),
        Cmd::Timing(args) => Ok(passed(timing::run(&kit, &project()?, &args)?)),
        Cmd::Synth => done(synth::run(&kit, &project()?)),
        Cmd::Grade(args) => Ok(passed(grade::run(&kit, &chip()?, &args)?)),
        Cmd::Docs => done(commands::docs(&kit, &project()?)),
        Cmd::Dist => done(commands::dist(&kit, &project()?)),
        Cmd::Add(add) => done(deps::add(&kit, &dir, &add)),
        Cmd::Remove { name } => done(deps::remove(&kit, &dir, &name)),
        Cmd::Tree => done(deps::tree(&kit, &dir)),
        Cmd::Update { name } => done(deps::update(&kit, &dir, name.as_deref())),
        Cmd::Toolchain(command) => done(commands::toolchain(&kit, command)),
    }
}

/// The server's arguments: its tap, if the chip has an Ethernet port, and
/// `args`.
fn server_args(project: &Project, tap: Option<&str>, args: Vec<String>) -> Vec<OsString> {
    let tap = (tap.map(|t| project.tap(t)).unwrap_or_default())
        .into_iter()
        .map(OsString::from);
    tap.chain(args.into_iter().map(Into::into)).collect()
}

/// Fails if the chip has an Ethernet port, and another lab has the tap it is
/// to connect to: the chip would come up with no link.
#[cfg(target_os = "linux")]
fn check_tap(project: &Project, tap: Option<&str>) -> Result<()> {
    if let Some(tap) = tap
        && project.chip.manifest.ethernet
        && let Err(e) = tap::open(tap)
    {
        ensure!(
            e.kind() != std::io::ErrorKind::ResourceBusy,
            "tap {tap} is another lab's: name a free one with --tap or OHM_TAP"
        );
    }
    Ok(())
}

/// Fails if a tap is named: only Linux has them.
#[cfg(not(target_os = "linux"))]
fn check_tap(_: &Project, tap: Option<&str>) -> Result<()> {
    ensure!(tap.is_none(), "only Linux has taps");
    Ok(())
}

const fn passed(passed: bool) -> ExitCode {
    if passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Runs `command`, and fails if it does.
fn status(command: &mut Command) -> Result<()> {
    let program = command.get_program().to_string_lossy().into_owned();
    let status = command.status().with_context(|| program.clone())?;
    ensure!(status.success(), "{program} failed ({status})");
    Ok(())
}
