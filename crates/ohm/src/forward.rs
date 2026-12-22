//! Ports of the host's joined to the lab's, as `[lab] forward` and `ohm
//! forward` name them: each connection to one is a connection through the
//! lab's agent to what it names, a Service, a pod or a port of the lab's.
//! The lab needs no network for them, and nothing listens but on
//! 127.0.0.1.

use crate::agent::Agent;
use crate::lab::Lab;
use crate::ui;
use anyhow::{Context, Result, anyhow, bail};
use e2e_protocol::echo;
use ohm_build::Chip;
use std::fmt;
use std::io;
use std::net::{Shutdown, TcpListener, TcpStream, UdpSocket};
use std::os::unix::net::UnixStream;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// A port of the host's, and what it is joined to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Forward {
    port: u16,
    target: Target,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Target {
    /// A Service's port: by its cluster IP, which lasts as long as it does.
    Service {
        name: String,
        namespace: String,
        port: u16,
    },
    /// A pod's port: by its IP, which a pod started again changes.
    Pod {
        name: String,
        namespace: String,
        port: u16,
    },
    /// A port of the lab's own.
    Lab(u16),
}

impl FromStr for Forward {
    type Err = anyhow::Error;

    /// `PORT=svc/NAME[.NAMESPACE]:PORT`, `PORT=pod/NAME[.NAMESPACE]:PORT`
    /// or `PORT=PORT`.
    fn from_str(s: &str) -> Result<Self> {
        let what = || format!("{s}: not PORT=svc/NAME:PORT, PORT=pod/NAME:PORT or PORT=PORT");
        let (port, target) = s.split_once('=').with_context(what)?;
        let port = port.parse().with_context(what)?;
        let target = if let Some((kind, rest)) = target.split_once('/') {
            let (name, port) = rest.rsplit_once(':').with_context(what)?;
            let port = port.parse().with_context(what)?;
            let (name, namespace) = name.split_once('.').unwrap_or((name, "default"));
            let (name, namespace) = (name.to_owned(), namespace.to_owned());
            match kind {
                "svc" | "service" => Target::Service {
                    name,
                    namespace,
                    port,
                },
                "pod" => Target::Pod {
                    name,
                    namespace,
                    port,
                },
                _ => bail!(what()),
            }
        } else {
            Target::Lab(target.parse().with_context(what)?)
        };
        Ok(Self { port, target })
    }
}

impl fmt::Display for Forward {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "127.0.0.1:{} to ", self.port)?;
        match &self.target {
            Target::Service {
                name,
                namespace,
                port,
            } => write!(f, "svc/{name}.{namespace}:{port}"),
            Target::Pod {
                name,
                namespace,
                port,
            } => write!(f, "pod/{name}.{namespace}:{port}"),
            Target::Lab(port) => write!(f, "the lab's port {port}"),
        }
    }
}

impl Forward {
    /// The address in the lab the target has now.
    fn resolve(&self, agent: &Agent) -> Result<String> {
        let ip = |kind: &str, name: &str, namespace: &str, path: &str| {
            let ip = agent.run(&format!(
                "kubectl get {kind} --namespace {namespace} {name} --output jsonpath={{{path}}}"
            ))?;
            let ip = ip.trim();
            if ip.is_empty() {
                bail!("{kind} {name} has no IP");
            }
            Ok(ip.to_owned())
        };
        Ok(match &self.target {
            Target::Service {
                name,
                namespace,
                port,
            } => format!(
                "{}:{port}",
                ip("service", name, namespace, ".spec.clusterIP")?
            ),
            Target::Pod {
                name,
                namespace,
                port,
            } => format!("{}:{port}", ip("pod", name, namespace, ".status.podIP")?),
            Target::Lab(port) => format!("127.0.0.1:{port}"),
        })
    }
}

