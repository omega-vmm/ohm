//! `ohm-e2e TEST`: boots guests for an end-to-end test of chips under
//! omega-vmm, each running a check, and exits with its status. Logs go to
//! target/e2e/TEST/.

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use e2e_protocol::Line;
use e2e_protocol::echo;
use e2e_protocol::step::{
    DONE, INJECT_ERRORS, KILL_SW1_1, PLUG_RP1, PLUG_SW0_1, PLUG_SW1_1, READY, UNPLUG_RP1,
    UNPLUG_SW0_1,
};
use e2e_runner::{Image, Run, free_port, run_ok};
use ohm_toolchain::Toolchain;
use std::fs;
use std::io;
use std::net::{Shutdown, TcpListener, TcpStream, UdpSocket};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::OnceLock;
use std::thread;

const TOP: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const MUSL: &str = "x86_64-unknown-linux-musl";
/// The seconds a chip's chart has to come up in its guest, before the
/// guest shows its pods, their warnings and their logs.
const INSTALL: u32 = 75;

#[derive(Parser, Debug)]
struct Args {
    /// A kernel module for the guests to load, as a chip's driver.
    #[arg(long = "module", value_name = "KO", global = true)]
    modules: Vec<PathBuf>,
    /// A file for the guests' `PATH`, as one of a chip's `guest/`.
    #[arg(long = "file", value_name = "FILE", global = true)]
    files: Vec<PathBuf>,
    #[command(subcommand)]
    test: Test,
}

#[derive(Subcommand, Debug)]
enum Test {
    /// A chip on a PCI Express link from root port rp0, behind an IOMMU:
    /// SERVER, its program and arguments, which listens where each
    /// `--pcie-link` says, and CHECK, the guest's command that checks it.
    /// `ohm e2e` runs this.
    ///
    /// A chip of more links has a guest on each, which boots first and asks
    /// for step `ready` before link 0's boots; once link 0's is done, each
    /// is told `done` on its console, finishes its checks and exits.
    Chip {
        /// intel for a chip with Address Translation Services, which
        /// virtio-iommu lacks.
        #[arg(long, value_parser = ["intel", "virtio"], default_value = "virtio")]
        iommu: String,
        #[arg(long)]
        check: String,
        /// The name and check of each link but link 0, in order.
        #[arg(long = "link", value_name = "NAME=CHECK", value_parser = link)]
        links: Vec<(String, String)>,
        /// A link whose guest is Ubuntu's cloud image, with the out-of-tree
        /// drivers, `e2e-guest`, `ohm-guest` and the files of `--file` on
        /// its seed disk: `host` for link 0's.
        #[arg(long, value_name = "NAME")]
        ubuntu: Vec<String>,
        /// Echo what comes to the machine's bridge of taps, for a chip with
        /// an Ethernet port.
        #[arg(long)]
        echo: bool,
        /// Kubernetes in link 0's guest on Ubuntu, with the images of the
        /// registry at HOST:PORT, over vsock.
        #[arg(long, value_name = "HOST:PORT", requires = "images")]
        registry: Option<String>,
        /// The disk k3s keeps its images on, from run to run.
        #[arg(long, value_name = "DISK", requires = "registry")]
        images: Option<PathBuf>,
        /// A Helm chart, NAME.tgz, installed as release NAME before the
        /// check.
        #[arg(long, value_name = "CHART", requires = "registry")]
        chart: Option<PathBuf>,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        server: Vec<String>,
    },
    /// SR-IOV and hot-plug on accel0 chips behind switches, on PCI Express
    /// links over Unix sockets and TCP, behind VT-d.
    Fabric,
    /// Two nvme0 chips under a switch, each moving data between its
    /// namespace and the other's Controller Memory Buffer: peer to peer
    /// through the switch; then behind VT-d, with ATS, where ACS redirects
    /// them through the Root Complex.
    P2p,
}

/// The modules of `--module`.
static MODULES: OnceLock<Vec<PathBuf>> = OnceLock::new();

/// The files of `--file`.
static FILES: OnceLock<Vec<PathBuf>> = OnceLock::new();

