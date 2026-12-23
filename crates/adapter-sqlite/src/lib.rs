//! The index of streamed Drives and what happened in them, in an SQLite
//! database.

mod activity;
mod drive_index;

use std::time::{Duration, SystemTime};

pub use drive_index::SqliteDriveIndex;

/// Nanoseconds since the Unix epoch: exact enough to compare file mtimes.
fn to_nanos(time: SystemTime) -> i64 {
    let nanos = time
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    i64::try_from(nanos).unwrap_or(i64::MAX)
}

fn from_nanos(nanos: i64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_nanos(u64::try_from(nanos).unwrap_or(0))
}
