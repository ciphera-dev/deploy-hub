import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { delay, http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, it, vi } from "vitest";

import { ToastProvider } from "@/design-system";
import { ME_QUERY_KEY } from "@/features/auth/api";
import { setCsrfToken } from "@/lib/api/csrf";
import { databaseView, ENGINES } from "@/mocks/fixtures/databases";
import { COMPOSE_FILES, composeServices, GITHUB_BRANCHES, GITHUB_REPOS, ORDINARY, REFERENCE_ANALYSIS } from "@/mocks/fixtures/github";
import { DEPLOYMENTS, queuedDeployment } from "@/mocks/fixtures/deployments";
import { PROJECT_SUMMARIES, projectDetail } from "@/mocks/fixtures/projects";
import { NODE_ID, SERVERS } from "@/mocks/fixtures/servers";

import { NewProjectModal } from "./NewProjectModal";

let posts: { csrf: string | null; body: Record<string, unknown> }[];
let reply: () => Response;
let reposReply: () => Response;
let deployReply: () => Response;
let polled: () => Response;
let deployPosts: { path: string; csrf: string | null; body: unknown }[];
let securityPatches: { path: string; csrf: string | null; body: unknown }[];
let securityReply: () => Response;
let branchesReply: () => Response;
let filesReply: () => Response;
let servicesReply: (path: string) => Response;
let analysisReply: () => Response;
let scans: string[];
let analyses: string[];
let envReply: () => Response;
let envAnalyses: string[];
let engineGets: number;

const NOT_CONNECTED = () => HttpResponse.json({ error: { code: "github_not_connected", message: "GitHub n'est pas connecté." } }, { status: 404 });

const server = setupServer(
  http.post("*/api/projects", async ({ request }) => {
    posts.push({ csrf: request.headers.get("x-csrf-token"), body: (await request.json()) as Record<string, unknown> });
    return reply();
  }),
  http.get("*/api/git/providers/github/repos", () => reposReply()),
  http.get("*/api/git/providers/github/branches", ({ request }) => {
    scans.push(new URL(request.url).pathname.split("/").pop() + new URL(request.url).search);
    return branchesReply();
  }),
  http.get("*/api/git/providers/github/compose-files", ({ request }) => {
    scans.push(new URL(request.url).pathname.split("/").pop() + new URL(request.url).search);
    return filesReply();
  }),
  http.get("*/api/git/providers/github/compose-services", ({ request }) => {
    const url = new URL(request.url);
    scans.push(url.pathname.split("/").pop() + url.search);
    return servicesReply(url.searchParams.get("path") ?? "");
  }),
  http.get("*/api/git/providers/github/compose-analysis", ({ request }) => {
    analyses.push(new URL(request.url).search);
    return analysisReply();
  }),
  http.post("*/api/projects/:id/redeploy", async ({ request }) => {
    deployPosts.push({ path: new URL(request.url).pathname, csrf: request.headers.get("x-csrf-token"), body: (await request.text()) || null });
    return deployReply();
  }),
  http.patch("*/api/projects/:id/services/:sid", async ({ request }) => {
    securityPatches.push({ path: new URL(request.url).pathname, csrf: request.headers.get("x-csrf-token"), body: await request.json() });
    return securityReply();
  }),
  http.get("*/api/deployments/:id", () => polled()),
  http.get("*/api/git/providers/github/env-analysis", ({ request }) => {
    envAnalyses.push(new URL(request.url).search);
    return envReply();
  }),
  http.get("*/api/databases/engines", () => {
    engineGets += 1;
    return HttpResponse.json(ENGINES);
  }),
);

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterAll(() => server.close());
beforeEach(() => {
  posts = [];
  reply = () => HttpResponse.json(projectDetail(PROJECT_SUMMARIES[0]), { status: 201 });
  reposReply = NOT_CONNECTED;
  branchesReply = () => HttpResponse.json(GITHUB_BRANCHES);
  filesReply = () => HttpResponse.json(COMPOSE_FILES);
  servicesReply = (path) => HttpResponse.json(composeServices(path));
  // Par defaut : aucune variable obligatoire (les tests de detection existants creent sans saisie).
  analysisReply = () => HttpResponse.json({ ...REFERENCE_ANALYSIS, variables: REFERENCE_ANALYSIS.variables.filter((v) => v.need !== "required") });
  scans = [];
  analyses = [];
  // Par defaut : aucune base attendue hors Compose.
  envReply = () => HttpResponse.json({ variables: [], expected_databases: [], truncated: false });
  envAnalyses = [];
  engineGets = 0;
  deployPosts = [];
  securityPatches = [];
  securityReply = () => HttpResponse.json({});
  deployReply = () => HttpResponse.json(queuedDeployment(PROJECT_SUMMARIES[0].id), { status: 201 });
  polled = () => HttpResponse.json(queuedDeployment(PROJECT_SUMMARIES[0].id));
  setCsrfToken("csrf-1");
});
afterEach(() => server.resetHandlers());

/**
 * Fenêtre montée avec le compte déjà chargé par le shell (`role`), posé dans le cache avant le
 * rendu : aucun état intermédiaire « rôle inconnu » à attendre.
 */
function renderModal(role: string | null = "developer") {
  const onClose = vi.fn();
  const onOpen = vi.fn();
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  if (role) client.setQueryData(ME_QUERY_KEY, { id: "u1", name: "Alice Martin", email: "alice@example.com", role, csrf_token: "csrf-1" });
  render(
    <QueryClientProvider client={client}>
      <ToastProvider>
        <NewProjectModal onClose={onClose} onOpen={onOpen} />
      </ToastProvider>
    </QueryClientProvider>,
  );
  return { onClose, onOpen };
}

/** « Créer le projet » une fois actif (inactif pendant l'analyse du fichier Compose). */
async function clickCreate() {
  const create = screen.getByRole("button", { name: "Créer le projet" });
  await waitFor(() => expect(create).toBeEnabled());
  fireEvent.click(create);
}

/** Étape « Source » (GitHub) puis passage à « Configuration ». */
function pickRepository(repository = "https://github.com/ciphera/web") {
  fireEvent.change(screen.getByLabelText("Dépôt GitHub"), { target: { value: repository } });
  fireEvent.click(screen.getByRole("button", { name: "Continuer" }));
}

it("Railpack : envoie la source Git et le build, avec le jeton CSRF", async () => {
  const { onOpen } = renderModal();
  pickRepository();
  // Nom proposé depuis le dépôt.
  expect((screen.getByLabelText("Nom du projet") as HTMLInputElement).value).toBe("web");
  fireEvent.change(screen.getByLabelText("Branche"), { target: { value: "develop" } });
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].csrf).toBe("csrf-1");
  expect(posts[0].body).toEqual({
    name: "web",
    source: { type: "git", repository: "https://github.com/ciphera/web", branch: "develop" },
    build: { kind: "railpack" },
  });
  // Le premier déploiement part à la création.
  expect(await screen.findByText("En file d'attente…")).toBeInTheDocument();
  expect(deployPosts).toEqual([{ path: `/api/projects/${PROJECT_SUMMARIES[0].id}/redeploy`, csrf: "csrf-1", body: null }]);
  fireEvent.click(screen.getByRole("button", { name: "Ouvrir le projet" }));
  expect(onOpen).toHaveBeenCalledWith(PROJECT_SUMMARIES[0].id);
});

it("un nouveau projet peut choisir son serveur", async () => {
  server.use(http.get("*/api/servers", () => HttpResponse.json(SERVERS)));
  renderModal();
  pickRepository();
  const field = await screen.findByRole("combobox", { name: "Serveur" });
  // Serveur local proposé par défaut.
  expect(field).toHaveTextContent("local");
  fireEvent.keyDown(field, { key: "Enter" });
  expect(await screen.findByRole("option", { name: /srv-ams-02/ })).toHaveAttribute("aria-disabled", "true");
  fireEvent.click(screen.getByRole("option", { name: /srv-fra-01/ }));
  expect(field).toHaveTextContent("srv-fra-01");
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body).toMatchObject({ name: "web", server_id: NODE_ID });
});

it("aucun serveur disponible : création bloquée, avec la raison", async () => {
  server.use(http.get("*/api/servers", () => HttpResponse.json(SERVERS.map((s) => ({ ...s, online: false, status: "offline" })))));
  renderModal();
  pickRepository();
  await screen.findByRole("combobox", { name: "Serveur" });
  expect(await screen.findByText(/Aucun serveur disponible/)).toBeInTheDocument();
  // Laisser à la fenêtre le temps de finir sa détection : le bouton reste bloqué.
  await new Promise((r) => setTimeout(r, 300));
  expect(screen.getByRole("button", { name: "Créer le projet" })).toBeDisabled();
  expect(posts).toHaveLength(0);
});

