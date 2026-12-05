import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import { ME_QUERY_KEY } from "@/features/auth/api";

import { UpdateStatus } from "../sections/UpdateStatus";
import { page } from "./reload";
import { runningUpdate, useRunningUpdate } from "./update-store";
import { UpdateHost } from "./UpdateHost";
import { NEW_VERSION_CONFIRM_MS, POLL_MS, RELOAD_DELAY_MS, REQUEST_TIMEOUT_MS, ROLLBACK_CONFIRM_MS, UNREACHABLE_AFTER_MS, type Step } from "./watch";

const FROM = "v0.1.0";
const TO = "v0.2.0";
const NOTICE = "Mise à jour demandée. Le panneau redémarre pendant l'opération.";
const GENERAL = { id: "7f2a4c10-0000-4000-8000-000000000000", name: "Acme", slug: "acme", timezone: "Europe/Zurich", language: "fr", members: 2, mfa_required: false, update_check: true, update_check_env_off: false };

/** Reponse de `GET /api/health` : coupure reseau, code d'erreur, sans version, sans reponse, ou version servie. */
type Health = "network" | 502 | 503 | "noversion" | "hang" | string;
/** Etape lue par `GET /api/system/update-status` (`null` : aucun avancement). */
type Progress = { state: Step; detail?: string } | null;

let health: Health[];
let progress: Progress[];
let healthCalls: number;
let posted: unknown[];
let patched: unknown[];
let general: typeof GENERAL;
let version: Record<string, unknown>;

const json = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
const next = <T,>(queue: T[]): T => (queue.length > 1 ? queue.shift()! : queue[0]);

/** Sondes successives : chaque sonde lit une reponse de sante et un avancement. */
function polls(...list: [Health, Progress?][]) {
  health = list.map(([h]) => h);
  progress = list.map(([, p]) => p ?? null);
}
const at = (state: Step, detail?: string): Progress => ({ state, detail });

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
  if (pathname === "/api/system/update-status") {
    const p = next(progress);
    return json(p ? { update_status: { version: TO, from: FROM, requested_at: 1, state: p.state, at: 1, ...(p.detail ? { detail: p.detail } : {}) } } : {});
  }
  if (pathname === "/api/health") {
    healthCalls++;
    const h = next(health);
    if (h === "network") throw new TypeError("Failed to fetch");
    if (h === "hang") return new Promise((_, reject) => request.signal.addEventListener("abort", () => reject(new DOMException("delai depasse", "AbortError"))));
    if (h === "noversion") return json({ status: "ok" });
    if (typeof h === "number") return json({ status: "unavailable" }, h);
    return json({ status: "ok", version: h.replace(/^v/, "") });
  }
  throw new Error(`requete inattendue : ${request.method} ${pathname}`);
}

beforeEach(() => {
  polls([FROM]);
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
  runningUpdate.stop();
});

/** Le shell : inerte pendant l'attente, ecran d'attente rendu a cote (UpdateHost). */
function Shell() {
  const running = useRunningUpdate();
  return (
    <>
      <div data-testid="shell" inert={running ? true : undefined}>
        <main tabIndex={-1}>
          <UpdateStatus />
        </main>
      </div>
      <UpdateHost />
    </>
  );
}

function mount(role = "owner") {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  client.setQueryData(ME_QUERY_KEY, { id: "u1", name: "Alice", email: "alice@example.com", role, csrf_token: "csrf-1" });
  return render(
    <QueryClientProvider client={client}>
      <Shell />
    </QueryClientProvider>,
  );
}

/** Avance les minuteries factices (et les promesses qui en dependent). */
const tick = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));
const fakeTimers = () => vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval", "Date"] });
const overlay = () => screen.getByRole("dialog", { name: `Mise à jour vers ${TO}` });
const live = () => within(overlay()).getByRole("status");

