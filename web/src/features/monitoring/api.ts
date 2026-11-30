import { api } from "@/lib/api/client";
import { unwrap } from "@/lib/api/errors";
import type { components } from "@/lib/api/schema";

export type ServerMetrics = components["schemas"]["ServerMetrics"];
export type MetricsRange = components["schemas"]["MetricsRange"];
export type MetricsPoint = components["schemas"]["MetricsPoint"];
export type MetricsServer = components["schemas"]["MetricsServer"];
export type ContainerUsage = components["schemas"]["ContainerUsage"];
export type LiveMetrics = components["schemas"]["LiveMetrics"];

export const RANGES: { value: MetricsRange; label: string }[] = [
  { value: "15m", label: "15 min" },
  { value: "1h", label: "1 h" },
  { value: "6h", label: "6 h" },
  { value: "24h", label: "24 h" },
  { value: "7d", label: "7 j" },
  { value: "30d", label: "30 j" },
];

export const metricsQueryKey = (server: string | undefined, range: MetricsRange) => ["metrics", server ?? "", range] as const;

/** Rafraîchissement de la page (état des agents, séries) en plus du direct. */
export const REFRESH_MS = 60_000;

/** GET /api/metrics?server=&range= (viewer et plus). Sans serveur : le premier (local d'abord). */
export async function fetchMetrics(server: string | undefined, range: MetricsRange, signal?: AbortSignal): Promise<ServerMetrics> {
  return unwrap(await api.GET("/api/metrics", { params: { query: { range, ...(server ? { server } : {}) } }, signal }));
}
