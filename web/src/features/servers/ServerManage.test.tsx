import { createMemoryHistory } from "@tanstack/react-router";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, it } from "vitest";

import { AppProviders, createAppQueryClient } from "@/app/providers";
import { createAppRouter } from "@/app/router";
import { setCsrfToken } from "@/lib/api/csrf";
import { serverMetrics } from "@/mocks/fixtures/monitoring";
import { DRAINING_ID, LOCAL_SERVER_ID, NODE_ID, OFFLINE_ID, SERVERS, serverOperation, serverOperations, SSH_KEYS } from "@/mocks/fixtures/servers";

import type { ServerOperation } from "./api";

const owner = { id: "u1", name: "Alice Martin", email: "alice@example.com", role: "owner", csrf_token: "csrf-1" };
let me: Record<string, unknown> = owner;
const PASSWORD = "mot-de-passe";
// Mot de passe root factice, assemblé à l'exécution.
const ROOT_PASSWORD = ["Rt", "9x-factice", "-kQ2"].join("");
const NEW_OP = "00000000-0000-4000-8000-00000000e001";

let ops: ServerOperation[] = [];
let posted: Record<string, unknown>[] = [];
let opReads = 0;
let opReply: (id: string) => ServerOperation = () => serverOperation(NODE_ID, { id: NEW_OP, kind: "reboot", status: "sent" });

const server = setupServer(
  http.get("*/api/me", () => HttpResponse.json(me)),
  http.get("*/api/projects", () => HttpResponse.json([])),
  http.get("*/api/servers", () => HttpResponse.json(SERVERS)),
  http.get("*/api/servers/:id", ({ params }) => {
    const found = SERVERS.find((s) => s.id === params.id);
    return found ? HttpResponse.json(found) : HttpResponse.json({ error: { code: "not_found", message: "Serveur introuvable." } }, { status: 404 });
  }),
  http.get("*/api/servers/:id/ops", () => HttpResponse.json(ops)),
  http.post("*/api/servers/:id/ops", async ({ request, params }) => {
    const body = (await request.json()) as Record<string, unknown>;
    posted.push(body);
    ops = [serverOperation(String(params.id), { id: NEW_OP, kind: body.kind as ServerOperation["kind"], status: "sent" }), ...ops];
    return HttpResponse.json({ op_id: NEW_OP }, { status: 202 });
  }),
  http.get("*/api/servers/:id/ops/:opId", ({ params }) => {
    opReads += 1;
    return HttpResponse.json(opReply(String(params.opId)));
  }),
  http.get("*/api/metrics", ({ request }) => HttpResponse.json(serverMetrics("24h", new URL(request.url).searchParams.get("server") ?? undefined))),
  http.get("*/api/ssh-keys", () => HttpResponse.json(SSH_KEYS)),
);

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterAll(() => server.close());
beforeEach(() => {
  setCsrfToken("csrf-1");
  me = owner;
  ops = [];
  posted = [];
  opReads = 0;
  opReply = () => serverOperation(NODE_ID, { id: NEW_OP, kind: "reboot", status: "sent" });
  localStorage.clear();
  sessionStorage.clear();
});
afterEach(() => server.resetHandlers());

function mount(id = NODE_ID) {
  const router = createAppRouter(createMemoryHistory({ initialEntries: [`/servers/${id}`] }));
  const client = createAppQueryClient(router);
  render(<AppProviders router={router} client={client} />);
  return { router, client };
}

const actions = async () => screen.findByRole("region", { name: "Actions sur le serveur" });

