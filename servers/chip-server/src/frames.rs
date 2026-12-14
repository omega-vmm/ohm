use log::warn;
use std::fs::File;
use std::io::{Read, Write};
use std::sync::mpsc::Sender;

/// On a thread of its own.
pub(crate) fn read<E: Send + 'static>(mut tap: File, tx: Sender<E>, event: fn(Vec<u8>) -> E) {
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
                    warn!("reading tap: {e}");
                    return;
                }
            }
        }
    });
}

pub(crate) fn write(tap: &mut File, frames: Vec<Vec<u8>>) {
    for frame in frames {
        if let Err(e) = tap.write_all(&frame) {
            warn!("writing tap: {e}");
        }
    }
}
