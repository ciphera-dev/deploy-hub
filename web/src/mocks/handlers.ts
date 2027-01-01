import { http, HttpResponse, ws, type AnyHandler } from "msw";

import type { DatabaseView } from "@/features/databases/api";
import type { ServerOperation } from "@/features/servers/api";

import { OVERVIEW } from "./fixtures/dashboard";
import { DATABASES, databaseView, ENGINES } from "./fixtures/databases";
import { DEPLOYMENTS, queuedDeployment } from "./fixtures/deployments";
import { liveMetrics, LOCAL_ID, serverMetrics } from "./fixtures/monitoring";
import { WEB_DOMAINS } from "./fixtures/domains";
import { environmentServer, moveStatus, movingEnvironments, STAGING_DOMAINS, WEB_ENVIRONMENTS, webProjectWithEnvironments } from "./fixtures/environments";
import { createdHook, DEPLOY_HOOKS, gitSettings } from "./fixtures/git";
import { COMPOSE_FILES, composeServices, ENV_ANALYSIS, GITHUB_BRANCHES, GITHUB_REPOS, githubScenario, REFERENCE_ANALYSIS } from "./fixtures/github";
import { emptyOverview, WEB_OVERVIEW, WEB_SERVICES } from "./fixtures/overview";
import { PROJECT_SUMMARIES, projectDetail } from "./fixtures/projects";
import { createdJoinToken, joinTokenStatus, LINK_NOT_REACHABLE, LOCAL_SERVER_ID, SERVERS, serverOperation, serverOperations, SSH_KEYS } from "./fixtures/servers";
import { DANGER, DEPLOY, GENERAL, NOTIFICATIONS, PANEL_DOMAIN, SECURITY, TEAM_INVITATIONS, TEAM_MEMBERS, WORKSPACE } from "./fixtures/settings";
import { exportedGlobals, GLOBAL_VARIABLES, PROJECT_VARIABLES } from "./fixtures/variables";

/** Scenario choisi dans le navigateur de developpement (absent hors navigateur ou si le stockage est bloque). */
function mswScenario(key: string): string | null {
  try {
    return globalThis.localStorage?.getItem(key) ?? null;
  } catch {
    return null;
  }
}

const NOT_FOUND = { error: { code: "not_found", message: "Déploiement introuvable." } };
const FORBIDDEN = { error: { code: "forbidden", message: "Accès refusé." } };

// Rôle de la session simulee : scenario `ciphera.msw.role` (owner, admin, developer, ops, viewer),
// proprietaire par defaut comme la session des e2e. `GET /api/me` n'est pas simule (session des
// e2e ou du serveur) : le scenario doit lui correspondre. Les droits sont ceux de la matrice de
// l'API (`authz/matrix.rs`) pour les routes simulees qui en dependent ; un role inconnu n'a aucun droit.
const ROLES = ["owner", "admin", "developer", "ops", "viewer"] as const;
type MockRole = (typeof ROLES)[number];
function sessionRole(): MockRole | null {
  const role = mswScenario("ciphera.msw.role") ?? "owner";
  return (ROLES as readonly string[]).includes(role) ? (role as MockRole) : null;
}
/** `Projects` en ecriture (creer un environnement) : developpeur et plus (D5). */
const canWriteProjects = (role: MockRole | null) => role === "owner" || role === "admin" || role === "developer";
/** `Variables` en administration (copier les secrets, D3) : administrateur et proprietaire. */
const canAdministerVariables = (role: MockRole | null) => role === "owner" || role === "admin";

// Flux en direct simule : une mesure a l'ouverture puis toutes les 10 s (serveur local
// seulement ; le serveur distant a des mesures perimees, son flux reste muet).
const liveMetricsLink = ws.link(/\/api\/ws\/metrics/);

// Jetons de jonction de la demonstration : en attente 8 s, le serveur se connecte 6 s, puis il est
// ajoute (identifiant -> instant de creation). Scenario `ciphera.msw.servers` = `link-closed` : lien
// des agents en boucle locale (409 link_not_reachable).
const joinTokens = new Map<string, number>();

// Serveurs, actions et cles SSH de la demonstration, modifiables pendant la session. Une action
// envoyee se conclut au bout de 6 s (« rapportee par le serveur ») ; le mot de passe root factice
// est tire au hasard et rendu une seule fois, comme le fait le panneau.
const demoServers = SERVERS.map((s) => ({ ...s }));
let demoKeys = SSH_KEYS.map((k) => ({ ...k, server_ids: [...k.server_ids] }));
const demoOps = new Map<string, ServerOperation[]>();
const demoRootPasswords = new Map<string, string>();
const OP_DELAY_MS = 6000;
const SERVER_NOT_FOUND = { error: { code: "not_found", message: "Serveur introuvable." } };

function opsOf(id: string): ServerOperation[] {
  if (!demoOps.has(id)) demoOps.set(id, id === SERVERS[0]!.id ? [] : serverOperations(id));
  const list = demoOps.get(id)!;
  // Conclusion des actions envoyees depuis plus de 6 s.
  for (const [i, op] of list.entries()) {
    if (op.status !== "sent" || Date.now() - Date.parse(op.created_at) < OP_DELAY_MS) continue;
    list[i] = { ...op, status: "done", finished_at: new Date().toISOString(), reported_by_server: op.kind !== "renew_cert" };
    if (op.kind === "reset_root_password") demoRootPasswords.set(op.id, Array.from(crypto.getRandomValues(new Uint8Array(12)), (b) => b.toString(36).padStart(2, "0")).join(""));
    if (op.kind === "ssh_keys") {
      const s = demoServers.find((x) => x.id === id);
      if (s) Object.assign(s, { ssh_keys_status: "done", ssh_keys_resync: false });
    }
  }
  return list;
}

