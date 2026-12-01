//! Mesures en direct : chaque `AgentToControl::Metrics` recu (toutes les
//! 10 s) est diffuse aux pages Monitoring ouvertes, enregistre en base ou
//! non ([`crate::domain::metrics::MIN_INTERVAL`]).
//!
//! - Diffusion par un canal `broadcast` (un message par mesure, partage) ;
//!   chaque flux garde les messages de son serveur. Un lecteur trop lent
//!   perd les messages en retard (seule la mesure la plus recente compte).
//! - Debit reseau calcule depuis la mesure precedente du meme serveur
//!   gardee en memoire (meme regle que les series :
//!   [`crate::domain::metrics::rate`]).
//! - Une mesure au plus par [`LIVE_MIN_GAP`] et par serveur est diffusee :
//!   un agent qui en envoie davantage ne sature pas les navigateurs.
//! - Projets et services ne sont lus en base que si un flux est ouvert.
//! - Flux bornes : [`MAX_STREAMS`] sur l'instance, [`MAX_STREAMS_PER_USER`]
//!   par compte (reserves sous un meme verrou, rendus a la fermeture).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use api_types::metrics::{ContainerRole, ContainerUsage, LiveMetrics};
use proto::NodeMetrics;
use tokio::sync::broadcast;
use uuid::Uuid;

use super::{Sample, names, point, round_cpu, sort_containers};
use crate::domain::metrics::{rate, valid_component_name};

/// Flux ouverts au plus sur l'instance.
pub const MAX_STREAMS: usize = 256;
/// Flux ouverts au plus par compte.
pub const MAX_STREAMS_PER_USER: usize = 8;
/// Ecart minimal entre deux mesures diffusees d'un meme serveur (secondes).
pub const LIVE_MIN_GAP: f64 = 5.0;
/// Serveur sans mesure depuis plus longtemps (secondes) : oublie.
pub const FORGET_AFTER: f64 = 3600.0;
/// Messages en attente par lecteur avant perte des plus anciens.
const CHANNEL: usize = 64;
/// Conteneurs diffuses au plus par mesure.
const MAX_LIVE_CONTAINERS: usize = 512;

/// Flux refuse : plafond de l'instance (503) ou du compte (429).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamRefused {
    Instance,
    User,
}

#[derive(Default)]
struct Slots {
    total: usize,
    per_user: HashMap<Uuid, usize>,
}

/// Derniere mesure recue d'un serveur.
struct Last {
    at: f64,
    rx: i64,
    tx: i64,
    /// Instant de la derniere diffusion.
    sent: Option<f64>,
    /// Dernier message diffuse (envoye a l'ouverture d'un flux).
    message: Option<Arc<LiveMetrics>>,
}

struct Inner {
    tx: broadcast::Sender<Arc<LiveMetrics>>,
    last: Mutex<HashMap<Uuid, Last>>,
    slots: Mutex<Slots>,
}

/// Diffusion des mesures aux pages Monitoring.
#[derive(Clone)]
pub struct MetricsHub(Arc<Inner>);

impl Default for MetricsHub {
    fn default() -> Self {
        Self(Arc::new(Inner {
            tx: broadcast::channel(CHANNEL).0,
            last: Mutex::new(HashMap::new()),
            slots: Mutex::new(Slots::default()),
        }))
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn int(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

/// Place de flux reservee, rendue a sa liberation.
pub struct StreamSlot {
    hub: MetricsHub,
    user: Uuid,
}

impl Drop for StreamSlot {
    fn drop(&mut self) {
        let mut slots = lock(&self.hub.0.slots);
        slots.total = slots.total.saturating_sub(1);
        if let Some(n) = slots.per_user.get_mut(&self.user) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                slots.per_user.remove(&self.user);
            }
        }
    }
}

/// Point d'une mesure recue a `at`, debit depuis `previous`.
fn live_sample(m: &NodeMetrics, at: f64, previous: Option<(f64, i64, i64)>) -> Sample {
    let (rx, tx) = (int(m.net_rx_bytes), int(m.net_tx_bytes));
    let (rx_bps, tx_bps) = match previous {
        Some((t, prx, ptx)) => (rate(prx, rx, at - t), rate(ptx, tx, at - t)),
        None => (None, None),
    };
    Sample {
        t: at,
        cpu: f64::from(m.cpu_percent),
        mem_used: int(m.mem_used_bytes),
        mem_total: int(m.mem_total_bytes),
        disk_used: int(m.disk_used_bytes),
        disk_total: int(m.disk_total_bytes),
        rx: rx_bps,
        tx: tx_bps,
        weight: 1.0,
    }
}

impl MetricsHub {
    /// Flux ouverts.
    pub fn streams(&self) -> usize {
        lock(&self.0.slots).total
    }

