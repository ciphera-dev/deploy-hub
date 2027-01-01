import { createMemoryHistory } from "@tanstack/react-router";
import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, it, vi } from "vitest";

import { AppProviders, createAppQueryClient } from "@/app/providers";
import { createAppRouter } from "@/app/router";
import { setCsrfToken } from "@/lib/api/csrf";
import { PROJECT_SUMMARIES, projectDetail } from "@/mocks/fixtures/projects";
import { GLOBAL_VARIABLES, PROJECT_VARIABLES } from "@/mocks/fixtures/variables";

const WEB = PROJECT_SUMMARIES[0];
let role = "owner";
let puts: { env: string | null; body: unknown; csrf: string | null }[] = [];
let bulks: { env: string | null; body: unknown }[] = [];
let envPending = false;
let patches: { id: string; body: unknown; csrf: string | null }[] = [];
let globalGets = 0;
let confirmations: { arg: string; variable: string; confirmed_at: string; confirmed_by: string | null }[] = [];
let argWrites: { method: string; arg: string; variable: string; env: string | null; csrf: string | null }[] = [];

const server = setupServer(
  http.get("*/api/me", () => HttpResponse.json({ id: "u1", name: "Alice Martin", email: "alice@example.com", role, csrf_token: "csrf-1" })),
  http.get("*/api/deployments", () => HttpResponse.json([])),
  http.get("*/api/projects/:id", ({ params }) => HttpResponse.json(projectDetail(PROJECT_SUMMARIES.find((p) => p.id === params.id)!))),
  http.get("*/api/projects/:id/variables/status", () => HttpResponse.json({ pending_apply: envPending })),
  http.get("*/api/projects/:id/variables", () => HttpResponse.json(PROJECT_VARIABLES)),
  http.get("*/api/variables", () => {
    globalGets += 1;
    return HttpResponse.json(GLOBAL_VARIABLES);
  }),
  http.patch("*/api/variables/:id", async ({ params, request }) => {
    patches.push({ id: String(params.id), body: await request.json(), csrf: request.headers.get("x-csrf-token") });
    return HttpResponse.json(GLOBAL_VARIABLES[0]);
  }),
  http.put("*/api/projects/:id/variables", async ({ request }) => {
    puts.push({ env: new URL(request.url).searchParams.get("env"), body: await request.json(), csrf: request.headers.get("x-csrf-token") });
    return HttpResponse.json(PROJECT_VARIABLES);
  }),
  http.get("*/api/projects/:id/build-args", () => HttpResponse.json(confirmations)),
  http.put("*/api/projects/:id/build-args/:arg/:variable", ({ params, request }) => {
    argWrites.push({ method: "PUT", arg: String(params.arg), variable: String(params.variable), env: new URL(request.url).searchParams.get("env"), csrf: request.headers.get("x-csrf-token") });
    confirmations = [...confirmations, { arg: String(params.arg), variable: String(params.variable), confirmed_at: "2026-12-07T10:00:00Z", confirmed_by: "Alice Martin" }];
    return HttpResponse.json(confirmations);
  }),
  http.delete("*/api/projects/:id/build-args/:arg/:variable", ({ params, request }) => {
    argWrites.push({ method: "DELETE", arg: String(params.arg), variable: String(params.variable), env: new URL(request.url).searchParams.get("env"), csrf: request.headers.get("x-csrf-token") });
    confirmations = confirmations.filter((c) => c.arg !== params.arg || c.variable !== params.variable);
    return new HttpResponse(null, { status: 204 });
  }),
  http.put("*/api/projects/:id/variables/bulk", async ({ request }) => {
    bulks.push({ env: new URL(request.url).searchParams.get("env"), body: await request.json() });
    return HttpResponse.json(PROJECT_VARIABLES);
  }),
);

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterAll(() => server.close());
beforeEach(() => {
  setCsrfToken("csrf-1");
  role = "owner";
  puts = [];
  bulks = [];
  envPending = false;
  patches = [];
  globalGets = 0;
  confirmations = [];
  argWrites = [];
});
afterEach(() => server.resetHandlers());

function mount(url: string) {
  const router = createAppRouter(createMemoryHistory({ initialEntries: [url] }));
  render(<AppProviders router={router} client={createAppQueryClient(router)} />);
  return router;
}

