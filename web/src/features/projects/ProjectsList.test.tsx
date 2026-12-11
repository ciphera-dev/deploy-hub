import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory } from "@tanstack/react-router";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useState } from "react";
import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, it, vi } from "vitest";

import { AppProviders, createAppQueryClient } from "@/app/providers";
import { createAppRouter } from "@/app/router";
import { ToastProvider } from "@/design-system";
import { POLL_MS } from "@/features/deployments/api";
import { setCsrfToken } from "@/lib/api/csrf";
import { PROJECT_SUMMARIES } from "@/mocks/fixtures/projects";

import { ProjectsList } from "./ProjectsList";

let projects: typeof PROJECT_SUMMARIES;
let listCalls = 0;
const server = setupServer(
  http.get("*/api/me", () => HttpResponse.json({ id: "u1", name: "Alice Martin", email: "alice@example.com", role: "owner", csrf_token: "csrf-1" })),
  http.get("*/api/projects", () => {
    listCalls += 1;
    return HttpResponse.json(projects);
  }),
);

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterAll(() => server.close());
beforeEach(() => {
  projects = PROJECT_SUMMARIES;
  listCalls = 0;
  setCsrfToken("csrf-1");
});
afterEach(() => server.resetHandlers());

/** Filtre d'environnement tenu par le parent (l'URL dans l'application). */
function WithFilter({ open }: { open: (id: string, env?: string) => void }) {
  const [env, setEnv] = useState<string | undefined>();
  return <ProjectsList open={open} envFilter={env} onEnvFilter={setEnv} />;
}

function renderList(open = vi.fn()) {
  render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <ToastProvider>
        <WithFilter open={open} />
      </ToastProvider>
    </QueryClientProvider>,
  );
  return open;
}

const rowOf = (name: string) => screen.getByText(name).closest("[data-project]") as HTMLElement;

it("affiche une ligne par projet avec statut, build et branche", async () => {
  renderList();
  for (const p of PROJECT_SUMMARIES) expect(await screen.findByText(p.name)).toBeInTheDocument();
  const web = within(rowOf("ciphera-web"));
  // Tous les environnements du projet, production en tête.
  expect(web.getByText("production, staging, qa · Railpack · main")).toBeInTheDocument();
  expect(web.getByText("En ligne")).toBeInTheDocument();
  expect(within(rowOf("billing-api")).getByText("Échec du build")).toBeInTheDocument();
  expect(within(rowOf("marketing-site")).getByText("Pas encore déployé")).toBeInTheDocument();
  expect(within(rowOf("dashboard-v2")).getByText("Build en cours")).toBeInTheDocument();
  expect(within(rowOf("marketing-site")).getByText("production · Compose · develop")).toBeInTheDocument();
  expect(within(rowOf("cache")).getByText("production · Image")).toBeInTheDocument();
  // Aucun domaine n'existe encore : pas de domaine inventé.
  expect(document.body.textContent).not.toContain("ciphera.app");
});

const shown = () => [...document.querySelectorAll("[data-project]")].map((r) => r.getAttribute("data-project")).sort();

it("R63 : un échec avant ou pendant le build n'est plus « Pas encore déployé », libellé selon l'étape", async () => {
  renderList();
  await screen.findByText("trading-signals");
  // Refus de la politique Compose au premier déploiement (signalé par l'agent à l'étape start).
  const trading = within(rowOf("trading-signals"));
  expect(trading.getByText("Échec du démarrage")).toBeInTheDocument();
  expect(trading.queryByText("Pas encore déployé")).not.toBeInTheDocument();
  // Échec avant toute étape : libellé générique, jamais « build ».
  expect(within(rowOf("status-page")).getByText("Échec du déploiement")).toBeInTheDocument();
  // Ancienne version en ligne, nouvelle en échec : en ligne, avec l'indice.
  const docs = within(rowOf("docs"));
  expect(docs.getByText("En ligne")).toBeInTheDocument();
  expect(docs.getByText("Dernier déploiement en échec")).toBeInTheDocument();
  expect(within(rowOf("ciphera-web")).queryByText("Dernier déploiement en échec")).not.toBeInTheDocument();
  expect(within(rowOf("billing-api")).queryByText("Dernier déploiement en échec")).not.toBeInTheDocument();
  expect(within(rowOf("edge-proxy")).getByText("Serveur injoignable")).toBeInTheDocument();
  expect(within(rowOf("mailer")).getByText("Hors ligne")).toBeInTheDocument();
  expect(within(rowOf("metrics-worker")).getByText("Arrêté")).toBeInTheDocument();
});

