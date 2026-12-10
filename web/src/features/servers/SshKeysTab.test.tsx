import { createMemoryHistory } from "@tanstack/react-router";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, it, vi } from "vitest";

import { AppProviders, createAppQueryClient } from "@/app/providers";
import { createAppRouter } from "@/app/router";
import { setCsrfToken } from "@/lib/api/csrf";
import { serverMetrics } from "@/mocks/fixtures/monitoring";
import { DRAINING_ID, KEY_CI_ID, KEY_LAPTOP_ID, NODE_ID, OFFLINE_ID, SERVERS, SSH_KEYS } from "@/mocks/fixtures/servers";

const owner = { id: "u1", name: "Alice Martin", email: "alice@example.com", role: "owner", csrf_token: "csrf-1" };
let me: Record<string, unknown> = owner;
const PASSWORD = "mot-de-passe";
const PEM_LABEL = ["PRIV", "ATE KEY"].join("");

/** Corps de toutes les requêtes émises par la page. */
let bodies: string[] = [];
let added: { name: string; public_key: string }[] = [];
let assigned: unknown[] = [];
let deleted: unknown[] = [];

const server = setupServer(
  http.get("*/api/me", () => HttpResponse.json(me)),
  http.get("*/api/projects", () => HttpResponse.json([])),
  http.get("*/api/servers", () => HttpResponse.json(SERVERS)),
  http.get("*/api/servers/:id", ({ params }) => HttpResponse.json(SERVERS.find((s) => s.id === params.id))),
  http.get("*/api/servers/:id/ops", () => HttpResponse.json([])),
  http.get("*/api/metrics", ({ request }) => HttpResponse.json(serverMetrics("24h", new URL(request.url).searchParams.get("server") ?? undefined))),
  http.get("*/api/ssh-keys", () => HttpResponse.json(SSH_KEYS)),
  http.post("*/api/ssh-keys", async ({ request }) => {
    const body = (await request.json()) as { name: string; public_key: string };
    added.push(body);
    return HttpResponse.json({ ...SSH_KEYS[0]!, id: "00000000-0000-4000-8000-00000000c009", name: body.name, public_key: body.public_key, server_ids: [] }, { status: 201 });
  }),
  http.delete("*/api/ssh-keys/:id", async ({ request }) => {
    deleted.push(await request.json());
    return HttpResponse.json({ resync_server_ids: [NODE_ID, DRAINING_ID] });
  }),
  http.put("*/api/servers/:id/ssh-keys", async ({ request }) => {
    assigned.push(await request.json());
    return HttpResponse.json({ op_id: "00000000-0000-4000-8000-00000000e002" }, { status: 202 });
  }),
);

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
  server.events.on("request:start", ({ request }) => {
    void request
      .clone()
      .text()
      .then((t) => bodies.push(`${request.method} ${request.url}\n${t}`));
  });
});
afterAll(() => server.close());
beforeEach(() => {
  setCsrfToken("csrf-1");
  me = owner;
  bodies = [];
  added = [];
  assigned = [];
  deleted = [];
  localStorage.clear();
  sessionStorage.clear();
});
afterEach(() => {
  server.resetHandlers();
  vi.restoreAllMocks();
});

function mount(url = "/servers") {
  const router = createAppRouter(createMemoryHistory({ initialEntries: [url] }));
  const client = createAppQueryClient(router);
  render(<AppProviders router={router} client={client} />);
  return { router, client };
}

async function keysTab() {
  fireEvent.click(await screen.findByRole("tab", { name: /^Clés SSH/ }));
  return screen.findByRole("region", { name: "Clés SSH de l'instance" });
}

