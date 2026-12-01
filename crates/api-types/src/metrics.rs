//! Monitoring : series d'un serveur (`GET /api/metrics`) et mesures en
//! direct (`GET /api/ws/metrics`, WebSocket).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Periode des series.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum MetricsRange {
    #[serde(rename = "15m")]
    Minutes15,
    #[default]
    #[serde(rename = "1h")]
    Hour1,
    #[serde(rename = "6h")]
    Hours6,
    #[serde(rename = "24h")]
    Hours24,
    #[serde(rename = "7d")]
    Days7,
    #[serde(rename = "30d")]
    Days30,
}

impl MetricsRange {
    /// Duree en secondes.
    pub fn secs(self) -> i64 {
        match self {
            MetricsRange::Minutes15 => 15 * 60,
            MetricsRange::Hour1 => 3600,
            MetricsRange::Hours6 => 6 * 3600,
            MetricsRange::Hours24 => 24 * 3600,
            MetricsRange::Days7 => 7 * 86_400,
            MetricsRange::Days30 => 30 * 86_400,
        }
    }

    /// Mesures brutes (24 h au plus) ; agregats horaires au-dela.
    pub fn hourly(self) -> bool {
        matches!(self, MetricsRange::Days7 | MetricsRange::Days30)
    }
}

/// Source des points.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MetricsResolution {
    /// Mesures brutes (une toutes les 30 s), regroupees si besoin.
    Raw,
    /// Agregats horaires, regroupes si besoin.
    Hourly,
}

/// Point d'une serie (moyenne des mesures de son intervalle).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MetricsPoint {
    /// Debut de l'intervalle (ou instant de la mesure), millisecondes Unix.
    pub t: i64,
    pub cpu_percent: f64,
    pub mem_used_bytes: i64,
    pub mem_total_bytes: i64,
    /// Memoire utilisee en pourcentage (absente si la taille est inconnue).
    pub mem_percent: Option<f64>,
    pub disk_used_bytes: i64,
    pub disk_total_bytes: i64,
    /// Debit reseau entrant, octets par seconde (absent : pas de paire de
    /// mesures exploitable, compteurs remis a zero, agregat ancien).
    pub net_rx_bps: Option<f64>,
    /// Debit reseau sortant, octets par seconde.
    pub net_tx_bps: Option<f64>,
}

/// Genre de conteneur mesure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContainerRole {
    /// Conteneur servi d'un service (route du proxy).
    Served,
    /// Autre service d'un projet Compose (base de donnees, cache...).
    Component,
}

/// Consommation d'un conteneur a l'instant d'une mesure.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ContainerUsage {
    pub project_id: String,
    pub project_name: String,
    pub service_id: String,
    /// Nom du service Ciphera.
    pub service_name: String,
    /// Nom affiche : service Ciphera (conteneur servi) ou service Compose.
    pub name: String,
    pub role: ContainerRole,
    /// CPU en pourcentage d'un coeur (100 = un coeur plein). Absent : mesure
    /// indisponible (service Compose non lu a temps par l'agent).
    pub cpu_percent: Option<f64>,
    /// Memoire utilisee (absente comme `cpu_percent`).
    pub mem_used_bytes: Option<i64>,
    /// En marche (faux : arrete, en echec ou disparu).
    pub running: bool,
}

/// Serveur proposable dans le selecteur.
#[derive(Clone, Debug, Serialize, Deserialize, ToSchema)]
pub struct MetricsServer {
    pub id: String,
    pub name: String,
    /// `local` ou `remote`.
    pub kind: String,
    /// Agent connecte.
    pub online: bool,
    /// Cause du dernier refus de l'agent, tant qu'il n'est pas reconnecte.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_error: Option<String>,
}

/// Reponse de `GET /api/metrics`.
#[derive(Clone, Debug, Serialize, Deserialize, ToSchema)]
pub struct ServerMetrics {
    /// Serveurs de l'instance (agent revoque exclu), le local d'abord.
    pub servers: Vec<MetricsServer>,
    /// Serveur affiche (absent : aucun serveur).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub server: Option<MetricsServer>,
    pub range: MetricsRange,
    pub resolution: MetricsResolution,
    /// Largeur d'un point, en secondes.
    pub step_secs: i64,
    /// Heure de la derniere mesure enregistree (millisecondes Unix).
    pub last_at: Option<i64>,
    /// Derniere mesure de moins de `stale_after_secs` secondes.
    pub fresh: bool,
    /// Au-dela, une mesure n'est plus courante (« Plus de mesure depuis… »).
    pub stale_after_secs: i64,
    /// Periode d'envoi de l'agent pour le direct, en secondes.
    pub live_interval_secs: i64,
    /// Derniere mesure enregistree (meme perimee).
    pub current: Option<MetricsPoint>,
    /// Serie de la periode, la plus ancienne d'abord (360 points au plus).
    pub points: Vec<MetricsPoint>,
    /// Conteneurs de la derniere mesure (filtre `project` applique), les
    /// plus gourmands en CPU d'abord.
    pub containers: Vec<ContainerUsage>,
}

/// Message du flux `GET /api/ws/metrics` : une mesure recue de l'agent.
#[derive(Clone, Debug, Serialize, Deserialize, ToSchema)]
pub struct LiveMetrics {
    pub server_id: String,
    pub point: MetricsPoint,
    pub containers: Vec<ContainerUsage>,
}

/// Series et conteneurs d'un serveur (viewer et plus ; lecture des
/// serveurs). Sans `server` : le premier serveur (local d'abord).
#[utoipa::path(
    get,
    path = "/api/metrics",
    tag = "monitoring",
    params(
        ("server" = Option<String>, Query, description = "Identifiant du serveur"),
        ("project" = Option<String>, Query, description = "Ne garder que les conteneurs de ce projet"),
        ("range" = Option<MetricsRange>, Query, description = "Periode (1h par defaut)"),
    ),
    responses(
        (status = 200, description = "Series du serveur", body = ServerMetrics),
        (status = 401, description = "Session absente"),
        (status = 403, description = "Role insuffisant"),
        (status = 404, description = "Serveur ou projet introuvable"),
        (status = 422, description = "Parametres invalides"),
    )
)]
#[allow(dead_code)]
pub fn get_metrics() {}

/// Mesures en direct d'un serveur (viewer et plus ; lecture des serveurs).
/// Mise a niveau WebSocket : l'en-tete `Origin` doit etre celui du panneau,
/// sinon 403 `origin`. Chaque message est un `LiveMetrics` ; le client
/// n'envoie rien. Un acces retire ferme la connexion (code 1008).
#[utoipa::path(
    get,
    path = "/api/ws/metrics",
    tag = "monitoring",
    params(("server" = String, Query, description = "Identifiant du serveur")),
    responses(
        (status = 101, description = "Flux ouvert (mise a niveau WebSocket)"),
        (status = 403, description = "Role insuffisant, ou origine refusee (`origin`)"),
        (status = 404, description = "Serveur introuvable"),
        (status = 422, description = "Parametres invalides"),
        (status = 429, description = "Trop de flux ouverts pour ce compte"),
        (status = 503, description = "Trop de flux ouverts sur l'instance"),
    )
)]
#[allow(dead_code)]
pub fn stream_metrics() {}