fn main() -> ExitCode {
    let args = Args::parse();
    MODULES.get_or_init(|| args.modules);
    FILES.get_or_init(|| args.files);
    let status = match args.test {
        Test::Chip {
            iommu,
            check,
            links,
            ubuntu,
            echo,
            registry,
            images,
            chart,
            server,
        } => (if echo { serve_echo() } else { Ok(()) }).and_then(|()| {
            let kubernetes = registry.as_deref().zip(images.as_deref());
            let kubernetes = kubernetes.map(|(registry, images)| Kubernetes {
                registry,
                images,
                chart: chart.as_deref(),
            });
            chip(
                &iommu,
                &check,
                &links,
                &ubuntu,
                kubernetes.as_ref(),
                &server,
            )
        }),
        Test::Fabric => fabric(),
        Test::P2p => p2p(),
    };
    match status {
        Ok(status) => ExitCode::from(status),
        Err(e) => {
            eprintln!("ohm-e2e: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn top() -> &'static Path {
    Path::new(TOP)
}

fn toolchain() -> Result<Toolchain> {
    Ok(Toolchain::load(top())?)
}

/// The omega-vmm the kit's toolchain builds.
fn omega_vmm() -> Result<PathBuf> {
    Ok(toolchain()?.omega_vmm()?)
}

/// omega-vmm's guest image, with the chips' overlay over it: `ohm-guest`,
/// the modules of `--module` and the files of `--file`.
fn run(name: &str) -> Result<Run> {
    let omega_vmm = omega_vmm()?;
    let build = omega_vmm.join("build");
    let out = top().join("target/e2e").join(name);
    let overlay = out.join("chips.cpio");
    ohm_toolchain::overlay(&overlay, &ohm_guest(), modules(), files())?;
    let image = Image {
        vmm: omega_vmm.join("target/release/omega-vmm"),
        kernel: build.join("vmlinuz"),
        initramfs: vec![build.join("guest.cpio"), overlay],
        cloudimg: build.join("cloudimg"),
    };
    Run::new(image, &out)
}

fn modules() -> &'static [PathBuf] {
    MODULES.get().map_or(&[], Vec::as_slice)
}

fn files() -> &'static [PathBuf] {
    FILES.get().map_or(&[], Vec::as_slice)
}

fn ohm_guest() -> PathBuf {
    top().join(format!("target/{MUSL}/release/ohm-guest"))
}

fn link(arg: &str) -> Result<(String, String), &'static str> {
    let (name, check) = arg.split_once('=').ok_or("NAME=CHECK")?;
    Ok((name.to_owned(), check.to_owned()))
}

/// Echoes what comes to `echo::ADDR`, from threads of its own.
fn serve_echo() -> Result<()> {
    let bound = || {
        format!(
            "{}, on the bridge of omega-vmm's tools/tap-pair.sh",
            echo::ADDR
        )
    };
    let socket = UdpSocket::bind(echo::ADDR).with_context(bound)?;
    let listener = TcpListener::bind(echo::ADDR).with_context(bound)?;
    thread::spawn(move || -> io::Result<()> {
        let mut buf = [0; 1500];
        loop {
            let (n, from) = socket.recv_from(&mut buf)?;
            socket.send_to(&buf[..n], from)?;
        }
    });
    thread::spawn(move || -> io::Result<()> {
        for stream in listener.incoming() {
            let stream = stream?;
            stream.set_nodelay(true)?;
            io::copy(&mut &stream, &mut &stream)?;
        }
        Ok(())
    });
    Ok(())
}

/// Kubernetes in link 0's guest on Ubuntu.
struct Kubernetes<'a> {
    /// The registry on the host, `HOST:PORT`.
    registry: &'a str,
    /// The disk k3s keeps its images on.
    images: &'a Path,
    /// The chart installed before the check.
    chart: Option<&'a Path>,
}