it("la clé privée n'apparaît dans aucune requête", async () => {
  // Téléchargement : le contenu du fichier est capturé, rien n'est écrit sur le disque.
  let file = "";
  const createObjectURL = vi.fn((blob: Blob) => {
    void blob.text().then((t) => (file = t));
    return "blob:cle-privee";
  });
  const revokeObjectURL = vi.fn();
  Object.assign(URL, { createObjectURL, revokeObjectURL });
  const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => undefined);

  const { client } = mount();
  const tab = await keysTab();
  fireEvent.click(within(tab).getByRole("button", { name: "Ajouter une clé" }));
  const dialog = await screen.findByRole("dialog", { name: "Ajouter une clé SSH" });
  fireEvent.click(within(dialog).getByRole("radio", { name: /Générer une paire/ }));
  fireEvent.change(within(dialog).getByRole("textbox", { name: "Nom de la clé" }), { target: { value: "Poste de Lina" } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Générer la paire" }));
  const pub = await within(dialog).findByTestId("generated-public-key");
  const line = pub.textContent ?? "";
  expect(line).toMatch(/^(ssh-ed25519|ecdsa-sha2-nistp256) [A-Za-z0-9+/=]+ Poste-de-Lina$/);
  // Enregistrer d'abord exige le téléchargement de la clé privée.
  expect(within(dialog).getByRole("button", { name: "Enregistrer la clé publique" })).toBeDisabled();
  fireEvent.click(within(dialog).getByRole("button", { name: "Télécharger la clé privée" }));
  expect(click).toHaveBeenCalledTimes(1);
  await waitFor(() => expect(file).toContain(`-----BEGIN ${PEM_LABEL}-----`));
  await waitFor(() => expect(revokeObjectURL).toHaveBeenCalledWith("blob:cle-privee"));
  const first = file;
  // Un clic ne prouve pas que le fichier est enregistré : la clé reste téléchargeable, et
  // l'enregistrement attend une confirmation explicite.
  expect(within(dialog).getByRole("button", { name: "Enregistrer la clé publique" })).toBeDisabled();
  file = "";
  fireEvent.click(within(dialog).getByRole("button", { name: "Télécharger à nouveau la clé privée" }));
  expect(click).toHaveBeenCalledTimes(2);
  await waitFor(() => expect(file).toBe(first));
  const confirm = within(dialog).getByRole("checkbox", { name: "J'ai bien enregistré la clé privée" });
  expect(confirm).not.toBeChecked();
  fireEvent.click(confirm);
  fireEvent.click(within(dialog).getByRole("button", { name: "Enregistrer la clé publique" }));
  await waitFor(() => expect(added).toHaveLength(1));
  expect(added[0]).toEqual({ name: "Poste de Lina", public_key: line });

  // Aucune requête ne porte la clé privée (ni son en-tête, ni son contenu).
  const secret = file.split("\n").slice(1, -2).join("");
  expect(secret.length).toBeGreaterThan(40);
  await waitFor(() => expect(bodies.some((b) => b.startsWith("POST"))).toBe(true));
  for (const b of bodies) {
    expect(b).not.toContain(PEM_LABEL);
    expect(b).not.toContain(secret.slice(0, 32));
    expect(b.replace(/\\n|\s/g, "")).not.toContain(secret.slice(8, 40));
  }
  // Ni stockage, ni cache, ni page : la clé privée est oubliée.
  expect([...Object.values({ ...localStorage }), ...Object.values({ ...sessionStorage })].join("")).not.toContain(secret.slice(0, 32));
  expect(JSON.stringify(client.getQueryCache().getAll().map((q) => q.state.data))).not.toContain(secret.slice(0, 32));
  expect(document.body.textContent).not.toContain(secret.slice(0, 32));
});

it("fermer la fenêtre oublie la clé privée générée", async () => {
  let file = "";
  Object.assign(URL, {
    createObjectURL: vi.fn((blob: Blob) => {
      void blob.text().then((t) => (file = t));
      return "blob:cle-privee";
    }),
    revokeObjectURL: vi.fn(),
  });
  vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => undefined);
  mount();
  const tab = await keysTab();
  const open = async () => {
    fireEvent.click(within(tab).getByRole("button", { name: "Ajouter une clé" }));
    const dialog = await screen.findByRole("dialog", { name: "Ajouter une clé SSH" });
    fireEvent.click(within(dialog).getByRole("radio", { name: /Générer une paire/ }));
    fireEvent.change(within(dialog).getByRole("textbox", { name: "Nom de la clé" }), { target: { value: "poste" } });
    return dialog;
  };
  let dialog = await open();
  fireEvent.click(within(dialog).getByRole("button", { name: "Générer la paire" }));
  await within(dialog).findByTestId("generated-public-key");
  fireEvent.click(within(dialog).getByRole("button", { name: "Télécharger la clé privée" }));
  await waitFor(() => expect(file).toContain(PEM_LABEL));
  const first = file;
  fireEvent.click(within(dialog).getByRole("button", { name: "Annuler" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  // Rouverte : nouvelle paire à générer, l'ancienne clé privée n'est plus proposée.
  dialog = await open();
  expect(within(dialog).queryByTestId("generated-public-key")).toBeNull();
  expect(within(dialog).queryByRole("button", { name: /Télécharger/ })).toBeNull();
  fireEvent.click(within(dialog).getByRole("button", { name: "Générer la paire" }));
  await within(dialog).findByTestId("generated-public-key");
  fireEvent.click(within(dialog).getByRole("button", { name: "Télécharger la clé privée" }));
  await waitFor(() => expect(file).not.toBe(first));
  expect(added).toHaveLength(0);
});

it("une clé privée collée est refusée avant tout envoi", async () => {
  mount();
  const tab = await keysTab();
  fireEvent.click(within(tab).getByRole("button", { name: "Ajouter une clé" }));
  const dialog = await screen.findByRole("dialog", { name: "Ajouter une clé SSH" });
  fireEvent.change(within(dialog).getByRole("textbox", { name: "Nom de la clé" }), { target: { value: "poste" } });
  fireEvent.change(within(dialog).getByRole("textbox", { name: "Clé publique" }), { target: { value: `-----BEGIN OPENSSH ${PEM_LABEL}-----\nb3BlbnNzaC1rZXktdjEAAAAA\n` } });
  expect(within(dialog).getByRole("alert")).toHaveTextContent(/clé privée/);
  expect(within(dialog).getByRole("button", { name: "Ajouter la clé" })).toBeDisabled();
  expect(bodies.filter((b) => b.startsWith("POST"))).toEqual([]);
});

it("supprimer une clé propose de redéposer sur les serveurs touchés", async () => {
  mount();
  const tab = await keysTab();
  const row = await within(tab).findByTestId(`ssh-key-${KEY_LAPTOP_ID}`);
  expect(row).toHaveTextContent("Portable de Lina");
  expect(row).toHaveTextContent("2 serveurs");
  fireEvent.click(within(row).getByRole("button", { name: "Supprimer la clé Portable de Lina" }));
  const dialog = await screen.findByRole("dialog", { name: "Supprimer la clé « Portable de Lina » ?" });
  fireEvent.change(within(dialog).getByLabelText("Votre mot de passe"), { target: { value: PASSWORD } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Supprimer" }));
  const resync = await screen.findByRole("region", { name: "Serveurs à resynchroniser" });
  expect(deleted).toEqual([{ password: PASSWORD }]);
  expect(within(resync).getByRole("link", { name: /srv-fra-01/ })).toHaveAttribute("href", `/servers/${NODE_ID}`);
  expect(within(resync).getByRole("link", { name: /srv-ams-02/ })).toHaveAttribute("href", `/servers/${DRAINING_ID}`);
  expect(resync).toHaveTextContent(/reste dans .*authorized_keys/);
});

it("dépôt refusé : serveur désynchronisé, redépôt proposé au propriétaire", async () => {
  mount(`/servers/${DRAINING_ID}`);
  const keys = await screen.findByRole("region", { name: "Clés SSH du serveur" });
  expect(await within(keys).findByRole("checkbox", { name: "Portable de Lina" })).toBeChecked();
  expect(within(keys).getByText("refusé par le serveur", { exact: false })).toBeInTheDocument();
  expect(within(keys).getAllByText(/désynchronisé/).length).toBeGreaterThan(0);
  expect(within(keys).getByText(/à resynchroniser/)).toBeInTheDocument();
  // Clés cochées : celles enregistrées pour ce serveur.
  expect(within(keys).getByRole("checkbox", { name: "Portable de Lina" })).toBeChecked();
  expect(within(keys).getByRole("checkbox", { name: "CI de secours" })).not.toBeChecked();
  fireEvent.click(within(keys).getByRole("checkbox", { name: "CI de secours" }));
  fireEvent.click(within(keys).getByRole("button", { name: "Déposer les clés" }));
  const dialog = await screen.findByRole("dialog", { name: "Déposer 2 clés sur srv-ams-02 ?" });
  fireEvent.change(within(dialog).getByLabelText("Votre mot de passe"), { target: { value: PASSWORD } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Déposer" }));
  await waitFor(() => expect(assigned).toEqual([{ key_ids: [KEY_LAPTOP_ID, KEY_CI_ID], password: PASSWORD }]));
});

it("admin : clés du serveur en lecture seule", async () => {
  me = { ...owner, role: "admin" };
  mount(`/servers/${NODE_ID}`);
  const keys = await screen.findByRole("region", { name: "Clés SSH du serveur" });
  expect(await within(keys).findByRole("checkbox", { name: "Portable de Lina" })).toBeDisabled();
  expect(within(keys).queryByRole("button", { name: "Déposer les clés" })).toBeNull();
  expect(keys).toHaveTextContent(/Seul le propriétaire/);
});

it("ops : ajoute et supprime les clés de l'instance (Servers administrateur), ne les dépose pas", async () => {
  me = { ...owner, role: "ops" };
  mount("/servers?tab=keys");
  expect(await screen.findByRole("button", { name: "Ajouter une clé" })).toBeInTheDocument();
  expect(await screen.findByRole("button", { name: `Supprimer la clé ${SSH_KEYS[0]!.name}` })).toBeInTheDocument();
  // Pas d'ajout de serveur (propriétaire seulement).
  expect(screen.queryByRole("button", { name: "Ajouter un serveur" })).toBeNull();
});

it("ops : clés du serveur en lecture seule (dépôt réservé au propriétaire)", async () => {
  me = { ...owner, role: "ops" };
  mount(`/servers/${NODE_ID}`);
  const keys = await screen.findByRole("region", { name: "Clés SSH du serveur" });
  expect(await within(keys).findByRole("checkbox", { name: "Portable de Lina" })).toBeDisabled();
  expect(keys).toHaveTextContent(/Seul le propriétaire/);
});

it.each(["developer", "viewer"])("%s : clés de l'instance en lecture seule", async (role) => {
  me = { ...owner, role };
  mount("/servers?tab=keys");
  expect(await screen.findByText(SSH_KEYS[0]!.name)).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Ajouter une clé" })).toBeNull();
  expect(screen.queryByRole("button", { name: `Supprimer la clé ${SSH_KEYS[0]!.name}` })).toBeNull();
});

it("la liste signale les serveurs désynchronisés", async () => {
  mount();
  expect(await within(await screen.findByTestId(`server-${DRAINING_ID}`)).findByText(/clés SSH désynchronisées/)).toBeInTheDocument();
  expect(within(screen.getByTestId(`server-${OFFLINE_ID}`)).getByText(/clés SSH désynchronisées/)).toBeInTheDocument();
  expect(within(screen.getByTestId(`server-${NODE_ID}`)).queryByText(/désynchronisées/)).toBeNull();
  // Le nom mène à la page du serveur.
  expect(within(screen.getByTestId(`server-${NODE_ID}`)).getByRole("link", { name: "srv-fra-01" })).toHaveAttribute("href", `/servers/${NODE_ID}`);
});
