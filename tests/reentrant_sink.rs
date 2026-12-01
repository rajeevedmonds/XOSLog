//! A sink that logs through a logger while records are flowing.
//!
//! Three behaviours, one for each phase a sink can run in:
//!
//! - through the logger that drives it: the call runs on the writer thread, so
//!   queueing it would ask the thread that drains the queue to wait for itself;
//! - through the same logger while `shutdown()` drains it: the logger is
//!   already closed, and those records must not disappear silently;
//! - through a different logger: ordinary logging, nothing special.
//!
//! The deadlock cases use a single-slot queue and report progress back, so a
//! regression fails the test rather than hanging the run.

use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::raw::c_int;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use xoslog::{Level, Logger, LoggerBuilder, Sink};

extern "C" {
    fn dup(fd: c_int) -> c_int;
    fn dup2(old: c_int, new: c_int) -> c_int;
    fn close(fd: c_int) -> c_int;
}

fn temp_file(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "xoslog-reentrant-{tag}-{}-{nanos}.log",
        std::process::id()
    ))
}

/// Serializes the tests that redirect the process's standard error.
fn stderr_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Redirects standard error into a file for as long as it lives.
///
/// `finish` returns what was written; dropping without it restores standard
/// error anyway, so a failing test cannot leave the rest of the binary writing
/// into a temp file.
struct StderrCapture {
    saved: c_int,
    path: PathBuf,
    restored: bool,
}

impl StderrCapture {
    fn new(tag: &str) -> StderrCapture {
        let path = temp_file(tag);
        let file = std::fs::File::create(&path).unwrap();
        // SAFETY: duplicated and replaced descriptors on the current process.
        let saved = unsafe { dup(2) };
        assert!(saved >= 0, "could not duplicate stderr");
        assert_eq!(
            unsafe { dup2(file.as_raw_fd(), 2) },
            2,
            "could not redirect stderr"
        );
        StderrCapture {
            saved,
            path,
            restored: false,
        }
    }

    /// Restore standard error. Idempotent, so callers may get in early.
    fn restore(&mut self) {
        if self.restored {
            return;
        }
        let _ = io::stderr().flush();
        // SAFETY: restores the descriptor saved in `new`, exactly once.
        unsafe {
            dup2(self.saved, 2);
            close(self.saved);
        }
        self.restored = true;
    }

    /// Restore standard error and return everything written to it.
    fn finish(mut self) -> String {
        self.restore();
        std::fs::read_to_string(&self.path).unwrap()
    }
}

impl Drop for StderrCapture {
    fn drop(&mut self) {
        self.restore();
    }
}

/// A sink that logs twice through the logger that owns it, then reports back.
///
/// Two calls, not one: the writer takes the queued record before calling the
/// sink, so the first re-entrant send fills the single slot and the second is
/// the one that cannot complete without the guard.
struct ReentrantSink {
    logger: Arc<OnceLock<Logger>>,
    path: PathBuf,
    done: mpsc::Sender<()>,
}

