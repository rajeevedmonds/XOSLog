//! Runtime changes to the logger's base level (`Logger::set_level`).

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use xoslog::{Level, LoggerBuilder, TargetFilter};

fn temp_log() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "xoslog-runtime-test-{}-{nanos}.log",
        std::process::id()
    ))
}

#[test]
fn set_level_raises_and_lowers_the_threshold() {
    let path = temp_log();
    let logger = LoggerBuilder::new()
        .level(Level::Warn)
        .to_file(&path, 0, 0)
        .unwrap()
        .build()
        .unwrap();

    assert_eq!(logger.level(), Level::Warn);
    assert!(!logger.is_enabled(Level::Info));
    logger.info("below threshold");

    // Lowering the level enables more verbose records.
    logger.set_level(Level::Debug);
    assert_eq!(logger.level(), Level::Debug);
    assert!(logger.is_enabled(Level::Debug));
    logger.debug("verbose record");

    // Raising it filters more aggressively.
    logger.set_level(Level::Error);
    assert_eq!(logger.level(), Level::Error);
    assert!(!logger.is_enabled(Level::Warn));
    logger.warn("raised threshold");
    logger.error("error record");

    logger.flush();

    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content.contains("verbose record"), "got: {content}");
    assert!(content.contains("error record"), "got: {content}");
    assert!(!content.contains("below threshold"), "got: {content}");
    assert!(!content.contains("raised threshold"), "got: {content}");

    let _ = std::fs::remove_file(&path);
}

#[test]
fn off_disables_every_record_until_level_is_restored() {
    let logger = LoggerBuilder::new()
        .level(Level::Trace)
        .to_stdout()
        .build()
        .unwrap();

    logger.set_level(Level::Off);
    assert_eq!(logger.level(), Level::Off);
    for level in [Level::Trace, Level::Debug, Level::Info, Level::Warn] {
        assert!(!logger.is_enabled(level), "level {level:?} must be off");
    }
    assert!(!logger.is_enabled(Level::Error));

    logger.set_level(Level::Info);
    assert!(logger.is_enabled(Level::Info));
    assert!(!logger.is_enabled(Level::Debug));
}

#[test]
fn per_target_directives_survive_base_level_changes() {
    let logger = LoggerBuilder::new()
        .level(Level::Info)
        .filter(TargetFilter::parse("myapp=debug"))
        .to_stdout()
        .build()
        .unwrap();

    logger.set_level(Level::Error);

    // The explicit directive still wins for its target and descendants.
    assert!(logger.is_enabled_for(Level::Debug, "myapp"));
    assert!(logger.is_enabled_for(Level::Debug, "myapp::server"));
    // Unmatched targets fall back to the new base level.
    assert!(!logger.is_enabled_for(Level::Info, "other"));
    assert!(logger.is_enabled_for(Level::Error, "other"));
    // A lookalike is not a descendant of `myapp`.
    assert!(!logger.is_enabled_for(Level::Debug, "myapp_client"));

    // Lowering the base level again restores unmatched targets.
    logger.set_level(Level::Debug);
    assert!(logger.is_enabled_for(Level::Debug, "other"));
    assert!(logger.is_enabled_for(Level::Debug, "myapp"));
}

#[test]
fn level_changes_apply_through_clones_and_other_threads() {
    let logger = LoggerBuilder::new()
        .level(Level::Info)
        .to_stdout()
        .build()
        .unwrap();

    let clone = logger.clone();
    let handle = std::thread::spawn(move || {
        clone.set_level(Level::Trace);
    });
    handle.join().unwrap();

    assert_eq!(logger.level(), Level::Trace);
    assert!(logger.is_enabled(Level::Trace));

    logger.set_level(Level::Warn);
    assert_eq!(logger.level(), Level::Warn);
}
