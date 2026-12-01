//! Probe: is a `Logger` usable after `fork()`?
//!
//! Only the calling thread survives `fork()`, so the writer thread is gone in
//! the child while every `Logger` clone still holds a connected `SyncSender`.
//! This used to block forever in `log()`: with `Backpressure::Block` and a full
//! queue there is nowhere to put the record and nothing that will ever drain
//! the queue.
//!
//! Each test forks a child that reports progress over a pipe (`S` = entered the
//! logging phase, `D` = left it) and kills itself with `SIGALRM` if it hangs:
//!
//! - `child_does_not_hang_with_block_backpressure` — the regression, plus the
//!   check that the records did not reach the file;
//! - `child_survives_with_drop_newest` — control: `DropNewest` cannot block;
//! - `child_can_allocate_and_format_after_fork` — control: the hang was not a
//!   post-fork allocator problem.

use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::io::FromRawFd;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use xoslog::{Backpressure, Level, LoggerBuilder};

extern "C" {
    fn fork() -> i32;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
    fn alarm(seconds: u32) -> u32;
    fn _exit(code: i32) -> !;
    fn kill(pid: i32, sig: i32) -> i32;
    fn pipe(fds: *mut i32) -> i32;
    fn close(fd: i32) -> i32;
}

/// `waitpid` option: return immediately if the child has not exited.
const WNOHANG: i32 = 1;
/// Terminate the child without letting it clean up.
const SIGKILL: i32 = 9;
/// `SIGALRM`, the child's self-imposed deadline.
const SIGALRM: i32 = 14;
/// Seconds the child allows itself before the alarm fires.
const CHILD_DEADLINE_SECS: u32 = 10;

/// Only one test may fork at a time: a fork while another thread holds a lock
/// would make the child's behaviour unreliable.
static FORK_LOCK: Mutex<()> = Mutex::new(());

fn temp_file(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "xoslog-fork-{tag}-{}-{nanos}.log",
        std::process::id()
    ))
}

/// A logger on `path` with a single queue slot, so the second record after a
/// fork has nowhere to go.
fn one_slot_logger(path: &PathBuf, backpressure: Backpressure) -> xoslog::Logger {
    let logger = LoggerBuilder::new()
        .level(Level::Trace)
        .ignore_env_filter()
        .channel_capacity(1)
        .backpressure(backpressure)
        .to_file(path, 0, 0)
        .unwrap()
        .build()
        .unwrap();
    // Leave the queue empty so the child starts from a known state.
    logger.info("parent warmup");
    logger.flush();
    logger
}

/// What a child did, as observed by the parent.
struct ChildOutcome {
    /// Bytes the child wrote to the progress pipe.
    progress: Vec<u8>,
    /// Signal that terminated the child, `0` for a normal exit.
    signal: i32,
    /// Exit status, meaningless when `signal != 0`.
    exit_code: i32,
}

impl ChildOutcome {
    fn note(&self) -> String {
        format!(
            "child progress bytes: {:?} ({{S}} = entered the logging phase, \
             {{D}} = left it), terminating signal: {}, exit code: {}",
            String::from_utf8_lossy(&self.progress),
            self.signal,
            self.exit_code
        )
    }
}

/// Fork, run `child_work` in the child (which must never return) and wait for
/// the result with a bounded timeout.
fn fork_and_wait(name: &'static str, child_work: impl FnOnce(&mut File)) -> ChildOutcome {
    let _guard = FORK_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let mut fds = [0i32; 2];
    assert_eq!(unsafe { pipe(fds.as_mut_ptr()) }, 0, "pipe() failed");

    let pid = unsafe { fork() };
    assert!(pid >= 0, "fork() failed");

    if pid == 0 {
        // Child: never return into the test harness.
        unsafe {
            close(fds[0]);
            alarm(CHILD_DEADLINE_SECS);
        }
        let mut progress = unsafe { File::from_raw_fd(fds[1]) };
        let _ = progress.write_all(b"S");
        let _ = progress.flush();
        child_work(&mut progress);
        let _ = progress.write_all(b"D");
        let _ = progress.flush();
        unsafe { _exit(0) }
    }

    unsafe {
        close(fds[1]);
    }

    let mut status: i32 = 0;
    let start = Instant::now();
    let mut reaped = false;
    while start.elapsed() < Duration::from_secs(20) {
        let result = unsafe { waitpid(pid, &mut status, WNOHANG) };
        if result == pid {
            reaped = true;
            break;
        }
        if result < 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if !reaped {
        unsafe {
            kill(pid, SIGKILL);
            waitpid(pid, &mut status, 0);
        }
        panic!("{name}: child did not exit within 20s");
    }

    let mut progress = Vec::new();
    let _ = unsafe { File::from_raw_fd(fds[0]) }.read_to_end(&mut progress);

    ChildOutcome {
        progress,
        signal: status & 0x7f,
        exit_code: (status >> 8) & 0xff,
    }
}

/// The regression: a full queue in a forked child must not block the child, and
/// its records must not be queued for a writer that no longer exists.
#[test]
fn child_does_not_hang_with_block_backpressure() {
    let path = temp_file("block");
    let logger = one_slot_logger(&path, Backpressure::Block);

    let outcome = fork_and_wait("child_does_not_hang_with_block_backpressure", |_| {
        for i in 0..64 {
            logger.info(format!("child record {i}"));
        }
        // Neither of these may wait for an ack that can never arrive.
        logger.flush();
        logger.clone().shutdown();
    });

    assert_ne!(
        outcome.signal,
        SIGALRM,
        "log() blocked after fork: the child was killed by its own {CHILD_DEADLINE_SECS}s alarm \
         instead of finishing; {}",
        outcome.note()
    );
    assert_eq!(outcome.signal, 0, "child died: {}", outcome.note());
    assert_eq!(outcome.exit_code, 0, "child failed: {}", outcome.note());
    assert_eq!(
        outcome.progress,
        b"SD".to_vec(),
        "child did not finish its logging phase: {}",
        outcome.note()
    );

    let content = std::fs::read_to_string(&path).unwrap();
    assert!(
        !content.contains("child record"),
        "child records were queued for a writer that does not exist in the child: {content}"
    );
}

/// Control: `DropNewest` never blocks, so the child finishes (and silently
/// loses the records no writer will ever drain).
#[test]
fn child_survives_with_drop_newest() {
    let path = temp_file("drop");
    let logger = one_slot_logger(&path, Backpressure::DropNewest);

    let outcome = fork_and_wait("child_survives_with_drop_newest", |_| {
        for i in 0..64 {
            logger.info(format!("child record {i}"));
        }
    });

    assert_eq!(outcome.signal, 0, "child died: {}", outcome.note());
    assert_eq!(
        outcome.progress,
        b"SD".to_vec(),
        "child did not finish its logging phase: {}",
        outcome.note()
    );
}

/// Control: allocating and formatting in the child works, so the hang was the
/// logging path and not a post-fork allocator problem.
#[test]
fn child_can_allocate_and_format_after_fork() {
    let outcome = fork_and_wait("child_can_allocate_and_format_after_fork", |_| {
        let mut total = 0usize;
        for i in 0..64 {
            let message = format!("child record {i}");
            total += message.len();
        }
        assert!(total > 0);
    });

    assert_eq!(outcome.signal, 0, "child died: {}", outcome.note());
    assert_eq!(
        outcome.progress,
        b"SD".to_vec(),
        "child did not finish its work phase: {}",
        outcome.note()
    );
}
