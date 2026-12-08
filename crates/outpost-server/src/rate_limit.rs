//! Sliding-window rate limiters for auth/enrollment endpoints and bounded concurrent transfer slots.

use crate::error::{ServerError, ServerResult};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(15 * 60);
const MAX_BUCKETS: usize = 10_000;

struct Bucket {
    count: u32,
    until: Instant,
}

/// Bounded 15-minute bucket rate limiter matching `backend/rate-limit.ts`.
#[derive(Default)]
pub struct RateLimit {
    buckets: Mutex<HashMap<String, Bucket>>,
}

impl RateLimit {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn consume(&self, key: &str, limit: u32) -> ServerResult<()> {
        let now = Instant::now();
        let mut map = self.buckets.lock();
        if map.len() >= MAX_BUCKETS {
            map.retain(|_, b| b.until > now);
            if map.len() >= MAX_BUCKETS && !map.contains_key(key) {
                return Err(ServerError::too_many_requests(
                    "Too many requests. Please try again later.",
                ));
            }
        }
        let entry = map.entry(key.to_owned()).or_insert(Bucket {
            count: 0,
            until: now + WINDOW,
        });
        if entry.until <= now {
            entry.count = 0;
            entry.until = now + WINDOW;
        }
        if entry.count >= limit {
            return Err(ServerError::too_many_requests(
                "Too many attempts. Please try again in 15 minutes.",
            ));
        }
        entry.count += 1;
        Ok(())
    }
}

struct TransferState {
    counts: HashMap<String, usize>,
    total: usize,
}

/// Bounded concurrent transfer/preview slots (per-account and global) with RAII drop guard.
#[derive(Clone)]
pub struct TransferLimiter {
    inner: Arc<Mutex<TransferState>>,
    per_user: usize,
    global_limit: usize,
    message: &'static str,
}

pub struct TransferPermit {
    inner: Arc<Mutex<TransferState>>,
    user_id: String,
}

impl Drop for TransferPermit {
    fn drop(&mut self) {
        let mut state = self.inner.lock();
        state.total = state.total.saturating_sub(1);
        if let Some(c) = state.counts.get_mut(&self.user_id) {
            if *c <= 1 {
                state.counts.remove(&self.user_id);
            } else {
                *c -= 1;
            }
        }
    }
}

impl TransferLimiter {
    pub fn new(per_user: usize, global_limit: usize, message: &'static str) -> Self {
        Self {
            inner: Arc::new(Mutex::new(TransferState {
                counts: HashMap::new(),
                total: 0,
            })),
            per_user,
            global_limit,
            message,
        }
    }

    pub fn acquire(&self, user_id: &str) -> ServerResult<TransferPermit> {
        let mut state = self.inner.lock();
        let current = state.counts.get(user_id).copied().unwrap_or(0);
        if current >= self.per_user || state.total >= self.global_limit {
            return Err(ServerError::too_many_requests(self.message));
        }
        state.counts.insert(user_id.to_owned(), current + 1);
        state.total += 1;
        Ok(TransferPermit {
            inner: self.inner.clone(),
            user_id: user_id.to_owned(),
        })
    }
}
