use crate::uplink::Uplink;
use anyhow::{Context, Result};
use log::{info, warn};
use ohm_sim::endpoint::{Endpoint, Simulated};
use pcie_link::{Listener, Message, Stream};
use std::fs::File;
use std::io::{self, Read, Write};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::Duration;

enum Event {
    Connected(usize, Stream),
    Message(usize, Message),
    Closed(usize),
    Frame(Vec<u8>),
    Tap(File),
}

/// Runs `chip` with a link on each of `listeners`, link 0's first, and its
/// Ethernet port on `uplink`, until every link has connected and closed.
///
/// A link is down until its far end connects, and the port until the tap
/// is free, which another program, as a server this one replaces, may
/// hold; what the chip sends on either meanwhile is lost. The chip is
/// clocked only while it needs to be.
pub fn serve<C: Simulated>(
    listeners: Vec<Listener>,
    chip: C,
    uplink: Option<&Uplink>,
) -> Result<()> {
    assert_eq!(listeners.len(), C::LINKS.len(), "a listener for each link");
    let (tx, events) = mpsc::channel();
    for (link, listener) in listeners.into_iter().enumerate() {
        accept(link, listener, tx.clone());
    }
    let tap = match uplink.map(|uplink| (uplink, uplink.open())) {
        None => None,
        Some((_, Ok(tap))) => {
            read_frames(
                tap.try_clone().context("the Ethernet port")?,
                tx,
                Event::Frame,
            );
            Some(tap)
        }
        Some((uplink, Err(e))) if e.kind() == io::ErrorKind::ResourceBusy => {
            info!("{uplink} is busy: the Ethernet port is down until it is free");
            wait_for(uplink.clone(), tx);
            None
        }
        Some((uplink, Err(e))) => return Err(e).with_context(|| uplink.to_string()),
    };
    let mut server = Server {
        ep: Endpoint::new(chip),
        links: C::LINKS.iter().map(|_| Link::Down).collect(),
        tap,
    };
    server.run(&events);
    Ok(())
}

/// Opens `uplink`, a tap, once it is free, on a thread of its own, which then
/// reads it.
fn wait_for(uplink: Uplink, tx: Sender<Event>) {
    std::thread::spawn(move || {
        let tap = loop {
            std::thread::sleep(Duration::from_millis(20));
            match uplink.open() {
                Ok(tap) => break tap,
                Err(e) if e.kind() == io::ErrorKind::ResourceBusy => {}
                Err(e) => return warn!("{uplink}: {e}"),
            }
        };
        match tap.try_clone() {
            Ok(reader) => {
                info!("Ethernet port up on {uplink}");
                drop(tx.send(Event::Tap(tap)));
                read_frames(reader, tx, Event::Frame);
            }
            Err(e) => warn!("{uplink}: {e}"),
        }
    });
}

/// Accepts `link`'s far end on a thread of its own, which then reads it.
fn accept(link: usize, listener: Listener, tx: Sender<Event>) {
    std::thread::spawn(move || {
        let mut stream = match listener.accept().and_then(|s| Ok((s.try_clone()?, s))) {
            Ok((stream, writer)) => {
                if tx.send(Event::Connected(link, writer)).is_err() {
                    return;
                }
                stream
            }
            Err(e) => {
                warn!("link {link}: accept: {e}");
                drop(tx.send(Event::Closed(link)));
                return;
            }
        };
        loop {
            match Message::read(&mut stream) {
                Ok(Some(m)) => {
                    if tx.send(Event::Message(link, m)).is_err() {
                        return;
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    warn!("link {link}: {e}");
                    break;
                }
            }
        }
        drop(tx.send(Event::Closed(link)));
    });
}

enum Link {
    Down,
    Up(Stream),
    Closed,
}

struct Server<C> {
    ep: Endpoint<C>,
    links: Vec<Link>,
    tap: Option<File>,
}

impl<C: Simulated> Server<C> {
    fn run(&mut self, events: &Receiver<Event>) {
        loop {
            // A chip that waits for the host alone leaves the CPU to it.
            let event = if self.ep.busy() && self.ep.wait() < u64::MAX {
                match events.try_recv() {
                    Ok(e) => Some(e),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => return,
                }
            } else {
                self.ep.flush_trace();
                let Ok(e) = events.recv() else { return };
                Some(e)
            };
            match event {
                Some(Event::Connected(link, stream)) => {
                    info!("link {link} up");
                    self.links[link] = Link::Up(stream);
                }
                Some(Event::Message(link, Message::Tlp(tlp))) => self.ep.send(link, tlp),
                Some(Event::Message(link, Message::Reset)) => {
                    info!("link {link} reset");
                    self.ep.reset_link(link);
                    self.write(link, &Message::Reset);
                }
                Some(Event::Frame(frame)) => self.ep.eth.push(frame),
                Some(Event::Tap(tap)) => self.tap = Some(tap),
                Some(Event::Closed(link)) => {
                    info!("link {link} closed");
                    self.links[link] = Link::Closed;
                    if self.links.iter().all(|l| matches!(l, Link::Closed)) {
                        return;
                    }
                }
                None => {}
            }
            if self.ep.busy() {
                self.cycle();
                if self.ep.wait() < u64::MAX {
                    self.ep.skip(self.ep.wait());
                }
            }
        }
    }

    fn cycle(&mut self) {
        for (link, tlp) in self.ep.cycle(false) {
            self.write(link, &Message::Tlp(tlp));
        }
        let frames = self.ep.eth.take();
        if let Some(tap) = &mut self.tap {
            write_frames(tap, frames);
        }
    }

    /// Writes `message` on `link` if it is up; takes it down if the write
    /// fails.
    fn write(&mut self, link: usize, message: &Message) {
        if let Link::Up(stream) = &mut self.links[link]
            && let Err(e) = message.write(stream)
        {
            warn!("link {link}: {e}");
            self.links[link] = Link::Closed;
        }
    }
}

/// Sends each frame `tap` reads as an `event` on `tx`, from a thread of its
/// own.
fn read_frames<E: Send + 'static>(mut tap: File, tx: Sender<E>, event: fn(Vec<u8>) -> E) {
    std::thread::spawn(move || {
        let mut buf = vec![0; 65536];
        loop {
            match tap.read(&mut buf) {
                Ok(n) => {
                    if tx.send(event(buf[..n].to_vec())).is_err() {
                        return;
                    }
                }
                Err(e) => {
                    warn!("reading a frame: {e}");
                    return;
                }
            }
        }
    });
}

fn write_frames(tap: &mut File, frames: Vec<Vec<u8>>) {
    for frame in frames {
        if let Err(e) = tap.write_all(&frame) {
            warn!("a frame dropped: {e}");
        }
    }
}
