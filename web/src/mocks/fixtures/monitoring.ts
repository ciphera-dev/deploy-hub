import type { ContainerUsage, LiveMetrics, MetricsPoint, MetricsRange, MetricsServer, ServerMetrics } from "@/features/monitoring/api";

// Mesures simulées réalistes (mode MSW) : un serveur local en direct et un
// serveur distant dont l'agent ne répond plus depuis 47 minutes (mesures
// périmées). Formes de GET /api/metrics et GET /api/ws/metrics.

export const LOCAL_ID = "00000000-0000-4000-8000-00000000a001";
export const REMOTE_ID = "00000000-0000-4000-8000-00000000a002";

const GIB = 1024 ** 3;
const MIB = 1024 ** 2;

export const MONITORING_SERVERS: MetricsServer[] = [
  { id: LOCAL_ID, name: "srv-par-01", kind: "local", online: true },
  { id: REMOTE_ID, name: "srv-fra-02", kind: "remote", online: false, link_error: "Agent injoignable : dernière connexion perdue (délai dépassé)." },
];

const RANGE: Record<MetricsRange, [number, number]> = {
  // [durée en s, pas en s]
  "15m": [900, 30],
  "1h": [3600, 30],
  "6h": [21_600, 60],
  "24h": [86_400, 240],
  "7d": [604_800, 3600],
  "30d": [2_592_000, 7200],
};

/** Valeur ondulée déterministe (aucun aléa : captures reproductibles). */
const wave = (i: number, base: number, amp: number, seed: number) => base + Math.sin((i + seed) / 4.3) * amp * 0.5 + Math.sin((i + seed * 2) / 1.7) * amp * 0.25 + (((i * 7 + seed * 13) % 11) / 11) * amp * 0.35;

export function metricsPoint(i: number, t: number, load = 1): MetricsPoint {
  const cpu = Math.max(1, Math.min(99, wave(i, 34 * load, 22, 3) + (i % 37 === 20 ? 30 : 0)));
  const mem = Math.round((5.2 + wave(i, 0.9, 0.8, 7)) * GIB);
  const rx = Math.max(0, wave(i, 1.6e6 * load, 1.4e6, 5));
  const tx = Math.max(0, wave(i, 4.2e5 * load, 3e5, 9));
  return {
    t,
    cpu_percent: Math.round(cpu * 10) / 10,
    mem_used_bytes: mem,
    mem_total_bytes: 16 * GIB,
    mem_percent: Math.round((mem / (16 * GIB)) * 1000) / 10,
    disk_used_bytes: Math.round(142.6 * GIB),
    disk_total_bytes: 240 * GIB,
    net_rx_bps: Math.round(rx),
    net_tx_bps: Math.round(tx),
  };
}

// cpu/mem `null` : service non lu à temps par l'agent (mesure indisponible).
const c = (project: string, projectName: string, service: string, name: string, role: ContainerUsage["role"], cpu: number | null, mem: number | null, running = true): ContainerUsage => ({
  project_id: project,
  project_name: projectName,
  service_id: service,
  service_name: "web",
  name,
  role,
  cpu_percent: running ? cpu : 0,
  mem_used_bytes: running ? mem : 0,
  running,
});

const SHOP = "00000000-0000-4000-8000-00000000b001";
const BLOG = "00000000-0000-4000-8000-00000000b002";
const API = "00000000-0000-4000-8000-00000000b003";

export function monitoringContainers(tick = 0): ContainerUsage[] {
  const j = (v: number) => Math.round((v + ((tick * 7 + v) % 5) - 2) * 10) / 10;
  return [
    c(SHOP, "boutique", "00000000-0000-4000-8000-00000000c001", "web", "served", j(38.2), 236 * MIB),
    c(SHOP, "boutique", "00000000-0000-4000-8000-00000000c001", "postgres", "component", j(27.4), 1.1 * GIB),
    c(SHOP, "boutique", "00000000-0000-4000-8000-00000000c001", "redis", "component", j(4.1), 48 * MIB),
    c(SHOP, "boutique", "00000000-0000-4000-8000-00000000c001", "worker", "component", j(19.6), 388 * MIB),
    c(API, "billing-api", "00000000-0000-4000-8000-00000000c003", "billing-api", "served", j(12.8), 512 * MIB),
    c(BLOG, "blog", "00000000-0000-4000-8000-00000000c002", "blog", "served", j(2.3), 148 * MIB),
    c(BLOG, "blog", "00000000-0000-4000-8000-00000000c002", "mariadb", "component", 0, 0, false),
    c(API, "billing-api", "00000000-0000-4000-8000-00000000c003", "queue", "component", null, null),
  ].sort(byCpu);
}

/** Tri du plan de contrôle : CPU décroissant, mesures indisponibles en dernier. */
function byCpu(a: ContainerUsage, b: ContainerUsage): number {
  if ((a.cpu_percent == null) !== (b.cpu_percent == null)) return a.cpu_percent == null ? 1 : -1;
  return (b.cpu_percent ?? 0) - (a.cpu_percent ?? 0);
}

/** Réponse de GET /api/metrics pour `server` (local par défaut) sur `range`. */
export function serverMetrics(range: MetricsRange = "1h", server: string = LOCAL_ID, now = Date.now()): ServerMetrics {
  const srv = MONITORING_SERVERS.find((s) => s.id === server) ?? MONITORING_SERVERS[0]!;
  const [secs, step] = RANGE[range];
  const stale = srv.id === REMOTE_ID;
  const lastAt = stale ? now - 47 * 60_000 : now - 4_000;
  const from = now - secs * 1000;
  const points: MetricsPoint[] = [];
  const end = Math.floor(lastAt / (step * 1000));
  for (let k = Math.floor(from / (step * 1000)) + 1; k <= end; k++) points.push(metricsPoint(k, k * step * 1000, stale ? 0.6 : 1));
  const current = metricsPoint(end + 1, lastAt, stale ? 0.6 : 1);
  return {
    servers: MONITORING_SERVERS,
    server: srv,
    range,
    resolution: range === "7d" || range === "30d" ? "hourly" : "raw",
    step_secs: step,
    last_at: lastAt,
    fresh: !stale,
    stale_after_secs: 120,
    live_interval_secs: 10,
    current,
    points,
    containers: stale ? monitoringContainers().slice(0, 3) : monitoringContainers(),
  };
}

/** Message du flux en direct (serveur local), `tick` mesures après l'ouverture. */
export function liveMetrics(tick: number, now = Date.now()): LiveMetrics {
  return { server_id: LOCAL_ID, point: metricsPoint(Math.floor(now / 30_000) + tick, now), containers: monitoringContainers(tick) };
}
