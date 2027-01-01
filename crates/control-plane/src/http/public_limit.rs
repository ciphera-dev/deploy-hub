//! Limitation de debit en memoire des routes publiques (deploy hooks,
//! webhook GitHub, enrolement d'un agent), appliquee AVANT toute lecture ou ecriture en base : une
//! rafale ne remplit pas `login_attempts` et ne fait pas dechiffrer le
//! secret du webhook a chaque requete. Sert aussi aux routes de detection
//! de l'assistant « Nouveau projet » (branches, fichiers Compose), qui
//! appellent GitHub : plafond par compte et plafond global de l'instance
//! (les appels a GitHub se partagent le quota de l'App).
//!
//! Fenetre fixe d'une minute par cle (`IpKey` : IPv4, ou /64 IPv6). Les
//! compteurs vivent dans le processus (remis a zero au redemarrage) ; la
//! limitation en base des echecs (`rate_limit`, 15 min) reste en place
//! derriere.
//!
//! Une table par categorie (appels de hooks par IP, declenchements par hook
//! valide, livraisons du webhook par IP), chacune bornee a `MAX_KEYS` cles.
//! Table pleine : les fenetres echues sont purgees, puis la cle la plus
//! ancienne est evincee. Jamais de compteur partage entre sources : une
//! rafale venue de nombreuses adresses (un /48 IPv6 couvre 65 536 /64) ne
//! peut ni faire refuser les livraisons signees de GitHub, ni les
//! declenchements d'un hook valide ; au pire, elle remet a zero le compteur
//! d'une autre source (echec ouvert, la verification HMAC ou du secret
//! restant derriere).

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::auth::rate_limit::IpKey;

/// Fenetre de comptage.
pub const WINDOW: Duration = Duration::from_secs(60);
/// Appels de deploy hooks par IP et par fenetre (reussis ou non).
pub const HOOK_PER_IP: u32 = 30;
/// Deploiements declenches par un meme hook (secret valide) par fenetre.
pub const HOOK_PER_HOOK: u32 = 10;
/// Livraisons du webhook GitHub par IP et par fenetre.
pub const WEBHOOK_PER_IP: u32 = 120;
/// Appels a GitHub permis par compte et par fenetre aux routes de detection
/// (branches, fichiers, services et analyse Compose). Chaque route est
/// comptee pour le nombre d'appels a GitHub qu'elle fait au plus sans cache
/// ([`GITHUB_SCAN_COST`], [`GITHUB_ANALYSIS_COST`]).
pub const GITHUB_SCAN_PER_USER: u32 = 80;
/// Les memes appels pour toute l'instance, tous comptes confondus : protege
/// le quota de l'App (5 000 requetes par heure et par installation).
pub const GITHUB_SCAN_GLOBAL: u32 = 480;
/// Appels a GitHub du jeton d'un depot, au pire : jeton refuse avec une
/// installation en cache perimee, installation relue, nouveau jeton.
const TOKEN_CALLS: u32 = 3;
/// Appels a GitHub au plus d'une route de detection (branches, fichiers,
/// services) sans cache : jeton du depot, puis deux lectures (depot +
/// branches, tete + arbre, tete + fichier).
pub const GITHUB_SCAN_COST: u32 = TOKEN_CALLS + 2;
/// Appels a GitHub au plus de l'analyse Compose sans cache : jeton du
/// depot, tete de branche, fichier Compose, arbre, `.env.example`,
/// `MAX_DOCKERFILES` Dockerfiles et `MAX_HINT_FILES` fichiers d'indices de
/// format des secrets (C9) : 17.
pub const GITHUB_ANALYSIS_COST: u32 = TOKEN_CALLS
    + 4
    + crate::connectors::github::compose_analysis::MAX_DOCKERFILES as u32
    + crate::connectors::github::env_hints::MAX_HINT_FILES as u32;
/// Appels a GitHub au plus de l'analyse hors Compose (`env-analysis`) sans
/// cache : jeton du depot, tete de branche, arbre et `MAX_HINT_FILES`
/// fichiers (Dockerfile et modeles d'environnement) : 11.
pub const GITHUB_ENV_ANALYSIS_COST: u32 =
    TOKEN_CALLS + 2 + crate::connectors::github::env_hints::MAX_HINT_FILES as u32;
