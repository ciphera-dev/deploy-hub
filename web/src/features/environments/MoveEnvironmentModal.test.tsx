import { createMemoryHistory } from "@tanstack/react-router";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from "vitest";

import { AppProviders, createAppQueryClient } from "@/app/providers";
import { createAppRouter } from "@/app/router";
import { setCsrfToken } from "@/lib/api/csrf";
import { MOVE_DEPLOYMENT_ID, moveStatus, movingEnvironments, WEB_ENVIRONMENTS, webProjectWithEnvironments } from "@/mocks/fixtures/environments";
import { emptyOverview, WEB_SERVICES } from "@/mocks/fixtures/overview";
import { LOCAL_SERVER_ID, SERVERS } from "@/mocks/fixtures/servers";

import { gestureMessage } from "./api";

const WEB = webProjectWithEnvironments();
// Mot de passe factice, assemblé à l'exécution.
const PASSWORD = ["mdp", "factice", "move"].join("-");
let role = "owner";
let environments = WEB_ENVIRONMENTS;
let status = moveStatus("running");
let posts: { path: string; env?: string; body: unknown; csrf: string | null }[] = [];
let moveReply: () => Response = () => HttpResponse.json(movingEnvironments(false)[1], { status: 202 });

const server = setupServer(
  http.get("*/api/me", () => HttpResponse.json({ id: "u1", name: "Alice Martin", email: "alice@example.com", role, csrf_token: "csrf-1" })),
  http.get("*/api/projects", () => HttpResponse.json([])),
  http.get("*/api/projects/:id", () => HttpResponse.json(WEB)),
  http.get("*/api/projects/:id/environments", () => HttpResponse.json(environments)),
  http.get("*/api/projects/:id/environments/:env/move", () => HttpResponse.json(status)),
  http.get("*/api/projects/:id/overview", () => HttpResponse.json(emptyOverview(WEB_SERVICES[0]!))),
  http.get("*/api/deployments", () => HttpResponse.json([])),
  http.get("*/api/servers", () => HttpResponse.json(SERVERS)),
  http.get("*/api/databases", () => HttpResponse.json([])),
  http.post("*/api/projects/:id/environments/:env/move", async ({ request, params }) => {
    posts.push({ path: "move", env: String(params.env), body: await request.json(), csrf: request.headers.get("x-csrf-token") });
    const reply = moveReply();
    if (reply.status === 202) environments = movingEnvironments(false);
    return reply;
  }),
  http.post("*/api/projects/:id/environments/:env/move/finish", async ({ request, params }) => {
    posts.push({ path: "finish", env: String(params.env), body: await request.json(), csrf: request.headers.get("x-csrf-token") });
    environments = WEB_ENVIRONMENTS.map((e) => (e.name === "staging" ? { ...e, server: movingEnvironments(true)[1]!.server, volumes_left_on: ["srv-fra-01"] } : e));
    return new HttpResponse(null, { status: 204 });
  }),
  http.delete("*/api/projects/:id/environments/:env/move", async ({ request, params }) => {
    posts.push({ path: "cancel", env: String(params.env), body: await request.json(), csrf: request.headers.get("x-csrf-token") });
    return new HttpResponse(null, { status: 204 });
  }),
  http.post("*/api/deployments/:id/cancel", ({ params }) => {
    posts.push({ path: `cancel-deployment ${String(params.id)}`, body: null, csrf: null });
    status = moveStatus("cancelled");
    return new HttpResponse(null, { status: 204 });
  }),
);

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterAll(() => server.close());
beforeEach(() => {
  setCsrfToken("csrf-1");
  role = "owner";
  environments = WEB_ENVIRONMENTS;
  status = moveStatus("running");
  posts = [];
  moveReply = () => HttpResponse.json(movingEnvironments(false)[1], { status: 202 });
  localStorage.clear();
  sessionStorage.clear();
}, 30_000);
afterEach(() => {
  cleanup();
  server.resetHandlers();
}, 30_000);

