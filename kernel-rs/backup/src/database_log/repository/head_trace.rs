use aws_sdk_s3::{
    config::{
        ConfigBag, Intercept, RuntimeComponents,
        interceptors::{
            BeforeDeserializationInterceptorContextRef, BeforeTransmitInterceptorContextRef,
            FinalizerInterceptorContextRef,
        },
    },
    error::BoxError,
};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Debug, Default)]
struct Attempts {
    sent: usize,
    completed: usize,
    status: Option<u16>,
    request_id: Option<String>,
    last_dispatch: Option<Duration>,
    last_headers: Option<Duration>,
}

#[derive(Clone, Debug)]
pub(super) struct HeadTrace {
    start: Instant,
    attempts: Arc<Mutex<Attempts>>,
}

fn request_id(value: &str) -> Option<String> {
    (!value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:+/=".contains(&b)))
    .then(|| value.to_owned())
}

impl HeadTrace {
    pub(super) fn new() -> Self {
        Self {
            start: Instant::now(),
            attempts: Arc::default(),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Attempts> {
        self.attempts.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) async fn observe<T>(
        &self,
        method: &'static str,
        limit: Duration,
        call: impl Future<Output = T>,
    ) -> Result<T, tokio::time::error::Elapsed> {
        let result = tokio::time::timeout(limit, call).await;
        let elapsed = self.start.elapsed();
        if result.is_err() || elapsed >= limit / 2 {
            let a = self.state();
            let ms =
                |d: Option<Duration>| d.map_or_else(|| "-".into(), |v| v.as_millis().to_string());
            let status = a.status.map_or_else(|| "-".into(), |s| s.to_string());
            let id = a.request_id.as_deref().unwrap_or("-");
            eprintln!(
                "S3 database head method={method} timeout={} elapsed_ms={} limit_ms={} dispatches={} completed_attempts={} last_dispatch_ms={} last_headers_ms={} last_status={status} last_request_id={id}",
                result.is_err(),
                elapsed.as_millis(),
                limit.as_millis(),
                a.sent,
                a.completed,
                ms(a.last_dispatch),
                ms(a.last_headers),
            );
        }
        result
    }
}

impl Intercept for HeadTrace {
    fn name(&self) -> &'static str {
        "database head timing"
    }

    fn read_before_transmit(
        &self,
        _: &BeforeTransmitInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        let mut a = self.state();
        a.sent += 1;
        a.last_dispatch = Some(self.start.elapsed());
        a.last_headers = None;
        a.status = None;
        a.request_id = None;
        Ok(())
    }

    fn read_after_transmit(
        &self,
        context: &BeforeDeserializationInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        let response = context.response();
        let mut a = self.state();
        a.last_headers = Some(self.start.elapsed());
        a.status = Some(response.status().as_u16());
        a.request_id = response
            .headers()
            .get("x-amz-request-id")
            .and_then(request_id);
        Ok(())
    }

    fn read_after_attempt(
        &self,
        _: &FinalizerInterceptorContextRef<'_>,
        _: &RuntimeComponents,
        _: &mut ConfigBag,
    ) -> Result<(), BoxError> {
        self.state().completed += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_short_request_ids_reach_logs() {
        assert_eq!(request_id("txg123-0042").as_deref(), Some("txg123-0042"));
        for value in ["", "id\nextra", "id value", &"x".repeat(129)] {
            assert_eq!(request_id(value), None);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn observation_preserves_the_outer_deadline() {
        let trace = HeadTrace::new();
        let before = tokio::time::Instant::now();
        let limit = Duration::from_secs(4);
        assert!(
            trace
                .observe("GET", limit, std::future::pending::<()>())
                .await
                .is_err()
        );
        assert_eq!(before.elapsed(), limit);
        assert_eq!(trace.observe("PUT", limit, async { 7 }).await.unwrap(), 7);
    }
}
