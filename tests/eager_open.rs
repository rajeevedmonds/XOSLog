//! Probe: how many times does a `to_file*` builder open the log file?
//!
//! `to_file_with_interval` opens the `FileSink` and hands it to `build()`.
//! Opening the path again in `build()` would give the process two handles for
//! one path, so this test proves the handle is reused: a file deleted after
//! the builder call must **not** reappear when the logger is built and used.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use xoslog::{LoggerBuilder, RotationInterval};

fn unique(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "xoslog-open-{tag}-{}-{nanos}.log",
        std::process::id()
    ))
}

/// The single-open guarantee: `build()` must reuse the handle the builder
/// opened rather than opening the path a second time.
#[test]
fn build_does_not_reopen_the_path() {
    let path = unique("single");
    let builder = LoggerBuilder::new()
        .to_file_with_interval(&path, 0, 3, RotationInterval::Never)
        .unwrap();
    assert!(path.exists(), "setup: the builder should hold an open file");

    // Remove the directory entry; the builder's handle still refers to the
    // (now unlinked) inode.
    std::fs::remove_file(&path).unwrap();
    assert!(
        !path.exists(),
        "setup: the path must be gone before build()"
    );

    let logger = builder.build().unwrap();
    logger.info("written through the handle opened by the builder");
    logger.flush();

    assert!(
        !path.exists(),
        "build() reopened {}, creating a second file handle instead of reusing the \
         one the builder already opened",
        path.display()
    );
}
