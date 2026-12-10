import { createMemoryHistory } from "@tanstack/react-router";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, it } from "vitest";

import { AppProviders, createAppQueryClient } from "@/app/providers";
import { createAppRouter } from "@/app/router";
import { setCsrfToken } from "@/lib/api/csrf";
import { createdJoinToken, joinTokenStatus, LINK_NOT_REACHABLE, NODE_ID, SERVERS } from "@/mocks/fixtures/servers";

const ME = { id: "u1", name: "Alice Martin", email: "alice@example.com", role: "owner", csrf_token: "csrf-1" };
const SECOND_ID = "00000000-0000-4000-8000-00000000b002";
const PASSWORD = "mot-de-passe";

let created: { name: string; password: string }[] = [];
/** Réponses successives du sondage ; la dernière se répète. */
let statuses: (string | (() => Response))[] = [];
let polls = 0;
let createReply: () => Response | Promise<Response> = () => HttpResponse.json(createdJoinToken(), { status: 201 });

const server = setupServer(
  http.get("*/api/me", () => HttpResponse.json(ME)),
  http.get("*/api/projects", () => HttpResponse.json([])),
  http.get("*/api/servers", () => HttpResponse.json(SERVERS)),
  http.post("*/api/servers/join-tokens", async ({ request }) => {
    created.push((await request.json()) as { name: string; password: string });
    return createReply();
  }),
  http.get("*/api/servers/join-tokens/:id", () => {
    polls += 1;
    const next = statuses.length > 1 ? statuses.shift()! : (statuses[0] ?? "pending");
    if (typeof next === "function") return next();
    if (next === "ready-without-id") return HttpResponse.json({ status: "ready", expires_at: createdJoinToken().expires_at, server_id: null });
    return HttpResponse.json(joinTokenStatus(next as "pending", createdJoinToken().expires_at));
  }),
);

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterAll(() => server.close());
beforeEach(() => {
  setCsrfToken("csrf-1");
  created = [];
  statuses = ["pending"];
  polls = 0;
  createReply = () => HttpResponse.json(createdJoinToken(), { status: 201 });
  localStorage.clear();
  sessionStorage.clear();
});
afterEach(() => server.resetHandlers());

function mount(url = "/servers") {
  const router = createAppRouter(createMemoryHistory({ initialEntries: [url] }));
  const client = createAppQueryClient(router);
  render(<AppProviders router={router} client={client} />);
  return { router, client };
}

const pause = (ms: number) => new Promise((r) => setTimeout(r, ms));

