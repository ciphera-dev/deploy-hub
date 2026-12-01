import { createMemoryHistory } from "@tanstack/react-router";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, it, vi } from "vitest";

import { AppProviders, createAppQueryClient } from "@/app/providers";
import { createAppRouter } from "@/app/router";
import { setCsrfToken } from "@/lib/api/csrf";
import { liveMetrics, LOCAL_ID, metricsPoint, REMOTE_ID, serverMetrics } from "@/mocks/fixtures/monitoring";

import { REFRESH_MS, type ServerMetrics } from "./api";

const ME = { id: "u1", name: "Alice Martin", email: "alice@example.com", role: "viewer", csrf_token: "csrf-1" };
let reply: (q: URLSearchParams) => Response = (q) => HttpResponse.json(serverMetrics((q.get("range") as "1h") ?? "1h", q.get("server") ?? undefined));
let queries: URLSearchParams[] = [];

const server = setupServer(
  http.get("*/api/me", () => HttpResponse.json(ME)),
  http.get("*/api/projects", () => HttpResponse.json([])),
  http.get("*/api/metrics", ({ request }) => {
    const q = new URL(request.url).searchParams;
    queries.push(q);
    return reply(q);
  }),
);

class FakeSocket extends EventTarget {
  static all: FakeSocket[] = [];
  constructor(public url: string) {
    super();
    FakeSocket.all.push(this);
  }
  close() {}
  open() {
    act(() => {
      this.dispatchEvent(new Event("open"));
    });
  }
  send(data: unknown) {
    act(() => {
      this.dispatchEvent(new MessageEvent("message", { data: JSON.stringify(data) }));
    });
  }
  end(code = 1006) {
    act(() => {
      this.dispatchEvent(new CloseEvent("close", { code }));
    });
  }
}
const lastSocket = () => FakeSocket.all[FakeSocket.all.length - 1]!;

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterAll(() => server.close());
beforeEach(() => {
  setCsrfToken("csrf-1");
  reply = (q) => HttpResponse.json(serverMetrics((q.get("range") as "1h") ?? "1h", q.get("server") ?? undefined));
  queries = [];
  FakeSocket.all = [];
  vi.stubGlobal("WebSocket", FakeSocket);
});
afterEach(() => {
  server.resetHandlers();
  vi.unstubAllGlobals();
});

function mount(url = "/monitoring") {
  const router = createAppRouter(createMemoryHistory({ initialEntries: [url] }));
  render(<AppProviders router={router} client={createAppQueryClient(router)} />);
  return router;
}

async function page() {
  return screen.findByRole("region", { name: "Infrastructure" }, { timeout: 5000 });
}