it("variables du projet : secrets masqués, héritées des globales, bandeau « non appliquées »", async () => {
  mount(`/projects/${WEB.id}/variables`);
  const db = await screen.findByTestId("var-DATABASE_URL", {}, { timeout: 5000 });
  expect(within(db).getByText("••••••••••••")).toBeInTheDocument();
  // Héritées : section à part, jamais dans le tableau du projet.
  expect(screen.queryByTestId("var-SENTRY_DSN")).not.toBeInTheDocument();
  expect(screen.getByTestId("global-SENTRY_DSN")).toHaveTextContent("https://8f2c@o4501.ingest.sentry.io/77");
  expect(screen.getByTestId("global-RESEND_API_KEY")).toHaveTextContent("••••••••••••");
  expect(screen.getByText("Héritées des variables globales")).toBeInTheDocument();
  // Une variable modifiée depuis le dernier déploiement (LOG_LEVEL).
  expect(within(screen.getByTestId("var-LOG_LEVEL")).getByLabelText("Non appliquée")).toBeInTheDocument();
  const banner = screen.getByRole("status");
  expect(banner).toHaveTextContent("1 modification non appliquée.");
  expect(within(banner).getByRole("button", { name: "Enregistrer et redéployer" })).toBeInTheDocument();
  within(banner).getByRole("button", { name: "Annuler" }).click();
  await waitFor(() => expect(screen.queryByRole("status")).not.toBeInTheDocument());
});

it("ajout d'un secret : PUT avec le jeton CSRF, la valeur ne revient jamais", async () => {
  mount(`/projects/${WEB.id}/variables`);
  await screen.findByTestId("var-PORT", {}, { timeout: 5000 });
  screen.getByRole("button", { name: "Ajouter" }).click();
  fireEvent.change(await screen.findByLabelText("Clé"), { target: { value: "stripe key" } });
  fireEvent.change(screen.getByLabelText("Valeur"), { target: { value: "sk_live_x" } });
  screen.getByRole("button", { name: "Secret" }).click();
  await waitFor(() => expect(screen.getByLabelText("Valeur")).toHaveAttribute("type", "password"));
  screen.getByRole("button", { name: "Valider" }).click();
  await waitFor(() => expect(puts).toHaveLength(1));
  expect(puts[0]).toEqual({ env: "production", body: { key: "STRIPE_KEY", value: "sk_live_x", secret: true, previous_key: null }, csrf: "csrf-1" });
});

it("secret trop court : enregistré, avertissement « non masqué dans les journaux »", async () => {
  server.use(
    http.put("*/api/projects/:id/variables", async ({ request }) => {
      puts.push({ env: new URL(request.url).searchParams.get("env"), body: await request.json(), csrf: request.headers.get("x-csrf-token") });
      return HttpResponse.json([...PROJECT_VARIABLES, { key: "PIN", value: null, secret: true, inherited: false, pending_apply: true, updated_at: "2026-11-24T10:00:00.000Z", updated_by: "Alice Martin", warnings: ["too_short_to_redact"] }]);
    }),
  );
  mount(`/projects/${WEB.id}/variables`);
  await screen.findByTestId("var-PORT", {}, { timeout: 5000 });
  screen.getByRole("button", { name: "Ajouter" }).click();
  fireEvent.change(await screen.findByLabelText("Clé"), { target: { value: "PIN" } });
  fireEvent.change(screen.getByLabelText("Valeur"), { target: { value: "123" } });
  screen.getByRole("button", { name: "Secret" }).click();
  await waitFor(() => expect(screen.getByLabelText("Valeur")).toHaveAttribute("type", "password"));
  screen.getByRole("button", { name: "Valider" }).click();
  await waitFor(() => expect(puts).toHaveLength(1));
  expect(await screen.findByText("PIN : secret de moins de 4 caractères, enregistré mais non masqué dans les journaux.")).toBeInTheDocument();
});

