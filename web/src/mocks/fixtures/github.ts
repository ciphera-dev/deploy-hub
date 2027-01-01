import type { components } from "@/lib/api/schema";

type GithubRepo = components["schemas"]["GithubRepo"];
type GithubStatus = components["schemas"]["GithubStatus"];

// Donnees factices pour MSW et les tests (Projects.jsx#REPOS, Connectors.jsx),
// ramenees au contrat de l'API. Aucun secret : l'API n'en renvoie jamais.

export const GITHUB_REPOS: GithubRepo[] = [
  { full_name: "acme/api", name: "api", owner: "acme", private: false, default_branch: "develop", updated_at: "2026-11-20T10:00:00Z" },
  { full_name: "acme/web", name: "web", owner: "acme", private: true, default_branch: "main", updated_at: null },
];

type GithubInstallation = components["schemas"]["GithubInstallation"];

export const GITHUB_DISCONNECTED: GithubStatus = { connected: false, app: null, installations: [], installations_state: "fresh" };

/** App connectee, installee sur aucun compte. */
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
  installations: [],
  installations_state: "fresh",
};

export const INSTALLATION_ALL: GithubInstallation = {
  account: "acme",
  account_type: "user",
  repository_selection: "all",
  repository_count: null,
  suspended: false,
  created_at: "2026-11-20T09:00:00Z",
  manage_url: "https://github.com/settings/installations/4242",
};

export const INSTALLATION_SELECTED: GithubInstallation = {
  account: "acme-corp",
  account_type: "organization",
  repository_selection: "selected",
  repository_count: 3,
  suspended: false,
  created_at: "2026-11-22T14:30:00Z",
  manage_url: "https://github.com/organizations/acme-corp/settings/installations/77",
};

/** Installee sur tous les depots d'un compte. */
export const GITHUB_INSTALLED_ALL: GithubStatus = { ...GITHUB_CONNECTED, installations: [INSTALLATION_ALL] };

/** Installee sur certains depots d'une organisation. */
export const GITHUB_INSTALLED_SELECTED: GithubStatus = { ...GITHUB_CONNECTED, installations: [INSTALLATION_SELECTED] };

/** Installee sur plusieurs comptes. */
export const GITHUB_INSTALLED_SEVERAL: GithubStatus = { ...GITHUB_CONNECTED, installations: [INSTALLATION_ALL, INSTALLATION_SELECTED] };

/** GitHub injoignable : rien n'est affirme sur les installations. */
export const GITHUB_INSTALLATIONS_UNKNOWN: GithubStatus = { ...GITHUB_CONNECTED, installations_state: "unknown" };

/** Seule installation, suspendue sur GitHub. */
export const GITHUB_INSTALLED_SUSPENDED: GithubStatus = { ...GITHUB_CONNECTED, installations: [{ ...INSTALLATION_SELECTED, suspended: true }] };

/** Dernier etat connu (GitHub n'a pas repondu au rafraichissement). */
export const GITHUB_INSTALLED_STALE: GithubStatus = { ...GITHUB_INSTALLED_ALL, installations_state: "stale" };

/**
 * Scenario MSW du developpement (`VITE_MSW=1`) : `localStorage["ciphera.msw.github"]`
 * vaut `none`, `all`, `selected`, `several`, `suspended`, `stale` ou `unknown` (App connectee) ;
 * absent, App non connectee.
 */
export function githubScenario(name: string | null): GithubStatus {
  const scenarios: Record<string, GithubStatus> = { none: GITHUB_CONNECTED, all: GITHUB_INSTALLED_ALL, selected: GITHUB_INSTALLED_SELECTED, several: GITHUB_INSTALLED_SEVERAL, suspended: GITHUB_INSTALLED_SUSPENDED, stale: GITHUB_INSTALLED_STALE, unknown: GITHUB_INSTALLATIONS_UNKNOWN };
  return (name && scenarios[name]) || GITHUB_DISCONNECTED;
}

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

type ComposeAnalysis = components["schemas"]["ComposeAnalysis"];

/** Champs C9 d'une variable ordinaire sans valeur proposée. */
export const ORDINARY = { class: "ordinary", generate: null, format_from: null, purpose: null, proposed: null, database: false } as const satisfies Partial<components["schemas"]["ComposeVariable"]>;

