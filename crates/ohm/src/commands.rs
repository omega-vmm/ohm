//! The commands on a chip: check, test, build, e2e, synth, docs and dist;
//! and `toolchain`.

use crate::image::Kubernetes;
use crate::project::{self, Project};
use crate::vm::Guest;
use crate::{status, ui};
use anyhow::{Context, Result, bail, ensure};
use clap::Subcommand;
use ohm_build::{Kit, Os, Sources, Tool};
use ohm_cache::run;
use ohm_toolchain::Component;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Instant;

/// Lints the chip's RTL with Verilator, if it has any, and its Rust with
/// Clippy.
pub(crate) fn check(kit: &Kit, project: &Project) -> Result<()> {
    project::install(kit, &[Component::Cad, Component::Rdl])?;
    let start = Instant::now();
    ui::status("Checking", project.name());
    if !project.chip.rust() {
        let sources = project.sources(kit)?;
        status(
            Command::new(kit.tool(Tool::Verilator)?)
                .args(["--lint-only", "-Wall", "--quiet-stats"])
                .args(verilator_args(&sources))
                .args(["--top-module", project.name()]),
        )?;
    }
    status(
        project
            .cargo(kit, &["clippy", "--quiet", "--all-targets"])
            .args(["--", "-D", "warnings"]),
    )?;
    ui::status(
        "Finished",
        &format!("{} has no warnings ({})", project.name(), ui::since(start)),
    );
    Ok(())
}

/// Runs the chip's tests, and those every chip passes.
pub(crate) fn test(kit: &Kit, project: &Project, args: &[String]) -> Result<()> {
    project::install(kit, &[Component::Cad, Component::Rdl])?;
    let start = Instant::now();
    ui::status("Testing", project.name());
    status(
        project
            .cargo(kit, &["test", "--quiet"])
            .arg("--")
            .args(args),
    )?;
    ui::status(
        "Finished",
        &format!("{}'s tests in {}", project.name(), ui::since(start)),
    );
    Ok(())
}

/// Builds the chip's server, and its driver.
pub(crate) fn build(kit: &Kit, project: &Project) -> Result<()> {
    project.server(kit)?;
    if project.chip.driver()?.is_some() {
        project::install(kit, &[Component::Vm])?;
        let driver = crate::driver::Driver::of(project, &kit.toolchain.omega_vmm()?)?
            .context("the chip's driver")?;
        let start = Instant::now();
        ui::status("Building", &format!("driver {}", driver.name));
        let module = driver.build(kit)?;
        ui::status(
            "Built",
            &format!("{} in {}", module.display(), ui::since(start)),
        );
    }
    Ok(())
}