it("serveur en direct : cartes, graphique, conteneurs les plus gourmands et stockage", async () => {
  mount();
  const hero = await page();
  expect(within(hero).getByRole("heading", { name: "srv-par-01" })).toBeInTheDocument();
  expect(within(hero).getByText("Opérationnel")).toBeInTheDocument();
  expect(lastSocket().url).toContain(`/api/ws/metrics?server=${LOCAL_ID}`);
  expect(lastSocket().url).toMatch(/^ws:/);
  // Flux ouvert et mesure fraiche : « En direct ».
  lastSocket().open();
  expect(within(hero).getByRole("status")).toHaveTextContent("En direct");

  const kpis = screen.getByRole("region", { name: "Mesures courantes" });
  expect(within(kpis).getByText("CPU")).toBeInTheDocument();
  expect(within(kpis).getAllByRole("meter")).toHaveLength(3);
  expect(within(kpis).getByText(/16 Go$/)).toBeInTheDocument();
  expect(within(kpis).getByText(/240 Go$/)).toBeInTheDocument();

  const charts = screen.getByRole("region", { name: "Graphiques" });
  expect(within(charts).getByRole("img")).toHaveAccessibleName(/^CPU sur 1 h : CPU moyenne .* %, pic .*, minimum .*, dernier .*\.$/);
  fireEvent.click(within(charts).getByRole("button", { name: "Réseau" }));
  expect(within(charts).getByRole("img")).toHaveAccessibleName(/^Réseau sur 1 h : Entrant moyenne .*b\/s.*Sortant/);
  expect(within(charts).getByText("Valeurs (tableau)")).toBeInTheDocument();

  const top = screen.getByRole("region", { name: "Conteneurs les plus gourmands" });
  const rows = within(top).getAllByRole("row").slice(1);
  expect(within(rows[0]!).getByText("web")).toBeInTheDocument();
  expect(within(rows[1]!).getByText("postgres")).toBeInTheDocument();
  expect(within(rows[1]!).getByText("Compose")).toBeInTheDocument();
  const stopped = rows.find((r) => within(r).queryByText("mariadb"))!;
  expect(within(stopped).getAllByText("Arrêté").length).toBe(2);
  // Mobile : état repris à côté du nom (colonne État masquée sous 768 px).
  expect(stopped.querySelector(".mon-cell-state")).toHaveTextContent("Arrêté");
  // Service non lu à temps par l'agent : « Mesure indisponible », jamais 0 %, classé en dernier.
  const lastRow = rows[rows.length - 1]!;
  expect(within(lastRow).getByText("queue")).toBeInTheDocument();
  expect(within(lastRow).getByText("Mesure indisponible")).toBeInTheDocument();
  expect(within(lastRow).queryByText("0 %")).toBeNull();
  fireEvent.click(within(top).getByRole("button", { name: "Mémoire" }));
  const byMem = within(top).getAllByRole("row").slice(1);
  expect(within(byMem[0]!).getByText("postgres")).toBeInTheDocument();
  expect(within(byMem[byMem.length - 1]!).getByText("queue")).toBeInTheDocument();

  const storage = screen.getByRole("region", { name: "Stockage" });
  expect(within(storage).getByText(/Libre/)).toBeInTheDocument();
});

it("une mesure en direct met à jour les valeurs sans recharger la page", async () => {
  mount();
  await page();
  lastSocket().open();
  const msg = liveMetrics(1);
  msg.point.cpu_percent = 91;
  msg.containers[0]!.name = "web-live";
  lastSocket().send(msg);
  const kpis = screen.getByRole("region", { name: "Mesures courantes" });
  expect(within(kpis).getAllByText("91 %").length).toBeGreaterThan(0);
  expect(within(screen.getByRole("region", { name: "Conteneurs les plus gourmands" })).getByText("web-live")).toBeInTheDocument();
  expect(within(screen.getByRole("region", { name: "Infrastructure" })).getByText(/il y a \d+ s/)).toBeInTheDocument();
  // Message d'un autre serveur : ignoré.
  lastSocket().send({ ...liveMetrics(2), server_id: REMOTE_ID, point: { ...msg.point, cpu_percent: 3 } });
  expect(within(kpis).getAllByText("91 %").length).toBeGreaterThan(0);
  expect(queries).toHaveLength(1);
});

it("mesures périmées et agent déconnecté : « Plus de mesure depuis … »", async () => {
  const now = Date.now();
  reply = () => HttpResponse.json({ ...serverMetrics("1h", REMOTE_ID, now), last_at: now - 10 * 60_000 } satisfies ServerMetrics);
  mount();
  const hero = await page();
  expect(within(hero).getByText("Agent déconnecté")).toBeInTheDocument();
  const alert = screen.getByRole("alert");
  expect(alert).toHaveTextContent("Plus de mesure depuis 10 min");
  expect(alert).toHaveTextContent("L'agent de ce serveur est déconnecté");
  expect(alert).toHaveTextContent("Agent injoignable");
  // Tableau des conteneurs atténué, avec l'heure de l'état affiché.
  const top = screen.getByRole("region", { name: "Conteneurs les plus gourmands" });
  expect(top).toHaveClass("mon-panel--stale");
  expect(within(top).getByText(/^État à \d{2}:\d{2}$/)).toBeInTheDocument();
  lastSocket().open();
  expect(within(hero).getByRole("status")).not.toHaveTextContent("En direct");
});

