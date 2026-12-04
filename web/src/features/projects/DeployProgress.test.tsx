import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import type { Deployment } from "@/features/deployments/api";
import type { WireLogLine } from "@/features/logs/useLogStream";
import { CLOSE_POLICY, reconnectDelay } from "@/lib/ws";
import { DEPLOYMENTS, queuedDeployment } from "@/mocks/fixtures/deployments";

import { DeployProgress } from "./DeployProgress";

/** WebSocket simulé : les tests poussent les messages du serveur. */
class FakeSocket extends EventTarget {
  static all: FakeSocket[] = [];
  url: string;
  closed = false;
  constructor(url: string) {
    super();
    this.url = url;
    FakeSocket.all.push(this);
    // Jamais ouvert après une fermeture (comme un vrai WebSocket).
    queueMicrotask(() => {
      if (!this.closed) this.dispatchEvent(new Event("open"));
    });
  }
  close() {
    this.closed = true;
  }
  /** Fermeture côté serveur (`code`) ou coupure réseau (1006). */
  drop(code = 1006) {
    this.closed = true;
    act(() => {
      this.dispatchEvent(new Event("error"));
      this.dispatchEvent(new CloseEvent("close", { code }));
    });
  }
  push(lines: WireLogLine[]) {
    act(() => {
      for (const l of lines) this.dispatchEvent(new MessageEvent("message", { data: JSON.stringify(l) }));
    });
  }
}

const live = () => FakeSocket.all.filter((s) => !s.closed);
const wire = (sec: number, message: string, level = "info"): WireLogLine => ({ ts: `2026-12-03T10:00:0${sec}.000Z`, level, container: "build", message });
const opened = () => act(async () => {});

beforeEach(() => {
  FakeSocket.all = [];
  vi.stubGlobal("WebSocket", FakeSocket);
});

afterEach(() => {
  vi.unstubAllGlobals();
});

const running: Deployment = DEPLOYMENTS[0]!;
const failed: Deployment = {
  ...running,
  status: "failed",
  error: "docker compose config : echec (exit status: 1) : required variable POSTGRES_PASSWORD is missing a value",
  steps: [
    { stage: "clone", status: "succeeded", started_at: running.created_at, finished_at: running.created_at, duration_ms: 3000 },
    { stage: "build", status: "failed", started_at: running.created_at, finished_at: running.created_at, duration_ms: 1000, message: "docker compose config : echec (exit status: 1)" },
  ],
};

const logSection = () => screen.getByRole("region", { name: "Journal du déploiement" });

it("pendant un build : le journal du déploiement s'affiche en direct, sans texte « prochainement »", async () => {
  render(<DeployProgress deployment={running} />);
  await opened();
  expect(live().map((s) => new URL(s.url).searchParams.get("deployment"))).toEqual([running.id]);
  expect(within(logSection()).getByText("en direct")).toBeInTheDocument();
  live()[0]!.push([wire(0, "#1 [internal] load build definition"), wire(1, "#2 RUN pnpm install")]);
  expect(within(logSection()).getByText("#1 [internal] load build definition")).toBeInTheDocument();
  expect(within(logSection()).getByText("#2 RUN pnpm install")).toBeInTheDocument();
  expect(screen.queryByText(/prochainement/)).not.toBeInTheDocument();
});

it("hauteur bornée et défilement automatique vers la dernière ligne", () => {
  render(<DeployProgress deployment={running} />);
  const pre = logSection().querySelector("pre")!;
  expect(pre.style.maxHeight).toBe("220px");
  const scrolled = vi.fn();
  Object.defineProperty(pre, "scrollHeight", { configurable: true, get: () => 900 });
  Object.defineProperty(pre, "scrollTop", { configurable: true, get: () => 0, set: scrolled });
  live()[0]!.push([wire(0, "ligne 1")]);
  expect(scrolled).toHaveBeenLastCalledWith(900);
});

