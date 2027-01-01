//! Projets, environnements et services : `/api/projects`.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::deployments::DeploymentStage;

/// Source Git : un depot GitHub et une branche.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GitSource {
    /// URL `https://github.com/proprietaire/nom` ou `proprietaire/nom`
    /// (renvoye sous la forme `proprietaire/nom`).
    pub repository: String,
    /// Reference Git : lettres, chiffres, `.`, `_`, `-` et `/`.
    pub branch: String,
}

/// Source image : une reference d'image de conteneur.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ImageSource {
    /// Ex. `ghcr.io/org/app:1.2` ; sans espace ni metacaractere de shell.
    pub image: String,
}

/// D'ou vient le code du projet.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Source {
    Git(GitSource),
    Image(ImageSource),
}

/// Methode de build d'une source Git.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Build {
    Railpack,
    Dockerfile {
        /// Chemin du Dockerfile dans le depot (`^[A-Za-z0-9._/-]{1,255}$`, sans `..`).
        path: String,
    },
    Compose {
        /// Chemin du fichier Compose dans le depot.
        path: String,
        /// Service Compose expose.
        service: String,
    },
}

/// Etat du projet, derive de ses deploiements (ce que les utilisateurs
/// obtiennent).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ProjectStatus {
    /// Jamais deploye : aucune tentative (ou seulement des annulations).
    None,
    /// Rien de servi, un deploiement en file ou en cours.
    Building,
    /// Un deploiement sert, meme si le dernier a echoue (`last_failure`
    /// le signale).
    Running,
    /// Rien de servi, le dernier deploiement termine a echoue, a n'importe
    /// quelle etape (avant le clonage, politique Compose, build, demarrage,
    /// sante...) : voir `last_failure`.
    Failed,
    /// La production est arretee depuis le panneau.
    Stopped,
    /// L'agent du serveur de la production est deconnecte.
    Unreachable,
    /// L'agent signale le conteneur de la production arrete, en echec ou
    /// disparu (hors du panneau).
    Down,
}

/// Corps de `POST /api/projects`.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewProject {
    /// `^[a-z0-9][a-z0-9-]{0,62}$`.
    pub name: String,
    pub source: Source,
    /// Obligatoire pour une source Git, interdit pour une image.
    #[serde(default)]
    pub build: Option<Build>,
    /// Port ecoute par le service expose sur le reseau du projet (1 a
    /// 65535), enregistre des la creation (sonde de sante, domaines).
    #[serde(default)]
    pub internal_port: Option<u16>,
    /// Variables de l'environnement `production`, ecrites avec le projet
    /// (200 au plus, cles distinctes). Demande aussi le droit d'ecriture des
    /// variables.
    #[serde(default)]
    pub variables: Vec<NewProjectVariable>,
    /// Arguments de build (`build.args`, source Compose) a figer dans l'image
    /// bien que leur valeur vienne d'une variable secrete (64 au plus,
    /// couples distincts) : cases « Figer cette valeur secrete dans l'image »
    /// de l'assistant. Demande aussi le droit d'ecriture des variables.
    #[serde(default)]
    pub build_arg_confirmations: Vec<NewBuildArgConfirmation>,
    /// Serveur de l'environnement `production` (ni revoque ni en
    /// drainage) ; defaut : le serveur local.
    #[serde(default)]
    pub server_id: Option<String>,
    /// Bases a creer et relier a la production avec le projet (D11), d'apres
    /// l'analyse du depot (`expected_databases`) : 5 au plus, variables
    /// distinctes et absentes de `variables`. Demande aussi les droits
    /// d'ecriture des bases et des variables (`403 databases_forbidden`,
    /// rien n'est cree). Vide : aucune base (« J'utilise ma propre base »
    /// envoie la variable dans `variables`).
    #[serde(default)]
    pub databases: Vec<NewProjectDatabase>,
}

/// Base creee automatiquement avec le projet : sur le serveur de la
/// production, 10 Go, nom derive du projet (`<projet>-db`, suffixe
/// d'unicite), reliee a `production` sous `variable`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewProjectDatabase {
    /// `postgresql`, `mysql`, `mariadb`, `mongodb` ou `redis`
    /// (`expected_databases[].engine`).
    pub engine: String,
    /// Une des versions de `GET /api/databases/engines` pour ce moteur ;
    /// defaut : la plus recente.
    #[serde(default)]
    pub version: Option<String>,
    /// Variable geree de `production` qui recoit l'URL de connexion
    /// (`^[A-Z_][A-Z0-9_]{0,127}$`).
    pub variable: String,
}

/// Couple (argument de build, variable secrete source) confirme a la
/// creation du projet.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewBuildArgConfirmation {
    /// `^[A-Za-z_][A-Za-z0-9_]{0,127}$`, nom non reserve.
    pub arg: String,
    /// `^[A-Z_][A-Z0-9_]{0,127}$`.
    pub variable: String,
}

