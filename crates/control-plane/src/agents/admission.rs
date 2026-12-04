//! Admission sur le lien agent : budgets des poignees de main et des
//! connexions authentifiees (voir `transport::serve_endpoints`).
//!
//! Une poignee de main QUIC + TLS (jusqu'a l'authentification mTLS et au
//! `Hello`) prend une place d'un budget borne : 32 en tout, 4 par source
//! (IPv4, ou /64 IPv6), le tout pendant au plus [`HANDSHAKE_TIMEOUT`]. Un
//! hote qui laisse ses poignees de main en plan n'occupe donc que ses 4
//! places, quelques secondes. La boucle locale a son propre budget (16,
//! sans plafond par adresse) : l'agent local se reconnecte quoi que fasse
//! le reseau. Une connexion authentifiee prend ensuite une place parmi
//! [`MAX_CONNECTIONS`] (hors boucle locale, jamais refusee).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Delai de la poignee de main QUIC + TLS et de l'authentification, puis,
/// a nouveau, de l'ouverture du flux et de la reception du `Hello`.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Poignees de main en cours (hors boucle locale) ; au-dela, refus.
pub const MAX_PENDING_HANDSHAKES: usize = 32;
/// Poignees de main en cours par source : une IPv4, ou un /64 IPv6.
pub const MAX_PENDING_HANDSHAKES_PER_SOURCE: usize = 4;
/// Poignees de main en cours depuis la boucle locale (budget separe).
pub const MAX_PENDING_LOOPBACK_HANDSHAKES: usize = 16;
/// Agents authentifies connectes hors boucle locale ; au-dela, refus.
pub const MAX_CONNECTIONS: usize = 64;

/// Limites du lien. `Default` : les constantes ci-dessus.
#[derive(Clone, Debug)]
pub struct LinkLimits {
    pub handshake_timeout: Duration,
    pub max_pending: usize,
    pub max_pending_per_source: usize,
    pub max_pending_loopback: usize,
    pub max_connections: usize,
    /// Vrai en service. Faux seulement dans les tests, pour exercer le
    /// chemin public (plafond par source) avec des adresses 127.0.0.x.
    pub loopback_has_own_budget: bool,
}

impl Default for LinkLimits {
    fn default() -> Self {
        Self {
            handshake_timeout: HANDSHAKE_TIMEOUT,
            max_pending: MAX_PENDING_HANDSHAKES,
            max_pending_per_source: MAX_PENDING_HANDSHAKES_PER_SOURCE,
            max_pending_loopback: MAX_PENDING_LOOPBACK_HANDSHAKES,
            max_connections: MAX_CONNECTIONS,
            loopback_has_own_budget: true,
        }
    }
}

/// Source comptee : IPv4 (IPv4 mappee en IPv6 ramenee a l'IPv4), ou
/// prefixe /64 d'une IPv6 (un hote en a souvent un entier).
pub fn source_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => {
            let s = v6.segments();
            IpAddr::V6(Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0))
        }
        v4 => v4,
    }
}

#[derive(Debug, Default)]
struct State {
    pending: usize,
    pending_loopback: usize,
    per_source: HashMap<IpAddr, usize>,
    established: usize,
}

/// Compteurs partages par toutes les ecoutes du lien.
#[derive(Debug)]
pub struct Admission {
    limits: LinkLimits,
    state: Mutex<State>,
}

/// Place d'une poignee de main, rendue a la destruction.
#[derive(Debug)]
pub struct HandshakePermit {
    admission: Arc<Admission>,
    /// `None` : budget de la boucle locale.
    source: Option<IpAddr>,
}

/// Place d'une connexion authentifiee, rendue a la destruction.
#[derive(Debug)]
pub struct ConnectionPermit {
    admission: Arc<Admission>,
    counted: bool,
}

impl Admission {
    pub fn new(limits: LinkLimits) -> Arc<Self> {
        Arc::new(Self {
            limits,
            state: Mutex::new(State::default()),
        })
    }

    pub fn limits(&self) -> &LinkLimits {
        &self.limits
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        // Compteurs seuls : un empoisonnement ne les rend pas incoherents.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn local(&self, ip: IpAddr) -> bool {
        self.limits.loopback_has_own_budget && ip.to_canonical().is_loopback()
    }

    /// Place pour une poignee de main venue de `remote`, ou `None` (budget
    /// total, de la source ou de la boucle locale epuise).
    pub fn try_handshake(self: &Arc<Self>, remote: IpAddr) -> Option<HandshakePermit> {
        let mut state = self.lock();
        if self.local(remote) {
            if state.pending_loopback >= self.limits.max_pending_loopback {
                return None;
            }
            state.pending_loopback += 1;
            return Some(HandshakePermit {
                admission: self.clone(),
                source: None,
            });
        }
        let key = source_key(remote);
        let mine = state.per_source.get(&key).copied().unwrap_or(0);
        if state.pending >= self.limits.max_pending || mine >= self.limits.max_pending_per_source {
            return None;
        }
        state.pending += 1;
        state.per_source.insert(key, mine + 1);
        Some(HandshakePermit {
            admission: self.clone(),
            source: Some(key),
        })
    }

    /// Place pour un agent authentifie venu de `remote` ; la boucle locale
    /// n'est jamais refusee.
    pub fn try_establish(self: &Arc<Self>, remote: IpAddr) -> Option<ConnectionPermit> {
        if self.local(remote) {
            return Some(ConnectionPermit {
                admission: self.clone(),
                counted: false,
            });
        }
        let mut state = self.lock();
        if state.established >= self.limits.max_connections {
            return None;
        }
        state.established += 1;
        Some(ConnectionPermit {
            admission: self.clone(),
            counted: true,
        })
    }
}