/**
 * Analyse hors Compose (`env-analysis`, Dockerfile ou Railpack) : une base PostgreSQL devinée
 * (`DATABASE_URL` sans adresse lue) avec ses variables liées, et Redis. Noms seulement.
 */
export const ENV_ANALYSIS: components["schemas"]["EnvAnalysis"] = {
  variables: ["DATABASE_URL", "DB_USER", "DB_PASSWORD", "REDIS_URL", "NODE_ENV"],
  expected_databases: [
    { engine: "postgresql", engine_certain: false, variable: "DATABASE_URL", related: ["DB_USER", "DB_PASSWORD"] },
    { engine: "redis", engine_certain: true, variable: "REDIS_URL", related: [] },
  ],
  truncated: false,
};

/** Analyse du fichier de reference : noms de variables seulement, jamais de valeur. */
export const REFERENCE_ANALYSIS: ComposeAnalysis = {
  variables: [
    { name: "POSTGRES_PASSWORD", need: "required", forms: ["required_non_empty"], secret: true, build: false, places: ["postgres.environment", "app.environment"], settable: true, today: "fails", class: "generate", generate: { kind: "alnum", length: 32 }, format_from: null, purpose: null, proposed: null, database: true },
    { name: "APP_DOMAIN", need: "required", forms: ["required"], secret: false, build: false, places: ["app.labels"], settable: true, today: "fails", ...ORDINARY },
    { name: "SMTP_HOST", need: "empty", forms: ["bare"], secret: false, build: false, places: ["app.environment"], settable: true, today: "applied", ...ORDINARY },
    { name: "LOG_LEVEL", need: "default", forms: ["default"], secret: false, build: false, places: ["app.command"], settable: true, today: "not_applied", ...ORDINARY, proposed: "info" },
    { name: "SENTRY_DSN", need: "suggested", forms: [], secret: false, build: false, places: [".env.example"], settable: true, today: "applied", ...ORDINARY, class: "provide", purpose: "Suivi des erreurs (Sentry)" },
  ],
  expects_database: false,
  expected_databases: [],
  env_files: [{ path: ".env", required: false, services: ["app"], present: false }],
  build_targets: [{ service: "app", target: "runner", dockerfile: "Dockerfile", found: true, stages: ["deps", "builder", "runner"] }],
  points: [
    { location: "app.container_name", construction: "container_name", action: "removed", today: "refused", reason: "Ciphera nomme les conteneurs du projet.", alternative: null },
    { location: "app.ports", construction: "ports", action: "converted", today: null, reason: "Le trafic HTTP passe par le proxy de Ciphera.", alternative: "expose" },
    { location: "postgres.cap_add", construction: "cap_add", action: "confirm", today: null, reason: "Capacité SYS_NICE demandée.", alternative: "Retirez-la si le service s'en passe." },
    { location: "redis.privileged", construction: "privileged", action: "refused", today: null, reason: "Conteneur privilégié.", alternative: "Retirez privileged." },
    { location: "pgbouncer.ports", construction: "ports", action: "unsupported", today: "refused", reason: "Port TCP 6432 exposé hors HTTP.", alternative: null },
    { location: "postgres.volumes", construction: "volumes", action: "kept", today: null, reason: "Volume nommé du projet.", alternative: null },
  ],
  candidates: [
    { service: "app", kind: "web", port: 3000, sources: ["healthcheck", "dockerfile_expose"], domain: "app.example.com", recommended: true },
    { service: "worker", kind: "web", port: 3000, sources: ["port_variable"], domain: null, recommended: false },
    { service: "pgbouncer", kind: "tcp", port: 6432, sources: ["ports"], domain: null, recommended: false },
  ],
  recommended: "app",
  recommended_port: 3000,
  suggested_domain: "app.example.com",
  notices: [{ service: "mailhog", message: "Outil de développement : à retirer en production." }],
  build_args: [],
  truncated: false,
};

/** Services du fichier `path` (fichier de reference sauf `deploy/compose.prod.yml`). */
export function composeServices(path: string): ComposeServices {
  return path === "deploy/compose.prod.yml" ? PROD_SERVICES : REFERENCE_SERVICES;
}
