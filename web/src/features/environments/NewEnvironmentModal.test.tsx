import { createMemoryHistory } from "@tanstack/react-router";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, it } from "vitest";

import { AppProviders, createAppQueryClient } from "@/app/providers";
import { createAppRouter } from "@/app/router";
import { setCsrfToken } from "@/lib/api/csrf";
import { WEB_ENVIRONMENTS, webProjectWithEnvironments } from "@/mocks/fixtures/environments";
import { emptyOverview, WEB_SERVICES } from "@/mocks/fixtures/overview";
import { DRAINING_ID, LOCAL_SERVER_ID, OFFLINE_ID, SERVERS } from "@/mocks/fixtures/servers";

const WEB = webProjectWithEnvironments();
let role = "owner";
let posts: { body: unknown; csrf: string | null }[] = [];
let reachAsked: string[] = [];
let notCopiedManaged: string[] = [];

const CREATED = {
  environment: { ...WEB_ENVIRONMENTS[1]!, id: "00000000-0000-4000-8000-0000000000e9", name: "preview", branch: "feature/x", status: "none", domains: 1, last_deployment_at: null },
  secrets_to_provide: ["DATABASE_URL", "STRIPE_KEY"],
  not_copied_managed: [],
};

const server = setupServer(
  http.get("*/api/me", () => HttpResponse.json({ id: "u1", name: "Alice Martin", email: "alice@example.com", role, csrf_token: "csrf-1" })),
  http.get("*/api/projects", () => HttpResponse.json([])),
  http.get("*/api/projects/:id", () => HttpResponse.json(WEB)),
  http.get("*/api/projects/:id/environments", () => HttpResponse.json(WEB_ENVIRONMENTS)),
  http.get("*/api/projects/:id/overview", () => HttpResponse.json(emptyOverview(WEB_SERVICES[0]!))),
  http.get("*/api/deployments", () => HttpResponse.json([])),
  http.get("*/api/servers", () => HttpResponse.json(SERVERS)),
  http.get("*/api/git/providers/github/branches", () => HttpResponse.json({ branches: ["main", "develop", "release/1.2", "feature/x"], default_branch: "main", truncated: false })),
  http.get("*/api/projects/:id/variables/globals", ({ request }) => {
    const env = new URL(request.url).searchParams.get("env") ?? "production";
    reachAsked.push(env);
    return HttpResponse.json(env === "preview" ? { environment: env, variables: 3, secrets: 2 } : { environment: env, variables: 0, secrets: 0 });
  }),
  http.post("*/api/projects/:id/environments", async ({ request }) => {
    posts.push({ body: await request.json(), csrf: request.headers.get("x-csrf-token") });
    return HttpResponse.json({ ...CREATED, not_copied_managed: notCopiedManaged }, { status: 201 });
  }),
);

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterAll(() => server.close());
beforeEach(() => {
  setCsrfToken("csrf-1");
  role = "owner";
  posts = [];
  reachAsked = [];
  notCopiedManaged = [];
});
afterEach(() => server.resetHandlers());

function mount(url: string) {
  const router = createAppRouter(createMemoryHistory({ initialEntries: [url] }));
  render(<AppProviders router={router} client={createAppQueryClient(router)} />);
  return router;
}

/** Ouvre « Nouvel environnement » depuis le sélecteur de l'en-tête. */
async function openModal() {
  mount(`/projects/${WEB.id}`);
  await screen.findByRole("heading", { name: "ciphera-web" }, { timeout: 5000 });
  const trigger = screen.getByRole("combobox", { name: "Environnement" });
  await waitFor(() => expect(trigger).toBeEnabled());
  fireEvent.keyDown(trigger, { key: "Enter" });
  fireEvent.click(await screen.findByRole("option", { name: /Nouvel environnement/ }));
  return screen.findByRole("dialog", { name: "Nouvel environnement" });
}

const nameField = (dialog: HTMLElement) => within(dialog).getByRole("textbox", { name: "Nom" });

it("refuse le nom production", async () => {
  const dialog = await openModal();
  // Le focus entre dans la fenêtre.
  await waitFor(() => expect(dialog.contains(document.activeElement)).toBe(true));
  fireEvent.change(nameField(dialog), { target: { value: "production" } });
  expect(within(dialog).getByText("« production » est réservé.")).toBeInTheDocument();
  expect(within(dialog).getByRole("button", { name: "Créer l'environnement" })).toBeDisabled();
  // Nom déjà pris, puis nom invalide.
  fireEvent.change(nameField(dialog), { target: { value: "staging" } });
  expect(within(dialog).getByText("Ce nom est déjà pris dans ce projet.")).toBeInTheDocument();
  fireEvent.change(nameField(dialog), { target: { value: "Pré-prod" } });
  expect(within(dialog).getByText(/^Nom invalide/)).toBeInTheDocument();
  expect(within(dialog).getByRole("button", { name: "Créer l'environnement" })).toBeDisabled();
  expect(posts).toHaveLength(0);
});

it("grise un serveur en drainage avec la raison", async () => {
  const dialog = await openModal();
  const field = await within(dialog).findByRole("combobox", { name: "Serveur" });
  // Raisons lisibles sans ouvrir la liste (description du champ).
  const describedBy = field.getAttribute("aria-describedby")!;
  const note = document.getElementById(describedBy)!;
  expect(note).toHaveTextContent("srv-ams-02 : en drainage, ne reçoit plus de nouvel environnement");
  expect(note).toHaveTextContent("srv-iad-01 : hors ligne");
  fireEvent.keyDown(field, { key: "Enter" });
  const draining = await screen.findByRole("option", { name: /srv-ams-02/ });
  expect(draining).toHaveAttribute("aria-disabled", "true");
  expect(draining).toHaveTextContent("En drainage");
  expect(screen.getByRole("option", { name: /srv-iad-01/ })).toHaveAttribute("aria-disabled", "true");
  expect(screen.getByRole("option", { name: /srv-fra-01/ })).not.toHaveAttribute("aria-disabled", "true");
  expect(SERVERS.map((s) => s.id)).toEqual(expect.arrayContaining([DRAINING_ID, OFFLINE_ID]));
});

