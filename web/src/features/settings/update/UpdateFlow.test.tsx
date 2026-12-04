import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import { ME_QUERY_KEY } from "@/features/auth/api";

import { UpdateStatus } from "../sections/UpdateStatus";
import { page } from "./reload";
import { POLL_MS, RELOAD_DELAY_MS, ROLLBACK_CONFIRM_MS, UNREACHABLE_AFTER_MS } from "./watch";

const FROM = "v0.1.0";
const TO = "v0.2.0";
const NOTICE = "Mise à jour demandée. Le panneau redémarre pendant l'opération.";
const GENERAL = { id: "7f2a4c10-0000-4000-8000-000000000000", name: "Acme", slug: "acme", timezone: "Europe/Zurich", language: "fr", members: 2, mfa_required: false, update_check: true, update_check_env_off: false };

type Health = "network" | 502 | 503 | string;

let health: Health[];
let healthCalls: number;
let posted: unknown[];
let patched: unknown[];
let general: typeof GENERAL;
let version: Record<string, unknown>;

const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

async function route(request: Request): Promise<Response> {
  const { pathname } = new URL(request.url);
  if (pathname === "/api/system/version") return json(version);
  if (pathname === "/api/settings/general" && request.method === "GET") return json(general);
  if (pathname === "/api/settings/general" && request.method === "PATCH") {
    const body = (await request.json()) as Partial<typeof GENERAL>;
    patched.push(body);
    general = { ...general, ...body };
    return json(general);
  }
  if (pathname === "/api/system/update") {
    const body = (await request.json()) as { version: string; password: string };
    posted.push(body);
    if (body.password !== "bon mot de passe") return json({ error: { code: "invalid_credentials", message: "Mot de passe incorrect." } }, 401);
    return json({ version: body.version, notice: NOTICE }, 202);
  }
  if (pathname === "/api/health") {
    healthCalls++;
    const next = health.length > 1 ? health.shift()! : health[0];
    if (next === "network") throw new TypeError("Failed to fetch");
    if (typeof next === "number") return json({ status: "unavailable" }, next);
    return json({ status: "ok", version: next.replace(/^v/, "") });
  }
  throw new Error(`requete inattendue : ${request.method} ${pathname}`);
}

beforeEach(() => {
  health = [FROM];
  healthCalls = 0;
  posted = [];
  patched = [];
  general = { ...GENERAL };
  version = { current: FROM, latest: TO };
  vi.stubGlobal("fetch", vi.fn((input: Request) => route(input)));
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

function mount(role = "owner") {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  client.setQueryData(ME_QUERY_KEY, { id: "u1", name: "Alice", email: "alice@example.com", role, csrf_token: "csrf-1" });
  render(
    <QueryClientProvider client={client}>
      <UpdateStatus />
    </QueryClientProvider>,
  );
}

/** Avance les minuteries factices (et les promesses qui en dependent). */
const tick = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));

async function confirm(password: string) {
  fireEvent.click(await screen.findByRole("button", { name: `Mettre à jour vers ${TO}` }));
  const dialog = await screen.findByRole("dialog", { name: "Mettre à jour Ciphera" });
  expect(dialog).toHaveTextContent(/modifications faites pendant la mise à jour/);
  fireEvent.change(within(dialog).getByLabelText("Votre mot de passe"), { target: { value: password } });
  return dialog;
}

it("mauvais mot de passe : erreur affichee, rien ne demarre", async () => {
  mount();
  const dialog = await confirm("faux");
  fireEvent.click(within(dialog).getByRole("button", { name: "Mettre à jour" }));
  expect(await within(dialog).findByText("Mot de passe incorrect.")).toBeInTheDocument();
  expect(posted).toEqual([{ version: TO, password: "faux" }]);
  expect(screen.queryByRole("dialog", { name: /Mise à jour vers/ })).toBeNull();
  expect(healthCalls).toBe(0);
});

