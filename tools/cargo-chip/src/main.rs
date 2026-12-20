//! `cargo chip`: designs, tests and runs a chip, in this checkout or out of
//! it. A chip is named, given by its directory, or the one the current
//! directory is in.

mod new;

use anyhow::{Context, Result, bail, ensure};
use chip_build::{Chip, Kit, Os, Sources, Tool};
use clap::{Args, Parser, Subcommand};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};

/// What `../omega-vmm/tools/tap-pair.sh` makes.
const TAP: &str = "omega-tap0";

#[derive(Parser)]
#[command(name = "cargo", bin_name = "cargo")]
enum Cargo {
    Chip {
        #[command(subcommand)]
        command: Cmd,
    },
}

#[derive(Subcommand)]
#[command(about = "Design, test and run a chip", version)]
enum Cmd {
    /// A new chip at PATH, which builds and passes its test: examples/NAME
    /// here, or out of this checkout, a package of its own that uses it
    New { path: PathBuf },
    /// Boot a guest with the chip on root port rp0, and give its shell;
    /// Ctrl-A x quits. A chip of more links has a guest on each, booted
    /// first, its console in target/chip/CHIP/LINK-console.log
    Run {
        #[command(flatten)]
        chip: Which,
        #[command(flatten)]
        server: Server,
        /// Record a VCD waveform of the chip
        #[arg(long)]
        trace: bool,
        /// For the chip's server, such as plusargs: +serial=0002
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Boot a guest and run its check of the chip, its [chip]'s e2e; and on
    /// each other link, first, a guest that runs the link's
    E2e {
        #[command(flatten)]
        chip: Which,
        #[command(flatten)]
        server: Server,
        /// The chip's server to test, such as a release build, rather than
        /// one built now
        #[arg(long, value_name = "PROGRAM")]
        bin: Option<PathBuf>,
    },
    /// Lint the RTL with Verilator -Wall
    Lint {
        #[command(flatten)]
        chip: Which,
    },
    /// Synthesize to generic gates; fail on latches or unsynthesizable RTL
    Synth {
        #[command(flatten)]
        chip: Which,
    },
    /// HTML documentation of the chip's registers
    Docs {
        #[command(flatten)]
        chip: Which,
    },
    /// Lint and synthesize the RTL, clippy and test the chip, and run its e2e
    Check {
        #[command(flatten)]
        chip: Which,
    },
}

#[derive(Args)]
struct Which {
    /// A chip of this checkout's examples/, or a chip's directory
    #[arg(value_name = "CHIP")]
    name: Option<String>,
}

#[derive(Args)]
struct Server {
    /// The tap a chip with an Ethernet port is connected to
    #[arg(long, default_value = TAP)]
    tap: String,
}

fn main() -> ExitCode {
    let Cargo::Chip { command } = Cargo::parse();
    match run(command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Cmd) -> Result<()> {
    let kit = Kit::here();
    match command {
        Cmd::New { path } => new::chip(&kit, &path),
        Cmd::Run {
            chip,
            server,
            trace,
            args,
        } => boot(&kit, &Ctx::new(&kit, &chip)?, &server, trace, &args),
        Cmd::E2e { chip, server, bin } => e2e(&kit, &Ctx::new(&kit, &chip)?, &server, bin),
        Cmd::Lint { chip } => lint(&kit, &Ctx::new(&kit, &chip)?),
        Cmd::Synth { chip } => synth(&kit, &Ctx::new(&kit, &chip)?),
        Cmd::Docs { chip } => docs(&kit, &Ctx::new(&kit, &chip)?),
        Cmd::Check { chip } => check(&kit, &Ctx::new(&kit, &chip)?),
    }
}

/// A chip, and where what is built of it goes.
struct Ctx {
    chip: Chip,
    /// Cargo's target directory.
    target: PathBuf,
    /// `target/chip/<chip>`.
    out: PathBuf,
}

impl Ctx {
    fn new(kit: &Kit, which: &Which) -> Result<Self> {
        let dir = find(kit, which.name.as_deref())?;
        let chip = Chip::open(&dir)?;
        let target = target_dir(&dir)?;
        let out = target.join("chip").join(&chip.name);
        std::fs::create_dir_all(&out).with_context(|| out.display().to_string())?;
        Ok(Self { chip, target, out })
    }

    fn manifest(&self) -> PathBuf {
        self.chip.dir.join("Cargo.toml")
    }

    /// Generates the chip's RTL, and its design's sources.
    fn sources(&self, kit: &Kit) -> Result<Sources> {
        let generated = self.chip.generate(kit, &self.out)?;
        Ok(self.chip.design(kit, &generated)?.sources()?)
    }

    /// Builds the chip's server, for release.
    fn server(&self) -> Result<PathBuf> {
        cargo(&["build", "--release", "--manifest-path"], &self.manifest())?;
        Ok(self.target.join("release").join(&self.chip.name))
    }

    /// The server's arguments for its Ethernet port, if it has one.
    fn tap<'a>(&self, server: &'a Server) -> Vec<&'a str> {
        if self.chip.manifest.ethernet {
            vec!["--tap", &server.tap]
        } else {
            Vec::new()
        }
    }