it("secret modifié : « Laisser vide pour conserver », valeur vide envoyée", async () => {
  mount(`/projects/${WEB.id}/variables`);
  const row = await screen.findByTestId("var-STRIPE_SECRET_KEY", {}, { timeout: 5000 });
  within(row).getByRole("button", { name: "Modifier" }).click();
  const value = await screen.findByPlaceholderText("Laisser vide pour conserver");
  expect(value).toHaveValue("");
  screen.getByRole("button", { name: "Valider" }).click();
  await waitFor(() => expect(puts).toHaveLength(1));
  expect(puts[0].body).toEqual({ key: "STRIPE_SECRET_KEY", value: "", secret: true, previous_key: null });
});

it("mode .env : secrets sans valeur, enregistrement en un envoi ; téléchargement sans secrets", async () => {
  mount(`/projects/${WEB.id}/variables`);
  await screen.findByTestId("var-PORT", {}, { timeout: 5000 });
  screen.getByRole("button", { name: ".env" }).click();
  const area = await screen.findByLabelText("Contenu .env");
  const text = (area as HTMLTextAreaElement).value;
  expect(text).toContain("DATABASE_URL=  # secret");
  expect(text).toContain("NEXT_PUBLIC_API_URL=https://app.example.com/api");
  expect(text).not.toContain("SENTRY_DSN");
  fireEvent.change(area, { target: { value: text + "NEW_FLAG=on\n" } });
  screen.getByRole("button", { name: "Enregistrer" }).click();
  await waitFor(() => expect(bulks).toHaveLength(1));
  expect(bulks[0].env).toBe("production");
  expect((bulks[0].body as { content: string }).content).toContain("NEW_FLAG=on");

  const createObjectURL = vi.fn((blob: Blob) => {
    void blob;
    return "blob:env";
  });
  Object.assign(URL, { createObjectURL, revokeObjectURL: vi.fn() });
  const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => undefined);
  screen.getByRole("button", { name: "Télécharger .env" }).click();
  const file = await createObjectURL.mock.calls[0][0].text();
  expect(file).toContain("PORT=3000");
  expect(file).not.toContain("DATABASE_URL");
  expect(file).not.toContain("STRIPE_SECRET_KEY");
  click.mockRestore();
});

it("ops : lecture seule (ni ajout, ni modification)", async () => {
  role = "ops";
  mount(`/projects/${WEB.id}/variables`);
  const row = await screen.findByTestId("var-PORT", {}, { timeout: 5000 });
  expect(screen.getByRole("button", { name: "Ajouter" })).toBeDisabled();
  expect(within(row).queryByRole("button", { name: "Modifier" })).not.toBeInTheDocument();
  expect(within(row).queryByRole("button", { name: "Supprimer" })).not.toBeInTheDocument();
});

it("lecteur : la liste n'est pas demandée, l'onglet explique le refus sans quitter le projet", async () => {
  role = "viewer";
  let refused = 0;
  server.use(
    http.get("*/api/projects/:id/variables", () => {
      refused += 1;
      return HttpResponse.json({ error: { code: "forbidden", message: "Accès refusé." } }, { status: 403 });
    }),
    http.get("*/api/projects/:id/variables/status", () => {
      refused += 1;
      return HttpResponse.json({ error: { code: "forbidden", message: "Accès refusé." } }, { status: 403 });
    }),
  );
  mount(`/projects/${WEB.id}/variables`);
  expect(await screen.findByText(/Votre rôle \(lecteur\) ne permet pas de voir les variables de ce projet/, {}, { timeout: 5000 })).toBeInTheDocument();
  // Pas d'écran d'erreur plein page : l'en-tête du projet reste affiché.
  expect(screen.queryByRole("heading", { name: "Accès refusé" })).not.toBeInTheDocument();
  expect(screen.getAllByText(WEB.name).length).toBeGreaterThan(0);
  expect(screen.queryByTestId("var-PORT")).not.toBeInTheDocument();
  expect(refused).toBe(0);
});

