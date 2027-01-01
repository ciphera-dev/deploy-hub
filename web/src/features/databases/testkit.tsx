import { createMemoryHistory } from "@tanstack/react-router";
import { fireEvent, render, screen, within } from "@testing-library/react";
import { http, HttpResponse } from "msw";

import { AppProviders, createAppQueryClient } from "@/app/providers";
import { createAppRouter } from "@/app/router";
import { DATABASES, ENGINES } from "@/mocks/fixtures/databases";
import { WEB_ENVIRONMENTS } from "@/mocks/fixtures/environments";
import { PROJECT_SUMMARIES } from "@/mocks/fixtures/projects";
import { SERVERS } from "@/mocks/fixtures/servers";

import type { DatabaseView } from "./api";

// Harnais des tests de la page Bases de données (vitest seulement) : session, bases,
// moteurs, serveurs, projets et environnements simulés, requêtes d'écriture relevées.

export const owner = { id: "u1", name: "Alice Martin", email: "alice@example.com", role: "owner", csrf_token: "csrf-1" };

/** Mot de passe du compte, assemblé à l'exécution (aucun littéral de mot de passe). */
export const ACCOUNT_PASSWORD = ["mdp", "factice", "bases"].join("-");

export interface Sent {
  method: string;
  path: string;
  body: unknown;
}

export const state = {
  me: owner as Record<string, unknown>,
  databases: [] as DatabaseView[],
  sent: [] as Sent[],
  /** Réponse de POST …/credentials (mot de passe tiré à l'exécution par le test). */
  secret: "",
};

export function resetState() {
  state.me = owner;
  state.databases = DATABASES.map((d) => ({ ...d }));
  state.sent = [];
  state.secret = ["Sx", crypto.randomUUID().replace(/-/g, "").slice(0, 20), "Qz"].join("");
}

const record = async (request: Request, path: string) => {
  const text = await request.text();
  state.sent.push({ method: request.method, path, body: text ? (JSON.parse(text) as unknown) : null });
};

const find = (id: unknown) => state.databases.find((d) => d.id === id);
const update = (id: unknown, patch: Partial<DatabaseView>) => {
  state.databases = state.databases.map((d) => (d.id === id ? { ...d, ...patch } : d));
  return find(id)!;
};

export const handlers = [
  http.get("*/api/me", () => HttpResponse.json(state.me)),
  http.get("*/api/projects", () => HttpResponse.json(PROJECT_SUMMARIES)),
  http.get("*/api/projects/:id/environments", ({ params }) => HttpResponse.json(params.id === PROJECT_SUMMARIES[0]!.id ? WEB_ENVIRONMENTS : [])),
  http.get("*/api/servers", () => HttpResponse.json(SERVERS)),
  http.get("*/api/databases", () => HttpResponse.json(state.databases)),
  http.get("*/api/databases/engines", () => HttpResponse.json(ENGINES)),
  http.post("*/api/databases", async ({ request }) => {
    await record(request, "/api/databases");
    const body = state.sent.at(-1)!.body as { name: string; engine: string; version: string };
    const view = { ...DATABASES[0]!, id: "00000000-0000-4000-8000-00000000d0ff", name: body.name, engine: body.engine, version: body.version, state: "creating", link: null };
    state.databases = [view, ...state.databases];
    return HttpResponse.json(view, { status: 202 });
  }),
  http.post("*/api/databases/:id/credentials", async ({ request, params }) => {
    await record(request, `/api/databases/${String(params.id)}/credentials`);
    const d = find(params.id)!;
    const url = `postgres://${d.user}:${state.secret}@${d.host}:${d.port}/${d.user}`;
    return HttpResponse.json({ database: d.user, host: d.host, port: d.port, user: d.user, password: state.secret, url, replicas: [] }, { headers: { "Cache-Control": "no-store" } });
  }),
  http.post("*/api/databases/:id/rotate", async ({ request, params }) => {
    await record(request, `/api/databases/${String(params.id)}/rotate`);
    update(params.id, { pending_op: "rotate" });
    return HttpResponse.json({ op_id: "00000000-0000-4000-8000-00000000e0d1" }, { status: 202 });
  }),
  http.post("*/api/databases/:id/ops/retry", async ({ request, params }) => {
    await record(request, `/api/databases/${String(params.id)}/ops/retry`);
    return HttpResponse.json(update(params.id, { pending_op_sent_at: new Date().toISOString() }), { status: 202 });
  }),
  http.put("*/api/databases/:id/replicas", async ({ request, params }) => {
    await record(request, `/api/databases/${String(params.id)}/replicas`);
    return HttpResponse.json(find(params.id), { status: 202 });
  }),
  http.delete("*/api/databases/:id", async ({ request, params }) => {
    await record(request, `/api/databases/${String(params.id)}`);
    state.databases = state.databases.filter((d) => d.id !== params.id);
    return new HttpResponse(null, { status: 202 });
  }),
];

export function mount(url = "/databases") {
  const router = createAppRouter(createMemoryHistory({ initialEntries: [url] }));
  const client = createAppQueryClient(router);
  render(<AppProviders router={router} client={client} />);
  return { router, client };
}

export const row = (id: string) => screen.findByTestId(`database-${id}`);

/** Déplie (ou replie) une base par son nom. */
export async function toggle(id: string) {
  const r = await row(id);
  fireEvent.click(within(r).getByRole("button", { name: r.querySelector(".db-toggle")!.textContent! }));
  return r;
}

/** Ouvre le menu « Actions » d'une base. */
export async function openMenu(id: string, name: string) {
  const r = await row(id);
  fireEvent.keyDown(within(r).getByRole("button", { name: `Actions sur ${name}` }), { key: "Enter" });
  return screen.findByRole("menu");
}
