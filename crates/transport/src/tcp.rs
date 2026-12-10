//! TCP side channel for heavy RPCs.
//!
//! Wire format: each frame is `len u32 LE | bytes`. The first frame a client
//! sends is its 4-byte UDP session token ([`crate::Endpoint::session_token`]),
//! which binds the stream to an existing UDP session. UDP and TCP may share
//! the same port number: they are independent sockets.

use std::io::{Read, Write};

use crate::TransportError;

/// Writes one length-prefixed frame. Fails if `payload` exceeds `max_len`.
pub fn write_frame<W: Write>(w: &mut W, payload: &[u8], max_len: usize) -> Result<(), TransportError> {
    if payload.len() > max_len || u32::try_from(payload.len()).is_err() {
        return Err(TransportError::TcpFrameTooLarge {
            size: payload.len(),
            max: max_len,
        });
    }
    w.write_all(&(payload.len() as u32).to_le_bytes())?;
    w.write_all(payload)?;
    w.flush()?;
    Ok(())
}

/// Reads one length-prefixed frame (blocking, honours the stream's read timeout).
///
/// The announced length is checked against `max_len` BEFORE allocating, so a
/// hostile length cannot exhaust memory.
pub fn read_frame<R: Read>(r: &mut R, max_len: usize) -> Result<Vec<u8>, TransportError> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let size = u32::from_le_bytes(len) as usize;
    if size > max_len {
        return Err(TransportError::TcpFrameTooLarge { size, max: max_len });
    }
    let mut buf = vec![0u8; size];
    r.read_exact(&mut buf)?;
    Ok(buf)
}

/// Sends the binding frame carrying the session `token`.
pub fn write_hello<W: Write>(w: &mut W, token: u32) -> Result<(), TransportError> {
    write_frame(w, &token.to_le_bytes(), 4)
}

/// Reads the binding frame and returns the session token it carries.
pub fn read_hello<R: Read>(r: &mut R) -> Result<u32, TransportError> {
    let b = read_frame(r, 4)?;
    let arr: [u8; 4] = b
        .try_into()
        .map_err(|_| TransportError::InvalidFrame("hello must be 4 bytes"))?;
    Ok(u32::from_le_bytes(arr))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};
    use std::time::Duration;

    #[test]
    fn frames_roundtrip_over_loopback() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = std::thread::spawn(move || {
            let mut s = TcpStream::connect(addr).unwrap();
            write_hello(&mut s, 0xABCD).unwrap();
            write_frame(&mut s, b"rpc payload", 1024).unwrap();
        });
        let (mut s, _) = listener.accept().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        assert_eq!(read_hello(&mut s).unwrap(), 0xABCD);
        assert_eq!(read_frame(&mut s, 1024).unwrap(), b"rpc payload");
        client.join().unwrap();
    }

    #[test]
    fn oversized_length_rejected_before_alloc() {
        let mut bytes: &[u8] = &u32::MAX.to_le_bytes();
        assert!(matches!(
            read_frame(&mut bytes, 1024),
            Err(TransportError::TcpFrameTooLarge { .. })
        ));
    }

    #[test]
    fn write_refuses_oversized() {
        let mut sink = Vec::new();
        assert!(write_frame(&mut sink, &[0u8; 10], 5).is_err());
        assert!(sink.is_empty());
    }

    #[test]
    fn truncated_frame_is_io_error() {
        let mut data = 10u32.to_le_bytes().to_vec();
        data.extend_from_slice(b"short");
        assert!(matches!(read_frame(&mut data.as_slice(), 64), Err(TransportError::Io(_))));
    }
}