/// Appels de la route d'enrolement d'un agent par IP et par fenetre
/// (reussis ou non), avant toute lecture du corps.
pub const ENROLL_PER_IP: u32 = 10;
/// Budget d'**echecs** d'enrolement de l'instance par fenetre, toutes
/// adresses confondues (jeton inconnu, expire ou lie a une autre cle, CSR
/// ou corps invalide, enrolement impossible : 503). Au-dela, jusqu'a la fin de la fenetre, seul un
/// appel dont le jeton peut encore aboutir est traite (lecture par index,
/// avant toute verification de CSR) ; les autres recoivent 429. Une rafale
/// soutenue venue de nombreuses adresses borne donc son propre cout sans
/// jamais bloquer un enrolement legitime : les appels reussis ne comptent
/// pas, et un jeton valide passe toujours.
pub const ENROLL_GLOBAL: u32 = 60;
/// Cles suivies au plus, par categorie.
pub const MAX_KEYS: usize = 10_000;

/// Compteurs d'une categorie : cle -> (debut de la fenetre, appels).
#[derive(Default)]
struct Windows(HashMap<String, (Instant, u32)>);

impl Windows {
    /// Compte un appel de `key` ; `Err(secondes)` (valeur de `Retry-After`)
    /// au-dela de `max` dans la fenetre (l'appel refuse n'est pas compte).
    fn admit(&mut self, key: &str, max: u32, now: Instant) -> Result<(), u64> {
        self.admit_cost(key, 1, max, now)
    }

    /// Compte `cost` unites pour `key` ; refuse (sans rien compter) si le
    /// total depasserait `max` dans la fenetre.
    fn admit_cost(&mut self, key: &str, cost: u32, max: u32, now: Instant) -> Result<(), u64> {
        let map = &mut self.0;
        // Table pleine : purge et recherche de la plus ancienne en O(n), sous
        // le verrou. Borne par `MAX_KEYS` (10 000 entrees, quelques dizaines
        // de microsecondes) et seulement pour une cle nouvelle.
        if !map.contains_key(key) && map.len() >= MAX_KEYS {
            map.retain(|_, (start, _)| now.duration_since(*start) < WINDOW);
            if map.len() >= MAX_KEYS
                && let Some(oldest) = map
                    .iter()
                    .min_by_key(|(_, (start, _))| *start)
                    .map(|(k, _)| k.clone())
            {
                map.remove(&oldest);
            }
        }
        let entry = map.entry(key.to_string()).or_insert((now, 0));
        if now.duration_since(entry.0) >= WINDOW {
            *entry = (now, 0);
        }
        if entry.1.saturating_add(cost) > max {
            let left = WINDOW.saturating_sub(now.duration_since(entry.0));
            return Err(left.as_secs().max(1));
        }
        entry.1 += cost;
        Ok(())
    }
}

#[derive(Default)]
struct Tables {
    hook_ip: Windows,
    hook: Windows,
    webhook_ip: Windows,
    github_scan: Windows,
    /// Une seule cle : jamais evincee par les comptes.
    github_scan_global: Windows,
    enroll_ip: Windows,
    enroll_failures: FailureBudget,
    enroll_unavailable: LogOnce,
}

/// Signalement borne d'un evenement repete : une ligne par fenetre au plus,
/// avec le nombre d'evenements depuis la ligne precedente.
#[derive(Default)]
struct LogOnce {
    /// Derniere ligne journalisee.
    last: Option<Instant>,
    /// Evenements non encore signales.
    pending: u32,
}

impl LogOnce {
    /// Compte un evenement ; `Some(n)` s'il faut journaliser (n evenements
    /// depuis la ligne precedente, celui-ci compris), `None` sinon.
    fn hit(&mut self, now: Instant) -> Option<u32> {
        self.pending = self.pending.saturating_add(1);
        if self
            .last
            .is_some_and(|last| now.duration_since(last) < WINDOW)
        {
            return None;
        }
        self.last = Some(now);
        Some(std::mem::take(&mut self.pending))
    }
}

/// Budget d'echecs d'une fenetre fixe ([`ENROLL_GLOBAL`]).
#[derive(Default)]
struct FailureBudget {
    /// Debut de la fenetre en cours.
    start: Option<Instant>,
    failures: u32,
    /// Epuisement deja signale dans cette fenetre.
    warned: bool,
}

/// Budget d'echecs epuise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Exhausted {
    /// Secondes jusqu'a la fin de la fenetre (`Retry-After`).
    pub retry_after: u64,
    /// `Some(echecs)` pour le premier constat de la fenetre seulement : a
    /// journaliser (une ligne par minute au plus).
    pub warn: Option<u32>,
}

