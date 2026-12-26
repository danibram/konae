use std::{
    collections::HashMap,
    net::{IpAddr, Ipv6Addr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::http::HeaderMap;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub const ANONYMOUS_ACTIONS: u32 = 30;
pub const ANONYMOUS_ACTIONS_PERIOD: Duration = Duration::from_secs(10);
pub const SIGNED_IN_ACTIONS: u32 = 120;
pub const SIGNED_IN_ACTIONS_PERIOD: Duration = Duration::from_secs(10);
pub const STATEMENTS_PER_DEPLOYMENT: usize = 4;
pub const STATEMENTS_PER_INSTALLATION: usize = 64;
pub const STATEMENT_WAIT: Duration = Duration::from_secs(2);
const MAX_TRACKED_DEPLOYMENTS: usize = 10_000;

#[derive(Debug)]
pub struct Busy(pub Duration);

impl std::fmt::Display for Busy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("rate-limited")
    }
}

impl std::error::Error for Busy {}
pub const REGISTRATIONS: u32 = 10;
pub const REGISTRATIONS_PERIOD: Duration = Duration::from_secs(60 * 60);
pub const AUTH_CLIENT_ATTEMPTS: u32 = 10;
pub const AUTH_EMAIL_ATTEMPTS: u32 = 5;
pub const AUTH_ATTEMPTS_PERIOD: Duration = Duration::from_secs(60);
pub const AUTH_EMAIL_FAILURES: u32 = 100;
pub const AUTH_CLIENT_EMAIL_FAILURES: u32 = 20;
pub const AUTH_FAILURES_PERIOD: Duration = Duration::from_secs(60 * 60);
pub const API_KEY_FAILURES: u32 = 10;
pub const API_KEY_FAILURES_PERIOD: Duration = Duration::from_secs(60);
const MAX_TRACKED_CLIENTS: usize = 10_000;

pub struct RateLimiter {
    capacity: f64,
    per_second: f64,
    max_keys: usize,
    buckets: Mutex<HashMap<String, Bucket>>,
}

struct Bucket {
    tokens: f64,
    updated: Instant,
}

impl RateLimiter {
    pub fn new(capacity: u32, period: Duration, max_keys: usize) -> Self {
        Self {
            capacity: capacity as f64,
            per_second: capacity as f64 / period.as_secs_f64(),
            max_keys,
            buckets: Mutex::new(HashMap::new()),
        }
    }

    pub fn check(&self, key: &str) -> Result<(), Duration> {
        self.check_at(key, Instant::now())
    }

    fn check_at(&self, key: &str, now: Instant) -> Result<(), Duration> {
        self.check_units(key, 1, now)
    }

    pub(crate) fn check_units(&self, key: &str, units: u32, now: Instant) -> Result<(), Duration> {
        let mut buckets = self.buckets.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if !buckets.contains_key(key) && buckets.len() >= self.max_keys {
            self.evict(&mut buckets, now);
        }
        let bucket = buckets.entry(key.to_owned()).or_insert(Bucket {
            tokens: self.capacity,
            updated: now,
        });
        bucket.tokens = self.refilled(bucket, now);
        bucket.updated = now;
        self.require_units(bucket.tokens, units)?;
        bucket.tokens -= f64::from(units);
        Ok(())
    }

    fn peek_at(&self, key: &str, now: Instant) -> Result<(), Duration> {
        self.peek_units(key, 1, now)
    }

    pub(crate) fn peek_units(&self, key: &str, units: u32, now: Instant) -> Result<(), Duration> {
        let buckets = self.buckets.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let available = buckets.get(key).map_or(self.capacity, |bucket| self.refilled(bucket, now));
        self.require_units(available, units)
    }

    fn require_units(&self, tokens: f64, units: u32) -> Result<(), Duration> {
        let needed = f64::from(units);
        if tokens >= needed {
            Ok(())
        } else {
            Err(Duration::from_secs_f64((needed - tokens) / self.per_second))
        }
    }

