//! Bases de donnees managees (v0.2, tranche 3) : `/api/databases`.
//!
//! Droits (D1) : lecture `Databases` lecture (lecteur et plus) ; creation,
//! stockage, redemarrage et mise a jour d'image `Databases` ecriture
//! (developpeur, ops, admin, proprietaire) ; suppression `Databases`
//! administration (admin, proprietaire) avec confirmation renforcee.
//!
//! Revelation des identifiants, rotation et replicas : `Databases` ecriture
//! (D1) ; la revelation exige en plus la confirmation renforcee.
//!
//! Aucune autre reponse ne contient de mot de passe : les identifiants ne se
//! revelent qu'apres re-authentification (`POST /api/databases/{id}/credentials`).

use std::fmt;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use zeroize::Zeroizing;

/// Serveur d'une base.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct DatabaseServer {
    pub id: String,
    pub name: String,
    /// Agent du serveur connecte au plan de controle.
    pub online: bool,
}

/// Environnement relie a la base et variable geree qui y porte son URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct DatabaseLinkView {
    pub project_id: String,
    /// Nom du projet.
    pub project: String,
    /// Nom de l'environnement.
    pub environment: String,
    /// Nom de la variable injectee (`DATABASE_URL`, `REDIS_URL`…).
    pub variable: String,
}

/// Replica en lecture (PostgreSQL).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ReplicaView {
    /// Numero, de 1 a 3.
    #[schema(minimum = 1, maximum = 3)]
    pub index: u8,
    /// Alias sur le reseau de la base (`<nom>-r<n>.db.internal`).
    pub host: String,
    /// `creating`, `running` ou `failed`.
    pub state: String,
}

/// Base managee, sans aucun secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct DatabaseView {
    pub id: String,
    pub name: String,
    /// `postgresql`, `mysql`, `mariadb`, `mongodb` ou `redis`.
    pub engine: String,
    /// Branche de version choisie a la creation (`17`, `8.4`…).
    pub version: String,
    pub server: DatabaseServer,
    /// Stockage indicatif (Go), sans quota dur.
    pub storage_gb: u32,
    /// Octets occupes, mesures par l'agent (`null` : pas encore mesure).
    pub used_bytes: Option<u64>,
    /// Stockage presque plein : 85 % ou plus de `storage_gb` (1 Go =
    /// 10^9 octets).
    pub storage_warning: bool,
    /// Connexions actives mesurees (`null` : pas encore mesure).
    pub connections: Option<u32>,
    /// Plafond de connexions du moteur, quand il est fixe (`null` pour
    /// MongoDB).
    pub max_connections: Option<u32>,
    /// `creating`, `running` ou `failed`.
    pub state: String,
    /// Raison d'un echec, texte fixe (jamais de secret).
    pub state_message: Option<String>,
    /// Alias de la base sur son reseau interne (`<nom>.db.internal`).
    pub host: String,
    pub port: u16,
    /// Compte application (celui que les identifiants revelent).
    pub user: String,
    pub link: Option<DatabaseLinkView>,
    pub replicas: Vec<ReplicaView>,
    /// Operation en attente de l'agent (`rotate` ou `restart`) : les
    /// changements de l'etat voulu sont refuses en attendant (`op_pending`).
    pub pending_op: Option<String>,
    /// Demande de l'operation en attente (RFC 3339). Sans accuse, elle est
    /// renvoyee a delai croissant (1, 2, 5, 10 puis 30 min) et close en
    /// echec 24 h apres cette date.
    pub pending_op_since: Option<String>,
    /// Dernier envoi de l'operation en attente a l'agent (RFC 3339 ; `null` :
    /// jamais partie, agent hors ligne). « Relancer » :
    /// `POST /api/databases/{id}/ops/retry`.
    pub pending_op_sent_at: Option<String>,
    /// Une image plus recente de la meme branche est epinglee par cette
    /// version de Ciphera (`POST /api/databases/{id}/update`).
    pub update_available: bool,
    /// Creee automatiquement a la creation d'un projet.
    pub auto_created: bool,
    /// RFC 3339.
    pub created_at: String,
}

/// Moteur propose a la creation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct EngineView {
    /// Nom stable (`postgresql`…).
    pub engine: String,
    /// Nom affiche (`PostgreSQL`…).
    pub label: String,
    /// Versions proposees, la plus recente d'abord.
    pub versions: Vec<String>,
    /// Replicas en lecture possibles (PostgreSQL seulement).
    pub replicas: bool,
    /// Variable injectee par defaut dans l'environnement lie.
    pub default_variable: String,
}

