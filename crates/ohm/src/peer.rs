//! What is on a lab's Ethernet where there are no taps: a host at
//! `echo::ADDR`, as `forward::echo` is on omega-vmm's bridge of taps, that
//! answers ARP requests and pings, and echoes what comes to its port by UDP
//! and TCP. It is a TCP/IP stack of its own, smoltcp, at the other end of
//! the Unix datagram socket that the chip's server connects to.

use anyhow::{Context, Result};
use e2e_protocol::echo;
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::{tcp, udp};
use smoltcp::time::Instant;
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpCidr};
use std::io;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

/// Its MAC address, a locally administered one.
const MAC: EthernetAddress = EthernetAddress([0x02, 0, 0, 0, 0, 0x01]);

/// The longest frame: an MTU of 1500, and Ethernet's header.
const FRAME: usize = 1514;

/// The connections it takes at once.
const CONNECTIONS: usize = 8;

/// The buffer of each socket each way.
const BUFFER: usize = 64 << 10;

/// Room for frames on their way: macOS's own is of two.
const WIRE: usize = 1 << 20;

/// How long it waits for a frame before it looks at its timers.
const TICK: Duration = Duration::from_millis(50);

/// Serves the datagram socket at `path`, from a thread of its own.
pub(crate) fn serve(path: &Path) -> Result<()> {
    drop(std::fs::remove_file(path));
    let socket = UnixDatagram::bind(path).with_context(|| path.display().to_string())?;
    let wire = Wire::new(socket)?;
    thread::spawn(move || Peer::new(wire).run());
    Ok(())
}

/// The socket, as smoltcp's device.
struct Wire {
    socket: UnixDatagram,
    /// Where the last frame came from, and the next go: a chip's server,
    /// until another takes its place.
    server: Option<PathBuf>,
    /// The frame to take next.
    frame: Option<Vec<u8>>,
}

impl Wire {
    fn new(socket: UnixDatagram) -> io::Result<Self> {
        let options = socket2::SockRef::from(&socket);
        options.set_send_buffer_size(WIRE)?;
        options.set_recv_buffer_size(WIRE)?;
        Ok(Self {
            socket,
            server: None,
            frame: None,
        })
    }

    /// Waits for a frame for up to `timeout`.
    fn wait(&mut self, timeout: Duration) -> io::Result<()> {
        self.socket.set_read_timeout(Some(timeout))?;
        let mut frame = vec![0; 2048];
        match self.socket.recv_from(&mut frame) {
            Ok((n, from)) => {
                frame.truncate(n);
                self.server = from.as_pathname().map(Path::to_path_buf);
                self.frame = Some(frame);
                Ok(())
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                Ok(())
            }
            Err(e) => Err(e),
        }
    }
}

struct Received(Vec<u8>);

impl RxToken for Received {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

struct Sending<'a>(&'a UnixDatagram, Option<&'a Path>);

impl TxToken for Sending<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut frame = vec![0; len];
        let result = f(&mut frame);
        if let Some(server) = self.1 {
            // Ethernet may lose a frame, as one to a server that is gone.
            drop(self.0.send_to(&frame, server));
        }
        result
    }
}

impl Device for Wire {
    type RxToken<'a> = Received;
    type TxToken<'a> = Sending<'a>;

    fn receive(&mut self, _: Instant) -> Option<(Received, Sending<'_>)> {
        let frame = self.frame.take()?;
        Some((
            Received(frame),
            Sending(&self.socket, self.server.as_deref()),
        ))
    }

    fn transmit(&mut self, _: Instant) -> Option<Sending<'_>> {
        Some(Sending(&self.socket, self.server.as_deref()))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut capabilities = DeviceCapabilities::default();
        capabilities.medium = Medium::Ethernet;
        capabilities.max_transmission_unit = FRAME;
        capabilities
    }
}

struct Peer {
    wire: Wire,
    interface: Interface,
    sockets: SocketSet<'static>,
    udp: SocketHandle,
    tcp: Vec<SocketHandle>,
}

