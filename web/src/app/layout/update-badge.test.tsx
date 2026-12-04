import { createMemoryHistory } from "@tanstack/react-router";
import { render, screen, within } from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, it, vi } from "vitest";

import { AppProviders, createAppQueryClient } from "@/app/providers";
import { createAppRouter } from "@/app/router";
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
afterEach(() => server.resetHandlers());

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

it("non administrateur : ni requete ni pastille", async () => {
  role = "developer";
  mount();
  const nav = await navigation();
  await new Promise((r) => setTimeout(r, 50));
  expect(versionCalls).toBe(0);
  expect(within(nav).queryByRole("link", { name: /Mise à jour/ })).toBeNull();
});
