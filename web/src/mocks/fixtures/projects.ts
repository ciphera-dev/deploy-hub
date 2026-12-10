import type { components } from "@/lib/api/schema";

type ProjectSummary = components["schemas"]["ProjectSummary"];
type Project = components["schemas"]["Project"];

// Donnees de prototypes/dashboard/data.js (`projects`, `services`), ramenees au
// contrat de l'API : un seul environnement (`production`), depots GitHub.
// Donnees factices pour MSW et les tests, jamais des donnees de production.

const T = "2026-05-15T10:00:00.000Z";

export const PROJECT_SUMMARIES: ProjectSummary[] = [
  { id: "00000000-0000-4000-8000-000000000001", name: "ciphera-web", environment: "production", environments: ["production", "staging", "qa"], status: "running", last_failure: null, source: { type: "git", repository: "ciphera/web", branch: "main" }, build: { kind: "railpack" }, services: 3, created_at: T, updated_at: T },
  { id: "00000000-0000-4000-8000-000000000002", name: "billing-api", environment: "production", environments: ["production"], status: "failed", last_failure: { stage: "build" }, source: { type: "git", repository: "ciphera/billing", branch: "main" }, build: { kind: "dockerfile", path: "Dockerfile" }, services: 2, created_at: T, updated_at: T },
  { id: "00000000-0000-4000-8000-000000000003", name: "dashboard-v2", environment: "production", environments: ["production"], status: "building", last_failure: null, source: { type: "git", repository: "ciphera/dashboard", branch: "feat/charts" }, build: { kind: "railpack" }, services: 1, created_at: T, updated_at: T },
  { id: "00000000-0000-4000-8000-000000000004", name: "auth-service", environment: "production", environments: ["production", "staging"], status: "running", last_failure: null, source: { type: "git", repository: "ciphera/auth", branch: "main" }, build: { kind: "dockerfile", path: "Dockerfile" }, services: 2, created_at: T, updated_at: T },
  { id: "00000000-0000-4000-8000-000000000005", name: "marketing-site", environment: "production", environments: ["production"], status: "none", last_failure: null, source: { type: "git", repository: "ciphera/site", branch: "develop" }, build: { kind: "compose", path: "compose.yaml", service: "site" }, services: 1, created_at: T, updated_at: T },
  { id: "00000000-0000-4000-8000-000000000006", name: "cache", environment: "production", environments: ["production"], status: "none", last_failure: null, source: { type: "image", image: "redis:7" }, build: null, services: 1, created_at: T, updated_at: T },
  // R63 : un etat par onglet. Refus de la politique Compose au premier deploiement : l'agent le signale a l'etape start.
  { id: "00000000-0000-4000-8000-000000000007", name: "trading-signals", environment: "production", environments: ["production"], status: "failed", last_failure: { stage: "start" }, source: { type: "git", repository: "ciphera/trading-signals", branch: "main" }, build: { kind: "compose", path: "docker-compose.yml", service: "api" }, services: 1, created_at: T, updated_at: T },
  // Echec avant toute etape (aucun serveur) : libelle generique.
  { id: "00000000-0000-4000-8000-000000000008", name: "status-page", environment: "production", environments: ["production"], status: "failed", last_failure: { stage: null }, source: { type: "image", image: "ghcr.io/ciphera/status:1" }, build: null, services: 1, created_at: T, updated_at: T },
  // En ligne, mais la nouvelle version a echoue au healthcheck.
  { id: "00000000-0000-4000-8000-000000000009", name: "docs", environment: "production", environments: ["production"], status: "running", last_failure: { stage: "healthcheck" }, source: { type: "git", repository: "ciphera/docs", branch: "main" }, build: { kind: "railpack" }, services: 1, created_at: T, updated_at: T },
  { id: "00000000-0000-4000-8000-00000000000a", name: "metrics-worker", environment: "production", environments: ["production"], status: "stopped", last_failure: null, source: { type: "git", repository: "ciphera/metrics", branch: "main" }, build: { kind: "dockerfile", path: "Dockerfile" }, services: 1, created_at: T, updated_at: T },
  { id: "00000000-0000-4000-8000-00000000000b", name: "edge-proxy", environment: "production", environments: ["production"], status: "unreachable", last_failure: null, source: { type: "image", image: "ghcr.io/ciphera/proxy:2" }, build: null, services: 1, created_at: T, updated_at: T },
  { id: "00000000-0000-4000-8000-00000000000c", name: "mailer", environment: "production", environments: ["production"], status: "down", last_failure: null, source: { type: "git", repository: "ciphera/mailer", branch: "main" }, build: { kind: "railpack" }, services: 1, created_at: T, updated_at: T },
];

/** Detail d'un projet de la liste (un service par environnement, comme le serveur v0.1). */
export function projectDetail(summary: ProjectSummary): Project {
  return {
    id: summary.id,
    name: summary.name,
    status: summary.status,
    last_failure: summary.last_failure,
    source: summary.source,
    build: summary.build,
    environments: [{ id: summary.id.replace(/1$/, "a"), name: summary.environment, server_id: null, branch: null, status: summary.status }],
    services: [{ id: summary.id.replace(/1$/, "b"), name: summary.build?.kind === "compose" ? summary.build.service : summary.name, environment: summary.environment }],
    created_at: summary.created_at,
    updated_at: summary.updated_at,
  };
}
