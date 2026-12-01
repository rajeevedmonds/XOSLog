//! Draining on drop.
//!
//! `Logger` promises that dropping the last clone leaves nothing queued, so
//! these tests drop a logger without calling `flush()`/`shutdown()` and then
//! read the file: every record must already be there.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use xoslog::{Level, LoggerBuilder};

/// Enough records that the writer thread cannot have written them all by the
/// time the loop ends, so the drop really has a queue to drain.
const RECORDS: usize = 20_000;

fn temp_file(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "xoslog-drain-{tag}-{}-{nanos}.log",
        std::process::id()
    ))
}

#[test]
fn dropping_the_last_clone_drains_queued_records() {
    let path = temp_file("last");

    {
        let logger = LoggerBuilder::new()
            .level(Level::Trace)
            .ignore_env_filter()
            .to_file(&path, 0, 0)
            .unwrap()
            .build()
            .unwrap();

        for i in 0..RECORDS {
            logger.info(format!("record {i}"));
        }
        // Deliberately no flush(): the drop is what must drain the queue.
    }

    let content = std::fs::read_to_string(&path).unwrap();
    let lines = content.lines().count();
    assert_eq!(
        lines,
        RECORDS,
        "dropping the last clone lost {} of {RECORDS} queued records",
        RECORDS - lines
    );
    assert!(content.contains("record 0"), "first record missing");
    assert!(
        content.contains(&format!("record {}", RECORDS - 1)),
        "last record missing"
    );
}

#[test]
fn dropping_one_clone_leaves_the_logger_usable() {
    let path = temp_file("clone");
    let logger = LoggerBuilder::new()
        .level(Level::Trace)
        .ignore_env_filter()
        .to_file(&path, 0, 0)
        .unwrap()
        .build()
        .unwrap();

    drop(logger.clone());

    logger.info("after clone drop");
    logger.flush();

    let content = std::fs::read_to_string(&path).unwrap();
    assert!(
        content.contains("after clone drop"),
        "the writer stopped when a single clone was dropped: {content}"
    );
    assert_eq!(content.lines().count(), 1, "unexpected records: {content}");
}