impl Sink for ReentrantSink {
    fn write_bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        if let Some(logger) = self.logger.get() {
            logger.info("re-entrant one");
            logger.info("re-entrant two");
        }
        let _ = self.done.send(());
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        file.write_all(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_sink_logging_through_its_own_logger_does_not_deadlock() {
    let _serial = stderr_lock();
    let capture = StderrCapture::new("own");
    let path = temp_file("own");

    let cell: Arc<OnceLock<Logger>> = Arc::new(OnceLock::new());
    let (done_tx, done_rx) = mpsc::channel();
    let logger = LoggerBuilder::new()
        .level(Level::Trace)
        .ignore_env_filter()
        .channel_capacity(1)
        .sink(ReentrantSink {
            logger: Arc::clone(&cell),
            path: path.clone(),
            done: done_tx,
        })
        .build()
        .unwrap();
    cell.set(logger.clone()).ok().unwrap();

    logger.info("outer record");
    // Wait for the sink's re-entrant calls to return. The logger stays open
    // throughout, so nothing here is skipped for being closed.
    let waited = match done_rx.recv_timeout(Duration::from_secs(10)) {
        Ok(()) => Ok(()),
        Err(mpsc::RecvTimeoutError::Timeout) => Err("the writer thread waited on itself"),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err("the sink's writer thread died"),
    };
    if let Err(reason) = waited {
        // Dropping a wedged logger would hang too, and the panic must reach the
        // real stderr, so leave the queue leaky and restore before failing.
        std::mem::forget(logger);
        drop(capture);
        panic!("logging through the logger's own sink hung: {reason}");
    }
    drop(logger);

    let stderr = capture.finish();
    let sink_records = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        sink_records.lines().count(),
        1,
        "the outer record did not reach the sink: {sink_records}"
    );
    assert!(
        stderr.contains("re-entrant one") && stderr.contains("re-entrant two"),
        "re-entrant records were lost instead of going to stderr: {stderr}"
    );
    assert!(
        stderr.contains("logged through its own logger"),
        "the diversion happened silently: {stderr}"
    );
}

/// A sink that parks the writer, then logs through the logger on every call.
struct BlockingSink {
    logger: Arc<OnceLock<Logger>>,
    entered: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
    blocked_first: bool,
}

impl Sink for BlockingSink {
    fn write_bytes(&mut self, _bytes: &[u8]) -> io::Result<()> {
        if self.blocked_first {
            self.blocked_first = false;
            let _ = self.entered.send(());
            let _ = self.release.recv();
        }
        if let Some(logger) = self.logger.get() {
            logger.info("sink record during drain");
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_sink_logging_during_the_drain_is_not_silently_dropped() {
    let _serial = stderr_lock();
    let capture = StderrCapture::new("drain");

    let cell: Arc<OnceLock<Logger>> = Arc::new(OnceLock::new());
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let logger = LoggerBuilder::new()
        .level(Level::Trace)
        .ignore_env_filter()
        .channel_capacity(8)
        .sink(BlockingSink {
            logger: Arc::clone(&cell),
            entered: entered_tx,
            release: release_rx,
            blocked_first: true,
        })
        .build()
        .unwrap();
    cell.set(logger.clone()).ok().unwrap();

    // Park the writer inside the sink with three records still queued.
    logger.info("queued one");
    entered_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the writer never reached the sink");
    logger.info("queued two");
    logger.info("queued three");

    // Release the sink only once the shutdown is already draining, so every
    // sink call below happens with the logger marked closed.
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        let _ = release_tx.send(());
    });
    // Not `drop`: the sink itself holds a clone (via the cell), so the last
    // handle is never dropped here. `shutdown` closes and drains regardless.
    logger.shutdown();

    let stderr = capture.finish();
    let logged = stderr.matches("sink record during drain").count();
    assert_eq!(
        logged, 3,
        "records the sink logged during the drain were swallowed: {stderr:?}"
    );
    assert!(
        stderr.contains("logged through its own logger"),
        "the diversion happened silently: {stderr:?}"
    );
}

struct CrossLoggingSink(Arc<OnceLock<Logger>>);

impl Sink for CrossLoggingSink {
    fn write_bytes(&mut self, _bytes: &[u8]) -> io::Result<()> {
        if let Some(other) = self.0.get() {
            other.info("via the other logger");
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_sink_may_log_through_a_different_logger() {
    let b_path = temp_file("other");
    let b = LoggerBuilder::new()
        .level(Level::Trace)
        .ignore_env_filter()
        .to_file(&b_path, 0, 0)
        .unwrap()
        .build()
        .unwrap();
    let b_cell: Arc<OnceLock<Logger>> = Arc::new(OnceLock::new());
    b_cell.set(b.clone()).ok().unwrap();

    let a = LoggerBuilder::new()
        .level(Level::Trace)
        .ignore_env_filter()
        .channel_capacity(1)
        .sink(CrossLoggingSink(Arc::clone(&b_cell)))
        .build()
        .unwrap();
    a.info("outer one");
    a.info("outer two");
    drop(a);
    b.flush();

    let content = std::fs::read_to_string(&b_path).unwrap();
    assert_eq!(
        content.lines().count(),
        2,
        "a sink may log through another logger, but those records were diverted: {content}"
    );
}
