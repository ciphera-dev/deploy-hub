import { createMemoryHistory } from "@tanstack/react-router";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, it, vi } from "vitest";

import { AppProviders, createAppQueryClient } from "@/app/providers";
import { createAppRouter } from "@/app/router";
import { setCsrfToken } from "@/lib/api/csrf";
import { WEB_DOMAINS } from "@/mocks/fixtures/domains";
import { STAGING_DOMAINS, WEB_ENVIRONMENTS, webProjectWithEnvironments } from "@/mocks/fixtures/environments";
import { emptyOverview, WEB_SERVICES } from "@/mocks/fixtures/overview";
import { SERVERS } from "@/mocks/fixtures/servers";

const WEB = webProjectWithEnvironments();
const STAGING_SERVICE = WEB.services.find((s) => s.environment === "staging")!;
let role = "owner";
/** Paramètre d'environnement de chaque lecture, par route (`overview`, `services`, `domains`, `deployments`). */
let seen: Record<string, (string | null)[]> = {};

const note = (route: string, value: string | null) => (seen[route] ??= []).push(value);

const stagingService = { ...STAGING_SERVICE, state: "running" as const, deployment_id: null, deployment_number: 12, replicas: { running: 1, desired: 1 }, run_as: null, read_only_rootfs: false, runs_as_root: false };

const server = setupServer(
  http.get("*/api/me", () => HttpResponse.json({ id: "u1", name: "Alice Martin", email: "alice@example.com", role, csrf_token: "csrf-1" })),
  http.get("*/api/projects", () => HttpResponse.json([])),
  http.get("*/api/projects/:id", () => HttpResponse.json(WEB)),
  http.get("*/api/projects/:id/environments", () => HttpResponse.json(WEB_ENVIRONMENTS)),
  http.get("*/api/servers", () => HttpResponse.json(SERVERS)),
  http.get("*/api/deployments", ({ request }) => {
    note("deployments", new URL(request.url).searchParams.get("environment"));
    return HttpResponse.json([]);
  }),
  http.get("*/api/projects/:id/overview", ({ request }) => {
    const env = new URL(request.url).searchParams.get("env");
    note("overview", env);
    return HttpResponse.json(env === "staging" ? { ...emptyOverview(stagingService), status: "running" } : { ...emptyOverview(WEB_SERVICES[0]!), status: "running" });
  }),
  http.get("*/api/projects/:id/services", ({ request }) => {
    const env = new URL(request.url).searchParams.get("env");
    note("services", env);
    return HttpResponse.json(env === "staging" ? [stagingService] : WEB_SERVICES);
  }),
  http.get("*/api/domains", ({ request }) => {
    const env = new URL(request.url).searchParams.get("environment");
    note("domains", env);
    return HttpResponse.json(env === "staging" ? STAGING_DOMAINS : WEB_DOMAINS);
  }),
);

/** WebSocket des journaux : seule l'URL (service suivi) compte ici. */
class FakeSocket extends EventTarget {
  static urls: string[] = [];
  constructor(readonly url: string) {
    super();
    FakeSocket.urls.push(url);
  }
  close() {}
}

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterAll(() => server.close());
beforeEach(() => {
  setCsrfToken("csrf-1");
  role = "owner";
  seen = {};
  FakeSocket.urls = [];
  vi.stubGlobal("WebSocket", FakeSocket);
});
afterEach(() => {
  server.resetHandlers();
  vi.unstubAllGlobals();
});

function mount(url: string) {
  const router = createAppRouter(createMemoryHistory({ initialEntries: [url] }));
  render(<AppProviders router={router} client={createAppQueryClient(router)} />);
  return router;
}

const selector = () => screen.getByRole("combobox", { name: "Environnement" });

async function openSelector() {
  await screen.findByRole("heading", { name: "ciphera-web" }, { timeout: 5000 });
  // Liste des environnements chargée : le serveur de production est connu.
  await waitFor(() => expect(selector()).toBeEnabled());
  fireEvent.keyDown(selector(), { key: "Enter" });
  return screen.findByRole("listbox");
}