it("la variable gérée n'est pas modifiable", async () => {
  mount(`/projects/${WEB.id}/variables`);
  const row = await screen.findByTestId("var-REDIS_URL", {}, { timeout: 5000 });
  expect(row).toHaveTextContent("Fournie par la base cache");
  expect(within(row).getByRole("link", { name: "cache" })).toHaveAttribute("href", "/databases?open=00000000-0000-4000-8000-00000000d004");
  // Propriétaire : Modifier et Supprimer sur les autres variables, jamais sur la variable gérée.
  expect(within(screen.getByTestId("var-STRIPE_SECRET_KEY")).getByRole("button", { name: "Modifier" })).toBeInTheDocument();
  expect(within(row).queryByRole("button", { name: "Modifier" })).not.toBeInTheDocument();
  expect(within(row).queryByRole("button", { name: "Supprimer" })).not.toBeInTheDocument();
  // Mode .env : absente du texte, elle reste intacte.
  screen.getByRole("button", { name: ".env" }).click();
  const area = (await screen.findByLabelText("Contenu .env")) as HTMLTextAreaElement;
  expect(area.value).not.toContain("REDIS_URL");
  expect(screen.getByText(/les variables fournies par une base restent intactes/)).toBeInTheDocument();
});

it("import .env qui touche une variable gérée : l'avertissement managed_by_database est affiché", async () => {
  server.use(
    http.put("*/api/projects/:id/variables/bulk", async ({ request }) => {
      bulks.push({ env: new URL(request.url).searchParams.get("env"), body: await request.json() });
      return HttpResponse.json(PROJECT_VARIABLES.map((v) => (v.key === "REDIS_URL" ? { ...v, warnings: ["managed_by_database"] } : v)));
    }),
  );
  mount(`/projects/${WEB.id}/variables`);
  await screen.findByTestId("var-PORT", {}, { timeout: 5000 });
  screen.getByRole("button", { name: ".env" }).click();
  const area = (await screen.findByLabelText("Contenu .env")) as HTMLTextAreaElement;
  fireEvent.change(area, { target: { value: area.value + "REDIS_URL=redis://autre:6379/0\n" } });
  screen.getByRole("button", { name: "Enregistrer" }).click();
  await waitFor(() => expect(bulks).toHaveLength(1));
  expect(await screen.findByText(/REDIS_URL : fournie par une base de données, laissée intacte\. Déliez la base pour la remplacer\./)).toBeInTheDocument();
});

it("suppression seule : le bandeau « non appliquées » s'affiche aussi", async () => {
  envPending = true;
  const applied = PROJECT_VARIABLES.map((v) => ({ ...v, pending_apply: false }));
  server.use(http.get("*/api/projects/:id/variables", () => HttpResponse.json(applied)));
  mount(`/projects/${WEB.id}/variables`);
  await screen.findByTestId("var-PORT", {}, { timeout: 5000 });
  const banner = await screen.findByRole("status");
  expect(banner).toHaveTextContent("Suppressions non appliquées.");
  expect(within(banner).getByRole("button", { name: "Enregistrer et redéployer" })).toBeInTheDocument();
});

it("rien à appliquer : pas de bandeau", async () => {
  const applied = PROJECT_VARIABLES.map((v) => ({ ...v, pending_apply: false }));
  server.use(http.get("*/api/projects/:id/variables", () => HttpResponse.json(applied)));
  mount(`/projects/${WEB.id}/variables`);
  await screen.findByTestId("var-PORT", {}, { timeout: 5000 });
  await new Promise((r) => setTimeout(r, 50));
  expect(screen.queryByRole("status")).not.toBeInTheDocument();
});

it("secret global non appliqué : « Appliquer à ce projet » ajoute ce projet à sa portée", async () => {
  mount(`/projects/${WEB.id}/variables`);
  const row = await screen.findByTestId("apply-STRIPE_WEBHOOK_SECRET", {}, { timeout: 5000 });
  // Déjà appliqué à ce projet : pas proposé.
  expect(screen.queryByTestId("apply-RESEND_API_KEY")).not.toBeInTheDocument();
  within(row).getByRole("button", { name: "Appliquer à ce projet" }).click();
  await waitFor(() => expect(patches).toHaveLength(1));
  const stripe = GLOBAL_VARIABLES.find((g) => g.key === "STRIPE_WEBHOOK_SECRET")!;
  expect(patches[0]).toEqual({ id: stripe.id, body: { projects: [...stripe.projects, WEB.id] }, csrf: "csrf-1" });
});

