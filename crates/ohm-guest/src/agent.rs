//! `ohm-guest agent`: ohm's agent in a guest, on its vsock port `PORT`,
//! in `ohm dev`'s guest and in a lab. Each connection asks one thing, in its
//! first line.
//!
//! - `load NAME LEN`, then the LEN bytes of module NAME: loads it in place
//!   of the one loaded, unless that one is the same.
//! - `unplug [VENDOR:DEVICE]`: removes the devices of each hot-plug slot,
//!   or of each that holds a function of those IDs, 4 hex digits each,
//!   while they can
//!   still answer, before their cards are swapped. A driver may not let go
//!   of a device that is gone: virtio's waits on it.
//! - `put MODE LEN PATH`, then the LEN bytes of the file: writes it at
//!   PATH, with permissions MODE, in octal, and the directories it needs.
//! - `exec LEN`, then the LEN bytes of a shell command: runs it as root,
//!   with `kubectl` and `helm` in reach. The rest of the connection is its
//!   input; its output and errors come back in frames, each its length in 4
//!   bytes, big-endian, and its bytes, then a frame of none and its exit
//!   status in 4 bytes, 128 and the signal's number if a signal killed it.
//!
//! - `forward ADDR:PORT`: connects to ADDR's TCP port PORT, then joins the
//!   rest of the connection to it, each way.
//!
//! All but `exec` get a line back: `ok`, or why they could not.

use anyhow::{Context, Result, anyhow, ensure};
use e2e_guest::vsock;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;

/// The guest's port of ohm's agent.
const PORT: u32 = 5000;

/// The `PATH` of an `exec`'s command: the system's; `/opt/ohm/bin`, where
/// ohm puts a chip's guest files; and `/run/ohm`, ohm's own programs.
const PATH: &str =
    "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/opt/ohm/bin:/run/ohm";

/// k3s's kubeconfig, for `kubectl` and `helm`.
const KUBECONFIG: &str = "/etc/rancher/k3s/k3s.yaml";

pub(crate) fn run() -> Result<()> {
    let listener = vsock::listen(PORT).context("listening on vsock")?;
    loop {
        let stream = vsock::accept(&listener)?;
        thread::spawn(move || serve(&stream));
    }
}

fn serve(stream: &File) {
    let mut reader = BufReader::new(stream);
    let mut request = String::new();
    if reader.read_line(&mut request).is_err() {
        return;
    }
    let words: Vec<&str> = request.split_whitespace().collect();
    let reply = match words[..] {
        ["exec", len] => match len.parse() {
            Ok(len) => match exec(reader, stream, len) {
                Ok(()) => return,
                Err(e) => Err(e),
            },
            Err(_) => Err(anyhow!("no length {len:?}")),
        },
        ["load", name, len] => len
            .parse()
            .context("LEN")
            .and_then(|len| load(&mut reader, name, len)),
        ["put", mode, len, path] => u32::from_str_radix(mode, 8)
            .context("MODE")
            .and_then(|mode| Ok((mode, len.parse().context("LEN")?)))
            .and_then(|(mode, len)| put(&mut reader, path, mode, len)),
        ["forward", addr] => match TcpStream::connect(addr) {
            Ok(tcp) => {
                drop(writeln!(&*stream, "ok"));
                crate::registry::join(&tcp, stream);
                return;
            }
            Err(e) => Err(anyhow!("{addr}: {e}")),
        },
        ["unplug"] => unplug(None),
        ["unplug", ids] => match ids.split_once(':') {
            Some((vendor, device)) => unplug(Some((vendor, device))),
            None => Err(anyhow!("no IDs {ids:?}: VENDOR:DEVICE")),
        },
        _ => Err(anyhow!("no request {:?}", request.trim_end())),
    };
    let reply = reply.map_or_else(|e| format!("{e:#}"), |()| "ok".to_owned());
    drop(writeln!(&*stream, "{}", reply.replace('\n', "; ")));
}

/// Reads the next `len` bytes of `reader`, all of them.
fn read_exact(reader: &mut impl Read, len: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(len).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 == len, "{} bytes of {len}", bytes.len());
    Ok(bytes)
}