fn chip(
    iommu: &str,
    check: &str,
    links: &[(String, String)],
    ubuntu: &[String],
    kubernetes: Option<&Kubernetes<'_>>,
    server: &[String],
) -> Result<u8> {
    let program = Path::new(&server[0]);
    let name = program.file_name().context("a server program")?;
    let mut run = run(&name.to_string_lossy())?;
    let names = std::iter::once("sim").chain(links.iter().map(|(n, _)| n.as_str()));
    let addrs =
        (names.map(|n| Ok(format!("unix:{}", run.socket(n)?)))).collect::<Result<Vec<_>>>()?;
    let mut args = Vec::new();
    for addr in &addrs {
        args.extend(["--pcie-link", addr]);
    }
    args.extend(server[1..].iter().map(String::as_str));
    run.server(program, "sim", &args)?;
    let boot = |run: &Run, name: &str, console: Option<&str>, check: &str, addr: &str| {
        let link = format!("addr={addr},bus=rp0");
        let args = [
            "--iommu",
            iommu,
            "--root-port",
            "id=rp0,iommu=on",
            "--pcie-link",
            &link,
        ];
        if ubuntu.iter().any(|u| u == name) {
            let kubernetes = kubernetes.filter(|_| name == "host");
            let mut files = guest_files(kubernetes.is_some())?;
            let mut install = String::new();
            if let Some(chart) = kubernetes.and_then(|k| k.chart) {
                let release = chart.file_stem().context("a chart's name")?;
                let release = release.to_string_lossy();
                install = format!(
                    "helm install {release} /run/e2e/{release}.tgz --wait --timeout {INSTALL}s \
                     > /dev/null || {{ kubectl get pods --all-namespaces --output wide; \
                     kubectl get events --all-namespaces --field-selector type=Warning; \
                     for pod in $(kubectl get pods --output name); do \
                     kubectl logs $pod --all-containers --prefix --tail 20; done; false; }} &&\n"
                );
                files.push(chart.to_path_buf());
            }
            let script = format!("{install}{check}\necho \"e2e: exit $?\"");
            let config = ohm_toolchain::cloud_config(&script, kubernetes.is_some());
            let mut vmm = run.ubuntu(name, &config, &files)?;
            vmm.args(args);
            if let Some(Kubernetes {
                registry, images, ..
            }) = kubernetes
            {
                let vsock = run.socket("vsock")?;
                join_registry(&vsock, registry)?;
                vmm.arg("--vsock").arg(format!("cid=3,socket={vsock}"));
                vmm.args(["--root-port", "id=rp3", "--disk"])
                    .arg(format!("path={},bus=rp3", images.display()));
            }
            run.start_as(console, vmm)
        } else {
            run.boot_as(console, check, &args)
        }
    };
    let mut others = Vec::new();
    for ((name, check), addr) in links.iter().zip(&addrs[1..]) {
        let mut vm = boot(&run, name, Some(name), check, addr)?;
        if !vm.step(Some(READY)) {
            ensure!(vm.wait()? != 0, "{name}'s guest exited before step {READY}");
            return Ok(1);
        }
        others.push(vm);
    }
    let mut status = boot(&run, "host", None, check, &addrs[0])?.wait()?;
    for ((name, _), vm) in links.iter().zip(&mut others) {
        if vm.child.try_wait()?.is_some() {
            println!(
                "{}",
                Line::Fail(format_args!("{name}'s guest stopped first"))
            );
            return Ok(1);
        }
        vm.tell(DONE)?;
        let other = vm.wait()?;
        if status == 0 {
            status = other;
        }
    }
    Ok(status)
}

/// The guests' checks, the modules of `--module`, the files of `--file`,
/// and the packages the toolchain gives the cloud image.
fn guest_files(kubernetes: bool) -> Result<Vec<PathBuf>> {
    let mut seed = vec![
        omega_vmm()?.join(format!("target/{MUSL}/release/e2e-guest")),
        ohm_guest(),
    ];
    if kubernetes {
        seed.push(toolchain()?.k3s());
        seed.push(toolchain()?.helm());
    }
    for deb in fs::read_dir(toolchain()?.debs())? {
        seed.push(deb?.path());
    }
    seed.extend(modules().iter().cloned());
    seed.extend(files().iter().cloned());
    Ok(seed)
}

/// Joins each connection the guest makes to its vsock's port
/// `REGISTRY_PORT`, which omega-vmm makes to `<vsock>_<port>`, to the
/// registry at `addr`, as `ohm-guest registry` asks.
fn join_registry(vsock: &str, addr: &str) -> Result<()> {
    let path = format!("{vsock}_{}", ohm_toolchain::REGISTRY_PORT);
    let listener = UnixListener::bind(&path).with_context(|| path.clone())?;
    let addr = addr.to_owned();
    thread::spawn(move || {
        for guest in listener.incoming().flatten() {
            let Ok(registry) = TcpStream::connect(&addr) else {
                continue;
            };
            thread::spawn(move || {
                // Once either way ends, so does the other.
                let close = || {
                    drop(guest.shutdown(Shutdown::Both));
                    drop(registry.shutdown(Shutdown::Both));
                };
                thread::scope(|s| {
                    s.spawn(|| {
                        drop(io::copy(&mut &guest, &mut &registry));
                        close();
                    });
                    drop(io::copy(&mut &registry, &mut &guest));
                    close();
                });
            });
        }
    });
    Ok(())
}

