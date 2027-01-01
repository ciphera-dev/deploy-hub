//! Caches memoire bornes de la detection « Nouveau projet » : evitent de
//! rappeler GitHub pour le meme depot, la meme branche ou le meme commit
//! pendant quelques minutes (un utilisateur qui change de liste, ou
//! plusieurs comptes sur le meme depot).
//!
//! - Chaque table a une duree de vie et un nombre d'entrees maximal. Table
//!   pleine : les entrees echues sont purgees, puis la plus ancienne est
//!   evincee (O(n) sous le verrou, n borne a quelques centaines).
//! - Seuls des resultats deja calcules et bornes sont gardes (noms de
//!   branches, chemins Compose retenus, services analyses) : jamais un jeton,
//!   ni le contenu d'un fichier, ni l'arbre complet d'un depot.
//! - Les cles portent un commit precis (`sha`) pour les fichiers et les
//!   services : un nouveau commit donne une nouvelle cle. La tete d'une
//!   branche et la liste des branches vivent moins longtemps.
//! - Le cache ne remplace pas le controle d'acces : chaque route redemande
//!   le jeton d'installation du depot (lui-meme en cache) avant de lire ici.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use api_types::github::{
    ComposeAnalysis, ComposeFiles, ComposeServices, EnvAnalysis, GithubBranches,
};

/// Installation d'un depot (`GET /repos/{depot}/installation`).
pub const INSTALLATION_TTL: Duration = Duration::from_secs(5 * 60);
/// Liste des branches d'un depot.
pub const BRANCHES_TTL: Duration = Duration::from_secs(60);
/// Commit en tete d'une branche.
pub const HEAD_TTL: Duration = Duration::from_secs(30);
/// Fichiers Compose et services d'un commit (contenu immuable).
pub const COMMIT_TTL: Duration = Duration::from_secs(5 * 60);
/// Entrees au plus par table.
pub const MAX_ENTRIES: usize = 256;

/// Octets au plus des analyses gardees (taille serialisee, somme des
/// entrees) : borne la memoire meme si chaque entree est proche de
/// `compose_analysis::MAX_ANALYSIS_BYTES`. Poids approche : en memoire, une
/// analyse faite de petites `String` et `Vec` occupe environ 2 a 4 fois sa
/// taille JSON (en-tetes, allocations, capacite), soit 16 a 32 Mio au pire.
pub const MAX_ANALYSIS_CACHE_BYTES: usize = 8 * 1024 * 1024;

/// Entree : insertion, valeur, poids en octets (0 si la table n'est bornee
/// qu'en nombre).
type Entry<V> = (Instant, V, usize);

struct Table<K, V> {
    map: HashMap<K, Entry<V>>,
    /// Somme des poids.
    bytes: usize,
}

/// Table cle -> valeur, bornee en duree, en nombre d'entrees et, si
/// `max_bytes` est non nul, en octets.
pub struct TtlCache<K, V> {
    ttl: Duration,
    max: usize,
    max_bytes: usize,
    table: Mutex<Table<K, V>>,
}

impl<K: Eq + Hash + Clone, V: Clone> TtlCache<K, V> {
    pub fn new(ttl: Duration, max: usize) -> Self {
        Self::with_bytes(ttl, max, 0)
    }

    /// Table aussi bornee a `max_bytes` octets (poids donnes a
    /// [`insert_sized`](Self::insert_sized)).
    pub fn with_bytes(ttl: Duration, max: usize, max_bytes: usize) -> Self {
        Self {
            ttl,
            max,
            max_bytes,
            table: Mutex::new(Table {
                map: HashMap::new(),
                bytes: 0,
            }),
        }
    }

    fn table(&self) -> MutexGuard<'_, Table<K, V>> {
        // Aucune operation ne panique sous ce verrou.
        self.table.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Valeur encore valide pour `key`.
    pub fn get(&self, key: &K) -> Option<V> {
        let now = Instant::now();
        let mut t = self.table();
        match t.map.get(key) {
            Some((at, v, _)) if now.duration_since(*at) < self.ttl => Some(v.clone()),
            Some(_) => {
                if let Some((_, _, w)) = t.map.remove(key) {
                    t.bytes -= w;
                }
                None
            }
            None => None,
        }
    }

    pub fn insert(&self, key: K, value: V) {
        self.insert_sized(key, value, 0);
    }

