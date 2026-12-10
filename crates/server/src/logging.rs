//! Minimal logger: `<unix time> <LEVEL> <message>` on stderr.
//!
//! Lines are written by a dedicated thread: writing to a console or a file can
//! take milliseconds, which the tick loop cannot afford. Call
//! `log::logger().flush()` before exiting.

use std::io::Write;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use log::{LevelFilter, Log, Metadata, Record};

/// Lines waiting to be written; beyond this they are dropped and counted.
const QUEUE_LINES: usize = 4096;
/// Longest wait for the writer thread when flushing.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(1);

enum Command {
    Line(String),
    Flush(SyncSender<()>),
}

#[derive(Default)]
struct AsyncLogger {
    queue: OnceLock<SyncSender<Command>>,
    dropped: AtomicU64,
}

impl Log for AsyncLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &Record<'_>) {
        let Some(queue) = self.queue.get() else { return };
        if !self.enabled(record.metadata()) {
            return;
        }
        let t = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let lost = self.dropped.swap(0, Ordering::Relaxed);
        let note = if lost > 0 { format!("({lost} log lines dropped)\n") } else { String::new() };
        let line = format!(
            "{note}{}.{:03} {:5} {}\n",
            t.as_secs(),
            t.subsec_millis(),
            record.level(),
            record.args()
        );
        if queue.try_send(Command::Line(line)).is_err() {
            self.dropped.fetch_add(lost + 1, Ordering::Relaxed);
        }
    }

    fn flush(&self) {
        let Some(queue) = self.queue.get() else { return };
        let (done, wait) = sync_channel(1);
        if queue.send(Command::Flush(done)).is_ok() {
            // A stuck stderr must not prevent the process from exiting.
            let _ = wait.recv_timeout(FLUSH_TIMEOUT);
        }
    }
}

/// Writes queued lines to `out` until every sender is gone.
fn write_lines(commands: Receiver<Command>, mut out: impl Write) {
    for command in commands {
        match command {
            // Nowhere left to report a failing stderr.
            Command::Line(line) => {
                let _ = out.write_all(line.as_bytes());
            }
            Command::Flush(done) => {
                let _ = out.flush();
                let _ = done.send(());
            }
        }
    }
}

/// Installs the logger at `level`. Later calls only change the level.
pub fn init(level: LevelFilter) {
    static LOGGER: OnceLock<AsyncLogger> = OnceLock::new();
    let logger = LOGGER.get_or_init(|| {
        let logger = AsyncLogger::default();
        let (send, receive) = sync_channel(QUEUE_LINES);
        let writer = std::thread::Builder::new().name("log".into());
        match writer.spawn(move || write_lines(receive, std::io::stderr())) {
            Ok(_) => {
                let _ = logger.queue.set(send);
            }
            Err(e) => eprintln!("cannot start the log thread, logging disabled: {e}"),
        }
        logger
    });
    // Fails only if a logger is already installed, which is fine.
    let _ = log::set_logger(logger);
    log::set_max_level(level);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writer_writes_in_order_then_acknowledges_flush() {
        let (send, receive) = sync_channel(8);
        let (done, wait) = sync_channel(1);
        send.send(Command::Line("a\n".into())).unwrap();
        send.send(Command::Line("b\n".into())).unwrap();
        send.send(Command::Flush(done)).unwrap();
        drop(send);
        let mut out = Vec::new();
        write_lines(receive, &mut out);
        assert_eq!(out, b"a\nb\n");
        assert!(wait.try_recv().is_ok());
    }
}