/// The hierarchy `ohm-guest fabric` describes, hot-plugging at each step it
/// asks for.
fn fabric() -> Result<u8> {
    let mut run = run("fabric")?;
    let accel0 = top().join("target/release/accel0");
    let mut unix = |name| -> Result<String> {
        let addr = format!("unix:{}", run.socket(name)?);
        run.server(&accel0, name, &["--pcie-link", &addr])?;
        Ok(addr)
    };
    let (sw0_0, hot0, hot1) = (unix("sw0.0")?, unix("hot0")?, unix("hot1")?);
    let hot2 = format!("tcp:127.0.0.1:{}", free_port()?);
    run.server(&accel0, "hot2", &["--pcie-link", &hot2])?;
    let api = run.tmp.join("vmm.sock");
    let api = api.to_str().context("a UTF-8 path")?;
    let mut vm = run.boot(
        "ohm-guest fabric",
        &[
            "--api-socket",
            api,
            "--iommu",
            "intel",
            "--root-port",
            "id=rp0,iommu=on",
            "--switch",
            "id=sw0,bus=rp0,ports=2",
            "--pcie-link",
            &format!("addr={sw0_0},bus=sw0.0"),
            "--root-port",
            "id=rp1,iommu=on",
        ],
    )?;
    let steps = [
        (
            INJECT_ERRORS,
            vec![
                "inject-error rp0 receiver-error".to_owned(),
                "inject-error sw0.0 bad-tlp".to_owned(),
            ],
        ),
        (
            PLUG_SW0_1,
            vec![format!("plug sw0.1 --pcie-link addr={hot0}")],
        ),
        (UNPLUG_SW0_1, vec!["unplug sw0.1".to_owned()]),
        (
            PLUG_RP1,
            vec![format!(
                "plug rp1 --switch id=sw1,ports=2 --pcie-link addr={hot1},bus=sw1.0"
            )],
        ),
        (
            PLUG_SW1_1,
            vec![format!("plug sw1.1 --pcie-link addr={hot2}")],
        ),
        // The runner kills hot2's server.
        (KILL_SW1_1, Vec::new()),
        // The guest checks the unplug, then powers off.
        (
            UNPLUG_RP1,
            vec!["ports".to_owned(), "unplug --no-wait rp1".to_owned()],
        ),
    ];
    for (step, commands) in steps {
        if !vm.step(Some(step)) {
            break;
        }
        if step == KILL_SW1_1 {
            run.kill("hot2")?;
        }
        for command in commands {
            run_ok(
                Command::new(omega_vmm()?.join("target/release/omega-remote"))
                    .args(["--api-socket", api])
                    .args(command.split(' ')),
            )?;
        }
    }
    vm.wait()
}

fn p2p() -> Result<u8> {
    let nvme0 = top().join("target/release/nvme0");
    for iommu in [None, Some("intel")] {
        let mut run = run(if iommu.is_some() { "p2p-vt-d" } else { "p2p" })?;
        let root_port = if iommu.is_some() {
            "id=rp0,iommu=on"
        } else {
            "id=rp0"
        };
        let mut args = vec![
            "--root-port".to_owned(),
            root_port.to_owned(),
            "--switch".to_owned(),
            "id=sw0,bus=rp0,ports=2".to_owned(),
        ];
        for port in 0..2 {
            let name = format!("nvme{port}");
            let addr = format!("unix:{}", run.socket(&name)?);
            let serial = format!("+serial={:04}", port + 1);
            run.server(&nvme0, &name, &["--pcie-link", &addr, &serial])?;
            args.extend([
                "--pcie-link".to_owned(),
                format!("addr={addr},bus=sw0.{port}"),
            ]);
        }
        if let Some(iommu) = iommu {
            args.extend(["--iommu".to_owned(), iommu.to_owned()]);
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let test = if iommu.is_some() {
            "ohm-guest p2p --ats"
        } else {
            "ohm-guest p2p"
        };
        let status = run.boot(test, &args)?.wait()?;
        if status != 0 {
            return Ok(status);
        }
    }
    Ok(0)
}
