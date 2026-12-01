//! Page Monitoring : series d'un serveur sur une periode, derniere mesure et
//! conteneurs mesures, lus dans les tables de [`crate::domain::metrics`]
//! (seule source des valeurs, comme la vue d'ensemble), et diffusion en
//! direct ([`live`]).
//!
//! - 24 h au plus : mesures brutes (une toutes les 30 s), regroupees en
//!   [`MAX_POINTS`] intervalles au plus (moyennes).
//! - 7 et 30 jours : agregats horaires, plus les heures recentes encore
//!   absentes des agregats (mesures brutes), regroupes de meme.
//! - Debit reseau : calcule a partir des compteurs cumules de deux mesures
//!   successives ([`crate::domain::metrics::rate`]) ; compteur remis a zero (redemarrage
//!   du serveur) ou trou de plus de [`crate::domain::metrics::MAX_RATE_GAP`] : pas de
//!   debit pour cette paire.

pub mod live;

use std::collections::HashMap;

use api_types::metrics::{
    ContainerRole, ContainerUsage, MetricsPoint, MetricsRange, MetricsResolution,
};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::domain::metrics::{mem_percent, rate};

/// Points d'une serie au plus.
pub const MAX_POINTS: i64 = 360;
/// Ecart entre deux mesures brutes enregistrees (`metrics::MIN_INTERVAL`
/// arrondi a la periode de l'agent).
pub const RAW_STEP: i64 = 30;
/// Largeur d'un agregat horaire.
pub const HOUR: i64 = 3600;

/// Une mesure (brute ou agregat horaire) avant regroupement.
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    /// Secondes Unix.
    pub t: f64,
    pub cpu: f64,
    pub mem_used: i64,
    pub mem_total: i64,
    pub disk_used: i64,
    pub disk_total: i64,
    pub rx: Option<f64>,
    pub tx: Option<f64>,
    /// Mesures representees (1 pour une mesure brute).
    pub weight: f64,
}

/// Ligne de `node_metrics_raw` : instant (secondes), CPU, memoire, disque,
/// compteurs reseau cumules.
pub type RawRow = (f64, f32, i64, i64, i64, i64, i64, i64);

/// Ligne de `node_metrics_hourly` : heure (secondes), CPU moyen, memoire,
/// disque, nombre de mesures, debits reseau moyens.
type HourlyRow = (f64, f64, i64, i64, i64, i64, i32, Option<f64>, Option<f64>);

/// Mesures brutes (dans l'ordre) en echantillons, avec le debit de chaque
/// mesure depuis la precedente.
pub fn raw_samples(rows: &[RawRow]) -> Vec<Sample> {
    let mut out = Vec::with_capacity(rows.len());
    let mut prev: Option<&RawRow> = None;
    for row in rows {
        let (t, cpu, mem_used, mem_total, disk_used, disk_total, rx, tx) = *row;
        let (rx_bps, tx_bps) = match prev {
            Some(p) => (rate(p.6, rx, t - p.0), rate(p.7, tx, t - p.0)),
            None => (None, None),
        };
        out.push(Sample {
            t,
            cpu: f64::from(cpu),
            mem_used,
            mem_total,
            disk_used,
            disk_total,
            rx: rx_bps,
            tx: tx_bps,
            weight: 1.0,
        });
        prev = Some(row);
    }
    out
}

/// Largeur d'un point : la periode en `MAX_POINTS` intervalles au plus,
/// multiple de la largeur naturelle `natural`.
pub fn step_for(range_secs: i64, natural: i64) -> i64 {
    let min = (range_secs + MAX_POINTS - 1) / MAX_POINTS;
    natural.max((min + natural - 1) / natural * natural)
}

