use anyhow::{Context, Result};
use log::{info, warn};
use pcie_link::{Message, Stream};
use pcie_sim::chip::Chip;
use pcie_sim::endpoint::Endpoint;
use std::fs::File;
use std::io;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

enum Event {
    Message(Message),
    Frame(Vec<u8>),
    Closed,
}

/// Runs `chip` on `stream`, and its Ethernet port on `tap`, until the far
/// end closes the link. The chip is clocked only while it needs to be.
pub fn serve<C: Chip>(stream: Stream, chip: C, tap: Option<File>) -> Result<()> {
    let (tx, events) = mpsc::channel();
    read_link(stream.try_clone()?, tx.clone());
    if let Some(tap) = &tap {
        crate::frames::read(tap.try_clone().context("tap")?, tx, Event::Frame);
    }
    let mut server = Server {
        ep: Endpoint::new(chip),
        link: stream,
        tap,
    };
    if let Err(e) = server.run(&events) {
        info!("link: {e}");
    }
    Ok(())
}

fn read_link(mut stream: Stream, tx: Sender<Event>) {
    std::thread::spawn(move || {
        loop {
            match Message::read(&mut stream) {
                Ok(Some(m)) => {
                    if tx.send(Event::Message(m)).is_err() {
                        return;
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    warn!("link: {e}");
                    break;
                }
            }
        }
        drop(tx.send(Event::Closed));
    });
}

struct Server<C> {
    ep: Endpoint<C>,
    link: Stream,
    tap: Option<File>,
}

impl<C: Chip> Server<C> {
    /// Fails if writing the link does.
    fn run(&mut self, events: &Receiver<Event>) -> io::Result<()> {
        loop {
            let event = if self.ep.busy() {
                match events.try_recv() {
                    Ok(e) => Some(e),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => return Ok(()),
                }
            } else {
                self.ep.flush_trace();
                let Ok(e) = events.recv() else { return Ok(()) };
                Some(e)
            };
            match event {
                Some(Event::Message(Message::Tlp(tlp))) => self.ep.send(tlp),
                Some(Event::Message(Message::Reset)) => {
                    info!("reset");
                    self.ep.reset();
                    Message::Reset.write(&mut self.link)?;
                }
                Some(Event::Message(Message::Unmap(u))) => {
                    Message::Unmap(u).write(&mut self.link)?;
                }
                Some(Event::Frame(frame)) => self.ep.eth.push(frame),
                Some(Event::Closed) => return Ok(()),
                Some(Event::Message(Message::Map(_))) | None => {}
            }
            if self.ep.busy() {
                self.cycle()?;
            }
        }
    }

    fn cycle(&mut self) -> io::Result<()> {
        if let Some(tlp) = self.ep.cycle(false) {
            Message::Tlp(tlp).write(&mut self.link)?;
        }
        let frames = self.ep.eth.take();
        if let Some(tap) = &mut self.tap {
            crate::frames::write(tap, frames);
        }
        Ok(())
    }
}
