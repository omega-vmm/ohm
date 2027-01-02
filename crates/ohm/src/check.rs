//! A chip's checks, in three layers: `sim`, its Rust tests against the
//! simulated root complex; then each `[check.NAME]` in the lab; then each
//! on the host, against the lab's forwards. A layer runs only if the one
//! before it passed.
//!
//! Each check's output goes to `target/test/NAME/output.log` as well; a
//! check that fails leaves beside it what there is to know of the lab: its
//! console and servers' logs, its pods, their logs, the cluster's warnings
//! and the kernel's.

use crate::agent::Agent;
use crate::lab::{Lab, quote};
use crate::project::{self, Project};
use anyhow::{Result, anyhow, ensure};
use ohm_build::{CheckTable, Kit, Param};
use ohm_toolchain::Component;
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// How long a check has, unless its table says.
const TIMEOUT: u64 = 300;

/// The name of the layer of Rust tests, and of their check.
pub(crate) const SIM: &str = "sim";

/// What the command of a link but link 0 says once link 0's may start, and
/// what it is then told once that is done.
const READY: &str = "step ready";
const DONE: &str = "done";

/// How a check went.
#[derive(Debug)]
pub(crate) struct Outcome {
    pub(crate) passed: bool,
    /// What it said: how many things passed, and the first that did not.
    pub(crate) note: String,
}

/// Where check `name`'s output and evidence go.
pub(crate) fn dir(project: &Project, name: &str) -> PathBuf {
    project.out.join("test").join(name)
}

/// Runs the chip's Rust tests, with `args` for their harness, their output
/// to `out`.
pub(crate) fn sim(
    kit: &Kit,
    project: &Project,
    args: &[String],
    out: &mut dyn Write,
) -> Result<Outcome> {
    project::install(kit, &[Component::Cad, Component::Rdl])?;
    let mut cargo = project.cargo(kit, &["test", "--quiet"]);
    cargo.arg("--").args(args);
    let mut log = log(project, SIM)?;
    let mut tee = Tee(out, &mut log, Vec::new());
    let status = run(&mut cargo, &mut tee)?;
    Ok(outcome(status == 0, false, &tee.said()))
}

/// Runs `check`, `name`, in the lab whose agent is `agent`, or on the host,
/// its output to `out`; and if it fails, keeps the evidence of `lab`.
pub(crate) fn lab(
    project: &Project,
    lab: &Lab,
    agent: &Agent,
    name: &str,
    check: &CheckTable,
    out: &mut dyn Write,
) -> Result<Outcome> {
    let timeout = check.timeout.unwrap_or(TIMEOUT);
    let limited = |run: &str| {
        let run = with_params(run, &project.chip.manifest.params);
        // In the shell's place, for `timeout` leaves the group of a shell
        // that waits for it, which is what ends with this process.
        format!(
            "exec timeout --kill-after=10 {timeout} sh -c {}",
            quote(&run)
        )
    };
    let mut log = log(project, name)?;
    let mut tee = Tee(out, &mut log, Vec::new());
    let links = Links::start(lab, &check.links, &limited)?;
    let status = match links.ready(Duration::from_secs(timeout)) {
        Err(e) => {
            writeln!(tee, "FAIL: {e:#}")?;
            1
        }
        Ok(()) if check.host => {
            let mut sh = Command::new("sh");
            sh.args(["-c", &limited(&check.run)])
                .current_dir(&project.chip.dir);
            run(&mut sh, &mut tee)?
        }
        Ok(()) => agent.exec(&limited(&check.run), None, &mut tee)?,
    };
    let mut passed = status == 0;
    for (link, status, said) in links.finish()? {
        for line in String::from_utf8_lossy(&said).lines() {
            writeln!(tee, "{link}: {line}")?;
        }
        passed &= status == 0;
    }
    let outcome = outcome(passed, status == 124, &tee.said());
    if !outcome.passed {
        evidence(project, lab, agent, name);
    }
    Ok(outcome)
}

/// The log of check `name`'s output, new.
fn log(project: &Project, name: &str) -> Result<fs::File> {
    let dir = dir(project, name);
    fs::create_dir_all(&dir)?;
    Ok(fs::File::create(dir.join("output.log"))?)
}

/// The commands of a check's `links`, each on its link's guest.
struct Links {
    links: Vec<Link>,
    /// The name of each link whose command has said `step ready`.
    ready: Receiver<String>,
}

impl Links {
    /// Starts each command of `links`, `limited`, on its guest of `lab`.
    fn start(
        lab: &Lab,
        links: &BTreeMap<String, String>,
        limited: &dyn Fn(&str) -> String,
    ) -> Result<Self> {
        let (send, ready) = mpsc::channel();
        let mut started = Vec::new();
        for (link, run) in links {
            let agent = lab.guest(link)?.agent();
            let (input, done) = io::pipe()?;
            let command = limited(run);
            let mut said = Said {
                said: Vec::new(),
                ready: Some((send.clone(), link.clone())),
            };
            let thread = thread::spawn(move || {
                let status = agent.exec(&command, Some(Box::new(input)), &mut said)?;
                Ok((status, said.said))
            });
            started.push((link.clone(), done, thread));
        }
        Ok(Self {
            links: started,
            ready,
        })
    }

    /// Waits until each command has said `step ready`, for up to `timeout`.
    fn ready(&self, timeout: Duration) -> Result<()> {
        let deadline = Instant::now() + timeout;
        let mut waiting: Vec<&str> = self.links.iter().map(|(l, ..)| l.as_str()).collect();
        while !waiting.is_empty() {
            if let Ok(link) = self.ready.recv_timeout(Duration::from_millis(100)) {
                waiting.retain(|l| *l != link);
                continue;
            }
            for (link, _, thread) in &self.links {
                ensure!(
                    !(waiting.contains(&link.as_str()) && thread.is_finished()),
                    "{link}'s command ended before it was ready"
                );
            }
            ensure!(
                Instant::now() < deadline,
                "{} were not ready",
                waiting.join(", ")
            );
        }
        Ok(())
    }

