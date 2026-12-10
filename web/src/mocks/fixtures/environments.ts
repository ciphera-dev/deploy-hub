import type { components } from "@/lib/api/schema";

import { PROJECT_SUMMARIES, projectDetail } from "./projects";
import { DRAINING_ID, LOCAL_SERVER_ID, NODE_ID, SERVERS } from "./servers";

type EnvironmentView = components["schemas"]["EnvironmentView"];
type EnvironmentServer = components["schemas"]["EnvironmentServer"];
type Project = components["schemas"]["Project"];
type ProjectDomains = components["schemas"]["ProjectDomains"];

// Environnements de `ciphera-web` (mode MSW et tests) : production sur le
// serveur local, staging sur le noeud distant en ligne, qa sur le noeud en
// drainage. Formes de GET /api/projects/{id}/environments. Donnees factices
// (IP de documentation RFC 5737), jamais des donnees de production.

const [WEB] = PROJECT_SUMMARIES;

/** Serveur d'un environnement, d'apres les serveurs simules. */
export function environmentServer(id: string): EnvironmentServer {
  const s = SERVERS.find((x) => x.id === id)!;
  return { id: s.id, name: s.name, online: s.online, draining: s.draining, revoked: s.status === "revoked" };
}

export const WEB_ENVIRONMENTS: EnvironmentView[] = [
  { id: "00000000-0000-4000-8000-0000000000e1", name: "production", server: environmentServer(LOCAL_SERVER_ID), branch: null, moving: null, domains: 3, status: "running", last_deployment_at: "2026-12-09T08:00:00.000Z", volumes_left_on: [] },
  { id: "00000000-0000-4000-8000-0000000000e2", name: "staging", server: environmentServer(NODE_ID), branch: "develop", moving: null, domains: 1, status: "running", last_deployment_at: "2026-12-09T07:30:00.000Z", volumes_left_on: [] },
  { id: "00000000-0000-4000-8000-0000000000e3", name: "qa", server: environmentServer(DRAINING_ID), branch: "release/1.2", moving: null, domains: 1, status: "none", last_deployment_at: null, volumes_left_on: [] },
];

/** Detail de `ciphera-web` avec ses trois environnements (un service en production et en qa, deux en staging). */
export function webProjectWithEnvironments(): Project {
  const base = projectDetail(WEB);
  return {
    ...base,
    environments: WEB_ENVIRONMENTS.map((e) => ({ id: e.id, name: e.name, server_id: e.server?.id ?? null, branch: e.branch ?? null, status: e.status })),
    services: [
      ...base.services,
      { id: "00000000-0000-4000-8000-0000000000c2", name: "web", environment: "staging" },
      { id: "00000000-0000-4000-8000-0000000000c4", name: "worker", environment: "staging" },
      { id: "00000000-0000-4000-8000-0000000000c3", name: "web", environment: "qa" },
    ],
  };
}

/** Domaines de staging : IP du noeud distant (cible DNS de cet environnement). */
export const STAGING_DOMAINS: ProjectDomains = {
  environment: "staging",
  generated_domain: true,
  node_ip: "203.0.113.24",
  node_ip6: "2001:db8::24",
  domains: [],
};

type MoveStatus = components["schemas"]["MoveStatus"];
type ServerEnvironment = components["schemas"]["ServerEnvironment"];

/** Identifiant du déploiement de staging sur le nouveau serveur pendant son déplacement. */
export const MOVE_DEPLOYMENT_ID = "00000000-0000-4000-8000-0000000000f1";

/** Environnements de `ciphera-web` pendant le déplacement de staging de srv-fra-01 vers le serveur local. */
export function movingEnvironments(ready: boolean): EnvironmentView[] {
  return WEB_ENVIRONMENTS.map((e) =>
    e.name === "staging"
      ? { ...e, server: environmentServer(LOCAL_SERVER_ID), status: "running", moving: { from: environmentServer(NODE_ID), started_at: "2026-12-10T09:00:00.000Z", ready_to_finish: ready } }
      : e,
  );
}

/** État du déplacement de staging : déploiement sur le nouveau serveur et cible DNS de chaque domaine. */
export function moveStatus(status: "queued" | "running" | "success" | "failed" | "cancelled" | null): MoveStatus {
  return {
    deployment: status ? { id: MOVE_DEPLOYMENT_ID, number: 42, status } : null,
    domains: [
      { host: "staging.ciphera-web.203.0.113.24.sslip.io", generated: true, dns: null },
      { host: "api.staging.example.com", generated: false, dns: "new" },
      { host: "staging.example.com", generated: false, dns: "old" },
      { host: "www.staging.example.com", generated: false, dns: "unknown" },
    ],
  };
}

/** Environnements hébergés par srv-fra-01 (GET /api/servers/{id}/environments). */
export const NODE_ENVIRONMENTS: ServerEnvironment[] = [
  { project_id: WEB!.id, project: WEB!.name, environment: "staging", moving: false },
  { project_id: WEB!.id, project: WEB!.name, environment: "preview", moving: true },
];
