use crate::backend::{self, Backend};
use anyhow::{Context, Result, anyhow, bail};
use clap::{ArgGroup, CommandFactory, FromArgMatches, Parser};
use log::info;
use pcie_link::Addr;
use pcie_sim::chip::Chip;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc;
use vfio_user::{DmaMapFlags, DmaUnmapFlags, Server, ServerBackend};

#[derive(Parser)]
#[command(
    about = "Serve a chip on a PCIe link or over vfio-user",
    version = option_env!("OMEGA_VERSION").unwrap_or("dev"),
    group(ArgGroup::new("listen").required(true).args(["pcie_link", "vfio_user"]))
)]
struct Args {
    /// Serve a PCI Express link on unix:PATH or tcp:HOST:PORT; one for each
    /// of the chip's links, link 0's first
    #[arg(long, value_name = "ADDR")]
    pcie_link: Vec<Addr>,
    /// Serve vfio-user on this Unix socket
    #[arg(long, value_name = "PATH")]
    vfio_user: Option<PathBuf>,
    /// Dump a VCD waveform of the device
    #[arg(long)]
    trace: Option<PathBuf>,
    /// Connect the device's Ethernet port, if it has one, to this tap interface
    #[arg(long)]
    tap: Option<String>,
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
pub fn main<C: Chip>() -> ExitCode {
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

fn serve<C: Chip>(args: Args) -> Result<()> {
    let links = C::LINKS.len();
    if args.vfio_user.is_some() && links != 1 {
        bail!("vfio-user serves one link; the chip has {links}: give a --pcie-link for each");
    }
    if args.vfio_user.is_none() && args.pcie_link.len() != links {
        bail!("give a --pcie-link for each link: the chip has {links}");
    }
    let tap = match args.tap {
        Some(name) if C::ETH => {
            info!("Ethernet port on tap {name}");
            Some(name)
        }
        Some(name) => {
            info!("no Ethernet port to connect to tap {name}");
            None
        }
        None => None,
    };
    let plusargs: Vec<&str> = args.plusargs.iter().map(String::as_str).collect();
    let chip = C::new(args.trace.as_deref(), &plusargs);
    if let Some(socket) = args.vfio_user {
        let tap = tap.map(|name| tap::open(&name)).transpose()?;
        serve_vfio_user(&socket, chip, tap)?;
    } else {
        let mut listeners = Vec::new();
        for (link, addr) in args.pcie_link.iter().enumerate() {
            listeners.push(addr.listen().with_context(|| addr.to_string())?);
            info!("link {link} listening on {addr}");
        }
        crate::link::serve(listeners, chip, tap.as_deref())?;
    }
    info!("client disconnected");
    Ok(())
}

fn serve_vfio_user<C: Chip>(socket: &Path, chip: C, tap: Option<File>) -> Result<()> {
    pcie_link::remove_stale_socket(socket)?;
    let mut backend = Backend::new(chip);
    let server = backend::listen(socket, &C::IDENTITY)
        .map_err(|e| anyhow!("creating vfio-user server: {e:?}"))?;
    info!("listening on {}", socket.display());
    match tap {
        Some(tap) => serve_with_tap(server, backend, tap),
        None => server
            .run(&mut backend)
            .map_err(|e| anyhow!("vfio-user server: {e:?}")),
    }
}

type Call<C> = Box<dyn FnOnce(&mut Backend<C>) + Send>;

enum Event<C> {
    Call(Call<C>),
    Frame(Vec<u8>),
    Closed(Result<(), vfio_user::Error>),
}

/// Serves vfio-user on one thread and reads the tap on another, while this
/// one, the device's own, takes their work in turn.
fn serve_with_tap<C: Chip>(server: Server, mut backend: Backend<C>, mut tap: File) -> Result<()> {
    let (tx, events) = mpsc::channel();
    let vfio = tx.clone();
    std::thread::spawn(move || {
        let done = server.run(&mut Proxy(vfio.clone()));
        drop(vfio.send(Event::Closed(done)));
    });
    crate::frames::read(tap.try_clone()?, tx, Event::Frame);
    for event in events {
        match event {
            Event::Call(call) => call(&mut backend),
            Event::Frame(frame) => backend.receive(frame),
            Event::Closed(done) => return done.map_err(|e| anyhow!("vfio-user server: {e:?}")),
        }
        crate::frames::write(&mut tap, backend.sent());
    }
    Ok(())
}

struct Proxy<C>(mpsc::Sender<Event<C>>);

impl<C: Chip> Proxy<C> {
    fn call<R: Send + 'static>(&self, f: impl FnOnce(&mut Backend<C>) -> R + Send + 'static) -> R {
        let (tx, rx) = mpsc::sync_channel(1);
        let call: Call<C> = Box::new(move |b| {
            drop(tx.send(f(b)));
        });
        self.0.send(Event::Call(call)).expect("device thread");
        rx.recv().expect("device thread")
    }
}

impl<C: Chip> ServerBackend for Proxy<C> {
    fn region_read(&mut self, region: u32, offset: u64, data: &mut [u8]) -> io::Result<()> {
        let len = data.len();
        let (done, buf) = self.call(move |b| {
            let mut buf = vec![0; len];
            (b.region_read(region, offset, &mut buf), buf)
        });
        data.copy_from_slice(&buf);
        done
    }

    fn region_write(&mut self, region: u32, offset: u64, data: &[u8]) -> io::Result<()> {
        let data = data.to_vec();
        self.call(move |b| b.region_write(region, offset, &data))
    }

    fn dma_map(
        &mut self,
        flags: DmaMapFlags,
        offset: u64,
        address: u64,
        size: u64,
        fd: Option<File>,
    ) -> io::Result<()> {
        self.call(move |b| b.dma_map(flags, offset, address, size, fd))
    }

    fn dma_unmap(&mut self, flags: DmaUnmapFlags, address: u64, size: u64) -> io::Result<()> {
        self.call(move |b| b.dma_unmap(flags, address, size))
    }

    fn reset(&mut self) -> io::Result<()> {
        self.call(ServerBackend::reset)
    }

    fn set_irqs(
        &mut self,
        index: u32,
        flags: u32,
        start: u32,
        count: u32,
        fds: Vec<File>,
    ) -> io::Result<()> {
        self.call(move |b| b.set_irqs(index, flags, start, count, fds))
    }
}
