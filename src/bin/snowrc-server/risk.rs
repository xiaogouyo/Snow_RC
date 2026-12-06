use super::*;
use std::{
    collections::HashMap,
    net::IpAddr,
    time::{Duration, Instant},
};

const WINDOW: Duration = Duration::from_secs(60);
const MAX_BUCKETS: usize = 8192;

pub fn guest_operation(request: &Request) -> bool {
    matches!(
        request,
        Request::Guest { .. }
            | Request::IssueCode
            | Request::CreateInvitation { .. }
            | Request::CancelCode
            | Request::JoinCode { .. }
            | Request::Devices
            | Request::Pending { ready: None }
            | Request::Decide { .. }
            | Request::Session { .. }
            | Request::InputPermission { .. }
            | Request::Offer { .. }
            | Request::Answer { .. }
            | Request::End { .. }
            | Request::AllowReconnect { .. }
            | Request::Reconnect { .. }
            | Request::Suspend { .. }
            | Request::PrepareUpdate
            | Request::UpdateWindow { .. }
            | Request::Ice { .. }
    )
}

pub fn client_ip(peer: IpAddr, headers: &HeaderMap, trusted: bool) -> IpAddr {
    if trusted && peer.is_loopback() {
        let mut values = headers.get_all("x-snowrc-client-ip").iter();
        if let Some(ip) = values
            .next()
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<IpAddr>().ok())
            && values.next().is_none()
        {
            return ip.to_canonical();
        }
    }
    peer.to_canonical()
}

pub fn network(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(ip) => IpAddr::V6((u128::from(ip) & (u128::MAX << 64)).into()),
        ip => ip,
    }
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
enum Action {
    All,
    Create,
    Code,
    Join,
    Relay,
}

#[derive(Hash, PartialEq, Eq)]
enum Key {
    Net(IpAddr, Action),
    Device([u8; 32], Action),
}

struct Bucket {
    started: Instant,
    used: u16,
}

#[derive(Default)]
pub struct Limiter {
    buckets: HashMap<Key, Bucket>,
    last_cleanup: Option<Instant>,
}

impl Limiter {
    fn take(&mut self, key: Key, limit: u16, now: Instant) -> bool {
        if !self.buckets.contains_key(&key) && self.buckets.len() >= MAX_BUCKETS {
            return false;
        }
        let bucket = self.buckets.entry(key).or_insert(Bucket {
            started: now,
            used: 0,
        });
        if now.duration_since(bucket.started) >= WINDOW {
            *bucket = Bucket {
                started: now,
                used: 0,
            };
        }
        if bucket.used >= limit {
            return false;
        }
        bucket.used += 1;
        true
    }

    pub fn allow(&mut self, ip: IpAddr, request: &Request, token: Option<&str>) -> bool {
        let now = Instant::now();
        if self
            .last_cleanup
            .is_none_or(|last| now.duration_since(last) >= WINDOW)
        {
            self.buckets
                .retain(|_, bucket| now.duration_since(bucket.started) < WINDOW);
            self.last_cleanup = Some(now);
        }
        let ip = network(ip);
        if !self.take(Key::Net(ip, Action::All), 1500, now) {
            return false;
        }
        let (action, ip_limit, token_limit) = match request {
            Request::Guest { .. } => (Action::Create, 12, 0),
            Request::IssueCode | Request::CreateInvitation { .. } => (Action::Code, 30, 6),
            Request::JoinCode { .. } => (Action::Join, 50, 10),
            Request::Ice { .. } => (Action::Relay, 60, 8),
            _ => return true,
        };
        if !self.take(Key::Net(ip, action), ip_limit, now) {
            return false;
        }
        if token_limit == 0 {
            return true;
        }
        let Some(token) = token.filter(|value| {
            value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
        }) else {
            return true;
        };
        self.take(
            Key::Device(Sha256::digest(token.as_bytes()).into(), action),
            token_limit,
            now,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visitor_limits_and_ipv6_prefixes() {
        let mut limiter = Limiter::default();
        let request = Request::Guest {
            name: "test".into(),
        };
        for index in 0..12 {
            assert!(limiter.allow(
                format!("2001:db8::{index:x}").parse().unwrap(),
                &request,
                None
            ));
        }
        assert!(!limiter.allow("2001:db8::ff".parse().unwrap(), &request, None));
        assert!(limiter.allow("2001:db8:0:1::1".parse().unwrap(), &request, None));
        let ip = "127.0.0.1".parse().unwrap();
        let token = "a".repeat(64);
        for _ in 0..6 {
            assert!(limiter.allow(ip, &Request::IssueCode, Some(&token)));
        }
        assert!(!limiter.allow(ip, &Request::IssueCode, Some(&token)));
    }

    #[test]
    fn forwarding_requires_explicit_local_proxy_trust() {
        let local = "127.0.0.1".parse().unwrap();
        let outside = "192.0.2.10".parse().unwrap();
        let public: IpAddr = "198.51.100.9".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("x-snowrc-client-ip", "198.51.100.9".parse().unwrap());
        assert_eq!(client_ip(local, &headers, false), local);
        assert_eq!(client_ip(outside, &headers, true), outside);
        assert_eq!(client_ip(local, &headers, true), public);
        headers.append("x-snowrc-client-ip", "198.51.100.1".parse().unwrap());
        assert_eq!(client_ip(local, &headers, true), local);
    }
}
