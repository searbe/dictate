//! Messages to and from Dictate: a header (JSON) and, with some, a block of bytes (samples). On the wire:
//! the header's length and the block's (u32, little-endian each), then the header, then the block.
use std::io::{self, Read, Write};
use std::sync::mpsc::Sender;

use serde_json::Value;

pub struct Message {
    pub head: Value,
    pub block: Vec<u8>,
}

/// Where answers and events go: a queue the writer thread empties, so nothing here ever waits for Dictate to read.
pub type Out = Sender<Message>;

pub fn read(from: &mut impl Read) -> io::Result<Option<Message>> {
    let mut lengths = [0u8; 8];
    match from.read_exact(&mut lengths) {
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(None), // Dictate closed it (or is gone)
        other => other?,
    }
    let mut head = vec![0u8; u32::from_le_bytes(lengths[..4].try_into().unwrap()) as usize];
    let mut block = vec![0u8; u32::from_le_bytes(lengths[4..].try_into().unwrap()) as usize];
    from.read_exact(&mut head)?;
    from.read_exact(&mut block)?;
    let head = serde_json::from_slice(&head).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    Ok(Some(Message { head, block }))
}

pub fn write(to: &mut impl Write, message: &Message) -> io::Result<()> {
    let head = serde_json::to_vec(&message.head)?;
    to.write_all(&(head.len() as u32).to_le_bytes())?;
    to.write_all(&(message.block.len() as u32).to_le_bytes())?;
    to.write_all(&head)?;
    to.write_all(&message.block)?;
    to.flush()
}

pub fn floats(block: &[u8]) -> Vec<f32> {
    block.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect()
}

pub fn bytes(samples: &[f32]) -> Vec<u8> {
    samples.iter().flat_map(|x| x.to_le_bytes()).collect()
}