    /// Tells each command `done`, and returns how each went: its link, its
    /// status and what it said.
    fn finish(self) -> Result<Vec<(String, i32, Vec<u8>)>> {
        let mut finished = Vec::new();
        for (link, mut done, thread) in self.links {
            // A command that has ended reads no more.
            drop(writeln!(done, "{DONE}"));
            drop(done);
            let (status, said) = thread.join().map_err(|_| anyhow!("{link}'s check"))??;
            finished.push((link, status, said));
        }
        Ok(finished)
    }
}

/// A link's command: its link, where `done` is told, and its thread, which
/// returns its status and what it said.
type Link = (String, io::PipeWriter, JoinHandle<Result<(i32, Vec<u8>)>>);

/// What a link's command says, which sends its link's name to `ready` once
/// it says `step ready`.
struct Said {
    said: Vec<u8>,
    ready: Option<(Sender<String>, String)>,
}

impl Write for Said {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.said.extend_from_slice(buf);
        let said = String::from_utf8_lossy(&self.said);
        if said.lines().any(|l| unprefixed(l) == READY)
            && let Some((send, link)) = self.ready.take()
        {
            drop(send.send(link));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// `run`, with each `{NAME}` of a parameter of the chip's the parameter's
/// value, quoted for the shell.
fn with_params(run: &str, params: &BTreeMap<String, Param>) -> String {
    params.iter().fold(run.to_owned(), |run, (name, value)| {
        let value = match value {
            Param::Int(v) => v.to_string(),
            Param::Str(s) => quote(s),
        };
        run.replace(&format!("{{{name}}}"), &value)
    })
}

/// Runs `command` on the host, its output to `out`; returns its status,
/// 124 if it timed out.
fn run(command: &mut Command, out: &mut dyn Write) -> Result<i32> {
    let (reader, writer) = io::pipe()?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer)
        .spawn()?;
    // The command keeps what it was given, the pipe's writers among them,
    // until it is given others.
    command.stdout(Stdio::null()).stderr(Stdio::null());
    io::copy(&mut &reader, out)?;
    Ok(child.wait()?.code().unwrap_or(1))
}

/// `line`, without the names of what says it, as `ecpf: e2e: ` of
/// `ecpf: e2e: ok ...`.
fn unprefixed(line: &str) -> &str {
    let mut line = line.trim_start();
    while let Some((by, rest)) = line.split_once(": ")
        && !by.contains(' ')
        && !by.starts_with("FAIL")
    {
        line = rest.trim_start();
    }
    line
}

fn outcome(passed: bool, timed_out: bool, said: &str) -> Outcome {
    let lines = || said.lines().map(unprefixed);
    let oks = lines().filter(|l| l.starts_with("ok ")).count();
    let fail = lines().find(|l| l.starts_with("FAIL")).map(str::to_owned);
    let note = match (passed, fail) {
        (true, _) if oks > 0 => format!("{oks} ok"),
        (true, _) => "passed".to_owned(),
        (false, _) if timed_out => "timed out".to_owned(),
        (false, Some(fail)) => fail,
        (false, None) => {
            let last = said.lines().rev().find(|l| !l.trim().is_empty());
            last.unwrap_or("failed").trim().to_owned()
        }
    };
    Outcome { passed, note }
}

/// Keeps what there is to know of the lab beside check `name`'s output.
fn evidence(project: &Project, lab: &Lab, agent: &Agent, name: &str) {
    let dir = dir(project, name);
    drop(fs::copy(lab.path("console.log"), dir.join("console.log")));
    for log in lab.server_logs() {
        if let Some(name) = log.file_name() {
            drop(fs::copy(&log, dir.join(name)));
        }
    }
    for (file, command) in [
        (
            "pods.txt",
            "kubectl get pods --all-namespaces --output wide",
        ),
        (
            "events.txt",
            "kubectl get events --all-namespaces --field-selector type=Warning",
        ),
        (
            "logs.txt",
            "for pod in $(kubectl get pods --all-namespaces --output \
             jsonpath='{range .items[*]}{.metadata.namespace}/{.metadata.name} {end}'); do \
             kubectl logs --namespace ${pod%/*} ${pod#*/} --all-containers --prefix --tail 200; done",
        ),
        ("dmesg.txt", "dmesg"),
    ] {
        let mut out = Vec::new();
        drop(agent.exec(command, None, &mut out));
        drop(fs::write(dir.join(file), out));
    }
}

/// Writes to the first two, and keeps what it wrote.
struct Tee<'a>(&'a mut dyn Write, &'a mut fs::File, Vec<u8>);

impl Tee<'_> {
    fn said(&self) -> String {
        String::from_utf8_lossy(&self.2).into_owned()
    }
}

impl Write for Tee<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write_all(buf)?;
        self.0.flush()?;
        self.1.write_all(buf)?;
        self.2.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::with_params;
    use ohm_build::Param;
    use std::collections::BTreeMap;

    #[test]
    fn params_are_given_quoted() {
        let params = BTreeMap::from([
            ("MODEL".to_owned(), Param::Str("omega nvme0".to_owned())),
            ("SECTORS".to_owned(), Param::Int(2048)),
        ]);
        assert_eq!(
            with_params("nvme --model {MODEL} --sectors {SECTORS} {OTHER}", &params),
            "nvme --model 'omega nvme0' --sectors 2048 {OTHER}"
        );
    }
}
