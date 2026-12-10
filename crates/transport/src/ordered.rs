//! Ordered, fragmented messages on top of reliable frames.
//!
//! Every chunk is `order u16 | last u8 | bytes`. Chunks get consecutive order
//! numbers; the receiver releases them in sequence and joins them until the one
//! marked `last`.

use std::collections::HashMap;

/// Bytes each chunk spends on its ordering header.
pub(crate) const CHUNK_HEADER_LEN: usize = 3;
/// Chunks further ahead than this are ignored (bounds the reorder buffer).
const MAX_AHEAD: u16 = 1024;

/// Splits `message` into chunk bodies of at most `room` payload bytes each,
/// numbered from `first`. An empty message still produces one chunk.
pub(crate) fn split(message: &[u8], room: usize, first: u16) -> Vec<Vec<u8>> {
    let mut parts: Vec<&[u8]> = message.chunks(room.max(1)).collect();
    if parts.is_empty() {
        parts.push(&[]);
    }
    let count = parts.len();
    parts
        .into_iter()
        .enumerate()
        .map(|(i, part)| {
            let mut body = first.wrapping_add(i as u16).to_le_bytes().to_vec();
            body.push(u8::from(i + 1 == count));
            body.extend_from_slice(part);
            body
        })
        .collect()
}

/// The remote sent a message larger than the configured maximum.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Oversized;

/// Receive side.
#[derive(Debug, Default)]
pub(crate) struct Reassembly {
    next: u16,
    waiting: HashMap<u16, (bool, Vec<u8>)>,
    partial: Vec<u8>,
}

impl Reassembly {
    /// Accepts one chunk body and returns the messages it completes, in order.
    pub fn push(&mut self, body: &[u8], max_message: usize) -> Result<Vec<Vec<u8>>, Oversized> {
        let [a, b, last, data @ ..] = body else { return Ok(Vec::new()) };
        let order = u16::from_le_bytes([*a, *b]);
        if order.wrapping_sub(self.next) >= MAX_AHEAD {
            return Ok(Vec::new()); // old duplicate or absurdly far ahead
        }
        self.waiting.insert(order, (*last != 0, data.to_vec()));
        let mut done = Vec::new();
        while let Some((last, data)) = self.waiting.remove(&self.next) {
            self.next = self.next.wrapping_add(1);
            self.partial.extend_from_slice(&data);
            if self.partial.len() > max_message {
                return Err(Oversized);
            }
            if last {
                done.push(std::mem::take(&mut self.partial));
            }
        }
        Ok(done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reordered_chunks_come_out_in_order() {
        let mut r = Reassembly::default();
        let a = split(b"first message", 4, 0);
        let b = split(b"second", 4, a.len() as u16);
        let mut all: Vec<_> = a.into_iter().chain(b).collect();
        all.reverse();
        let out: Vec<_> = all.iter().flat_map(|c| r.push(c, 100).unwrap()).collect();
        assert_eq!(out, vec![b"first message".to_vec(), b"second".to_vec()]);
    }

    #[test]
    fn empty_message_and_duplicates() {
        let mut r = Reassembly::default();
        let c = split(b"", 4, 0);
        assert_eq!(r.push(&c[0], 100).unwrap(), vec![Vec::<u8>::new()]);
        assert!(r.push(&c[0], 100).unwrap().is_empty());
    }

    #[test]
    fn oversized_message_is_an_error() {
        let mut r = Reassembly::default();
        let chunks = split(&[1u8; 20], 8, 0);
        assert_eq!(r.push(&chunks[0], 10), Ok(vec![]));
        assert_eq!(r.push(&chunks[1], 10), Err(Oversized));
    }
}