it("après un échec : la cause et le journal sont visibles ensemble, la cause au-dessus", () => {
  render(<DeployProgress deployment={failed} />);
  live()[0]!.push([wire(0, "required variable POSTGRES_PASSWORD is missing a value", "error")]);
  const alert = screen.getByRole("alert");
  expect(alert).toHaveTextContent("docker compose config : echec (exit status: 1) : required variable POSTGRES_PASSWORD is missing a value");
  const log = logSection();
  expect(within(log).getByText("required variable POSTGRES_PASSWORD is missing a value")).toBeInTheDocument();
  expect(alert.compareDocumentPosition(log) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  // Déploiement terminé : plus d'indicateur « en direct ».
  expect(within(log).queryByText("en direct")).not.toBeInTheDocument();
});

it("lien vers le déploiement complet (navigation de l'application si elle est fournie)", () => {
  const onOpen = vi.fn();
  render(<DeployProgress deployment={failed} onOpenDeployment={onOpen} />);
  const link = within(logSection()).getByRole("link", { name: /Ouvrir le déploiement/ });
  expect(link).toHaveAttribute("href", `/deployments/${failed.id}`);
  fireEvent.click(link);
  expect(onOpen).toHaveBeenCalledWith(failed.id);
});

it("flux refusé par le serveur (1008) : message neutre (session, second facteur, adresse ou droit) et lien pour recharger", () => {
  render(<DeployProgress deployment={running} />);
  live()[0]!.drop(CLOSE_POLICY);
  const section = logSection();
  expect(within(section).getByText("Le journal n'est pas accessible : reconnectez-vous ou vérifiez vos droits.")).toBeInTheDocument();
  expect(within(section).queryByText(/demandez ce droit/)).not.toBeInTheDocument();
  expect(within(section).getByRole("link", { name: "Recharger la page" })).toHaveAttribute("href", location.href);
  expect(within(section).queryByText("Aucun log")).not.toBeInTheDocument();
  expect(section.querySelector("pre")).toBeNull();
});

it("l'utilisateur remonte dans le journal : le défilement automatique s'arrête, puis reprend en bas", () => {
  render(<DeployProgress deployment={running} />);
  const pre = logSection().querySelector("pre")!;
  const scrolled = vi.fn();
  let top = 0;
  Object.defineProperty(pre, "scrollHeight", { configurable: true, get: () => 900 });
  Object.defineProperty(pre, "clientHeight", { configurable: true, get: () => 200 });
  Object.defineProperty(pre, "scrollTop", { configurable: true, get: () => top, set: scrolled });
  // Remonté : loin du bas (900 - 100 - 200 = 600 px).
  top = 100;
  fireEvent.scroll(pre);
  live()[0]!.push([wire(0, "ligne 1")]);
  expect(scrolled).not.toHaveBeenCalled();
  // Revenu en bas : le défilement automatique reprend.
  top = 700;
  fireEvent.scroll(pre);
  live()[0]!.push([wire(1, "ligne 2")]);
  expect(scrolled).toHaveBeenLastCalledWith(900);
});

it("fermeture de la fenêtre ou changement de déploiement : le flux est fermé", () => {
  const { rerender, unmount } = render(<DeployProgress deployment={running} />);
  const first = FakeSocket.all[0]!;
  const other = queuedDeployment(running.project_id);
  rerender(<DeployProgress deployment={other} />);
  expect(first.closed).toBe(true);
  expect(live().map((s) => new URL(s.url).searchParams.get("deployment"))).toEqual([other.id]);
  unmount();
  expect(FakeSocket.all.every((s) => s.closed)).toBe(true);
});

it("flux jamais ouvert (refus à l'ouverture ou réseau) : message clair, pas de cadre vide", () => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  try {
    render(<DeployProgress deployment={running} />);
    live()[0]!.drop();
    expect(within(logSection()).getByText(/Journal inaccessible pour le moment/)).toBeInTheDocument();
    expect(logSection().querySelector("pre")).toBeNull();
    act(() => vi.advanceTimersByTime(reconnectDelay(0)));
    expect(live()).toHaveLength(1);
  } finally {
    vi.useRealTimers();
  }
});

it("avant la création du déploiement : aucun flux ouvert, aucun texte « prochainement »", () => {
  render(<DeployProgress deployment={null} />);
  expect(FakeSocket.all).toHaveLength(0);
  expect(screen.queryByText(/prochainement/)).not.toBeInTheDocument();
  // Déploiement en file : le flux s'ouvre déjà (l'historique arrive avec le build).
  render(<DeployProgress deployment={queuedDeployment(running.project_id)} />);
  expect(FakeSocket.all).toHaveLength(1);
});