/// Point d'un seul echantillon (instant `t`).
pub fn point(s: &Sample) -> MetricsPoint {
    MetricsPoint {
        t: (s.t * 1000.0).round() as i64,
        cpu_percent: (s.cpu * 10.0).round() / 10.0,
        mem_used_bytes: s.mem_used,
        mem_total_bytes: s.mem_total,
        mem_percent: mem_percent(s.mem_used, s.mem_total),
        disk_used_bytes: s.disk_used,
        disk_total_bytes: s.disk_total,
        net_rx_bps: s.rx.map(f64::round),
        net_tx_bps: s.tx.map(f64::round),
    }
}

/// Regroupe les echantillons de `from` (secondes) a la fin en intervalles de
/// `step` secondes alignes sur l'epoque : moyennes ponderees du CPU, de la
/// memoire et des debits connus, derniere valeur du disque et des tailles.
/// Un intervalle sans mesure n'a pas de point (aucune valeur inventee).
pub fn bucket(samples: &[Sample], from: f64, step: i64) -> Vec<MetricsPoint> {
    let step_f = step as f64;
    let mut out: Vec<(i64, Sample, f64, f64)> = Vec::new();
    for s in samples.iter().filter(|s| s.t >= from) {
        let start = (s.t / step_f).floor() as i64 * step;
        match out.last_mut() {
            Some((at, acc, rxw, txw)) if *at == start => {
                let w = acc.weight + s.weight;
                acc.cpu = (acc.cpu * acc.weight + s.cpu * s.weight) / w;
                acc.mem_used = ((acc.mem_used as f64 * acc.weight + s.mem_used as f64 * s.weight)
                    / w)
                    .round() as i64;
                acc.mem_total = s.mem_total;
                acc.disk_used = s.disk_used;
                acc.disk_total = s.disk_total;
                if let Some(rx) = s.rx {
                    acc.rx =
                        Some((acc.rx.unwrap_or(0.0) * *rxw + rx * s.weight) / (*rxw + s.weight));
                    *rxw += s.weight;
                }
                if let Some(tx) = s.tx {
                    acc.tx =
                        Some((acc.tx.unwrap_or(0.0) * *txw + tx * s.weight) / (*txw + s.weight));
                    *txw += s.weight;
                }
                acc.weight = w;
            }
            _ => {
                let rxw = if s.rx.is_some() { s.weight } else { 0.0 };
                let txw = if s.tx.is_some() { s.weight } else { 0.0 };
                out.push((start, s.clone(), rxw, txw));
            }
        }
    }
    out.into_iter()
        .map(|(start, s, _, _)| {
            point(&Sample {
                t: start as f64,
                ..s
            })
        })
        .collect()
}

/// Mesures brutes du serveur depuis `from` (plus la precedente, pour le
/// debit de la premiere).
async fn raw_rows(conn: &mut PgConnection, server: Uuid, from: f64) -> sqlx::Result<Vec<RawRow>> {
    sqlx::query_as(
        "SELECT extract(epoch FROM at)::float8, cpu_percent, mem_used_bytes, mem_total_bytes, \
                disk_used_bytes, disk_total_bytes, net_rx_bytes, net_tx_bytes \
         FROM node_metrics_raw WHERE server_id = $1 AND at >= to_timestamp($2::float8) \
         UNION ALL ( \
           SELECT extract(epoch FROM at)::float8, cpu_percent, mem_used_bytes, mem_total_bytes, \
                  disk_used_bytes, disk_total_bytes, net_rx_bytes, net_tx_bytes \
           FROM node_metrics_raw WHERE server_id = $1 AND at < to_timestamp($2::float8) \
           ORDER BY at DESC LIMIT 1) \
         ORDER BY 1",
    )
    .bind(server)
    .bind(from)
    .fetch_all(conn)
    .await
}