it("onglets d'après l'état réel, avec compteurs ; l'environnement reste une information de la ligne", async () => {
  renderList();
  await screen.findByText("ciphera-web");
  const tabs = screen.getByRole("tablist", { name: "Filtrer les projets par état" });
  // Nom lu par un lecteur d'ecran : libelle et compteur separes (« En ligne, 3 »), dans l'ordre.
  const names = ["Tous, 12", "En ligne, 3", "En cours, 1", "En erreur, 5", "Arrêtés, 1", "Jamais déployés, 2"];
  expect(within(tabs).getAllByRole("tab")).toEqual(names.map((name) => within(tabs).getByRole("tab", { name })));
  expect(within(tabs).queryByRole("tab", { name: /Production/ })).not.toBeInTheDocument();
  expect(within(rowOf("trading-signals")).getByText("production · Compose · main")).toBeInTheDocument();
  const pick = (name: RegExp) => fireEvent.click(within(tabs).getByRole("tab", { name }));
  pick(/En ligne/);
  expect(shown()).toEqual(["auth-service", "ciphera-web", "docs"]);
  pick(/En cours/);
  expect(shown()).toEqual(["dashboard-v2"]);
  pick(/En erreur/);
  expect(shown()).toEqual(["billing-api", "edge-proxy", "mailer", "status-page", "trading-signals"]);
  pick(/Arrêtés/);
  expect(shown()).toEqual(["metrics-worker"]);
  pick(/Jamais déployés/);
  expect(shown()).toEqual(["cache", "marketing-site"]);
  expect(within(tabs).getByRole("tab", { name: /Jamais déployés/ })).toHaveAttribute("aria-selected", "true");
  pick(/Tous/);
  expect(shown()).toHaveLength(12);
});

it("un onglet vide reste visible avec 0 et affiche « Aucun projet dans cette vue. »", async () => {
  projects = PROJECT_SUMMARIES.filter((p) => p.status !== "stopped");
  renderList();
  await screen.findByText("ciphera-web");
  const stopped = within(screen.getByRole("tablist", { name: "Filtrer les projets par état" })).getByRole("tab", { name: "Arrêtés, 0" });
  fireEvent.click(stopped);
  expect(screen.getByText("Aucun projet dans cette vue.")).toBeInTheDocument();
});

it("la liste est relue tant qu'un déploiement est en cours : l'échec apparaît sans recharger", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  try {
    const failed = PROJECT_SUMMARIES.find((p) => p.name === "trading-signals")!;
    projects = [{ ...failed, status: "building", last_failure: null }];
    renderList();
    await screen.findByText("trading-signals");
    expect(within(rowOf("trading-signals")).getByText("Build en cours")).toBeInTheDocument();
    projects = [failed];
    await vi.advanceTimersByTimeAsync(POLL_MS);
    await waitFor(() => expect(within(rowOf("trading-signals")).getByText("Échec du démarrage")).toBeInTheDocument());
    const calls = listCalls;
    // Plus rien en cours : plus de relecture.
    await vi.advanceTimersByTimeAsync(POLL_MS * 3);
    expect(listCalls).toBe(calls);
  } finally {
    vi.useRealTimers();
  }
});

