//! Installations de la GitHub App, pour le statut du connecteur.
//!
//! - Source : `GET /app/installations` (JWT de l'App), puis, pour une
//!   installation sur des depots choisis, `total_count` de
//!   `GET /installation/repositories?per_page=1` (jeton d'installation en
//!   lecture des metadonnees, garde en memoire seulement). Rien n'est stocke
//!   en base.
//! - Plafond de l'instance : au plus une lecture aupres de GitHub par
//!   [`REFRESH_INTERVAL`], tous comptes confondus, une seule a la fois ; un
//!   echec n'est pas retente avant la fin de l'intervalle. Un webhook
//!   `installation` ou `installation_repositories` (signature deja verifiee)
//!   oublie l'etat garde, mais deux lectures restent espacees d'au moins
//!   [`MIN_INTERVAL`] (une livraison rejouee ne permet pas de rafale).
//! - Un appel arrive pendant une lecture en cours attend son resultat (borne)
//!   au lieu de rendre l'etat precedent.
//! - Jamais bloquant : la lecture est bornee ([`FETCH_TIMEOUT`]) ; GitHub lent
//!   ou injoignable donne le dernier etat connu (`stale`) ou rien (`unknown`).
//! - Les donnees de GitHub sont validees (login, type de compte, selection,
//!   identifiant) ; une entree invalide est ecartee. L'URL de gestion est
//!   construite ici, jamais recopiee d'une reponse ; l'identifiant
//!   d'installation n'apparait que dans cette URL.

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use api_types::github::{
    GithubAccountType, GithubInstallation, GithubInstallationsState, GithubRepositorySelection,
};
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::Value;

use super::StoredApp;
use super::app::{GithubError, app_jwt};
use crate::secrets::labels;
use crate::state::AppState;

/// Intervalle entre deux lectures aupres de GitHub (instance).
pub const REFRESH_INTERVAL: Duration = Duration::from_secs(20);
/// Ecart minimal entre deux lectures, meme apres un oubli (webhook).
pub const MIN_INTERVAL: Duration = Duration::from_secs(2);
/// Duree maximale d'une lecture complete (liste et comptages).
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(6);
/// Duree maximale de la liste des installations.
const LIST_TIMEOUT: Duration = Duration::from_secs(4);
/// Les comptages s'arretent a cette duree depuis le debut de la lecture
/// (marge avant [`FETCH_TIMEOUT`] : la liste n'est jamais perdue).
const COUNT_DEADLINE: Duration = Duration::from_secs(5);
/// Duree maximale d'un comptage de depots.
const COUNT_TIMEOUT: Duration = Duration::from_secs(2);
/// Installations retenues au plus (une page de GitHub).
pub const MAX_INSTALLATIONS: usize = 100;
/// Installations dont les depots sont comptes au plus, par lecture.
pub const MAX_COUNTED: usize = 10;

type Listed = (Vec<GithubInstallation>, GithubInstallationsState);

#[derive(Default)]
struct Snapshot {
    /// Derniere liste lue et sa date.
    value: Option<(Instant, Vec<GithubInstallation>)>,
    /// Derniere tentative (reussie ou non) : oubliee par `clear`.
    attempted: Option<Instant>,
    /// Debut de la derniere lecture : jamais oublie (ecart minimal).
    started: Option<Instant>,
}

/// Etat garde des installations, partage par toute l'instance.
pub struct InstallationsCache {
    interval: Duration,
    min_interval: Duration,
    timeout: Duration,
    data: Mutex<Snapshot>,
    /// Une seule lecture aupres de GitHub a la fois.
    fetching: tokio::sync::Mutex<()>,
    /// Incremente a chaque oubli : le resultat d'une lecture commencee avant
    /// n'est pas garde.
    generation: AtomicU64,
}

impl InstallationsCache {
    pub fn new(interval: Duration, min_interval: Duration, timeout: Duration) -> Self {
        Self {
            interval,
            min_interval,
            timeout,
            data: Mutex::new(Snapshot::default()),
            fetching: tokio::sync::Mutex::new(()),
            generation: AtomicU64::new(0),
        }
    }

