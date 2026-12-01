import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, it, vi } from "vitest";

import { ToastProvider } from "@/design-system";
import { setCsrfToken } from "@/lib/api/csrf";
import { GITHUB_CONNECTED, GITHUB_DISCONNECTED, GITHUB_INSTALLATIONS_UNKNOWN, GITHUB_INSTALLED_ALL, GITHUB_INSTALLED_SELECTED, GITHUB_INSTALLED_SEVERAL, GITHUB_INSTALLED_STALE, GITHUB_INSTALLED_SUSPENDED } from "@/mocks/fixtures/github";

import type { GithubStatus } from "./api";
import { ConnectorsPage } from "./ConnectorsPage";

let status: GithubStatus;
let manifestPosts: { csrf: string | null; body: unknown }[];
let callbacks: URLSearchParams[];
let callbackReply: () => Response;

const server = setupServer(
  http.get("*/api/connectors/github", () => HttpResponse.json(status)),
  http.post("*/api/connectors/github/manifest", async ({ request }) => {
    manifestPosts.push({ csrf: request.headers.get("x-csrf-token"), body: await request.json() });
    return HttpResponse.json({ manifest: { name: "Ciphera ab12cd", default_events: ["push"] }, post_url: "https://github.com/settings/apps/new?state=st4te" });
  }),
  http.get("*/api/connectors/github/callback", ({ request }) => {
    callbacks.push(new URL(request.url).searchParams);
    return callbackReply();
  }),
);

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterAll(() => server.close());
beforeEach(() => {
  status = GITHUB_DISCONNECTED;
  manifestPosts = [];
  callbacks = [];
  callbackReply = () => HttpResponse.json(GITHUB_CONNECTED);
  setCsrfToken("csrf-1");
  localStorage.clear();
});
afterEach(() => {
  server.resetHandlers();
  vi.restoreAllMocks();
});

function renderPage(search: { code?: string; state?: string; installation_id?: string } = {}) {
  const clearSearch = vi.fn();
  render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <ToastProvider>
        <ConnectorsPage search={search} clearSearch={clearSearch} />
      </ToastProvider>
    </QueryClientProvider>,
  );
  return { clearSearch };
}

it("seule la carte GitHub est active ; les autres portent leur version", async () => {
  renderPage();
  expect(await screen.findByText("Aucun connecteur actif.")).toBeInTheDocument();
  const githubCard = screen.getByTestId("connector-github");
  expect(within(githubCard).getByRole("button", { name: "Connecter" })).toBeEnabled();
  const cloudflare = screen.getByTestId("connector-cloudflare");
  expect(within(cloudflare).getByText("v0.2")).toBeInTheDocument();
  expect(within(cloudflare).getByRole("button", { name: "Connecter" })).toBeDisabled();
  expect(within(screen.getByTestId("connector-claude")).getByText("v0.3")).toBeInTheDocument();
});

it("Connecter GitHub : demande le manifest (CSRF) puis soumet le formulaire GitHub", async () => {
  const submit = vi.spyOn(HTMLFormElement.prototype, "submit").mockImplementation(() => undefined);
  renderPage();
  fireEvent.click(within(await screen.findByTestId("connector-github")).getByRole("button", { name: "Connecter" }));
  fireEvent.click(screen.getByRole("button", { name: "Autoriser sur GitHub" }));
  await waitFor(() => expect(submit).toHaveBeenCalledTimes(1));
  expect(manifestPosts).toEqual([{ csrf: "csrf-1", body: { panel_url: window.location.origin } }]);
  const form = submit.mock.contexts[0] as HTMLFormElement;
  expect(form.method).toBe("post");
  expect(form.action).toBe("https://github.com/settings/apps/new?state=st4te");
  const field = form.querySelector("input[name=manifest]") as HTMLInputElement;
  expect(JSON.parse(field.value)).toEqual({ name: "Ciphera ab12cd", default_events: ["push"] });
  expect(localStorage.length).toBe(0);
});

it("retour de GitHub : convertit le code une fois et affiche l'App connectée", async () => {
  const { clearSearch } = renderPage({ code: "c0de", state: "st4te" });
  await waitFor(() => expect(clearSearch).toHaveBeenCalled());
  expect(callbacks).toHaveLength(1);
  expect(callbacks[0].get("code")).toBe("c0de");
  expect(callbacks[0].get("state")).toBe("st4te");
  expect(await screen.findByText("Connectés")).toBeInTheDocument();
  expect(screen.getByText("acme")).toBeInTheDocument();
  expect(screen.queryByTestId("connector-github")).not.toBeInTheDocument();
  expect(localStorage.length).toBe(0);
});