it("n'affiche la copie des secrets qu'à un admin", async () => {
  role = "developer";
  let dialog = await openModal();
  await within(dialog).findByRole("combobox", { name: "Serveur" });
  expect(within(dialog).queryByRole("switch", { name: "Copier aussi les secrets" })).toBeNull();
  fireEvent.click(within(dialog).getByRole("button", { name: "Annuler" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

  role = "owner";
  cleanup();
  dialog = await openModal();
  const copy = await within(dialog).findByRole("switch", { name: "Copier aussi les secrets" });
  expect(copy).toHaveAttribute("aria-checked", "false");
  expect(within(dialog).queryByText("Les secrets de production seront utilisables par cet environnement.")).toBeNull();
  fireEvent.click(copy);
  expect(within(dialog).getByText("Les secrets de production seront utilisables par cet environnement.")).toBeInTheDocument();
});

it("affiche les secrets à fournir après création", async () => {
  const dialog = await openModal();
  fireEvent.change(nameField(dialog), { target: { value: "preview" } });
  const branch = await within(dialog).findByRole("combobox", { name: "Branche" });
  fireEvent.keyDown(branch, { key: "Enter" });
  // Branches déjà suivies (production, staging, qa) : absentes de la liste.
  expect(screen.queryByRole("option", { name: "develop" })).toBeNull();
  fireEvent.click(await screen.findByRole("option", { name: "feature/x" }));
  const create = within(dialog).getByRole("button", { name: "Créer l'environnement" });
  await waitFor(() => expect(create).toBeEnabled());
  fireEvent.click(create);
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0]).toEqual({ body: { name: "preview", server_id: LOCAL_SERVER_ID, branch: "feature/x", copy_from: "production", copy_secrets: false }, csrf: "csrf-1" });
  const done = await screen.findByRole("region", { name: "Secrets à fournir" });
  expect(within(done).getByText("DATABASE_URL")).toBeInTheDocument();
  expect(within(done).getByText("STRIPE_KEY")).toBeInTheDocument();
  expect(within(done).getByRole("link", { name: /Renseigner les secrets/ })).toHaveAttribute("href", `/projects/${WEB.id}/variables?env=preview`);
});

it("prévient quand des variables globales ciblent déjà le nom saisi", async () => {
  const dialog = await openModal();
  fireEvent.change(nameField(dialog), { target: { value: "preview" } });
  const note = await within(dialog).findByRole("note", {}, { timeout: 3000 });
  expect(note).toHaveTextContent("3 variables globales s'appliquent à l'environnement « preview », dont 2 secrets.");
  // Un nom que rien ne cible : plus d'avertissement ; un nom invalide n'est pas demandé.
  fireEvent.change(nameField(dialog), { target: { value: "demo" } });
  await waitFor(() => expect(reachAsked).toContain("demo"));
  await waitFor(() => expect(within(dialog).queryByText(/variables globales/)).toBeNull());
  fireEvent.change(nameField(dialog), { target: { value: "Pré-prod" } });
  await new Promise((r) => setTimeout(r, 400));
  expect(reachAsked).not.toContain("Pré-prod");
});

it("le nouvel environnement dit que la variable gérée n'est pas copiée", async () => {
  notCopiedManaged = ["DATABASE_URL", "REDIS_URL"];
  const dialog = await openModal();
  fireEvent.change(nameField(dialog), { target: { value: "preview" } });
  const branch = await within(dialog).findByRole("combobox", { name: "Branche" });
  fireEvent.keyDown(branch, { key: "Enter" });
  fireEvent.click(await screen.findByRole("option", { name: "feature/x" }));
  const create = within(dialog).getByRole("button", { name: "Créer l'environnement" });
  await waitFor(() => expect(create).toBeEnabled());
  fireEvent.click(create);
  const managed = await screen.findByRole("region", { name: "Variables fournies par une base" });
  expect(managed).toHaveTextContent("Elles ne sont pas copiées : chaque base ne sert qu'un environnement. Reliez une base à preview pour les obtenir.");
  expect(within(managed).getByText("DATABASE_URL")).toBeInTheDocument();
  expect(within(managed).getByText("REDIS_URL")).toBeInTheDocument();
  expect(within(managed).getByRole("link", { name: /Ouvrir Bases de données/ })).toHaveAttribute("href", "/databases");
});

it("sans variable gérée, rien n'est annoncé", async () => {
  const dialog = await openModal();
  fireEvent.change(nameField(dialog), { target: { value: "preview" } });
  const branch = await within(dialog).findByRole("combobox", { name: "Branche" });
  fireEvent.keyDown(branch, { key: "Enter" });
  fireEvent.click(await screen.findByRole("option", { name: "feature/x" }));
  const create = within(dialog).getByRole("button", { name: "Créer l'environnement" });
  await waitFor(() => expect(create).toBeEnabled());
  fireEvent.click(create);
  await screen.findByRole("region", { name: "Secrets à fournir" });
  expect(screen.queryByRole("region", { name: "Variables fournies par une base" })).toBeNull();
});
