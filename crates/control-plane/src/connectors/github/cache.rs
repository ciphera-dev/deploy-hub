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
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use api_types::github::{ComposeAnalysis, ComposeFiles, ComposeServices, GithubBranches};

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

/// Table cle -> (insertion, valeur), bornee en duree et en taille.
pub struct TtlCache<K, V> {
    ttl: Duration,
    max: usize,
    map: Mutex<HashMap<K, (Instant, V)>>,
}

impl<K: Eq + Hash + Clone, V: Clone> TtlCache<K, V> {
    pub fn new(ttl: Duration, max: usize) -> Self {
        Self {
            ttl,
            max,
            map: Mutex::new(HashMap::new()),
        }
    }

    fn map(&self) -> MutexGuard<'_, HashMap<K, (Instant, V)>> {
        // Aucune operation ne panique sous ce verrou.
        self.map.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Valeur encore valide pour `key`.
    pub fn get(&self, key: &K) -> Option<V> {
        let now = Instant::now();
        let mut map = self.map();
        match map.get(key) {
            Some((at, v)) if now.duration_since(*at) < self.ttl => Some(v.clone()),
            Some(_) => {
                map.remove(key);
                None
            }
            None => None,
        }
    }

    pub fn insert(&self, key: K, value: V) {
        let now = Instant::now();
        let ttl = self.ttl;
        let mut map = self.map();
        if !map.contains_key(&key) && map.len() >= self.max {
            map.retain(|_, (at, _)| now.duration_since(*at) < ttl);
            if map.len() >= self.max
                && let Some(oldest) = map
                    .iter()
                    .min_by_key(|(_, (at, _))| *at)
                    .map(|(k, _)| k.clone())
            {
                map.remove(&oldest);
            }
        }
        map.insert(key, (now, value));
    }

    pub fn remove(&self, key: &K) {
        self.map().remove(key);
    }

    pub fn clear(&self) {
        self.map().clear();
    }

    pub fn len(&self) -> usize {
        self.map().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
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
/// issues que `ServicesOutcome`).
#[derive(Clone)]
pub enum AnalysisOutcome {
    Found(Box<ComposeAnalysis>),
    NotFile,
    TooLarge,
    Unreadable,
    TooManyServices,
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
}

impl Default for ScanCache {
    fn default() -> Self {
        Self {
            branches: TtlCache::new(BRANCHES_TTL, MAX_ENTRIES),
            heads: TtlCache::new(HEAD_TTL, MAX_ENTRIES),
            files: TtlCache::new(COMMIT_TTL, MAX_ENTRIES),
            services: TtlCache::new(COMMIT_TTL, MAX_ENTRIES),
            analyses: TtlCache::new(COMMIT_TTL, MAX_ENTRIES),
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
}
