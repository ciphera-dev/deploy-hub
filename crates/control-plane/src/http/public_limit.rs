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
/// depot, tete de branche, fichier Compose, arbre, `.env.example` et
/// `MAX_DOCKERFILES` Dockerfiles.
pub const GITHUB_ANALYSIS_COST: u32 =
    TOKEN_CALLS + 4 + crate::connectors::github::compose_analysis::MAX_DOCKERFILES as u32;
/// Appels de la route d'enrolement d'un agent par IP et par fenetre
/// (reussis ou non), avant tout hachage de jeton ou lecture de la CSR.
pub const ENROLL_PER_IP: u32 = 10;
/// Les memes appels pour toute l'instance, toutes adresses confondues :
/// borne le travail (verification de CSR, base) d'une rafale venue de
/// nombreuses adresses. Un enrolement legitime ne fait que quelques appels ;
/// au pire, une rafale retarde l'ajout d'un serveur d'une minute.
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
    /// Une seule cle : jamais evincee par les adresses.
    enroll_global: Windows,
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

    /// Appel de la route d'enrolement d'un agent depuis `ip` : plafond de
    /// l'adresse, puis plafond de l'instance (un appel refuse par l'adresse
    /// n'entame pas celui de l'instance).
    pub fn enroll_ip(&self, ip: IpAddr) -> Result<(), u64> {
        let now = Instant::now();
        let mut tables = self.tables();
        tables
            .enroll_ip
            .admit(IpKey::login(ip).as_str(), ENROLL_PER_IP, now)?;
        tables.enroll_global.admit("instance", ENROLL_GLOBAL, now)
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

    /// L'analyse Compose coute ses appels reels au pire (11) : un compte en
    /// fait au plus `GITHUB_SCAN_PER_USER / 11` par fenetre, et un reste trop
    /// petit refuse.
    #[test]
    fn analysis_counts_its_real_github_calls() {
        assert_eq!((GITHUB_SCAN_COST, GITHUB_ANALYSIS_COST), (5, 11));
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

    #[test]
    fn enroll_has_address_and_instance_caps() {
        let limits = PublicLimits::default();
        let first: IpAddr = "198.51.100.1".parse().unwrap();
        for _ in 0..ENROLL_PER_IP {
            assert_eq!(limits.enroll_ip(first), Ok(()));
        }
        assert!(limits.enroll_ip(first).is_err(), "plafond de l'adresse");
        // Les refus de l'adresse n'entament pas le plafond de l'instance.
        for _ in 0..50 {
            let _ = limits.enroll_ip(first);
        }
        let mut admitted = ENROLL_PER_IP;
        let mut i = 0usize;
        while admitted < ENROLL_GLOBAL {
            assert_eq!(limits.enroll_ip(v6(i)), Ok(()));
            admitted += 1;
            i += 1;
        }
        let retry = limits.enroll_ip(v6(MAX_KEYS)).unwrap_err();
        assert!((1..=60).contains(&retry), "plafond de l'instance : {retry}");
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
