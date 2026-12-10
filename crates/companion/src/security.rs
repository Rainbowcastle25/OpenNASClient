use std::{
    collections::{HashMap, VecDeque},
    net::IpAddr,
};

use argon2::{Argon2, password_hash::phc};
use opennas_core::{ContentHash, Secret, StreamingHasher, pairing::PairingToken};
use rand::CryptoRng;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha_crypt::{PasswordHasher, PasswordVerifier, ShaCrypt};
use subtle::{ConditionallySelectable, ConstantTimeEq};
use time::{Duration, OffsetDateTime};

pub(crate) const SETUP_TTL: Duration = Duration::minutes(15);
const LINK_TTL: Duration = Duration::minutes(5);
const SESSION_IDLE: Duration = Duration::hours(12);
const CLAIM_WINDOW: Duration = Duration::minutes(1);
const LOGIN_WINDOW: Duration = Duration::minutes(15);

pub(crate) fn link_ttl() -> Duration {
    link_ttl_from(|name| std::env::var(name).ok())
}

/// Release builds ignore the override; only the `test-ttl` Gate P image honours it.
fn link_ttl_from(lookup: impl Fn(&str) -> Option<String>) -> Duration {
    #[cfg(feature = "test-ttl")]
    if let Some(seconds) =
        lookup("OPENNAS_TOKEN_TTL_SECS").and_then(|value| value.parse::<u32>().ok())
    {
        return Duration::seconds(i64::from(seconds));
    }
    #[cfg(not(feature = "test-ttl"))]
    let _ = lookup;
    LINK_TTL
}

#[derive(Debug, Clone)]
pub(crate) struct PasswordHash(Secret<String>);

impl PasswordHash {
    pub(crate) fn admin(password: &Secret<String>, rng: &mut impl CryptoRng) -> Option<Self> {
        Argon2::default()
            .hash_password_with_salt(password.expose().as_bytes(), &random_bytes::<16>(rng))
            .ok()
            .map(|hash| Self(Secret::new(hash.to_string())))
    }

    pub(crate) fn verify_admin(&self, password: &Secret<String>) -> bool {
        phc::PasswordHash::new(self.0.expose()).is_ok_and(|hash| {
            Argon2::default()
                .verify_password(password.expose().as_bytes(), &hash)
                .is_ok()
        })
    }

    pub(crate) fn device(password: &str, rng: &mut impl CryptoRng) -> Option<Self> {
        // SHA-crypt encodes the salt itself. Twelve bytes encode to its 16-character limit.
        let salt = random_bytes::<12>(rng);
        ShaCrypt::default()
            .hash_password_with_salt(password.as_bytes(), &salt)
            .ok()
            .map(|hash| Self(Secret::new(hash.to_string())))
    }

    pub(crate) fn expose(&self) -> &str {
        self.0.expose()
    }
}

impl Serialize for PasswordHash {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.expose())
    }
}

impl<'de> Deserialize<'de> for PasswordHash {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(|hash| Self(Secret::new(hash)))
    }
}

pub(crate) fn random_bytes<const N: usize>(rng: &mut impl CryptoRng) -> [u8; N] {
    let mut bytes = [0; N];
    rng.fill_bytes(&mut bytes);
    bytes
}

pub(crate) fn cookie_token(rng: &mut impl CryptoRng) -> Secret<String> {
    let bytes = Secret::new(random_bytes::<32>(rng));
    Secret::new(hex::encode(bytes.expose()))
}

pub(crate) fn digest(data: &[u8]) -> ContentHash {
    let mut hasher = StreamingHasher::new();
    hasher.update(data);
    hasher.finalize().0
}

pub(crate) fn same_secret(a: &Secret<String>, b: &Secret<String>) -> bool {
    bool::from(a.expose().as_bytes().ct_eq(b.expose().as_bytes()))
}

pub(crate) fn lan_address(ip: IpAddr) -> Option<IpAddr> {
    let ip = ip.to_canonical();
    let allowed = match ip {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
    };
    allowed.then_some(ip)
}

#[derive(Debug, Default)]
pub(crate) struct PairingTokens(VecDeque<(ContentHash, OffsetDateTime)>);

impl PairingTokens {
    pub(crate) fn issue(
        &mut self,
        now: OffsetDateTime,
        ttl: Duration,
        rng: &mut impl CryptoRng,
    ) -> PairingToken {
        self.0.retain(|(_, expires)| now < *expires);
        if self.0.len() == 5 {
            self.0.pop_front();
        }
        let token = PairingToken::generate(rng);
        self.0
            .push_back((digest(token.expose().as_bytes()), now + ttl));
        token
    }