/// Corps de `POST /api/databases`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewDatabaseBody {
    /// `^[a-z][a-z0-9-]{1,30}$`, sans `-` final ni `--`, hors noms reserves
    /// (prefixes `ciphera` et `pg-`, `postgres`, `public`, `none`,
    /// `template0`, `template1`, `admin`, `local`, `config`, `mysql`, `sys`,
    /// `root`, `default`, `information-schema`, `performance-schema`).
    pub name: String,
    /// `postgresql`, `mysql`, `mariadb`, `mongodb` ou `redis`.
    pub engine: String,
    /// Une des versions de `GET /api/databases/engines` pour ce moteur.
    pub version: String,
    /// Serveur ni revoque ni en drainage, agent deja connecte en protocole 8
    /// ou plus.
    pub server_id: String,
    /// 10, 20, 50, 100 ou 200.
    pub storage_gb: u32,
    /// Relier la base a un environnement dans la meme transaction (droit
    /// `Variables` ecriture en plus, sinon `403 link_forbidden` et rien
    /// n'est cree).
    #[serde(default)]
    pub link: Option<LinkBody>,
}

/// Corps de `PUT /api/databases/{id}/link` (et `link` de la creation) :
/// environnement du projet qui recoit l'URL de connexion dans une variable
/// secrete geree.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkBody {
    pub project_id: String,
    /// Nom de l'environnement du projet (`production`…), sur le serveur de
    /// la base.
    pub environment: String,
    /// Nom de la variable (`^[A-Z_][A-Z0-9_]{0,127}$`) ; defaut : celle du
    /// moteur (`DATABASE_URL`, `REDIS_URL` pour Redis).
    #[serde(default)]
    pub variable: Option<String>,
    /// Remplacer une variable non geree du meme nom (sinon
    /// `409 variable_exists`).
    #[serde(default)]
    pub replace: bool,
}

/// Corps de `PATCH /api/databases/{id}`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateDatabaseBody {
    /// Nouvelle taille proposee (10, 20, 50, 100 ou 200), jamais plus petite.
    pub storage_gb: u32,
}

/// Corps de `DELETE /api/databases/{id}` (confirmation renforcee).
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteDatabaseBody {
    /// Nom exact de la base (sinon `422 confirm_name_mismatch`, controle
    /// avant le mot de passe).
    pub confirm_name: String,
    /// Mot de passe du compte (re-authentification).
    #[schema(value_type = String, format = Password, max_length = 1024)]
    pub password: Zeroizing<String>,
    /// Code du second facteur : exige si le compte en a un.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = Password, max_length = 64)]
    pub code: Option<Zeroizing<String>>,
}

impl fmt::Debug for DeleteDatabaseBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeleteDatabaseBody")
            .field("confirm_name", &self.confirm_name)
            .field("password", &"<masque>")
            .field("code", &self.code.as_ref().map(|_| "<masque>"))
            .finish()
    }
}

/// Corps de `POST /api/databases/{id}/credentials` (re-authentification).
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RevealBody {
    /// Mot de passe du compte (sinon `422 password_required`).
    #[serde(default)]
    #[schema(value_type = String, format = Password, max_length = 1024)]
    pub password: Option<Zeroizing<String>>,
    /// Code du second facteur : exige si le compte en a un.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = Password, max_length = 64)]
    pub code: Option<Zeroizing<String>>,
}

impl fmt::Debug for RevealBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RevealBody")
            .field("password", &self.password.as_ref().map(|_| "<masque>"))
            .field("code", &self.code.as_ref().map(|_| "<masque>"))
            .finish()
    }
}

/// Identifiants du compte application d'une base (jamais ceux des comptes
/// administration et replication). Effaces de la memoire a leur liberation ;
/// `Debug` masque.
#[derive(Serialize, ToSchema)]
pub struct DatabaseCredentials {
    /// Compte application.
    pub user: String,
    #[schema(value_type = String, format = Password)]
    pub password: Zeroizing<String>,
    /// Alias de la base sur son reseau interne (`<nom>.db.internal`).
    pub host: String,
    pub port: u16,
    /// Base (ou numero de base Redis) de l'URL.
    pub database: String,
    /// URL de connexion du compte application.
    #[schema(value_type = String, format = Password)]
    pub url: Zeroizing<String>,
    /// Replicas en lecture (PostgreSQL), meme compte.
    pub replicas: Vec<ReplicaCredentials>,
}

impl fmt::Debug for DatabaseCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DatabaseCredentials")
            .field("user", &self.user)
            .field("password", &"<masque>")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("database", &self.database)
            .field("url", &"<masque>")
            .field("replicas", &self.replicas)
            .finish()
    }
}