    /// Insere `value` de poids `bytes` ; une valeur plus lourde que tout le
    /// budget n'est pas gardee. Purge les entrees echues puis evince les plus
    /// anciennes tant que le nombre ou le poids depasse (O(n) sous le verrou,
    /// n borne par `max`).
    pub fn insert_sized(&self, key: K, value: V, bytes: usize) {
        if self.max_bytes > 0 && bytes > self.max_bytes {
            self.remove(&key);
            return;
        }
        let now = Instant::now();
        let ttl = self.ttl;
        let mut t = self.table();
        if let Some((_, _, w)) = t.map.remove(&key) {
            t.bytes -= w;
        }
        let over = |t: &Table<K, V>| {
            t.map.len() >= self.max || (self.max_bytes > 0 && t.bytes + bytes > self.max_bytes)
        };
        if over(&t) {
            let mut freed = 0;
            t.map.retain(|_, (at, _, w)| {
                let keep = now.duration_since(*at) < ttl;
                if !keep {
                    freed += *w;
                }
                keep
            });
            t.bytes -= freed;
        }
        while over(&t) {
            let Some(oldest) = t
                .map
                .iter()
                .min_by_key(|(_, (at, _, _))| *at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some((_, _, w)) = t.map.remove(&oldest) {
                t.bytes -= w;
            }
        }
        t.bytes += bytes;
        t.map.insert(key, (now, value, bytes));
    }

    pub fn remove(&self, key: &K) {
        let mut t = self.table();
        if let Some((_, _, w)) = t.map.remove(key) {
            t.bytes -= w;
        }
    }

    pub fn clear(&self) {
        let mut t = self.table();
        t.map.clear();
        t.bytes = 0;
    }

    pub fn len(&self) -> usize {
        self.table().map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Somme des poids gardes.
    pub fn bytes(&self) -> usize {
        self.table().bytes
    }
}

/// Resultat de l'analyse d'un fichier Compose, garde tel quel (un fichier
/// illisible n'est pas relu ni re-analyse a chaque appel).
#[derive(Clone)]
pub enum ServicesOutcome {
    Found(ComposeServices),
    NotFile,
    TooLarge,
    Unreadable,
    TooManyServices,
}

/// Resultat de l'analyse d'un fichier Compose pour l'assistant (memes
/// issues que `ServicesOutcome`). `Arc` : une lecture du cache ne recopie
/// pas l'analyse.
#[derive(Clone)]
pub enum AnalysisOutcome {
    Found(Arc<ComposeAnalysis>),
    NotFile,
    TooLarge,
    Unreadable,
    TooManyServices,
    /// Analyse serialisee au-dela de `compose_analysis::MAX_ANALYSIS_BYTES`.
    TooBig,
}

/// Tables de la detection.
pub struct ScanCache {
    /// Depot -> branches.
    pub branches: TtlCache<String, GithubBranches>,
    /// (depot, branche) -> commit en tete.
    pub heads: TtlCache<(String, String), String>,
    /// (depot, commit) -> fichiers Compose retenus.
    pub files: TtlCache<(String, String), ComposeFiles>,
    /// (depot, commit, chemin) -> services.
    pub services: TtlCache<(String, String, String), ServicesOutcome>,
    /// (depot, commit, chemin) -> analyse (sans valeur de variable).
    pub analyses: TtlCache<(String, String, String), AnalysisOutcome>,
    /// (depot, commit, Dockerfile) -> variables hors Compose (sans valeur).
    pub envs: TtlCache<(String, String, String), Arc<EnvAnalysis>>,
}

impl Default for ScanCache {
    fn default() -> Self {
        Self {
            branches: TtlCache::new(BRANCHES_TTL, MAX_ENTRIES),
            heads: TtlCache::new(HEAD_TTL, MAX_ENTRIES),
            files: TtlCache::new(COMMIT_TTL, MAX_ENTRIES),
            services: TtlCache::new(COMMIT_TTL, MAX_ENTRIES),
            analyses: TtlCache::with_bytes(COMMIT_TTL, MAX_ENTRIES, MAX_ANALYSIS_CACHE_BYTES),
            envs: TtlCache::with_bytes(COMMIT_TTL, MAX_ENTRIES, MAX_ANALYSIS_CACHE_BYTES),
        }
    }
}

impl ScanCache {
    pub fn clear(&self) {
        self.branches.clear();
        self.heads.clear();
        self.files.clear();
        self.services.clear();
        self.analyses.clear();
        self.envs.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_expire() {
        let c: TtlCache<u32, u32> = TtlCache::new(Duration::ZERO, 4);
        c.insert(1, 1);
        assert_eq!(c.get(&1), None);
        assert!(c.is_empty(), "entree echue retiree a la lecture");
        let c: TtlCache<u32, u32> = TtlCache::new(Duration::from_secs(60), 4);
        c.insert(1, 10);
        assert_eq!(c.get(&1), Some(10));
        c.remove(&1);
        assert_eq!(c.get(&1), None);
    }

    #[test]
    fn size_is_bounded() {
        let c: TtlCache<u32, u32> = TtlCache::new(Duration::from_secs(60), 3);
        for i in 0..10 {
            c.insert(i, i);
            assert!(c.len() <= 3);
        }
        assert_eq!(c.get(&9), Some(9), "la derniere entree reste");
        // Remplacer une cle presente n'evince rien.
        c.insert(9, 90);
        assert_eq!(c.len(), 3);
        assert_eq!(c.get(&9), Some(90));
    }

    #[test]
    fn weight_is_bounded() {
        let c: TtlCache<u32, u32> = TtlCache::with_bytes(Duration::from_secs(60), 100, 1_000);
        for i in 0..50 {
            c.insert_sized(i, i, 300);
            assert!(c.bytes() <= 1_000, "{} octets", c.bytes());
        }
        assert_eq!(c.len(), 3);
        assert_eq!(c.get(&49), Some(49), "la derniere entree reste");
        // Remplacer une cle rend son ancien poids.
        c.insert_sized(49, 1, 100);
        assert_eq!(c.bytes(), 700);
        // Plus lourde que tout le budget : jamais gardee, l'ancienne valeur part.
        c.insert_sized(49, 2, 2_000);
        assert_eq!(c.get(&49), None);
        assert_eq!(c.bytes(), 600);
        c.clear();
        assert_eq!(c.bytes(), 0);
    }
}
