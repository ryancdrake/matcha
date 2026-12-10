// Busy/lock retry policy — short-lived CLI processes collide briefly.
// Backoff: 8 attempts, base 15ms exponential (capped 60s), full jitter.

use std::time::Duration;

pub const LOCK_RETRIES: usize = 8;
pub const LOCK_BASE_MS: u64 = 15;
pub const LOCK_MAX_MS: u64 = 60_000;

pub fn backoff(attempt: usize) -> Duration {
    let ms = (LOCK_BASE_MS * (1u64 << attempt)).min(LOCK_MAX_MS);
    let d = Duration::from_millis(ms);
    let jitter_ms = rand::random::<u64>() % (d.as_millis() as u64);
    d + Duration::from_millis(jitter_ms)
}

pub fn is_lock_err(msg: &str) -> bool {
    let msg = msg.to_lowercase();
    msg.contains("lock") || msg.contains("busy") || msg.contains("conflict") || msg.contains("database is locked")
}