    /// The IOMMU in front of the chip: VT-d for one with Address
    /// Translation Services, which virtio-iommu lacks.
    fn iommu(&self) -> &'static str {
        let m = &self.chip.manifest;
        if m.pcie.ats || m.link.values().any(|l| l.pcie.ats) {
            "intel"
        } else {
            "virtio"
        }
    }

    /// The names of the chip's links, link 0's first.
    fn links(&self) -> Vec<&str> {
        let others = self.chip.manifest.link.keys().map(String::as_str);
        std::iter::once("host").chain(others).collect()
    }
}

/// The directory of chip `name`: one of `examples/`, a directory, or the one
/// the current directory is in.
fn find(kit: &Kit, name: Option<&str>) -> Result<PathBuf> {
    let is_chip = |d: &Path| Chip::open(d).is_ok();
    let Some(name) = name else {
        let cwd = std::env::current_dir()?;
        let dir = cwd.ancestors().find(|d| is_chip(d));
        return dir
            .map(Path::to_path_buf)
            .context("not in a chip's directory: name a chip");
    };
    let chips = kit.root.join("examples");
    for dir in [PathBuf::from(name), chips.join(name)] {
        if is_chip(&dir) {
            return Ok(dir.canonicalize()?);
        }
    }
    let mut names: Vec<_> = (std::fs::read_dir(&chips)?)
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|d| is_chip(d))
        .filter_map(|d| Some(d.file_name()?.to_string_lossy().into_owned()))
        .collect();
    names.sort();
    bail!("no chip {name}; chips: {}", names.join(", "))
}

fn target_dir(dir: &Path) -> Result<PathBuf> {
    #[derive(serde::Deserialize)]
    struct Metadata {
        target_directory: PathBuf,
    }
    let out = Command::new(cargo_bin())
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--manifest-path",
        ])
        .arg(dir.join("Cargo.toml"))
        .stderr(Stdio::inherit())
        .output()?;
    ensure!(out.status.success(), "cargo metadata failed");
    let metadata: Metadata = serde_json::from_slice(&out.stdout)?;
    Ok(metadata.target_directory)
}

fn cargo_bin() -> PathBuf {
    std::env::var_os("CARGO").map_or_else(|| "cargo".into(), PathBuf::from)
}

fn cargo(args: &[&str], manifest: &Path) -> Result<()> {
    status(Command::new(cargo_bin()).args(args).arg(manifest))
}

fn status(command: &mut Command) -> Result<()> {
    let program = command.get_program().to_string_lossy().into_owned();
    let status = command.status().with_context(|| program.clone())?;
    ensure!(status.success(), "{command:?} failed ({status})");
    Ok(())
}

/// Runs `make` targets of the kit, such as the tools its build takes.
fn make(kit: &Kit, targets: &[&str]) -> Result<()> {
    status(
        Command::new("make")
            .arg("-s")
            .arg("-C")
            .arg(&kit.root)
            .args(targets),
    )
}

/// Starts the chip's server with a `PCIe` link at each of `sockets`,
/// logging to `server.log`.
fn serve(ctx: &Ctx, program: &Path, sockets: &[PathBuf], args: &[&OsStr]) -> Result<Child> {
    let log = ctx.out.join("server.log");
    let mut server = Command::new(program);
    for socket in sockets {
        server
            .arg("--pcie-link")
            .arg(format!("unix:{}", socket.display()));
    }
    let child = server
        .args(args)
        .stdin(Stdio::null())
        .stderr(std::fs::File::create(&log)?)
        .spawn()
        .with_context(|| program.display().to_string())?;
    eprintln!("{} logging to {}", ctx.chip.name, log.display());
    Ok(child)
}