it("liste les environnements et leur serveur", async () => {
  mount(`/projects/${WEB.id}`);
  const list = await openSelector();
  await waitFor(() => expect(within(list).getByRole("option", { name: /^staging/ })).toHaveTextContent("srv-fra-01"));
  expect(within(list).getByRole("option", { name: /^production/ })).toHaveTextContent("local");
  // Serveur en drainage : pastille lisible dans l'option.
  expect(within(list).getByRole("option", { name: /^qa/ })).toHaveTextContent(/srv-ams-02.*Drainage/);
});

it("garde l'environnement choisi dans l'URL", async () => {
  const router = mount(`/projects/${WEB.id}`);
  const list = await openSelector();
  fireEvent.click(within(list).getByRole("option", { name: /^staging/ }));
  await waitFor(() => expect(router.state.location.search).toMatchObject({ env: "staging" }));
  expect(selector()).toHaveTextContent("staging");
  // L'aperçu est relu pour staging ; un onglet garde le choix.
  await waitFor(() => expect(seen.overview).toContain("staging"));
  const nav = screen.getByRole("navigation", { name: "Onglets du projet" });
  expect(within(nav).getByRole("link", { name: "Domaines" }).getAttribute("href")).toBe(`/projects/${WEB.id}/domains?env=staging`);
  // Rechargement : l'URL suffit.
  cleanup();
  const reloaded = mount(`/projects/${WEB.id}/deployments?env=staging`);
  await waitFor(() => expect(seen.deployments).toContain("staging"));
  expect(reloaded.state.location.search).toMatchObject({ env: "staging" });
});

it("masque « Nouvel environnement » pour un lecteur", async () => {
  role = "viewer";
  mount(`/projects/${WEB.id}`);
  const list = await openSelector();
  await within(list).findByRole("option", { name: /^staging/ });
  expect(within(list).queryByRole("option", { name: /Nouvel environnement/ })).toBeNull();
  cleanup();
  // Un développeur (Projects:Write) le voit.
  role = "developer";
  mount(`/projects/${WEB.id}`);
  const again = await openSelector();
  expect(await within(again).findByRole("option", { name: /Nouvel environnement/ })).toBeInTheDocument();
});

it("l'onglet Domaines montre l'IP du serveur de l'environnement", async () => {
  mount(`/projects/${WEB.id}/domains?env=staging`);
  expect(await screen.findByText(/203\.0\.113\.24/)).toBeInTheDocument();
  expect(seen.domains).toEqual(expect.arrayContaining(["staging"]));
  expect(seen.domains).not.toContain(null);
});

it("l'onglet Services suit l'environnement choisi, compteur compris", async () => {
  mount(`/projects/${WEB.id}/services?env=staging`);
  await screen.findByRole("heading", { name: "ciphera-web" }, { timeout: 5000 });
  await waitFor(() => expect(seen.services).toContain("staging"));
  expect(seen.services).not.toContain(null);
  const nav = screen.getByRole("navigation", { name: "Onglets du projet" });
  // Deux services en staging (quatre dans le projet, tous environnements).
  expect(within(nav).getByRole("link", { name: "Services, 2" })).toBeInTheDocument();
});

it("l'onglet Journaux suit l'environnement choisi", async () => {
  mount(`/projects/${WEB.id}/logs?env=staging`);
  await screen.findByRole("heading", { name: "ciphera-web" }, { timeout: 5000 });
  await waitFor(() => expect(seen.services).toContain("staging"));
  await waitFor(() => expect(FakeSocket.urls.some((u) => new URL(u).searchParams.get("service") === STAGING_SERVICE.id)).toBe(true));
  expect(FakeSocket.urls.some((u) => new URL(u).searchParams.get("service") === WEB_SERVICES[0]!.id)).toBe(false);
});
