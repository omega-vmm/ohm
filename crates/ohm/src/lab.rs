//! A lab: a long-lived guest on Ubuntu with Kubernetes, booted from the
//! base disk, with the chip's server on the link of its root port rp0.
//! `ohm up` boots it, or finds it running, and makes the chip live in it:
//! the chip's guest files in `/opt/ohm/bin`, its driver loaded, its image
//! in the registry and its chart installed. It runs until `ohm down`.
//!
//! A lab's state is in the chip's `target/lab/`: its disk, a copy of the
//! base, and containerd's disk of images, which last from boot to boot until
//! `ohm lab reset`; its sockets, and the logs of its console, its server and
//! its supervisor. The supervisor is ohm itself, `ohm lab serve`, in a
//! session of its own: it starts the server, omega-vmm and the bridge to
//! the registry, and once the guest powers off, stops the server and leaves.

use crate::agent::Agent;
use crate::base::{self, Base};
use crate::image::Kubernetes;
use crate::project::{self, Project};
use crate::ui;
use crate::vm::Guest;
use anyhow::{Context, Result, bail, ensure};
use ohm_build::{Chip, Kit};
use ohm_toolchain::Component;
use std::ffi::OsString;
use std::fs;
use std::io::{self, IsTerminal, Read, Seek, SeekFrom, Write};
use std::net::{Shutdown, TcpStream};
use std::os::unix::net::UnixListener;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// How long a booting lab's agent and Kubernetes have to come up.
const BOOT: Duration = Duration::from_mins(3);

/// How long a chart's pods have to be ready.
const INSTALL: u32 = 120;

/// How long a lab has to power off before it is killed.
const POWEROFF: Duration = Duration::from_mins(1);

/// The guest's directory of the chip's guest files, in each command's
/// `PATH`.
const BIN: &str = "/opt/ohm/bin";

/// The chip's lab, in `target/lab/`.
pub(crate) struct Lab {
    dir: PathBuf,
}