/// omega-vmm with its guest image, the chips' over it, and the chip's link
/// on `socket`.
fn vmm(kit: &Kit, ctx: &Ctx, socket: &Path) -> Command {
    let omega = kit.root.join("../omega-vmm");
    let build = omega.join("build");
    let mut vm = Command::new(omega.join("target/release/omega-vmm"));
    vm.arg("--kernel")
        .arg(build.join("vmlinuz"))
        .arg("--initramfs")
        .arg(build.join("guest.cpio"))
        .arg("--initramfs")
        .arg(kit.root.join("build/chips.cpio"))
        .args([
            "--iommu",
            ctx.iommu(),
            "--root-port",
            "id=rp0,iommu=on",
            "--pcie-link",
        ])
        .arg(format!("addr=unix:{},bus=rp0", socket.display()));
    vm
}

fn boot(kit: &Kit, ctx: &Ctx, server: &Server, trace: bool, args: &[String]) -> Result<()> {
    make(kit, &["fetch-cad", "venv", "vmm", "guest"])?;
    let program = ctx.server()?;
    let pid = std::process::id();
    let links = ctx.links();
    let sockets: Vec<_> = (links.iter())
        .map(|l| std::env::temp_dir().join(format!("{}-{l}-{pid}.sock", ctx.chip.name)))
        .collect();
    let trace = trace.then(|| ctx.out.join("trace.vcd"));
    let mut server_args: Vec<&OsStr> = ctx.tap(server).into_iter().map(OsStr::new).collect();
    if let Some(trace) = &trace {
        server_args.extend([OsStr::new("--trace"), trace.as_os_str()]);
    }
    server_args.extend(args.iter().map(OsStr::new));
    let mut children = vec![serve(ctx, &program, &sockets, &server_args)?];
    for (link, socket) in links.iter().zip(&sockets).skip(1) {
        let console = ctx.out.join(format!("{link}-console.log"));
        let mut vm = vmm(kit, ctx, socket);
        vm.arg("--serial")
            .arg(format!("file={}", console.display()))
            .stdin(Stdio::null());
        children.push(vm.spawn().context("omega-vmm")?);
        eprintln!("{link}'s guest: console in {}", console.display());
    }
    let vm = vmm(kit, ctx, &sockets[0]).status();
    for child in &mut children {
        drop(child.kill());
        drop(child.wait());
    }
    for socket in &sockets {
        drop(std::fs::remove_file(socket));
    }
    if let Some(trace) = trace {
        eprintln!("waveform: {}", trace.display());
    }
    ensure!(vm?.success(), "omega-vmm failed");
    Ok(())
}

fn e2e(kit: &Kit, ctx: &Ctx, server: &Server, bin: Option<PathBuf>) -> Result<()> {
    let Some(check) = &ctx.chip.manifest.e2e else {
        bail!(
            "{}: no e2e, the guest's check of the chip",
            ctx.chip.manifest_path().display()
        );
    };
    let mut runner = Command::new(kit.root.join("target/release/chip-e2e"));
    runner.args(["chip", "--iommu", ctx.iommu(), "--check", check]);
    for (name, link) in &ctx.chip.manifest.link {
        let Some(check) = &link.e2e else {
            bail!("link {name} has no e2e, the check of the guest on it");
        };
        runner.arg("--link").arg(format!("{name}={check}"));
        if link.os == Os::Ubuntu {
            runner.args(["--ubuntu", name]);
        }
    }
    if ctx.chip.manifest.ethernet {
        runner.arg("--echo");
    }
    let mut targets = vec!["fetch-cad", "venv", "vmm", "guest"];
    if ctx.chip.manifest.link.values().any(|l| l.os == Os::Ubuntu) {
        targets.push("fetch-ubuntu");
    }
    make(kit, &targets)?;
    let program = match bin {
        Some(bin) => bin,
        None => ctx.server()?,
    };
    status(runner.arg("--").arg(program).args(ctx.tap(server)))
}

fn lint(kit: &Kit, ctx: &Ctx) -> Result<()> {
    make(kit, &["fetch-cad", "venv"])?;
    let sources = ctx.sources(kit)?;
    status(
        Command::new(kit.tool(Tool::Verilator)?)
            .args(["--lint-only", "-Wall"])
            .args(verilator_args(&sources))
            .args(["--top-module", &ctx.chip.name]),
    )
}