it("fermer la modale de création relit la liste (le premier déploiement part après la création)", async () => {
  renderList();
  await screen.findByText("ciphera-web");
  const before = listCalls;
  fireEvent.click(screen.getByRole("button", { name: "Importer un dépôt" }));
  fireEvent.click(await screen.findByRole("button", { name: "Annuler" }));
  await waitFor(() => expect(listCalls).toBeGreaterThan(before));
});

it("déplier un projet en échec montre le bandeau, pas un projet en ligne", async () => {
  renderList();
  await screen.findByText("billing-api");
  fireEvent.click(screen.getByText("billing-api"));
  expect(screen.getByText("Le dernier déploiement a échoué à l'étape Build. Aucune version n'est en ligne.")).toBeInTheDocument();
  expect(screen.getByText("ciphera/billing")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Relancer" })).toBeDisabled();
  fireEvent.click(screen.getByText("ciphera-web"));
  expect(screen.queryByText(/Le dernier déploiement a échoué/)).not.toBeInTheDocument();
  expect(screen.getByText("ciphera/web")).toBeInTheDocument();
  // En ligne malgré l'échec de la nouvelle version : le bandeau le dit.
  fireEvent.click(screen.getByText("docs"));
  expect(screen.getByText("Le dernier déploiement a échoué à l'étape Healthcheck. La version précédente reste en ligne.")).toBeInTheDocument();
});

it("« Gérer » ouvre le projet", async () => {
  const open = renderList();
  await screen.findByText("auth-service");
  fireEvent.click(within(rowOf("auth-service")).getByRole("button", { name: "Gérer" }));
  expect(open).toHaveBeenCalledWith(PROJECT_SUMMARIES[3].id);
});

it("trie par nom au clic sur l'en-tête", async () => {
  renderList();
  await screen.findByText("auth-service");
  const names = () => [...document.querySelectorAll("[data-project]")].map((r) => r.getAttribute("data-project"));
  expect(names()[0]).toBe("auth-service");
  fireEvent.click(screen.getByRole("button", { name: /Détails/ }));
  expect(names()[0]).toBe("trading-signals");
});

it("liste vide : message, et l'import ouvre la modale", async () => {
  projects = [];
  renderList();
  expect(await screen.findByText("Aucun projet pour l'instant.")).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Importer un dépôt" }));
  await waitFor(() => expect(screen.getByRole("button", { name: "Annuler" })).toBeInTheDocument());
});

it("onglets par environnement : Tous, Production, Staging puis les autres, avec compteurs", async () => {
  const open = renderList();
  await screen.findByText("ciphera-web");
  const tabs = screen.getByRole("tablist", { name: "Filtrer les projets par environnement" });
  // Noms libres affichés comme onglets : première lettre en majuscule (`envLabel`), partout.
  const names = ["Tous, 12", "Production, 12", "Staging, 2", "Qa, 1"];
  expect(within(tabs).getAllByRole("tab")).toEqual(names.map((name) => within(tabs).getByRole("tab", { name })));
  fireEvent.click(within(tabs).getByRole("tab", { name: /Staging/ }));
  expect(shown()).toEqual(["auth-service", "ciphera-web"]);
  const web = within(rowOf("ciphera-web"));
  expect(web.getByText("staging · Railpack · main")).toBeInTheDocument();
  // Le statut de la liste est celui de la production : dit tel quel hors production.
  expect(web.getByText("État de la production")).toBeInTheDocument();
  // Les onglets d'état comptent dans l'environnement choisi.
  expect(within(screen.getByRole("tablist", { name: "Filtrer les projets par état" })).getByRole("tab", { name: "Tous, 2" })).toBeInTheDocument();
  // « Gérer » ouvre le projet sur cet environnement.
  fireEvent.click(web.getByRole("button", { name: "Gérer" }));
  expect(open).toHaveBeenCalledWith(PROJECT_SUMMARIES[0]!.id, "staging");
  fireEvent.click(within(tabs).getByRole("tab", { name: /^Qa/ }));
  expect(shown()).toEqual(["ciphera-web"]);
  fireEvent.click(within(tabs).getByRole("tab", { name: /Production/ }));
  expect(shown()).toHaveLength(12);
  expect(within(rowOf("ciphera-web")).queryByText("État de la production")).toBeNull();
  fireEvent.click(within(rowOf("ciphera-web")).getByRole("button", { name: "Gérer" }));
  expect(open).toHaveBeenLastCalledWith(PROJECT_SUMMARIES[0]!.id, "production");
});

it("sans autre environnement que la production, pas d'onglets d'environnement", async () => {
  projects = PROJECT_SUMMARIES.map((p) => ({ ...p, environments: ["production"] }));
  renderList();
  await screen.findByText("ciphera-web");
  expect(screen.queryByRole("tablist", { name: "Filtrer les projets par environnement" })).toBeNull();
  expect(within(rowOf("ciphera-web")).getByText("production · Railpack · main")).toBeInTheDocument();
});

function mountApp(url: string) {
  const router = createAppRouter(createMemoryHistory({ initialEntries: [url] }));
  render(<AppProviders router={router} client={createAppQueryClient(router)} />);
  return router;
}

const envTabs = async () => screen.findByRole("tablist", { name: "Filtrer les projets par environnement" }, { timeout: 5000 });

it("le filtre d'environnement vit dans l'URL : lu au chargement, écrit au clic", async () => {
  const router = mountApp("/projects?env=staging");
  const tabs = await envTabs();
  expect(within(tabs).getByRole("tab", { name: "Staging, 2" })).toHaveAttribute("aria-selected", "true");
  expect(shown()).toEqual(["auth-service", "ciphera-web"]);
  fireEvent.click(within(tabs).getByRole("tab", { name: /^Qa/ }));
  await waitFor(() => expect(router.state.location.search).toEqual({ env: "qa" }));
  expect(shown()).toEqual(["ciphera-web"]);
  fireEvent.click(within(tabs).getByRole("tab", { name: /^Production/ }));
  await waitFor(() => expect(router.state.location.search).toEqual({ env: "production" }));
  expect(shown()).toHaveLength(12);
  fireEvent.click(within(tabs).getByRole("tab", { name: /^Tous/ }));
  await waitFor(() => expect(router.state.location.search).toEqual({}));
});

it("un filtre d'environnement invalide dans l'URL est ignoré", async () => {
  mountApp("/projects?env=Pas%20valide");
  const tabs = await envTabs();
  expect(within(tabs).getByRole("tab", { name: "Tous, 12" })).toHaveAttribute("aria-selected", "true");
  expect(shown()).toHaveLength(12);
});

// m4 (revue P13b) : les onglets remplacent l'entrée d'historique, et un nom inconnu quitte l'URL.
it("les onglets d'environnement remplacent l'entrée d'historique au lieu d'en empiler", async () => {
  const router = mountApp("/projects?env=staging");
  const tabs = await envTabs();
  const before = router.history.length;
  fireEvent.click(within(tabs).getByRole("tab", { name: /^Qa/ }));
  await waitFor(() => expect(router.state.location.search).toEqual({ env: "qa" }));
  fireEvent.click(within(tabs).getByRole("tab", { name: /^Tous/ }));
  await waitFor(() => expect(router.state.location.search).toEqual({}));
  expect(router.history.length).toBe(before);
});

it("un environnement inconnu de la liste (supprimé depuis) est retiré de l'URL une fois la liste chargée", async () => {
  const router = mountApp("/projects?env=ancien");
  const tabs = await envTabs();
  expect(within(tabs).getByRole("tab", { name: "Tous, 12" })).toHaveAttribute("aria-selected", "true");
  await waitFor(() => expect(router.state.location.search).toEqual({}));
  expect(router.state.location.pathname).toBe("/projects");
});