impl FailureBudget {
    fn roll(&mut self, now: Instant) {
        if self
            .start
            .is_none_or(|start| now.duration_since(start) >= WINDOW)
        {
            *self = FailureBudget {
                start: Some(now),
                failures: 0,
                warned: false,
            };
        }
    }

    fn record(&mut self, now: Instant) {
        self.roll(now);
        self.failures = self.failures.saturating_add(1);
    }

    fn check(&mut self, max: u32, now: Instant) -> Result<(), Exhausted> {
        self.roll(now);
        if self.failures < max {
            return Ok(());
        }
        let start = self.start.unwrap_or(now);
        let left = WINDOW.saturating_sub(now.duration_since(start));
        let warn = (!self.warned).then_some(self.failures);
        self.warned = true;
        Err(Exhausted {
            retry_after: left.as_secs().max(1),
            warn,
        })
    }
}

/// Compteurs par categorie, partages par l'application.
#[derive(Clone, Default)]
pub struct PublicLimits(Arc<Mutex<Tables>>);

impl std::fmt::Debug for PublicLimits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PublicLimits").finish_non_exhaustive()
    }
}

impl PublicLimits {
    fn tables(&self) -> MutexGuard<'_, Tables> {
        // Aucune operation ne panique sous ce verrou.
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Appel d'un deploy hook depuis `ip`.
    pub fn hook_ip(&self, ip: IpAddr) -> Result<(), u64> {
        self.tables()
            .hook_ip
            .admit(IpKey::login(ip).as_str(), HOOK_PER_IP, Instant::now())
    }

    /// Deploiement demande par le hook `hook` (secret verifie).
    pub fn hook(&self, hook: uuid::Uuid) -> Result<(), u64> {
        self.tables()
            .hook
            .admit(&hook.to_string(), HOOK_PER_HOOK, Instant::now())
    }

    /// Livraison du webhook GitHub depuis `ip`.
    pub fn webhook_ip(&self, ip: IpAddr) -> Result<(), u64> {
        self.tables()
            .webhook_ip
            .admit(IpKey::login(ip).as_str(), WEBHOOK_PER_IP, Instant::now())
    }

    /// Appel de la route d'enrolement d'un agent depuis `ip` (plafond de
    /// l'adresse, reussi ou non).
    pub fn enroll_ip(&self, ip: IpAddr) -> Result<(), u64> {
        self.tables()
            .enroll_ip
            .admit(IpKey::login(ip).as_str(), ENROLL_PER_IP, Instant::now())
    }

    /// Budget d'echecs d'enrolement de l'instance ([`ENROLL_GLOBAL`]) :
    /// `Err` s'il est epuise dans la fenetre en cours.
    pub fn enroll_budget(&self) -> Result<(), Exhausted> {
        self.tables()
            .enroll_failures
            .check(ENROLL_GLOBAL, Instant::now())
    }

    /// Echec d'enrolement, compte dans le budget de l'instance.
    pub fn enroll_failed(&self) {
        self.tables().enroll_failures.record(Instant::now());
    }

    /// Enrolement impossible (503, lien agent ferme ou mal configure, cle
    /// des ordres absente) : panne de l'instance, pas un essai d'un
    /// attaquant, donc hors du budget d'echecs (revue P10 ; un 503 sur lien
    /// ferme suppose un jeton valide, et la limite par adresse borne deja les
    /// rafales). `Some(n)` au plus une fois par fenetre, a journaliser (n
    /// refus depuis la ligne precedente).
    pub fn enroll_unavailable(&self) -> Option<u32> {
        self.tables().enroll_unavailable.hit(Instant::now())
    }