async function confirm(password: string) {
  fireEvent.click(await screen.findByRole("button", { name: `Mettre à jour vers ${TO}` }));
  const dialog = await screen.findByRole("dialog", { name: "Mettre à jour Ciphera" });
  expect(dialog).toHaveTextContent(/modifications faites pendant la mise à jour/);
  fireEvent.change(within(dialog).getByLabelText("Votre mot de passe"), { target: { value: password } });
  return dialog;
}

/** Demande acceptee (202), minuteries factices a partir de la. */
async function start() {
  const dialog = await confirm("bon mot de passe");
  fakeTimers();
  fireEvent.click(within(dialog).getByRole("button", { name: "Mettre à jour" }));
  await tick(0);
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

it("etapes de l'updater affichees, succes seulement sur done, puis rechargement", async () => {
  const reload = vi.spyOn(page, "reload").mockImplementation(() => undefined);
  mount();
  polls([FROM, at("downloading")], [FROM, at("backing_up")], [FROM, at("installing")], ["network"], [502], [TO, at("restarting")], [TO, at("stabilizing")], [TO, at("done")]);
  await start();
  const region = live();
  expect(overlay()).toHaveTextContent(NOTICE);
  expect(screen.getByTestId("shell")).toHaveAttribute("inert");
  expect(screen.getByRole("button", { name: "Mise à jour en cours…", hidden: true })).toBeDisabled();

  await tick(POLL_MS);
  expect(region).toHaveTextContent("Téléchargement de la release…");
  await tick(POLL_MS);
  expect(region).toHaveTextContent("Sauvegarde de la base…");
  const steps = within(overlay()).getByRole("list", { name: "Étapes de la mise à jour" });
  expect(within(steps).getAllByRole("listitem").find((li) => li.getAttribute("aria-current") === "step")).toHaveTextContent("Sauvegarde");
  expect(steps).toHaveTextContent("Téléchargement (terminée)");
  await tick(POLL_MS);
  expect(region).toHaveTextContent("Installation de la nouvelle version…");
  // Coupures : l'etape connue reste affichee.
  await tick(POLL_MS);
  await tick(POLL_MS);
  expect(region).toHaveTextContent("Installation de la nouvelle version…");
  await tick(POLL_MS);
  expect(region).toHaveTextContent("Redémarrage du panneau");
  // Nouvelle version servie mais stabilite en cours : pas encore de succes.
  await tick(POLL_MS);
  expect(region).toHaveTextContent("Vérification de la stabilité des services…");
  expect(reload).not.toHaveBeenCalled();
  await tick(POLL_MS);
  expect(region).toHaveTextContent(`Ciphera est à jour : ${TO}`);
  // Une seule region d'annonce, la meme du debut a la fin.
  expect(live()).toBe(region);
  expect(within(overlay()).getAllByRole("status")).toHaveLength(1);
  expect(reload).not.toHaveBeenCalled();
  await tick(RELOAD_DELAY_MS);
  expect(reload).toHaveBeenCalledTimes(1);
  expect(posted).toEqual([{ version: TO, password: "bon mot de passe" }]);
});

it("succes apparent puis rolled_back : echec, cause rendue en texte, plus d'interrogation", async () => {
  const reload = vi.spyOn(page, "reload").mockImplementation(() => undefined);
  mount();
  const cause = "Services instables après le redémarrage <img src=x onerror=alert(1)>";
  polls([FROM, at("restarting")], ["network"], ["network"], [TO, at("stabilizing")], [FROM, at("rolled_back", cause)]);
  await start();
  for (let i = 0; i < 4; i++) await tick(POLL_MS);
  expect(live()).toHaveTextContent("Vérification de la stabilité des services…");
  await tick(POLL_MS);
  expect(live()).toHaveTextContent(`La mise à jour a échoué, Ciphera est revenu à ${FROM}.`);
  expect(overlay()).toHaveTextContent(`Cause : ${cause}`);
  expect(overlay().querySelector("img")).toBeNull();
  expect(overlay()).toHaveTextContent(/journalctl -u ciphera-updater/);
  const calls = healthCalls;
  await tick(10 * POLL_MS + RELOAD_DELAY_MS);
  expect(healthCalls).toBe(calls);
  expect(reload).not.toHaveBeenCalled();
});

it("refus immediat : annonce des la premiere sonde", async () => {
  mount();
  polls([FROM, at("refused", "Release invalide (téléchargement, signature ou empreinte) : rien n'a été modifié.")]);
  await start();
  await tick(POLL_MS);
  expect(live()).toHaveTextContent(`La mise à jour a échoué, Ciphera est toujours en ${FROM}.`);
  expect(overlay()).toHaveTextContent("Cause : Release invalide");
});

it("repli sans avancement (updater anterieur) : nouvelle version confirmee apres NEW_VERSION_CONFIRM_MS", async () => {
  vi.spyOn(page, "reload").mockImplementation(() => undefined);
  mount();
  polls(["network"], [503], [TO]);
  await start();
  for (let t = 0; t < 3 * POLL_MS + NEW_VERSION_CONFIRM_MS - POLL_MS; t += POLL_MS) await tick(POLL_MS);
  expect(live()).toHaveTextContent("Le panneau redémarre sur la nouvelle version…");
  await tick(2 * POLL_MS);
  expect(live()).toHaveTextContent(`Ciphera est à jour : ${TO}`);
});

it("repli sans avancement : coupure puis ancienne version stable, retour arriere", async () => {
  mount();
  polls(["network"], ["network"], [FROM]);
  await start();
  for (let t = 0; t < ROLLBACK_CONFIRM_MS + 3 * POLL_MS; t += POLL_MS) await tick(POLL_MS);
  expect(live()).toHaveTextContent(`La mise à jour a échoué, Ciphera est revenu à ${FROM}.`);
});

it.each<Health>(["network", "noversion", "hang"])("aucune reponse exploitable (%s) : message neutre, bouton pour reessayer", async (h) => {
  vi.spyOn(page, "reload").mockImplementation(() => undefined);
  mount();
  polls([h]);
  await start();
  const step = h === "hang" ? POLL_MS + REQUEST_TIMEOUT_MS : POLL_MS;
  for (let t = 0; t <= UNREACHABLE_AFTER_MS + step; t += step) await tick(step);
  expect(live()).toHaveTextContent("Le serveur ne répond pas encore");
  const calls = healthCalls;
  await tick(10 * step);
  expect(healthCalls).toBe(calls);
  polls([TO, at("done")]);
  fireEvent.click(within(overlay()).getByRole("button", { name: "Réessayer de joindre le serveur" }));
  await tick(POLL_MS);
  expect(live()).toHaveTextContent(`Ciphera est à jour : ${TO}`);
});

it("focus garde dans l'attente : jamais rendu au bouton masque, Tab boucle dans la carte", async () => {
  mount();
  polls([FROM, at("refused", "Version refusée.")]);
  await start();
  await tick(0);
  const card = overlay();
  expect(card.contains(document.activeElement)).toBe(true);
  // La fenetre de confirmation rend le focus a son bouton : il revient dans la carte.
  const hidden = screen.getByRole("button", { name: "Mise à jour en cours…", hidden: true });
  act(() => hidden.focus());
  expect(card.contains(document.activeElement)).toBe(true);
  await tick(POLL_MS);
  const close = within(card).getByRole("button", { name: "Fermer" });
  act(() => close.focus());
  fireEvent.keyDown(card, { key: "Tab" });
  expect(document.activeElement).toBe(close);
  act(() => card.focus());
  fireEvent.keyDown(card, { key: "Tab", shiftKey: true });
  expect(document.activeElement).toBe(close);
  // Fermer : le shell redevient actif, le bouton de mise a jour aussi.
  fireEvent.click(close);
  await tick(0);
  expect(screen.queryByRole("dialog", { name: /Mise à jour vers/ })).toBeNull();
  expect(screen.getByTestId("shell")).not.toHaveAttribute("inert");
  expect(screen.getByRole("button", { name: `Mettre à jour vers ${TO}` })).toBeEnabled();
});

it("demontage pendant l'attente : plus aucune sonde", async () => {
  const view = mount();
  polls([FROM, at("downloading")]);
  await start();
  await tick(POLL_MS);
  const calls = healthCalls;
  expect(calls).toBeGreaterThan(0);
  view.unmount();
  await tick(10 * POLL_MS);
  expect(healthCalls).toBe(calls);
});

it("retour arriere en echec : ecran d'intervention, version qui repond, ni retour ni « rien de modifie »", async () => {
  const reload = vi.spyOn(page, "reload").mockImplementation(() => undefined);
  mount();
  polls([FROM, at("restarting")], ["network"], ["network"], [TO, at("failed", "Retour arrière incomplet : intervention nécessaire.")]);
  await start();
  for (let i = 0; i < 4; i++) await tick(POLL_MS);
  expect(live()).toHaveTextContent("La mise à jour a échoué et le retour arrière n'a pas abouti : intervention nécessaire.");
  expect(overlay()).toHaveTextContent(`Version qui répond : ${TO}`);
  expect(overlay()).toHaveTextContent("Cause : Retour arrière incomplet");
  expect(overlay()).toHaveTextContent(/journalctl -u ciphera-updater\.service/);
  expect(overlay()).not.toHaveTextContent(/revenu à|Rien n'a été modifié|base sauvegardée/);
  const calls = healthCalls;
  await tick(10 * POLL_MS);
  expect(healthCalls).toBe(calls);
  expect(reload).not.toHaveBeenCalled();
});

it("attente reprise puis fermee : focus sur un element visible et actif", async () => {
  version = { current: FROM, latest: TO, update_status: { version: TO, from: FROM, requested_at: 1, state: "installing", at: 1 } };
  mount();
  await screen.findByRole("dialog", { name: `Mise à jour vers ${TO}` });
  // Le bouton de la page reste desactive (avancement non final en cache).
  expect(await screen.findByRole("button", { name: "Mise à jour en cours…", hidden: true })).toBeDisabled();
  polls([FROM, at("refused", "Version refusée.")]);
  version = { current: FROM, latest: TO, update_status: { version: TO, from: FROM, requested_at: 1, state: "refused", at: 2 } };
  fireEvent.click(await within(overlay()).findByRole("button", { name: "Fermer" }, { timeout: POLL_MS + 2_000 }));
  // Le bouton de la page, encore desactive a la fermeture, ne recoit pas le focus.
  await vi.waitFor(() => expect(document.activeElement).not.toBe(document.body));
  const focused = document.activeElement as HTMLElement;
  expect(focused).not.toHaveAttribute("disabled");
  expect(focused.tagName === "MAIN" || focused.hasAttribute("data-update-action")).toBe(true);
});

it("shell demonte pendant l'attente : l'attente s'arrete", async () => {
  const view = mount();
  polls([FROM, at("downloading")]);
  await start();
  expect(runningUpdate.get()).not.toBeNull();
  view.unmount();
  expect(runningUpdate.get()).toBeNull();
});

it("rechargement pendant l'attente : ecran repris a l'etape lue, bouton desactive", async () => {
  version = { current: FROM, latest: TO, update_status: { version: TO, from: FROM, requested_at: 1, state: "installing", at: 1 } };
  mount();
  const card = await screen.findByRole("dialog", { name: `Mise à jour vers ${TO}` });
  expect(within(card).getByRole("status")).toHaveTextContent("Installation de la nouvelle version…");
  expect(await screen.findByRole("button", { name: "Mise à jour en cours…", hidden: true })).toBeDisabled();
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
