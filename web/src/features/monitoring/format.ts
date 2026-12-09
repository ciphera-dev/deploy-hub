import type { MetricsPoint, MetricsRange } from "./api";

const fr = (v: number, digits = 0) => v.toLocaleString("fr-FR", { minimumFractionDigits: digits, maximumFractionDigits: digits });

/** Octets en unités binaires lisibles : « 512 Mo », « 1,5 Go ». */
export function formatBytes(v: number): string {
  const units = ["o", "Ko", "Mo", "Go", "To"];
  let n = Math.max(0, v);
  let i = 0;
  while (n >= 1024 && i < units.length - 1) {
    n /= 1024;
    i += 1;
  }
  return `${fr(n, n < 10 && i > 0 ? 1 : 0)} ${units[i]}`;
}

/** Débit en bits par seconde (comme les liens réseau) : « 12,4 Mb/s » ; inconnu : « — ». */
export function formatRate(bytesPerSec: number | null | undefined): string {
  if (bytesPerSec == null) return "—";
  const bits = bytesPerSec * 8;
  const units = ["b/s", "kb/s", "Mb/s", "Gb/s"];
  let n = Math.max(0, bits);
  let i = 0;
  while (n >= 1000 && i < units.length - 1) {
    n /= 1000;
    i += 1;
  }
  return `${fr(n, n < 10 && i > 0 ? 1 : 0)} ${units[i]}`;
}

export const formatPercent = (v: number | null | undefined): string => (v == null ? "—" : `${fr(v, v < 10 && v % 1 ? 1 : 0)} %`);

/** « il y a 4 s », « il y a 3 min », « il y a 2 h », « il y a 3 j ». */
export function ago(ms: number, now: number): string {
  const s = Math.max(0, Math.round((now - ms) / 1000));
  if (s < 60) return `il y a ${s} s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `il y a ${m} min`;
  const h = Math.floor(m / 60);
  if (h < 48) return `il y a ${h} h`;
  return `il y a ${Math.floor(h / 24)} j`;
}

/** Libellé d'un point selon la période : heure pour 24 h au plus, jour et heure au-delà. */
export function pointLabel(t: number, range: MetricsRange): string {
  const d = new Date(t);
  if (range === "7d" || range === "30d") return d.toLocaleString("fr-FR", { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });
  if (range === "15m" || range === "1h") return d.toLocaleTimeString("fr-FR", { hour: "2-digit", minute: "2-digit", second: "2-digit" });
  return d.toLocaleTimeString("fr-FR", { hour: "2-digit", minute: "2-digit" });
}

/** Moyenne, pic et minimum d'une série (valeurs connues seulement). */
export function summary(values: (number | null | undefined)[]): { avg: number; max: number; min: number; last: number } | null {
  const known = values.filter((v): v is number => v != null && Number.isFinite(v));
  if (!known.length) return null;
  return { avg: known.reduce((a, b) => a + b, 0) / known.length, max: Math.max(...known), min: Math.min(...known), last: known[known.length - 1]! };
}

/** Pourcentage d'utilisation du disque (une décimale) ; taille inconnue : null. */
export const diskPercent = (p: MetricsPoint): number | null => (p.disk_total_bytes > 0 ? Math.round((p.disk_used_bytes / p.disk_total_bytes) * 1000) / 10 : null);

/** Couleurs des séries des graphiques (Monitoring.jsx) : à reprendre partout où l'on trace ces mesures. */
export const SERIES_COLOR = { cpu: "#a78bfa", mem: "#7dd3fc", rx: "#86efac", tx: "#a78bfa" } as const;

/** Couleur d'une jauge : rouge à 85 % et plus, ambre à 70 %, violet sinon (Monitoring.jsx#Bar). */
export const gaugeColor = (v: number): string => (v >= 85 ? "var(--red-500)" : v >= 70 ? "#e5b454" : "#8b7cf6");

/**
 * Ajoute une mesure en direct à la série : seulement si elle est plus récente que le dernier point
 * et que la période se lit en mesures brutes fines (pas de regroupement plus large qu'une minute).
 * Les points sortis de la période sont retirés.
 */
export function appendLive(points: MetricsPoint[], live: MetricsPoint, stepSecs: number, rangeSecs: number): MetricsPoint[] {
  if (stepSecs > 60) return points;
  const last = points[points.length - 1];
  if (last && live.t <= last.t) return points;
  const from = live.t - rangeSecs * 1000;
  return [...points.filter((p) => p.t >= from), live];
}

export const RANGE_SECS: Record<MetricsRange, number> = { "15m": 900, "1h": 3600, "6h": 21_600, "24h": 86_400, "7d": 604_800, "30d": 2_592_000 };
