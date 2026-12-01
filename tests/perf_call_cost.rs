//! Measurement: what one `Logger::log` call costs the caller.
//!
//! Also reports `std::process::id()`, the syscall behind the `fork()` guard:
//! it is expensive enough to be worth keeping off the per-record path.
//!
//! ```text
//! cargo test --release --test perf_call_cost -- --ignored --nocapture
//! ```

use std::hint::black_box;
use std::io;
use std::time::Instant;

use xoslog::{Backpressure, Level, LoggerBuilder, Sink};

struct NullSink;

impl Sink for NullSink {
    fn write_bytes(&mut self, _bytes: &[u8]) -> io::Result<()> {
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Nanoseconds per call of `f` over `records` calls.
fn nanos_per_call(records: u32, mut f: impl FnMut()) -> f64 {
    for _ in 0..10_000 {
        f();
    }
    let start = Instant::now();
    for _ in 0..records {
        f();
    }
    start.elapsed().as_nanos() as f64 / f64::from(records)
}

#[test]
#[ignore = "measurement, prints numbers"]
fn report_per_call_cost() {
    let records = 500_000;
    let logger = LoggerBuilder::new()
        .level(Level::Trace)
        .ignore_env_filter()
        .channel_capacity(64 * 1024)
        .backpressure(Backpressure::DropNewest)
        .sink(NullSink)
        .build()
        .unwrap();

    for _ in 0..3 {
        let log = nanos_per_call(records, || logger.info("measure"));
        logger.flush();
        println!("Logger::log()   {log:>8.1} ns/record");
    }

    let mut sink = 0u32;
    for _ in 0..3 {
        let pid = nanos_per_call(records, || {
            sink = sink.wrapping_add(black_box(std::process::id()))
        });
        println!("process::id()   {pid:>8.1} ns/call");
    }
    black_box(sink);

    // The re-entrancy guard on the per-record path: `thread::current().id()`
    // compared against a stored id, exactly as `Logger::log` does it.
    let writer = std::thread::current().id();
    let mut hits = 0u32;
    for _ in 0..3 {
        let tid = nanos_per_call(records, || {
            if black_box(std::thread::current().id()) == writer {
                hits = hits.wrapping_add(1);
            }
        });
        println!("thread id       {tid:>8.1} ns/call");
    }
    black_box(hits);
}