    fn refilled(&self, bucket: &Bucket, now: Instant) -> f64 {
        let elapsed = now.saturating_duration_since(bucket.updated).as_secs_f64();
        (bucket.tokens + elapsed * self.per_second).min(self.capacity)
    }

    fn evict(&self, buckets: &mut HashMap<String, Bucket>, now: Instant) {
        buckets.retain(|_, bucket| self.refilled(bucket, now) < self.capacity);
        if buckets.len() < self.max_keys {
            return;
        }
        let count = self.max_keys.div_ceil(4);
        if count == 0 { return; }
        let (cutoff, last_key) = {
            let mut ages = buckets.iter().map(|(key, bucket)| (bucket.updated, key.as_str())).collect::<Vec<_>>();
            let (_, (updated, key), _) = ages.select_nth_unstable(count - 1);
            (*updated, (*key).to_owned())
        };
        buckets.retain(|key, bucket| (bucket.updated, key.as_str()) > (cutoff, last_key.as_str()));
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.buckets.lock().unwrap().len()
    }
}

pub struct Guards {
    pub(crate) action_commits: crate::actions::group_commit::Queues,
    pub anonymous_actions: RateLimiter,
    pub signed_in_actions: RateLimiter,
    pub registrations: RateLimiter,
    auth_clients: RateLimiter,
    auth_client_emails: RateLimiter,
    auth_email_failures: RateLimiter,
    auth_client_email_failures: RateLimiter,
    api_key_failures: RateLimiter,
    trusted_proxies: Vec<IpAddr>,
    statement_wait: Duration,
    statements: Mutex<HashMap<String, Arc<Semaphore>>>,
    function_write_slots: Mutex<HashMap<String, Arc<Semaphore>>>,
    installation_statements: Arc<Semaphore>,
    asset_downloads: Mutex<HashMap<String, Arc<Semaphore>>>,
    installation_downloads: Arc<Semaphore>,
}

#[derive(Debug)]
pub struct StatementPermit {
    _deployment: OwnedSemaphorePermit,
    _installation: OwnedSemaphorePermit,
}

pub(crate) fn action_principal(app: &str, user: &str) -> String {
    format!("runtime:{app}:{user}")
}

impl Guards {
    pub(crate) fn check_action(
        &self, app: &str, user: Option<&str>, client: impl FnOnce() -> IpAddr,
    ) -> Result<(), Duration> {
        match user {
            Some(user) => self.signed_in_actions.check(&action_principal(app, user)),
            None => self.anonymous_actions.check(&format!("{app}|{}", client_key(client()))),
        }
    }
    pub fn new(trusted_proxies: Vec<IpAddr>) -> Self {
        Self {
            action_commits: Default::default(),
            anonymous_actions: RateLimiter::new(
                ANONYMOUS_ACTIONS,
                ANONYMOUS_ACTIONS_PERIOD,
                MAX_TRACKED_CLIENTS,
            ),
            signed_in_actions: RateLimiter::new(
                SIGNED_IN_ACTIONS,
                SIGNED_IN_ACTIONS_PERIOD,
                MAX_TRACKED_CLIENTS,
            ),
            registrations: RateLimiter::new(
                REGISTRATIONS,
                REGISTRATIONS_PERIOD,
                MAX_TRACKED_CLIENTS,
            ),
            auth_clients: RateLimiter::new(
                AUTH_CLIENT_ATTEMPTS,
                AUTH_ATTEMPTS_PERIOD,
                MAX_TRACKED_CLIENTS,
            ),
            auth_client_emails: RateLimiter::new(
                AUTH_EMAIL_ATTEMPTS,
                AUTH_ATTEMPTS_PERIOD,
                MAX_TRACKED_CLIENTS,
            ),
            auth_email_failures: RateLimiter::new(
                AUTH_EMAIL_FAILURES,
                AUTH_FAILURES_PERIOD,
                MAX_TRACKED_CLIENTS,
            ),
            auth_client_email_failures: RateLimiter::new(
                AUTH_CLIENT_EMAIL_FAILURES,
                AUTH_FAILURES_PERIOD,
                MAX_TRACKED_CLIENTS,
            ),
            api_key_failures: RateLimiter::new(
                API_KEY_FAILURES,
                API_KEY_FAILURES_PERIOD,
                MAX_TRACKED_CLIENTS,
            ),
            trusted_proxies,
            statement_wait: STATEMENT_WAIT,
            statements: Mutex::new(HashMap::new()),
            asset_downloads: Mutex::new(HashMap::new()),
            installation_downloads: Arc::new(Semaphore::new(32)),
            function_write_slots: Mutex::new(HashMap::new()),
            installation_statements: Arc::new(Semaphore::new(STATEMENTS_PER_INSTALLATION)),
        }
    }

