//! `ohm`: designs, tests and runs a chip, in this checkout or out of it. A
//! chip is named, given by its directory, or the one the current directory
//! is in.

mod glue;
mod new;

use anyhow::{Context, Result, bail, ensure};
use chip_build::{Chip, Fetch, Kit, Os, Sources, Tool};
use clap::{Args, Parser, ValueEnum};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};

/// What `../omega-vmm/tools/tap-pair.sh` makes.
const TAP: &str = "omega-tap0";

#[derive(Parser)]
#[command(
    name = "ohm",
    about = "Design, test and run PCI Express devices",
    version
)]
enum Cmd {
    /// A new chip at PATH, which builds and passes its test
    New { path: PathBuf },
    /// Boot a guest with the chip on root port rp0, and give its shell;
    /// Ctrl-A x quits. A chip of more links has a guest on each, booted
    /// first, its console in target/ohm/CHIP/LINK-console.log
    Dev {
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
    /// Run the chip's tests, on a simulated root complex
    Test {
        #[command(flatten)]
        chip: Which,
        /// For `cargo test`, such as a test's name
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Lint the chip, then build it for a target
    Build {
        #[command(flatten)]
        chip: Which,
        #[arg(long, value_enum, default_value_t = Target::Sim)]
        target: Target,
    },
    /// Boot a guest and run its check of the chip, its [chip]'s e2e; and on
    /// each other link, first, a guest that runs the link's
    Preview {
        #[command(flatten)]
        chip: Which,
        #[command(flatten)]
        server: Server,
        /// The chip's server to test, such as a release build, rather than
        /// one built now
        #[arg(long, value_name = "PROGRAM")]
        bin: Option<PathBuf>,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Target {
    /// Its server, the chip Verilated, on a PCIe link: Verilator -Wall,
    /// then clippy
    Sim,
    /// Generic gates: fails on latches or RTL that does not synthesize
    Synth,
    /// HTML documentation of its registers
    Docs,
    /// A static release binary of its server, built in Docker:
    /// build/dist/omega-CHIP-x86_64-linux
    Dist,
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
    match run(Cmd::parse()) {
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
        Cmd::New { path } => new::chip(&path),
        Cmd::Dev {
            chip,
            server,
            trace,
            args,
        } => boot(&kit, &Ctx::new(&kit, &chip)?, &server, trace, &args),
        Cmd::Test { chip, args } => test(&kit, &Ctx::new(&kit, &chip)?, &args),
        Cmd::Build { chip, target } => {
            let ctx = Ctx::new(&kit, &chip)?;
            match target {
                Target::Sim => build(&kit, &ctx),
                Target::Synth => synth(&kit, &ctx),
                Target::Docs => docs(&kit, &ctx),
                Target::Dist => dist(&kit, &ctx),
            }
        }
        Cmd::Preview { chip, server, bin } => e2e(&kit, &Ctx::new(&kit, &chip)?, &server, bin),
    }
}

/// A chip, and where what is built of it goes.
struct Ctx {
    chip: Chip,
    /// Its crate's manifest, in `.ohm/`.
    manifest: PathBuf,
    /// Cargo's target directory: the kit's, unless `CARGO_TARGET_DIR`.
    target: PathBuf,
    /// `target/ohm/<chip>`.
    out: PathBuf,
}

impl Ctx {
    fn new(kit: &Kit, which: &Which) -> Result<Self> {
        let dir = find(kit, which.name.as_deref())?;
        let chip = Chip::open(&dir)?;
        // Fetches its git dependencies, which its build takes from the cache.
        let packages = chip.packages(kit, Fetch::online())?;
        packages.lock().write(&chip.lock_path())?;
        let manifest = glue::write(kit, &chip)?;
        let target = std::env::var_os("CARGO_TARGET_DIR")
            .map_or_else(|| kit.root.join("target"), PathBuf::from);
        let out = target.join("ohm").join(&chip.name);
        std::fs::create_dir_all(&out).with_context(|| out.display().to_string())?;
        Ok(Self {
            chip,
            manifest,
            target,
            out,
        })
    }

    /// `cargo <args>` on the chip's crate.
    fn cargo(&self, kit: &Kit, args: &[&str]) -> Command {
        let mut cargo = Command::new(cargo_bin());
        cargo
            .args(args)
            .arg("--manifest-path")
            .arg(&self.manifest)
            .env("CARGO_TARGET_DIR", &self.target)
            .current_dir(&kit.root);
        cargo
    }

    /// Generates the chip's RTL, and its design's sources.
    fn sources(&self, kit: &Kit) -> Result<Sources> {
        let generated = self.chip.generate(kit, &self.out)?;
        Ok(self.chip.design(kit, &generated)?.sources()?)
    }

    /// Builds the chip's server, for release.
    fn server(&self, kit: &Kit) -> Result<PathBuf> {
        status(&mut self.cargo(kit, &["build", "--release"]))?;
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

fn cargo_bin() -> PathBuf {
    std::env::var_os("CARGO").map_or_else(|| "cargo".into(), PathBuf::from)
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
    let program = ctx.server(kit)?;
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
        None => ctx.server(kit)?,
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

fn test(kit: &Kit, ctx: &Ctx, args: &[String]) -> Result<()> {
    make(kit, &["fetch-cad", "venv"])?;
    status(ctx.cargo(kit, &["test"]).arg("--").args(args))
}

/// Lints the chip's RTL and Rust, and builds its server.
fn build(kit: &Kit, ctx: &Ctx) -> Result<()> {
    lint(kit, ctx)?;
    status(
        ctx.cargo(kit, &["clippy", "--all-targets"])
            .args(["--", "-D", "warnings"]),
    )?;
    let server = ctx.server(kit)?;
    eprintln!("{}", server.display());
    Ok(())
}

/// Builds the chip's server in Docker, on Alpine, so that it is static.
fn dist(kit: &Kit, ctx: &Ctx) -> Result<()> {
    let checkout = kit.root.parent().context("the kit is in a checkout")?;
    let chip = (ctx.manifest.strip_prefix(checkout))
        .context("--target dist builds a chip of this checkout")?;
    let output = |command: &mut Command| -> Result<String> {
        let out = command.stderr(Stdio::inherit()).output()?;
        ensure!(out.status.success(), "{command:?} failed ({})", out.status);
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let version = match std::env::var("VERSION") {
        Ok(version) => version,
        Err(_) => output(
            Command::new("git")
                .arg("-C")
                .arg(&kit.root)
                .args(["describe", "--tags", "--always", "--dirty"]),
        )?,
    };
    let user = format!(
        "{}:{}",
        output(Command::new("id").arg("-u"))?,
        output(Command::new("id").arg("-g"))?
    );
    status(
        Command::new("docker")
            .args(["build", "-q", "-t", "omega-dist", "-f"])
            .arg(kit.root.join("tools/dist/Dockerfile"))
            .arg(&kit.root)
            .stdout(Stdio::null()),
    )?;
    let dist = kit.root.join("build/dist");
    std::fs::create_dir_all(dist.join("venv"))?;
    let name = &ctx.chip.name;
    // The whole checkout, for the crates of ../omega-vmm the chips use.
    status(
        Command::new("docker")
            .args(["run", "--rm", "--user", &user, "-v"])
            .arg(format!("{}:/src", checkout.display()))
            .args(["-w", "/src/ohm", "-v"])
            .arg(format!("{}:/src/ohm/.venv", dist.join("venv").display()))
            .args([
                "-e",
                "HOME=/tmp",
                "-e",
                "CARGO_HOME=/src/ohm/build/dist/cargo",
                "-e",
                "CARGO_TARGET_DIR=/src/ohm/build/dist/target",
                "-e",
                "UV_CACHE_DIR=/src/ohm/build/dist/uv-cache",
                "-e",
                "UV_PYTHON_DOWNLOADS=never",
                "-e",
            ])
            .arg(format!("OMEGA_VERSION={version}"))
            .args([
                "omega-dist",
                "sh",
                "-c",
                "uv sync --locked --quiet \\
                 && cargo build --release --manifest-path \"/src/$1\" \\
                 && strip -o \"build/dist/omega-$2-x86_64-linux\" \"build/dist/target/release/$2\"",
                "sh",
            ])
            .arg(chip)
            .arg(name),
    )?;
    eprintln!("build/dist/omega-{name}-x86_64-linux ({version})");
    Ok(())
}