/** « Déplacer staging », une fois actif (grisé tant que la liste des bases n'est pas lue). */
async function moveButton(row: HTMLElement) {
  const button = within(row).getByRole("button", { name: "Déplacer staging" });
  await waitFor(() => expect(button).toBeEnabled());
  return button;
}

function mount(url: string) {
  const router = createAppRouter(createMemoryHistory({ initialEntries: [url] }));
  const client = createAppQueryClient(router);
  render(<AppProviders router={router} client={client} />);
  return { router, client };
}

const banner = () => screen.findByRole("region", { name: "Déplacement de staging" }, { timeout: 15_000 });

it("déplacer demande le step-up puis affiche le bandeau", async () => {
  const { client } = mount(`/projects/${WEB.id}/environments`);
  const table = await screen.findByRole("table", { name: "Environnements du projet" }, { timeout: 15_000 });
  const staging = within(table).getByRole("row", { name: /^staging\b/ });
  expect(screen.queryByRole("region", { name: /^Déplacement de/ })).toBeNull();
  fireEvent.click(await moveButton(staging));
  const dialog = await screen.findByRole("dialog", { name: "Déplacer staging" }, { timeout: 5000 });
  // Le focus va au mot de passe ; le serveur actuel n'est pas proposé.
  await waitFor(() => expect(within(dialog).getByLabelText("Votre mot de passe")).toHaveFocus());
  const note = within(dialog).getByRole("note");
  // Serveur proposé d'office : le serveur local (203.0.113.10).
  expect(note).toHaveTextContent(
    "Un déploiement est lancé sur le nouveau serveur. L'ancien continue à servir jusqu'à ce que vous terminiez. Les données des volumes ne sont pas copiées. Après le déplacement, faites pointer vos domaines vers 203.0.113.10.",
  );
  const go = within(dialog).getByRole("button", { name: "Déplacer" });
  expect(go).toBeDisabled();
  fireEvent.change(within(dialog).getByLabelText("Votre mot de passe"), { target: { value: PASSWORD } });
  await waitFor(() => expect(go).toBeEnabled());
  fireEvent.click(go);
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(posts).toEqual([{ path: "move", env: "staging", body: { server_id: LOCAL_SERVER_ID, password: PASSWORD }, csrf: "csrf-1" }]);

  const region = await banner();
  expect(within(region).getByText(/srv-fra-01 → local/)).toBeInTheDocument();
  expect(await within(region).findByText("Déploiement #42 sur local : en cours.")).toBeInTheDocument();
  const dns = within(region).getByRole("list", { name: "Domaines" });
  expect(within(dns).getByText("staging.example.com").closest("li")).toHaveTextContent("vise encore l'ancien serveur");
  expect(within(dns).getByText("api.staging.example.com").closest("li")).toHaveTextContent("vise le nouveau");
  expect(within(dns).getByText("www.staging.example.com").closest("li")).toHaveTextContent("état DNS inconnu pour le moment");
  // Arrêter et Redémarrer pendant un déplacement (P08) : l'autre serveur continue de servir.
  expect(region).toHaveTextContent("l'autre serveur continue de servir jusqu'à la fin du déplacement");
  expect(JSON.stringify(client.getMutationCache().getAll().map((m) => m.state))).not.toContain(PASSWORD);
  expect(JSON.stringify({ ...localStorage, ...sessionStorage })).not.toContain(PASSWORD);
}, 30_000);

