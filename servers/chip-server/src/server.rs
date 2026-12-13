use crate::backend::{self, Backend};
use crate::chip::Chip;
use crate::tap;
use anyhow::{Context, Result, anyhow, bail};
use clap::{CommandFactory, FromArgMatches, Parser};
use log::{info, warn};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::fs::FileTypeExt;
use std::path::PathBuf;
use std::sync::mpsc;
use vfio_user::{DmaMapFlags, DmaUnmapFlags, Server, ServerBackend};

#[derive(Parser)]
#[command(
    about = "Serve an RTL PCIe device over vfio-user",
    version = option_env!("PCIE_VERSION").unwrap_or("dev")
)]
struct Args {
    /// Unix socket to listen on (pass to cloud-hypervisor --user-device socket=...)
    #[arg(long)]
    socket: PathBuf,
    /// Dump a VCD waveform of the device
    #[arg(long)]
    trace: Option<PathBuf>,
    /// Connect the device's Ethernet port, if it has one, to this tap interface
    #[arg(long)]
    tap: Option<String>,
}

pub fn run<C: Chip>(name: &'static str) -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let args = Args::from_arg_matches(&Args::command().name(name).get_matches())
        .unwrap_or_else(|e| e.exit());

    if let Ok(meta) = std::fs::symlink_metadata(&args.socket) {
        if !meta.file_type().is_socket() {
            bail!("{} exists and is not a socket", args.socket.display());
        }
        std::fs::remove_file(&args.socket).context("removing stale socket")?;
    }

    let mut backend = Backend::new(C::new(args.trace.as_deref()));
    let server = backend::listen(&args.socket, &C::IDENTITY)
        .map_err(|e| anyhow!("creating vfio-user server: {e:?}"))?;
    let tap = match args.tap {
        Some(name) if C::ETH => {
            info!("Ethernet port on tap {name}");
            Some(tap::open(&name)?)
        }
        Some(name) => {
            info!("no Ethernet port to connect to tap {name}");
            None
        }
        None => None,
    };
    info!("listening on {}", args.socket.display());
    match tap {
        Some(tap) => serve_with_tap(server, backend, tap)?,
        None => server
            .run(&mut backend)
            .map_err(|e| anyhow!("vfio-user server: {e:?}"))?,
    }
    info!("client disconnected");
    Ok(())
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
        let _ = vfio.send(Event::Closed(done));
    });
    let mut reader = tap.try_clone()?;
    std::thread::spawn(move || {
        let mut buf = vec![0; 65536];
        loop {
            match reader.read(&mut buf) {
                Ok(n) => {
                    if tx.send(Event::Frame(buf[..n].to_vec())).is_err() {
                        return;
                    }
                }
                Err(e) => {
                    warn!("reading tap: {e}");
                    return;
                }
            }
        }
    });
    for event in events {
        match event {
            Event::Call(call) => call(&mut backend),
            Event::Frame(frame) => backend.receive(frame),
            Event::Closed(done) => return done.map_err(|e| anyhow!("vfio-user server: {e:?}")),
        }
        for frame in backend.sent() {
            if let Err(e) = tap.write_all(&frame) {
                warn!("writing tap: {e}");
            }
        }
    }
    Ok(())
}

struct Proxy<C>(mpsc::Sender<Event<C>>);

impl<C: Chip> Proxy<C> {
    fn call<R: Send + 'static>(&self, f: impl FnOnce(&mut Backend<C>) -> R + Send + 'static) -> R {
        let (tx, rx) = mpsc::sync_channel(1);
        let call: Call<C> = Box::new(move |b| {
            let _ = tx.send(f(b));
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
        self.call(|b| b.reset())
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