it("Dockerfile : envoie le chemin du Dockerfile", async () => {
  renderModal();
  pickRepository("ciphera/api");
  fireEvent.click(screen.getByRole("button", { name: /Dockerfile/ }));
  fireEvent.change(screen.getByLabelText("Chemin du Dockerfile"), { target: { value: "docker/Dockerfile.prod" } });
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body).toEqual({
    name: "api",
    source: { type: "git", repository: "ciphera/api", branch: "main" },
    build: { kind: "dockerfile", path: "docker/Dockerfile.prod" },
  });
});

it("Compose : envoie le fichier et le service exposé", async () => {
  renderModal();
  pickRepository("ciphera/site");
  fireEvent.click(screen.getByRole("button", { name: /Compose/ }));
  fireEvent.change(screen.getByLabelText("Service exposé"), { target: { value: "web" } });
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body).toEqual({
    name: "site",
    source: { type: "git", repository: "ciphera/site", branch: "main" },
    build: { kind: "compose", path: "compose.yaml", service: "web" },
  });
});

it("Image Docker : pas de build dans le corps", async () => {
  renderModal();
  fireEvent.click(screen.getByRole("button", { name: /Image Docker/ }));
  fireEvent.change(screen.getByLabelText("Image"), { target: { value: "ghcr.io/org/app:1.2" } });
  fireEvent.click(screen.getByRole("button", { name: "Continuer" }));
  expect((screen.getByLabelText("Nom du projet") as HTMLInputElement).value).toBe("app");
  expect(screen.queryByLabelText("Branche")).not.toBeInTheDocument();
  expect(screen.queryByText("Méthode de build")).not.toBeInTheDocument();
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body).toEqual({ name: "app", source: { type: "image", image: "ghcr.io/org/app:1.2" } });
});

it("refus du serveur : le message s'affiche et la saisie est conservée", async () => {
  reply = () => HttpResponse.json({ error: { code: "name_taken", message: "Ce nom de projet est déjà utilisé." } }, { status: 409 });
  renderModal();
  pickRepository();
  await clickCreate();
  expect(await screen.findByText("Ce nom de projet est déjà utilisé.")).toBeInTheDocument();
  expect((screen.getByLabelText("Nom du projet") as HTMLInputElement).value).toBe("web");
  expect(screen.queryByText("Projet créé")).not.toBeInTheDocument();
});

it("les fournisseurs non pris en charge sont visibles mais désactivés, annoncés en v0.2", () => {
  renderModal();
  for (const name of ["GitLab", "Gitea", "Bitbucket", "URL Git"]) {
    const tile = screen.getByRole("button", { name: `${name} v0.2` });
    expect(tile).toBeDisabled();
    expect(tile).toHaveAttribute("title", "Disponible en v0.2");
  }
  expect(screen.getByRole("button", { name: "GitHub" })).toBeEnabled();
});

it("« Continuer » reste inactif sans dépôt", () => {
  renderModal();
  expect(screen.getByRole("button", { name: "Continuer" })).toBeDisabled();
});

it("GitHub App connectée : choisit un dépôt dans la liste (branche par défaut reprise)", async () => {
  reposReply = () => HttpResponse.json(GITHUB_REPOS);
  branchesReply = () => HttpResponse.json({ branches: ["develop", "main"], default_branch: "develop", truncated: false });
  renderModal();
  expect(await screen.findByText("acme/web")).toBeInTheDocument();
  // La saisie libre laisse place à la liste.
  expect(screen.queryByLabelText("Dépôt GitHub")).not.toBeInTheDocument();
  fireEvent.change(screen.getByLabelText("Rechercher un dépôt"), { target: { value: "api" } });
  expect(screen.queryByText("acme/web")).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Importer acme/api" }));
  expect((screen.getByLabelText("Nom du projet") as HTMLInputElement).value).toBe("api");
  // Branches lues sur le dépôt : liste déroulante, branche par défaut du dépôt conservée.
  expect(await screen.findByRole("combobox", { name: "Branche" })).toHaveTextContent("develop");
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body).toEqual({
    name: "api",
    source: { type: "git", repository: "acme/api", branch: "develop" },
    build: { kind: "railpack" },
  });
});

it("progression : le déploiement suivi par l'API fait avancer les étapes jusqu'à « Projet en ligne »", async () => {
  const web = DEPLOYMENTS.find((d) => d.number === 4818)!;
  const running = DEPLOYMENTS.find((d) => d.number === 4821)!;
  deployReply = () => HttpResponse.json({ ...running, status: "queued", steps: [] }, { status: 201 });
  polled = () => HttpResponse.json(running);
  renderModal();
  pickRepository();
  await clickCreate();
  expect(await screen.findByText("Build en cours…", {}, { timeout: 6000 })).toBeInTheDocument();
  const stages = () => screen.getAllByRole("listitem").map((li) => li.getAttribute("data-state"));
  expect(stages()).toEqual(["done", "running", "pending", "pending"]);
  polled = () => HttpResponse.json({ ...web, id: running.id });
  expect(await screen.findByText("Projet en ligne", {}, { timeout: 6000 })).toBeInTheDocument();
  expect(stages()).toEqual(["done", "done", "done", "done"]);
  // Aucun domaine inventé : seule l'état « En ligne » est affiché.
  expect(document.body.textContent).not.toContain("ciphera.app");
}, 15000);

it("échec du premier déploiement : la cause est affichée", async () => {
  const failed = DEPLOYMENTS.find((d) => d.number === 4807)!;
  deployReply = () => HttpResponse.json({ ...failed, status: "queued", steps: [], error: null }, { status: 201 });
  polled = () => HttpResponse.json(failed);
  renderModal();
  pickRepository();
  await clickCreate();
  expect(await screen.findByText("Échec du déploiement", {}, { timeout: 6000 })).toBeInTheDocument();
  expect(screen.getByRole("alert")).toHaveTextContent("pnpm install a échoué (ERR_PNPM_LOCKFILE)");
  expect(screen.getAllByRole("listitem").map((li) => li.getAttribute("data-state"))).toEqual(["done", "failed", "pending", "pending"]);
}, 15000);

it("échec du premier déploiement sur un fichier Compose refusé : chaque point à corriger est listé", async () => {
  const failed = DEPLOYMENTS.find((d) => d.number === 4807)!;
  const cause = "Fichier Compose refusé (2 points à corriger) : services.db-grants.cap_add[0] : capacité DAC_READ_SEARCH refusée : retirez-la ; services.db-init.cap_add[0] : capacité DAC_READ_SEARCH refusée : retirez-la";
  deployReply = () => HttpResponse.json({ ...failed, status: "queued", steps: [], error: null }, { status: 201 });
  polled = () => HttpResponse.json({ ...failed, error: cause });
  renderModal();
  pickRepository();
  await clickCreate();
  expect(await screen.findByText("Échec du déploiement", {}, { timeout: 6000 })).toBeInTheDocument();
  const alert = screen.getByRole("alert");
  expect(alert).toHaveTextContent("Fichier Compose refusé (2 points à corriger) :");
  const items = within(within(alert).getByRole("list", { name: "Points à corriger" })).getAllByRole("listitem");
  expect(items.map((li) => li.textContent)).toEqual([
    "services.db-grants.cap_add[0] : capacité DAC_READ_SEARCH refusée : retirez-la",
    "services.db-init.cap_add[0] : capacité DAC_READ_SEARCH refusée : retirez-la",
  ]);
}, 15000);