function startDemoOp(id: string, kind: ServerOperation["kind"], version?: string): Response {
  const s = demoServers.find((x) => x.id === id);
  if (!s) return HttpResponse.json(SERVER_NOT_FOUND, { status: 404 });
  if (s.kind === "local") return HttpResponse.json({ error: { code: "local_server", message: "Le serveur local fait tourner le panneau : il n'a pas d'assistant root, ces actions ne s'y font pas depuis le panneau." } }, { status: 409 });
  if (!s.online) return HttpResponse.json({ error: { code: "agent_offline", message: "L'agent de ce serveur n'est pas connecté : réessayez quand le serveur est en ligne." } }, { status: 409 });
  const list = opsOf(id);
  if (list.some((o) => o.status === "sent")) return HttpResponse.json({ error: { code: "op_in_progress", message: "Une action est déjà en cours sur ce serveur : attendez son issue." } }, { status: 409 });
  const op = serverOperation(id, { id: crypto.randomUUID(), kind, status: "sent", version: version ?? null, created_at: new Date().toISOString() });
  list.unshift(op);
  if (kind === "ssh_keys") s.ssh_keys_status = "sent";
  return HttpResponse.json({ op_id: op.id }, { status: 202 });
}

// Environnements de la demonstration : ceux de `ciphera-web` (production, staging, qa), la
// production seule pour les autres projets ; « Nouvel environnement » en ajoute pour la session.
// Scenario `ciphera.msw.environments` = `moving` : staging de ciphera-web en cours de deplacement.
type EnvironmentView = (typeof WEB_ENVIRONMENTS)[number];
const demoEnvironments = new Map<string, EnvironmentView[]>();
function environmentsOf(projectId: string): EnvironmentView[] {
  if (!demoEnvironments.has(projectId)) {
    const found = PROJECT_SUMMARIES.find((p) => p.id === projectId);
    demoEnvironments.set(projectId, projectId === PROJECT_SUMMARIES[0]!.id ? (mswScenario("ciphera.msw.environments") === "moving" ? movingEnvironments(false) : WEB_ENVIRONMENTS).map((e) => ({ ...e })) : [{ ...WEB_ENVIRONMENTS[0]!, id: projectId.replace(/.$/, "e"), status: found?.status ?? "none", domains: 1, last_deployment_at: null }]);
  }
  return demoEnvironments.get(projectId)!;
}
/** Detail d'un projet avec ses environnements de la session. */
function projectWithEnvironments(summary: (typeof PROJECT_SUMMARIES)[number]) {
  const base = summary.id === PROJECT_SUMMARIES[0]!.id ? webProjectWithEnvironments() : projectDetail(summary);
  const known = new Set(base.environments.map((e) => e.name));
  const extra = environmentsOf(summary.id).filter((e) => !known.has(e.name));
  return { ...base, environments: [...base.environments, ...extra.map((e) => ({ id: e.id, name: e.name, server_id: e.server?.id ?? null, branch: e.branch ?? null, status: e.status }))] };
}
/** Environnement demande d'une lecture (`env` ou `environment`), production par defaut. */
const envParam = (request: Request, name = "env") => new URL(request.url).searchParams.get(name) ?? "production";

// Espace de la demonstration, modifiable pendant la session (fenetre « Modifier l'espace »).
let workspace = { ...WORKSPACE };

// Les handlers des ecrans sont ajoutes avec chaque ecran ; les donnees factices vivent dans ./fixtures.
// Bases de la demonstration, modifiables pendant la session. Droits de la matrice de l'API
// (colonne db, D1) : ecriture pour developpeur et ops, suppression pour l'administration, lien
// avec `Variables` en ecriture (ops : 403 link_forbidden). Une rotation ou un redemarrage attend
// 6 s l'« accuse de l'agent ». Le mot de passe revele est tire au hasard a chaque demande.
let demoDatabases: DatabaseView[] = DATABASES.map((d) => ({ ...d }));
const demoDbOps = new Map<string, number>();
const DB_NOT_FOUND = { error: { code: "not_found", message: "Base introuvable." } };
const OP_PENDING = { error: { code: "op_pending", message: "Une opération est en cours sur cette base." } };
const canWriteDatabases = (role: MockRole | null) => role !== null && role !== "viewer";
const canAdministerDatabases = (role: MockRole | null) => role === "owner" || role === "admin";

function databasesNow(): DatabaseView[] {
  for (const [id, at] of demoDbOps) {
    if (Date.now() - at < OP_DELAY_MS) continue;
    demoDbOps.delete(id);
    demoDatabases = demoDatabases.map((d) => (d.id === id ? { ...d, pending_op: null, state: "running" } : d));
  }
  return demoDatabases;
}

function withDatabase(id: unknown, write: (d: DatabaseView) => DatabaseView | Response): Response {
  const d = databasesNow().find((x) => x.id === id);
  if (!d) return HttpResponse.json(DB_NOT_FOUND, { status: 404 });
  if (!canWriteDatabases(sessionRole())) return HttpResponse.json(FORBIDDEN, { status: 403 });
  const next = write(d);
  if (next instanceof Response) return next;
  demoDatabases = demoDatabases.map((x) => (x.id === d.id ? next : x));
  return HttpResponse.json(next, { status: 202 });
}