it("retour refusé (state invalide) : le message s'affiche", async () => {
  callbackReply = () => HttpResponse.json({ error: { code: "invalid_state", message: "Lien de retour GitHub invalide ou expiré : recommencez la connexion." } }, { status: 400 });
  renderPage({ code: "c0de", state: "bad" });
  expect(await screen.findByText("Lien de retour GitHub invalide ou expiré : recommencez la connexion.")).toBeInTheDocument();
});

it("aucun connecteur : l'en-tête propose « Ajouter un connecteur »", async () => {
  renderPage();
  await screen.findByText("Aucun connecteur actif.");
  expect(screen.getByRole("button", { name: "Ajouter un connecteur" })).toBeEnabled();
  expect(screen.queryByText("Tous les connecteurs disponibles sont connectés")).not.toBeInTheDocument();
});

it("App connectée sans installation : « À installer » et lien « Installer » mis en avant", async () => {
  status = GITHUB_CONNECTED;
  renderPage();
  const row = await screen.findByTestId("connected-github");
  expect(within(row).getByText("À installer")).toBeInTheDocument();
  expect(within(row).queryByText("Actif")).not.toBeInTheDocument();
  const install = within(row).getByRole("link", { name: "Installer" });
  expect(install).toHaveAttribute("href", "https://github.com/apps/ciphera-ab12cd/installations/new");
  expect(install).toHaveAttribute("rel", "noopener noreferrer");
  // En-tête : pas de « tout est prêt », mais l'action « Installer GitHub ».
  expect(screen.queryByText("Tous les connecteurs disponibles sont connectés")).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Ajouter un connecteur" })).not.toBeInTheDocument();
  expect(screen.getByRole("link", { name: "Installer GitHub" })).toHaveAttribute("href", "https://github.com/apps/ciphera-ab12cd/installations/new");
  // Tiroir : aucune installation, lien d'installation.
  fireEvent.click(within(row).getByRole("button", { name: "Configurer" }));
  const drawer = await screen.findByRole("dialog", { name: "Configuration de GitHub" });
  expect(within(drawer).getByText("L'App n'est installée sur aucun compte.")).toBeInTheDocument();
  expect(within(drawer).getByRole("link", { name: "Installer sur GitHub" })).toHaveAttribute("href", "https://github.com/apps/ciphera-ab12cd/installations/new");
});

it("installation sur tous les dépôts : plus de bouton « Installer », gestion de l'accès dans le tiroir", async () => {
  status = GITHUB_INSTALLED_ALL;
  renderPage();
  const row = await screen.findByTestId("connected-github");
  expect(within(row).getByText("Tous les dépôts")).toBeInTheDocument();
  expect(within(row).getByText("Actif")).toBeInTheDocument();
  expect(within(row).queryByRole("link", { name: "Installer" })).not.toBeInTheDocument();
  // En-tête : état clair, lu par les lecteurs d'écran, sans bouton désactivé.
  const done = screen.getByRole("status", { name: "Tous les connecteurs disponibles sont connectés" });
  expect(done).toHaveTextContent("Tous les connecteurs disponibles sont connectés");
  expect(screen.queryByRole("button", { name: "Ajouter un connecteur" })).not.toBeInTheDocument();
  fireEvent.click(within(row).getByRole("button", { name: "Configurer" }));
  const drawer = await screen.findByRole("dialog", { name: "Configuration de GitHub" });
  const manage = within(drawer).getByRole("link", { name: "Gérer l'accès sur GitHub" });
  expect(manage).toHaveAttribute("href", "https://github.com/settings/installations/4242");
  expect(manage).toHaveAttribute("rel", "noopener noreferrer");
  expect(manage).toHaveAttribute("target", "_blank");
  expect(within(drawer).getByRole("link", { name: "Installer sur un autre compte" })).toHaveAttribute("href", "https://github.com/apps/ciphera-ab12cd/installations/new");
});

it("installation sur certains dépôts : « 3 dépôts » et « Ajouter des dépôts »", async () => {
  status = GITHUB_INSTALLED_SELECTED;
  renderPage();
  const row = await screen.findByTestId("connected-github");
  expect(within(row).getByText("3 dépôts")).toBeInTheDocument();
  // Compte : celui de l'installation, pas le propriétaire de l'App.
  expect(within(row).getByText("acme-corp")).toBeInTheDocument();
  expect(within(row).queryByText("acme")).not.toBeInTheDocument();
  expect(within(row).queryByRole("link", { name: "Installer" })).not.toBeInTheDocument();
  const add = within(row).getByRole("link", { name: "Ajouter des dépôts" });
  expect(add).toHaveAttribute("href", "https://github.com/organizations/acme-corp/settings/installations/77");
  expect(add).toHaveAttribute("rel", "noopener noreferrer");
  expect(screen.getByRole("status", { name: "Tous les connecteurs disponibles sont connectés" })).toBeInTheDocument();
});