it("agent connecté mais mesures périmées : signalé comme tel", async () => {
  const now = Date.now();
  const local = serverMetrics("1h", LOCAL_ID, now);
  reply = () => HttpResponse.json({ ...local, last_at: now - 5 * 60_000, current: metricsPoint(1, now - 5 * 60_000) });
  mount();
  const hero = await page();
  expect(within(hero).getByText("Mesures périmées")).toBeInTheDocument();
  expect(screen.getByRole("alert")).toHaveTextContent("L'agent est connecté mais n'envoie plus de mesures");
});

it("changer de période et de serveur relance la requête et le flux", async () => {
  mount();
  await page();
  expect(queries[0]!.get("range")).toBe("1h");
  expect(queries[0]!.get("server")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "24 h" }));
  await waitFor(() => expect(queries.some((q) => q.get("range") === "24h")).toBe(true));
  expect(screen.getByRole("button", { name: "24 h" })).toHaveAttribute("aria-pressed", "true");

  const before = FakeSocket.all.length;
  fireEvent.click(screen.getAllByRole("combobox")[0]!);
  fireEvent.click(await screen.findByRole("option", { name: "srv-fra-02" }));
  await waitFor(() => expect(queries.some((q) => q.get("server") === REMOTE_ID && q.get("range") === "24h")).toBe(true));
  await waitFor(() => expect(within(screen.getByRole("region", { name: "Infrastructure" })).getByRole("heading", { name: "srv-fra-02" })).toBeInTheDocument());
  expect(FakeSocket.all.length).toBe(before + 1);
  expect(lastSocket().url).toContain(`server=${REMOTE_ID}`);
});

it("flux coupé : « Reconnexion… », puis fermé pour accès refusé : « Direct interrompu »", async () => {
  mount();
  const hero = await page();
  lastSocket().open();
  lastSocket().end(1006);
  expect(within(hero).getByRole("status")).toHaveTextContent("Reconnexion…");
  // Accès refusé : aucune reconnexion.
  await waitFor(() => expect(FakeSocket.all.length).toBe(2), { timeout: 3000 });
  lastSocket().end(1008);
  expect(within(hero).getByRole("status")).toHaveTextContent("Direct interrompu");
  expect(screen.getByText(/Direct interrompu par le serveur/)).toBeInTheDocument();
});

it("aucun serveur : état vide, aucun flux", async () => {
  reply = () => HttpResponse.json({ ...serverMetrics(), servers: [], server: undefined, current: null, last_at: null, points: [], containers: [] });
  mount();
  expect(await screen.findByText(/Aucun serveur enregistré/)).toBeInTheDocument();
  expect(FakeSocket.all).toHaveLength(0);
});

it("serveur sans aucune mesure : message d'attente", async () => {
  reply = () => HttpResponse.json({ ...serverMetrics(), current: null, last_at: null, fresh: false, points: [], containers: [] });
  mount();
  await page();
  expect(screen.getByText(/Aucune mesure reçue de ce serveur pour l'instant/)).toBeInTheDocument();
  expect(screen.getByText("Aucune mesure sur cette période.")).toBeInTheDocument();
});

it("erreur de l'API (paramètres refusés) : message et nouvel essai", async () => {
  let fail = true;
  reply = (q) => (fail ? HttpResponse.json({ error: { code: "validation_failed", message: "x" } }, { status: 422 }) : HttpResponse.json(serverMetrics((q.get("range") as "1h") ?? "1h")));
  mount();
  const alert = await screen.findByRole("alert");
  expect(alert).toHaveTextContent("Mesures indisponibles");
  fail = false;
  fireEvent.click(within(alert).getByRole("button", { name: "Réessayer" }));
  expect(await page()).toBeInTheDocument();
});

it("rafraîchissement en échec (5xx) : la page reste, avec un bandeau", async () => {
  vi.useFakeTimers({ shouldAdvanceTime: true });
  try {
    mount();
    await page();
    reply = () => HttpResponse.json({ error: { code: "internal", message: "x" } }, { status: 503 });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(REFRESH_MS + 3_000);
    });
    await waitFor(() => expect(screen.getByText(/Actualisation impossible/)).toBeInTheDocument());
    expect(screen.getByRole("region", { name: "Infrastructure" })).toBeInTheDocument();
  } finally {
    vi.useRealTimers();
  }
});
