//! Listening server loop: prints sessions and decoded protocol messages.
//!
//! `cargo run -p relay-transport --example listen -- [bind_addr]`
//! (default `0.0.0.0:41760`).

use std::time::{Duration, Instant};

use relay_transport::{Endpoint, Event, TransportConfig};

/// Sleep between polls; the real server polls once per tick instead.
const POLL_INTERVAL: Duration = Duration::from_millis(10);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut config = TransportConfig::default();
    if let Some(addr) = std::env::args().nth(1) {
        config.bind_addr = addr.parse()?;
    }
    let mut endpoint = Endpoint::bind(config)?;
    println!("listening on udp://{}", endpoint.local_addr()?);

    loop {
        for event in endpoint.poll(Instant::now())? {
            match event {
                Event::Connected(peer) => println!("+ {peer} connected"),
                Event::Disconnected { peer, reason } => println!("- {peer} left: {reason:?}"),
                Event::Received { peer, packet } => match relay_protocol::decode(&packet) {
                    Ok((msg, _)) => println!("< {peer}: {msg:?}"),
                    Err(e) => println!("! {peer}: bad packet: {e}"),
                },
            }
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}
