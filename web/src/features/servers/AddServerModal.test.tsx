import { createMemoryHistory } from "@tanstack/react-router";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, it } from "vitest";

import { AppProviders, createAppQueryClient } from "@/app/providers";
import { createAppRouter } from "@/app/router";
import { setCsrfToken } from "@/lib/api/csrf";
import { createdJoinToken, joinTokenStatus, JOIN_TOKEN_ID, LINK_NOT_REACHABLE, NODE_ID, SERVERS } from "@/mocks/fixtures/servers";

const ME = { id: "u1", name: "Alice Martin", email: "alice@example.com", role: "owner", csrf_token: "csrf-1" };
const SECOND_ID = "00000000-0000-4000-8000-00000000b002";

let created: { name: string; password: string }[] = [];
let statuses: string[] = [];
let createReply: () => Response = () => HttpResponse.json(createdJoinToken(), { status: 201 });

const server = setupServer(
  http.get("*/api/me", () => HttpResponse.json(ME)),
  http.get("*/api/projects", () => HttpResponse.json([])),
  http.get("*/api/servers", () => HttpResponse.json(SERVERS)),
  http.post("*/api/servers/join-tokens", async ({ request }) => {
    created.push((await request.json()) as { name: string; password: string });
    return createReply();
  }),
  http.get("*/api/servers/join-tokens/:id", () => {
    const next = statuses.length > 1 ? statuses.shift()! : (statuses[0] ?? "pending");
    return HttpResponse.json(joinTokenStatus(next as "pending", createdJoinToken().expires_at));
  }),
);

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterAll(() => server.close());
beforeEach(() => {
  setCsrfToken("csrf-1");
  created = [];
  statuses = ["pending"];
  createReply = () => HttpResponse.json(createdJoinToken(), { status: 201 });
  localStorage.clear();
  sessionStorage.clear();
});
afterEach(() => server.resetHandlers());

function mount(url = "/servers") {
  const router = createAppRouter(createMemoryHistory({ initialEntries: [url] }));
  render(<AppProviders router={router} client={createAppQueryClient(router)} />);
  return router;
}

/** Ouvre la fenêtre, donne le nom, puis confirme avec le mot de passe. */
async function addServer(name = "srv-fra-02") {
  fireEvent.click(await screen.findByRole("button", { name: "Ajouter un serveur" }));
  const dialog = await screen.findByRole("dialog", { name: "Ajouter un serveur" });
  fireEvent.change(within(dialog).getByRole("textbox", { name: "Nom du serveur" }), { target: { value: name } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Continuer" }));
  const password = await within(dialog).findByLabelText("Votre mot de passe");
  fireEvent.change(password, { target: { value: "mot-de-passe" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Créer la commande" }));
  return dialog;
}

const COMMAND = createdJoinToken().command;

it("affiche la commande une fois le mot de passe confirmé", async () => {
  const router = mount();
  const dialog = await addServer();
  expect(await within(dialog).findByText(COMMAND)).toBeInTheDocument();
  expect(created).toEqual([{ name: "srv-fra-02", password: "mot-de-passe" }]);
  expect(within(dialog).getByRole("timer")).toHaveTextContent(/expire dans (59|60):\d\d/);
  expect(within(dialog).getByRole("status")).toHaveTextContent("En attente du serveur");
  expect(within(dialog).getByRole("button", { name: "Copier" })).toBeInTheDocument();

  // La commande contient le jeton : ni stockage du navigateur ni URL.
  const stored = [...Object.values({ ...localStorage }), ...Object.values({ ...sessionStorage })].join("\n");
  expect(stored).not.toContain("cj1_");
  expect(router.state.location.href).not.toContain("cj1_");

  // Fenêtre fermée puis rouverte : la commande n'est plus là.
  fireEvent.click(within(dialog).getByRole("button", { name: "Fermer" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  fireEvent.click(screen.getByRole("button", { name: "Ajouter un serveur" }));
  const again = await screen.findByRole("dialog", { name: "Ajouter un serveur" });
  expect(within(again).queryByText(COMMAND)).toBeNull();
  expect(within(again).getByRole("textbox", { name: "Nom du serveur" })).toHaveValue("");
});

it("passe à « serveur ajouté » quand le statut devient ready", async () => {
  // Sondage toutes les 2 s : en attente, puis le serveur s'enrôle.
  statuses = ["pending", "ready"];
  mount();
  const dialog = await addServer();
  expect(await within(dialog).findByText(COMMAND)).toBeInTheDocument();
  const status = within(dialog).getByRole("status");
  await waitFor(() => expect(status).toHaveTextContent("Serveur ajouté"), { timeout: 6000 });
  const link = within(dialog).getByRole("link", { name: /Voir le serveur/ });
  expect(link).toHaveAttribute("href", `/servers/${NODE_ID}`);
  // Le serveur est enrôlé : la commande (et son jeton) n'est plus affichée.
  expect(within(dialog).queryByText(COMMAND)).toBeNull();
});

it("propose un nouveau jeton après expiration", async () => {
  statuses = ["expired"];
  mount();
  const dialog = await addServer();
  await waitFor(() => expect(within(dialog).getByRole("status")).toHaveTextContent("Jeton expiré"));
  expect(within(dialog).queryByText(COMMAND)).toBeNull();

  statuses = ["pending"];
  createReply = () => HttpResponse.json({ ...createdJoinToken(Date.now(), SECOND_ID), command: "commande-du-second-jeton" }, { status: 201 });
  fireEvent.click(within(dialog).getByRole("button", { name: "Créer un nouveau jeton" }));
  // Nouvelle confirmation par mot de passe, même nom.
  fireEvent.change(await within(dialog).findByLabelText("Votre mot de passe"), { target: { value: "mot-de-passe" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Créer la commande" }));
  expect(await within(dialog).findByText("commande-du-second-jeton")).toBeInTheDocument();
  expect(created.map((c) => c.name)).toEqual(["srv-fra-02", "srv-fra-02"]);
  expect(JOIN_TOKEN_ID).not.toBe(SECOND_ID);
});

it("explique le lien fermé", async () => {
  createReply = () => HttpResponse.json(LINK_NOT_REACHABLE, { status: 409 });
  mount();
  const dialog = await addServer();
  const alert = await within(dialog).findByRole("alert");
  expect(alert).toHaveTextContent("CIPHERA_AGENT_LINK_BIND");
  expect(alert).toHaveTextContent("docs/operations/serveurs.md");
  expect(within(dialog).queryByText(/curl/)).toBeNull();
});