it("plusieurs comptes : liste dans le tiroir, « Installer sur un autre compte » dans le tiroir seulement", async () => {
  status = GITHUB_INSTALLED_SEVERAL;
  renderPage();
  const row = await screen.findByTestId("connected-github");
  expect(within(row).getByText("2 comptes")).toBeInTheDocument();
  expect(within(row).queryByRole("link")).not.toBeInTheDocument();
  expect(screen.queryByRole("link", { name: "Installer sur un autre compte" })).not.toBeInTheDocument();
  fireEvent.click(within(row).getByRole("button", { name: "Configurer" }));
  const drawer = await screen.findByRole("dialog", { name: "Configuration de GitHub" });
  const items = within(drawer).getAllByTestId("github-installation");
  expect(items).toHaveLength(2);
  expect(within(items[0]).getByText("acme")).toBeInTheDocument();
  expect(within(items[0]).getByText("Tous les dépôts")).toBeInTheDocument();
  expect(within(items[0]).getByRole("link", { name: "Gérer l'accès sur GitHub" })).toHaveAttribute("href", "https://github.com/settings/installations/4242");
  expect(within(items[1]).getByText("acme-corp")).toBeInTheDocument();
  expect(within(items[1]).getByText("Organisation")).toBeInTheDocument();
  expect(within(items[1]).getByText("3 dépôts")).toBeInTheDocument();
  expect(within(items[1]).getByRole("link", { name: "Ajouter des dépôts" })).toHaveAttribute("href", "https://github.com/organizations/acme-corp/settings/installations/77");
  expect(within(drawer).getByRole("link", { name: "Installer sur un autre compte" })).toBeInTheDocument();
});

it("GitHub injoignable : rien n'est affirmé sur l'installation", async () => {
  status = GITHUB_INSTALLATIONS_UNKNOWN;
  renderPage();
  const row = await screen.findByTestId("connected-github");
  expect(within(row).getByText("Non vérifié")).toBeInTheDocument();
  expect(within(row).queryByText("À installer")).not.toBeInTheDocument();
  fireEvent.click(within(row).getByRole("button", { name: "Configurer" }));
  const drawer = await screen.findByRole("dialog", { name: "Configuration de GitHub" });
  expect(within(drawer).getByText(/GitHub ne répond pas/)).toBeInTheDocument();
});

it("URL de gestion hors de github.com : aucun lien n'est rendu", async () => {
  status = { ...GITHUB_INSTALLED_SELECTED, installations: [{ ...GITHUB_INSTALLED_SELECTED.installations[0]!, manage_url: "javascript:alert(1)" }] };
  renderPage();
  const row = await screen.findByTestId("connected-github");
  expect(within(row).getByText("3 dépôts")).toBeInTheDocument();
  expect(within(row).queryByRole("link", { name: "Ajouter des dépôts" })).not.toBeInTheDocument();
});

it("retour sur la fenêtre : le statut se rafraîchit", async () => {
  status = GITHUB_CONNECTED;
  renderPage();
  const row = await screen.findByTestId("connected-github");
  expect(within(row).getByText("À installer")).toBeInTheDocument();
  status = GITHUB_INSTALLED_ALL;
  fireEvent.focus(window);
  expect(await within(row).findByText("Tous les dépôts")).toBeInTheDocument();
});

it("retour sur l'onglet : `visibilitychange` puis `focus` ne donnent qu'une requête", async () => {
  status = GITHUB_CONNECTED;
  let reads = 0;
  server.use(
    http.get("*/api/connectors/github", async () => {
      reads += 1;
      await new Promise((r) => setTimeout(r, 50));
      return HttpResponse.json(status);
    }),
  );
  renderPage();
  const row = await screen.findByTestId("connected-github");
  expect(reads).toBe(1);
  status = GITHUB_INSTALLED_ALL;
  document.dispatchEvent(new Event("visibilitychange"));
  fireEvent.focus(window);
  expect(await within(row).findByText("Tous les dépôts")).toBeInTheDocument();
  expect(reads).toBe(2);
});