/// Boots a guest and runs its check of the chip; and on each other link,
/// first, a guest that runs the link's.
pub(crate) fn e2e(kit: &Kit, project: &Project, tap: &str, bin: Option<PathBuf>) -> Result<()> {
    let manifest = &project.chip.manifest;
    let Some(check) = &manifest.e2e else {
        bail!(
            "{} has no e2e: add the guest's check of the chip to [chip]",
            project.chip.manifest_path().display()
        );
    };
    let ubuntu = manifest.os == Os::Ubuntu || manifest.link.values().any(|l| l.os == Os::Ubuntu);
    let guest = Guest::prepare(kit, project, ubuntu)?;
    let kubernetes = match project.chip.dockerfile() {
        Some(dockerfile) => {
            ensure!(
                manifest.os == Os::Ubuntu,
                "{} is for pods, which need os = \"ubuntu\" in [chip]",
                dockerfile.display()
            );
            let images = project.out.join("images.ext4");
            let chip = &project.chip;
            Some(Kubernetes::prepare(
                kit,
                chip,
                Some(&dockerfile),
                &project.out,
                &images,
            )?)
        }
        None => None,
    };
    project::build_kit(kit, &["ohm-e2e"], None)?;
    let mut runner = Command::new(project.target.join("release/ohm-e2e"));
    for module in guest.modules() {
        runner.arg("--module").arg(module);
    }
    for file in &guest.files {
        runner.arg("--file").arg(file);
    }
    runner.args([
        "chip",
        "--iommu",
        project.iommu(),
        "--check",
        &check.with(&manifest.params).to_string(),
    ]);
    if manifest.os == Os::Ubuntu {
        runner.args(["--ubuntu", "host"]);
    }
    if let Some(kubernetes) = &kubernetes {
        runner.args(["--registry", &kubernetes.registry, "--images"]);
        runner.arg(&kubernetes.images);
        if let Some(chart) = &kubernetes.chart {
            runner.arg("--chart").arg(chart);
        }
    }
    for (name, link) in &manifest.link {
        let Some(check) = &link.e2e else {
            bail!("link {name} has no e2e, the check of the guest on it");
        };
        let check = check.with(&manifest.params);
        runner.arg("--link").arg(format!("{name}={check}"));
        if link.os == Os::Ubuntu {
            runner.args(["--ubuntu", name]);
        }
    }
    if manifest.ethernet {
        runner.arg("--echo");
    }
    let program = match bin {
        Some(bin) => bin,
        None => project.server(kit)?,
    };
    let start = Instant::now();
    ui::status("Booting", &format!("a guest with {}", project.name()));
    status(runner.arg("--").arg(program).args(project.tap(tap)))?;
    ui::status(
        "Finished",
        &format!("{}'s e2e check in {}", project.name(), ui::since(start)),
    );
    Ok(())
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
pub(crate) fn synth(kit: &Kit, project: &Project) -> Result<()> {
    ensure!(
        !project.chip.rust(),
        "{} is written in Rust: it has no RTL to synthesize",
        project.name()
    );
    project::install(kit, &[Component::Cad, Component::Rdl])?;
    let began = Instant::now();
    ui::status("Synthesizing", project.name());
    let sources = project.sources(kit)?;
    let top = project.name();
    let out = project.out.join("synth");
    std::fs::create_dir_all(&out)?;
    let (stat, ltp, log) = (
        out.join("stat.json"),
        out.join("ltp.txt"),
        out.join("yosys.log"),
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
    ensure!(ok, "synthesis failed; its log is {}", log.display());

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
    ui::status(
        "Finished",
        &format!(
            "{top}: {} cells, {flops} flip-flops, {rams} RAMs, logic depth {depth} ({})",
            count(&module["num_cells"]),
            ui::since(began)
        ),
    );
    Ok(())
}

/// Writes HTML documentation of the chip's registers.
pub(crate) fn docs(kit: &Kit, project: &Project) -> Result<()> {
    project::install(kit, &[Component::Rdl])?;
    let docs = project.out.join("docs");
    let rdl = project.chip.dir.join("regs.rdl");
    let args = [
        "html".as_ref(),
        rdl.as_os_str(),
        "-o".as_ref(),
        docs.as_os_str(),
    ];
    status(&mut kit.rdl(Tool::Peakrdl, args)?)?;
    ui::status("Wrote", &docs.join("index.html").display().to_string());
    Ok(())
}

/// Builds the chip's server in Docker, on Alpine, so that it is static.
/// The kit and the chip are mounted where they are, so that the chip's
/// crate builds there as it does here.
pub(crate) fn dist(kit: &Kit, project: &Project) -> Result<()> {
    let version = match std::env::var("VERSION") {
        Ok(version) => version,
        Err(_) => run(Command::new("git")
            .arg("-C")
            .arg(&kit.root)
            .args(["describe", "--tags", "--always", "--dirty"]))?,
    };
    let user = format!(
        "{}:{}",
        run(Command::new("id").arg("-u"))?,
        run(Command::new("id").arg("-g"))?
    );
    let start = Instant::now();
    ui::status("Building", "the Alpine image");
    status(
        Command::new("docker")
            .args(["build", "-q", "-t", "ohm-dist", "-f"])
            .arg(kit.root.join("crates/ohm/Dockerfile"))
            .arg(&kit.root)
            .stdout(Stdio::null()),
    )?;
    let dist = kit.root.join("target/dist");
    let cache = dist.join("cache");
    let downloads = ohm_cache::dir().join("downloads");
    std::fs::create_dir_all(cache.join("downloads"))?;
    std::fs::create_dir_all(&downloads)?;
    let name = project.name();
    let binary = dist.join(format!("omega-{name}-x86_64-linux"));
    let mount = |dir: &std::path::Path| format!("{0}:{0}", dir.display());
    let env = |var: &str, value: &std::path::Path| format!("{var}={}", value.display());
    ui::status("Building", &format!("{name} {version}, static"));
    status(
        Command::new("docker")
            .args(["run", "--rm", "--user", &user])
            .args(["-v", &mount(&kit.root), "-v", &mount(&project.chip.dir)])
            .arg("-v")
            .arg(format!(
                "{}:{}",
                downloads.display(),
                cache.join("downloads").display()
            ))
            .arg("-w")
            .arg(&kit.root)
            .args(["-e", "HOME=/tmp"])
            .args(["-e", &env("CARGO_HOME", &dist.join("cargo"))])
            .args(["-e", &env("CARGO_TARGET_DIR", &dist.join("target"))])
            .args(["-e", &env("OHM_CACHE", &cache)])
            .args(["-e", &format!("OMEGA_VERSION={version}")])
            .args([
                "ohm-dist",
                "sh",
                "-c",
                "cargo run --release --quiet -p ohm -- toolchain install cad rdl \\
                 && cargo build --release --quiet --manifest-path \"$1\" \\
                 && strip -o \"$2\" \"$CARGO_TARGET_DIR/release/$3\"",
                "sh",
            ])
            .arg(&project.manifest)
            .arg(&binary)
            .arg(name),
    )?;
    ui::status(
        "Built",
        &format!("{} ({version}) in {}", binary.display(), ui::since(start)),
    );
    Ok(())
}

#[derive(Subcommand)]
pub(crate) enum Toolchain {
    /// Install components: cad (Verilator and Yosys), rdl (PeakRDL), vm
    /// (omega-vmm and its guest image) or ubuntu (Ubuntu's cloud image).
    /// With none, cad and rdl
    Install {
        #[arg(value_parser = component)]
        components: Vec<Component>,
    },
    /// List the components, and whether each is installed
    List,
    /// Print where a tool is: verilator, yosys, python, peakrdl or omega-vmm
    Which { tool: String },
}

pub(crate) fn toolchain(kit: &Kit, command: Toolchain) -> Result<()> {
    let toolchain = &kit.toolchain;
    match command {
        Toolchain::Install { mut components } => {
            if components.is_empty() {
                components = vec![Component::Cad, Component::Rdl];
            }
            components.sort();
            components.dedup();
            let start = Instant::now();
            project::install(kit, &components)?;
            let names: Vec<_> = components.iter().map(|c| c.name()).collect();
            ui::status(
                "Installed",
                &format!("{} in {}", names.join(", "), ui::since(start)),
            );
        }
        Toolchain::List => {
            for component in Component::ALL {
                let state = if toolchain.installed(component) {
                    "installed"
                } else {
                    "not installed"
                };
                println!("{:<8} {state}", component.name());
            }
        }
        Toolchain::Which { tool } => {
            if tool == "omega-vmm" {
                println!("{}", toolchain.omega_vmm()?.display());
                return Ok(());
            }
            let Some(&tool) = Tool::ALL.iter().find(|t| t.name() == tool) else {
                bail!("no tool {tool}: verilator, yosys, python, peakrdl or omega-vmm");
            };
            println!("{}", toolchain.find(tool)?.display());
        }
    }
    Ok(())
}

fn component(name: &str) -> Result<Component, String> {
    (Component::ALL.into_iter())
        .find(|c| c.name() == name)
        .ok_or_else(|| format!("no component {name}: cad, rdl, vm or ubuntu"))
}
