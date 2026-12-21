//! `chip-guest dev`: `ohm dev`'s agent in the guest, on its vsock port
//! `PORT`. Each connection asks one thing, in its first line, and gets a
//! line back: `ok`, or why it could not.
//!
//! - `load NAME LEN`, then the LEN bytes of module NAME: loads it in place
//!   of the one loaded.
//! - `unplug`: removes the devices of each hot-plug slot, while they can
//!   still answer, before their cards are swapped. A driver may not let go
//!   of a device that is gone: virtio's waits on it.

use anyhow::{Context, Result, bail, ensure};
use e2e_guest::vsock;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::Command;

/// The guest's port of `ohm dev`'s agent.
const PORT: u32 = 5000;

pub(crate) fn run() -> Result<()> {
    let listener = vsock::listen(PORT).context("listening on vsock")?;
    loop {
        let stream = vsock::accept(&listener)?;
        let reply = serve(&stream).map_or_else(|e| format!("{e:#}"), |()| "ok".to_owned());
        drop(writeln!(&stream, "{}", reply.replace('\n', "; ")));
    }
}

fn serve(stream: &File) -> Result<()> {
    let mut reader = BufReader::new(stream);
    let mut request = String::new();
    reader.read_line(&mut request)?;
    let words: Vec<&str> = request.split_whitespace().collect();
    match words[..] {
        ["load", name, len] => load(&mut reader, name, len.parse().context("LEN")?),
        ["unplug"] => unplug(),
        _ => bail!("no request {:?}", request.trim_end()),
    }
}

/// Loads module `name`, the next `len` bytes of `reader`.
fn load(reader: &mut impl Read, name: &str, len: u64) -> Result<()> {
    ensure!(
        !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "no module {name:?}"
    );
    let mut module = Vec::new();
    reader.take(len).read_to_end(&mut module)?;
    ensure!(
        module.len() as u64 == len,
        "{name}: {} bytes of {len}",
        module.len()
    );
    std::fs::create_dir_all("/tmp")?;
    let path = format!("/tmp/{name}.ko");
    std::fs::write(&path, &module)?;
    if Path::new("/sys/module").join(name).exists() {
        exec(Command::new("rmmod").arg(name))?;
    }
    exec(Command::new("insmod").arg(&path))
}

/// Removes the functions of each hot-plug slot, the last first.
fn unplug() -> Result<()> {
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

fn exec(command: &mut Command) -> Result<()> {
    let out = command.output()?;
    ensure!(
        out.status.success(),
        "{:?}: {}",
        command,
        String::from_utf8_lossy(&out.stderr).trim_end()
    );
    Ok(())
}