const databaseHandlers: AnyHandler[] = [
  http.get("*/api/databases", () => HttpResponse.json(databasesNow())),
  http.get("*/api/databases/engines", () => HttpResponse.json(ENGINES)),
  http.get("*/api/databases/:id", ({ params }) => {
    const d = databasesNow().find((x) => x.id === params.id);
    return d ? HttpResponse.json(d) : HttpResponse.json(DB_NOT_FOUND, { status: 404 });
  }),
  http.post("*/api/databases", async ({ request }) => {
    const role = sessionRole();
    if (!canWriteDatabases(role)) return HttpResponse.json(FORBIDDEN, { status: 403 });
    const body = (await request.json()) as { name: string; engine: string; version: string; server_id: string; storage_gb: number; link?: { project_id: string; environment: string; variable?: string } | null };
    if (body.link && role === "ops") return HttpResponse.json({ error: { code: "link_forbidden", message: "Droit d'écriture des variables requis." } }, { status: 403 });
    if (demoDatabases.some((d) => d.name === body.name)) return HttpResponse.json({ error: { code: "name_taken", message: "Une base porte déjà ce nom." } }, { status: 409 });
    const project = PROJECT_SUMMARIES.find((p) => p.id === body.link?.project_id);
    const variable = body.link?.variable ?? (body.engine === "redis" ? "REDIS_URL" : "DATABASE_URL");
    const view = databaseView({ id: crypto.randomUUID(), name: body.name, engine: body.engine, version: body.version, server_id: body.server_id, storage_gb: body.storage_gb, state: "creating", link: body.link && project ? { project_id: project.id, project: project.name, environment: body.link.environment, variable } : null });
    demoDatabases = [view, ...demoDatabases];
    demoDbOps.set(view.id, Date.now());
    return HttpResponse.json(view, { status: 202 });
  }),
  http.patch("*/api/databases/:id", async ({ params, request }) => {
    const { storage_gb } = (await request.json()) as { storage_gb: number };
    return withDatabase(params.id, (d) => (storage_gb < d.storage_gb ? HttpResponse.json({ error: { code: "storage_shrink", message: "Le stockage ne peut qu'augmenter." } }, { status: 422 }) : d.pending_op ? HttpResponse.json(OP_PENDING, { status: 409 }) : { ...d, storage_gb, storage_warning: d.used_bytes != null && d.used_bytes >= storage_gb * 1e9 * 0.85 }));
  }),
  http.post("*/api/databases/:id/restart", ({ params }) =>
    withDatabase(params.id, (d) => {
      if (d.pending_op) return HttpResponse.json(OP_PENDING, { status: 409 });
      demoDbOps.set(d.id, Date.now());
      return { ...d, pending_op: "restart" };
    }),
  ),
  http.post("*/api/databases/:id/update", ({ params }) => withDatabase(params.id, (d) => (d.pending_op ? HttpResponse.json(OP_PENDING, { status: 409 }) : { ...d, update_available: false }))),
  http.post("*/api/databases/:id/rotate", ({ params }) => {
    const res = withDatabase(params.id, (d) => {
      if (d.pending_op) return HttpResponse.json(OP_PENDING, { status: 409 });
      demoDbOps.set(d.id, Date.now());
      return { ...d, pending_op: "rotate" };
    });
    return res.status === 202 ? HttpResponse.json({ op_id: crypto.randomUUID() }, { status: 202 }) : res;
  }),
  http.put("*/api/databases/:id/replicas", async ({ params, request }) => {
    const { count } = (await request.json()) as { count: number };
    return withDatabase(params.id, (d) => {
      if (d.engine !== "postgresql") return HttpResponse.json({ error: { code: "replicas_unsupported", message: "Réplicas : PostgreSQL seulement." } }, { status: 422 });
      if (count > 3) return HttpResponse.json({ error: { code: "too_many_replicas", message: "3 réplicas au plus." } }, { status: 422 });
      if (d.pending_op) return HttpResponse.json(OP_PENDING, { status: 409 });
      return { ...d, replicas: Array.from({ length: count }, (_, i) => ({ index: i + 1, host: `${d.name}-r${i + 1}.db.internal`, state: i < d.replicas.length ? "running" : "creating" })) };
    });
  }),
  http.put("*/api/databases/:id/link", async ({ params, request }) => {
    if (sessionRole() === "ops") return HttpResponse.json({ error: { code: "link_forbidden", message: "Droit d'écriture des variables requis." } }, { status: 403 });
    const body = (await request.json()) as { project_id: string; environment: string; variable?: string };
    const project = PROJECT_SUMMARIES.find((p) => p.id === body.project_id);
    if (!project) return HttpResponse.json({ error: { code: "environment_not_found", message: "Environnement introuvable." } }, { status: 404 });
    const res = withDatabase(params.id, (d) => (d.pending_op ? HttpResponse.json(OP_PENDING, { status: 409 }) : { ...d, link: { project_id: project.id, project: project.name, environment: body.environment, variable: body.variable ?? (d.engine === "redis" ? "REDIS_URL" : "DATABASE_URL") } }));
    return res.status === 202 ? HttpResponse.json(await res.json()) : res;
  }),
  http.delete("*/api/databases/:id/link", ({ params }) => {
    if (sessionRole() === "ops") return HttpResponse.json({ error: { code: "link_forbidden", message: "Droit d'écriture des variables requis." } }, { status: 403 });
    const res = withDatabase(params.id, (d) => ({ ...d, link: null }));
    return res.status === 202 ? new HttpResponse(null, { status: 204 }) : res;
  }),
  http.post("*/api/databases/:id/credentials", async ({ params, request }) => {
    const { password } = (await request.json()) as { password?: string };
    const d = databasesNow().find((x) => x.id === params.id);
    if (!d) return HttpResponse.json(DB_NOT_FOUND, { status: 404 });
    if (!canWriteDatabases(sessionRole())) return HttpResponse.json(FORBIDDEN, { status: 403 });
    if (!password) return HttpResponse.json({ error: { code: "password_required", message: "Mot de passe requis." } }, { status: 422 });
    const secret = Array.from(crypto.getRandomValues(new Uint8Array(16)), (b) => b.toString(36).padStart(2, "0")).join("").slice(0, 32);
    const database = d.engine === "redis" ? "0" : d.user;
    const scheme = { postgresql: "postgres", mysql: "mysql", mariadb: "mysql", mongodb: "mongodb", redis: "redis" }[d.engine] ?? d.engine;
    const url = (host: string) => `${scheme}://${d.user}:${secret}@${host}:${d.port}/${database}${d.engine === "mongodb" ? `?authSource=${d.user}` : ""}`;
    return HttpResponse.json(
      { database, host: d.host, port: d.port, user: d.user, password: secret, url: url(d.host), replicas: d.replicas.map((r) => ({ index: r.index, host: r.host, url: url(r.host) })) },
      { headers: { "Cache-Control": "no-store" } },
    );
  }),
  http.delete("*/api/databases/:id", async ({ params, request }) => {
    const d = databasesNow().find((x) => x.id === params.id);
    if (!d) return HttpResponse.json(DB_NOT_FOUND, { status: 404 });
    if (!canAdministerDatabases(sessionRole())) return HttpResponse.json(FORBIDDEN, { status: 403 });
    const { confirm_name } = (await request.json()) as { confirm_name?: string };
    if (confirm_name !== d.name) return HttpResponse.json({ error: { code: "confirm_name_mismatch", message: "Le nom saisi ne correspond pas." } }, { status: 422 });
    demoDatabases = demoDatabases.filter((x) => x.id !== d.id);
    return new HttpResponse(null, { status: 202 });
  }),
];

