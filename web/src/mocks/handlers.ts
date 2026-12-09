import { http, HttpResponse, ws, type AnyHandler } from "msw";

import { OVERVIEW } from "./fixtures/dashboard";
import { DEPLOYMENTS, queuedDeployment } from "./fixtures/deployments";
import { liveMetrics, LOCAL_ID, serverMetrics } from "./fixtures/monitoring";
import { WEB_DOMAINS } from "./fixtures/domains";
import { createdHook, DEPLOY_HOOKS, gitSettings } from "./fixtures/git";
import { COMPOSE_FILES, composeServices, GITHUB_BRANCHES, GITHUB_REPOS, githubScenario, REFERENCE_ANALYSIS } from "./fixtures/github";
import { emptyOverview, WEB_OVERVIEW, WEB_SERVICES } from "./fixtures/overview";
import { PROJECT_SUMMARIES, projectDetail } from "./fixtures/projects";
import { createdJoinToken, joinTokenStatus, LINK_NOT_REACHABLE, SERVERS } from "./fixtures/servers";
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

// Flux en direct simule : une mesure a l'ouverture puis toutes les 10 s (serveur local
// seulement ; le serveur distant a des mesures perimees, son flux reste muet).
const liveMetricsLink = ws.link(/\/api\/ws\/metrics/);

// Jetons de jonction de la demonstration : en attente 8 s, le serveur se connecte 6 s, puis il est
// ajoute (identifiant -> instant de creation). Scenario `ciphera.msw.servers` = `link-closed` : lien
// des agents en boucle locale (409 link_not_reachable).
const joinTokens = new Map<string, number>();

// Espace de la demonstration, modifiable pendant la session (fenetre « Modifier l'espace »).
let workspace = { ...WORKSPACE };

// Les handlers des ecrans sont ajoutes avec chaque ecran ; les donnees factices vivent dans ./fixtures.
export const handlers: AnyHandler[] = [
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
  http.get("*/api/servers", () => HttpResponse.json(SERVERS)),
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
  http.get("*/api/domains", () => HttpResponse.json(WEB_DOMAINS)),
  http.patch("*/api/domains", () => HttpResponse.json(WEB_DOMAINS)),
  http.post("*/api/domains", () => HttpResponse.json({ ...WEB_DOMAINS.domains[2]!, id: "00000000-0000-4000-8000-0000000000df", host: "new.example.com", path_prefix: "/", dns_status: "pending", dns_error: null }, { status: 201 })),
  http.post("*/api/domains/:id/verify", ({ params }) => HttpResponse.json(WEB_DOMAINS.domains.find((d) => d.id === params.id) ?? WEB_DOMAINS.domains[0])),
  http.post("*/api/domains/:id/renew", ({ params }) => HttpResponse.json({ ...(WEB_DOMAINS.domains.find((d) => d.id === params.id) ?? WEB_DOMAINS.domains[0]!), cert_status: "issuing" }, { status: 202 })),
  http.post("*/api/domains/:id/primary", () => HttpResponse.json(WEB_DOMAINS)),
  http.post("*/api/domains/:id/redirect", ({ params }) => HttpResponse.json(WEB_DOMAINS.domains.find((d) => d.id === params.id) ?? WEB_DOMAINS.domains[0])),
  http.patch("*/api/domains/:id", ({ params }) => HttpResponse.json(WEB_DOMAINS.domains.find((d) => d.id === params.id) ?? WEB_DOMAINS.domains[0])),
  http.delete("*/api/domains/:id", () => new HttpResponse(null, { status: 204 })),
  http.get("*/api/projects/:id/variables/status", () => HttpResponse.json({ pending_apply: true })),
  http.get("*/api/projects/:id/variables", () => HttpResponse.json(PROJECT_VARIABLES)),
  http.put("*/api/projects/:id/variables", () => HttpResponse.json(PROJECT_VARIABLES)),
  http.put("*/api/projects/:id/variables/bulk", () => HttpResponse.json(PROJECT_VARIABLES)),
  http.delete("*/api/projects/:id/variables/:key", () => new HttpResponse(null, { status: 204 })),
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
  http.get("*/api/projects", () => HttpResponse.json(PROJECT_SUMMARIES)),
  http.get("*/api/projects/:id", ({ params }) => {
    const found = PROJECT_SUMMARIES.find((p) => p.id === params.id);
    return found ? HttpResponse.json(projectDetail(found)) : HttpResponse.json({ error: { code: "not_found", message: "Projet introuvable." } }, { status: 404 });
  }),
  http.get("*/api/deployments", ({ request }) => {
    const url = new URL(request.url);
    const project = url.searchParams.get("project");
    const status = url.searchParams.get("status");
    return HttpResponse.json(DEPLOYMENTS.filter((d) => (!project || d.project_id === project) && (!status || d.status === status)));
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
  http.post("*/api/projects/:id/deploy-hooks", async ({ request }) => HttpResponse.json(createdHook(((await request.json()) as { name: string }).name), { status: 201 })),
  http.delete("*/api/projects/:id/deploy-hooks/:hookId", () => new HttpResponse(null, { status: 204 })),
  http.post("*/api/projects/:id/restart", () => HttpResponse.json({ deployment_id: DEPLOYMENTS[0].id }, { status: 202 })),
  http.get("*/api/projects/:id/overview", ({ params }) => {
    const found = PROJECT_SUMMARIES.find((p) => p.id === params.id);
    if (!found) return HttpResponse.json({ error: { code: "not_found", message: "Projet introuvable." } }, { status: 404 });
    return HttpResponse.json(found.id === WEB_OVERVIEW.activity?.[0]?.project_id ? WEB_OVERVIEW : emptyOverview(serviceOf(found)));
  }),
  http.get("*/api/projects/:id/services", ({ params }) => {
    const found = PROJECT_SUMMARIES.find((p) => p.id === params.id);
    if (!found) return HttpResponse.json({ error: { code: "not_found", message: "Projet introuvable." } }, { status: 404 });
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

/** Service unique d'un projet de la liste, jamais déployé. */
function serviceOf(summary: (typeof PROJECT_SUMMARIES)[number]) {
  const service = projectDetail(summary).services[0]!;
  return { ...service, state: "none" as const, replicas: { running: 0, desired: 1 } };
}
