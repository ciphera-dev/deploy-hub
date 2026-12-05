import { createMemoryHistory } from "@tanstack/react-router";
import { render, screen, within } from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, it, vi } from "vitest";

import { fatalError } from "@/app/errors/fatal-error-store";
import { AppProviders, createAppQueryClient } from "@/app/providers";
import { createAppRouter } from "@/app/router";
import { runningUpdate } from "@/features/settings/update/update-store";
import { setCsrfToken } from "@/lib/api/csrf";
import { emptyInstanceOverview } from "@/mocks/fixtures/dashboard";

let role: string;
let version: Record<string, unknown>;
let versionCalls: number;

const server = setupServer(
  http.get("*/api/overview", () => HttpResponse.json(emptyInstanceOverview())),
  http.get("*/api/projects", () => HttpResponse.json([])),
  http.get("*/api/deployments", () => HttpResponse.json([])),
  http.get("*/api/me", () => HttpResponse.json({ id: "u1", name: "Alice Martin", email: "alice@example.com", role, csrf_token: "csrf-1" })),
  http.get("*/api/system/version", () => {
    versionCalls++;
    return HttpResponse.json(version);
  }),
);

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterAll(() => server.close());
beforeEach(() => {
  role = "admin";
  version = { current: "v0.1.0", latest: "v0.2.0" };
  versionCalls = 0;
  setCsrfToken(null);
});
afterEach(() => {
  server.resetHandlers();
  runningUpdate.stop();
  fatalError.clear();
  // @ts-expect-error retour a l'absence de matchMedia (jsdom)
  delete window.matchMedia;
});

/** matchMedia : seules les requetes max-width <= largeur simulee correspondent. */
function setViewport(width: number) {
  window.matchMedia = ((query: string) => {
    const max = /max-width:\s*([\d.]+)px/.exec(query);
    return { matches: max ? width <= Number(max[1]) : false, media: query, addEventListener: () => undefined, removeEventListener: () => undefined } as unknown as MediaQueryList;
  }) as typeof window.matchMedia;
}

function mount() {
  const router = createAppRouter(createMemoryHistory({ initialEntries: ["/"] }));
  const client = createAppQueryClient(router);
  render(<AppProviders router={router} client={client} />);
}

const navigation = () => screen.findByRole("navigation", { name: "Navigation principale" });
const BADGE = "Mise à jour vers v0.2.0 disponible";

it("version plus recente : pastille vers Parametres › General", async () => {
  mount();
  const link = await within(await navigation()).findByRole("link", { name: BADGE });
  expect(link).toHaveAttribute("href", "/settings/general");
  expect(link).toHaveTextContent("v0.2.0");
});

it("deja a jour : aucune pastille", async () => {
  version = { current: "v0.2.0", latest: "v0.2.0" };
  mount();
  const nav = await navigation();
  await vi.waitFor(() => expect(versionCalls).toBeGreaterThan(0));
  await new Promise((r) => setTimeout(r, 50));
  expect(within(nav).queryByRole("link", { name: /Mise à jour/ })).toBeNull();
});

it("verification coupee : aucune pastille", async () => {
  version = { current: "v0.1.0", update_check_off: true };
  mount();
  const nav = await navigation();
  await vi.waitFor(() => expect(versionCalls).toBeGreaterThan(0));
  await new Promise((r) => setTimeout(r, 50));
  expect(within(nav).queryByRole("link", { name: /Mise à jour/ })).toBeNull();
});

it.each(["developer", "ops", "viewer"])("role %s : ni requete ni pastille", async (r) => {
  role = r;
  mount();
  const nav = await navigation();
  await new Promise((resolve) => setTimeout(resolve, 50));
  expect(versionCalls).toBe(0);
  expect(within(nav).queryByRole("link", { name: /Mise à jour/ })).toBeNull();
});

it("mobile : pastille sur « Plus », annoncee aux lecteurs d'ecran", async () => {
  setViewport(390);
  mount();
  const nav = await navigation();
  const more = await within(nav).findByRole("button", { name: /^Plus, mise à jour vers v0\.2\.0 disponible$/ });
  expect(more.querySelector(".app-tabbar__dot")).not.toBeNull();
});

it("mobile, deja a jour : pas de pastille sur « Plus »", async () => {
  setViewport(390);
  version = { current: "v0.2.0", latest: "v0.2.0" };
  mount();
  const nav = await navigation();
  await vi.waitFor(() => expect(versionCalls).toBeGreaterThan(0));
  await new Promise((r) => setTimeout(r, 50));
  expect(within(nav).getByRole("button", { name: "Plus" }).querySelector(".app-tabbar__dot")).toBeNull();
});

it("rechargement pendant une mise a jour : l'attente reprend au-dessus du shell inerte", async () => {
  version = { current: "v0.1.0", latest: "v0.2.0", update_status: { version: "v0.2.0", from: "v0.1.0", requested_at: 1, state: "backing_up", at: 1 } };
  mount();
  const overlay = await screen.findByRole("dialog", { name: "Mise à jour vers v0.2.0" });
  expect(within(overlay).getByRole("status")).toHaveTextContent("Sauvegarde de la base…");
  expect(document.querySelector(".app-shell")).toHaveAttribute("inert");
  // Ecran d'erreur plein page suspendu pendant l'attente (coupures attendues).
  expect(fatalError.get()).toBeNull();
});

it("avancement final au chargement : pas d'attente", async () => {
  version = { current: "v0.2.0", latest: "v0.2.0", update_status: { version: "v0.2.0", from: "v0.1.0", requested_at: 1, state: "done", at: 1 } };
  mount();
  await navigation();
  await vi.waitFor(() => expect(versionCalls).toBeGreaterThan(0));
  await new Promise((r) => setTimeout(r, 50));
  expect(screen.queryByRole("dialog", { name: /Mise à jour vers/ })).toBeNull();
  expect(document.querySelector(".app-shell")).not.toHaveAttribute("inert");
});