/// Variable ecrite a la creation du projet. Jamais renvoyee ni journalisee.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewProjectVariable {
    /// `^[A-Z_][A-Z0-9_]{0,127}$`.
    pub key: String,
    /// 32 Kio au plus ; obligatoire pour un secret saisi. Vide (ou absente)
    /// pour `generate` : le client n'envoie jamais de valeur generee. Vide
    /// avec `provide` (non secrete) : variable creee vide ; avec `default` :
    /// rien n'est cree.
    #[serde(default)]
    #[schema(value_type = String, format = Password)]
    pub value: zeroize::Zeroizing<String>,
    /// Toujours vrai pour `generate`.
    pub secret: bool,
    /// Origine de la valeur ; `provide` par defaut. `generate` est refuse
    /// seulement pour une cle reconnue d'un service externe (le serveur ne
    /// voit pas le fichier Compose).
    #[serde(default)]
    pub mode: VariableMode,
    /// Format de la valeur a generer : obligatoire pour `generate`, interdit
    /// sinon.
    #[serde(default)]
    pub generate: Option<GenerateSpec>,
}

impl std::fmt::Debug for NewProjectVariable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewProjectVariable")
            .field("key", &self.key)
            .field("value", &"***")
            .field("secret", &self.secret)
            .field("mode", &self.mode)
            .field("generate", &self.generate)
            .finish()
    }
}

/// Origine de la valeur d'une variable ecrite a la creation du projet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum VariableMode {
    /// Generee par le serveur (CSPRNG) selon `generate`, enregistree comme
    /// secret. Refusee seulement pour une cle reconnue d'un service externe
    /// (le serveur ne voit pas le fichier Compose : toute autre variable,
    /// meme classee ordinaire par l'analyse, peut etre generee a la demande).
    Generate,
    /// Saisie par l'utilisateur. Jamais generee. Vide : variable creee vide
    /// (refusee pour un secret).
    #[default]
    Provide,
    /// Valeur par defaut proposee par l'assistant (eventuellement modifiee).
    /// Vide : rien n'est enregistre.
    Default,
}

/// Alphabet d'une valeur generee.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum SecretFormat {
    /// `0-9a-f`.
    Hex,
    /// Base64 standard, avec remplissage `=`.
    Base64,
    /// Base64 pour URL (`-`, `_`), sans remplissage.
    Base64url,
    /// UUID v4 (36 caracteres).
    Uuid,
    /// `A-Za-z0-9` (mots de passe places dans une URL).
    Alnum,
}

/// Format d'une valeur generee par Ciphera.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct GenerateSpec {
    pub kind: SecretFormat,
    /// `hex`, `base64`, `base64url` : octets aleatoires encodes (16 a 256) ;
    /// `alnum` : caracteres (16 a 256) ; `uuid` : 16 (octets d'un UUID v4).
    pub length: u16,
}

/// Corps de `PATCH /api/projects/{id}` : seuls les champs presents changent.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateProject {
    pub name: Option<String>,
    /// Source Git seulement.
    pub branch: Option<String>,
    /// Source Git seulement.
    pub build: Option<Build>,
}

/// Dernier deploiement termine du projet, quand il a echoue (une annulation
/// ne compte pas). Sert a nommer l'echec (« Échec du build » seulement si
/// c'est le build) et a le signaler quand une version precedente reste en
/// ligne. Seule l'etape est exposee : l'identifiant et la date du
/// deploiement relevent du droit de lecture des deploiements.
#[derive(Debug, Serialize, ToSchema)]
pub struct LastFailure {
    /// Etape en echec ; absente si le deploiement a echoue avant toute etape
    /// (aucun serveur, variables, image introuvable…).
    pub stage: Option<DeploymentStage>,
}

/// Ligne de `GET /api/projects`.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProjectSummary {
    pub id: String,
    pub name: String,
    /// Environnement affiche (`production` en v0.1).
    pub environment: String,
    /// Noms de tous les environnements du projet, par ordre de creation
    /// (production en tete).
    pub environments: Vec<String>,
    pub status: ProjectStatus,
    /// Echec du dernier deploiement termine (absent sinon).
    pub last_failure: Option<LastFailure>,
    pub source: Source,
    /// Absent pour une source image.
    pub build: Option<Build>,
    /// Nombre de services.
    pub services: u32,
    /// RFC 3339.
    pub created_at: String,
    /// RFC 3339.
    pub updated_at: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct Environment {
    pub id: String,
    pub name: String,
    /// Serveur de l'environnement ; `null` si aucun n'a encore pu lui etre
    /// attribue (instance sans serveur local).
    pub server_id: Option<String>,
    /// Branche suivie ; `null` pour production (branche de `source`) et
    /// pour un projet image.
    pub branch: Option<String>,
    /// Etat de l'environnement (memes regles que celui du projet, qui est
    /// celui de la production).
    pub status: ProjectStatus,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct Service {
    pub id: String,
    pub name: String,
    /// Nom de l'environnement du service.
    pub environment: String,
}

/// Reponse de `GET|POST|PATCH /api/projects[/{id}]`.
#[derive(Debug, Serialize, ToSchema)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub status: ProjectStatus,
    /// Echec du dernier deploiement termine (absent sinon).
    pub last_failure: Option<LastFailure>,
    pub source: Source,
    pub build: Option<Build>,
    pub environments: Vec<Environment>,
    pub services: Vec<Service>,
    pub created_at: String,
    pub updated_at: String,
}