it("développeur : aucune liste des globales demandée, aucune proposition d'application", async () => {
  role = "developer";
  mount(`/projects/${WEB.id}/variables`);
  await screen.findByTestId("var-PORT", {}, { timeout: 5000 });
  expect(screen.queryByRole("button", { name: "Appliquer à ce projet" })).not.toBeInTheDocument();
  expect(globalGets).toBe(0);
});

const SITE = PROJECT_SUMMARIES[4];

it("projet Compose : arguments de build secrets confirmés listés, retrait et ajout par la case « Figer »", async () => {
  confirmations = [{ arg: "SENTRY_AUTH_TOKEN", variable: "SENTRY_TOKEN", confirmed_at: "2026-12-07T09:00:00Z", confirmed_by: "Alice Martin" }];
  mount(`/projects/${SITE.id}/variables`);
  const section = await screen.findByRole("region", { name: "Arguments de build secrets" }, { timeout: 5000 });
  const row = within(section).getByTestId("build-arg-SENTRY_AUTH_TOKEN-SENTRY_TOKEN");
  expect(row).toHaveTextContent("Alice Martin");
  expect(row).toHaveTextContent("variable secrète SENTRY_TOKEN");
  // Alternatives rappelées.
  expect(within(section).getByText(/variable d'exécution/)).toBeInTheDocument();
  fireEvent.click(within(row).getByRole("button", { name: "Retirer" }));
  await waitFor(() => expect(argWrites).toEqual([{ method: "DELETE", arg: "SENTRY_AUTH_TOKEN", variable: "SENTRY_TOKEN", env: "production", csrf: "csrf-1" }]));
  await waitFor(() => expect(within(section).queryByTestId("build-arg-SENTRY_AUTH_TOKEN-SENTRY_TOKEN")).not.toBeInTheDocument());
  // Ajout : argument et variable source, puis case décochée par défaut ; le bouton attend les deux noms et la case.
  fireEvent.change(within(section).getByLabelText("Nom de l'argument"), { target: { value: "API_TOKEN" } });
  const box = within(section).getByRole("checkbox", { name: "Figer cette valeur secrète dans l'image (elle restera lisible dans l'historique de l'image)" });
  expect(box).not.toBeChecked();
  const confirm = within(section).getByRole("button", { name: "Confirmer" });
  fireEvent.click(box);
  expect(confirm).toBeDisabled();
  fireEvent.change(within(section).getByLabelText("Variable secrète source"), { target: { value: "api_token" } });
  expect(confirm).toBeDisabled();
  fireEvent.change(within(section).getByLabelText("Variable secrète source"), { target: { value: "API_TOKEN_SECRET" } });
  expect(confirm).toBeEnabled();
  fireEvent.click(confirm);
  await waitFor(() => expect(argWrites[1]).toEqual({ method: "PUT", arg: "API_TOKEN", variable: "API_TOKEN_SECRET", env: "production", csrf: "csrf-1" }));
  expect(await within(section).findByTestId("build-arg-API_TOKEN-API_TOKEN_SECRET")).toBeInTheDocument();
  expect(box).not.toBeChecked();
});

it("projet Compose, ops : confirmations visibles, ni retrait ni ajout", async () => {
  role = "ops";
  confirmations = [{ arg: "SENTRY_AUTH_TOKEN", variable: "SENTRY_TOKEN", confirmed_at: "2026-12-07T09:00:00Z", confirmed_by: null }];
  mount(`/projects/${SITE.id}/variables`);
  const section = await screen.findByRole("region", { name: "Arguments de build secrets" }, { timeout: 5000 });
  expect(within(section).getByTestId("build-arg-SENTRY_AUTH_TOKEN-SENTRY_TOKEN")).toBeInTheDocument();
  expect(within(section).queryByRole("button", { name: "Retirer" })).not.toBeInTheDocument();
  expect(within(section).queryByRole("checkbox")).not.toBeInTheDocument();
});

it("projet sans Compose : pas de section « Arguments de build secrets »", async () => {
  mount(`/projects/${WEB.id}/variables`);
  await screen.findByTestId("var-PORT", {}, { timeout: 5000 });
  expect(screen.queryByRole("region", { name: "Arguments de build secrets" })).not.toBeInTheDocument();
});