fn verilator_args(sources: &Sources) -> Vec<String> {
    let configs = sources.configs.iter().map(|c| c.display().to_string());
    let include_dirs = (sources.include_dirs.iter()).map(|d| format!("+incdir+{}", d.display()));
    let files = sources.files.iter().map(|f| f.display().to_string());
    configs.chain(include_dirs).chain(files).collect()
}

/// Synthesizes the chip to generic gates with Yosys, and fails on code it
/// cannot synthesize, latches, or problems its `check` finds. RAMs marked
/// `(* ram_block *)` stay memories, as macros would.
fn synth(kit: &Kit, ctx: &Ctx) -> Result<()> {
    make(kit, &["fetch-cad", "venv"])?;
    let sources = ctx.sources(kit)?;
    let top = &ctx.chip.name;
    let (stat, ltp, log) = (
        ctx.out.join("synth-stat.json"),
        ctx.out.join("synth-ltp.txt"),
        ctx.out.join("synth.log"),
    );
    let includes = (sources.include_dirs.iter()).map(|d| format!("-I {}", d.display()));
    let files = sources.files.iter().map(|f| f.display().to_string());
    let read = std::iter::once(format!("read_slang --top {top}"))
        .chain(includes)
        .chain(files)
        .collect::<Vec<_>>()
        .join(" ");
    let script = [
        read,
        format!("synth -flatten -top {top} -run :fine"),
        "opt -fast -full".into(),
        "memory_map -attr !ram_block".into(),
        "opt -full".into(),
        "techmap".into(),
        "opt -fast".into(),
        "abc".into(),
        "opt -fast".into(),
        "hierarchy -check".into(),
        "check -assert".into(),
        "select -assert-none t:$_DLATCH*".into(),
        format!("tee -q -o {} stat -json", stat.display()),
        format!("tee -q -o {} ltp -noff", ltp.display()),
    ]
    .join("; ");
    let ok = Command::new(kit.tool(Tool::Yosys)?)
        .args(["-m", "slang", "-q", "-l"])
        .arg(&log)
        .args(["-p", &script])
        .status()?
        .success();
    ensure!(ok, "synthesis failed; full log: {}", log.display());

    let stat: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&stat)?)?;
    let module = &stat["modules"][format!("\\{top}")];
    let cells = module["num_cells_by_type"]
        .as_object()
        .context("no cells in Yosys's stat")?;
    let count = |cell: &serde_json::Value| cell.as_u64().unwrap_or(0);
    let flops: u64 = (cells.iter())
        .filter(|(c, _)| c.contains("DFF"))
        .map(|(_, n)| count(n))
        .sum();
    let rams = cells.get("$mem_v2").map_or(0, count);
    let ltp = std::fs::read_to_string(&ltp)?;
    let depth = (ltp.split("length=").nth(1))
        .and_then(|d| d.split(|c: char| !c.is_ascii_digit()).next())
        .context("no logic depth in Yosys's ltp")?;
    println!(
        "{top}: {} cells, {flops} flip-flops, {rams} RAMs, logic depth {depth}",
        count(&module["num_cells"])
    );
    Ok(())
}

fn docs(kit: &Kit, ctx: &Ctx) -> Result<()> {
    make(kit, &["venv"])?;
    let docs = ctx.out.join("docs");
    let rdl = ctx.chip.dir.join("regs.rdl");
    let args = [
        "html".as_ref(),
        rdl.as_os_str(),
        "-o".as_ref(),
        docs.as_os_str(),
    ];
    status(&mut kit.rdl(Tool::Peakrdl, args)?)?;
    eprintln!("{}", docs.join("index.html").display());
    Ok(())
}

fn check(kit: &Kit, ctx: &Ctx) -> Result<()> {
    lint(kit, ctx)?;
    synth(kit, ctx)?;
    status(
        Command::new(cargo_bin())
            .args(["clippy", "--all-targets", "--manifest-path"])
            .arg(ctx.manifest())
            .args(["--", "-D", "warnings"]),
    )?;
    make(kit, &["fetch-cad", "venv"])?;
    cargo(&["test", "--manifest-path"], &ctx.manifest())?;
    if ctx.chip.manifest.e2e.is_some() {
        e2e(kit, ctx, &Server { tap: TAP.into() }, None)?;
    }
    Ok(())
}