    /// Appel d'une route de detection GitHub par le compte `user`, compte
    /// pour `cost` appels a GitHub : plafond du compte, puis plafond de
    /// l'instance (un appel refuse par l'un n'entame pas l'autre).
    pub fn github_scan(&self, user: uuid::Uuid, cost: u32) -> Result<(), u64> {
        let now = Instant::now();
        let mut tables = self.tables();
        let key = user.to_string();
        tables
            .github_scan
            .admit_cost(&key, cost, GITHUB_SCAN_PER_USER, now)?;
        let global =
            tables
                .github_scan_global
                .admit_cost("instance", cost, GITHUB_SCAN_GLOBAL, now);
        if global.is_err()
            && let Some(entry) = tables.github_scan.0.get_mut(&key)
        {
            // Refuse par l'instance : le compte n'est pas debite.
            entry.1 = entry.1.saturating_sub(cost);
        }
        global
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_counts_then_refuses_with_retry_after() {
        let mut w = Windows::default();
        let now = Instant::now();
        for _ in 0..3 {
            assert_eq!(w.admit("k", 3, now), Ok(()));
        }
        let retry = w.admit("k", 3, now).unwrap_err();
        assert!((1..=60).contains(&retry), "{retry}");
        assert_eq!(w.admit("autre", 3, now), Ok(()), "cles independantes");
    }

    #[test]
    fn key_table_is_bounded() {
        let mut w = Windows::default();
        let now = Instant::now();
        for i in 0..MAX_KEYS + 100 {
            let _ = w.admit(&format!("k{i}"), 1_000_000, now);
        }
        assert!(w.0.len() <= MAX_KEYS);
    }

    #[test]
    fn github_scan_has_user_and_global_caps() {
        let limits = PublicLimits::default();
        let first = uuid::Uuid::from_u128(1);
        let per_user = GITHUB_SCAN_PER_USER / GITHUB_SCAN_COST;
        for _ in 0..per_user {
            assert_eq!(limits.github_scan(first, GITHUB_SCAN_COST), Ok(()));
        }
        assert!(limits.github_scan(first, 1).is_err(), "plafond du compte");
        // Les refus du compte n'entament pas le plafond global.
        for _ in 0..50 {
            let _ = limits.github_scan(first, GITHUB_ANALYSIS_COST);
        }
        let mut admitted = GITHUB_SCAN_PER_USER;
        let mut user = 2u128;
        while admitted < GITHUB_SCAN_GLOBAL {
            assert_eq!(
                limits.github_scan(uuid::Uuid::from_u128(user), GITHUB_SCAN_COST),
                Ok(())
            );
            admitted += GITHUB_SCAN_COST;
            user += 1;
        }
        let fresh = uuid::Uuid::from_u128(1_000_000);
        let retry = limits.github_scan(fresh, 1).unwrap_err();
        assert!((1..=60).contains(&retry), "plafond global : {retry}");
        // Refuse par l'instance : le compte garde tout son credit.
        let tables = limits.tables();
        assert_eq!(
            tables.github_scan.0.get(&fresh.to_string()).map(|e| e.1),
            Some(0)
        );
    }

    /// L'analyse Compose coute ses appels reels au pire (17 depuis C9 : 6
    /// fichiers d'indices en plus) : un compte en fait au plus
    /// `GITHUB_SCAN_PER_USER / 17` par fenetre, et un reste trop petit
    /// refuse.
    #[test]
    fn analysis_counts_its_real_github_calls() {
        assert_eq!((GITHUB_SCAN_COST, GITHUB_ANALYSIS_COST), (5, 17));
        let limits = PublicLimits::default();
        let user = uuid::Uuid::from_u128(7);
        let n = GITHUB_SCAN_PER_USER / GITHUB_ANALYSIS_COST;
        for _ in 0..n {
            assert_eq!(limits.github_scan(user, GITHUB_ANALYSIS_COST), Ok(()));
        }
        assert!(limits.github_scan(user, GITHUB_ANALYSIS_COST).is_err());
        let left = GITHUB_SCAN_PER_USER - n * GITHUB_ANALYSIS_COST;
        for _ in 0..left {
            assert_eq!(limits.github_scan(user, 1), Ok(()), "reste du credit");
        }
        assert!(limits.github_scan(user, 1).is_err());
    }

    /// Plafond par adresse seulement : de nombreuses adresses passent toutes
    /// (le budget de l'instance ne compte que les echecs).
    #[test]
    fn enroll_ip_caps_each_address_only() {
        let limits = PublicLimits::default();
        let first: IpAddr = "198.51.100.1".parse().unwrap();
        for _ in 0..ENROLL_PER_IP {
            assert_eq!(limits.enroll_ip(first), Ok(()));
        }
        assert!(limits.enroll_ip(first).is_err(), "plafond de l'adresse");
        for i in 0..(ENROLL_GLOBAL as usize * 3) {
            assert_eq!(limits.enroll_ip(v6(i)), Ok(()));
        }
        assert_eq!(limits.enroll_budget(), Ok(()), "aucun echec compte");
    }

    /// Budget d'echecs : epuise apres `ENROLL_GLOBAL` echecs, signale une
    /// seule fois par fenetre, rouvert a la fenetre suivante.
    #[test]
    fn enroll_failure_budget_warns_once_per_window() {
        let mut budget = FailureBudget::default();
        let now = Instant::now();
        for _ in 0..ENROLL_GLOBAL {
            assert_eq!(budget.check(ENROLL_GLOBAL, now), Ok(()));
            budget.record(now);
        }
        let first = budget.check(ENROLL_GLOBAL, now).unwrap_err();
        assert_eq!(first.warn, Some(ENROLL_GLOBAL));
        assert!((1..=60).contains(&first.retry_after));
        for _ in 0..10 {
            budget.record(now);
            assert_eq!(budget.check(ENROLL_GLOBAL, now).unwrap_err().warn, None);
        }
        let later = now + WINDOW;
        assert_eq!(
            budget.check(ENROLL_GLOBAL, later),
            Ok(()),
            "fenetre suivante"
        );
        for _ in 0..ENROLL_GLOBAL {
            budget.record(later);
        }
        assert_eq!(
            budget.check(ENROLL_GLOBAL, later).unwrap_err().warn,
            Some(ENROLL_GLOBAL),
            "de nouveau signale"
        );
    }

    /// 503 : une ligne au premier, puis au plus une par fenetre avec le
    /// nombre de refus depuis la precedente ; chacun compte dans le budget.
    #[test]
    fn enroll_unavailable_is_logged_once_per_window_and_not_counted() {
        let mut log = LogOnce::default();
        let now = Instant::now();
        assert_eq!(log.hit(now), Some(1));
        for _ in 0..5 {
            assert_eq!(log.hit(now + Duration::from_secs(30)), None);
        }
        assert_eq!(
            log.hit(now + WINDOW),
            Some(6),
            "5 non signales, plus celui-ci"
        );
        assert_eq!(log.hit(now + WINDOW), None);

        // Un 503 est une panne de l'instance, pas un essai d'attaquant : il
        // n'entame pas le budget d'echecs (revue P10).
        let limits = PublicLimits::default();
        for _ in 0..ENROLL_GLOBAL {
            let _ = limits.enroll_unavailable();
        }
        assert!(limits.enroll_budget().is_ok(), "503 non comptes");
    }

    /// IPv6 /64 numero `i` (un /48 en contient 65 536).
    fn v6(i: usize) -> IpAddr {
        format!("2001:db8:7:{:x}::1", i).parse().unwrap()
    }

    /// Rafale de sources distinctes, table pleine, chacune au plafond : une
    /// nouvelle source, une livraison GitHub et un hook valide passent
    /// toujours (aucun compteur partage, echec ouvert a l'eviction).
    #[test]
    fn a_flood_of_sources_never_locks_out_others() {
        let limits = PublicLimits::default();
        for i in 0..MAX_KEYS + 200 {
            for _ in 0..HOOK_PER_IP {
                let _ = limits.hook_ip(v6(i));
            }
            for _ in 0..WEBHOOK_PER_IP {
                let _ = limits.webhook_ip(v6(i));
            }
            // Hooks valides (secrets fuites) declenches jusqu'au plafond.
            let hook = uuid::Uuid::from_u128(i as u128);
            for _ in 0..HOOK_PER_HOOK {
                let _ = limits.hook(hook);
            }
        }
        {
            let tables = limits.tables();
            for (name, t) in [
                ("hook_ip", &tables.hook_ip),
                ("hook", &tables.hook),
                ("webhook_ip", &tables.webhook_ip),
            ] {
                assert_eq!(t.0.len(), MAX_KEYS, "table {name} pleine");
            }
        }
        let github: IpAddr = "140.82.112.1".parse().unwrap();
        assert_eq!(limits.webhook_ip(github), Ok(()), "livraison GitHub");
        assert_eq!(limits.hook(uuid::Uuid::new_v4()), Ok(()), "hook valide");
        assert_eq!(
            limits.hook_ip(v6(MAX_KEYS + 500)),
            Ok(()),
            "nouvelle source"
        );
        // La source qui inonde reste, elle, bornee.
        let last = v6(MAX_KEYS + 199);
        assert!(limits.hook_ip(last).is_err());
        assert!(limits.tables().hook_ip.0.len() <= MAX_KEYS);
    }
}