/// `ohm forward`: joins `forwards`' ports to the running lab, until this
/// process is interrupted or the lab stops.
pub(crate) fn run(chip: &Chip, forwards: &[String]) -> Result<()> {
    let forwards = (forwards.iter())
        .map(|f| f.parse())
        .collect::<Result<Vec<Forward>>>()?;
    let lab = Lab::of(chip);
    start(&lab.running(crate::lab::HOST)?, &forwards)?;
    for forward in &forwards {
        ui::status("Forwarding", &forward.to_string());
    }
    while lab.is_running() {
        thread::sleep(Duration::from_secs(1));
    }
    bail!("the lab stopped")
}

/// Listens on each of `forwards`' ports, and joins each connection to its
/// target through `agent`, on threads of their own, while this process
/// runs.
pub(crate) fn start(agent: &Agent, forwards: &[Forward]) -> Result<()> {
    for forward in forwards {
        let listener = TcpListener::bind(("127.0.0.1", forward.port))
            .with_context(|| format!("forwarding port {}", forward.port))?;
        let (agent, forward) = (agent.clone(), forward.clone());
        // The target's address, until a connection to it fails.
        let resolved = Arc::new(Mutex::new(None));
        thread::spawn(move || {
            for host in listener.incoming().flatten() {
                let (agent, forward, resolved) =
                    (agent.clone(), forward.clone(), Arc::clone(&resolved));
                thread::spawn(move || {
                    if let Ok(lab) = connect(&agent, &forward, &resolved) {
                        join(&host, &lab);
                    }
                });
            }
        });
    }
    Ok(())
}

/// A connection to `forward`'s target, at the address it last had, or
/// again at the address it has now.
fn connect(
    agent: &Agent,
    forward: &Forward,
    resolved: &Mutex<Option<String>>,
) -> Result<UnixStream> {
    let last = resolved.lock().unwrap().clone();
    if let Some(addr) = last
        && let Ok(stream) = agent.forward(&addr)
    {
        return Ok(stream);
    }
    let addr = forward.resolve(agent)?;
    let stream = agent.forward(&addr).map_err(|e| anyhow!("{addr}: {e:#}"))?;
    *resolved.lock().unwrap() = Some(addr);
    Ok(stream)
}

/// Copies each way between `host` and `lab` until either way ends.
fn join(host: &TcpStream, lab: &UnixStream) {
    let close = || {
        drop(host.shutdown(Shutdown::Both));
        drop(lab.shutdown(Shutdown::Both));
    };
    thread::scope(|s| {
        s.spawn(|| {
            drop(io::copy(&mut &*host, &mut &*lab));
            close();
        });
        drop(io::copy(&mut &*lab, &mut &*host));
        close();
    });
}

/// Echoes what comes to `echo::ADDR`, the address on the bridge of
/// omega-vmm's `tools/tap-pair.sh` that a chip's Ethernet checks talk to,
/// from threads of its own; unless another process does.
pub(crate) fn echo() -> Result<()> {
    let bound = || {
        format!(
            "{}, on the bridge of omega-vmm's tools/tap-pair.sh",
            echo::ADDR
        )
    };
    let socket = match UdpSocket::bind(echo::ADDR) {
        Err(e) if e.kind() == io::ErrorKind::AddrInUse => return Ok(()),
        socket => socket.with_context(bound)?,
    };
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

#[cfg(test)]
mod tests {
    use super::{Forward, Target};

    #[test]
    fn forwards_parse() {
        let svc: Forward = "8080=svc/mnist:80".parse().unwrap();
        assert_eq!(svc.port, 8080);
        assert_eq!(
            svc.target,
            Target::Service {
                name: "mnist".to_owned(),
                namespace: "default".to_owned(),
                port: 80
            }
        );
        let pod: Forward = "9000=pod/p.kube-system:53".parse().unwrap();
        assert!(
            matches!(pod.target, Target::Pod { ref namespace, port: 53, .. } if namespace == "kube-system")
        );
        assert_eq!(
            "5000=5000".parse::<Forward>().unwrap().target,
            Target::Lab(5000)
        );
        assert!("8080=deploy/x:80".parse::<Forward>().is_err());
        assert!("8080".parse::<Forward>().is_err());
    }
}
