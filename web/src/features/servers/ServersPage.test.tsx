import { createMemoryHistory } from "@tanstack/react-router";
import { render, screen, within } from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, it } from "vitest";

import { AppProviders, createAppQueryClient } from "@/app/providers";
import { createAppRouter } from "@/app/router";
import { setCsrfToken } from "@/lib/api/csrf";
import { DRAINING_ID, LOCAL_SERVER_ID, NODE_ID, OFFLINE_ID, SERVERS } from "@/mocks/fixtures/servers";

const owner = { id: "u1", name: "Alice Martin", email: "alice@example.com", role: "owner", csrf_token: "csrf-1" };
let me: Record<string, unknown> = owner;

const server = setupServer(
  http.get("*/api/me", () => HttpResponse.json(me)),
  http.get("*/api/projects", () => HttpResponse.json([])),
  http.get("*/api/servers", () => HttpResponse.json(SERVERS)),
);

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterAll(() => server.close());
beforeEach(() => {
  setCsrfToken("csrf-1");
  me = owner;
});
afterEach(() => server.resetHandlers());

function mount(url = "/servers") {
  const router = createAppRouter(createMemoryHistory({ initialEntries: [url] }));
  render(<AppProviders router={router} client={createAppQueryClient(router)} />);
  return router;
}

const row = async (id: string) => screen.findByTestId(`server-${id}`);

it("affiche les serveurs et leur état", async () => {
  mount();
  const local = await row(LOCAL_SERVER_ID);
  // Nom du panneau (servers.name), adresse de boucle locale affichée « local ».
  expect(within(local).getByText("local", { selector: ".srv-name" })).toBeInTheDocument();
  expect(within(local).getByText("En ligne")).toBeInTheDocument();
  expect(within(local).queryByText("127.0.0.1")).toBeNull();

  const node = await row(NODE_ID);
  expect(within(node).getByText("srv-fra-01", { selector: ".srv-name" })).toBeInTheDocument();
  expect(within(node).getByText("203.0.113.24")).toBeInTheDocument();
  expect(within(node).getByText("agent à mettre à jour")).toBeInTheDocument();
  // Champs déclarés par l'agent : texte isolé dans <bdi>, avec leur libellé.
  const os = within(node).getByText("Ubuntu 24.04.3 LTS");
  expect(os.tagName).toBe("BDI");
  expect(within(node).getByText("0.1.4").tagName).toBe("BDI");
  expect(within(node).getAllByText(/déclaré par l'agent/).length).toBeGreaterThan(0);

  const offline = await row(OFFLINE_ID);
  expect(within(offline).getByText("Hors ligne")).toBeInTheDocument();
  // Informations jamais déclarées (null) : « — ».
  expect(within(offline).getAllByText("—").length).toBeGreaterThanOrEqual(2);
  expect(within(offline).queryByText("agent à mettre à jour")).toBeNull();

  expect(within(await row(DRAINING_ID)).getByText("En drainage")).toBeInTheDocument();

  // Révocation et drainage : pas sur cette page (et jamais pour le serveur local).
  expect(screen.queryByRole("button", { name: /Révoquer|Drainer|drainage/i })).toBeNull();
  expect(screen.getByRole("button", { name: "Ajouter un serveur" })).toBeInTheDocument();
});

it("masque « Ajouter un serveur » pour un admin", async () => {
  me = { ...owner, role: "admin" };
  mount();
  await row(NODE_ID);
  expect(screen.queryByRole("button", { name: "Ajouter un serveur" })).toBeNull();
});

it("valeurs hostiles déclarées par l'agent : rendues comme texte isolé", async () => {
  const hostile = {
    ...SERVERS[1]!,
    hostname: "<img src=x onerror=alert(1)>",
    os: "Ubuntu \u202Excod.exe",
    kernel: "<script>alert(1)</script>",
    agent_version: "local",
  };
  server.use(http.get("*/api/servers", () => HttpResponse.json([hostile])));
  mount();
  const node = await row(NODE_ID);
  expect(within(node).getByText("<img src=x onerror=alert(1)>").tagName).toBe("BDI");
  expect(within(node).getByText("Ubuntu \u202Excod.exe").tagName).toBe("BDI");
  expect(within(node).getByText("<script>alert(1)</script>").tagName).toBe("BDI");
  expect(document.querySelector("img[src='x'], script:not([src])[data-hostile], [onerror]")).toBeNull();
  expect(node.querySelector("script")).toBeNull();
  // Le nom affiché reste celui du panneau, jamais une valeur de l'agent ; la mention est visible.
  expect(within(node).getByText("srv-fra-01", { selector: ".srv-name" })).toBeInTheDocument();
  expect(within(node).getByText(/hôte déclaré par l'agent/)).toBeVisible();
});