    fn data(&self) -> MutexGuard<'_, Snapshot> {
        // Aucune operation ne panique sous ce verrou.
        self.data.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Oublie l'etat garde (installation modifiee, App deconnectee). L'ecart
    /// minimal entre deux lectures est conserve.
    pub fn clear(&self) {
        let mut data = self.data();
        data.value = None;
        data.attempted = None;
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    /// Etat garde s'il est frais ; sinon le resultat de la lecture en cours
    /// (attendu au plus le delai d'une lecture) ; sinon une lecture par
    /// `fetch` si aucune tentative n'a eu lieu dans l'intervalle ; sinon le
    /// dernier etat connu.
    pub async fn get<F, Fut>(&self, fetch: F) -> Listed
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Vec<GithubInstallation>, GithubError>>,
    {
        if let Some(fresh) = self.fresh() {
            return fresh;
        }
        let _guard = match self.fetching.try_lock() {
            Ok(guard) => guard,
            Err(_) => {
                // Lecture en cours : son resultat, plutot que l'etat precedent.
                let _ =
                    tokio::time::timeout(self.timeout + self.min_interval, self.fetching.lock())
                        .await;
                return self.settled();
            }
        };
        // Une lecture vient peut-etre de se terminer.
        if let Some(fresh) = self.fresh() {
            return fresh;
        }
        let wait = {
            let data = self.data();
            if data
                .attempted
                .is_some_and(|at| at.elapsed() < self.interval)
            {
                return fallback(known(&data));
            }
            data.started.map_or(Duration::ZERO, |at| {
                self.min_interval.saturating_sub(at.elapsed())
            })
        };
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        let generation = {
            let mut data = self.data();
            let now = Instant::now();
            data.attempted = Some(now);
            data.started = Some(now);
            self.generation.load(Ordering::SeqCst)
        };
        match tokio::time::timeout(self.timeout, fetch()).await {
            Ok(Ok(list)) => {
                let mut data = self.data();
                if self.generation.load(Ordering::SeqCst) == generation {
                    data.value = Some((Instant::now(), list.clone()));
                }
                (list, GithubInstallationsState::Fresh)
            }
            Ok(Err(e)) => {
                tracing::warn!(error = ?e, "installations GitHub non lues");
                self.settled()
            }
            Err(_) => {
                tracing::warn!("installations GitHub non lues : delai depasse");
                self.settled()
            }
        }
    }

    /// Etat garde encore frais.
    fn fresh(&self) -> Option<Listed> {
        let data = self.data();
        match &data.value {
            Some((at, list)) if at.elapsed() < self.interval => {
                Some((list.clone(), GithubInstallationsState::Fresh))
            }
            _ => None,
        }
    }

    /// Etat garde frais, sinon le dernier etat connu.
    fn settled(&self) -> Listed {
        self.fresh()
            .unwrap_or_else(|| fallback(known(&self.data())))
    }
}

impl Default for InstallationsCache {
    fn default() -> Self {
        Self::new(REFRESH_INTERVAL, MIN_INTERVAL, FETCH_TIMEOUT)
    }
}

fn known(data: &Snapshot) -> Option<Vec<GithubInstallation>> {
    data.value.as_ref().map(|(_, list)| list.clone())
}

fn fallback(known: Option<Vec<GithubInstallation>>) -> Listed {
    match known {
        Some(list) => (list, GithubInstallationsState::Stale),
        None => (Vec::new(), GithubInstallationsState::Unknown),
    }
}

/// Login GitHub : 1 a 39 caracteres `[A-Za-z0-9-]`, sans tiret initial.
pub(crate) fn login_ok(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 39
        && value.starts_with(|c: char| c.is_ascii_alphanumeric())
        && value.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Page de gestion d'une installation (login deja valide, `id` > 0).
pub(crate) fn manage_url(id: i64, login: &str, kind: GithubAccountType) -> String {
    match kind {
        GithubAccountType::User => format!("https://github.com/settings/installations/{id}"),
        GithubAccountType::Organization => {
            format!("https://github.com/organizations/{login}/settings/installations/{id}")
        }
    }
}

/// Entree de `GET /app/installations`, desserialisee directement depuis le
/// corps (borne) : une entree illisible devient `Invalid`, sans faire
/// echouer la liste ni construire d'arbre JSON pour le corps entier.
#[derive(Deserialize)]
#[serde(untagged)]
enum Entry {
    Valid(RawInstallation),
    Invalid(IgnoredAny),
}

#[derive(Deserialize)]
struct RawInstallation {
    id: i64,
    account: RawAccount,
    repository_selection: String,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    suspended_at: Option<Value>,
}

#[derive(Deserialize)]
struct RawAccount {
    login: String,
    #[serde(rename = "type")]
    kind: String,
}

/// Entree validee : (identifiant, installation).
fn parse(entry: Entry) -> Option<(i64, GithubInstallation)> {
    let Entry::Valid(raw) = entry else {
        return None;
    };
    if raw.id <= 0 || !login_ok(&raw.account.login) {
        return None;
    }
    let account_type = match raw.account.kind.as_str() {
        "User" => GithubAccountType::User,
        "Organization" => GithubAccountType::Organization,
        _ => return None,
    };
    let repository_selection = match raw.repository_selection.as_str() {
        "all" => GithubRepositorySelection::All,
        "selected" => GithubRepositorySelection::Selected,
        _ => return None,
    };
    let created_at = raw
        .created_at
        .and_then(|t| t.parse::<jiff::Timestamp>().ok())
        .map(|t| t.to_string());
    let suspended = raw.suspended_at.is_some_and(|v| !v.is_null());
    Some((
        raw.id,
        GithubInstallation {
            manage_url: manage_url(raw.id, &raw.account.login, account_type),
            account: raw.account.login,
            account_type,
            repository_selection,
            repository_count: None,
            suspended,
            created_at,
        },
    ))
}

/// Installations de l'App enregistree, avec le plafond et le delai de
/// l'instance.
pub(crate) async fn view(state: &AppState, app: &StoredApp) -> Listed {
    state.github.install_state.get(|| fetch(state, app)).await
}

async fn fetch(state: &AppState, app: &StoredApp) -> Result<Vec<GithubInstallation>, GithubError> {
    let started = Instant::now();
    let pem = state
        .secrets
        .open_bound(labels::GITHUB_PRIVATE_KEY, &app.private_key_sealed)
        .map_err(|_| GithubError::Key)?;
    let now = state.clock.unix_secs() as i64;
    let base = &state.cfg.github_api_url;
    let jwt = app_jwt(app.app_id, &pem, now)?;
    let entries = tokio::time::timeout(
        LIST_TIMEOUT,
        state.github.app_installations::<Entry>(base, &jwt),
    )
    .await
    .map_err(|_| GithubError::Transport)??;
    let deadline = started + COUNT_DEADLINE;
    let mut list = Vec::new();
    let mut skipped = 0usize;
    let mut counted = 0usize;
    for entry in entries.into_iter().take(MAX_INSTALLATIONS) {
        let Some((id, mut installation)) = parse(entry) else {
            skipped += 1;
            continue;
        };
        let countable = installation.repository_selection == GithubRepositorySelection::Selected
            && !installation.suspended
            && counted < MAX_COUNTED;
        let left = deadline.saturating_duration_since(Instant::now());
        if countable && !left.is_zero() {
            counted += 1;
            match tokio::time::timeout(
                left.min(COUNT_TIMEOUT),
                state
                    .github
                    .installation_repository_count(base, &jwt, id, now),
            )
            .await
            {
                Ok(Ok(count)) => installation.repository_count = Some(count),
                Ok(Err(e)) => {
                    tracing::warn!(error = ?e, "depots d'une installation GitHub non comptes")
                }
                Err(_) => {
                    tracing::warn!("depots d'une installation GitHub non comptes : delai depasse")
                }
            }
        }
        list.push(installation);
    }
    if skipped > 0 {
        tracing::warn!(skipped, "installations GitHub ecartees : donnees invalides");
    }
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn one(account: &str) -> Vec<GithubInstallation> {
        vec![GithubInstallation {
            account: account.to_string(),
            account_type: GithubAccountType::User,
            repository_selection: GithubRepositorySelection::All,
            repository_count: None,
            suspended: false,
            created_at: None,
            manage_url: manage_url(1, account, GithubAccountType::User),
        }]
    }

    async fn never(why: &'static str) -> Result<Vec<GithubInstallation>, GithubError> {
        panic!("{why}")
    }

    fn accounts(listed: &Listed) -> Vec<&str> {
        listed.0.iter().map(|i| i.account.as_str()).collect()
    }

    #[tokio::test]
    async fn fresh_value_is_served_without_fetch() {
        let cache = InstallationsCache::new(
            Duration::from_secs(60),
            Duration::ZERO,
            Duration::from_secs(1),
        );
        let first = cache.get(|| async { Ok(one("a")) }).await;
        assert_eq!(first.1, GithubInstallationsState::Fresh);
        let second = cache
            .get(|| never("GitHub rappele dans l'intervalle"))
            .await;
        assert_eq!(accounts(&second), ["a"]);
        assert_eq!(second.1, GithubInstallationsState::Fresh);
    }

    #[tokio::test]
    async fn failure_after_expiry_serves_last_known_state() {
        let cache = InstallationsCache::new(Duration::ZERO, Duration::ZERO, Duration::from_secs(1));
        cache.get(|| async { Ok(one("a")) }).await;
        let stale = cache.get(|| async { Err(GithubError::Transport) }).await;
        assert_eq!(accounts(&stale), ["a"]);
        assert_eq!(stale.1, GithubInstallationsState::Stale);
        let fresh = cache.get(|| async { Ok(one("b")) }).await;
        assert_eq!(accounts(&fresh), ["b"]);
        assert_eq!(fresh.1, GithubInstallationsState::Fresh);
    }

    #[tokio::test]
    async fn failure_is_not_retried_within_the_interval() {
        let cache = InstallationsCache::new(
            Duration::from_secs(60),
            Duration::ZERO,
            Duration::from_secs(1),
        );
        let first = cache.get(|| async { Err(GithubError::Status(500)) }).await;
        assert_eq!(first.1, GithubInstallationsState::Unknown);
        assert!(first.0.is_empty());
        let second = cache.get(|| never("echec retente dans l'intervalle")).await;
        assert_eq!(second.1, GithubInstallationsState::Unknown);
        // Oubli (webhook) : nouvelle lecture permise.
        cache.clear();
        let third = cache.get(|| async { Ok(one("c")) }).await;
        assert_eq!(accounts(&third), ["c"]);
    }

    #[tokio::test]
    async fn slow_fetch_times_out() {
        let cache = InstallationsCache::new(
            Duration::from_secs(60),
            Duration::ZERO,
            Duration::from_millis(50),
        );
        let listed = cache
            .get(|| async {
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok(one("late"))
            })
            .await;
        assert_eq!(listed.1, GithubInstallationsState::Unknown);
    }

    #[tokio::test]
    async fn clear_during_fetch_discards_the_result() {
        let cache = InstallationsCache::new(
            Duration::from_secs(60),
            Duration::ZERO,
            Duration::from_secs(1),
        );
        let listed = cache
            .get(|| async {
                cache.clear();
                Ok(one("old"))
            })
            .await;
        // Le resultat est rendu a l'appelant, mais pas garde.
        assert_eq!(accounts(&listed), ["old"]);
        let next = cache.get(|| async { Ok(one("new")) }).await;
        assert_eq!(accounts(&next), ["new"]);
    }

    /// Deux appels simultanes : le second attend la lecture en cours et
    /// rend son resultat, avec un seul appel a GitHub.
    #[tokio::test]
    async fn concurrent_calls_share_the_running_fetch() {
        use std::sync::atomic::AtomicUsize;
        let cache = InstallationsCache::new(
            Duration::from_secs(60),
            Duration::ZERO,
            Duration::from_secs(2),
        );
        let counter = AtomicUsize::new(0);
        let calls = &counter;
        let fetch = move || async move {
            calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(150)).await;
            Ok(one("new"))
        };
        let (a, b) = tokio::join!(cache.get(fetch), cache.get(fetch));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        for listed in [&a, &b] {
            assert_eq!(accounts(listed), ["new"]);
            assert_eq!(listed.1, GithubInstallationsState::Fresh);
        }
    }

    /// Apres un oubli (webhook, eventuellement rejoue), deux lectures restent
    /// espacees de l'ecart minimal.
    #[tokio::test]
    async fn clear_keeps_the_minimal_interval() {
        let gap = Duration::from_millis(300);
        let cache = InstallationsCache::new(Duration::from_secs(60), gap, Duration::from_secs(2));
        cache.get(|| async { Ok(one("a")) }).await;
        cache.clear();
        let started = Instant::now();
        let next = cache.get(|| async { Ok(one("b")) }).await;
        assert!(
            started.elapsed() >= Duration::from_millis(250),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(accounts(&next), ["b"]);
        assert_eq!(next.1, GithubInstallationsState::Fresh);
    }

    fn entry(value: Value) -> Option<(i64, GithubInstallation)> {
        parse(serde_json::from_value::<Entry>(value).unwrap())
    }

    /// Une entree illisible n'empeche pas de lire les autres.
    #[test]
    fn invalid_entries_do_not_fail_the_list() {
        let body = r#"[
            {"id": 1, "account": {"login": "a", "type": "User"}, "repository_selection": "all"},
            {"id": "x"}, null, 3, {"id": 2, "account": null, "repository_selection": "all"}
        ]"#;
        let entries: Vec<Entry> = serde_json::from_str(body).unwrap();
        assert_eq!(entries.len(), 5);
        let valid: Vec<i64> = entries
            .into_iter()
            .filter_map(parse)
            .map(|(id, _)| id)
            .collect();
        assert_eq!(valid, [1]);
    }

    #[test]
    fn logins_and_manage_urls() {
        assert!(login_ok("duckysface"));
        assert!(login_ok("acme-corp"));
        assert!(!login_ok(""));
        assert!(!login_ok("-acme"));
        assert!(!login_ok("../evil"));
        assert!(!login_ok("a/b"));
        assert!(!login_ok("dependabot[bot]"));
        assert!(!login_ok(&"a".repeat(40)));
        assert_eq!(
            manage_url(5, "duckysface", GithubAccountType::User),
            "https://github.com/settings/installations/5"
        );
        assert_eq!(
            manage_url(6, "acme", GithubAccountType::Organization),
            "https://github.com/organizations/acme/settings/installations/6"
        );
    }

    #[test]
    fn parse_validates_github_data() {
        let ok = json!({
            "id": 7, "account": { "login": "acme", "type": "Organization" },
            "repository_selection": "selected",
            "created_at": "2026-11-20T10:00:00+01:00",
            "suspended_at": "2026-11-21T00:00:00Z",
        });
        let (id, i) = entry(ok).unwrap();
        assert_eq!(id, 7);
        assert_eq!(i.created_at.as_deref(), Some("2026-11-20T09:00:00Z"));
        assert!(i.suspended);
        for bad in [
            json!({ "id": -1, "account": { "login": "a", "type": "User" }, "repository_selection": "all" }),
            json!({ "id": 1, "account": { "login": "a b", "type": "User" }, "repository_selection": "all" }),
            json!({ "id": 1, "account": { "login": "a", "type": "Bot" }, "repository_selection": "all" }),
            json!({ "id": 1, "account": { "login": "a", "type": "User" }, "repository_selection": "none" }),
            json!({ "id": "1", "account": { "login": "a", "type": "User" }, "repository_selection": "all" }),
            json!({ "id": 1, "repository_selection": "all" }),
        ] {
            assert!(entry(bad.clone()).is_none(), "{bad}");
        }
        let (_, i) = entry(json!({
            "id": 2, "account": { "login": "a", "type": "User" },
            "repository_selection": "all", "created_at": "pas une date",
        }))
        .unwrap();
        assert_eq!(i.created_at, None);
        assert!(!i.suspended);
    }
}
