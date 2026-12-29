use crate::uplink::Uplink;
use anyhow::{Context, Result, bail};
use clap::{CommandFactory, FromArgMatches, Parser};
use log::info;
use ohm_sim::endpoint::Simulated;
use pcie_link::Addr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    about = "Serve a chip on its PCI Express links",
    version = option_env!("OMEGA_VERSION").unwrap_or("dev")
)]
struct Args {
    /// Serve a PCI Express link on unix:PATH or tcp:HOST:PORT; one for each
    /// of the chip's links, link 0's first
    #[arg(long, value_name = "ADDR", required = true)]
    pcie_link: Vec<Addr>,
    /// Dump a VCD waveform of the device
    #[arg(long)]
    trace: Option<PathBuf>,
    /// Connect the device's Ethernet port, if it has one, to this tap interface
    #[arg(long)]
    tap: Option<String>,
    /// Connect the device's Ethernet port, if it has one, to the Unix
    /// datagram socket at this path, a frame a datagram
    #[arg(long, value_name = "PATH", conflicts_with = "tap")]
    net_socket: Option<PathBuf>,
    /// Verilog plusargs for the device, such as +serial=0002
    #[arg(value_name = "+NAME=VALUE", value_parser = plusarg)]
    plusargs: Vec<String>,
}

fn plusarg(arg: &str) -> Result<String, &'static str> {
    if arg.starts_with('+') {
        Ok(arg.to_owned())
    } else {
        Err("a plusarg starts with +")
    }
}

/// Serves chip `C` as its command line says: a chip's `main`.
pub fn main<C: Simulated>() -> ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let argv0 = std::env::args_os().next().map(PathBuf::from);
    let name = argv0.as_deref().and_then(Path::file_name);
    let name = name.map_or_else(|| "chip".into(), |n| n.to_string_lossy().into_owned());
    let args = Args::from_arg_matches(&Args::command().bin_name(&name).get_matches())
        .unwrap_or_else(|e| e.exit());
    match serve::<C>(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{name}: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn serve<C: Simulated>(args: Args) -> Result<()> {
    let links = C::LINKS.len();
    if args.pcie_link.len() != links {
        bail!("give a --pcie-link for each link: the chip has {links}");
    }
    let uplink = (args.tap.map(Uplink::Tap)).or_else(|| args.net_socket.map(Uplink::Socket));
    let uplink = match uplink {
        Some(uplink) if C::ETH => {
            info!("Ethernet port on {uplink}");
            Some(uplink)
        }
        Some(uplink) => {
            info!("no Ethernet port to connect to {uplink}");
            None
        }
        None => None,
    };
    let plusargs: Vec<&str> = args.plusargs.iter().map(String::as_str).collect();
    let chip = C::new(args.trace.as_deref(), &plusargs);
    let mut listeners = Vec::new();
    for (link, addr) in args.pcie_link.iter().enumerate() {
        listeners.push(addr.listen().with_context(|| addr.to_string())?);
        info!("link {link} listening on {addr}");
    }
    crate::link::serve(listeners, chip, uplink.as_ref())?;
    info!("client disconnected");
    Ok(())
}
