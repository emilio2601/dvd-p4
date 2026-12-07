//! Bounded diagnostic delivery. Playback threads never wait for the log device.
use std::{
    fmt,
    io::{self, BufWriter, Write},
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Format a diagnostic without performing device I/O on a playback thread.
#[macro_export]
macro_rules! diagnostic_log {
    ($($argument:tt)*) => {
        $crate::diagnostics::log(format_args!($($argument)*))
    };
}

enum Record {
    Text(String),
    Stop,
}

static SENDER: OnceLock<SyncSender<Record>> = OnceLock::new();
static LOST: AtomicU64 = AtomicU64::new(0);

/// Joins the writer and flushes pending records at normal process shutdown.
pub struct LogGuard(Option<JoinHandle<()>>);

/// Start once, before creating playback threads.
///
/// # Errors
/// Returns an error if the writer thread cannot start or logging is already active.
pub fn start() -> io::Result<LogGuard> {
    let (sender, receiver) = mpsc::sync_channel(1024);
    let worker = thread::Builder::new()
        .name("dvd-diagnostics".into())
        .spawn(move || {
            let mut output = BufWriter::new(io::stderr());
            let mut flushed = Instant::now();
            loop {
                let message = receiver.recv_timeout(Duration::from_millis(100));
                let result = match message {
                    Ok(Record::Text(text)) => writeln!(output, "{text}"),
                    Ok(Record::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => Ok(()),
                };
                if result.is_err() {
                    break;
                }
                if flushed.elapsed() >= Duration::from_millis(100) {
                    let lost = LOST.swap(0, Ordering::Relaxed);
                    if lost != 0 {
                        let _ = writeln!(output, "diagnostics lost_records={lost}");
                    }
                    if output.flush().is_err() {
                        break;
                    }
                    flushed = Instant::now();
                }
            }
            let lost = LOST.swap(0, Ordering::Relaxed);
            if lost != 0 {
                let _ = writeln!(output, "diagnostics lost_records={lost}");
            }
            let _ = output.flush();
        })?;
    SENDER
        .set(sender)
        .map_err(|_| io::Error::new(io::ErrorKind::AlreadyExists, "diagnostics already started"))?;
    Ok(LogGuard(Some(worker)))
}

fn submit(record: Record) {
    if let Some(sender) = SENDER.get()
        && let Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) = sender.try_send(record)
    {
        LOST.fetch_add(1, Ordering::Relaxed);
    }
}

/// Queue one formatted message. Library users without a writer retain stderr logging.
pub fn log(message: fmt::Arguments<'_>) {
    if SENDER.get().is_some() {
        submit(Record::Text(message.to_string()));
    } else {
        eprintln!("{message}");
    }
}

impl Drop for LogGuard {
    fn drop(&mut self) {
        if let Some(worker) = self.0.take() {
            if let Some(sender) = SENDER.get() {
                let _ = sender.send(Record::Stop);
            }
            let _ = worker.join();
        }
    }
}