/// Serie du serveur sur `range` (fin : `now`, secondes Unix).
pub async fn series(
    conn: &mut PgConnection,
    server: Uuid,
    range: MetricsRange,
    now: f64,
) -> sqlx::Result<(MetricsResolution, i64, Vec<MetricsPoint>)> {
    let from = now - range.secs() as f64;
    if !range.hourly() {
        let step = step_for(range.secs(), RAW_STEP);
        let rows = raw_rows(conn, server, from).await?;
        let points = bucket(&raw_samples(&rows), from, step);
        return Ok((MetricsResolution::Raw, step, points));
    }
    let step = step_for(range.secs(), HOUR);
    let hourly: Vec<HourlyRow> = sqlx::query_as(
        "SELECT extract(epoch FROM hour)::float8, cpu_avg, mem_used_avg, mem_total_bytes, \
                    disk_used_bytes, disk_total_bytes, samples, net_rx_bps, net_tx_bps \
             FROM node_metrics_hourly \
             WHERE server_id = $1 AND hour >= date_trunc('hour', to_timestamp($2::float8)) \
             ORDER BY hour",
    )
    .bind(server)
    .bind(from)
    .fetch_all(&mut *conn)
    .await?;
    // Heures recentes pas encore agregees : mesures brutes.
    let after = hourly.last().map_or(from, |h| h.0 + HOUR as f64).max(from);
    let raw = raw_rows(conn, server, after).await?;
    let mut samples: Vec<Sample> = hourly
        .iter()
        .map(|h| Sample {
            t: h.0,
            cpu: h.1,
            mem_used: h.2,
            mem_total: h.3,
            disk_used: h.4,
            disk_total: h.5,
            rx: h.7,
            tx: h.8,
            weight: f64::from(h.6.max(1)),
        })
        .collect();
    samples.extend(raw_samples(&raw).into_iter().filter(|s| s.t >= after));
    // L'intervalle de `from` commence avant lui : l'heure entiere compte.
    let start = (from / step as f64).floor() * step as f64;
    Ok((
        MetricsResolution::Hourly,
        step,
        bucket(&samples, start, step),
    ))
}

/// Derniere mesure enregistree du serveur (meme ancienne), avec son debit
/// depuis la precedente.
pub async fn latest(conn: &mut PgConnection, server: Uuid) -> sqlx::Result<Option<Sample>> {
    let mut rows: Vec<RawRow> = sqlx::query_as(
        "SELECT extract(epoch FROM at)::float8, cpu_percent, mem_used_bytes, mem_total_bytes, \
                disk_used_bytes, disk_total_bytes, net_rx_bytes, net_tx_bytes \
         FROM node_metrics_raw WHERE server_id = $1 ORDER BY at DESC LIMIT 2",
    )
    .bind(server)
    .fetch_all(conn)
    .await?;
    rows.reverse();
    Ok(raw_samples(&rows).pop())
}

/// Conteneurs mesures par `server` a l'instant `at` (une mesure
/// enregistree) : conteneurs servis et autres conteneurs Compose, nommes
/// par leur projet et leur service ; `project` filtre. Les plus gourmands
/// en CPU (puis memoire) d'abord.
pub async fn containers(
    conn: &mut PgConnection,
    server: Uuid,
    at: f64,
    project: Option<Uuid>,
) -> sqlx::Result<Vec<ContainerUsage>> {
    type Row = (
        Uuid,
        String,
        Uuid,
        String,
        Option<String>,
        Option<f32>,
        Option<i64>,
        bool,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT p.id, p.name, s.id, s.name, x.component, x.cpu_percent, x.mem_used_bytes, x.running \
         FROM ( \
           SELECT service_id, NULL::text AS component, cpu_percent, mem_used_bytes, running \
           FROM container_metrics_raw WHERE server_id = $1 AND at = to_timestamp($2::float8) \
           UNION ALL \
           SELECT service_id, name, cpu_percent, mem_used_bytes, running \
           FROM component_metrics_raw WHERE server_id = $1 AND at = to_timestamp($2::float8) \
         ) x \
         JOIN services s ON s.id = x.service_id \
         JOIN environments e ON e.id = s.environment_id \
         JOIN projects p ON p.id = e.project_id \
         WHERE $3::uuid IS NULL OR p.id = $3",
    )
    .bind(server)
    .bind(at)
    .bind(project)
    .fetch_all(conn)
    .await?;
    let mut out: Vec<ContainerUsage> = rows
        .into_iter()
        .map(
            |(pid, pname, sid, sname, component, cpu, mem, running)| ContainerUsage {
                project_id: pid.to_string(),
                project_name: pname,
                service_id: sid.to_string(),
                role: if component.is_some() {
                    ContainerRole::Component
                } else {
                    ContainerRole::Served
                },
                name: component.unwrap_or_else(|| sname.clone()),
                service_name: sname,
                cpu_percent: cpu.map(round_cpu),
                mem_used_bytes: mem,
                running,
            },
        )
        .collect();
    sort_containers(&mut out);
    Ok(out)
}

