import type { DatabaseView, EngineView } from "@/features/databases/api";

import { DRAINING_ID, LOCAL_SERVER_ID, NODE_ID } from "./servers";

// Bases simulées (mode MSW et tests), formes de GET /api/databases et
// GET /api/databases/engines. Aucun secret : les vues n'en portent jamais, et
// le mot de passe révélé par la démonstration est tiré au hasard à la demande.

export const PG_ID = "00000000-0000-4000-8000-00000000d001";
export const MYSQL_ID = "00000000-0000-4000-8000-00000000d002";
export const MONGO_ID = "00000000-0000-4000-8000-00000000d003";
export const REDIS_ID = "00000000-0000-4000-8000-00000000d004";
export const MARIA_ID = "00000000-0000-4000-8000-00000000d005";
export const STAGING_PG_ID = "00000000-0000-4000-8000-00000000d006";

/** Projet ciphera-web (fixtures/projects.ts). */
const WEB_PROJECT = "00000000-0000-4000-8000-000000000001";
const GB = 1_000_000_000;

export const ENGINES: EngineView[] = [
  { engine: "postgresql", label: "PostgreSQL", versions: ["17", "16"], default_variable: "DATABASE_URL", replicas: true },
  { engine: "mysql", label: "MySQL", versions: ["8.4"], default_variable: "DATABASE_URL", replicas: false },
  { engine: "mariadb", label: "MariaDB", versions: ["11.4", "10.11"], default_variable: "DATABASE_URL", replicas: false },
  { engine: "mongodb", label: "MongoDB", versions: ["8.0", "7.0"], default_variable: "DATABASE_URL", replicas: false },
  { engine: "redis", label: "Redis", versions: ["8"], default_variable: "REDIS_URL", replicas: false },
];

const PORTS: Record<string, number> = { postgresql: 5432, mysql: 3306, mariadb: 3306, mongodb: 27017, redis: 6379 };
const MAX: Record<string, number | null> = { postgresql: 100, mysql: 151, mariadb: 151, mongodb: null, redis: 10000 };
const SERVER_NAMES: Record<string, string> = { [LOCAL_SERVER_ID]: "local", [NODE_ID]: "srv-fra-01", [DRAINING_ID]: "srv-ams-02" };

/** Vue d'une base, champs dérivés comme le fait l'API (`http/databases.rs`). */
export function databaseView(o: Pick<DatabaseView, "id" | "name" | "engine" | "version"> & Partial<DatabaseView> & { server_id?: string }): DatabaseView {
  const serverId = o.server_id ?? LOCAL_SERVER_ID;
  const storage = o.storage_gb ?? 20;
  const used = o.used_bytes ?? null;
  return {
    auto_created: false,
    connections: null,
    created_at: "2026-12-10T09:00:00.000Z",
    host: `${o.name}.db.internal`,
    link: null,
    max_connections: MAX[o.engine] ?? null,
    pending_op: null,
    port: PORTS[o.engine] ?? 5432,
    replicas: [],
    server: { id: serverId, name: SERVER_NAMES[serverId] ?? "srv", online: true },
    state: "running",
    state_message: null,
    storage_warning: used !== null && used >= storage * GB * 0.85,
    update_available: false,
    user: o.name.replace(/-/g, "_"),
    ...o,
    storage_gb: storage,
    used_bytes: used,
  };
}

export const DATABASES: DatabaseView[] = [
  databaseView({
    id: PG_ID,
    name: "prod-main",
    engine: "postgresql",
    version: "17",
    storage_gb: 200,
    used_bytes: 128 * GB,
    connections: 42,
    replicas: [{ index: 1, host: "prod-main-r1.db.internal", state: "running" }],
    link: { project_id: WEB_PROJECT, project: "ciphera-web", environment: "production", variable: "DATABASE_URL" },
    auto_created: true,
  }),
  databaseView({ id: MYSQL_ID, name: "auth", engine: "mysql", version: "8.4", storage_gb: 20, used_bytes: 6.4 * GB, connections: 61, update_available: true }),
  databaseView({ id: MONGO_ID, name: "events", engine: "mongodb", version: "7.0", storage_gb: 100, used_bytes: 41 * GB, connections: 24 }),
  databaseView({ id: REDIS_ID, name: "cache", engine: "redis", version: "8", storage_gb: 10, used_bytes: 0.4 * GB, connections: 9, link: { project_id: WEB_PROJECT, project: "ciphera-web", environment: "production", variable: "REDIS_URL" } }),
  databaseView({ id: MARIA_ID, name: "cms", engine: "mariadb", version: "11.4", storage_gb: 10, used_bytes: 3.1 * GB, connections: 9 }),
  databaseView({ id: STAGING_PG_ID, name: "staging-main", engine: "postgresql", version: "16", server_id: DRAINING_ID, storage_gb: 20, used_bytes: 17.6 * GB, connections: 4 }),
];
