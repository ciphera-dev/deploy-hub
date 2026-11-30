import type { components } from "@/lib/api/schema";

type GithubRepo = components["schemas"]["GithubRepo"];
type GithubStatus = components["schemas"]["GithubStatus"];

// Donnees factices pour MSW et les tests (Projects.jsx#REPOS, Connectors.jsx),
// ramenees au contrat de l'API. Aucun secret : l'API n'en renvoie jamais.

export const GITHUB_REPOS: GithubRepo[] = [
  { full_name: "acme/api", name: "api", owner: "acme", private: false, default_branch: "develop", updated_at: "2026-11-20T10:00:00Z" },
  { full_name: "acme/web", name: "web", owner: "acme", private: true, default_branch: "main", updated_at: null },
];

export const GITHUB_DISCONNECTED: GithubStatus = { connected: false, app: null };

export const GITHUB_CONNECTED: GithubStatus = {
  connected: true,
  app: {
    app_id: 123,
    slug: "ciphera-ab12cd",
    name: "Ciphera ab12cd",
    owner: "acme",
    html_url: "https://github.com/apps/ciphera-ab12cd",
    install_url: "https://github.com/apps/ciphera-ab12cd/installations/new",
  },
};

type GithubBranches = components["schemas"]["GithubBranches"];
type ComposeFiles = components["schemas"]["ComposeFiles"];
type ComposeServices = components["schemas"]["ComposeServices"];

// Detection de l'assistant « Nouveau projet » : branches, fichiers Compose et
// services (forme du fichier de reference : `app` recommande, puis `worker`).
export const GITHUB_BRANCHES: GithubBranches = { branches: ["main", "develop", "release/1.2"], default_branch: "main", truncated: false };

export const COMPOSE_FILES: ComposeFiles = {
  files: [
    { path: "docker-compose.yml", kind: "canonical" },
    { path: "docker-compose.override.yml", kind: "override" },
    { path: "deploy/compose.prod.yml", kind: "variant" },
  ],
  default_path: "docker-compose.yml",
  truncated: false,
};

const REFERENCE_SERVICES: ComposeServices = {
  recommended: "app",
  services: [
    { name: "app", role: "app", hint: "port 3000 · build · healthcheck HTTP", ports: [3000], build: true, healthcheck: true, image: "reference_app", recommended: true },
    { name: "worker", role: "worker", hint: "build · tâche de fond", ports: [3000], build: true, healthcheck: false, image: "reference_app", recommended: false },
    { name: "pgbouncer", role: "database", hint: "pgbouncer · base de données", ports: [6432], build: false, healthcheck: false, image: "edoburu/pgbouncer", recommended: false },
    { name: "migrate", role: "job", hint: "build · tâche ponctuelle", ports: [], build: true, healthcheck: false, image: null, recommended: false },
    { name: "postgres", role: "database", hint: "postgres · base de données", ports: [], build: false, healthcheck: true, image: "postgres", recommended: false },
    { name: "redis", role: "cache", hint: "redis · cache", ports: [], build: false, healthcheck: true, image: "redis", recommended: false },
  ],
};

const PROD_SERVICES: ComposeServices = {
  recommended: "web",
  services: [
    { name: "web", role: "proxy", hint: "ports 80, 443 · proxy · ports refusés, utilisez expose", ports: [80, 443], build: false, healthcheck: false, image: "caddy", recommended: true },
    { name: "app", role: "app", hint: "port 3000 · build", ports: [3000], build: true, healthcheck: false, image: null, recommended: false },
  ],
};

/** Services du fichier `path` (fichier de reference sauf `deploy/compose.prod.yml`). */
export function composeServices(path: string): ComposeServices {
  return path === "deploy/compose.prod.yml" ? PROD_SERVICES : REFERENCE_SERVICES;
}