it("redémarrer demande le mot de passe puis affiche l'action en cours", async () => {
  const { client } = mount();
  fireEvent.click(within(await actions()).getByRole("button", { name: /^Redémarrer/ }));
  const dialog = await screen.findByRole("dialog", { name: "Redémarrer le serveur ?" });
  const field = within(dialog).getByLabelText("Votre mot de passe");
  await waitFor(() => expect(field).toHaveFocus());
  fireEvent.change(field, { target: { value: PASSWORD } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Redémarrer" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(posted).toEqual([{ kind: "reboot", password: PASSWORD }]);
  const live = await screen.findByTestId("server-op-live");
  await waitFor(() => expect(live).toHaveTextContent("Redémarrage en cours"));
  expect(live).toHaveAttribute("aria-live", "polite");
  // Une seule action à la fois : les boutons attendent son issue.
  expect(within(await actions()).getByRole("button", { name: /^Redémarrer/ })).toBeDisabled();
  // Le mot de passe n'entre dans aucun cache.
  expect(client.getMutationCache().getAll()).toEqual([]);
  expect(JSON.stringify(client.getQueryCache().getAll().map((q) => q.state.data))).not.toContain(PASSWORD);
});

it("une action sans réponse est affichée comme telle", async () => {
  ops = serverOperations(NODE_ID);
  mount();
  const history = await screen.findByRole("region", { name: "Historique des actions" });
  const items = await within(history).findAllByRole("listitem");
  const [renew, update, reboot] = items;
  expect(reboot).toHaveTextContent("Redémarrage");
  expect(reboot).toHaveTextContent("sans réponse");
  expect(reboot).not.toHaveTextContent("rapporté par le serveur");
  expect(update).toHaveTextContent("refusé par la politique du serveur");
  expect(update).toHaveTextContent("rapporté par le serveur");
  // Motif du serveur : texte isolé.
  expect(within(update!).getByText("Mises à jour du système désactivées sur ce nœud.").tagName).toBe("BDI");
  // Certificat : demande de renouvellement, pas une installation confirmée.
  expect(renew).toHaveTextContent("renouvellement demandé");
  expect(history).not.toHaveTextContent(/certificat installé/i);
});

it("le mot de passe root n'est affiché qu'une fois", async () => {
  let delivered = false;
  opReply = () => {
    const op = serverOperation(NODE_ID, { id: NEW_OP, kind: "reset_root_password", status: "done", detail: "Nouveau mot de passe root rendu par le serveur." });
    // Le serveur ne le rend qu'à la première lecture.
    if (!delivered) {
      delivered = true;
      return { ...op, root_password: ROOT_PASSWORD };
    }
    return op;
  };
  const { client, router } = mount();
  fireEvent.click(within(await actions()).getByRole("button", { name: /^Réinitialiser le mot de passe root/ }));
  const dialog = await screen.findByRole("dialog", { name: "Réinitialiser le mot de passe root ?" });
  fireEvent.change(within(dialog).getByLabelText("Votre mot de passe"), { target: { value: PASSWORD } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Réinitialiser" }));
  const shown = await screen.findByRole("dialog", { name: "Nouveau mot de passe root" });
  expect(await within(shown).findByText(ROOT_PASSWORD)).toBeInTheDocument();
  expect(within(shown).getByRole("button", { name: "Copier le mot de passe" })).toBeInTheDocument();
  expect(shown).toHaveTextContent(/affiché une seule fois/);
  expect(posted).toEqual([{ kind: "reset_root_password", password: PASSWORD }]);

  // Ni cache, ni stockage, ni URL.
  const cached = JSON.stringify(client.getQueryCache().getAll().map((q) => [q.queryKey, q.state.data]));
  expect(cached).not.toContain(ROOT_PASSWORD);
  expect(client.getMutationCache().getAll()).toEqual([]);
  expect([...Object.values({ ...localStorage }), ...Object.values({ ...sessionStorage })].join("\n")).not.toContain(ROOT_PASSWORD);
  expect(router.state.location.href).not.toContain(ROOT_PASSWORD);

  // Fermé : effacé ; plus jamais relu ni affiché.
  fireEvent.click(within(shown).getByRole("button", { name: "J'ai noté le mot de passe" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(screen.queryByText(ROOT_PASSWORD)).toBeNull();
  const reads = opReads;
  await new Promise((r) => setTimeout(r, 300));
  expect(opReads).toBe(reads);
  expect(document.body.textContent).not.toContain(ROOT_PASSWORD);
});

it("révoquer est réservé au propriétaire", async () => {
  me = { ...owner, role: "admin" };
  mount();
  const panel = await actions();
  expect(within(panel).getByRole("button", { name: /^Redémarrer/ })).toBeInTheDocument();
  expect(within(panel).getByRole("button", { name: /^Mettre en drainage/ })).toBeInTheDocument();
  expect(within(panel).queryByRole("button", { name: /Révoquer/ })).toBeNull();
  expect(within(panel).queryByRole("button", { name: /mot de passe root/ })).toBeNull();
});

it("révoquer : bouton du propriétaire, confirmé par mot de passe", async () => {
  let revoked: unknown = null;
  server.use(
    http.delete("*/api/servers/:id", async ({ request }) => {
      revoked = await request.json();
      return new HttpResponse(null, { status: 204 });
    }),
  );
  const { router } = mount(DRAINING_ID);
  fireEvent.click(within(await actions()).getByRole("button", { name: /^Révoquer le serveur/ }));
  const dialog = await screen.findByRole("dialog", { name: "Révoquer srv-ams-02 ?" });
  fireEvent.change(within(dialog).getByLabelText("Votre mot de passe"), { target: { value: PASSWORD } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Révoquer" }));
  await waitFor(() => expect(router.state.location.pathname).toBe("/servers"));
  expect(revoked).toEqual({ password: PASSWORD });
});

it("le serveur local n'a ni révocation ni mot de passe root", async () => {
  mount(LOCAL_SERVER_ID);
  expect(await screen.findByText(/fait tourner le panneau/)).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: /Révoquer/ })).toBeNull();
  expect(screen.queryByRole("button", { name: /mot de passe root/ })).toBeNull();
  expect(screen.queryByRole("button", { name: /drainage/ })).toBeNull();
  expect(screen.queryByRole("button", { name: /^Redémarrer/ })).toBeNull();
});

it("données déclarées par l'agent : isolées et signalées", async () => {
  mount();
  const info = await screen.findByRole("region", { name: "Informations du serveur" });
  expect(within(info).getByText("Ubuntu 24.04.3 LTS").tagName).toBe("BDI");
  expect(within(info).getByText("fra-01.example.net").tagName).toBe("BDI");
  expect(within(info).getAllByText(/déclaré par l'agent/).length).toBeGreaterThan(0);
  expect(screen.getByRole("heading", { name: "srv-fra-01" })).toBeInTheDocument();
});

it("serveur hors ligne : actions indisponibles, expliquées", async () => {
  mount(OFFLINE_ID);
  const panel = await actions();
  expect(within(panel).getByText(/agent de ce serveur n'est pas connecté/)).toBeInTheDocument();
  expect(within(panel).getByRole("button", { name: /^Redémarrer/ })).toBeDisabled();
});