/// URL d'un replica en lecture.
#[derive(Serialize, ToSchema)]
pub struct ReplicaCredentials {
    /// Numero, de 1 a 3.
    #[schema(minimum = 1, maximum = 3)]
    pub index: u8,
    /// Alias du replica (`<nom>-r<n>.db.internal`).
    pub host: String,
    #[schema(value_type = String, format = Password)]
    pub url: Zeroizing<String>,
}

impl fmt::Debug for ReplicaCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplicaCredentials")
            .field("index", &self.index)
            .field("host", &self.host)
            .field("url", &"<masque>")
            .finish()
    }
}

/// Corps de `PUT /api/databases/{id}/replicas`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplicasBody {
    /// Nombre de replicas voulus, de 0 a 3 (PostgreSQL seulement).
    #[schema(maximum = 3)]
    pub count: u8,
}

/// Rotation demandee : operation envoyee a l'agent, close a son accuse.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct RotationStarted {
    pub op_id: String,
}

/// Toutes les bases, par nom (lecteur et plus).
#[utoipa::path(
    get,
    path = "/api/databases",
    tag = "databases",
    responses(
        (status = 200, description = "Bases", body = Vec<DatabaseView>),
        (status = 401, description = "Pas de session"),
        (status = 403, description = "Role insuffisant"),
    )
)]
#[allow(dead_code)]
pub fn list_databases() {}

/// Moteurs et versions proposes a la creation (lecteur et plus).
#[utoipa::path(
    get,
    path = "/api/databases/engines",
    tag = "databases",
    responses(
        (status = 200, description = "Moteurs", body = Vec<EngineView>),
        (status = 401, description = "Pas de session"),
        (status = 403, description = "Role insuffisant"),
    )
)]
#[allow(dead_code)]
pub fn list_database_engines() {}

/// Une base (lecteur et plus).
#[utoipa::path(
    get,
    path = "/api/databases/{id}",
    tag = "databases",
    params(("id" = String, Path, description = "Identifiant de la base")),
    responses(
        (status = 200, description = "Base", body = DatabaseView),
        (status = 401, description = "Pas de session"),
        (status = 403, description = "Role insuffisant"),
        (status = 404, description = "`database_not_found`"),
    )
)]
#[allow(dead_code)]
pub fn get_database() {}

/// Cree une base sur le serveur choisi (developpeur et plus). Les mots de
/// passe sont generes et scelles par le plan de controle, jamais rendus ici.
/// La base part `creating` et l'etat voulu est envoye a l'agent. Audit
/// `database.create` (moteur, version, serveur, stockage ; jamais de secret).
#[utoipa::path(
    post,
    path = "/api/databases",
    tag = "databases",
    request_body = NewDatabaseBody,
    params(
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 202, description = "Base en creation", body = DatabaseView),
        (status = 403, description = "Role insuffisant, `link_forbidden` (`link` sans le droit d'ecrire les variables), ou jeton CSRF absent ou invalide"),
        (status = 404, description = "`not_found` (projet de `link`), `environment_not_found`"),
        (status = 409, description = "`name_taken`, `server_draining`, `server_revoked`, `agent_outdated` (agent jamais connecte ou protocole inferieur a 8) ; avec `link`, ceux de `PUT /api/databases/{id}/link`"),
        (status = 422, description = "`invalid_name`, `unknown_engine`, `unknown_version`, `invalid_storage`, `unknown_server`, `invalid_variable`, `validation_failed` (corps invalide)"),
    )
)]
#[allow(dead_code)]
pub fn create_database() {}

/// Relie la base a un environnement d'un projet (developpeur, admin,
/// proprietaire : droits `Databases` et `Variables` en ecriture ; ops
/// `403 link_forbidden`). L'URL de connexion du compte application est
/// ecrite dans une variable secrete geree de l'environnement, qui passe « a
/// appliquer » ; seuls ses conteneurs rejoignent le reseau de la base au
/// prochain deploiement. Meme lien deja pose : rien ne change. Audit
/// `database.link` (projet, environnement, nom de variable ; jamais de
/// valeur).
#[utoipa::path(
    put,
    path = "/api/databases/{id}/link",
    tag = "databases",
    request_body = LinkBody,
    params(
        ("id" = String, Path, description = "Identifiant de la base"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 200, description = "Base reliee", body = DatabaseView),
        (status = 403, description = "Role insuffisant, `link_forbidden`, ou jeton CSRF absent ou invalide"),
        (status = 404, description = "`database_not_found`, `not_found` (projet), `environment_not_found`"),
        (status = 409, description = "`database_other_server`, `move_in_progress`, `op_pending`, `already_linked` (deja reliee ailleurs : deliez d'abord), `variable_exists` (sans `replace`), `variable_managed_by_database`, `too_many_databases` (8 bases au plus par environnement)"),
        (status = 422, description = "`invalid_variable`, `variables_too_large`, `validation_failed` (corps invalide)"),
    )
)]
#[allow(dead_code)]
pub fn link_database() {}

