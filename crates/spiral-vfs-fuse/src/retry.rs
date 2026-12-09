use std::future::Future;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackoffConfig {
    pub initial: Duration,
    pub max: Duration,
    pub max_attempts: usize,
}

impl Default for BackoffConfig {
    fn default() -> Self {
        Self {
            initial: Duration::from_millis(250),
            max: Duration::from_secs(10),
            max_attempts: 5,
        }
    }
}

pub async fn reconnect_with_backoff<T, E, F, Fut, P>(
    config: BackoffConfig,
    mut should_retry: P,
    mut operation: F,
) -> Result<T, E>
where
    F: FnMut(usize) -> Fut,
    Fut: Future<Output = Result<T, E>>,
    P: FnMut(&E) -> bool,
{
    let attempts = config.max_attempts.max(1);
    let mut delay = config.initial.min(config.max);
    for attempt in 1..=attempts {
        match operation(attempt).await {
            Ok(value) => return Ok(value),
            Err(err) if attempt < attempts && should_retry(&err) => {
                tokio::time::sleep(delay).await;
                delay = delay.saturating_mul(2).min(config.max);
            }
            Err(err) => return Err(err),
        }
    }
    unreachable!("attempts is always at least 1")
}