it("installation suspendue : « Suspendue », pas de pastille « tout est connecté », lien pour la réactiver", async () => {
  status = GITHUB_INSTALLED_SUSPENDED;
  renderPage();
  const row = await screen.findByTestId("connected-github");
  expect(within(row).getByText("Suspendue")).toBeInTheDocument();
  expect(within(row).queryByText("Actif")).not.toBeInTheDocument();
  expect(within(row).getByText("acme-corp")).toBeInTheDocument();
  expect(screen.queryByRole("status", { name: "Tous les connecteurs disponibles sont connectés" })).not.toBeInTheDocument();
  const reactivate = screen.getByRole("link", { name: "Réactiver GitHub" });
  expect(reactivate).toHaveAttribute("href", "https://github.com/organizations/acme-corp/settings/installations/77");
  expect(reactivate).toHaveAttribute("rel", "noopener noreferrer");
  // En-tête du tiroir : l'état est écrit, pas seulement porté par la couleur.
  fireEvent.click(within(row).getByRole("button", { name: "Configurer" }));
  const drawer = await screen.findByRole("dialog", { name: "Configuration de GitHub" });
  expect(within(drawer).getByText("Suspendue · acme")).toBeInTheDocument();
});

it("plusieurs installations toutes suspendues : « Suspendue », jamais « Actif »", async () => {
  const one = GITHUB_INSTALLED_SEVERAL.installations;
  status = { ...GITHUB_INSTALLED_SEVERAL, installations: one.map((i) => ({ ...i, suspended: true })) };
  renderPage();
  const row = await screen.findByTestId("connected-github");
  expect(within(row).getByText("Suspendue")).toBeInTheDocument();
  expect(within(row).getByText("2 comptes")).toBeInTheDocument();
  expect(within(row).queryByText("Actif")).not.toBeInTheDocument();
  expect(screen.queryByRole("status", { name: "Tous les connecteurs disponibles sont connectés" })).not.toBeInTheDocument();
});

it("état périmé : la liste connue reste affichée avec une note", async () => {
  status = GITHUB_INSTALLED_STALE;
  renderPage();
  const row = await screen.findByTestId("connected-github");
  expect(within(row).getByText("Tous les dépôts")).toBeInTheDocument();
  fireEvent.click(within(row).getByRole("button", { name: "Configurer" }));
  const drawer = await screen.findByRole("dialog", { name: "Configuration de GitHub" });
  expect(within(drawer).getByText("Dernier état connu : GitHub ne répond pas pour le moment.")).toBeInTheDocument();
  expect(within(drawer).getByText("Actif · acme")).toBeInTheDocument();
});

it("en-tête du tiroir sans installation : « À installer » écrit", async () => {
  status = GITHUB_CONNECTED;
  renderPage();
  const row = await screen.findByTestId("connected-github");
  fireEvent.click(within(row).getByRole("button", { name: "Configurer" }));
  const drawer = await screen.findByRole("dialog", { name: "Configuration de GitHub" });
  expect(within(drawer).getByText("À installer · acme")).toBeInTheDocument();
});

it("compteur de l'en-tête au singulier", async () => {
  status = GITHUB_INSTALLED_ALL;
  renderPage();
  expect(await screen.findByText("1 connecté sur 9")).toBeInTheDocument();
});

it("retour de l'installation (installation_id) : le statut déjà chargé est relu", async () => {
  status = GITHUB_CONNECTED;
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const clearSearch = vi.fn();
  const tree = (search: { installation_id?: string }) => (
    <QueryClientProvider client={client}>
      <ToastProvider>
        <ConnectorsPage search={search} clearSearch={clearSearch} />
      </ToastProvider>
    </QueryClientProvider>
  );
  const { rerender } = render(tree({}));
  expect(await screen.findByText("À installer")).toBeInTheDocument();
  // GitHub renvoie sur /connectors?installation_id=… : le statut garde est relu.
  status = GITHUB_INSTALLED_ALL;
  rerender(tree({ installation_id: "4242" }));
  await waitFor(() => expect(clearSearch).toHaveBeenCalled());
  expect(await screen.findByText("Tous les dépôts")).toBeInTheDocument();
});

it("déconnexion : le lien vers les réglages de l'App sur GitHub et « supprimez-la aussi sur GitHub » s'affichent", async () => {
  status = GITHUB_CONNECTED;
  server.use(
    http.delete("*/api/connectors/github", () => {
      status = GITHUB_DISCONNECTED;
      return new HttpResponse(null, { status: 204 });
    }),
  );
  renderPage();
  fireEvent.click(await screen.findByRole("button", { name: "Déconnecter" }));
  const dialog = await screen.findByRole("dialog");
  expect(within(dialog).getByText(/supprimez-la aussi sur GitHub/i)).toBeInTheDocument();
  fireEvent.click(within(dialog).getByRole("button", { name: "Déconnecter" }));
  expect(await screen.findByText(/supprimez-la aussi sur GitHub\./)).toBeInTheDocument();
  expect(screen.getByRole("link", { name: "Ouvrir les réglages de l'App" })).toHaveAttribute("href", GITHUB_CONNECTED.app!.html_url);
});
