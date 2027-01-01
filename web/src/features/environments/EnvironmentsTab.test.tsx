import { createMemoryHistory } from "@tanstack/react-router";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { delay, http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, it } from "vitest";

import { AppProviders, createAppQueryClient } from "@/app/providers";
import { createAppRouter } from "@/app/router";
import type { DatabaseView } from "@/features/databases/api";
import { setCsrfToken } from "@/lib/api/csrf";
import { DATABASES, PG_ID } from "@/mocks/fixtures/databases";
import { WEB_ENVIRONMENTS, webProjectWithEnvironments } from "@/mocks/fixtures/environments";
import { DEPLOY_HOOKS } from "@/mocks/fixtures/git";
import { SERVERS } from "@/mocks/fixtures/servers";

import { hooksNotice } from "./DeleteEnvironmentModal";

const WEB = webProjectWithEnvironments();
// Mot de passe factice, assemblé à l'exécution.
const PASSWORD = ["mdp", "factice", "env"].join("-");
let role = "owner";
let environments = WEB_ENVIRONMENTS;
let deletes: { env: string; body: unknown; csrf: string | null }[] = [];
let patches: { env: string; body: unknown }[] = [];
let deleteReply: () => Response = () => new HttpResponse(null, { status: 204 });
let databases: DatabaseView[] = [];
let databaseGets = 0;

const server = setupServer(
  http.get("*/api/me", () => HttpResponse.json({ id: "u1", name: "Alice Martin", email: "alice@example.com", role, csrf_token: "csrf-1" })),
  http.get("*/api/projects", () => HttpResponse.json([])),
  http.get("*/api/projects/:id", () => HttpResponse.json(WEB)),
  http.get("*/api/projects/:id/environments", () => HttpResponse.json(environments)),
  http.get("*/api/servers", () => HttpResponse.json(SERVERS)),
  http.get("*/api/deployments", () => HttpResponse.json([])),
  http.get("*/api/databases", () => {
    databaseGets += 1;
    return HttpResponse.json(databases);
  }),
  // Deux hooks visent staging, un la production.
  http.get("*/api/projects/:id/deploy-hooks", () =>
    HttpResponse.json([...DEPLOY_HOOKS, { ...DEPLOY_HOOKS[0]!, id: "00000000-0000-4000-8000-0000000000a8", environment: "staging" }, { ...DEPLOY_HOOKS[0]!, id: "00000000-0000-4000-8000-0000000000a9", environment: "staging" }]),
  ),
  http.delete("*/api/projects/:id/environments/:env", async ({ request, params }) => {
    deletes.push({ env: String(params.env), body: await request.json(), csrf: request.headers.get("x-csrf-token") });
    return deleteReply();
  }),
  http.patch("*/api/projects/:id/environments/:env", async ({ request, params }) => {
    const body = (await request.json()) as { branch: string };
    patches.push({ env: String(params.env), body });
    const env = environments.find((e) => e.name === params.env)!;
    return HttpResponse.json({ ...env, branch: body.branch });
  }),
);

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterAll(() => server.close());
beforeEach(() => {
  setCsrfToken("csrf-1");
  role = "owner";
  environments = WEB_ENVIRONMENTS;
  deletes = [];
  patches = [];
  deleteReply = () => new HttpResponse(null, { status: 204 });
  databases = [];
  databaseGets = 0;
  localStorage.clear();
  sessionStorage.clear();
}, 30_000);
afterEach(() => {
  cleanup();
  server.resetHandlers();
}, 30_000);

function mount(search = "") {
  const router = createAppRouter(createMemoryHistory({ initialEntries: [`/projects/${WEB.id}/environments${search}`] }));
  const client = createAppQueryClient(router);
  render(<AppProviders router={router} client={client} />);
  return { router, client };
}

const table = () => screen.findByRole("table", { name: "Environnements du projet" }, { timeout: 15_000 });
const row = async (name: string) => within(await table()).findByRole("row", { name: new RegExp(`^${name}\\b`) });