/// CPU d'un conteneur arrondi a une decimale.
pub fn round_cpu(cpu: f32) -> f64 {
    (f64::from(cpu) * 10.0).round() / 10.0
}

/// Les plus gourmands en CPU d'abord, puis en memoire, puis par nom ; les
/// mesures indisponibles en dernier (jamais classees comme un 0).
pub fn sort_containers(list: &mut [ContainerUsage]) {
    list.sort_by(|a, b| {
        a.cpu_percent
            .is_none()
            .cmp(&b.cpu_percent.is_none())
            .then(
                b.cpu_percent
                    .unwrap_or(0.0)
                    .total_cmp(&a.cpu_percent.unwrap_or(0.0)),
            )
            .then(b.mem_used_bytes.cmp(&a.mem_used_bytes))
            .then_with(|| (&a.project_name, &a.name).cmp(&(&b.project_name, &b.name)))
    });
}

/// Projet et service des couples (deploiement, service) rapportes par
/// `server` : seuls ceux d'un deploiement de ce serveur, pour un service de
/// son environnement (meme regle que [`crate::domain::metrics::record`]).
pub async fn names(
    conn: &mut PgConnection,
    server: Uuid,
    pairs: &[(Uuid, Uuid)],
) -> sqlx::Result<HashMap<(Uuid, Uuid), (Uuid, String, String)>> {
    if pairs.is_empty() {
        return Ok(HashMap::new());
    }
    let deployments: Vec<Uuid> = pairs.iter().map(|p| p.0).collect();
    let services: Vec<Uuid> = pairs.iter().map(|p| p.1).collect();
    let rows: Vec<(Uuid, Uuid, Uuid, String, String)> = sqlx::query_as(
        "SELECT DISTINCT x.d, x.s, p.id, p.name, svc.name \
         FROM unnest($2::uuid[], $3::uuid[]) AS x(d, s) \
         JOIN deployments dep ON dep.id = x.d AND dep.server_id = $1 \
         JOIN services svc ON svc.id = x.s AND svc.environment_id = dep.environment_id \
         JOIN environments e ON e.id = svc.environment_id \
         JOIN projects p ON p.id = e.project_id",
    )
    .bind(server)
    .bind(&deployments)
    .bind(&services)
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(d, s, p, pn, sn)| ((d, s), (p, pn, sn)))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(t: f64, cpu: f32, rx: i64, tx: i64) -> RawRow {
        (t, cpu, 1 << 30, 4 << 30, 10 << 30, 40 << 30, rx, tx)
    }

    #[test]
    fn network_rate_comes_from_consecutive_counters() {
        let s = raw_samples(&[
            row(0.0, 10.0, 1_000, 500),
            row(30.0, 20.0, 4_000, 800),
            row(60.0, 30.0, 7_000, 1_100),
        ]);
        assert_eq!(s[0].rx, None, "aucune mesure precedente");
        assert_eq!(s[1].rx, Some(100.0));
        assert_eq!(s[1].tx, Some(10.0));
        assert_eq!(s[2].rx, Some(100.0));
    }

    #[test]
    fn counter_reset_after_a_reboot_gives_no_rate() {
        let s = raw_samples(&[
            row(0.0, 10.0, 9_000_000, 9_000),
            // Redemarrage du serveur : compteurs repartis de zero.
            row(30.0, 10.0, 300, 600),
            row(60.0, 10.0, 3_300, 900),
        ]);
        assert_eq!((s[1].rx, s[1].tx), (None, None));
        assert_eq!((s[2].rx, s[2].tx), (Some(100.0), Some(10.0)));
    }

    #[test]
    fn a_gap_longer_than_the_limit_gives_no_rate() {
        let s = raw_samples(&[
            row(0.0, 1.0, 0, 0),
            row(crate::domain::metrics::MAX_RATE_GAP + 1.0, 1.0, 10, 10),
        ]);
        assert_eq!(s[1].rx, None);
    }

    #[test]
    fn step_keeps_at_most_max_points() {
        assert_eq!(step_for(15 * 60, RAW_STEP), 30);
        assert_eq!(step_for(3600, RAW_STEP), 30);
        assert_eq!(step_for(6 * 3600, RAW_STEP), 60);
        assert_eq!(step_for(24 * 3600, RAW_STEP), 240);
        assert_eq!(step_for(7 * 86_400, HOUR), 3600);
        assert_eq!(step_for(30 * 86_400, HOUR), 7200);
        for (range, natural) in [(900, 30), (86_400, 30), (30 * 86_400, 3600)] {
            assert!(range / step_for(range, natural) <= MAX_POINTS);
        }
    }

    #[test]
    fn bucket_averages_and_keeps_at_most_max_points() {
        // 24 h de mesures toutes les 30 s : 2880 mesures, 360 points.
        let rows: Vec<RawRow> = (0..2880)
            .map(|i| {
                row(
                    f64::from(i) * 30.0,
                    (i % 2) as f32 * 10.0,
                    i64::from(i) * 3000,
                    0,
                )
            })
            .collect();
        let step = step_for(86_400, RAW_STEP);
        let points = bucket(&raw_samples(&rows), 0.0, step);
        assert_eq!(points.len(), 360);
        assert!(
            (points[1].cpu_percent - 5.0).abs() < 1e-9,
            "{:?}",
            points[1]
        );
        assert_eq!(points[1].t, 240_000);
        assert_eq!(points[1].net_rx_bps, Some(100.0));
        assert_eq!(points[0].mem_percent, Some(25.0));
    }

    #[test]
    fn bucket_leaves_empty_intervals_out_and_ignores_older_samples() {
        let rows = [
            row(0.0, 1.0, 0, 0),
            row(30.0, 3.0, 0, 0),
            row(300.0, 5.0, 0, 0),
        ];
        let points = bucket(&raw_samples(&rows), 30.0, 30);
        let at: Vec<i64> = points.iter().map(|p| p.t).collect();
        assert_eq!(at, [30_000, 300_000]);
    }

    #[test]
    fn hourly_weights_count_their_samples() {
        let samples = [
            Sample {
                t: 0.0,
                cpu: 10.0,
                mem_used: 100,
                mem_total: 1000,
                disk_used: 1,
                disk_total: 2,
                rx: None,
                tx: Some(4.0),
                weight: 3.0,
            },
            Sample {
                t: 3600.0,
                cpu: 50.0,
                mem_used: 500,
                mem_total: 1000,
                disk_used: 1,
                disk_total: 2,
                rx: Some(8.0),
                tx: Some(8.0),
                weight: 1.0,
            },
        ];
        let p = bucket(&samples, 0.0, 7200);
        assert_eq!(p.len(), 1);
        assert!((p[0].cpu_percent - 20.0).abs() < 1e-9);
        assert_eq!(p[0].mem_used_bytes, 200);
        assert_eq!(p[0].net_rx_bps, Some(8.0), "debit connu seulement");
        assert_eq!(p[0].net_tx_bps, Some(5.0));
    }
}