impl Lab {
    pub(crate) fn of(chip: &Chip) -> Self {
        Self {
            dir: chip.out().join("lab"),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn agent(&self) -> Agent {
        Agent::new(&self.path("vsock"))
    }

    /// The supervisor's process, if it is running.
    fn supervisor(&self) -> Option<libc::pid_t> {
        let pid = fs::read_to_string(self.path("pid"))
            .ok()?
            .trim()
            .parse()
            .ok()?;
        // SAFETY: kill with no signal only checks that the process is there.
        (unsafe { libc::kill(pid, 0) } == 0).then_some(pid)
    }

    /// The running lab's agent.
    fn running(&self) -> Result<Agent> {
        ensure!(
            self.supervisor().is_some(),
            "no lab is running: `ohm up` starts one"
        );
        Ok(self.agent())
    }

    /// The last lines of the lab's logs, for an error.
    fn tail(&self) -> String {
        let mut tail = Vec::new();
        for name in ["lab.log", "server.log", "console.log"] {
            let text = fs::read_to_string(self.path(name)).unwrap_or_default();
            let lines: Vec<_> = text.lines().collect();
            if !lines.is_empty() {
                tail.push(format!("{name}:"));
                tail.extend(
                    lines[lines.len().saturating_sub(15)..]
                        .iter()
                        .map(|l| (*l).to_owned()),
                );
            }
        }
        tail.join("\n")
    }
}

/// `ohm up`: boots the chip's lab unless it is running, and makes the chip
/// live in it.
pub(crate) fn up(kit: &Kit, project: &Project, server_args: &[OsString]) -> Result<()> {
    let manifest = &project.chip.manifest;
    ensure!(
        manifest.link.is_empty(),
        "a lab holds one chip on one link, and {} has more",
        project.name()
    );
    let start = Instant::now();
    let lab = Lab::of(&project.chip);
    project::install(kit, &[Component::Ubuntu])?;
    let guest = Guest::prepare(kit, project, true)?;
    let program = project.server(kit)?;
    fs::create_dir_all(&lab.dir)?;
    let kubernetes = Kubernetes::prepare(
        kit,
        &project.chip,
        project.chip.dockerfile().as_deref(),
        &project.out,
        &lab.path("images.ext4"),
    )?;
    let base = base::ensure(kit)?;
    let agent = lab.agent();
    if lab.supervisor().is_none() {
        boot(
            project,
            &lab,
            &base,
            &guest,
            &program,
            &kubernetes,
            server_args,
        )?;
        let deadline = Instant::now() + BOOT;
        while !agent.answers() {
            if lab.supervisor().is_none() || Instant::now() > deadline {
                bail!("the lab did not come up:\n{}", lab.tail());
            }
            thread::sleep(Duration::from_millis(200));
        }
    }
    for file in &guest.files {
        let name = file.file_name().context("a guest file's name")?;
        let path = format!("{BIN}/{}", name.to_string_lossy());
        agent.put(&path, 0o755, &fs::read(file)?)?;
    }
    if let Some(driver) = &guest.driver {
        ui::status("Loading", &format!("driver {}", driver.name));
        agent.load(&driver.name, &fs::read(driver.module())?)?;
    }
    ui::status("Waiting", "for the lab's pods");
    let deadline = Instant::now() + BOOT;
    while !ready(&agent)? {
        ensure!(
            Instant::now() < deadline,
            "Kubernetes did not come up:\n{}",
            agent
                .run("kubectl get pods --all-namespaces")
                .unwrap_or_default()
        );
        thread::sleep(Duration::from_millis(250));
    }
    // Those the last power-off ended, which their controllers replaced.
    agent.run(
        "kubectl delete pods --all-namespaces --field-selector status.phase=Succeeded; \
         kubectl delete pods --all-namespaces --field-selector status.phase=Failed",
    )?;
    if let Some(chart) = &kubernetes.chart {
        let release = chart.file_stem().context("a chart's name")?;
        let release = release.to_string_lossy();
        ui::status("Installing", &format!("chart {release}"));
        let path = format!("/var/lib/ohm/{release}.tgz");
        agent.put(&path, 0o644, &fs::read(chart)?)?;
        agent.run(&format!(
            "helm upgrade --install {release} {path} --wait --timeout {INSTALL}s > /dev/null || \
             {{ kubectl get pods --all-namespaces --output wide; \
             kubectl get events --all-namespaces --field-selector type=Warning; \
             for pod in $(kubectl get pods --output name); do \
             kubectl logs $pod --all-containers --prefix --tail 20; done; false; }}"
        ))?;
    }
    ui::status(
        "Ready",
        &format!("{}'s lab in {}", project.name(), ui::since(start)),
    );
    Ok(())
}

/// Whether Kubernetes in the lab has come up since the lab booted: each of
/// its pods is Ready, as of this boot, its DNS server's among them, or has
/// ended. The pods' state outlasts a boot, so a pod Ready since before it
/// has yet to start again. A pod that has ended runs no more: its
/// controller, if it has one, starts another, as for those the last
/// power-off ended.
fn ready(agent: &Agent) -> Result<bool> {
    let Ok(out) = agent.run(
        "date --utc --date @$(( $(date +%s) - $(cut -d. -f1 /proc/uptime) )) +%FT%TZ; \
         kubectl get pods --all-namespaces --output json 2> /dev/null",
    ) else {
        return Ok(false);
    };
    let (boot, pods) = out.split_once('\n').context("the lab's time of boot")?;
    let pods: serde_json::Value = serde_json::from_str(pods)?;
    let pods = pods["items"].as_array().context("the lab's pods")?;
    let done = |pod: &serde_json::Value| {
        matches!(
            pod["status"]["phase"].as_str(),
            Some("Succeeded" | "Failed")
        )
    };
    let up = |pod: &serde_json::Value| {
        let conditions = pod["status"]["conditions"].as_array();
        conditions.into_iter().flatten().any(|c| {
            c["type"] == "Ready"
                && c["status"] == "True"
                && c["lastTransitionTime"].as_str().is_some_and(|t| t >= boot)
        })
    };
    let dns = pods
        .iter()
        .any(|p| p["metadata"]["labels"]["k8s-app"] == "kube-dns" && up(p));
    Ok(dns && pods.iter().all(|p| done(p) || up(p)))
}

/// Starts `lab`'s supervisor, `ohm lab serve`, in a session of its own, on
/// a new disk of `base`'s unless it has one.
fn boot(
    project: &Project,
    lab: &Lab,
    base: &Base,
    guest: &Guest,
    program: &Path,
    kubernetes: &Kubernetes,
    server_args: &[OsString],
) -> Result<()> {
    let disk = lab.path("disk.raw");
    if !disk.exists() {
        ui::status("Copying", "the base disk");
        base::copy_disk(&base.disk, &disk)?;
    }
    let ohm = lab.path("ohm");
    drop(fs::remove_dir_all(&ohm));
    fs::create_dir_all(&ohm)?;
    fs::copy(&guest.program, ohm.join("ohm-guest"))?;
    base::iso9660(&ohm, "OHM", &lab.path("ohm.iso"))?;
    ui::status("Booting", &format!("{}'s lab", project.name()));
    let mut supervisor = Command::new(std::env::current_exe()?);
    supervisor
        .arg("-C")
        .arg(&project.chip.dir)
        .args([
            "lab",
            "serve",
            "--registry",
            &kubernetes.registry,
            "--server",
        ])
        .arg(program)
        .arg("--")
        .args(server_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(lab.path("lab.log"))?);
    let new_session = || {
        // SAFETY: setsid takes no pointers, and is async-signal-safe.
        if unsafe { libc::setsid() } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    // SAFETY: what runs after the fork, `new_session`, only calls setsid.
    unsafe { supervisor.pre_exec(new_session) };
    let supervisor = supervisor.spawn().context("ohm lab serve")?;
    fs::write(lab.path("pid"), supervisor.id().to_string())?;
    Ok(())
}

/// `ohm lab serve`: the lab's supervisor. Starts `program`, the chip's
/// server, and omega-vmm, joins the guest's connections to the registry
/// at `registry`, and once the guest powers off, stops the server.
pub(crate) fn serve(
    kit: &Kit,
    project: &Project,
    program: &Path,
    registry: &str,
    args: &[OsString],
) -> Result<()> {
    let lab = Lab::of(&project.chip);
    let base = base::ensure(kit)?;
    let omega_vmm = kit.toolchain.omega_vmm()?;
    let link = lab.path("link.sock");
    let vsock = lab.path("vsock");
    let api = lab.path("api.sock");
    for socket in [&link, &vsock, &api] {
        drop(fs::remove_file(socket));
    }
    let mut server = Kill(
        Command::new(program)
            .arg("--pcie-link")
            .arg(format!("unix:{}", link.display()))
            .args(args)
            .stdin(Stdio::null())
            .stderr(fs::File::create(lab.path("server.log"))?)
            .spawn()
            .with_context(|| program.display().to_string())?,
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !link.exists() {
        ensure!(
            server.0.try_wait()?.is_none() && Instant::now() < deadline,
            "the server's link did not listen"
        );
        thread::sleep(Duration::from_millis(10));
    }
    join_registry(&vsock, registry)?;
    let status = Command::new(omega_vmm.join("target/release/omega-vmm"))
        .arg("--kernel")
        .arg(&base.kernel)
        .arg("--initramfs")
        .arg(&base.initrd)
        .args(["--cmdline", base::CMDLINE, "--cpus", "4", "--memory", "4G"])
        .args(["--iommu", project.iommu(), "--root-port", "id=rp0,iommu=on"])
        .arg("--pcie-link")
        .arg(format!("addr=unix:{},bus=rp0", link.display()))
        .args(["--root-port", "id=rp1", "--root-port", "id=rp2"])
        .args(["--root-port", "id=rp3", "--disk"])
        .arg(format!("path={},bus=rp1", lab.path("disk.raw").display()))
        .arg("--disk")
        .arg(format!(
            "path={},readonly=on,bus=rp2",
            lab.path("ohm.iso").display()
        ))
        .arg("--disk")
        .arg(format!(
            "path={},bus=rp3",
            lab.path("images.ext4").display()
        ))
        .arg("--api-socket")
        .arg(&api)
        .arg("--vsock")
        .arg(format!("cid=3,socket={}", vsock.display()))
        .stdin(Stdio::null())
        .stdout(fs::File::create(lab.path("console.log"))?)
        .status()
        .context("omega-vmm")?;
    drop(server);
    let mut registry = vsock.as_os_str().to_owned();
    registry.push(format!("_{}", ohm_toolchain::REGISTRY_PORT));
    for path in [link, vsock, api, registry.into(), lab.path("pid")] {
        drop(fs::remove_file(path));
    }
    ensure!(status.success(), "omega-vmm: {status}");
    Ok(())
}

/// A child process, killed when dropped.
struct Kill(Child);

impl Drop for Kill {
    fn drop(&mut self) {
        drop(self.0.kill());
        drop(self.0.wait());
    }
}

/// Joins each connection the guest makes to its vsock's port
/// `REGISTRY_PORT`, which omega-vmm makes to `<vsock>_<port>`, to the
/// registry at `addr`, as `ohm-guest registry` asks.
fn join_registry(vsock: &Path, addr: &str) -> Result<()> {
    let mut path = vsock.as_os_str().to_owned();
    path.push(format!("_{}", ohm_toolchain::REGISTRY_PORT));
    drop(fs::remove_file(&path));
    let listener = UnixListener::bind(&path).context("the registry's vsock port")?;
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

/// `ohm down`: powers the lab off, and kills it if it does not.
pub(crate) fn down(chip: &Chip) -> Result<()> {
    let lab = Lab::of(chip);
    let Some(pid) = lab.supervisor() else {
        ui::status("Stopped", "no lab was running");
        return Ok(());
    };
    ui::status("Stopping", &format!("{}'s lab", chip.name));
    // The agent goes with the guest, before it can answer.
    drop(
        lab.agent()
            .exec("systemctl poweroff", None, &mut io::sink()),
    );
    let deadline = Instant::now() + POWEROFF;
    while lab.supervisor().is_some() {
        if Instant::now() > deadline {
            // SAFETY: kill takes no pointers; the supervisor leads its
            // session's process group, which holds omega-vmm and the server.
            unsafe { libc::kill(-pid, libc::SIGKILL) };
            drop(fs::remove_file(lab.path("pid")));
            bail!("the lab did not power off: it was killed");
        }
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// `ohm lab reset`: stops the lab, and throws away its disks.
pub(crate) fn reset(chip: &Chip) -> Result<()> {
    down(chip)?;
    let lab = Lab::of(chip);
    if lab.dir.exists() {
        fs::remove_dir_all(&lab.dir)?;
    }
    Ok(())
}

/// `ohm exec`: runs `command` in the running lab, as root, its input this
/// process's unless that is a terminal.
pub(crate) fn exec(chip: &Chip, command: &str) -> Result<ExitCode> {
    let agent = Lab::of(chip).running()?;
    let input: Option<Box<dyn Read + Send>> = if io::stdin().is_terminal() {
        None
    } else {
        Some(Box::new(io::stdin()))
    };
    let status = agent.exec(command, input, &mut io::stdout())?;
    Ok(ExitCode::from(u8::try_from(status).unwrap_or(1)))
}

/// `ohm kubectl`: kubectl in the running lab, with `args`.
pub(crate) fn kubectl(chip: &Chip, args: &[String]) -> Result<ExitCode> {
    let words: Vec<String> = args.iter().map(|a| quote(a)).collect();
    exec(chip, &format!("kubectl {}", words.join(" ")))
}

/// `ohm logs`: the logs of `pod`, or with none named the lab's console;
/// as they are written, if `follow`.
pub(crate) fn logs(chip: &Chip, pod: Option<&str>, follow: bool) -> Result<ExitCode> {
    let lab = Lab::of(chip);
    if let Some(pod) = pod {
        let follow = if follow { " --follow" } else { "" };
        return exec(
            chip,
            &format!(
                "kubectl logs {} --all-containers --prefix{follow}",
                quote(pod)
            ),
        );
    }
    let path = lab.path("console.log");
    let mut console = fs::File::open(&path).with_context(|| path.display().to_string())?;
    let mut out = io::stdout();
    io::copy(&mut console, &mut out)?;
    while follow && lab.supervisor().is_some() {
        thread::sleep(Duration::from_millis(200));
        let at = console.stream_position()?;
        if fs::metadata(&path)?.len() < at {
            console.seek(SeekFrom::Start(0))?;
        }
        io::copy(&mut console, &mut out)?;
        out.flush()?;
    }
    Ok(ExitCode::SUCCESS)
}

/// `word`, quoted for the shell unless it needs no quotes.
fn quote(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./=:,@%+".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}
