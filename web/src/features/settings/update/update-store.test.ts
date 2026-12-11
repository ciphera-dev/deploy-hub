import { createMemoryHistory } from "@tanstack/react-router";
import { afterEach, expect, it, vi } from "vitest";

import { fatalError } from "@/app/errors/fatal-error-store";
import { createAppQueryClient } from "@/app/providers";
import { createAppRouter } from "@/app/router";

import { listenOtherTabs, parseRunning, runningUpdate } from "./update-store";

afterEach(() => {
  runningUpdate.stop();
  fatalError.clear();
});

it("message d'un autre onglet verifie avant usage", () => {
  expect(parseRunning({ from: "v0.1.0", to: "v0.2.0", notice: "En cours." })).toEqual({ from: "v0.1.0", to: "v0.2.0", notice: "En cours." });
  expect(parseRunning({ from: "v0.1.0", to: "v0.2.0", notice: "", startedAt: 1_000 })).toEqual({ from: "v0.1.0", to: "v0.2.0", notice: "", startedAt: 1_000 });
  for (const bad of [null, "v0.2.0", { from: "v0.1.0", to: "<b>", notice: "" }, { from: "v0.1.0", to: "v0.2.0" }, { from: "v0.1.0", to: "v0.2.0", notice: "x".repeat(1_001) }, { from: "v0.1.0", to: "v0.2.0", notice: "", startedAt: "1" }, { from: "v0.1.0", to: "v0.2.0", notice: "", startedAt: Number.NaN }, { from: "v0.1.0", to: "v0.2.0", notice: "", startedAt: -1 }]) {
    expect(parseRunning(bad)).toBeNull();
  }
});

it("mise a jour lancee dans un autre onglet : l'attente demarre ici aussi", async () => {
  if (typeof BroadcastChannel === "undefined") return;
  const stop = listenOtherTabs();
  const other = new BroadcastChannel("ciphera-update");
  other.postMessage({ from: "v0.1.0", to: "v0.2.0", notice: "En cours." });
  // Attente du message (et non un délai fixe, sensible à la charge de la machine).
  await vi.waitFor(() => expect(runningUpdate.get()).toEqual({ from: "v0.1.0", to: "v0.2.0", notice: "En cours." }));
  other.close();
  stop();
});

it("pendant une mise a jour, une coupure ne remplace pas la page", async () => {
  const client = createAppQueryClient(createAppRouter(createMemoryHistory({ initialEntries: ["/"] })));
  const offline = () => client.fetchQuery({ queryKey: ["coupure", Math.random()], queryFn: () => Promise.reject(new TypeError("Failed to fetch")), retry: false }).catch(() => undefined);
  runningUpdate.start({ from: "v0.1.0", to: "v0.2.0", notice: "En cours." }, { broadcast: false });
  await offline();
  expect(fatalError.get()).toBeNull();
  runningUpdate.stop();
  await offline();
  expect(fatalError.get()).toBe("offline");
});
