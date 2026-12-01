import { expect, it } from "vitest";

import { CATEGORY_OF, failedBehindOnline, failureLabel, statusLabel, timeAgo } from "./format";

const NOW = Date.parse("2026-05-15T12:00:00Z");

it("timeAgo : unités françaises", () => {
  const ago = (seconds: number) => timeAgo(new Date(NOW - seconds * 1000).toISOString(), NOW);
  expect(ago(5)).toBe("à l'instant");
  expect(ago(4 * 60)).toBe("il y a 4 min");
  expect(ago(3 * 3600)).toBe("il y a 3 h");
  expect(ago(2 * 86400)).toBe("il y a 2 j");
  expect(ago(65 * 86400)).toBe("il y a 2 mois");
  expect(timeAgo("pas une date", NOW)).toBe("—");
});

const fail = (stage: "clone" | "build" | "image" | "start" | "healthcheck" | "switch" | null) => ({ deployment_id: "d", stage, finished_at: null });

it("statusLabel : un échec est nommé d'après son étape, « build » seulement si c'est le build", () => {
  expect(statusLabel({ status: "failed", last_failure: fail("build") })).toBe("Échec du build");
  expect(statusLabel({ status: "failed", last_failure: fail("clone") })).toBe("Échec du clonage");
  expect(statusLabel({ status: "failed", last_failure: fail("start") })).toBe("Échec du démarrage");
  expect(statusLabel({ status: "failed", last_failure: fail("healthcheck") })).toBe("Échec du healthcheck");
  expect(statusLabel({ status: "failed", last_failure: fail(null) })).toBe("Échec du déploiement");
  expect(statusLabel({ status: "failed", last_failure: null })).toBe("Échec du déploiement");
  expect(failureLabel(undefined)).toBe("Échec du déploiement");
  expect(statusLabel({ status: "none", last_failure: null })).toBe("Pas encore déployé");
  // En ligne malgré un échec : le statut reste « En ligne », l'indice s'ajoute.
  expect(statusLabel({ status: "running", last_failure: fail("build") })).toBe("En ligne");
});

it("failedBehindOnline : seulement quand une version sert encore", () => {
  expect(failedBehindOnline({ status: "running", last_failure: fail("healthcheck") })).toBe(true);
  expect(failedBehindOnline({ status: "down", last_failure: fail("build") })).toBe(true);
  expect(failedBehindOnline({ status: "running", last_failure: null })).toBe(false);
  expect(failedBehindOnline({ status: "failed", last_failure: fail("build") })).toBe(false);
  expect(failedBehindOnline({ status: "building", last_failure: fail("build") })).toBe(false);
});

it("CATEGORY_OF : chaque statut a un seul onglet", () => {
  expect(CATEGORY_OF).toEqual({ running: "online", building: "progress", failed: "error", down: "error", unreachable: "error", stopped: "stopped", none: "never" });
});
