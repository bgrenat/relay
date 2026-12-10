//! The server's long-term identity key, stored as 64 hex characters.

use std::io::{Error, ErrorKind, Write};
use std::path::Path;

use relay_transport::KeyPair;

/// Reads the secret at `path`, creating a new one if the file does not exist.
pub fn load_or_create(path: &Path) -> std::io::Result<[u8; 32]> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse_hex(text.trim())
            .ok_or_else(|| Error::new(ErrorKind::InvalidData, "identity key must be 64 hex digits")),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let secret = KeyPair::generate().map_err(Error::other)?.secret_bytes();
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            options.open(path)?.write_all(to_hex(&secret).as_bytes())?;
            Ok(secret)
        }
        Err(e) => Err(e),
    }
}

/// Lowercase hex of a key.
pub fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Parses exactly 64 hex digits.
pub fn parse_hex(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn created_once_then_reused() {
        let path = std::env::temp_dir().join(format!("relay-key-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let first = load_or_create(&path).unwrap();
        assert_eq!(load_or_create(&path).unwrap(), first);
        std::fs::write(&path, "garbage").unwrap();
        assert!(load_or_create(&path).is_err(), "a damaged key is not silently replaced");
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn hex_roundtrip() {
        assert_eq!(parse_hex(&to_hex(&[0xAB; 32])), Some([0xAB; 32]));
        assert_eq!(parse_hex("zz"), None);
    }
}