export const handlers: AnyHandler[] = [
  ...databaseHandlers,
  http.get("*/api/metrics", ({ request }) => {
    const q = new URL(request.url).searchParams;
    const range = q.get("range") ?? "1h";
    const ok = ["15m", "1h", "6h", "24h", "7d", "30d"].includes(range);
    return HttpResponse.json(serverMetrics(ok ? (range as Parameters<typeof serverMetrics>[0]) : "1h", q.get("server") ?? undefined));
  }),
  liveMetricsLink.addEventListener("connection", ({ client }) => {
    if (new URL(client.url).searchParams.get("server") !== LOCAL_ID) return;
    let tick = 0;
    client.send(JSON.stringify(liveMetrics(tick++)));
    const timer = setInterval(() => client.send(JSON.stringify(liveMetrics(tick++))), 10_000);
    client.addEventListener("close", () => clearInterval(timer));
  }),
  http.get("*/api/servers", () => HttpResponse.json(demoServers.filter((s) => s.status !== "revoked"))),
  http.get("*/api/servers/:id", ({ params }) => {
    const found = demoServers.find((s) => s.id === params.id);
    if (found) opsOf(found.id);
    return found ? HttpResponse.json(found) : HttpResponse.json(SERVER_NOT_FOUND, { status: 404 });
  }),
  http.patch("*/api/servers/:id", async ({ params, request }) => {
    const found = demoServers.find((s) => s.id === params.id);
    if (!found) return HttpResponse.json(SERVER_NOT_FOUND, { status: 404 });
    const body = (await request.json()) as { draining?: boolean; public_ipv4?: string | null; public_ipv6?: string | null; password?: string };
    if ("public_ipv4" in body || "public_ipv6" in body) {
      if (found.kind === "local") return HttpResponse.json({ error: { code: "local_server", message: "Le serveur local prend ses IP dans la configuration." } }, { status: 409 });
      // Démonstration : adresses privées, partagées, de boucle ou de lien local refusées.
      if (body.public_ipv4 && /^(10\.|127\.|169\.254\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.|100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.)/.test(body.public_ipv4)) return HttpResponse.json({ error: { code: "ip_not_public", message: "Adresse non publique." } }, { status: 422 });
      // Confirmation renforcée, contrôlée après les refus de fond comme l'API.
      if (!body.password) return HttpResponse.json({ error: { code: "password_required", message: "Mot de passe requis pour changer une IP publique." } }, { status: 422 });
      Object.assign(found, { public_ipv4: body.public_ipv4 ?? null, public_ipv6: body.public_ipv6 ?? null });
    }
    const { draining } = body;
    if (typeof draining === "boolean") Object.assign(found, { draining, status: draining ? "draining" : found.online ? "online" : "offline" });
    return HttpResponse.json(found);
  }),
  http.delete("*/api/servers/:id", ({ params }) => {
    const found = demoServers.find((s) => s.id === params.id);
    if (!found) return HttpResponse.json(SERVER_NOT_FOUND, { status: 404 });
    Object.assign(found, { status: "revoked", online: false, revoked_at: new Date().toISOString() });
    return new HttpResponse(null, { status: 204 });
  }),
  http.get("*/api/servers/:id/ops", ({ params }) => HttpResponse.json(opsOf(String(params.id)))),
  // Environnements placés sur un serveur (ou en partance) dans la session.
  http.get("*/api/servers/:id/environments", ({ params }) =>
    HttpResponse.json(
      PROJECT_SUMMARIES.flatMap((p) =>
        environmentsOf(p.id)
          .filter((e) => e.server?.id === params.id || e.moving?.from.id === params.id)
          .map((e) => ({ project_id: p.id, project: p.name, environment: e.name, moving: e.moving?.from.id === params.id })),
      ),
    ),
  ),
  http.post("*/api/servers/:id/ops", async ({ params, request }) => {
    const body = (await request.json()) as { kind: ServerOperation["kind"]; version?: string };
    return startDemoOp(String(params.id), body.kind, body.version);
  }),
  http.get("*/api/servers/:id/ops/:opId", ({ params }) => {
    const op = opsOf(String(params.id)).find((o) => o.id === params.opId);
    if (!op) return HttpResponse.json({ error: { code: "not_found", message: "Action introuvable." } }, { status: 404 });
    const secret = demoRootPasswords.get(op.id);
    demoRootPasswords.delete(op.id);
    return HttpResponse.json({ ...op, root_password: secret ?? null });
  }),
  http.put("*/api/servers/:id/ssh-keys", async ({ params, request }) => {
    const id = String(params.id);
    const { key_ids } = (await request.json()) as { key_ids: string[] };
    const reply = startDemoOp(id, "ssh_keys");
    if (reply.status !== 202) return reply;
    demoKeys = demoKeys.map((k) => ({ ...k, server_ids: key_ids.includes(k.id) ? [...new Set([...k.server_ids, id])] : k.server_ids.filter((x) => x !== id) }));
    return reply;
  }),
  http.get("*/api/ssh-keys", () => HttpResponse.json(demoKeys)),
  http.post("*/api/ssh-keys", async ({ request }) => {
    const { name, public_key } = (await request.json()) as { name: string; public_key: string };
    const key = { ...SSH_KEYS[0]!, id: crypto.randomUUID(), name: name.trim(), public_key: public_key.trim(), key_type: public_key.trim().split(" ")[0] ?? "", fingerprint: "SHA256:cle-de-demonstration", created_at: new Date().toISOString(), server_ids: [] };
    demoKeys = [...demoKeys, key];
    return HttpResponse.json(key, { status: 201 });
  }),
  http.delete("*/api/ssh-keys/:id", ({ params }) => {
    const key = demoKeys.find((k) => k.id === params.id);
    if (!key) return HttpResponse.json({ error: { code: "not_found", message: "Clé SSH introuvable." } }, { status: 404 });
    demoKeys = demoKeys.filter((k) => k.id !== key.id);
    for (const s of demoServers) if (key.server_ids.includes(s.id)) s.ssh_keys_resync = true;
    return HttpResponse.json({ resync_server_ids: key.server_ids });
  }),
  http.post("*/api/servers/join-tokens", async ({ request }) => {
    const { name } = (await request.json()) as { name: string };
    if (mswScenario("ciphera.msw.servers") === "link-closed") return HttpResponse.json(LINK_NOT_REACHABLE, { status: 409 });
    if (SERVERS.some((s) => s.name.toLowerCase() === name.trim().toLowerCase())) return HttpResponse.json({ error: { code: "name_taken", message: "Ce nom est déjà pris par un serveur ou un ajout en cours." } }, { status: 409 });
    const token = createdJoinToken(Date.now(), crypto.randomUUID());
    joinTokens.set(token.id, Date.now());
    return HttpResponse.json(token, { status: 201 });
  }),
  http.get("*/api/servers/join-tokens/:id", ({ params }) => {
    const created = joinTokens.get(String(params.id));
    if (created === undefined) return HttpResponse.json({ error: { code: "not_found", message: "Jeton de jonction introuvable." } }, { status: 404 });
    const age = Date.now() - created;
    const expiresAt = new Date(created + 3600_000).toISOString();
    return HttpResponse.json(joinTokenStatus(age < 8000 ? "pending" : age < 14_000 ? "connecting" : "ready", expiresAt));
  }),
  http.get("*/api/overview", ({ request }) => HttpResponse.json({ ...OVERVIEW, period: new URL(request.url).searchParams.get("period") === "7d" ? "7d" : "30d" })),
  http.get("*/api/domains", ({ request }) => HttpResponse.json(envParam(request, "environment") === "production" ? WEB_DOMAINS : { ...STAGING_DOMAINS, environment: envParam(request, "environment") })),
  http.patch("*/api/domains", ({ request }) => HttpResponse.json(envParam(request, "environment") === "production" ? WEB_DOMAINS : { ...STAGING_DOMAINS, environment: envParam(request, "environment") })),
  http.post("*/api/domains", () => HttpResponse.json({ ...WEB_DOMAINS.domains[2]!, id: "00000000-0000-4000-8000-0000000000df", host: "new.example.com", path_prefix: "/", dns_status: "pending", dns_error: null }, { status: 201 })),
  http.post("*/api/domains/:id/verify", ({ params }) => HttpResponse.json(WEB_DOMAINS.domains.find((d) => d.id === params.id) ?? WEB_DOMAINS.domains[0])),
  http.post("*/api/domains/:id/renew", ({ params }) => HttpResponse.json({ ...(WEB_DOMAINS.domains.find((d) => d.id === params.id) ?? WEB_DOMAINS.domains[0]!), cert_status: "issuing" }, { status: 202 })),
  http.post("*/api/domains/:id/primary", () => HttpResponse.json(WEB_DOMAINS)),
  http.post("*/api/domains/:id/redirect", ({ params }) => HttpResponse.json(WEB_DOMAINS.domains.find((d) => d.id === params.id) ?? WEB_DOMAINS.domains[0])),
  http.patch("*/api/domains/:id", ({ params }) => HttpResponse.json(WEB_DOMAINS.domains.find((d) => d.id === params.id) ?? WEB_DOMAINS.domains[0])),
  http.delete("*/api/domains/:id", () => new HttpResponse(null, { status: 204 })),
  http.get("*/api/projects/:id/variables/status", () => HttpResponse.json({ pending_apply: true })),
  // Démonstration : deux globales (dont un secret) ciblent « staging ».
  http.get("*/api/projects/:id/variables/globals", ({ request }) => {
    const env = new URL(request.url).searchParams.get("env") ?? "production";
    return HttpResponse.json(env === "staging" ? { environment: env, variables: 2, secrets: 1 } : { environment: env, variables: 0, secrets: 0 });
  }),
  http.get("*/api/projects/:id/variables", () => HttpResponse.json(PROJECT_VARIABLES)),
  http.put("*/api/projects/:id/variables", () => HttpResponse.json(PROJECT_VARIABLES)),
  // Import .env : une variable gérée par une base est laissée intacte, avec l'avertissement `managed_by_database`.
  http.put("*/api/projects/:id/variables/bulk", async ({ request }) => {
    const { content } = (await request.json()) as { content: string };
    const touched = new Set(content.split("\n").map((l) => l.split("=")[0]!.trim()));
    return HttpResponse.json(PROJECT_VARIABLES.map((v) => (v.managed_by && touched.has(v.key) ? { ...v, warnings: ["managed_by_database"] } : v)));
  }),
  http.delete("*/api/projects/:id/variables/:key", ({ params }) =>
    PROJECT_VARIABLES.some((v) => v.key === params.key && v.managed_by) ? HttpResponse.json({ error: { code: "variable_managed_by_database", message: "Variable gérée par une base : déliez la base pour la retirer." } }, { status: 409 }) : new HttpResponse(null, { status: 204 }),
  ),
  http.get("*/api/projects/:id/build-args", () => HttpResponse.json([])),
  http.put("*/api/projects/:id/build-args/:arg/:variable", ({ params }) => HttpResponse.json([{ arg: String(params.arg), variable: String(params.variable), confirmed_at: new Date().toISOString(), confirmed_by: "Alice Martin" }])),
  http.delete("*/api/projects/:id/build-args/:arg/:variable", () => new HttpResponse(null, { status: 204 })),
  http.get("*/api/variables/export", ({ request }) => new HttpResponse(exportedGlobals(new URL(request.url).searchParams.get("env")), { headers: { "content-type": "text/plain; charset=utf-8" } })),
  http.get("*/api/variables", () => HttpResponse.json(GLOBAL_VARIABLES)),
  http.post("*/api/variables", () => HttpResponse.json(GLOBAL_VARIABLES[0], { status: 201 })),
  http.patch("*/api/variables/:id", ({ params }) => HttpResponse.json(GLOBAL_VARIABLES.find((v) => v.id === params.id) ?? GLOBAL_VARIABLES[0])),
  http.delete("*/api/variables/:id", () => new HttpResponse(null, { status: 204 })),
  http.get("*/api/connectors/github", () => HttpResponse.json(githubScenario(mswScenario("ciphera.msw.github")))),
  // App installee (scenario `ciphera.msw.github`) : depots importables ; sinon, non connectee.
  http.get("*/api/git/providers/github/repos", () =>
    githubScenario(mswScenario("ciphera.msw.github")).installations.length ? HttpResponse.json(GITHUB_REPOS) : HttpResponse.json({ error: { code: "github_not_connected", message: "GitHub n'est pas connecté." } }, { status: 404 }),
  ),
  http.get("*/api/git/providers/github/branches", () => HttpResponse.json(GITHUB_BRANCHES)),
  http.get("*/api/git/providers/github/compose-files", () => HttpResponse.json(COMPOSE_FILES)),
  http.get("*/api/git/providers/github/compose-services", ({ request }) => HttpResponse.json(composeServices(new URL(request.url).searchParams.get("path") ?? ""))),
  http.get("*/api/git/providers/github/compose-analysis", () => HttpResponse.json(REFERENCE_ANALYSIS)),
  http.get("*/api/git/providers/github/env-analysis", () => HttpResponse.json(ENV_ANALYSIS)),
  // Noms des environnements de la session (« Nouvel environnement » en ajoute).
  http.get("*/api/projects", () => HttpResponse.json(PROJECT_SUMMARIES.map((p) => ({ ...p, environments: environmentsOf(p.id).map((e) => e.name) })))),
  http.get("*/api/projects/:id", ({ params }) => {
    const found = PROJECT_SUMMARIES.find((p) => p.id === params.id);
    return found ? HttpResponse.json(projectWithEnvironments(found)) : HttpResponse.json({ error: { code: "not_found", message: "Projet introuvable." } }, { status: 404 });
  }),
  http.get("*/api/projects/:id/environments", ({ params }) => {
    const found = PROJECT_SUMMARIES.find((p) => p.id === params.id);
    return found ? HttpResponse.json(environmentsOf(found.id)) : HttpResponse.json({ error: { code: "not_found", message: "Projet introuvable." } }, { status: 404 });
  }),
  http.post("*/api/projects/:id/environments", async ({ params, request }) => {
    const found = PROJECT_SUMMARIES.find((p) => p.id === params.id);
    if (!found) return HttpResponse.json({ error: { code: "not_found", message: "Projet introuvable." } }, { status: 404 });
    // Ordre de l'API : droit de creation, puis copie des secrets (403 avant toute ecriture).
    const role = sessionRole();
    if (!canWriteProjects(role)) return HttpResponse.json(FORBIDDEN, { status: 403 });
    const body = (await request.json()) as { name: string; server_id: string; branch?: string | null; copy_secrets?: boolean };
    if (body.copy_secrets && !canAdministerVariables(role)) return HttpResponse.json({ error: { code: "copy_secrets_forbidden", message: "Copier les secrets demande le rôle administrateur ou propriétaire." } }, { status: 403 });
    const list = environmentsOf(found.id);
    if (list.some((e) => e.name === body.name)) return HttpResponse.json({ error: { code: "name_taken", message: "Ce nom d'environnement est déjà pris dans ce projet." } }, { status: 409 });
    if (body.branch && list.some((e) => e.branch === body.branch)) return HttpResponse.json({ error: { code: "branch_in_use", message: "Cette branche est déjà suivie par un autre environnement du projet." } }, { status: 409 });
    const server = demoServers.find((s) => s.id === body.server_id) ?? demoServers.find((s) => s.id === LOCAL_SERVER_ID)!;
    if (server.draining) return HttpResponse.json({ error: { code: "server_draining", message: "Ce serveur est en drainage : il ne reçoit plus de nouvel environnement." } }, { status: 409 });
    const created: EnvironmentView = { id: crypto.randomUUID(), name: body.name, server: environmentServer(server.id), branch: body.branch ?? null, moving: null, domains: 1, status: "none", last_deployment_at: null, volumes_left_on: [] };
    list.push(created);
    // Variables gérées des bases reliées à la source : jamais copiées (D2).
    const managed = demoDatabases.filter((d) => d.link?.project_id === found.id && d.link.environment === ((body as { copy_from?: string }).copy_from ?? "production")).map((d) => d.link!.variable).sort();
    return HttpResponse.json({ environment: created, secrets_to_provide: body.copy_secrets ? [] : ["DATABASE_URL", "STRIPE_SECRET_KEY"], not_copied_managed: managed }, { status: 201 });
  }),
  // Réglages, déplacement et suppression d'un environnement (démonstration, sans confirmation réelle).
  http.patch("*/api/projects/:id/environments/:env", async ({ params, request }) => {
    const env = environmentsOf(String(params.id)).find((e) => e.name === params.env);
    if (!env) return HttpResponse.json({ error: { code: "not_found", message: "Environnement introuvable." } }, { status: 404 });
    if (env.name === "production") return HttpResponse.json({ error: { code: "production_branch_in_git_settings", message: "La branche de production se change dans les réglages Git du projet." } }, { status: 409 });
    env.branch = ((await request.json()) as { branch: string }).branch;
    return HttpResponse.json(env);
  }),
  http.delete("*/api/projects/:id/environments/:env", ({ params }) => {
    const list = environmentsOf(String(params.id));
    const index = list.findIndex((e) => e.name === params.env);
    if (index < 0) return HttpResponse.json({ error: { code: "not_found", message: "Environnement introuvable." } }, { status: 404 });
    if (list[index]!.name === "production") return HttpResponse.json({ error: { code: "production_environment", message: "L'environnement de production ne se supprime pas." } }, { status: 409 });
    list.splice(index, 1);
    return new HttpResponse(null, { status: 204 });
  }),
  http.get("*/api/projects/:id/environments/:env/move", ({ params }) => {
    const env = environmentsOf(String(params.id)).find((e) => e.name === params.env);
    if (!env?.moving) return HttpResponse.json({ error: { code: "not_moving", message: "Aucun déplacement n'est en cours." } }, { status: 409 });
    return HttpResponse.json(moveStatus(env.moving.ready_to_finish ? "success" : "running"));
  }),
  http.post("*/api/projects/:id/environments/:env/move", async ({ params, request }) => {
    const env = environmentsOf(String(params.id)).find((e) => e.name === params.env);
    if (!env?.server) return HttpResponse.json({ error: { code: "not_found", message: "Environnement introuvable." } }, { status: 404 });
    const { server_id } = (await request.json()) as { server_id: string };
    if (env.moving) return HttpResponse.json({ error: { code: "move_in_progress", message: "Un déplacement est déjà en cours." } }, { status: 409 });
    if (demoDatabases.some((d) => !!d.link && d.link.project_id === params.id && d.link.environment === env.name)) return HttpResponse.json({ error: { code: "environment_has_database", message: "Une base est reliée à cet environnement." } }, { status: 409 });
    if (server_id === env.server.id) return HttpResponse.json({ error: { code: "same_server", message: "L'environnement est déjà sur ce serveur." } }, { status: 409 });
    const target = demoServers.find((s) => s.id === server_id);
    if (!target) return HttpResponse.json({ error: { code: "unknown_server", message: "Serveur introuvable." } }, { status: 422 });
    if (!target.online) return HttpResponse.json({ error: { code: "server_offline", message: "Serveur hors ligne." } }, { status: 409 });
    Object.assign(env, { moving: { from: env.server, started_at: new Date().toISOString(), ready_to_finish: false }, server: environmentServer(target.id) });
    // Démonstration : le déploiement du nouveau serveur « réussit » au bout de 20 s.
    setTimeout(() => {
      if (env.moving) env.moving = { ...env.moving, ready_to_finish: true };
    }, 20_000);
    return HttpResponse.json(env, { status: 202 });
  }),
  http.post("*/api/projects/:id/environments/:env/move/finish", async ({ params, request }) => {
    const env = environmentsOf(String(params.id)).find((e) => e.name === params.env);
    if (!env?.moving) return HttpResponse.json({ error: { code: "not_moving", message: "Aucun déplacement n'est en cours." } }, { status: 409 });
    if (!env.moving.ready_to_finish) return HttpResponse.json({ error: { code: "move_not_ready", message: "Pas encore prêt." } }, { status: 409 });
    const { purge_volumes } = (await request.json()) as { purge_volumes?: boolean };
    Object.assign(env, { volumes_left_on: purge_volumes ? env.volumes_left_on : [...env.volumes_left_on, env.moving.from.name], moving: null });
    return new HttpResponse(null, { status: 204 });
  }),
  http.delete("*/api/projects/:id/environments/:env/move", ({ params }) => {
    const env = environmentsOf(String(params.id)).find((e) => e.name === params.env);
    if (!env?.moving) return HttpResponse.json({ error: { code: "not_moving", message: "Aucun déplacement n'est en cours." } }, { status: 409 });
    Object.assign(env, { server: env.moving.from, moving: null });
    return new HttpResponse(null, { status: 204 });
  }),
  http.get("*/api/deployments", ({ request }) => {
    const url = new URL(request.url);
    const project = url.searchParams.get("project");
    const status = url.searchParams.get("status");
    const environment = url.searchParams.get("environment");
    return HttpResponse.json(DEPLOYMENTS.filter((d) => (!project || d.project_id === project) && (!environment || d.environment === environment) && (!status || d.status === status)));
  }),
  http.get("*/api/deployments/:id", ({ params }) => {
    const found = DEPLOYMENTS.find((d) => d.id === params.id);
    return found ? HttpResponse.json(found) : HttpResponse.json(NOT_FOUND, { status: 404 });
  }),
  http.get("*/api/projects/:id/git", ({ params }) => {
    const found = PROJECT_SUMMARIES.find((p) => p.id === params.id);
    if (!found) return HttpResponse.json({ error: { code: "not_found", message: "Projet introuvable." } }, { status: 404 });
    if (found.source.type !== "git") return HttpResponse.json({ error: { code: "not_git", message: "Ce projet déploie une image : il n'a pas de réglages Git." } }, { status: 409 });
    return HttpResponse.json(gitSettings(found.source.repository, found.source.branch));
  }),
  http.patch("*/api/projects/:id/git", async ({ params, request }) => {
    const found = PROJECT_SUMMARIES.find((p) => p.id === params.id);
    if (!found || found.source.type !== "git") return HttpResponse.json({ error: { code: "not_found", message: "Projet introuvable." } }, { status: 404 });
    const patch = (await request.json()) as Record<string, unknown>;
    return HttpResponse.json({ ...gitSettings(found.source.repository, found.source.branch), ...patch });
  }),
  http.get("*/api/projects/:id/deploy-hooks", () => HttpResponse.json(DEPLOY_HOOKS)),
  http.post("*/api/projects/:id/deploy-hooks", async ({ request }) => {
    const body = (await request.json()) as { name: string; environment?: string };
    return HttpResponse.json(createdHook(body.name, body.environment ?? "production"), { status: 201 });
  }),
  http.delete("*/api/projects/:id/deploy-hooks/:hookId", () => new HttpResponse(null, { status: 204 })),
  http.post("*/api/projects/:id/restart", () => HttpResponse.json({ deployment_id: DEPLOYMENTS[0].id }, { status: 202 })),
  http.get("*/api/projects/:id/overview", ({ params, request }) => {
    const found = PROJECT_SUMMARIES.find((p) => p.id === params.id);
    if (!found) return HttpResponse.json({ error: { code: "not_found", message: "Projet introuvable." } }, { status: 404 });
    const env = envParam(request);
    if (!environmentsOf(found.id).some((e) => e.name === env)) return HttpResponse.json({ error: { code: "environment_not_found", message: "Environnement introuvable." } }, { status: 404 });
    if (env !== "production") return HttpResponse.json(emptyOverview(serviceOf(found, env)));
    return HttpResponse.json(found.id === WEB_OVERVIEW.activity?.[0]?.project_id ? WEB_OVERVIEW : emptyOverview(serviceOf(found)));
  }),
  http.get("*/api/projects/:id/services", ({ params, request }) => {
    const found = PROJECT_SUMMARIES.find((p) => p.id === params.id);
    if (!found) return HttpResponse.json({ error: { code: "not_found", message: "Projet introuvable." } }, { status: 404 });
    const env = envParam(request);
    if (env !== "production") return HttpResponse.json(projectWithEnvironments(found).services.filter((s) => s.environment === env).map((s) => ({ ...serviceOf(found, env), id: s.id, name: s.name })));
    return HttpResponse.json(found.id === WEB_OVERVIEW.activity?.[0]?.project_id ? WEB_SERVICES : [serviceOf(found)]);
  }),
  http.post("*/api/projects/:id/services/:sid/:action", () => HttpResponse.json({ deployment_id: DEPLOYMENTS[1].id }, { status: 202 })),
  http.post("*/api/projects/:id/redeploy", ({ params }) => HttpResponse.json(queuedDeployment(String(params.id)), { status: 201 })),
  http.get("*/api/settings/general", () => HttpResponse.json(GENERAL)),
  http.get("*/api/system/version", () => HttpResponse.json({ current: "v0.1.0", latest: "v0.1.0" })),
  http.patch("*/api/settings/general", async ({ request }) => HttpResponse.json({ ...GENERAL, ...((await request.json()) as object) })),
  http.get("*/api/settings/deployments", () => HttpResponse.json(DEPLOY)),
  http.patch("*/api/settings/deployments", async ({ request }) => HttpResponse.json({ ...DEPLOY, ...((await request.json()) as object) })),
  http.get("*/api/settings/security", () => HttpResponse.json(SECURITY)),
  http.patch("*/api/settings/security", async ({ request }) => HttpResponse.json({ ...SECURITY, ...((await request.json()) as object) })),
  http.get("*/api/settings/danger", () => HttpResponse.json(DANGER)),
  http.get("*/api/settings/panel-domain", () => HttpResponse.json(PANEL_DOMAIN)),
  http.get("*/api/settings/notifications", () => HttpResponse.json(NOTIFICATIONS)),
  http.put("*/api/settings/notifications", () => HttpResponse.json(NOTIFICATIONS)),
  http.get("*/api/team/members", () => HttpResponse.json(TEAM_MEMBERS)),
  http.get("*/api/team/invitations", () => HttpResponse.json(TEAM_INVITATIONS)),
  http.post("*/api/team/invitations", () => HttpResponse.json({ link: "/invite/jeton-factice" }, { status: 201 })),
  http.delete("*/api/team/invitations/:id", () => new HttpResponse(null, { status: 204 })),
  http.patch("*/api/team/members/:id", () => new HttpResponse(null, { status: 204 })),
  http.delete("*/api/team/members/:id", () => HttpResponse.json({ deleted_hooks: 0, deleted_invitations: 0 })),
  http.post("*/api/team/members/:id/reset-mfa", () => new HttpResponse(null, { status: 204 })),
  http.post("*/api/team/members/:id/reset-link", () => HttpResponse.json({ link: "/reset/jeton-factice" }, { status: 201 })),
  http.post("*/api/organization/export", () => HttpResponse.json({ format: "ciphera-export", version: 1, organization: GENERAL })),
  http.get("*/api/workspace", () => HttpResponse.json(workspace)),
  http.patch("*/api/workspace", async ({ request }) => {
    workspace = { ...workspace, ...((await request.json()) as object) };
    return HttpResponse.json(workspace);
  }),
  // Pas d'image factice : l'avatar reste la pastille de couleur.
  http.put("*/api/workspace/avatar", () => HttpResponse.json({ error: { code: "unsupported_media_type", message: "Envoi d'image indisponible en démonstration." } }, { status: 415 })),
  http.delete("*/api/workspace/avatar", () => new HttpResponse(null, { status: 204 })),
];

/** Service unique d'un projet de la liste (de l'environnement demandé), jamais déployé. */
function serviceOf(summary: (typeof PROJECT_SUMMARIES)[number], environment = "production") {
  const service = projectDetail(summary).services[0]!;
  return { ...service, environment, state: "none" as const, replicas: { running: 0, desired: 1 } };
}