    /// Reserve une place de flux pour `user` (plafonds verifies sous le meme
    /// verrou).
    pub fn reserve(&self, user: Uuid) -> Result<StreamSlot, StreamRefused> {
        let mut slots = lock(&self.0.slots);
        if slots.total >= MAX_STREAMS {
            return Err(StreamRefused::Instance);
        }
        let mine = slots.per_user.entry(user).or_insert(0);
        if *mine >= MAX_STREAMS_PER_USER {
            return Err(StreamRefused::User);
        }
        *mine += 1;
        slots.total += 1;
        Ok(StreamSlot {
            hub: self.clone(),
            user,
        })
    }

    /// Lecteur des mesures diffusees (tous serveurs).
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<LiveMetrics>> {
        self.0.tx.subscribe()
    }

    /// Dernier message diffuse pour `server`.
    pub fn latest(&self, server: Uuid) -> Option<Arc<LiveMetrics>> {
        lock(&self.0.last)
            .get(&server)
            .and_then(|l| l.message.clone())
    }

    /// Note la mesure `m` de `server` recue a `at` et renvoie son point si
    /// elle doit etre diffusee (un lecteur au moins, `LIVE_MIN_GAP` depuis
    /// la precedente diffusion). Mesure plus ancienne que la derniere
    /// notee : ignoree.
    fn observe(&self, server: Uuid, m: &NodeMetrics, at: f64) -> Option<Sample> {
        let mut last = lock(&self.0.last);
        // Serveurs muets depuis `FORGET_AFTER` (supprimes, revoques ou
        // arretes) : oublies, la table reste bornee aux serveurs actifs.
        last.retain(|_, l| at - l.at <= FORGET_AFTER);
        let previous = last.get(&server);
        if previous.is_some_and(|p| at <= p.at) {
            return None;
        }
        let sample = live_sample(m, at, previous.map(|p| (p.at, p.rx, p.tx)));
        let due = previous
            .and_then(|p| p.sent)
            .is_none_or(|sent| at - sent >= LIVE_MIN_GAP);
        let send = due && self.0.tx.receiver_count() > 0;
        let entry = last.entry(server).or_insert(Last {
            at,
            rx: 0,
            tx: 0,
            sent: None,
            message: None,
        });
        entry.at = at;
        entry.rx = int(m.net_rx_bytes);
        entry.tx = int(m.net_tx_bytes);
        if send {
            entry.sent = Some(at);
        }
        send.then_some(sample)
    }

    /// Garde et diffuse `message`, sauf s'il n'est pas plus recent que le
    /// dernier garde : deux taches de diffusion (une base lente) peuvent
    /// finir dans le desordre, et l'ancienne mesure ne remplace jamais la
    /// nouvelle. Renvoie vrai si le message est diffuse.
    fn send(&self, server: Uuid, message: LiveMetrics) -> bool {
        let message = Arc::new(message);
        {
            let mut last = lock(&self.0.last);
            let Some(l) = last.get_mut(&server) else {
                // Serveur oublie entre-temps : rien a diffuser.
                return false;
            };
            if l.message
                .as_ref()
                .is_some_and(|kept| kept.point.t >= message.point.t)
            {
                return false;
            }
            l.message = Some(message.clone());
        }
        // Aucun lecteur : rien a faire.
        let _ = self.0.tx.send(message);
        true
    }