it("déploiement refusé : le projet reste créé, le message s'affiche", async () => {
  deployReply = () => HttpResponse.json({ error: { code: "forbidden", message: "x" } }, { status: 403 });
  const { onOpen } = renderModal();
  pickRepository();
  await clickCreate();
  expect(await screen.findByText("Projet créé")).toBeInTheDocument();
  expect(screen.getByText(/Le premier déploiement n'a pas pu être lancé/)).toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Ouvrir le projet" }));
  expect(onOpen).toHaveBeenCalledWith(PROJECT_SUMMARIES[0].id);
});

function pickImage() {
  fireEvent.click(screen.getByRole("button", { name: /Image Docker/ }));
  fireEvent.change(screen.getByLabelText("Image"), { target: { value: "ghcr.io/org/app:1.2" } });
  fireEvent.click(screen.getByRole("button", { name: "Continuer" }));
}

it("Image Docker : « Exécuter sans root » décoché par défaut, absent pour une source Git", async () => {
  renderModal();
  pickImage();
  expect(screen.getByRole("switch", { name: "Exécuter sans root (recommandé)" })).not.toBeChecked();
  await clickCreate();
  await waitFor(() => expect(deployPosts).toHaveLength(1));
  expect(securityPatches).toHaveLength(0);
});

it("Image Docker : sans root coché, 1000:1000 est enregistré avant le premier déploiement", async () => {
  renderModal();
  pickImage();
  fireEvent.click(screen.getByRole("switch", { name: "Exécuter sans root (recommandé)" }));
  await clickCreate();
  await waitFor(() => expect(deployPosts).toHaveLength(1));
  expect(securityPatches).toHaveLength(1);
  expect(securityPatches[0]!.csrf).toBe("csrf-1");
  expect(securityPatches[0]!.body).toEqual({ run_as: "1000:1000", read_only_rootfs: false });
});

it("Image Docker : réglage refusé, le projet est créé mais aucun déploiement ne part en root", async () => {
  securityReply = () => HttpResponse.json({ error: { code: "validation_failed", message: "Utilisateur invalide." } }, { status: 422 });
  renderModal();
  pickImage();
  fireEvent.click(screen.getByRole("switch", { name: "Exécuter sans root (recommandé)" }));
  await clickCreate();
  expect(await screen.findByText(/n'a pas été enregistré/)).toBeInTheDocument();
  expect(deployPosts).toHaveLength(0);
});

it("source Git : pas d'option sans root", () => {
  renderModal();
  pickRepository();
  expect(screen.queryByRole("switch", { name: /sans root/ })).not.toBeInTheDocument();
});

it("Image Docker : sans root coché mais projet sans service, erreur affichée et aucun déploiement", async () => {
  reply = () => HttpResponse.json({ ...projectDetail(PROJECT_SUMMARIES[0]), services: [] }, { status: 201 });
  renderModal();
  pickImage();
  fireEvent.click(screen.getByRole("switch", { name: "Exécuter sans root (recommandé)" }));
  await clickCreate();
  expect(await screen.findByText(/aucun service/)).toBeInTheDocument();
  expect(securityPatches).toHaveLength(0);
  expect(deployPosts).toHaveLength(0);
});

/** App connectée : importe `acme/web` puis passe en Compose. */
async function importAndCompose() {
  reposReply = () => HttpResponse.json(GITHUB_REPOS);
  renderModal();
  fireEvent.click(await screen.findByRole("button", { name: "Importer acme/web" }));
  fireEvent.click(screen.getByRole("button", { name: /Compose/ }));
}

/** Ouvre la liste `name` et choisit l'option `option`. */
async function choose(name: string, option: string | RegExp) {
  fireEvent.keyDown(await screen.findByRole("combobox", { name }), { key: "Enter" });
  fireEvent.click(await screen.findByRole("option", { name: option }));
}

it("détection : fichier Compose et service recommandé présélectionnés depuis le dépôt", async () => {
  await importAndCompose();
  expect(await screen.findByRole("combobox", { name: "Branche" })).toHaveTextContent("main");
  expect(await screen.findByRole("combobox", { name: "Fichier Compose" })).toHaveTextContent("docker-compose.yml");
  const service = await screen.findByRole("combobox", { name: "Service exposé" });
  await waitFor(() => expect(service).toHaveTextContent("app"));
  expect(service).toHaveTextContent("Recommandé");
  // Candidats en tête, avec leur indication.
  fireEvent.keyDown(service, { key: "Enter" });
  const options = await screen.findAllByRole("option");
  expect(options.map((o) => o.textContent)).toEqual([
    "appport 3000 · build · healthcheck HTTPRecommandé",
    "workerbuild · tâche de fond",
    "pgbouncerpgbouncer · base de données",
    "migratebuild · tâche ponctuelle",
    "postgrespostgres · base de données",
    "redisredis · cache",
    "Autre…",
  ]);
  fireEvent.keyDown(options[0], { key: "Escape" });
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  // Port du service recommandé repris de l'analyse.
  expect(posts[0].body).toEqual({
    name: "web",
    source: { type: "git", repository: "acme/web", branch: "main" },
    build: { kind: "compose", path: "docker-compose.yml", service: "app" },
    internal_port: 3000,
  });
  expect(scans).toEqual([
    "branches?repo=acme%2Fweb",
    "compose-files?repo=acme%2Fweb&branch=main",
    "compose-services?repo=acme%2Fweb&branch=main&path=docker-compose.yml",
  ]);
});

it("détection : changer de fichier recharge les services et présélectionne le nouveau recommandé", async () => {
  await importAndCompose();
  await waitFor(() => expect(screen.getByRole("combobox", { name: "Service exposé" })).toHaveTextContent("app"));
  await choose("Fichier Compose", /^deploy\/compose\.prod\.yml/);
  await waitFor(() => expect(screen.getByRole("combobox", { name: "Service exposé" })).toHaveTextContent("web"));
  expect(scans).toContain("compose-services?repo=acme%2Fweb&branch=main&path=deploy%2Fcompose.prod.yml");
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body).toMatchObject({ build: { kind: "compose", path: "deploy/compose.prod.yml", service: "web" } });
});

it("détection : changer de branche relance la recherche des fichiers", async () => {
  await importAndCompose();
  await screen.findByRole("combobox", { name: "Fichier Compose" });
  await choose("Branche", /^develop/);
  await waitFor(() => expect(scans).toContain("compose-files?repo=acme%2Fweb&branch=develop"));
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body).toMatchObject({ source: { branch: "develop" } });
});

it("détection : aucun fichier Compose, la saisie manuelle reste possible", async () => {
  filesReply = () => HttpResponse.json({ files: [], default_path: null, truncated: false });
  await importAndCompose();
  expect(await screen.findByText(/Aucun fichier Compose trouvé sur cette branche/)).toBeInTheDocument();
  fireEvent.change(screen.getByLabelText("Fichier Compose"), { target: { value: "ops/stack.compose.yml" } });
  fireEvent.change(screen.getByLabelText("Service exposé"), { target: { value: "front" } });
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body).toMatchObject({ build: { kind: "compose", path: "ops/stack.compose.yml", service: "front" } });
  expect(scans.some((s) => s.startsWith("compose-services"))).toBe(false);
});

it("détection : erreur d'accès au dépôt affichée, champ libre de secours", async () => {
  filesReply = () => HttpResponse.json({ error: { code: "github_repo_not_found", message: "Dépôt introuvable, ou la GitHub App n'y est pas installée." } }, { status: 404 });
  await importAndCompose();
  expect(await screen.findByText(/Dépôt introuvable, ou la GitHub App n'y est pas installée\. Saisissez la valeur à la main\./)).toBeInTheDocument();
  expect((screen.getByLabelText("Fichier Compose") as HTMLInputElement).value).toBe("compose.yaml");
});

it("détection : fichier illisible, le service se saisit à la main", async () => {
  servicesReply = () => HttpResponse.json({ error: { code: "compose_file_invalid", message: "Fichier Compose illisible (YAML invalide ou trop complexe)." } }, { status: 422 });
  await importAndCompose();
  expect(await screen.findByText(/Fichier Compose illisible/)).toBeInTheDocument();
  fireEvent.change(screen.getByLabelText("Service exposé"), { target: { value: "web" } });
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body).toMatchObject({ build: { path: "docker-compose.yml", service: "web" } });
});

it("détection : « Autre… » ouvre la saisie libre, « Choisir dans la liste » y revient", async () => {
  await importAndCompose();
  await waitFor(() => expect(screen.getByRole("combobox", { name: "Service exposé" })).toHaveTextContent("app"));
  await choose("Service exposé", "Autre…");
  expect((screen.getByLabelText("Service exposé") as HTMLInputElement).value).toBe("app");
  // Retour à la liste, puis saisie libre d'un autre nom.
  fireEvent.click(screen.getByRole("button", { name: "Choisir dans la liste" }));
  expect(await screen.findByRole("combobox", { name: "Service exposé" })).toHaveTextContent("app");
  await choose("Service exposé", "Autre…");
  fireEvent.change(screen.getByLabelText("Service exposé"), { target: { value: "api" } });
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body).toMatchObject({ build: { service: "api" } });
});

it("détection : chargement annoncé pendant la lecture du dépôt", async () => {
  filesReply = () => new Promise<Response>(() => {}) as unknown as Response;
  await importAndCompose();
  expect(await screen.findByText("Recherche des fichiers Compose…")).toBeInTheDocument();
});

it("détection : branche tapée à la main, fichiers cherchés après une pause de frappe", async () => {
  await importAndCompose();
  await screen.findByRole("combobox", { name: "Fichier Compose" });
  await choose("Branche", "Autre…");
  vi.useFakeTimers({ shouldAdvanceTime: true });
  try {
    const input = screen.getByLabelText("Branche");
    for (const value of ["f", "fe", "fea", "feat"]) fireEvent.change(input, { target: { value } });
    // Aucune recherche pendant la frappe.
    expect(scans.filter((s) => s.startsWith("compose-files") && !s.endsWith("branch=main"))).toEqual([]);
    expect(screen.getByText("Recherche des fichiers Compose…")).toBeInTheDocument();
    await act(() => vi.advanceTimersByTimeAsync(500));
    await waitFor(() => expect(scans).toContain("compose-files?repo=acme%2Fweb&branch=feat"));
    // Sortie du champ : recherche sans attendre.
    fireEvent.change(input, { target: { value: "hotfix" } });
    fireEvent.focusOut(input);
    await waitFor(() => expect(scans).toContain("compose-files?repo=acme%2Fweb&branch=hotfix"));
    expect(scans.filter((s) => s.startsWith("compose-files"))).toEqual([
      "compose-files?repo=acme%2Fweb&branch=main",
      "compose-files?repo=acme%2Fweb&branch=feat",
      "compose-files?repo=acme%2Fweb&branch=hotfix",
    ]);
  } finally {
    vi.useRealTimers();
  }
});

it("détection : une valeur tapée pendant le chargement n'est jamais remplacée", async () => {
  let release: (r: Response) => void = () => {};
  branchesReply = () => new Promise<Response>((resolve) => (release = resolve)) as unknown as Response;
  await importAndCompose();
  expect(await screen.findByText("Lecture des branches…")).toBeInTheDocument();
  fireEvent.change(screen.getByLabelText("Branche"), { target: { value: "release-2" } });
  release(HttpResponse.json(GITHUB_BRANCHES));
  // La liste arrive : la saisie reste, en champ libre, avec retour possible à la liste.
  expect(await screen.findByRole("button", { name: "Choisir dans la liste" })).toBeInTheDocument();
  expect((screen.getByLabelText("Branche") as HTMLInputElement).value).toBe("release-2");
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body).toMatchObject({ source: { branch: "release-2" } });
});