/** Ouvre la fenêtre et donne le nom ; rend la fenêtre à l'étape du mot de passe. */
async function openConfirm(name = "srv-fra-02") {
  fireEvent.click(await screen.findByRole("button", { name: "Ajouter un serveur" }));
  const dialog = await screen.findByRole("dialog", { name: "Ajouter un serveur" });
  fireEvent.change(within(dialog).getByRole("textbox", { name: "Nom du serveur" }), { target: { value: name } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Continuer" }));
  await within(dialog).findByLabelText("Votre mot de passe");
  return dialog;
}

function submitPassword(dialog: HTMLElement) {
  fireEvent.change(within(dialog).getByLabelText("Votre mot de passe"), { target: { value: PASSWORD } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Créer la commande" }));
}

async function addServer(name = "srv-fra-02") {
  const dialog = await openConfirm(name);
  submitPassword(dialog);
  return dialog;
}

const JOIN = createdJoinToken().join;
/** Commande du serveur, affichée telle quelle : la chaîne est saisie à l'invite (`--join-prompt`), jamais sur la ligne de commande. */
const COMMAND = createdJoinToken().command;

it("affiche la commande une fois le mot de passe confirmé", async () => {
  const { router, client } = mount();
  const dialog = await openConfirm();
  // Focus guidé : le champ du mot de passe, puis le bouton de copie.
  await waitFor(() => expect(within(dialog).getByLabelText("Votre mot de passe")).toHaveFocus());
  submitPassword(dialog);
  expect(await within(dialog).findByText(COMMAND)).toBeInTheDocument();
  expect(COMMAND).toMatch(/--join-prompt$/);
  expect(COMMAND).not.toContain("cj1_");
  // Chaîne de jonction à part, à coller quand l'installeur la demande.
  expect(within(dialog).getByText(JOIN)).toBeInTheDocument();
  expect(within(dialog).getByText(/coller quand l'installeur la demande/)).toBeInTheDocument();
  expect(created).toEqual([{ name: "srv-fra-02", password: PASSWORD }]);
  expect(within(dialog).getByRole("timer")).toHaveTextContent(/expire dans (59|60):\d\d/);
  expect(within(dialog).getByRole("status")).toHaveTextContent("En attente du serveur");
  // Deux boutons de copie, chacun nommé d'après ce qu'il copie.
  await waitFor(() => expect(within(dialog).getByRole("button", { name: "Copier la commande" })).toHaveFocus());
  expect(within(dialog).getByRole("button", { name: "Copier la chaîne de jonction" })).toBeInTheDocument();
  expect(within(dialog).queryByRole("button", { name: "Copier" })).toBeNull();

  // La commande contient le jeton : ni stockage du navigateur, ni URL, ni cache de react-query.
  const stored = [...Object.values({ ...localStorage }), ...Object.values({ ...sessionStorage })].join("\n");
  expect(stored).not.toContain("cj1_");
  expect(router.state.location.href).not.toContain("cj1_");
  expect(client.getMutationCache().getAll()).toEqual([]);
  const cached = JSON.stringify(client.getQueryCache().getAll().map((q) => [q.queryKey, q.state.data]));
  expect(cached).not.toContain("cj1_");
  expect(cached).not.toContain(PASSWORD);

  // Fermeture confirmée, puis réouverture : la commande n'est plus là, le sondage est arrêté.
  fireEvent.click(within(dialog).getByRole("button", { name: "J'ai copié la commande, fermer" }));
  fireEvent.click(within(dialog).getByRole("button", { name: "Fermer définitivement" }));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  const after = polls;
  await pause(2500);
  expect(polls).toBe(after);
  fireEvent.click(screen.getByRole("button", { name: "Ajouter un serveur" }));
  const again = await screen.findByRole("dialog", { name: "Ajouter un serveur" });
  expect(within(again).queryByText(COMMAND)).toBeNull();
  expect(within(again).getByRole("textbox", { name: "Nom du serveur" })).toHaveValue("");
});

it("à l'étape de la commande, ni Échap, ni la croix ne ferment sans confirmation", async () => {
  mount();
  const dialog = await addServer();
  await within(dialog).findByText(COMMAND);
  fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
  const warning = await within(dialog).findByText(/reste réservé jusqu'à \d/);
  expect(warning).toHaveTextContent("La commande ne sera plus affichée");
  expect(warning).toHaveTextContent("« srv-fra-02 »");
  expect(screen.getByRole("dialog", { name: "Ajouter un serveur" })).toBeInTheDocument();
  fireEvent.click(within(dialog).getByRole("button", { name: "Revenir à la commande" }));
  expect(within(dialog).getByText(COMMAND)).toBeInTheDocument();

  fireEvent.click(within(dialog).getByRole("button", { name: "Fermer" }));
  expect(await within(dialog).findByText(/reste réservé jusqu'à \d/)).toBeInTheDocument();
  expect(screen.getByRole("dialog", { name: "Ajouter un serveur" })).toBeInTheDocument();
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
  // Le serveur est enrôlé : la commande n'est plus affichée et le sondage s'arrête.
  expect(within(dialog).queryByText(COMMAND)).toBeNull();
  const after = polls;
  await pause(2500);
  expect(polls).toBe(after);
});

it("ready sans identifiant : « serveur ajouté » sans lien", async () => {
  statuses = ["ready-without-id"];
  mount();
  const dialog = await addServer();
  await waitFor(() => expect(within(dialog).getByRole("status")).toHaveTextContent("Serveur ajouté"));
  expect(within(dialog).queryByRole("link")).toBeNull();
  expect(within(dialog).queryByText(COMMAND)).toBeNull();
});

it("propose un nouveau jeton après expiration", async () => {
  statuses = ["expired"];
  mount();
  const dialog = await addServer();
  await waitFor(() => expect(within(dialog).getByRole("status")).toHaveTextContent("Jeton expiré"));
  expect(within(dialog).queryByText(COMMAND)).toBeNull();
  const after = polls;

  statuses = ["pending"];
  createReply = () => HttpResponse.json({ ...createdJoinToken(Date.now(), SECOND_ID), command: "commande-du-second-jeton" }, { status: 201 });
  fireEvent.click(within(dialog).getByRole("button", { name: "Créer un nouveau jeton" }));
  // Nouvelle confirmation par mot de passe, même nom.
  await within(dialog).findByLabelText("Votre mot de passe");
  expect(polls).toBe(after);
  submitPassword(dialog);
  expect(await within(dialog).findByText("commande-du-second-jeton")).toBeInTheDocument();
  expect(created.map((c) => c.name)).toEqual(["srv-fra-02", "srv-fra-02"]);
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

it("clé de signature des ordres illisible (409 ops_signer_unavailable) : dit quoi faire, sans compter un échec du mot de passe", async () => {
  createReply = () => HttpResponse.json({ error: { code: "ops_signer_unavailable", message: "La clé de signature des actions du panneau est indisponible (voir le journal du service) : aucune action n'est envoyée aux serveurs." } }, { status: 409 });
  mount();
  const dialog = await addServer();
  const alert = await within(dialog).findByRole("alert");
  expect(alert).toHaveTextContent("/etc/ciphera/tls/ops-sign.key");
  expect(alert).toHaveTextContent("chmod 600");
  expect(alert).toHaveTextContent("journalctl -u ciphera");
  expect(alert).toHaveTextContent("redémarrez");
  expect(alert).toHaveTextContent("docs/operations/serveurs.md");
  expect(alert).toHaveTextContent("Clé de signature des ordres");
  // Le mot de passe n'était pas en cause : plus de champ, aucune commande.
  expect(within(dialog).queryByLabelText("Votre mot de passe")).toBeNull();
  expect(within(dialog).queryByText(/curl/)).toBeNull();
  expect(created).toHaveLength(1);
});

it.each([
  ["500", () => HttpResponse.json({ error: { code: "internal", message: "Erreur interne." } }, { status: 500 })],
  ["réseau", () => HttpResponse.error()],
])("une erreur de sondage (%s) dès la première requête garde la fenêtre et l'annonce", async (_name, failure) => {
  statuses = [failure];
  mount();
  const dialog = await addServer();
  expect(await within(dialog).findByText(COMMAND)).toBeInTheDocument();
  await waitFor(() => expect(within(dialog).getByRole("status")).toHaveTextContent("Suivi momentanément interrompu"));
  expect(screen.getByRole("dialog", { name: "Ajouter un serveur" })).toBeInTheDocument();
  expect(within(dialog).getByText(COMMAND)).toBeInTheDocument();
  expect(screen.queryByRole("heading", { name: /Erreur du serveur|API injoignable/ })).toBeNull();
});

it("jeton introuvable (404) : expiré côté client, commande retirée, sondage arrêté", async () => {
  statuses = [() => HttpResponse.json({ error: { code: "not_found", message: "Jeton de jonction introuvable." } }, { status: 404 })];
  mount();
  const dialog = await addServer();
  await waitFor(() => expect(within(dialog).getByRole("status")).toHaveTextContent("Jeton expiré"));
  expect(within(dialog).queryByText(COMMAND)).toBeNull();
  const after = polls;
  await pause(2500);
  expect(polls).toBe(after);
});

it("échéance dépassée côté client : un dernier sondage, puis expiré", async () => {
  // Horloge du serveur en retard : le jeton rendu est déjà échu de 10 s pour le navigateur.
  createReply = () => HttpResponse.json(createdJoinToken(Date.now() - 3_610_000), { status: 201 });
  statuses = ["pending"];
  mount();
  const dialog = await addServer();
  await waitFor(() => expect(within(dialog).getByRole("status")).toHaveTextContent("Jeton expiré"));
  expect(within(dialog).queryByText(/cj1_/)).toBeNull();
  // Une réponse postérieure à l'échéance a confirmé l'état avant de conclure ; plus rien ensuite.
  expect(polls).toBe(1);
  await pause(2500);
  expect(polls).toBe(1);
});

it("jeton pris avant l'échéance : le sondage continue pendant connecting, puis « serveur ajouté »", async () => {
  // Échéance passée de 10 s ; le serveur dit `connecting` (délai de grâce de 600 s), puis `ready`.
  createReply = () => HttpResponse.json(createdJoinToken(Date.now() - 3_610_000), { status: 201 });
  statuses = ["connecting", "ready"];
  mount();
  const dialog = await addServer();
  await waitFor(() => expect(within(dialog).getByRole("status")).toHaveTextContent("le serveur termine sa connexion"));
  expect(within(dialog).queryByText(/Jeton expiré/)).toBeNull();
  // La commande, périmée, n'est plus affichée.
  expect(within(dialog).queryByText(/cj1_/)).toBeNull();
  await waitFor(() => expect(within(dialog).getByRole("status")).toHaveTextContent("Serveur ajouté"), { timeout: 6000 });
  expect(polls).toBe(2);
  expect(within(dialog).getByRole("link", { name: /Voir le serveur/ })).toHaveAttribute("href", `/servers/${NODE_ID}`);
});

it("borne dure : au-delà de l'échéance + 600 s, expiré même en connecting", async () => {
  createReply = () => HttpResponse.json(createdJoinToken(Date.now() - 3_600_000 - 610_000), { status: 201 });
  statuses = ["connecting"];
  mount();
  const dialog = await addServer();
  await waitFor(() => expect(within(dialog).getByRole("status")).toHaveTextContent("Jeton expiré"));
  const after = polls;
  await pause(2500);
  expect(polls).toBe(after);
});

it.each([
  ["409 name_taken : retour au nom", 409, { code: "name_taken", message: "Ce nom est déjà pris par un serveur ou un ajout en cours." }, "name"],
  ["422 : reste sur la confirmation", 422, { code: "validation_failed", message: "Requête invalide." }, "confirm"],
  ["401 : mot de passe effacé", 401, { code: "invalid_credentials", message: "Mot de passe incorrect." }, "confirm"],
  ["429 : trop de tentatives", 429, { code: "too_many_attempts", message: "x" }, "confirm"],
])("refus %s", async (_name, status, error, step) => {
  createReply = () => HttpResponse.json({ error }, { status });
  mount();
  const dialog = await addServer();
  const alert = await within(dialog).findByRole("alert");
  if (step === "name") {
    expect(alert).toHaveTextContent(error.message);
    expect(within(dialog).getByRole("textbox", { name: "Nom du serveur" })).toHaveValue("srv-fra-02");
    expect(within(dialog).queryByLabelText("Votre mot de passe")).toBeNull();
  } else {
    expect(alert).toHaveTextContent(status === 429 ? "Trop de tentatives" : error.message);
    expect(within(dialog).getByLabelText("Votre mot de passe")).toHaveValue("");
  }
});

it("« Retour » est désactivé pendant l'envoi", async () => {
  let release: () => void = () => undefined;
  createReply = () => new Promise<Response>((resolve) => (release = () => resolve(HttpResponse.json(createdJoinToken(), { status: 201 }))));
  mount();
  const dialog = await addServer();
  await waitFor(() => expect(within(dialog).getByRole("button", { name: "Retour" })).toBeDisabled());
  release();
  expect(await within(dialog).findByText(COMMAND)).toBeInTheDocument();
});