impl Drop for HandshakePermit {
    fn drop(&mut self) {
        let mut state = self.admission.lock();
        match self.source {
            None => state.pending_loopback = state.pending_loopback.saturating_sub(1),
            Some(key) => {
                state.pending = state.pending.saturating_sub(1);
                if let Some(n) = state.per_source.get_mut(&key) {
                    *n = n.saturating_sub(1);
                    if *n == 0 {
                        state.per_source.remove(&key);
                    }
                }
            }
        }
    }
}

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        if self.counted {
            let mut state = self.admission.lock();
            state.established = state.established.saturating_sub(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::IpAddr;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn admission(limits: LinkLimits) -> std::sync::Arc<Admission> {
        Admission::new(limits)
    }

    #[test]
    fn defaults_are_the_documented_constants() {
        let l = LinkLimits::default();
        assert_eq!(l.handshake_timeout, HANDSHAKE_TIMEOUT);
        assert_eq!(l.max_pending, MAX_PENDING_HANDSHAKES);
        assert_eq!(l.max_pending_per_source, MAX_PENDING_HANDSHAKES_PER_SOURCE);
        assert_eq!(l.max_pending_loopback, MAX_PENDING_LOOPBACK_HANDSHAKES);
        assert_eq!(l.max_connections, MAX_CONNECTIONS);
        assert!(l.loopback_has_own_budget);
        assert_eq!(
            (MAX_PENDING_HANDSHAKES, MAX_PENDING_HANDSHAKES_PER_SOURCE),
            (32, 4)
        );
    }

    #[test]
    fn source_key_groups_ipv6_by_64_and_unmaps_ipv4() {
        assert_eq!(
            source_key(ip("2001:db8::1")),
            source_key(ip("2001:db8::ffff:2"))
        );
        assert_ne!(
            source_key(ip("2001:db8::1")),
            source_key(ip("2001:db8:0:1::1"))
        );
        assert_eq!(source_key(ip("::ffff:203.0.113.7")), ip("203.0.113.7"));
        assert_ne!(source_key(ip("203.0.113.7")), source_key(ip("203.0.113.8")));
    }

    #[test]
    fn per_source_cap_applies_and_spares_other_sources() {
        let a = admission(LinkLimits::default());
        let held: Vec<_> = (0..4)
            .map(|_| a.try_handshake(ip("203.0.113.7")).expect("place"))
            .collect();
        assert!(a.try_handshake(ip("203.0.113.7")).is_none());
        assert!(a.try_handshake(ip("::ffff:203.0.113.7")).is_none());
        assert!(a.try_handshake(ip("198.51.100.1")).is_some());
        drop(held);
        assert!(a.try_handshake(ip("203.0.113.7")).is_some());
    }

    #[test]
    fn ipv6_sources_share_their_64() {
        let a = admission(LinkLimits::default());
        let _held: Vec<_> = (1..=4)
            .map(|n| {
                a.try_handshake(ip(&format!("2001:db8::{n}")))
                    .expect("place")
            })
            .collect();
        assert!(a.try_handshake(ip("2001:db8::99")).is_none());
        assert!(a.try_handshake(ip("2001:db8:0:1::1")).is_some());
    }

    #[test]
    fn total_cap_applies_across_sources() {
        let a = admission(LinkLimits::default());
        let _held: Vec<_> = (0..MAX_PENDING_HANDSHAKES)
            .map(|n| {
                a.try_handshake(ip(&format!("198.51.100.{}", n / 4)))
                    .expect("place")
            })
            .collect();
        assert!(a.try_handshake(ip("203.0.113.200")).is_none());
    }

    #[test]
    fn loopback_has_its_own_budget() {
        let a = admission(LinkLimits::default());
        let _public: Vec<_> = (0..MAX_PENDING_HANDSHAKES)
            .map(|n| {
                a.try_handshake(ip(&format!("198.51.100.{}", n / 4)))
                    .expect("place")
            })
            .collect();
        // Public plein : la boucle locale passe, sans plafond par adresse.
        let local: Vec<_> = (0..MAX_PENDING_LOOPBACK_HANDSHAKES)
            .map(|_| a.try_handshake(ip("127.0.0.1")).expect("place locale"))
            .collect();
        assert!(a.try_handshake(ip("::1")).is_none());
        drop(local);
        assert!(a.try_handshake(ip("::1")).is_some());
    }

    #[test]
    fn without_own_budget_loopback_is_treated_like_any_source() {
        let a = admission(LinkLimits {
            loopback_has_own_budget: false,
            ..LinkLimits::default()
        });
        let _held: Vec<_> = (0..4)
            .map(|_| a.try_handshake(ip("127.0.0.2")).expect("place"))
            .collect();
        assert!(a.try_handshake(ip("127.0.0.2")).is_none());
        assert!(a.try_handshake(ip("127.0.0.1")).is_some());
    }

    #[test]
    fn established_connections_are_capped_except_loopback() {
        let a = admission(LinkLimits {
            max_connections: 2,
            ..LinkLimits::default()
        });
        let c1 = a.try_establish(ip("198.51.100.1")).expect("place");
        let _c2 = a.try_establish(ip("198.51.100.2")).expect("place");
        assert!(a.try_establish(ip("198.51.100.3")).is_none());
        // L'agent local se reconnecte toujours.
        assert!(a.try_establish(ip("127.0.0.1")).is_some());
        drop(c1);
        assert!(a.try_establish(ip("198.51.100.3")).is_some());
    }
}