it("flux complet : 202, coupures, nouvelle version, ecran de fin puis rechargement", async () => {
  const reload = vi.spyOn(page, "reload").mockImplementation(() => undefined);
  mount();
  const dialog = await confirm("bon mot de passe");
  health = ["network", 503, 502, TO];
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"] });
  fireEvent.click(within(dialog).getByRole("button", { name: "Mettre à jour" }));
  await tick(0);
  const overlay = screen.getByRole("dialog", { name: `Mise à jour vers ${TO}` });
  expect(within(overlay).getByRole("status")).toHaveTextContent(/en cours/);
  expect(overlay).toHaveTextContent(NOTICE);
  for (let i = 0; i < 3; i++) await tick(POLL_MS);
  expect(within(overlay).getByRole("status")).toHaveTextContent(/redémarre/);
  expect(reload).not.toHaveBeenCalled();
  await tick(POLL_MS);
  expect(within(overlay).getByRole("status")).toHaveTextContent(`Ciphera est à jour : ${TO}`);
  expect(reload).not.toHaveBeenCalled();
  await tick(RELOAD_DELAY_MS);
  expect(reload).toHaveBeenCalledTimes(1);
  expect(posted).toEqual([{ version: TO, password: "bon mot de passe" }]);
});

it("ancienne version apres la coupure et le delai : echec et marche a suivre", async () => {
  const reload = vi.spyOn(page, "reload").mockImplementation(() => undefined);
  mount();
  const dialog = await confirm("bon mot de passe");
  health = ["network", "network", FROM];
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"] });
  fireEvent.click(within(dialog).getByRole("button", { name: "Mettre à jour" }));
  await tick(0);
  for (let t = 0; t < ROLLBACK_CONFIRM_MS + 3 * POLL_MS; t += POLL_MS) await tick(POLL_MS);
  const overlay = screen.getByRole("dialog", { name: `Mise à jour vers ${TO}` });
  expect(within(overlay).getByRole("alert")).toHaveTextContent(`La mise à jour a échoué, Ciphera est revenu à ${FROM}`);
  expect(overlay).toHaveTextContent(/journalctl -u ciphera-updater/);
  const calls = healthCalls;
  await tick(10 * POLL_MS);
  expect(healthCalls).toBe(calls);
  expect(reload).not.toHaveBeenCalled();
});

it("aucune reponse : message neutre, plus d'interrogation, bouton pour reessayer", async () => {
  vi.spyOn(page, "reload").mockImplementation(() => undefined);
  mount();
  const dialog = await confirm("bon mot de passe");
  health = ["network"];
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"] });
  fireEvent.click(within(dialog).getByRole("button", { name: "Mettre à jour" }));
  await tick(0);
  for (let t = 0; t <= UNREACHABLE_AFTER_MS; t += POLL_MS) await tick(POLL_MS);
  const overlay = screen.getByRole("dialog", { name: `Mise à jour vers ${TO}` });
  expect(within(overlay).getByRole("status")).toHaveTextContent("Le serveur ne répond pas encore");
  const calls = healthCalls;
  await tick(10 * POLL_MS);
  expect(healthCalls).toBe(calls);
  health = [TO];
  fireEvent.click(within(overlay).getByRole("button", { name: "Réessayer de joindre le serveur" }));
  await tick(POLL_MS);
  expect(within(overlay).getByRole("status")).toHaveTextContent(`Ciphera est à jour : ${TO}`);
});

it("administrateur non proprietaire : pas de bouton de mise a jour", async () => {
  mount("admin");
  expect(await screen.findByText("Seul le propriétaire peut lancer la mise à jour")).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: /Mettre à jour vers/ })).toBeNull();
});

it("interrupteur de la verification : enregistre aussitot", async () => {
  mount("admin");
  const toggle = await screen.findByRole("switch", { name: "Vérifier les nouvelles versions" });
  await vi.waitFor(() => expect(toggle).toBeChecked());
  fireEvent.click(toggle);
  await vi.waitFor(() => expect(patched).toEqual([{ update_check: false }]));
});

it("verification coupee par CIPHERA_UPDATE_CHECK=0 : interrupteur desactive", async () => {
  general = { ...GENERAL, update_check_env_off: true };
  version = { current: FROM, update_check_off: true };
  mount();
  expect(await screen.findByText(/CIPHERA_UPDATE_CHECK=0/)).toBeInTheDocument();
  expect(screen.getByRole("switch", { name: "Vérifier les nouvelles versions" })).toBeDisabled();
  expect(screen.queryByRole("button", { name: /Mettre à jour vers/ })).toBeNull();
});