/// Runs the shell command, the next `len` bytes of `reader`, as the module
/// says, and answers on `stream`.
fn exec(mut reader: BufReader<&File>, stream: &File, len: u64) -> Result<()> {
    let command = String::from_utf8(read_exact(&mut reader, len)?)?;
    let (output, writer) = std::io::pipe()?;
    let mut child = Command::new("/bin/sh")
        .args(["-c", &command])
        .env("PATH", PATH)
        .env("KUBECONFIG", KUBECONFIG)
        .env("HOME", "/root")
        .current_dir("/root")
        .stdin(Stdio::piped())
        .stdout(writer.try_clone()?)
        .stderr(writer)
        .spawn()?;
    let mut input = child.stdin.take().context("the command's input")?;
    let buffered = reader.buffer().to_vec();
    let mut rest = stream.try_clone()?;
    // The command's input ends when the connection's does, or with it. Not
    // io::copy, whose splice from the vsock would hold the pipe's lock while
    // it waits, so that the command could not close its end and exit.
    thread::spawn(move || {
        let mut buf = vec![0; 1 << 16];
        let mut chunk = buffered;
        while input.write_all(&chunk).is_ok() {
            match rest.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => chunk = buf[..n].to_vec(),
            }
        }
    });
    let mut output = output;
    let mut buf = vec![0; 1 << 16];
    let mut out = stream;
    loop {
        let n = output.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&u32::try_from(n)?.to_be_bytes())?;
        out.write_all(&buf[..n])?;
    }
    let status = child.wait()?;
    let code = status
        .code()
        .or_else(|| status.signal().map(|s| 128 + s))
        .unwrap_or(1);
    out.write_all(&0_u32.to_be_bytes())?;
    out.write_all(&code.to_be_bytes())?;
    Ok(())
}

/// Writes the next `len` bytes of `reader` to `path`, with permissions
/// `mode`.
fn put(reader: &mut impl Read, path: &str, mode: u32, len: u64) -> Result<()> {
    let path = Path::new(path);
    ensure!(path.is_absolute(), "{} is not absolute", path.display());
    let bytes = read_exact(reader, len)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, bytes).with_context(|| path.display().to_string())?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    Ok(())
}

/// Loads module `name`, the next `len` bytes of `reader`.
fn load(reader: &mut impl Read, name: &str, len: u64) -> Result<()> {
    ensure!(
        !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "no module {name:?}"
    );
    let module = read_exact(reader, len).with_context(|| name.to_owned())?;
    std::fs::create_dir_all("/tmp")?;
    let path = format!("/tmp/{name}.ko");
    let loaded = Path::new("/sys/module").join(name).exists();
    if loaded && std::fs::read(&path).is_ok_and(|have| have == module) {
        return Ok(());
    }
    std::fs::write(&path, &module)?;
    if loaded {
        checked(Command::new("rmmod").arg(name))?;
    }
    checked(Command::new("insmod").arg(&path))
}

/// Removes the functions of each hot-plug slot, the last first.
fn unplug(ids: Option<(&str, &str)>) -> Result<()> {
    // As sysfs has them: 0x1234.
    let has = |function: &Path, file: &str, id: &str| {
        std::fs::read_to_string(function.join(file)).is_ok_and(|v| v.trim() == format!("0x{id}"))
    };
    for slot in std::fs::read_dir("/sys/bus/pci/slots")? {
        let Ok(address) = std::fs::read_to_string(slot?.path().join("address")) else {
            continue;
        };
        let prefix = format!("{}.", address.trim_end());
        let mut functions: Vec<_> = (std::fs::read_dir("/sys/bus/pci/devices")?)
            .filter_map(|d| d.ok().map(|d| d.path()))
            .filter(|d| {
                d.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(&prefix))
            })
            .collect();
        let wanted = ids.is_none_or(|(vendor, device)| {
            (functions.iter()).any(|f| has(f, "vendor", vendor) && has(f, "device", device))
        });
        if !wanted {
            continue;
        }
        functions.sort();
        for function in functions.iter().rev() {
            let remove = function.join("remove");
            if remove.exists() {
                std::fs::write(&remove, "1").with_context(|| remove.display().to_string())?;
            }
        }
    }
    Ok(())
}

fn checked(command: &mut Command) -> Result<()> {
    let out = command.output()?;
    ensure!(
        out.status.success(),
        "{:?}: {}",
        command,
        String::from_utf8_lossy(&out.stderr).trim_end()
    );
    Ok(())
}