    /// Diffuse la mesure `m` de l'agent `server` recue a `at` (secondes
    /// Unix) aux flux ouverts. La mesure est notee tout de suite (ordre et
    /// debit) ; la lecture des projets et services en base et l'envoi se
    /// font dans une tache a part : une base lente ne retarde pas les autres
    /// messages de l'agent. Erreur de lecture : mesure diffusee sans
    /// conteneurs.
    pub fn publish(&self, db: &sqlx::PgPool, server: Uuid, m: &NodeMetrics, at: f64) {
        let Some(sample) = self.observe(server, m, at) else {
            return;
        };
        let (hub, db, m) = (self.clone(), db.clone(), m.clone());
        tokio::spawn(async move { hub.broadcast(&db, server, &m, sample).await });
    }

    /// Nomme les conteneurs de la mesure et la diffuse.
    async fn broadcast(&self, db: &sqlx::PgPool, server: Uuid, m: &NodeMetrics, sample: Sample) {
        let pairs: Vec<(Uuid, Uuid)> = m
            .containers
            .iter()
            .map(|c| (c.deployment_id.0, c.service_id.0))
            .chain(
                m.components
                    .iter()
                    .map(|c| (c.deployment_id.0, c.service_id.0)),
            )
            .take(2 * MAX_LIVE_CONTAINERS)
            .collect();
        let named = match db.acquire().await {
            Ok(mut conn) => names(&mut conn, server, &pairs).await,
            Err(e) => Err(e),
        };
        let named = named.unwrap_or_else(|e| {
            tracing::warn!(error = %e, %server, "conteneurs de la mesure en direct non nommes");
            HashMap::new()
        });
        let usage = |d: Uuid,
                     s: Uuid,
                     name: Option<&str>,
                     cpu: Option<f32>,
                     mem: Option<u64>,
                     running: bool| {
            let (project, project_name, service_name) = named.get(&(d, s))?;
            Some(ContainerUsage {
                project_id: project.to_string(),
                project_name: project_name.clone(),
                service_id: s.to_string(),
                service_name: service_name.clone(),
                name: name.map_or_else(|| service_name.clone(), str::to_string),
                role: if name.is_some() {
                    ContainerRole::Component
                } else {
                    ContainerRole::Served
                },
                cpu_percent: cpu.map(round_cpu),
                mem_used_bytes: mem.map(int),
                running,
            })
        };
        let mut containers: Vec<ContainerUsage> = m
            .containers
            .iter()
            .take(MAX_LIVE_CONTAINERS)
            .filter_map(|c| {
                usage(
                    c.deployment_id.0,
                    c.service_id.0,
                    None,
                    Some(c.cpu_percent),
                    Some(c.mem_used_bytes),
                    c.running,
                )
            })
            .chain(
                m.components
                    .iter()
                    .filter(|c| valid_component_name(&c.name))
                    .take(MAX_LIVE_CONTAINERS)
                    .filter_map(|c| {
                        usage(
                            c.deployment_id.0,
                            c.service_id.0,
                            Some(&c.name),
                            c.cpu_percent,
                            c.mem_used_bytes,
                            c.running,
                        )
                    }),
            )
            .collect();
        sort_containers(&mut containers);
        let _ = self.send(
            server,
            LiveMetrics {
                server_id: server.to_string(),
                point: point(&sample),
                containers,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(rx: u64) -> NodeMetrics {
        NodeMetrics {
            cpu_percent: 12.5,
            mem_used_bytes: 1 << 30,
            mem_total_bytes: 4 << 30,
            disk_used_bytes: 1,
            disk_total_bytes: 2,
            net_rx_bytes: rx,
            net_tx_bytes: rx / 2,
            containers: Vec::new(),
            components: Vec::new(),
        }
    }

    #[test]
    fn nothing_is_sent_without_a_reader_but_counters_are_kept() {
        let hub = MetricsHub::default();
        let s = Uuid::new_v4();
        assert!(hub.observe(s, &m(1000), 100.0).is_none());
        let _rx = hub.subscribe();
        let sample = hub.observe(s, &m(2000), 110.0).expect("diffusee");
        assert_eq!(
            sample.rx,
            Some(100.0),
            "debit depuis la mesure non diffusee"
        );
    }

    #[test]
    fn live_rate_handles_counter_reset_and_flooding_agents() {
        let hub = MetricsHub::default();
        let _rx = hub.subscribe();
        let s = Uuid::new_v4();
        assert!(hub.observe(s, &m(5000), 100.0).is_some());
        // Trop proche de la precedente diffusion.
        assert!(hub.observe(s, &m(6000), 102.0).is_none());
        // Plus ancienne que la derniere notee : ignoree.
        assert!(hub.observe(s, &m(6000), 101.0).is_none());
        // Redemarrage du serveur : compteurs remis a zero, pas de debit.
        let after_reboot = hub.observe(s, &m(10), 110.0).expect("diffusee");
        assert_eq!(after_reboot.rx, None);
        let next = hub.observe(s, &m(1010), 120.0).expect("diffusee");
        assert_eq!(next.rx, Some(100.0));
        assert_eq!(next.tx, Some(50.0));
    }

    fn message(server: Uuid, t: i64) -> LiveMetrics {
        LiveMetrics {
            server_id: server.to_string(),
            point: point(&Sample {
                t: t as f64 / 1000.0,
                ..live_sample(&m(0), 0.0, None)
            }),
            containers: Vec::new(),
        }
    }

    #[test]
    fn an_older_message_finishing_late_never_replaces_the_newer_one() {
        let hub = MetricsHub::default();
        let s = Uuid::new_v4();
        let mut rx = hub.subscribe();
        hub.observe(s, &m(0), 100.0);
        assert!(hub.send(s, message(s, 110_000)));
        // Tache de la mesure precedente, finie apres (base lente).
        assert!(!hub.send(s, message(s, 105_000)));
        assert!(!hub.send(s, message(s, 110_000)), "meme instant");
        assert_eq!(hub.latest(s).unwrap().point.t, 110_000);
        assert_eq!(rx.try_recv().unwrap().point.t, 110_000);
        assert!(rx.try_recv().is_err(), "l'ancienne n'est pas diffusee");
    }

    #[test]
    fn silent_servers_are_forgotten() {
        let hub = MetricsHub::default();
        let (old, active) = (Uuid::new_v4(), Uuid::new_v4());
        hub.observe(old, &m(1000), 100.0);
        hub.observe(active, &m(1000), 100.0 + FORGET_AFTER);
        assert!(lock(&hub.0.last).contains_key(&old));
        hub.observe(active, &m(2000), 101.0 + FORGET_AFTER);
        let last = lock(&hub.0.last);
        assert!(!last.contains_key(&old), "muet depuis plus d'une heure");
        assert!(last.contains_key(&active));
    }

    #[test]
    fn stream_slots_are_capped_per_user_and_released() {
        let hub = MetricsHub::default();
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let mut kept: Vec<StreamSlot> = (0..MAX_STREAMS_PER_USER)
            .map(|_| hub.reserve(a).unwrap())
            .collect();
        assert_eq!(hub.reserve(a).err(), Some(StreamRefused::User));
        let other = hub.reserve(b).unwrap();
        assert_eq!(hub.streams(), MAX_STREAMS_PER_USER + 1);
        kept.pop();
        drop(other);
        assert_eq!(hub.streams(), MAX_STREAMS_PER_USER - 1);
        assert!(hub.reserve(a).is_ok());
    }

    #[test]
    fn stream_slots_are_capped_per_instance() {
        let hub = MetricsHub::default();
        let kept: Vec<StreamSlot> = (0..MAX_STREAMS)
            .map(|_| hub.reserve(Uuid::new_v4()).unwrap())
            .collect();
        assert_eq!(
            hub.reserve(Uuid::new_v4()).err(),
            Some(StreamRefused::Instance)
        );
        drop(kept);
        assert_eq!(hub.streams(), 0);
    }
}