/// Delie la base (memes droits que le lien) : la variable geree est
/// supprimee, l'environnement passe « a appliquer » et l'agent detache
/// aussitot ses conteneurs du reseau de la base. La base n'est pas
/// supprimee. Sans lien : rien ne change. Audit `database.unlink`.
#[utoipa::path(
    delete,
    path = "/api/databases/{id}/link",
    tag = "databases",
    params(
        ("id" = String, Path, description = "Identifiant de la base"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 204, description = "Base deliee"),
        (status = 403, description = "Role insuffisant, `link_forbidden`, ou jeton CSRF absent ou invalide"),
        (status = 404, description = "`database_not_found`"),
        (status = 409, description = "`op_pending` (une operation attend l'agent)"),
    )
)]
#[allow(dead_code)]
pub fn unlink_database() {}

/// Augmente le stockage indicatif (developpeur et plus). Audit
/// `database.update` (ancienne et nouvelle taille).
#[utoipa::path(
    patch,
    path = "/api/databases/{id}",
    tag = "databases",
    request_body = UpdateDatabaseBody,
    params(
        ("id" = String, Path, description = "Identifiant de la base"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 200, description = "Base modifiee", body = DatabaseView),
        (status = 403, description = "Role insuffisant, ou jeton CSRF absent ou invalide"),
        (status = 404, description = "`database_not_found`"),
        (status = 409, description = "`op_pending` (une operation attend l'agent)"),
        (status = 422, description = "`storage_shrink` (le stockage ne peut qu'augmenter), `invalid_storage`, `validation_failed`"),
    )
)]
#[allow(dead_code)]
pub fn update_database() {}

/// Relance tout de suite l'operation en attente de la base (rotation ou
/// redemarrage sans accuse de l'agent), avec le meme identifiant
/// d'operation (developpeur et plus). Sans accuse, une operation est deja
/// renvoyee a delai croissant (1, 2, 5, 10 puis 30 min) et close en echec
/// 24 h apres sa demande. Audit `database.op.retry`.
#[utoipa::path(
    post,
    path = "/api/databases/{id}/ops/retry",
    tag = "databases",
    params(
        ("id" = String, Path, description = "Identifiant de la base"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 202, description = "Operation partie vers l'agent (envoi fait avant la reponse)", body = DatabaseView),
        (status = 403, description = "Role insuffisant, ou jeton CSRF absent ou invalide"),
        (status = 404, description = "`database_not_found`"),
        (status = 409, description = "Rien n'est envoye ni audite : `no_pending_op` (rien a relancer), `agent_offline` (agent hors ligne ou file d'envoi pleine : l'operation repartira d'elle-meme), `agent_outdated` (agent a mettre a jour). `op_abandoned` : l'operation ne pouvait pas repartir (ordre hors limites, mot de passe illisible) et vient d'etre close en echec"),
        (status = 429, description = "`retry_too_soon` (operation envoyee il y a moins de 30 s)"),
    )
)]
#[allow(dead_code)]
pub fn retry_database_op() {}

/// Redemarre la base et ses replicas (developpeur et plus) : operation
/// envoyee a l'agent, close a son accuse. Audit `database.restart`.
#[utoipa::path(
    post,
    path = "/api/databases/{id}/restart",
    tag = "databases",
    params(
        ("id" = String, Path, description = "Identifiant de la base"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 202, description = "Redemarrage demande", body = DatabaseView),
        (status = 403, description = "Role insuffisant, ou jeton CSRF absent ou invalide"),
        (status = 404, description = "`database_not_found`"),
        (status = 409, description = "`op_pending` (une operation attend deja l'agent)"),
    )
)]
#[allow(dead_code)]
pub fn restart_database() {}

/// Passe la base sur l'image epinglee de sa version par cette version de
/// Ciphera (« Mise a jour disponible », developpeur et plus) : court
/// redemarrage. Sans mise a jour disponible, rien ne change. Audit
/// `database.update_image`.
#[utoipa::path(
    post,
    path = "/api/databases/{id}/update",
    tag = "databases",
    params(
        ("id" = String, Path, description = "Identifiant de la base"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 202, description = "Mise a jour demandee", body = DatabaseView),
        (status = 403, description = "Role insuffisant, ou jeton CSRF absent ou invalide"),
        (status = 404, description = "`database_not_found`"),
        (status = 409, description = "`op_pending` (une operation attend l'agent)"),
        (status = 422, description = "`unknown_version` (la version de la base n'est plus au catalogue de cette version de Ciphera)"),
    )
)]
#[allow(dead_code)]
pub fn update_database_image() {}