    pub(crate) fn consume(
        &mut self,
        token: &PairingToken,
        now: OffsetDateTime,
    ) -> Option<(ContentHash, OffsetDateTime)> {
        self.take(digest(token.expose().as_bytes()), now)
    }

    pub(crate) fn discard(&mut self, wanted: ContentHash, now: OffsetDateTime) -> bool {
        self.take(wanted, now).is_some()
    }

    fn take(
        &mut self,
        wanted: ContentHash,
        now: OffsetDateTime,
    ) -> Option<(ContentHash, OffsetDateTime)> {
        self.0.retain(|(_, expires)| now < *expires);

        // Compare every live hash without early exit or a hash-table lookup.
        let mut index = u8::MAX;
        for (i, (hash, _)) in (0u8..).zip(&self.0) {
            index.conditional_assign(&i, hash.as_bytes().ct_eq(wanted.as_bytes()));
        }
        self.0.remove(usize::from(index))
    }
}

#[derive(Debug)]
struct Session {
    csrf: Secret<String>,
    last_active: OffsetDateTime,
}

#[derive(Debug, Default)]
pub(crate) struct Sessions(HashMap<ContentHash, Session>);

impl Sessions {
    pub(crate) fn create(
        &mut self,
        now: OffsetDateTime,
        rng: &mut impl CryptoRng,
    ) -> Secret<String> {
        self.prune(now);
        let cookie = cookie_token(rng);
        self.0.insert(
            digest(cookie.expose().as_bytes()),
            Session {
                csrf: cookie_token(rng),
                last_active: now,
            },
        );
        cookie
    }

    pub(crate) fn csrf(
        &mut self,
        key: &Secret<String>,
        now: OffsetDateTime,
    ) -> Option<Secret<String>> {
        self.prune(now);
        let session = self.0.get_mut(&digest(key.expose().as_bytes()))?;
        session.last_active = now;
        Some(session.csrf.clone())
    }

    pub(crate) fn remove(&mut self, key: &Secret<String>) {
        self.0.remove(&digest(key.expose().as_bytes()));
    }

    fn prune(&mut self, now: OffsetDateTime) {
        self.0
            .retain(|_, session| now < session.last_active + SESSION_IDLE);
    }
}

#[derive(Debug, Default)]
pub(crate) struct ClaimLimit {
    failures: VecDeque<OffsetDateTime>,
    blocked_until: Option<OffsetDateTime>,
}

impl ClaimLimit {
    pub(crate) fn blocked(&self, now: OffsetDateTime) -> bool {
        self.blocked_until.is_some_and(|deadline| now < deadline)
    }

    pub(crate) fn failed(&mut self, now: OffsetDateTime) -> bool {
        self.failures
            .retain(|failure| now < *failure + CLAIM_WINDOW);
        if self.failures.len() == 10 {
            self.blocked_until = Some(now + CLAIM_WINDOW);
            self.failures.clear();
            return true;
        }
        self.failures.push_back(now);
        false
    }
}

#[derive(Debug, Default)]
pub(crate) struct LoginLimit(VecDeque<(IpAddr, OffsetDateTime)>);

impl LoginLimit {
    pub(crate) fn blocked(&mut self, ip: IpAddr, now: OffsetDateTime) -> bool {
        self.0.retain(|(_, failure)| now < *failure + LOGIN_WINDOW);
        self.0.len() >= 20 || self.0.iter().filter(|(addr, _)| *addr == ip).count() >= 5
    }

    pub(crate) fn failed(&mut self, ip: IpAddr, now: OffsetDateTime) {
        self.0.push_back((ip, now));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use opennas_core::{Clock, ManualClock};
    use rand::{SeedableRng, rngs::StdRng};

    #[cfg(not(feature = "test-ttl"))]
    #[test]
    fn release_build_ignores_the_token_ttl_override() {
        let lookup = |name: &str| (name == "OPENNAS_TOKEN_TTL_SECS").then(|| "0".to_owned());
        assert_eq!(link_ttl_from(lookup), LINK_TTL);
    }

    #[cfg(feature = "test-ttl")]
    #[test]
    fn test_ttl_build_honours_a_valid_override_only() {
        let ttl = |value: &'static str| {
            link_ttl_from(move |name| (name == "OPENNAS_TOKEN_TTL_SECS").then(|| value.to_owned()))
        };
        assert_eq!(ttl("0"), Duration::ZERO);
        assert_eq!(ttl("7"), Duration::seconds(7));
        assert_eq!(ttl("-1"), LINK_TTL);
        assert_eq!(link_ttl_from(|_| None), LINK_TTL);
    }