impl Peer {
    fn new(mut wire: Wire) -> Self {
        let config = Config::new(HardwareAddress::Ethernet(MAC));
        let mut interface = Interface::new(config, &mut wire, Instant::now());
        interface.update_ip_addrs(|addrs| {
            let addr = IpCidr::new((*echo::ADDR.ip()).into(), 24);
            addrs.push(addr).expect("room for an address");
        });
        let mut sockets = SocketSet::new(Vec::new());
        let packets =
            || udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 64], vec![0; BUFFER]);
        let mut socket = udp::Socket::new(packets(), packets());
        socket.bind(echo::ADDR.port()).expect("a port");
        let udp = sockets.add(socket);
        let stream = || tcp::SocketBuffer::new(vec![0; BUFFER]);
        let tcp = (0..CONNECTIONS)
            .map(|_| sockets.add(tcp::Socket::new(stream(), stream())))
            .collect();
        Self {
            wire,
            interface,
            sockets,
            udp,
            tcp,
        }
    }

    fn run(&mut self) {
        loop {
            self.echo();
            let now = Instant::now();
            self.interface.poll(now, &mut self.wire, &mut self.sockets);
            let timer = self.interface.poll_delay(now, &self.sockets);
            let timer = timer.map_or(TICK, |t| Duration::from(t).min(TICK));
            // A timeout of 0 is none at all.
            if let Err(e) = self.wire.wait(timer.max(Duration::from_millis(1))) {
                eprintln!("the lab's Ethernet: {e}");
                return;
            }
            self.interface
                .poll(Instant::now(), &mut self.wire, &mut self.sockets);
        }
    }

    /// Echoes what has come to each socket.
    fn echo(&mut self) {
        let udp = self.sockets.get_mut::<udp::Socket<'_>>(self.udp);
        while udp.can_send()
            && let Ok((data, from)) = udp.recv()
        {
            let data = data.to_vec();
            if udp.send_slice(&data, from).is_err() {
                break;
            }
        }
        for &handle in &self.tcp {
            let tcp = self.sockets.get_mut::<tcp::Socket<'_>>(handle);
            if !tcp.is_open() {
                tcp.listen(echo::ADDR.port()).expect("a closed socket");
                tcp.set_nagle_enabled(false);
            }
            while tcp.can_recv() && tcp.can_send() {
                let room = tcp.send_capacity() - tcp.send_queue();
                let taken = tcp.recv(|data| {
                    let n = data.len().min(room);
                    (n, data[..n].to_vec())
                });
                let Ok(data) = taken else { break };
                if tcp.send_slice(&data).is_err() {
                    break;
                }
            }
            // The far end has closed, and has all it sent back.
            if tcp.may_send() && !tcp.may_recv() && !tcp.can_recv() {
                tcp.close();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{BUFFER, Wire, serve};
    use e2e_protocol::echo;
    use smoltcp::iface::{Config, Interface, SocketSet};
    use smoltcp::socket::{tcp, udp};
    use smoltcp::time::Instant;
    use smoltcp::wire::{EthernetAddress, HardwareAddress, IpCidr, IpEndpoint};
    use std::os::unix::net::UnixDatagram;
    use std::time::Duration;

    /// A guest that has `n` bytes echoed by TCP, more than its buffers and
    /// the peer's hold, and a datagram by UDP.
    #[test]
    fn echoes_by_udp_and_tcp() {
        const LEN: usize = 300_000;
        let dir = std::env::temp_dir().join(format!("ohm-peer.{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("uplink.sock");
        serve(&path).unwrap();
        let mut wire = Wire::new(UnixDatagram::bind(dir.join("chip.sock")).unwrap()).unwrap();
        wire.server = Some(path);
        let mac = EthernetAddress([0x02, 0, 0, 0, 0, 0x02]);
        let config = Config::new(HardwareAddress::Ethernet(mac));
        let mut guest = Interface::new(config, &mut wire, Instant::now());
        guest.update_ip_addrs(|a| a.push(IpCidr::new(echo::GUEST.into(), 24)).unwrap());
        let to = IpEndpoint::new((*echo::ADDR.ip()).into(), echo::ADDR.port());
        let mut sockets = SocketSet::new(Vec::new());
        let packets = || udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 4], vec![0; 4096]);
        let udp = sockets.add(udp::Socket::new(packets(), packets()));
        let stream = || tcp::SocketBuffer::new(vec![0; BUFFER]);
        let tcp = sockets.add(tcp::Socket::new(stream(), stream()));
        let asking = sockets.get_mut::<udp::Socket<'_>>(udp);
        asking.bind(4000).unwrap();
        asking.send_slice(b"datagram", to).unwrap();
        (sockets.get_mut::<tcp::Socket<'_>>(tcp))
            .connect(guest.context(), to, 4001)
            .unwrap();
        let data: Vec<u8> = (0..LEN).map(|i| (i % 251) as u8).collect();
        let (mut sent, mut got, mut datagram) = (0, Vec::new(), None);
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while got.len() < LEN || datagram.is_none() {
            assert!(std::time::Instant::now() < deadline, "{} echoed", got.len());
            guest.poll(Instant::now(), &mut wire, &mut sockets);
            if let Ok((d, _)) = sockets.get_mut::<udp::Socket<'_>>(udp).recv() {
                datagram = Some(d.to_vec());
            }
            let tcp = sockets.get_mut::<tcp::Socket<'_>>(tcp);
            if tcp.can_send() {
                sent += tcp.send_slice(&data[sent..]).unwrap();
            }
            if tcp.can_recv() {
                tcp.recv(|d| (d.len(), got.extend_from_slice(d))).unwrap();
            }
            guest.poll(Instant::now(), &mut wire, &mut sockets);
            wire.wait(Duration::from_millis(1)).unwrap();
            // `wait` knows only the peer, as the peer knows only a server.
            wire.server = Some(dir.join("uplink.sock"));
        }
        assert_eq!(datagram.as_deref(), Some(&b"datagram"[..]));
        assert_eq!(got, data);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