it("analyse : encadré « Ce que Ciphera va adapter » groupé par action, avec l'état d'aujourd'hui", async () => {
  await importAndCompose();
  const box = await screen.findByRole("region", { name: "Ce que Ciphera va adapter" });
  const groups = within(box).getAllByRole("heading", { level: 4 }).map((h) => h.textContent);
  expect(groups).toEqual(["Retiré (1)", "Converti (1)", "À confirmer (1)", "Refusé (1)", "Pas encore pris en charge (1)"]);
  expect(within(box).getByText("app.container_name")).toBeInTheDocument();
  // Écart avec l'agent actuel affiché tel quel.
  expect(within(box).getAllByText("Aujourd'hui : refusé")).toHaveLength(2);
  // « Pas encore pris en charge » dit ce qui se passe aujourd'hui.
  expect(within(box).getByText(/Aujourd'hui, le fichier est refusé tant que ces lignes restent/)).toBeInTheDocument();
  // Résumé : tel quel, le fichier serait refusé.
  expect(within(box).getByRole("alert")).toHaveTextContent(/Tel quel, ce fichier sera refusé aujourd'hui/);
  // Points gardés repliés, remarques visibles.
  expect(within(box).getByText("Gardé tel quel (1)")).toBeInTheDocument();
  expect(within(box).getByRole("list", { name: "Remarques" })).toHaveTextContent("mailhog : Outil de développement");
  // Domaine suggéré affiché.
  expect(screen.getByText("app.example.com")).toBeInTheDocument();
  expect(analyses).toEqual(["?repo=acme%2Fweb&branch=main&path=docker-compose.yml"]);
});

it("analyse : variables obligatoires en tête, création bloquée tant qu'il en manque, puis envoyées avec le port", async () => {
  analysisReply = () => HttpResponse.json(REFERENCE_ANALYSIS);
  await importAndCompose();
  const fields = await screen.findByRole("region", { name: "Variables à renseigner" });
  // Base existante : rien n'est généré, le mot de passe se saisit.
  fireEvent.click(within(fields).getByRole("radio", { name: /Connecter à l'existant/ }));
  const names = within(fields).getAllByText(/^[A-Z][A-Z0-9_]*$/).map((n) => n.textContent);
  // Obligatoires, sans défaut, proposées par .env.example, puis (repliées) celles qui ont un défaut.
  expect(names).toEqual(["POSTGRES_PASSWORD", "APP_DOMAIN", "SMTP_HOST", "SENTRY_DSN", "LOG_LEVEL"]);
  // Secret masqué par défaut, lieux d'utilisation affichés.
  expect(screen.getByLabelText("POSTGRES_PASSWORD")).toHaveAttribute("type", "password");
  expect(screen.getByRole("switch", { name: "Secret POSTGRES_PASSWORD" })).toBeChecked();
  expect(within(fields).getByText(/postgres\.environment, app\.environment/)).toBeInTheDocument();
  // Port prérempli depuis l'analyse.
  await waitFor(() => expect((screen.getByLabelText("Port interne") as HTMLInputElement).value).toBe("3000"));
  const create = screen.getByRole("button", { name: "Créer le projet" });
  expect(create).toBeDisabled();
  expect(screen.getByText(/Variables obligatoires à renseigner : POSTGRES_PASSWORD, APP_DOMAIN\./)).toBeInTheDocument();
  // Aucune promesse de déploiement : l'écran dit ce que fait Ciphera aujourd'hui.
  expect(screen.queryByText(/sera créé et déployé/)).not.toBeInTheDocument();
  expect(within(fields).getByText(/interpolation par Ciphera/)).toBeInTheDocument();
  expect(within(fields).getAllByText(/Aujourd'hui : le déploiement échoue/)).toHaveLength(2);
  expect(within(fields).getByText(/Aujourd'hui : enregistrée, mais pas remplacée dans le fichier/)).toBeInTheDocument();
  fireEvent.change(screen.getByLabelText("POSTGRES_PASSWORD"), { target: { value: "s3cret-value" } });
  expect(create).toBeDisabled();
  fireEvent.change(screen.getByLabelText("APP_DOMAIN"), { target: { value: "app.acme.dev" } });
  expect(create).toBeEnabled();
  fireEvent.change(screen.getByLabelText("Port interne"), { target: { value: "8080" } });
  fireEvent.click(create);
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body).toEqual({
    name: "web",
    source: { type: "git", repository: "acme/web", branch: "main" },
    build: { kind: "compose", path: "docker-compose.yml", service: "app" },
    internal_port: 8080,
    // Variables facultatives vides : non envoyées ; aucune valeur proposée hors « Projet neuf ».
    variables: [
      { key: "POSTGRES_PASSWORD", value: "s3cret-value", secret: true, mode: "provide" },
      { key: "APP_DOMAIN", value: "app.acme.dev", secret: false, mode: "provide" },
    ],
  });
  await waitFor(() => expect(deployPosts).toHaveLength(1));
});

it("analyse : « Créer le projet » inactif pendant l'analyse du fichier", async () => {
  let release: (r: Response) => void = () => {};
  analysisReply = () => new Promise<Response>((resolve) => (release = resolve)) as unknown as Response;
  await importAndCompose();
  expect(await screen.findByText("Analyse du fichier…")).toBeInTheDocument();
  await waitFor(() => expect(screen.getByRole("combobox", { name: "Service exposé" })).toHaveTextContent("app"));
  expect(screen.getByRole("button", { name: "Créer le projet" })).toBeDisabled();
  release(HttpResponse.json({ ...REFERENCE_ANALYSIS, variables: [] }));
  await waitFor(() => expect(screen.getByRole("button", { name: "Créer le projet" })).toBeEnabled());
});

it("analyse : fichier sans point refusé ni variable, aucune alerte et aucune promesse", async () => {
  analysisReply = () => HttpResponse.json({ ...REFERENCE_ANALYSIS, variables: [], points: REFERENCE_ANALYSIS.points.filter((p) => p.action === "kept") });
  await importAndCompose();
  const box = await screen.findByRole("region", { name: "Ce que Ciphera va adapter" });
  expect(within(box).queryByRole("alert")).not.toBeInTheDocument();
  expect(within(box).getByText("Aucune adaptation prévue.")).toBeInTheDocument();
  expect(within(box).queryByText(/tel quel\./)).not.toBeInTheDocument();
});

it("analyse : variable obligatoire au nom non accepté, l'échec est annoncé", async () => {
  analysisReply = () =>
    HttpResponse.json({
      ...REFERENCE_ANALYSIS,
      variables: [{ name: "db_pass", need: "required", forms: ["required"], secret: true, build: false, places: ["db.environment"], settable: false, today: "fails", ...ORDINARY }],
    });
  await importAndCompose();
  const fields = await screen.findByRole("region", { name: "Variables à renseigner" });
  expect(within(fields).getByText(/interpolation par Ciphera/)).toBeInTheDocument();
  expect(within(fields).getByText(/le déploiement échouera tant que ces noms restent/)).toBeInTheDocument();
});

it("analyse : variables avec défaut repliées, port invalide refusé avant l'envoi", async () => {
  await importAndCompose();
  await screen.findByRole("region", { name: "Variables à renseigner" });
  expect(screen.getByText("Avec une valeur par défaut (1)")).toBeInTheDocument();
  await waitFor(() => expect((screen.getByLabelText("Port interne") as HTMLInputElement).value).toBe("3000"));
  fireEvent.change(screen.getByLabelText("Port interne"), { target: { value: "70000" } });
  expect(screen.getByRole("button", { name: "Créer le projet" })).toBeDisabled();
  expect(screen.getByText(/Port entre 1 et 65535/)).toBeInTheDocument();
});

it("analyse : fichier refusé, message affiché sans bloquer la création", async () => {
  analysisReply = () => HttpResponse.json({ error: { code: "compose_file_invalid", message: "Fichier Compose illisible (YAML invalide ou trop complexe)." } }, { status: 422 });
  await importAndCompose();
  expect(await screen.findByText(/Analyse indisponible : Fichier Compose illisible/)).toBeInTheDocument();
  await waitFor(() => expect(screen.getByRole("combobox", { name: "Service exposé" })).toHaveTextContent("app"));
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body).not.toHaveProperty("variables");
  expect(posts[0].body).not.toHaveProperty("internal_port");
});

it("détection : la liste est nommée par son libellé et décrite par sa note", async () => {
  branchesReply = () => HttpResponse.json({ ...GITHUB_BRANCHES, truncated: true });
  await importAndCompose();
  const branch = await screen.findByRole("combobox", { name: "Branche" });
  const note = screen.getByText(/Liste partielle/);
  expect(branch.getAttribute("aria-describedby")).toBe(note.id);
  expect(document.getElementById(branch.getAttribute("aria-labelledby") ?? "")).toHaveTextContent("Branche");
});

/** Fichier du cas réel (`web` construit avec deux arguments publics) et un argument secret. */
const BUILD_ARGS_ANALYSIS = {
  ...REFERENCE_ANALYSIS,
  variables: [
    { name: "API_TOKEN", need: "required", forms: ["required"], secret: true, build: true, places: ["web.build.args"], settable: true, today: "applied", ...ORDINARY, class: "provide" },
    { name: "NEXT_PUBLIC_SITE_URL", need: "default", forms: ["default"], secret: false, build: true, places: ["web.build.args"], settable: true, today: "applied", ...ORDINARY },
  ],
  points: [
    { location: "web.build.args.API_TOKEN", construction: "build.args", action: "confirm", today: null, reason: "Valeur secrète figée dans l'image si elle vient d'une variable secrète.", alternative: "Variable d'exécution du service." },
    { location: "web.build.args.NEXT_PUBLIC_SITE_URL", construction: "build.args", action: "kept", today: null, reason: "Passé au build : valeur de la variable du projet, sinon défaut du fichier.", alternative: null },
  ],
  build_args: [
    { service: "web", name: "NEXT_PUBLIC_SITE_URL", source: "variable", variables: ["NEXT_PUBLIC_SITE_URL"], has_default: true, required: false, secret: false },
    { service: "web", name: "APP_VERSION", source: "literal", variables: [], has_default: false, required: false, secret: false },
    { service: "web", name: "API_TOKEN", source: "variable", variables: ["API_TOKEN"], has_default: false, required: true, secret: true },
  ],
} satisfies typeof REFERENCE_ANALYSIS;

it("arguments de build : liste avec l'origine de chaque valeur, aucun n'est annoncé refusé", async () => {
  analysisReply = () => HttpResponse.json(BUILD_ARGS_ANALYSIS);
  await importAndCompose();
  const args = await screen.findByRole("region", { name: "Arguments de build" });
  const rows = within(args).getAllByRole("listitem");
  expect(rows.map((r) => r.querySelector("[data-arg]")?.textContent)).toEqual(["NEXT_PUBLIC_SITE_URL", "APP_VERSION", "API_TOKEN"]);
  expect(rows[0]).toHaveTextContent("web · variable NEXT_PUBLIC_SITE_URL du projet, sinon défaut du fichier");
  expect(rows[1]).toHaveTextContent("web · texte du fichier");
  expect(rows[2]).toHaveTextContent("web · variable API_TOKEN du projet (obligatoire)");
  // Sans valeur saisie, rien à figer : aucune case.
  expect(within(args).queryByRole("checkbox")).not.toBeInTheDocument();
  expect(screen.queryByText(/arguments de build non pris en charge/)).not.toBeInTheDocument();
  // Les variables des arguments sont remplacées par Ciphera : pas d'avertissement « interpolation ».
  const fields = screen.getByRole("region", { name: "Variables à renseigner" });
  expect(within(fields).queryByText(/interpolation par Ciphera/)).not.toBeInTheDocument();
});

it("arguments de build : valeur secrète, case « Figer » décochée par défaut, refus annoncé, confirmation envoyée une fois cochée", async () => {
  analysisReply = () => HttpResponse.json(BUILD_ARGS_ANALYSIS);
  await importAndCompose();
  fireEvent.change(await screen.findByLabelText("API_TOKEN"), { target: { value: "xxxxxxxx" } });
  const args = screen.getByRole("region", { name: "Arguments de build" });
  // La case nomme la variable secrète source.
  const box = within(args).getByRole("checkbox", { name: "Figer cette valeur secrète dans l'image (elle restera lisible dans l'historique de l'image) : valeur de la variable secrète API_TOKEN" });
  expect(box).not.toBeChecked();
  // Une seule case : seul API_TOKEN vient d'une variable secrète.
  expect(within(args).getAllByRole("checkbox")).toHaveLength(1);
  expect(within(args).getByText(/variable d'exécution/)).toBeInTheDocument();
  expect(within(args).getByText(/RUN --mount=type=secret/)).toBeInTheDocument();
  expect(within(args).getByRole("note")).toHaveTextContent("Sans cette case, le déploiement sera refusé : API_TOKEN vient de la variable secrète API_TOKEN.");
  // Ciphera ne montre pas les valeurs, mais le Dockerfile peut les afficher.
  expect(args).toHaveTextContent("Ciphera n'affiche pas ces valeurs et ne les écrit pas dans ses journaux ; votre Dockerfile peut les afficher pendant le build.");
  fireEvent.click(box);
  expect(box).toBeChecked();
  expect(within(args).queryByRole("note")).not.toBeInTheDocument();
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body.build_arg_confirmations).toEqual([{ arg: "API_TOKEN", variable: "API_TOKEN" }]);
  expect(posts[0].body.variables).toEqual([{ key: "API_TOKEN", value: "xxxxxxxx", secret: true, mode: "provide" }]);
});

it("arguments de build : un argument fait de deux secrets, une case par variable, seule la cochée est envoyée", async () => {
  analysisReply = () =>
    HttpResponse.json({
      ...BUILD_ARGS_ANALYSIS,
      variables: [...BUILD_ARGS_ANALYSIS.variables, { name: "API_SECRET", need: "required", forms: ["required"], secret: true, build: true, places: ["web.build.args"], settable: true, today: "applied", ...ORDINARY, class: "provide" }],
      build_args: [{ service: "web", name: "AUTH", source: "composed", variables: ["API_TOKEN", "API_SECRET"], has_default: false, required: true, secret: true }],
    });
  await importAndCompose();
  fireEvent.change(await screen.findByLabelText("API_TOKEN"), { target: { value: "xxxxxxxx" } });
  fireEvent.change(screen.getByLabelText("API_SECRET"), { target: { value: "xxxxxxxx" } });
  const args = screen.getByRole("region", { name: "Arguments de build" });
  expect(within(args).getAllByRole("checkbox")).toHaveLength(2);
  fireEvent.click(within(args).getByRole("checkbox", { name: "Figer cette valeur secrète dans l'image (elle restera lisible dans l'historique de l'image) : valeur de la variable secrète API_SECRET" }));
  expect(within(args).getByRole("note")).toHaveTextContent("AUTH vient de la variable secrète API_TOKEN");
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body.build_arg_confirmations).toEqual([{ arg: "AUTH", variable: "API_SECRET" }]);
});

it("arguments de build : variable rendue non secrète, plus de case ni de confirmation envoyée", async () => {
  analysisReply = () => HttpResponse.json(BUILD_ARGS_ANALYSIS);
  await importAndCompose();
  fireEvent.change(await screen.findByLabelText("API_TOKEN"), { target: { value: "xxxxxxxx" } });
  const args = screen.getByRole("region", { name: "Arguments de build" });
  fireEvent.click(within(args).getByRole("checkbox"));
  fireEvent.click(screen.getByRole("switch", { name: "Secret API_TOKEN" }));
  expect(within(args).queryByRole("checkbox")).not.toBeInTheDocument();
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body).not.toHaveProperty("build_arg_confirmations");
});

/** Fichier d'une application neuve : secrets internes, clé tierce et valeur ordinaire. */
const C9_ANALYSIS = {
  ...REFERENCE_ANALYSIS,
  points: REFERENCE_ANALYSIS.points.filter((p) => p.action === "kept"),
  variables: [
    { name: "JWT_SECRET", need: "required", forms: ["required"], secret: true, build: false, places: ["app.environment"], settable: true, today: "applied", ...ORDINARY, class: "generate", generate: { kind: "hex", length: 32 }, format_from: ".env.example" },
    { name: "POSTGRES_PASSWORD", need: "required", forms: ["required"], secret: true, build: false, places: ["db.environment", "app.environment"], settable: true, today: "applied", ...ORDINARY, class: "generate", generate: { kind: "alnum", length: 32 }, database: true },
    { name: "RESEND_API_KEY", need: "required", forms: ["required"], secret: true, build: false, places: ["app.environment"], settable: true, today: "applied", ...ORDINARY, class: "provide", purpose: "Envoi d'e-mails (Resend)" },
    { name: "NODE_ENV", need: "empty", forms: ["bare"], secret: false, build: false, places: ["app.environment"], settable: true, today: "applied", ...ORDINARY, proposed: "production" },
    { name: "STRIPE_SECRET_KEY", need: "suggested", forms: [], secret: true, build: false, places: [".env.example"], settable: true, today: "applied", ...ORDINARY, class: "provide", purpose: "Paiements (Stripe)" },
  ],
} satisfies typeof REFERENCE_ANALYSIS;

it("secrets générés : « Projet neuf » par défaut, Ciphera génère les secrets internes sans jamais en recevoir la valeur", async () => {
  analysisReply = () => HttpResponse.json(C9_ANALYSIS);
  await importAndCompose();
  const fields = await screen.findByRole("region", { name: "Variables à renseigner" });
  expect(within(fields).getByRole("radio", { name: /Projet neuf/ })).toBeChecked();
  // Secrets internes : pas de champ, le format seulement.
  expect(screen.queryByLabelText("JWT_SECRET")).not.toBeInTheDocument();
  expect(within(fields).getByText("Sera générée par Ciphera (64 caractères hex, d'après .env.example)")).toBeInTheDocument();
  expect(within(fields).getByText("Sera générée par Ciphera (32 caractères alphanumériques)")).toBeInTheDocument();
  expect(within(fields).getByRole("switch", { name: "Générer JWT_SECRET" })).toBeChecked();
  // Clé tierce : à fournir, avec son usage, jamais générée.
  expect(within(fields).getAllByText("À fournir")).toHaveLength(2);
  expect(within(fields).getByText("Envoi d'e-mails (Resend)")).toBeInTheDocument();
  expect(within(fields).queryByRole("switch", { name: "Générer RESEND_API_KEY" })).not.toBeInTheDocument();
  expect((screen.getByLabelText("RESEND_API_KEY") as HTMLInputElement).value).toBe("");
  // Valeur ordinaire proposée.
  expect(within(fields).getByText("Proposée : production (envoyée si le champ reste vide)")).toBeInTheDocument();
  // Seule la clé tierce manque.
  expect(screen.getByText("Variables obligatoires à renseigner : RESEND_API_KEY.")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Créer le projet" })).toBeDisabled();
  fireEvent.change(screen.getByLabelText("RESEND_API_KEY"), { target: { value: "xxxxxxxx" } });
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  // Aucune valeur générée côté navigateur ; la clé tierce facultative vide n'est pas envoyée.
  expect(posts[0].body.variables).toEqual([
    { key: "JWT_SECRET", value: "", secret: true, mode: "generate", generate: { kind: "hex", length: 32 } },
    { key: "POSTGRES_PASSWORD", value: "", secret: true, mode: "generate", generate: { kind: "alnum", length: 32 } },
    { key: "RESEND_API_KEY", value: "xxxxxxxx", secret: true, mode: "provide" },
    { key: "NODE_ENV", value: "production", secret: false, mode: "default" },
  ]);
});

it("secrets générés : « Connecter à l'existant », rien n'est généré ni proposé", async () => {
  analysisReply = () => HttpResponse.json(C9_ANALYSIS);
  await importAndCompose();
  const fields = await screen.findByRole("region", { name: "Variables à renseigner" });
  fireEvent.click(within(fields).getByRole("radio", { name: /Connecter à l'existant/ }));
  expect(within(fields).queryByText(/Sera générée par Ciphera/)).not.toBeInTheDocument();
  expect(within(fields).getByRole("switch", { name: "Générer JWT_SECRET" })).not.toBeChecked();
  expect(screen.getByLabelText("JWT_SECRET")).toHaveAttribute("type", "password");
  expect(screen.getByText("Variables obligatoires à renseigner : JWT_SECRET, POSTGRES_PASSWORD, RESEND_API_KEY.")).toBeInTheDocument();
  for (const n of ["JWT_SECRET", "POSTGRES_PASSWORD", "RESEND_API_KEY"]) fireEvent.change(screen.getByLabelText(n), { target: { value: "xxxxxxxx" } });
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body.variables).toEqual([
    { key: "JWT_SECRET", value: "xxxxxxxx", secret: true, mode: "provide" },
    { key: "POSTGRES_PASSWORD", value: "xxxxxxxx", secret: true, mode: "provide" },
    { key: "RESEND_API_KEY", value: "xxxxxxxx", secret: true, mode: "provide" },
  ]);
});

it("secrets générés : le choix se change variable par variable", async () => {
  analysisReply = () => HttpResponse.json(C9_ANALYSIS);
  await importAndCompose();
  const fields = await screen.findByRole("region", { name: "Variables à renseigner" });
  // Projet neuf, mais mot de passe de base existant saisi à la main.
  fireEvent.click(within(fields).getByRole("switch", { name: "Générer POSTGRES_PASSWORD" }));
  expect(screen.getByText("Variables obligatoires à renseigner : POSTGRES_PASSWORD, RESEND_API_KEY.")).toBeInTheDocument();
  fireEvent.change(screen.getByLabelText("POSTGRES_PASSWORD"), { target: { value: "xxxxxxxx" } });
  fireEvent.change(screen.getByLabelText("RESEND_API_KEY"), { target: { value: "xxxxxxxx" } });
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  const sent = posts[0].body.variables as { key: string; mode: string }[];
  expect(sent.map((v) => [v.key, v.mode])).toEqual([
    ["JWT_SECRET", "generate"],
    ["POSTGRES_PASSWORD", "provide"],
    ["RESEND_API_KEY", "provide"],
    ["NODE_ENV", "default"],
  ]);
});

it("secrets générés : à l'existant, un secret peut quand même être généré", async () => {
  analysisReply = () => HttpResponse.json(C9_ANALYSIS);
  await importAndCompose();
  const fields = await screen.findByRole("region", { name: "Variables à renseigner" });
  fireEvent.click(within(fields).getByRole("radio", { name: /Connecter à l'existant/ }));
  fireEvent.click(within(fields).getByRole("switch", { name: "Générer JWT_SECRET" }));
  expect(within(fields).getByText("Sera générée par Ciphera (64 caractères hex, d'après .env.example)")).toBeInTheDocument();
  expect(screen.getByText("Variables obligatoires à renseigner : POSTGRES_PASSWORD, RESEND_API_KEY.")).toBeInTheDocument();
});

it("secrets générés : textes honnêtes, la valeur n'est jamais affichée", async () => {
  analysisReply = () => HttpResponse.json(C9_ANALYSIS);
  await importAndCompose();
  const fields = await screen.findByRole("region", { name: "Variables à renseigner" });
  expect(within(fields).getByText(/Ciphera génère les secrets internes sur le serveur/)).toBeInTheDocument();
  expect(fields).toHaveTextContent("Une valeur générée est enregistrée comme secret et n'est jamais réaffichée");
  expect(within(fields).getByText(/Les clés de services tiers ne sont jamais inventées/)).toBeInTheDocument();
});

it("secrets générés : un secret généré passé en argument de build demande la case « Figer »", async () => {
  analysisReply = () =>
    HttpResponse.json({
      ...C9_ANALYSIS,
      variables: C9_ANALYSIS.variables.map((v) => (v.name === "JWT_SECRET" ? { ...v, build: true } : v)),
      build_args: [{ service: "app", name: "JWT_SECRET", source: "variable", variables: ["JWT_SECRET"], has_default: false, required: true, secret: true }],
    });
  await importAndCompose();
  const args = await screen.findByRole("region", { name: "Arguments de build" });
  const box = within(args).getByRole("checkbox", { name: /valeur de la variable secrète JWT_SECRET/ });
  fireEvent.click(box);
  fireEvent.change(screen.getByLabelText("RESEND_API_KEY"), { target: { value: "xxxxxxxx" } });
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body.build_arg_confirmations).toEqual([{ arg: "JWT_SECRET", variable: "JWT_SECRET" }]);
});
// --- Bases attendues (D11, tâche 17) ----------------------------------------------------------

const PG_CERTAIN = { engine: "postgresql", engine_certain: true, variable: "DATABASE_URL", related: [] as string[] };
/** Adresse d'une base existante, sans mot de passe (aucun secret en littéral). */
const OWN_URL = ["postgres://app", "db.example.com:5432/app"].join("@");

/** Dépôt importé depuis la liste, build Railpack (analyse `env-analysis`). */
async function importRailpack(role: string | null = "developer") {
  reposReply = () => HttpResponse.json(GITHUB_REPOS);
  renderModal(role);
  fireEvent.click(await screen.findByRole("button", { name: "Importer acme/web" }));
}

const dbBlock = (variable = "DATABASE_URL") => screen.findByRole("region", { name: `Base de données ${variable}` });
const ownBox = (block: HTMLElement) => within(block).getByRole("checkbox", { name: "J'utilise ma propre base" });

it("propose la base attendue décochée par défaut", async () => {
  envReply = () => HttpResponse.json({ variables: ["DATABASE_URL"], expected_databases: [PG_CERTAIN], truncated: false });
  await importRailpack();
  const block = await dbBlock();
  expect(block).toHaveTextContent(/Ciphera va créer une base PostgreSQL sur .+ et fournir DATABASE_URL\./);
  expect(ownBox(block)).not.toBeChecked();
  expect(ownBox(block)).toBeEnabled();
  // Moteur certain : pas de choix du moteur ; version la plus récente proposée.
  expect(within(block).queryByRole("combobox", { name: "Moteur de DATABASE_URL" })).not.toBeInTheDocument();
  expect(await within(block).findByRole("combobox", { name: "Version de DATABASE_URL" })).toHaveTextContent("PostgreSQL 17");
  expect(within(block).queryByLabelText("DATABASE_URL")).not.toBeInTheDocument();
  expect(envAnalyses).toEqual([expect.stringContaining("repo=acme%2Fweb")]);
  expect(envAnalyses[0]).not.toContain("path=");
  reply = () => HttpResponse.json({ ...projectDetail(PROJECT_SUMMARIES[0]), databases: [databaseView({ id: "00000000-0000-4000-8000-00000000d0aa", name: "web-db", engine: "postgresql", version: "17", state: "creating", auto_created: true, link: { project_id: PROJECT_SUMMARIES[0].id, project: "web", environment: "production", variable: "DATABASE_URL" } })] }, { status: 201 });
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body.databases).toEqual([{ engine: "postgresql", version: "17", variable: "DATABASE_URL" }]);
  expect(posts[0].body).not.toHaveProperty("variables");
  expect(await screen.findByRole("list", { name: "Bases créées" })).toHaveTextContent("Base web-db (PostgreSQL 17) en création sur local, fournie dans DATABASE_URL.");
});

it("cocher « J'utilise ma propre base » demande l'adresse et n'envoie aucune base", async () => {
  envReply = () => HttpResponse.json({ variables: ["DATABASE_URL"], expected_databases: [PG_CERTAIN], truncated: false });
  await importRailpack();
  const block = await dbBlock();
  fireEvent.click(ownBox(block));
  expect(ownBox(block)).toBeChecked();
  expect(block).toHaveTextContent("Aucune base n'est créée");
  const field = within(block).getByLabelText("DATABASE_URL");
  expect(field).toHaveAttribute("type", "password");
  expect(screen.getByText("Variables obligatoires à renseigner : DATABASE_URL.")).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Créer le projet" })).toBeDisabled();
  fireEvent.change(field, { target: { value: OWN_URL } });
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body).not.toHaveProperty("databases");
  expect(posts[0].body.variables).toEqual([{ key: "DATABASE_URL", value: OWN_URL, secret: true, mode: "provide" }]);
});

it("le mode Connecter à l'existant coche la case", async () => {
  analysisReply = () => HttpResponse.json({ ...C9_ANALYSIS, expected_databases: [PG_CERTAIN], expects_database: true });
  await importAndCompose();
  const block = await dbBlock();
  expect(ownBox(block)).not.toBeChecked();
  const fields = screen.getByRole("region", { name: "Variables à renseigner" });
  fireEvent.click(within(fields).getByRole("radio", { name: /Connecter à l'existant/ }));
  expect(ownBox(block)).toBeChecked();
  // Cochée d'office, mais modifiable.
  expect(ownBox(block)).toBeEnabled();
  fireEvent.click(ownBox(block));
  expect(ownBox(block)).not.toBeChecked();
  // Revenir au projet neuf puis à l'existant : la case suit de nouveau le mode.
  fireEvent.click(within(fields).getByRole("radio", { name: /Projet neuf/ }));
  fireEvent.click(within(fields).getByRole("radio", { name: /Connecter à l'existant/ }));
  expect(ownBox(block)).toBeChecked();
});

it("moteur incertain : choix proposé, PostgreSQL par défaut", async () => {
  envReply = () => HttpResponse.json({ variables: ["DATABASE_URL"], expected_databases: [{ ...PG_CERTAIN, engine_certain: false }], truncated: false });
  await importRailpack();
  const block = await dbBlock();
  const engine = within(block).getByRole("combobox", { name: "Moteur de DATABASE_URL" });
  expect(engine).toHaveTextContent("PostgreSQL");
  expect(block).toHaveTextContent("Moteur deviné");
  fireEvent.keyDown(engine, { key: "Enter" });
  fireEvent.click(await screen.findByRole("option", { name: "MySQL" }));
  expect(block).toHaveTextContent("Ciphera va créer une base MySQL");
  expect(await within(block).findByRole("combobox", { name: "Version de DATABASE_URL" })).toHaveTextContent("MySQL 8.4");
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body.databases).toEqual([{ engine: "mysql", version: "8.4", variable: "DATABASE_URL" }]);
});

it("aucune base proposée quand le Compose la déclare", async () => {
  // Fichier de référence : un service postgres sert la base, l'analyse n'en attend aucune.
  await importAndCompose();
  await screen.findByRole("region", { name: "Variables à renseigner" });
  expect(screen.queryByRole("region", { name: /^Base de données/ })).not.toBeInTheDocument();
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body).not.toHaveProperty("databases");
  // Le catalogue des moteurs n'est lu que s'il sert.
  expect(engineGets).toBe(0);
});

it("les variables liées peuvent rester vides", async () => {
  // M14 : POSTGRES_USER, exigée par le fichier, devient facultative quand Ciphera crée la base.
  const user = { name: "POSTGRES_USER", need: "required", forms: ["required"], secret: false, build: false, places: ["app.environment"], settable: true, today: "applied", ...ORDINARY } as const;
  const url = { name: "DATABASE_URL", need: "required", forms: ["required"], secret: true, build: false, places: ["app.environment"], settable: true, today: "applied", ...ORDINARY } as const;
  analysisReply = () =>
    HttpResponse.json({ ...REFERENCE_ANALYSIS, variables: [...REFERENCE_ANALYSIS.variables.filter((v) => v.need !== "required"), url, user], expected_databases: [{ ...PG_CERTAIN, related: ["POSTGRES_USER"] }], expects_database: true });
  await importAndCompose();
  const block = await dbBlock();
  const fields = screen.getByRole("region", { name: "Variables à renseigner" });
  // Reprises par le bloc de la base, pas demandées deux fois.
  expect(within(fields).queryByLabelText("POSTGRES_USER")).not.toBeInTheDocument();
  expect(within(fields).queryByLabelText("DATABASE_URL")).not.toBeInTheDocument();
  expect(within(block).getByLabelText("POSTGRES_USER")).toHaveValue("");
  expect(block).toHaveTextContent("Valeurs visibles dans Bases de données après création.");
  expect(within(block).getByText("Facultative")).toBeInTheDocument();
  expect(screen.queryByText(/Variables obligatoires à renseigner/)).not.toBeInTheDocument();
  // Catalogue lu avant l'envoi : la version envoyée ne dépend pas de l'ordre des réponses.
  expect(await within(block).findByRole("combobox", { name: "Version de DATABASE_URL" })).toHaveTextContent("PostgreSQL 17");
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body.databases).toEqual([{ engine: "postgresql", version: "17", variable: "DATABASE_URL" }]);
  const sent = (posts[0].body.variables ?? []) as { key: string }[];
  expect(sent.map((v) => v.key)).not.toContain("POSTGRES_USER");
  expect(sent.map((v) => v.key)).not.toContain("DATABASE_URL");
});

it("rôle sans droit sur les bases : case cochée et explication", async () => {
  envReply = () => HttpResponse.json({ variables: ["DATABASE_URL"], expected_databases: [PG_CERTAIN], truncated: false });
  await importRailpack("ops");
  const block = await dbBlock();
  expect(ownBox(block)).toBeChecked();
  expect(ownBox(block)).toBeDisabled();
  expect(within(block).getByRole("note")).toHaveTextContent("Votre rôle ne permet pas de créer une base de données");
  fireEvent.change(within(block).getByLabelText("DATABASE_URL"), { target: { value: OWN_URL } });
  await clickCreate();
  await waitFor(() => expect(posts).toHaveLength(1));
  expect(posts[0].body).not.toHaveProperty("databases");
  expect(posts[0].body.variables).toEqual([{ key: "DATABASE_URL", value: OWN_URL, secret: true, mode: "provide" }]);
});

it("un service Compose nommé comme un alias de base est signalé", async () => {
  const dotted = { location: "api.db", construction: "nom de service", action: "refused", today: "refused", reason: "Nom de service avec un point : refusé, il pourrait prendre l'adresse réservée à une base de données (<nom>.db.internal).", alternative: "Renommez le service sans point (par exemple api-internal)." } as const;
  analysisReply = () => HttpResponse.json({ ...REFERENCE_ANALYSIS, variables: REFERENCE_ANALYSIS.variables.filter((v) => v.need !== "required"), points: [...REFERENCE_ANALYSIS.points, dotted] });
  await importAndCompose();
  const adapt = await screen.findByRole("region", { name: "Ce que Ciphera va adapter" });
  expect(within(adapt).getByRole("note")).toHaveTextContent("Nom de service refusé : api.db. Un nom de service avec un point pourrait prendre l'adresse réservée à une base de données");
  // Le point reste aussi listé avec les refus, et le fichier est annoncé refusé tel quel.
  expect(within(adapt).getByText("api.db")).toBeInTheDocument();
  expect(within(adapt).getByRole("alert")).toHaveTextContent("Tel quel, ce fichier sera refusé aujourd'hui");
});

it("Dockerfile : chemin par défaut sans path (même analyse que Railpack), autre chemin lu à la sortie du champ", async () => {
  envReply = () => HttpResponse.json({ variables: ["REDIS_URL"], expected_databases: [{ engine: "redis", engine_certain: true, variable: "REDIS_URL", related: [] }], truncated: false });
  await importRailpack();
  await dbBlock("REDIS_URL");
  expect(envAnalyses).toHaveLength(1);
  fireEvent.click(screen.getByRole("button", { name: /Dockerfile/ }));
  const block = await dbBlock("REDIS_URL");
  expect(block).toHaveTextContent("Ciphera va créer une base Redis");
  // `Dockerfile` : aucun nouvel appel (cache partagé, quota payé une fois).
  await new Promise((r) => setTimeout(r, 700));
  expect(envAnalyses).toHaveLength(1);
  expect(envAnalyses[0]).not.toContain("path=");
  const field = screen.getByLabelText("Chemin du Dockerfile");
  fireEvent.change(field, { target: { value: "docker/Dockerfile.prod" } });
  fireEvent.blur(field);
  await waitFor(() => expect(envAnalyses).toHaveLength(2));
  expect(envAnalyses[1]).toContain("path=docker%2FDockerfile.prod");
});

it("refus agent trop ancien : rien n'est créé, le message le dit", async () => {
  envReply = () => HttpResponse.json({ variables: ["DATABASE_URL"], expected_databases: [PG_CERTAIN], truncated: false });
  reply = () => HttpResponse.json({ error: { code: "agent_outdated", message: "Agent trop ancien." } }, { status: 409 });
  await importRailpack();
  await dbBlock();
  await clickCreate();
  expect(await screen.findByRole("alert")).toHaveTextContent("L'agent du serveur de production est trop ancien pour les bases managées");
  expect(screen.getByRole("button", { name: "Créer le projet" })).toBeInTheDocument();
});

it("analyse hors Compose en échec ou partielle : le panneau le dit", async () => {
  envReply = () => HttpResponse.json({ error: { code: "github_access_denied", message: "Accès au dépôt refusé." } }, { status: 403 });
  await importRailpack();
  expect(await screen.findByText("Analyse des variables indisponible : Accès au dépôt refusé.")).toBeInTheDocument();
  cleanup();
  envReply = () => HttpResponse.json({ variables: [], expected_databases: [], truncated: true });
  await importRailpack();
  expect(await screen.findByText(/Analyse partielle : dépôt très volumineux/)).toBeInTheDocument();
});

it("« Connecter à l'existant » choisi en Compose ne coche pas la case d'un autre build", async () => {
  analysisReply = () => HttpResponse.json({ ...C9_ANALYSIS, expected_databases: [PG_CERTAIN], expects_database: true });
  envReply = () => HttpResponse.json({ variables: ["DATABASE_URL"], expected_databases: [PG_CERTAIN], truncated: false });
  await importAndCompose();
  const fields = await screen.findByRole("region", { name: "Variables à renseigner" });
  fireEvent.click(within(fields).getByRole("radio", { name: /Connecter à l'existant/ }));
  expect(ownBox(await dbBlock())).toBeChecked();
  fireEvent.click(screen.getByRole("button", { name: /Railpack/ }));
  expect(ownBox(await dbBlock())).not.toBeChecked();
});

it("seule variable générable devenue variable liée : pas de mode caché qui coche la case", async () => {
  // Premier fichier : secrets générables, « Connecter à l'existant » choisi. Second fichier : la seule
  // variable générable (POSTGRES_PASSWORD) est reprise par la base ; le choix du mode disparaît.
  const only = { ...C9_ANALYSIS, variables: C9_ANALYSIS.variables.filter((v) => v.name === "POSTGRES_PASSWORD"), expected_databases: [{ ...PG_CERTAIN, related: ["POSTGRES_PASSWORD"] }], expects_database: true };
  analysisReply = () => HttpResponse.json(analyses.at(-1)?.includes("prod") ? only : C9_ANALYSIS);
  await importAndCompose();
  const fields = await screen.findByRole("region", { name: "Variables à renseigner" });
  fireEvent.click(within(fields).getByRole("radio", { name: /Connecter à l'existant/ }));
  await choose("Fichier Compose", /^deploy\/compose\.prod\.yml/);
  const block = await dbBlock();
  expect(screen.queryByRole("radio", { name: /Connecter à l'existant/ })).not.toBeInTheDocument();
  expect(ownBox(block)).not.toBeChecked();
});

it("rôle pas encore connu : case grisée, décrite par « Vérification de vos droits… »", async () => {
  server.use(
    http.get("*/api/me", async () => {
      await delay("infinite");
      return HttpResponse.json({});
    }),
  );
  envReply = () => HttpResponse.json({ variables: ["DATABASE_URL"], expected_databases: [PG_CERTAIN], truncated: false });
  await importRailpack(null);
  const block = await dbBlock();
  const box = ownBox(block);
  expect(box).toBeDisabled();
  const note = within(block).getByRole("status");
  expect(note).toHaveTextContent("Vérification de vos droits…");
  expect(box).toHaveAttribute("aria-describedby", note.id);
});

it("rôle sans droit : la case grisée est décrite par son explication", async () => {
  envReply = () => HttpResponse.json({ variables: ["DATABASE_URL"], expected_databases: [PG_CERTAIN], truncated: false });
  await importRailpack("ops");
  const block = await dbBlock();
  expect(ownBox(block)).toHaveAttribute("aria-describedby", within(block).getByRole("note").id);
  expect(within(block).getByLabelText("DATABASE_URL")).toHaveAttribute("autocomplete", "new-password");
});
