//! Optional thread doing the `send_to` calls, so the caller's loop does not
//! wait for the operating system once per datagram.
//!
//! Datagrams are collected with [`SendThread::push`] and handed over in one go
//! by [`SendThread::flush`]; waking the thread per datagram would cost about as
//! much as sending it.

use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

/// Batches that may wait for the thread; beyond this they are dropped, like
/// any datagram on a congested link.
const QUEUE_BATCHES: usize = 64;

type Batch = Vec<(SocketAddr, Vec<u8>)>;
type LastError = Arc<Mutex<Option<io::Error>>>;

/// Handle to the sending thread. Dropping it sends what is left, then joins.
pub(crate) struct SendThread {
    queue: Option<SyncSender<Batch>>,
    thread: Option<JoinHandle<()>>,
    batch: Batch,
    failed: LastError,
}

impl SendThread {
    /// Starts a thread writing to `socket`.
    pub(crate) fn spawn(socket: UdpSocket) -> io::Result<Self> {
        let (queue, batches) = sync_channel(QUEUE_BATCHES);
        let failed = LastError::default();
        let report = failed.clone();
        let thread = std::thread::Builder::new()
            .name("udp-send".into())
            .spawn(move || run(&socket, batches, &report))?;
        Ok(Self { queue: Some(queue), thread: Some(thread), batch: Vec::new(), failed })
    }

    /// Queues a datagram until the next [`SendThread::flush`].
    pub(crate) fn push(&mut self, addr: SocketAddr, datagram: Vec<u8>) {
        self.batch.push((addr, datagram));
    }

    /// Hands queued datagrams to the thread. Returns the last socket error the
    /// thread met since the previous call.
    pub(crate) fn flush(&mut self) -> io::Result<()> {
        if !self.batch.is_empty() {
            let batch = std::mem::take(&mut self.batch);
            if let Some(queue) = &self.queue {
                match queue.try_send(batch) {
                    // Full: the batch is lost, reliable messages get resent.
                    Ok(()) | Err(TrySendError::Full(_)) => {}
                    Err(TrySendError::Disconnected(_)) => {
                        return Err(io::Error::other("send thread stopped"));
                    }
                }
            }
        }
        match self.failed.lock().unwrap_or_else(PoisonError::into_inner).take() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

impl Drop for SendThread {
    fn drop(&mut self) {
        if let Some(queue) = self.queue.take() {
            // Blocking send: the last datagrams (disconnects) should leave.
            // Failure means the thread is gone and nothing can be sent anyway.
            let _ = queue.send(std::mem::take(&mut self.batch));
        }
        if let Some(thread) = self.thread.take() {
            // A panic in the thread has already been printed.
            let _ = thread.join();
        }
    }
}

fn run(socket: &UdpSocket, batches: Receiver<Batch>, failed: &LastError) {
    for batch in batches {
        for (addr, datagram) in batch {
            if let Err(e) = socket.send_to(&datagram, addr) {
                if !crate::endpoint::is_lossy_send_error(&e) {
                    *failed.lock().unwrap_or_else(PoisonError::into_inner) = Some(e);
                }
            }
        }
    }
}
