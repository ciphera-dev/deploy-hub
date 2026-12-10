import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, it } from "vitest";

import { PROJECT_SUMMARIES } from "./fixtures/projects";
import { LOCAL_SERVER_ID } from "./fixtures/servers";
import { handlers } from "./handlers";

// API simulée du développement (VITE_MSW=1) : la création d'un environnement suit les droits de
// l'API (`http/environments.rs`) selon le rôle de la session simulée (`ciphera.msw.role`).

const server = setupServer(...handlers);
const PROJECT = PROJECT_SUMMARIES[1]!.id;
const URL_ENVS = `http://localhost/api/projects/${PROJECT}/environments`;

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterAll(() => server.close());
beforeEach(() => localStorage.clear());
afterEach(() => server.resetHandlers());

const create = (name: string, copySecrets: boolean) =>
  fetch(URL_ENVS, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ name, server_id: LOCAL_SERVER_ID, copy_secrets: copySecrets }) });
const names = async () => ((await (await fetch(URL_ENVS)).json()) as { name: string }[]).map((e) => e.name);

it("développeur : la copie des secrets est refusée (403 copy_secrets_forbidden), rien n'est créé", async () => {
  localStorage.setItem("ciphera.msw.role", "developer");
  const res = await create("dev-copie", true);
  expect(res.status).toBe(403);
  expect(((await res.json()) as { error: { code: string } }).error.code).toBe("copy_secrets_forbidden");
  expect(await names()).not.toContain("dev-copie");
});

it("développeur : création sans copie des secrets acceptée", async () => {
  localStorage.setItem("ciphera.msw.role", "developer");
  expect((await create("dev-simple", false)).status).toBe(201);
  expect(await names()).toContain("dev-simple");
});

it.each(["owner", "admin"])("%s : copie des secrets acceptée", async (role) => {
  localStorage.setItem("ciphera.msw.role", role);
  expect((await create(`copie-${role}`, true)).status).toBe(201);
});

it("sans scénario : session du propriétaire (comme la session des e2e)", async () => {
  expect((await create("copie-defaut", true)).status).toBe(201);
});

it.each(["ops", "viewer"])("%s : création refusée (Projects en lecture seule)", async (role) => {
  localStorage.setItem("ciphera.msw.role", role);
  const res = await create(`refus-${role}`, false);
  expect(res.status).toBe(403);
  expect(((await res.json()) as { error: { code: string } }).error.code).toBe("forbidden");
});

it("rôle inconnu : traité comme sans droit", async () => {
  localStorage.setItem("ciphera.msw.role", "root");
  expect((await create("refus-inconnu", false)).status).toBe(403);
});