/// Revele les identifiants du compte application (developpeur et plus,
/// confirmation renforcee) : mot de passe, URL de la base et de ses
/// replicas. Jamais ceux des comptes administration et replication. Reponse
/// `Cache-Control: no-store`. Audit `database.credentials.reveal` (jamais
/// la valeur), echec de confirmation `database.credentials.failure`.
#[utoipa::path(
    post,
    path = "/api/databases/{id}/credentials",
    tag = "databases",
    request_body = RevealBody,
    params(
        ("id" = String, Path, description = "Identifiant de la base"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 200, description = "Identifiants du compte application", body = DatabaseCredentials),
        (status = 401, description = "`invalid_credentials`, `second_factor_required` ou `invalid_code`"),
        (status = 403, description = "Role insuffisant, ou jeton CSRF absent ou invalide"),
        (status = 404, description = "`database_not_found`"),
        (status = 409, description = "`second_factor_unavailable`"),
        (status = 422, description = "`password_required`, `validation_failed` (corps invalide)"),
        (status = 429, description = "Trop de tentatives de mot de passe"),
    )
)]
#[allow(dead_code)]
pub fn reveal_database_credentials() {}

/// Regenere le mot de passe du compte application (developpeur et plus) :
/// nouveau mot de passe envoye a l'agent, adopte a son accuse, puis
/// environnement lie redeploye. Les nouvelles connexions echouent jusqu'au
/// redeploiement. Audit `database.rotate`, puis `database.rotate.result`.
#[utoipa::path(
    post,
    path = "/api/databases/{id}/rotate",
    tag = "databases",
    params(
        ("id" = String, Path, description = "Identifiant de la base"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 202, description = "Rotation demandee", body = RotationStarted),
        (status = 403, description = "Role insuffisant, ou jeton CSRF absent ou invalide"),
        (status = 404, description = "`database_not_found`"),
        (status = 409, description = "`op_pending` (une operation attend deja l'agent)"),
    )
)]
#[allow(dead_code)]
pub fn rotate_database_password() {}

/// Fixe le nombre de replicas en lecture (PostgreSQL, 3 au plus, developpeur
/// et plus). Audit `database.replicas` (ancien et nouveau nombre), seulement
/// quand le nombre change.
#[utoipa::path(
    put,
    path = "/api/databases/{id}/replicas",
    tag = "databases",
    request_body = ReplicasBody,
    params(
        ("id" = String, Path, description = "Identifiant de la base"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 202, description = "Replicas demandes", body = DatabaseView),
        (status = 403, description = "Role insuffisant, ou jeton CSRF absent ou invalide"),
        (status = 404, description = "`database_not_found`"),
        (status = 409, description = "`op_pending` (une operation attend l'agent)"),
        (status = 422, description = "`replicas_unsupported` (hors PostgreSQL), `too_many_replicas` (plus de 3), `validation_failed`"),
    )
)]
#[allow(dead_code)]
pub fn set_database_replicas() {}

/// Supprime la base et efface son volume (administrateur et proprietaire,
/// confirmation renforcee) : aucune sauvegarde n'existe avant la tranche
/// Sauvegardes. L'environnement lie perd l'acces a la base et passe « a
/// appliquer ». `confirm_name` est controle avant le mot de passe : une
/// demande refusee ne coute aucun essai. Audit `database.delete`, echec de
/// confirmation `database.delete.failure`.
#[utoipa::path(
    delete,
    path = "/api/databases/{id}",
    tag = "databases",
    request_body = DeleteDatabaseBody,
    params(
        ("id" = String, Path, description = "Identifiant de la base"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 202, description = "Suppression demandee a l'agent"),
        (status = 401, description = "`invalid_credentials`, `second_factor_required` ou `invalid_code`"),
        (status = 403, description = "Role insuffisant, ou jeton CSRF absent ou invalide"),
        (status = 404, description = "`database_not_found`"),
        (status = 409, description = "`second_factor_unavailable`"),
        (status = 422, description = "`confirm_name_mismatch`, mot de passe absent ou corps invalide"),
        (status = 429, description = "Trop de tentatives de mot de passe"),
    )
)]
#[allow(dead_code)]
pub fn delete_database() {}