it("production n'a pas d'action Supprimer", async () => {
  mount();
  const production = await row("production");
  expect(within(production).getByRole("button", { name: "Déplacer production" })).toBeInTheDocument();
  expect(within(production).queryByRole("button", { name: /Supprimer/ })).toBeNull();
  // Branche de production : réglages Git du projet.
  expect(within(production).getByRole("link", { name: /réglages Git/ })).toBeInTheDocument();
  const staging = await row("staging");
  expect(within(staging).getByRole("button", { name: "Supprimer staging" })).toBeInTheDocument();
  expect(within(staging).getByText("srv-fra-01")).toBeInTheDocument();
  expect(within(staging).getByText("develop")).toBeInTheDocument();
}, 30_000);

it("un développeur ne voit ni Déplacer ni Supprimer", async () => {
  role = "developer";
  mount();
  const staging = await row("staging");
  expect(within(await table()).queryByRole("button", { name: /^Déplacer/ })).toBeNull();
  expect(within(await table()).queryByRole("button", { name: /^Supprimer/ })).toBeNull();
  // Changer la branche reste permis (développeur et plus).
  fireEvent.click(within(staging).getByRole("button", { name: "Modifier la branche de staging" }));
  const dialog = await screen.findByRole("dialog", { name: "Branche de staging" }, { timeout: 5000 });
  const field = within(dialog).getByRole("textbox", { name: "Branche" });
  fireEvent.change(field, { target: { value: "release/2.0" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Enregistrer" }));
  await waitFor(() => expect(patches).toEqual([{ env: "staging", body: { branch: "release/2.0" } }]));
}, 30_000);

it("un lecteur ne peut rien changer", async () => {
  role = "viewer";
  mount();
  const staging = await row("staging");
  expect(within(staging).queryByRole("button")).toBeNull();
}, 30_000);

it("supprimer exige le nom exact", async () => {
  const { client } = mount();
  const staging = await row("staging");
  fireEvent.click(within(staging).getByRole("button", { name: "Supprimer staging" }));
  const dialog = await screen.findByRole("dialog", { name: "Supprimer staging ?" }, { timeout: 5000 });
  const confirm = within(dialog).getByRole("button", { name: "Supprimer" });
  const volumes = within(dialog).getByRole("checkbox", { name: /Supprimer aussi les volumes/ });
  expect(volumes).not.toBeChecked();
  // Deploy hooks de l'environnement annoncés (revue P13a, I4).
  expect(await within(dialog).findByText(/2 deploy hooks seront supprimés/)).toBeInTheDocument();
  fireEvent.change(within(dialog).getByLabelText("Votre mot de passe"), { target: { value: PASSWORD } });
  const name = within(dialog).getByRole("textbox", { name: "Nom de l'environnement" });
  fireEvent.change(name, { target: { value: "Staging" } });
  expect(confirm).toBeDisabled();
  fireEvent.change(name, { target: { value: "stagin" } });
  expect(confirm).toBeDisabled();
  fireEvent.change(name, { target: { value: "staging" } });
  expect(confirm).toBeEnabled();

  // Premier essai refusé : message clair, mot de passe effacé.
  deleteReply = () => HttpResponse.json({ error: { code: "deployment_in_progress", message: "x" } }, { status: 409 });
  fireEvent.click(confirm);
  expect(await within(dialog).findByText(/Un déploiement de cet environnement est en file ou en cours/)).toBeInTheDocument();
  expect(within(dialog).getByLabelText("Votre mot de passe")).toHaveValue("");

  deleteReply = () => new HttpResponse(null, { status: 204 });
  environments = WEB_ENVIRONMENTS.filter((e) => e.name !== "staging");
  fireEvent.change(within(dialog).getByLabelText("Votre mot de passe"), { target: { value: PASSWORD } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Supprimer" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(deletes.at(-1)).toEqual({ env: "staging", body: { purge_volumes: false, password: PASSWORD }, csrf: "csrf-1" });
  await waitFor(() => expect(within(screen.getByRole("table", { name: "Environnements du projet" })).queryByRole("row", { name: /^staging\b/ })).toBeNull());
  // Le mot de passe ne reste ni dans le navigateur ni dans le cache des mutations.
  expect(JSON.stringify({ ...localStorage })).not.toContain(PASSWORD);
  expect(JSON.stringify({ ...sessionStorage })).not.toContain(PASSWORD);
  expect(JSON.stringify(client.getMutationCache().getAll().map((m) => m.state))).not.toContain(PASSWORD);
}, 30_000);

it("supprimer l'environnement choisi ramène l'URL sur production", async () => {
  const { router } = mount("?env=staging");
  const staging = await row("staging");
  fireEvent.click(within(staging).getByRole("button", { name: "Supprimer staging" }));
  const dialog = await screen.findByRole("dialog", { name: "Supprimer staging ?" }, { timeout: 5000 });
  fireEvent.change(within(dialog).getByRole("textbox", { name: "Nom de l'environnement" }), { target: { value: "staging" } });
  fireEvent.change(within(dialog).getByLabelText("Votre mot de passe"), { target: { value: PASSWORD } });
  deleteReply = () => new HttpResponse(null, { status: 204 });
  environments = WEB_ENVIRONMENTS.filter((e) => e.name !== "staging");
  await waitFor(() => expect(within(dialog).getByRole("button", { name: "Supprimer" })).toBeEnabled());
  fireEvent.click(within(dialog).getByRole("button", { name: "Supprimer" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  await waitFor(() => expect(router.state.location.search).toEqual({}));
  expect(router.state.location.pathname).toBe(`/projects/${WEB.id}/environments`);
}, 30_000);

it("les volumes restés sur un ancien serveur sont signalés", async () => {
  environments = WEB_ENVIRONMENTS.map((e) => (e.name === "staging" ? { ...e, volumes_left_on: ["srv-iad-01"] } : e));
  mount();
  const staging = await row("staging");
  expect(within(staging).getByText("Volumes restés sur srv-iad-01")).toBeInTheDocument();
}, 30_000);

it("phrase des deploy hooks supprimés : nombre, ou générique si la liste est illisible", () => {
  expect(hooksNotice(undefined)).toBe(" Ses deploy hooks éventuels sont supprimés aussi.");
  expect(hooksNotice(0)).toBe("");
  expect(hooksNotice(1)).toBe(" 1 deploy hook sera supprimé.");
  expect(hooksNotice(3)).toBe(" 3 deploy hooks seront supprimés.");
});

it("déplacer un environnement lié est expliqué", async () => {
  // prod-main est reliée à la production de ciphera-web (fixtures des bases) ; staging n'a pas de base.
  databases = DATABASES.filter((d) => d.id === PG_ID);
  mount();
  const production = await row("production");
  await waitFor(() => expect(within(production).queryByRole("button", { name: "Déplacer production" })).toBeNull());
  expect(production).toHaveTextContent("Reliée à la base prod-main : une base reste sur son serveur. Déliez-la avant de déplacer cet environnement.");
  expect(within(production).getByRole("link", { name: "Voir la base" })).toHaveAttribute("href", `/databases?open=${PG_ID}`);
  const staging = await row("staging");
  expect(within(staging).getByRole("button", { name: "Déplacer staging" })).toBeInTheDocument();
}, 30_000);

it("un développeur ne demande pas la liste des bases", async () => {
  role = "developer";
  mount();
  await row("production");
  await new Promise((r) => setTimeout(r, 200));
  expect(databaseGets).toBe(0);
}, 30_000);

it("« Déplacer » reste grisé tant que la liste des bases n'est pas lue", async () => {
  let release: () => void = () => undefined;
  const gate = new Promise<void>((r) => (release = r));
  server.use(
    http.get("*/api/databases", async () => {
      await gate;
      await delay(0);
      return HttpResponse.json([]);
    }),
  );
  mount();
  const staging = await row("staging");
  const move = within(staging).getByRole("button", { name: "Déplacer staging" });
  expect(move).toBeDisabled();
  expect(move).toHaveAttribute("title", "Vérification des bases reliées…");
  release();
  await waitFor(() => expect(move).toBeEnabled());
}, 30_000);