    pub fn with_statement_wait(mut self, wait: Duration) -> Self {
        self.statement_wait = wait;
        self
    }

    pub fn function_write_worker_cap(app_slots: usize) -> usize {
        (app_slots / 2).clamp(1, 4)
    }

    pub async fn function_write_worker_permit(
        &self,
        deployment: &str,
        app_slots: usize,
        deadline: tokio::time::Instant,
    ) -> Result<OwnedSemaphorePermit, &'static str> {
        let cap = Self::function_write_worker_cap(app_slots);
        let slots = self.function_write_slots(deployment, cap);
        tokio::time::timeout_at(deadline, slots.acquire_owned())
            .await
            .map_err(|_| "deadline_exceeded")?
            .map_err(|_| "function.capacity")
    }

    fn function_write_slots(&self, deployment: &str, cap: usize) -> Arc<Semaphore> {
        let mut slots = self.function_write_slots.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = slots.get(deployment) { return existing.clone(); }
        if slots.len() >= MAX_TRACKED_DEPLOYMENTS {
            slots.retain(|_, semaphore| Arc::strong_count(semaphore) > 1);
        }
        let created = Arc::new(Semaphore::new(cap));
        slots.insert(deployment.to_owned(), created.clone());
        created
    }

    pub(crate) async fn asset_permit(&self, app: &str) -> Option<(OwnedSemaphorePermit, OwnedSemaphorePermit)> {
        let slots = {
            let mut active = self.asset_downloads.lock().unwrap_or_else(|p| p.into_inner());
            if active.len() >= MAX_TRACKED_DEPLOYMENTS {
                active.retain(|_, semaphore| Arc::strong_count(semaphore) > 1);
            }
            active.entry(app.to_owned()).or_insert_with(|| Arc::new(Semaphore::new(6))).clone()
        };
        let deadline = tokio::time::Instant::now() + self.statement_wait;
        let local = tokio::time::timeout_at(deadline, slots.acquire_owned()).await.ok()?.ok()?;
        let global = tokio::time::timeout_at(deadline, self.installation_downloads.clone().acquire_owned()).await.ok()?.ok()?;
        Some((local, global))
    }

    pub async fn statement_permit(&self, deployment: &str) -> Result<StatementPermit, Duration> {
        let slots = self.statement_slots(deployment);
        let deadline = tokio::time::Instant::now() + self.statement_wait;
        let deployment = tokio::time::timeout_at(deadline, slots.acquire_owned())
.await.map_err(|_| self.statement_wait)?.map_err(|_| self.statement_wait)?;
        let installation = tokio::time::timeout_at(
            deadline,
            self.installation_statements.clone().acquire_owned(),
).await.map_err(|_| self.statement_wait)?.map_err(|_| self.statement_wait)?;
        Ok(StatementPermit {
            _deployment: deployment,
            _installation: installation,
        })
    }

    fn statement_slots(&self, deployment: &str) -> Arc<Semaphore> {
        let mut slots = self.statements.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = slots.get(deployment) { return existing.clone(); }
        if slots.len() >= MAX_TRACKED_DEPLOYMENTS {
            slots.retain(|_, semaphore| Arc::strong_count(semaphore) > 1);
        }
        slots
            .entry(deployment.to_owned())
            .or_insert_with(|| Arc::new(Semaphore::new(STATEMENTS_PER_DEPLOYMENT)))
            .clone()
    }

    #[cfg(test)]
    fn tracked_statements(&self) -> usize {
        self.statements.lock().unwrap().len()
    }

    pub fn auth_attempt(&self, scope: &str, client: IpAddr, email: &str) -> Result<(), Duration> {
        self.auth_attempt_at(scope, client, email, Instant::now())
    }

    fn auth_attempt_at(
        &self,
        scope: &str,
        client: IpAddr,
        email: &str,
        now: Instant,
    ) -> Result<(), Duration> {
        let client = client_key(client);
        let email = email_key(email);
        self.auth_clients.check_at(&format!("{scope}|{client}"), now)?;
        self.auth_client_emails.check_at(&format!("{scope}|{email}|{client}"), now)?;
        self.auth_email_failures
            .peek_at(&format!("{scope}|{email}"), now)
    }

    pub fn auth_failed(&self, scope: &str, client: IpAddr, email: &str) {
        self.auth_failed_at(scope, client, email, Instant::now());
    }

    fn auth_failed_at(&self, scope: &str, client: IpAddr, email: &str, now: Instant) {
        let email = email_key(email);
        let share = format!("{scope}|{email}|{}", client_key(client));
        if self
            .auth_client_email_failures
.check_at(&share, now).is_ok() { let _ = self.auth_email_failures.check_at(&format!("{scope}|{email}"), now);
        }
    }

    pub fn key_attempt(&self, scope: &str, client: IpAddr) -> Result<(), Duration> {
        self.api_key_failures
            .peek_at(&format!("{scope}|{}", client_key(client)), Instant::now())
    }

    pub fn key_failed(&self, scope: &str, client: IpAddr) {
        let _ = self.api_key_failures.check(&format!("{scope}|{}", client_key(client)));
    }

    pub fn client_ip(&self, peer: Option<SocketAddr>, headers: &HeaderMap) -> IpAddr {
        let peer = peer.map(|address| address.ip().to_canonical()).unwrap_or(IpAddr::V6(Ipv6Addr::UNSPECIFIED));
        if !self.trusted_proxies.contains(&peer) {
            return peer;
        }
        let forwarded = headers
            .get_all("x-forwarded-for")
            .iter()
.filter_map(|value| value.to_str().ok()).flat_map(|value| value.split(',')).map(str::trim).collect::<Vec<_>>();
        let mut client = peer;
        for entry in forwarded.into_iter().rev() {
            let Ok(address) = entry.parse::<IpAddr>().map(|address| address.to_canonical()) else { break;
            };
            client = address;
            if !self.trusted_proxies.contains(&address) {
                break;
            }
        }
        client
    }
}