it("les gestes visent la ligne ou le bandeau, pas l'environnement choisi en haut de la page", async () => {
  status = moveStatus("success");
  mount(`/projects/${WEB.id}/environments?env=qa`);
  const table = await screen.findByRole("table", { name: "Environnements du projet" }, { timeout: 15_000 });
  fireEvent.click(await moveButton(within(table).getByRole("row", { name: /^staging\b/ })));
  const dialog = await screen.findByRole("dialog", { name: "Déplacer staging" }, { timeout: 5000 });
  fireEvent.change(within(dialog).getByLabelText("Votre mot de passe"), { target: { value: PASSWORD } });
  await waitFor(() => expect(within(dialog).getByRole("button", { name: "Déplacer" })).toBeEnabled());
  fireEvent.click(within(dialog).getByRole("button", { name: "Déplacer" }));
  await waitFor(() => expect(posts.map((p) => [p.path, p.env])).toEqual([["move", "staging"]]));
  // Le bandeau de staging, sur ?env=qa : Annuler vise staging.
  const region = await banner();
  await waitFor(() => expect(within(region).getByRole("button", { name: "Annuler" })).toBeEnabled());
  fireEvent.click(within(region).getByRole("button", { name: "Annuler" }));
  const cancelDialog = await screen.findByRole("dialog", { name: "Annuler le déplacement de staging ?" }, { timeout: 5000 });
  fireEvent.change(within(cancelDialog).getByLabelText("Votre mot de passe"), { target: { value: PASSWORD } });
  fireEvent.click(within(cancelDialog).getByRole("button", { name: "Annuler le déplacement" }));
  await waitFor(() => expect(posts.map((p) => [p.path, p.env])).toEqual([["move", "staging"], ["cancel", "staging"]]));
}, 30_000);

it("le bandeau suit le projet sur ses autres pages", async () => {
  environments = movingEnvironments(false);
  mount(`/projects/${WEB.id}`);
  expect(await banner()).toBeInTheDocument();
}, 30_000);

it("« Terminer » reste inactif avant un déploiement réussi", async () => {
  environments = movingEnvironments(false);
  mount(`/projects/${WEB.id}/environments`);
  const region = await banner();
  expect(within(region).getByRole("button", { name: "Terminer le déplacement" })).toBeDisabled();
  expect(within(region).getByText(/Terminer devient possible après un déploiement réussi sur local/)).toBeInTheDocument();
  // « Déplacer » inactif : la raison est un texte visible de la ligne, relié au bouton.
  const move = screen.getByRole("button", { name: "Déplacer staging" });
  expect(move).toBeDisabled();
  expect(move).toHaveAccessibleDescription("En déplacement depuis srv-fra-01 : terminez-le ou annulez-le depuis le bandeau.");
}, 30_000);

