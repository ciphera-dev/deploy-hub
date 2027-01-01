import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, it, vi } from "vitest";

import { setCsrfToken } from "@/lib/api/csrf";
import { MYSQL_ID, PG_ID } from "@/mocks/fixtures/databases";

import { canRetry, REVEAL_MS, RETRY_AFTER_MS } from "./api";
import { ACCOUNT_PASSWORD, handlers, mount, openMenu, resetState, row, state, toggle } from "./testkit";

const server = setupServer(...handlers);
const writeText = vi.fn<(text: string) => Promise<void>>();

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterAll(() => server.close());
beforeEach(() => {
  setCsrfToken("csrf-1");
  resetState();
  writeText.mockReset().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  localStorage.clear();
  sessionStorage.clear();
});
afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  server.resetHandlers();
});

const text = (r: HTMLElement) => within(r).getByTestId("connection-text");

/** Déplie prod-main et passe la confirmation renforcée de « Afficher ». */
async function reveal() {
  const pg = await toggle(PG_ID);
  fireEvent.click(await within(pg).findByRole("button", { name: "Afficher le mot de passe" }));
  const dialog = await screen.findByRole("dialog", { name: "Afficher le mot de passe de prod-main ?" });
  fireEvent.change(within(dialog).getByLabelText("Votre mot de passe"), { target: { value: ACCOUNT_PASSWORD } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Afficher" }));
  await waitFor(() => expect(text(pg).textContent).toContain(state.secret));
  return pg;
}

it("le mot de passe reste masqué sans step-up", async () => {
  mount();
  const pg = await toggle(PG_ID);
  await within(pg).findByRole("region", { name: "Connexion" });
  expect(text(pg)).toHaveTextContent("postgres://prod_main:••••••••@prod-main.db.internal:5432/prod_main");
  // .env : variable gérée du lien, toujours masquée.
  fireEvent.click(within(pg).getByRole("tab", { name: ".env" }));
  expect(text(pg)).toHaveTextContent("DATABASE_URL=postgres://prod_main:••••••••@");
  // Copier avant la révélation : forme masquée, avec l'avertissement.
  fireEvent.click(within(pg).getByRole("button", { name: "Copier" }));
  await waitFor(() => expect(writeText).toHaveBeenCalledTimes(1));
  expect(writeText.mock.calls[0]![0]).toContain("••••••••");
  expect(await screen.findByText(/révélez d'abord le mot de passe/i)).toBeInTheDocument();
  // CLI : le mot de passe n'y figure jamais.
  fireEvent.click(within(pg).getByRole("tab", { name: "CLI" }));
  expect(text(pg)).toHaveTextContent("psql -h prod-main.db.internal -p 5432 -U prod_main -d prod_main");
  // « Afficher » ouvre la confirmation ; l'annuler ne révèle rien.
  fireEvent.click(within(pg).getByRole("button", { name: "Afficher le mot de passe" }));
  const dialog = await screen.findByRole("dialog", { name: "Afficher le mot de passe de prod-main ?" });
  expect(within(dialog).getByRole("button", { name: "Afficher" })).toBeDisabled();
  fireEvent.click(within(dialog).getByRole("button", { name: "Annuler" }));
  expect(state.sent.filter((s) => s.path.endsWith("/credentials"))).toHaveLength(0);
  expect(document.body.textContent).not.toContain(state.secret);
});

it("révèle après step-up puis efface au repli", async () => {
  mount();
  const pg = await reveal();
  const sent = state.sent.find((s) => s.path.endsWith("/credentials"))!;
  expect((sent.body as { password: string }).password).toBe(ACCOUNT_PASSWORD);
  // Copier après la révélation : l'URL complète.
  fireEvent.click(within(pg).getByRole("button", { name: "Copier" }));
  await waitFor(() => expect(writeText).toHaveBeenCalledWith(expect.stringContaining(state.secret)));
  // Repli du détail : le clair disparaît, et ne revient pas au dépli suivant.
  await toggle(PG_ID);
  await waitFor(() => expect(within(pg).queryByTestId("connection-text")).toBeNull());
  expect(document.body.textContent).not.toContain(state.secret);
  await toggle(PG_ID);
  expect(await within(pg).findByTestId("connection-text")).toHaveTextContent("••••••••");
  expect(document.body.textContent).not.toContain(state.secret);
});

it("le mot de passe révélé est effacé après 60 s", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  mount();
  const pg = await reveal();
  vi.advanceTimersByTime(REVEAL_MS + 100);
  await waitFor(() => expect(text(pg)).toHaveTextContent("••••••••"));
  expect(document.body.textContent).not.toContain(state.secret);
});

it("aucun mot de passe dans le cache de requêtes ni le stockage du navigateur", async () => {
  const { client, router } = mount();
  await reveal();
  const caches = JSON.stringify([client.getQueryCache().getAll().map((q) => [q.queryKey, q.state]), client.getMutationCache().getAll().map((m) => m.state)]);
  const storage = JSON.stringify([Object.entries(localStorage), Object.entries(sessionStorage)]);
  for (const secret of [state.secret, ACCOUNT_PASSWORD]) {
    expect(caches.includes(secret)).toBe(false);
    expect(storage.includes(secret)).toBe(false);
    expect(window.location.href.includes(secret)).toBe(false);
    expect(router.state.location.href.includes(secret)).toBe(false);
  }
  expect(client.getQueryCache().getAll().some((q) => JSON.stringify(q.queryKey).includes("credentials"))).toBe(false);
});

it("régénérer demande confirmation et grise les changements pendant la rotation", async () => {
  mount();
  const pg = await toggle(PG_ID);
  fireEvent.click(await within(pg).findByRole("button", { name: "Régénérer le mot de passe" }));
  const dialog = await screen.findByRole("dialog", { name: "Régénérer le mot de passe de prod-main ?" });
  expect(dialog).toHaveTextContent("Les nouvelles connexions échoueront jusqu'au redéploiement de ciphera-web / production, lancé automatiquement.");
  expect(state.sent.filter((s) => s.path.endsWith("/rotate"))).toHaveLength(0);
  fireEvent.click(within(dialog).getByRole("button", { name: "Régénérer" }));
  await waitFor(() => expect(state.sent.filter((s) => s.path.endsWith("/rotate"))).toHaveLength(1));
  // La liste relue porte l'opération en attente : « rotation en cours », changements grisés (D15).
  expect(await within(pg).findByText(/Rotation en cours/)).toBeInTheDocument();
  expect(within(pg).getByText(/· rotation en cours/)).toBeInTheDocument();
  for (const name of ["Afficher le mot de passe", "Régénérer le mot de passe", "Ajouter un réplica", "Délier"]) expect(within(pg).getByRole("button", { name })).toBeDisabled();
  const menu = await openMenu(PG_ID, "prod-main");
  for (const name of ["Augmenter le stockage", "Redémarrer", "Délier"]) expect(within(menu).getByRole("menuitem", { name })).toHaveAttribute("data-disabled");
  // La suppression reste possible pour l'administration.
  expect(within(menu).getByRole("menuitem", { name: "Supprimer" })).not.toHaveAttribute("data-disabled");
});

/** Horloge figée des tests de « Relancer » (seul `Date` est simulé : les minuteries restent réelles). */
const NOW = Date.parse("2027-01-01T12:00:00Z");
const ago = (ms: number) => new Date(NOW - ms).toISOString();

/** prod-main avec une opération en attente demandée il y a `sinceMs` et envoyée à `sentAt`. */
function pendingRestart(sinceMs: number, sentAt: string | null) {
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(NOW);
  state.databases = state.databases.map((d) => (d.id === PG_ID ? { ...d, pending_op: "restart", pending_op_since: ago(sinceMs), pending_op_sent_at: sentAt } : d));
}

it("canRetry compte depuis la demande, pas depuis le dernier envoi", () => {
  const d = { pending_op: "restart", pending_op_since: ago(RETRY_AFTER_MS) };
  expect(canRetry(d, NOW)).toBe(true);
  expect(canRetry(d, NOW - 1)).toBe(false);
  expect(canRetry({ ...d, pending_op: null }, NOW)).toBe(false);
  expect(canRetry({ ...d, pending_op_since: null }, NOW)).toBe(false);
});

it("« Relancer » n'apparaît pas pendant les premières minutes", async () => {
  pendingRestart(2 * 60_000, ago(2 * 60_000));
  mount();
  const pg = await toggle(PG_ID);
  expect(await within(pg).findByText(/Redémarrage en cours/)).toBeInTheDocument();
  expect(within(pg).queryByRole("button", { name: "Relancer" })).toBeNull();
});

it("« Relancer » renvoie une opération sans accusé et reste affiché après le renvoi", async () => {
  // Renvoyée par le serveur à l'instant : le bouton ne dépend pas du dernier envoi.
  pendingRestart(10 * 60_000, ago(0));
  mount();
  const pg = await toggle(PG_ID);
  expect(await within(pg).findByText(/L'agent n'a pas encore répondu/)).toBeInTheDocument();
  fireEvent.click(within(pg).getByRole("button", { name: "Relancer" }));
  await waitFor(() => expect(state.sent.filter((s) => s.path === `/api/databases/${PG_ID}/ops/retry`)).toHaveLength(1));
  expect(await screen.findByText("Opération renvoyée à l'agent.")).toBeInTheDocument();
  expect(within(pg).getByRole("button", { name: "Relancer" })).toBeInTheDocument();
  expect(within(pg).getByText(/Redémarrage en cours/)).toBeInTheDocument();
});

it("« Relancer » jamais proposé au lecteur", async () => {
  state.me = { ...state.me, role: "viewer" };
  pendingRestart(10 * 60_000, null);
  mount();
  const pg = await toggle(PG_ID);
  expect(await within(pg).findByText(/Redémarrage en cours/)).toBeInTheDocument();
  expect(within(pg).queryByRole("button", { name: "Relancer" })).toBeNull();
});

it("ajouter un réplica absent hors PostgreSQL", async () => {
  mount();
  const mysql = await toggle(MYSQL_ID);
  await within(mysql).findByRole("region", { name: "Connexion" });
  expect(within(mysql).queryByRole("button", { name: "Ajouter un réplica" })).toBeNull();
  expect(within(mysql).getByRole("button", { name: "Régénérer le mot de passe" })).toBeInTheDocument();
  await toggle(MYSQL_ID);
  const pg = await toggle(PG_ID);
  fireEvent.click(await within(pg).findByRole("button", { name: "Ajouter un réplica" }));
  await waitFor(() => expect(state.sent.find((s) => s.path.endsWith("/replicas"))?.body).toEqual({ count: 2 }));
});

it("supprimer exige le nom exact", async () => {
  mount();
  const menu = await openMenu(MYSQL_ID, "auth");
  fireEvent.click(within(menu).getByRole("menuitem", { name: "Supprimer" }));
  const dialog = await screen.findByRole("dialog", { name: "Supprimer auth ?" });
  expect(dialog).toHaveTextContent("Les données sont effacées définitivement ; aucune sauvegarde n'existe encore.");
  const confirm = within(dialog).getByRole("textbox", { name: "Saisissez auth pour confirmer" });
  const go = within(dialog).getByRole("button", { name: "Supprimer" });
  fireEvent.change(within(dialog).getByLabelText("Votre mot de passe"), { target: { value: ACCOUNT_PASSWORD } });
  fireEvent.change(confirm, { target: { value: "aut" } });
  expect(within(dialog).getByText("Le nom ne correspond pas.")).toBeInTheDocument();
  expect(go).toBeDisabled();
  fireEvent.change(confirm, { target: { value: "Auth" } });
  expect(go).toBeDisabled();
  fireEvent.change(confirm, { target: { value: "auth" } });
  expect(go).toBeEnabled();
  fireEvent.click(go);
  await waitFor(() => expect(state.sent.find((s) => s.method === "DELETE")?.body).toEqual({ confirm_name: "auth", password: ACCOUNT_PASSWORD }));
  await waitFor(() => expect(screen.queryByTestId(`database-${MYSQL_ID}`)).toBeNull());
  expect(await row(PG_ID)).toBeInTheDocument();
});

it("annuler pendant la confirmation n'affiche jamais le mot de passe", async () => {
  let release!: () => void;
  const gate = new Promise<void>((r) => (release = r));
  let answered = false;
  server.use(
    http.post("*/api/databases/:id/credentials", async () => {
      await gate;
      answered = true;
      const d = state.databases.find((x) => x.id === PG_ID)!;
      return HttpResponse.json({ database: d.user, host: d.host, port: d.port, user: d.user, password: state.secret, url: `postgres://${d.user}:${state.secret}@${d.host}:${d.port}/${d.user}`, replicas: [] });
    }),
  );
  mount();
  const pg = await toggle(PG_ID);
  fireEvent.click(await within(pg).findByRole("button", { name: "Afficher le mot de passe" }));
  const dialog = await screen.findByRole("dialog", { name: "Afficher le mot de passe de prod-main ?" });
  fireEvent.change(within(dialog).getByLabelText("Votre mot de passe"), { target: { value: ACCOUNT_PASSWORD } });
  fireEvent.click(within(dialog).getByRole("button", { name: "Afficher" }));
  // Fenêtre fermée pendant la requête, puis la réponse arrive : elle est ignorée.
  fireEvent.click(within(dialog).getByRole("button", { name: "Annuler" }));
  await waitFor(() => expect(screen.queryByRole("dialog", { name: "Afficher le mot de passe de prod-main ?" })).toBeNull());
  release();
  await waitFor(() => expect(answered).toBe(true));
  await new Promise((r) => setTimeout(r, 50));
  expect(text(pg)).toHaveTextContent("••••••••");
  expect(document.body.textContent).not.toContain(state.secret);
});

it("la rotation réussie efface aussitôt le mot de passe révélé", async () => {
  // Le serveur a déjà conclu la rotation : la liste relue ne porte aucune opération en attente.
  server.use(http.post("*/api/databases/:id/rotate", async ({ request, params }) => {
    state.sent.push({ method: request.method, path: `/api/databases/${String(params.id)}/rotate`, body: null });
    return HttpResponse.json({ op_id: "00000000-0000-4000-8000-00000000e0d2" }, { status: 202 });
  }));
  const { client } = mount();
  const pg = await reveal();
  // Cas vu en CI : la relecture de la liste revient avant que React ne rende l'état « rotation en
  // attente » posé dans le cache. On le reproduit en neutralisant cette mise à jour du cache :
  // l'effacement ne doit pas en dépendre.
  vi.spyOn(client, "setQueryData").mockImplementation(() => undefined);
  fireEvent.click(within(pg).getByRole("button", { name: "Régénérer le mot de passe" }));
  const dialog = await screen.findByRole("dialog", { name: "Régénérer le mot de passe de prod-main ?" });
  fireEvent.click(within(dialog).getByRole("button", { name: "Régénérer" }));
  await waitFor(() => expect(state.sent.filter((s) => s.path.endsWith("/rotate"))).toHaveLength(1));
  await waitFor(() => expect(text(pg)).toHaveTextContent("••••••••"));
  expect(document.body.textContent).not.toContain(state.secret);
  // La relecture (sans opération en attente) ne ramène pas le mot de passe.
  await waitFor(() => expect(client.isFetching({ queryKey: ["databases"] })).toBe(0));
  expect(text(pg)).toHaveTextContent("••••••••");
  expect(document.body.textContent).not.toContain(state.secret);
});

it("onglets de connexion au clavier", async () => {
  mount();
  const pg = await toggle(PG_ID);
  const uri = await within(pg).findByRole("tab", { name: "URI" });
  expect(uri).toHaveAttribute("tabindex", "0");
  expect(within(pg).getByRole("tab", { name: "CLI" })).toHaveAttribute("tabindex", "-1");
  expect(within(pg).getByRole("tabpanel")).toHaveAttribute("aria-labelledby", uri.id);
  fireEvent.keyDown(uri, { key: "ArrowRight" });
  const cli = within(pg).getByRole("tab", { name: "CLI" });
  expect(cli).toHaveAttribute("aria-selected", "true");
  expect(cli).toHaveFocus();
  expect(within(pg).getByRole("tabpanel", { name: "CLI" })).toHaveTextContent(/^psql /);
  fireEvent.keyDown(cli, { key: "End" });
  expect(within(pg).getByRole("tab", { name: ".env" })).toHaveAttribute("aria-selected", "true");
  fireEvent.keyDown(within(pg).getByRole("tab", { name: ".env" }), { key: "ArrowRight" });
  expect(uri).toHaveAttribute("aria-selected", "true");
});