fn email_key(email: &str) -> String {
    let email = email.trim().to_lowercase();
    let mut end = email.len().min(254);
    while !email.is_char_boundary(end) {
        end -= 1;
    }
    email[..end].to_owned()
}

pub fn client_key(address: IpAddr) -> String {
    match address {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => {
            let s = v6.segments();
            format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
        }
    }
}

pub fn registration_key(address: IpAddr) -> String {
    match address {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => {
            let s = v6.segments();
            format!("{:x}:{:x}:{:x}::/48", s[0], s[1], s[2])
        }
    }
}

pub fn trusted_proxies(value: &str) -> anyhow::Result<Vec<IpAddr>> {
    value
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            entry
                .parse::<IpAddr>()
                .map(|address| address.to_canonical())
                .map_err(|_| {
                    anyhow::anyhow!("KONAE_TRUSTED_PROXIES entry {entry} is not an IP address.")
                })
        })
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn buckets_refuse_after_capacity_and_refill_over_time() {
        let limiter = RateLimiter::new(30, Duration::from_secs(10), 100);
        let start = Instant::now();
        for _ in 0..30 {
            assert!(limiter.check_at("a", start).is_ok());
        }
        let wait = limiter.check_at("a", start).unwrap_err();
        assert!(wait > Duration::ZERO && wait <= Duration::from_secs(1));
        assert!(limiter.check_at("b", start).is_ok(), "other keys keep their own bucket");
        assert!(limiter.check_at("a", start + Duration::from_millis(350)).is_ok());
        assert!(limiter.check_at("a", start + Duration::from_millis(350)).is_err());
    }

    #[test]
    fn the_limiter_never_tracks_more_than_its_key_limit() {
        let limiter = RateLimiter::new(2, Duration::from_secs(10), 8);
        let start = Instant::now();
        for i in 0..100 {
            let _ = limiter.check_at(&format!("busy-{i}"), start);
            assert!(limiter.len() <= 8);
        }
        let later = start + Duration::from_secs(60);
        limiter.check_at("fresh", later).unwrap();
        assert_eq!(limiter.len(), 1);
    }

    #[test]
    fn eviction_preserves_the_newest_buckets_and_breaks_ties_by_key() {
        let start = Instant::now();
        for limit in [1, 2, 4, 5, 7, 11, 64, 101] {
            for groups in [1, 3, 17] {
                let limiter = RateLimiter::new(1, Duration::from_secs(60), limit);
                let mut expected = Vec::new();
                for i in (0..limit).rev() {
                    let key = format!("client-{i}");
                    let updated = start + Duration::from_millis((i % groups) as u64);
                    limiter.check_at(&key, updated).unwrap();
                    expected.push((updated, key));
                }
                expected.sort();
                let now = start + Duration::from_secs(1);
                limiter.check_at("new", now).unwrap();
                let removed = limit.div_ceil(4);
                assert_eq!(limiter.len(), limit - removed + 1);
                for (rank, (updated, key)) in expected.iter().enumerate() {
                    let result = limiter.peek_at(key, now);
                    if rank < removed {
                        assert_eq!(result, Ok(()));
                    } else {
                        let wait = result.unwrap_err();
                        assert!(wait.abs_diff(Duration::from_secs(60) - (now - *updated)) < Duration::from_micros(1));
                    }
                }
            }
        }
    }

    #[test]
    fn a_refilled_bucket_makes_room_without_discarding_active_clients() {
        let limiter = RateLimiter::new(1, Duration::from_secs(60), 8);
        let start = Instant::now();
        let now = start + Duration::from_secs(60);
        limiter.check_at("expired", start).unwrap();
        for i in 0..7 {
            limiter.check_at(&i.to_string(), now).unwrap();
        }
        limiter.check_at("new", now).unwrap();
        assert_eq!(limiter.len(), 8);
        assert!(limiter.peek_at("expired", now).is_ok());
        for i in 0..7 {
            assert_eq!(limiter.peek_at(&i.to_string(), now), Err(Duration::from_secs(60)));
        }
    }

    #[test]
    #[ignore = "measures admitting one new client at the tracking limit"]
    fn bench_round3_throttle() {
        for (case, limit, groups, expired) in [
            ("small", 32, 32, false),
            ("refilled", MAX_TRACKED_CLIENTS, 1, true),
            ("tied", MAX_TRACKED_CLIENTS, 1, false),
            ("active", MAX_TRACKED_CLIENTS, MAX_TRACKED_CLIENTS, false),
        ] {
            let keys = (0..limit).map(|i| format!("app|client-{i:05}@example.org|192.0.2.1")).collect::<Vec<_>>();
            let start = Instant::now();
            let now = start + Duration::from_secs(if expired { 61 } else { 1 });
            let mut samples = Vec::new();
            for run in 0..56 {
                let limiter = RateLimiter::new(1, Duration::from_secs(60), limit);
                for (i, key) in keys.iter().enumerate() {
                    limiter.check_at(key, start + Duration::from_micros((i % groups) as u64)).unwrap();
                }
                let timer = Instant::now();
                let result = limiter.check_at("new", now);
                let elapsed = timer.elapsed().as_nanos();
                result.unwrap();
                assert_eq!(limiter.len(), if expired { 1 } else { limit - limit.div_ceil(4) + 1 });
                assert!(limiter.peek_at(&keys[0], now).is_ok());
                assert_eq!(limiter.peek_at(keys.last().unwrap(), now).is_ok(), expired);
                if run >= 5 { samples.push(elapsed); }
            }
            samples.sort_unstable();
            eprintln!("throttle case={case} n=51 p50={} p95={} ns", samples[25], samples[48]);
        }
    }

    #[test]
    fn forwarded_addresses_count_only_behind_a_configured_proxy() {
        let proxy: SocketAddr = "10.0.0.2:5000".parse().unwrap();
        let direct: SocketAddr = "203.0.113.9:5000".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", HeaderValue::from_static("6.6.6.6, 198.51.100.7"));

        let untrusting = Guards::new(Vec::new());
        assert_eq!(untrusting.client_ip(Some(proxy), &headers), proxy.ip());

        let guards = Guards::new(trusted_proxies("10.0.0.2, 10.0.0.3").unwrap());
        assert_eq!(guards.client_ip(Some(direct), &headers), direct.ip());
        assert_eq!(guards.client_ip(Some(proxy), &headers), "198.51.100.7".parse::<IpAddr>().unwrap());
        headers.insert("x-forwarded-for", HeaderValue::from_static("6.6.6.6, 198.51.100.7, 10.0.0.3"));
        assert_eq!(guards.client_ip(Some(proxy), &headers), "198.51.100.7".parse::<IpAddr>().unwrap());
        headers.insert("x-forwarded-for", HeaderValue::from_static("garbage"));
        assert_eq!(guards.client_ip(Some(proxy), &headers), proxy.ip());
        assert_eq!(guards.client_ip(Some(proxy), &HeaderMap::new()), proxy.ip());
        assert!(trusted_proxies("10.0.0.0/8").is_err());
        assert_eq!(client_key("2001:db8:1:2:aaaa::1".parse().unwrap()), client_key("2001:db8:1:2:bbbb::9".parse().unwrap()));
    }

    #[test]
    fn registrations_group_ipv6_clients_by_48() {
        let key = |text: &str| registration_key(text.parse().unwrap());
        assert_eq!(key("2001:db8:1:2::1"), key("2001:db8:1:ffff::9"));
        assert_ne!(key("2001:db8:1::1"), key("2001:db8:2::1"));
        assert_eq!(key("192.0.2.4"), "192.0.2.4");
    }

    #[test]
    fn auth_attempts_are_limited_per_client_and_per_email_from_that_client() {
        let guards = Guards::new(Vec::new());
        let client: IpAddr = "192.0.2.1".parse().unwrap();
        for i in 0..AUTH_CLIENT_ATTEMPTS {
            assert!(guards.auth_attempt("app", client, &format!("user{i}@example.test")).is_ok());
        }
        let wait = guards.auth_attempt("app", client, "other@example.test").unwrap_err();
        assert!(wait > Duration::ZERO && wait <= AUTH_ATTEMPTS_PERIOD);
        assert!(guards.auth_attempt("other-app", client, "user0@example.test").is_ok(), "each app has its own buckets");

        let other: IpAddr = "198.51.100.1".parse().unwrap();
        for _ in 0..AUTH_EMAIL_ATTEMPTS {
            assert!(guards.auth_attempt("app", other, "Victim@Example.test").is_ok());
        }
        assert!(guards.auth_attempt("app", other, " victim@example.test").is_err(), "one email from one client shares a bucket");
        let fresh: IpAddr = "203.0.113.1".parse().unwrap();
        assert!(guards.auth_attempt("app", fresh, "victim@example.test").is_ok(), "another client keeps its own bucket");
    }

    #[test]
    fn one_client_failing_cannot_lock_the_owner_out_from_another_address() {
        let guards = Guards::new(Vec::new());
        let attacker: IpAddr = "198.51.100.66".parse().unwrap();
        let victim: IpAddr = "203.0.113.7".parse().unwrap();
        let email = "victim@example.test";
        let start = Instant::now();
        let mut refused = 0;
        for second in 0..2 * 60 * 60 {
            let now = start + Duration::from_secs(second);
            match guards.auth_attempt_at("owner", attacker, email, now) {
                Ok(()) => guards.auth_failed_at("owner", attacker, email, now),
                Err(_) => refused += 1,
            }
        }
        assert!(refused > 0, "the attacker is throttled");
        let later = start + Duration::from_secs(2 * 60 * 60);
        for _ in 0..AUTH_EMAIL_ATTEMPTS {
            assert!(guards.auth_attempt_at("owner", victim, email, later).is_ok(), "the victim signs in from its own address");
        }
    }

    #[test]
    fn failures_from_many_addresses_pause_logins_for_that_email() {
        let guards = Guards::new(Vec::new());
        let email = "victim@example.test";
        let now = Instant::now();
        let mut addresses = (1..=255).map(|i| format!("198.51.100.{i}").parse::<IpAddr>().unwrap());
        let mut failures = 0;
        while failures < AUTH_EMAIL_FAILURES {
            let address = addresses.next().unwrap();
            for _ in 0..AUTH_EMAIL_ATTEMPTS {
                guards.auth_attempt_at("app", address, email, now).unwrap();
                guards.auth_failed_at("app", address, email, now);
                failures += 1;
            }
        }
        let fresh: IpAddr = "203.0.113.9".parse().unwrap();
        let wait = guards.auth_attempt_at("app", fresh, email, now).unwrap_err();
        assert!(wait > Duration::ZERO && wait <= AUTH_FAILURES_PERIOD);
        assert!(guards.auth_attempt_at("app", fresh, "someone@example.test", now).is_ok(), "other emails are unaffected");
        assert!(guards.auth_attempt_at("owner", fresh, email, now).is_ok(), "each scope counts separately");
        let later = now + AUTH_FAILURES_PERIOD / AUTH_EMAIL_FAILURES + Duration::from_millis(10);
        assert!(guards.auth_attempt_at("app", fresh, email, later).is_ok(), "the count refills over time");
    }

    #[test]
    fn successful_logins_never_use_up_the_shared_failure_count() {
        let guards = Guards::new(Vec::new());
        let start = Instant::now();
        for i in 0..1000 {
            let address: IpAddr = format!("10.0.{}.{}", i / 250, i % 250 + 1).parse().unwrap();
            guards.auth_attempt_at("app", address, "busy@example.test", start).unwrap();
        }
    }

    #[test]
    fn failed_api_keys_use_up_the_client_bucket_before_any_lookup() {
        let guards = Guards::new(Vec::new());
        let client: IpAddr = "198.51.100.7".parse().unwrap();
        for _ in 0..API_KEY_FAILURES {
            assert!(guards.key_attempt("app", client).is_ok());
            guards.key_failed("app", client);
        }
        let wait = guards.key_attempt("app", client).unwrap_err();
        assert!(wait > Duration::ZERO && wait <= API_KEY_FAILURES_PERIOD);
        assert!(guards.key_attempt("app", "198.51.100.8".parse().unwrap()).is_ok(), "another client keeps its own bucket");
        assert!(guards.key_attempt("other-app", client).is_ok(), "each Deployment counts separately");
        let busy: IpAddr = "198.51.100.9".parse().unwrap();
        for _ in 0..1000 {
            assert!(guards.key_attempt("app", busy).is_ok(), "presenting a valid key takes nothing");
        }
    }

    #[tokio::test]
    async fn a_busy_asset_origin_leaves_room_for_other_apps_and_sql() {
        let guards = Guards::new(Vec::new()).with_statement_wait(Duration::from_millis(10));
        let mut held = Vec::new();
        for _ in 0..6 {
            held.push(guards.asset_permit("busy").await.unwrap());
        }
        assert!(guards.asset_permit("busy").await.is_none());
        assert!(guards.asset_permit("other").await.is_some());
        assert!(guards.statement_permit("busy").await.is_ok());
        held.pop();
        assert!(guards.asset_permit("busy").await.is_some());
    }

    #[tokio::test]
    async fn a_deployment_runs_four_statements_at_once_and_refuses_a_fifth_after_the_wait() {
        let guards = Guards::new(Vec::new()).with_statement_wait(Duration::from_millis(60));
        let mut held = Vec::new();
        for _ in 0..STATEMENTS_PER_DEPLOYMENT {
            held.push(guards.statement_permit("app").await.unwrap());
        }
        let started = Instant::now();
        let wait = guards.statement_permit("app").await.unwrap_err();
        assert!(started.elapsed() >= Duration::from_millis(60), "the call waits before it is refused");
        assert!(wait > Duration::ZERO);
        assert!(guards.statement_permit("other-app").await.is_ok(), "each Deployment has its own slots");
    }

    #[tokio::test]
    async fn the_installation_caps_sql_across_deployments_and_releases_both_slots() {
        let guards = Guards::new(Vec::new()).with_statement_wait(Duration::from_millis(10));
        let mut held = Vec::new();
        for index in 0..STATEMENTS_PER_INSTALLATION {
            held.push(guards.statement_permit(&format!("app-{index}")).await.unwrap());
        }
        assert!(guards.statement_permit("another-app").await.is_err());
        drop(held.pop());
        assert!(guards.statement_permit("another-app").await.is_ok());
    }

    #[tokio::test]
    async fn releasing_a_permit_lets_the_next_statement_through() {
        let guards = Guards::new(Vec::new()).with_statement_wait(Duration::from_millis(60));
        let mut held = Vec::new();
        for _ in 0..STATEMENTS_PER_DEPLOYMENT {
            held.push(guards.statement_permit("app").await.unwrap());
        }
        assert!(guards.statement_permit("app").await.is_err());
        drop(held.pop());
        assert!(guards.statement_permit("app").await.is_ok());
    }

    #[tokio::test]
    async fn idle_statement_slots_are_dropped_at_the_size_limit_and_busy_ones_are_kept() {
        let guards = Guards::new(Vec::new());
        let busy = guards.statement_permit("busy").await.unwrap();
        for i in 0..MAX_TRACKED_DEPLOYMENTS * 2 {
            drop(guards.statement_permit(&format!("app-{i}")).await.unwrap());
            assert!(guards.tracked_statements() <= MAX_TRACKED_DEPLOYMENTS);
        }
        let mut held = vec![busy];
        for _ in 1..STATEMENTS_PER_DEPLOYMENT {
            held.push(guards.statement_permit("busy").await.unwrap());
        }
        assert!(
            guards
                .with_statement_wait(Duration::from_millis(10))
.statement_permit("busy").await.is_err(), "a Deployment with statements running keeps its slots");
    }

    #[test]
    fn function_write_worker_cap_reserves_worker_headroom_for_reads() {
        assert_eq!(Guards::function_write_worker_cap(1), 1);
        assert_eq!(Guards::function_write_worker_cap(2), 1);
        assert_eq!(Guards::function_write_worker_cap(4), 2);
        assert_eq!(Guards::function_write_worker_cap(6), 3);
        assert_eq!(Guards::function_write_worker_cap(8), 4);
        assert_eq!(Guards::function_write_worker_cap(10), 4);
        assert_eq!(Guards::function_write_worker_cap(16), 4);
    }

    #[tokio::test]
    async fn function_write_worker_permits_bound_concurrent_mutations_per_deployment() {
        let guards = Guards::new(Vec::new());
        let deadline = tokio::time::Instant::now() + Duration::from_millis(40);
        let first = guards.function_write_worker_permit("app", 4, deadline).await.unwrap();
        let second = guards.function_write_worker_permit("app", 4, deadline).await.unwrap();
        let blocked = guards.function_write_worker_permit("app", 4, tokio::time::Instant::now() + Duration::from_millis(25)).await;
        assert_eq!(blocked.unwrap_err(), "deadline_exceeded");
        assert!(
            guards
.function_write_worker_permit("other-app", 4, deadline).await.is_ok(), "another Deployment has its own write-worker gate");
        drop(first);
        assert!(
            guards
                .function_write_worker_permit(
                    "app",
                    4,
                    tokio::time::Instant::now() + Duration::from_millis(40),
).await.is_ok(), "releasing a write permit wakes the next mutating Function");
        drop(second);
    }
}