it("la case volumes est décochée par défaut", async () => {
  environments = movingEnvironments(true);
  status = moveStatus("success");
  mount(`/projects/${WEB.id}/environments`);
  const region = await banner();
  const finish = within(region).getByRole("button", { name: "Terminer le déplacement" });
  await waitFor(() => expect(finish).toBeEnabled());
  fireEvent.click(finish);
  const dialog = await screen.findByRole("dialog", { name: "Terminer le déplacement de staging ?" }, { timeout: 5000 });
  const volumes = within(dialog).getByRole("checkbox", { name: /Supprimer aussi les volumes sur l'ancien serveur/ });
  expect(volumes).not.toBeChecked();
  fireEvent.change(within(dialog).getByLabelText("Votre mot de passe"), { target: { value: PASSWORD } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Terminer le déplacement" }));
  await waitFor(() => expect(posts).toEqual([{ path: "finish", env: "staging", body: { purge_volumes: false, password: PASSWORD }, csrf: "csrf-1" }]));
  await waitFor(() => expect(screen.queryByRole("region", { name: "Déplacement de staging" })).toBeNull());
}, 30_000);

it("annuler un déplacement dont le déploiement est en file propose d'annuler ce déploiement", async () => {
  environments = movingEnvironments(false);
  status = moveStatus("queued");
  mount(`/projects/${WEB.id}/environments`);
  const region = await banner();
  await within(region).findByText("Déploiement #42 sur local : en file.");
  expect(within(region).getByRole("button", { name: "Annuler" })).toBeDisabled();
  fireEvent.click(within(region).getByRole("button", { name: "Annuler le déploiement #42" }));
  await waitFor(() => expect(posts).toEqual([{ path: `cancel-deployment ${MOVE_DEPLOYMENT_ID}`, body: null, csrf: null }]));
  await waitFor(() => expect(within(region).getByRole("button", { name: "Annuler" })).toBeEnabled());
  fireEvent.click(within(region).getByRole("button", { name: "Annuler" }));
  const dialog = await screen.findByRole("dialog", { name: "Annuler le déplacement de staging ?" }, { timeout: 5000 });
  fireEvent.change(within(dialog).getByLabelText("Votre mot de passe"), { target: { value: PASSWORD } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Annuler le déplacement" }));
  await waitFor(() => expect(posts.at(-1)).toEqual({ path: "cancel", env: "staging", body: { password: PASSWORD }, csrf: "csrf-1" }));
}, 30_000);

it("sans déploiement, le bandeau nomme l'environnement à redéployer", async () => {
  environments = movingEnvironments(false);
  status = moveStatus(null);
  mount(`/projects/${WEB.id}/environments?env=production`);
  const region = await banner();
  expect(await within(region).findByText("Aucun déploiement sur local pour l'instant : choisissez staging en haut de la page, puis lancez « Redéployer ».")).toBeInTheDocument();
}, 30_000);

it("un développeur voit le bandeau sans ses boutons", async () => {
  role = "developer";
  environments = movingEnvironments(true);
  mount(`/projects/${WEB.id}/environments`);
  const region = await banner();
  expect(within(region).queryByRole("button")).toBeNull();
}, 30_000);

it("un refus du déplacement s'explique", async () => {
  moveReply = () => HttpResponse.json({ error: { code: "server_offline", message: "x" } }, { status: 409 });
  mount(`/projects/${WEB.id}/environments`);
  const table = await screen.findByRole("table", { name: "Environnements du projet" }, { timeout: 15_000 });
  fireEvent.click(await moveButton(within(table).getByRole("row", { name: /^staging\b/ })));
  const dialog = await screen.findByRole("dialog", { name: "Déplacer staging" }, { timeout: 5000 });
  fireEvent.change(within(dialog).getByLabelText("Votre mot de passe"), { target: { value: PASSWORD } });
  await waitFor(() => expect(within(dialog).getByRole("button", { name: "Déplacer" })).toBeEnabled());
  fireEvent.click(within(dialog).getByRole("button", { name: "Déplacer" }));
  expect(await within(dialog).findByText(/L'agent du serveur choisi n'est pas connecté/)).toBeInTheDocument();
  expect(within(dialog).getByLabelText("Votre mot de passe")).toHaveValue("");
}, 30_000);

describe("messages des refus", () => {
  const msg = (status: number, code: string) => gestureMessage(status, code, "message du serveur");
  it("chaque code de l'API a son message", () => {
    const codes = ["same_server", "server_offline", "server_draining", "server_revoked", "unknown_server", "not_moving", "deployment_in_progress", "move_in_progress", "move_not_ready", "removal_pending", "production_environment", "environment_has_database", "second_factor_unavailable"];
    const texts = codes.map((c) => msg(409, c));
    expect(new Set(texts).size).toBe(codes.length);
    for (const t of texts) expect(t).not.toBe("message du serveur");
    expect(msg(409, "same_server")).toBe("L'environnement est déjà sur ce serveur : choisissez-en un autre.");
    expect(msg(409, "environment_has_database")).toMatch(/Déliez-la dans Bases de données avant de déplacer/);
    expect(msg(409, "not_moving")).toBe("Aucun déplacement n'est en cours pour cet environnement (il vient peut-être d'être terminé ou annulé).");
  });
  it("les échecs de confirmation sont expliqués", () => {
    expect(msg(401, "invalid_credentials")).toBe("Mot de passe incorrect.");
    expect(msg(401, "second_factor_required")).toMatch(/code de votre application/);
    expect(msg(401, "invalid_code")).toBe("Code de vérification incorrect.");
    // Session expirée : pas « Mot de passe incorrect ».
    expect(msg(401, "unauthenticated")).toBe("Session expirée : reconnectez-vous, puis recommencez.");
    expect(msg(429, "")).toMatch(/Trop de tentatives/);
    expect(msg(403, "")).toMatch(/administrateur/);
    expect(msg(0, "unreachable")).toMatch(/injoignable/);
    // Code inconnu : message du serveur.
    expect(msg(409, "autre_chose")).toBe("message du serveur");
  });
}, 30_000);