    #[test]
    fn token_lookup_checks_all_slots_and_consumes_the_match_once() {
        let now = OffsetDateTime::UNIX_EPOCH;
        let mut rng = StdRng::seed_from_u64(4);
        for position in 0..5 {
            let mut tokens = PairingTokens::default();
            let issued: Vec<_> = (0..5)
                .map(|_| tokens.issue(now, LINK_TTL, &mut rng))
                .collect();
            assert!(
                tokens
                    .consume(&PairingToken::generate(&mut rng), now)
                    .is_none()
            );
            assert!(tokens.consume(&issued[position], now).is_some());
            assert!(tokens.consume(&issued[position], now).is_none());
            for (i, token) in issued.iter().enumerate() {
                if i != position {
                    assert!(tokens.consume(token, now).is_some());
                }
            }
        }
    }

    #[test]
    fn token_eviction_and_five_minute_boundary() {
        let now = OffsetDateTime::UNIX_EPOCH;
        let mut rng = StdRng::seed_from_u64(2);
        let mut tokens = PairingTokens::default();
        let issued: Vec<_> = (0..6)
            .map(|_| tokens.issue(now, LINK_TTL, &mut rng))
            .collect();
        assert!(tokens.consume(&issued[0], now).is_none());
        assert!(
            tokens
                .consume(&issued[1], now + LINK_TTL - Duration::seconds(1))
                .is_some()
        );
        assert!(tokens.consume(&issued[5], now + LINK_TTL).is_none());
        assert!(!format!("{tokens:?}").contains(issued[5].expose()));
    }

    #[test]
    fn claim_cooldown_starts_at_the_eleventh_failure_and_expires_after_a_minute() {
        let clock = ManualClock::new(OffsetDateTime::UNIX_EPOCH);
        let mut limit = ClaimLimit::default();
        for _ in 0..10 {
            assert!(!limit.failed(clock.now()));
        }
        clock.advance(Duration::seconds(59));
        assert!(limit.failed(clock.now()));
        clock.advance(Duration::seconds(59));
        assert!(limit.blocked(clock.now()));
        clock.advance(Duration::seconds(1));
        assert!(!limit.blocked(clock.now()));
        assert!(!limit.failed(clock.now()));
    }

    #[test]
    fn login_limits_by_canonical_ip_and_globally() {
        let now = OffsetDateTime::UNIX_EPOCH;
        let mut limit = LoginLimit::default();
        for host in 1..=4 {
            let ip = IpAddr::from([10, 0, 0, host]);
            for _ in 0..5 {
                assert!(!limit.blocked(ip, now));
                limit.failed(ip, now);
            }
            assert!(limit.blocked(ip, now));
        }
        let other = IpAddr::from([10, 0, 0, 5]);
        assert!(limit.blocked(other, now));
        assert!(!limit.blocked(other, now + LOGIN_WINDOW));
    }

    #[test]
    fn session_expiry_is_idle_and_logout_removes_the_hash() {
        let now = OffsetDateTime::UNIX_EPOCH;
        let mut sessions = Sessions::default();
        let mut rng = StdRng::seed_from_u64(3);
        let first = sessions.create(now, &mut rng);
        let second = sessions.create(now, &mut rng);
        let used_at = now + SESSION_IDLE - Duration::seconds(1);
        let csrf = sessions.csrf(&first, used_at).unwrap();
        assert!(same_secret(
            &sessions.csrf(&first, now + SESSION_IDLE).unwrap(),
            &csrf
        ));
        assert!(sessions.csrf(&second, now + SESSION_IDLE).is_none());
        assert!(!format!("{sessions:?}").contains(first.expose()));
        assert!(!format!("{sessions:?}").contains(csrf.expose()));
        sessions.remove(&first);
        assert!(sessions.csrf(&first, now + SESSION_IDLE).is_none());
    }

    #[test]
    fn only_the_specified_source_ranges_are_allowed() {
        for ip in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.2",
            "169.254.1.2",
            "::1",
            "fc00::1",
            "fdff::1",
            "fe80::1",
            "febf::1",
            "::ffff:192.168.1.2",
            "::ffff:127.0.0.1",
        ] {
            assert!(lan_address(ip.parse().unwrap()).is_some(), "{ip}");
        }
        for ip in [
            "0.0.0.0",
            "100.64.0.1",
            "172.15.255.255",
            "172.32.0.1",
            "203.0.113.4",
            "::",
            "2001:db8::1",
            "fec0::1",
            "::ffff:203.0.113.4",
        ] {
            assert!(lan_address(ip.parse().unwrap()).is_none(), "{ip}");
        }
        assert_eq!(
            lan_address("::ffff:127.0.0.1".parse().unwrap()),
            Some(IpAddr::from([127, 0, 0, 1]))
        );
    }
}