/// Reponse de `POST /api/projects` : le projet, et les bases creees avec lui
/// (`databases` de la demande, dans le meme ordre ; vide sinon).
#[derive(Debug, Serialize, ToSchema)]
pub struct ProjectCreated {
    #[serde(flatten)]
    pub project: Project,
    pub databases: Vec<crate::databases::DatabaseView>,
}

/// Projets de l'instance (lecture : viewer et plus).
#[utoipa::path(
    get,
    path = "/api/projects",
    tag = "projects",
    responses(
        (status = 200, description = "Projets, par nom", body = Vec<ProjectSummary>),
        (status = 401, description = "Pas de session"),
        (status = 403, description = "Role insuffisant"),
    )
)]
#[allow(dead_code)]
pub fn list_projects() {}

/// Cree un projet et son environnement `production` (developer et plus).
#[utoipa::path(
    post,
    path = "/api/projects",
    tag = "projects",
    request_body = NewProject,
    params(("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)")),
    responses(
        (status = 201, description = "Projet cree, avec ses bases", body = ProjectCreated),
        (status = 403, description = "Role insuffisant, ou jeton CSRF absent ou invalide ; `databases_forbidden` : `databases` sans les droits d'ecriture des bases et des variables"),
        (status = 409, description = "`name_taken` : nom deja utilise ; `server_draining`, `server_revoked` : serveur choisi refuse ; `agent_outdated` : agent de la production trop ancien pour une base ; `no_server` : aucun serveur pour la production et ses bases"),
        (status = 422, description = "Nom, depot, branche, chemin ou image invalide ; `unknown_server` ; `unknown_engine`, `unknown_version`, `invalid_variable`, `database_variable_conflict` (variable aussi dans `variables`), `validation_failed` (plus de 5 bases, variable en double)"),
    )
)]
#[allow(dead_code)]
pub fn create_project() {}

/// Detail d'un projet (viewer et plus).
#[utoipa::path(
    get,
    path = "/api/projects/{id}",
    tag = "projects",
    params(("id" = String, Path, description = "Identifiant du projet")),
    responses(
        (status = 200, description = "Projet", body = Project),
        (status = 404, description = "Projet introuvable"),
    )
)]
#[allow(dead_code)]
pub fn get_project() {}

/// Modifie le nom, la branche ou le build (developer et plus).
#[utoipa::path(
    patch,
    path = "/api/projects/{id}",
    tag = "projects",
    request_body = UpdateProject,
    params(
        ("id" = String, Path, description = "Identifiant du projet"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 200, description = "Projet modifie", body = Project),
        (status = 403, description = "Role insuffisant, ou jeton CSRF absent ou invalide"),
        (status = 404, description = "Projet introuvable"),
        (status = 409, description = "`name_taken` : nom deja utilise ; `branch_in_use` : branche suivie par un autre environnement"),
        (status = 422, description = "Valeur invalide, aucun champ, ou champ sans objet pour une image"),
    )
)]
#[allow(dead_code)]
pub fn update_project() {}

/// Supprime le projet (owner et admin). Chaque serveur retire ses
/// conteneurs et son reseau, et ses volumes avec `purge_volumes` ; l'ordre
/// est renvoye a un serveur absent des sa reconnexion.
#[utoipa::path(
    delete,
    path = "/api/projects/{id}",
    tag = "projects",
    params(
        ("id" = String, Path, description = "Identifiant du projet"),
        ("purge_volumes" = Option<bool>, Query, description = "Supprimer aussi les volumes (donnees) du projet ; faux par defaut"),
        ("X-CSRF-Token" = Option<String>, Header, description = "Jeton CSRF de la session (obligatoire)"),
    ),
    responses(
        (status = 204, description = "Projet supprime"),
        (status = 403, description = "Role insuffisant, ou jeton CSRF absent ou invalide"),
        (status = 404, description = "Projet introuvable"),
        (status = 422, description = "`purge_volumes` invalide"),
    )
)]
#[allow(dead_code)]
pub fn delete_project() {}
