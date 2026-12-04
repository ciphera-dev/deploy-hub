import { expect, it } from "vitest";

import { initialWatch, NO_CHANGE_DEADLINE_MS, OUTAGE_MIN_POLLS, POLL_MS, ROLLBACK_CONFIRM_MS, step, UNREACHABLE_AFTER_MS, type Probe, type WatchState } from "./watch";

const FROM = "v0.1.0";
const TO = "v0.2.0";
const down: Probe = { kind: "down" };
const at = (version: string): Probe => ({ kind: "version", version });

/** Applique `probes` a raison d'une sonde toutes les POLL_MS. */
function run(probes: Probe[], start = initialWatch(0)): WatchState {
  return probes.reduce((s, p, i) => step(s, p, (i + 1) * POLL_MS, FROM, TO), start);
}

it("nouvelle version : terminee", () => {
  expect(run([at(FROM), down, down, at(TO)]).phase).toEqual({ kind: "done" });
});

it("ancienne version sans coupure : attente, puis echec apres le delai", () => {
  expect(run([at(FROM), at(FROM)]).phase).toEqual({ kind: "waiting" });
  const s = step(initialWatch(0), at(FROM), NO_CHANGE_DEADLINE_MS, FROM, TO);
  expect(s.phase).toEqual({ kind: "failed", current: FROM, rolledBack: false });
});

it("coupure puis ancienne version stable : retour arriere constate", () => {
  const outage = Array<Probe>(OUTAGE_MIN_POLLS).fill(down);
  // Premiere reponse de l'ancienne version, puis ROLLBACK_CONFIRM_MS de plus.
  const confirm = Array<Probe>(Math.ceil(ROLLBACK_CONFIRM_MS / POLL_MS) + 1).fill(at(FROM));
  const almost = run([...outage, ...confirm.slice(0, -1)]);
  expect(almost.phase).toEqual({ kind: "restarting" });
  expect(run([...outage, ...confirm]).phase).toEqual({ kind: "failed", current: FROM, rolledBack: true });
});

it("erreur isolee (moins de OUTAGE_MIN_POLLS) : pas un redemarrage", () => {
  const s = run([down, ...Array<Probe>(Math.ceil(ROLLBACK_CONFIRM_MS / POLL_MS) + 1).fill(at(FROM))]);
  expect(s.phase).toEqual({ kind: "waiting" });
});

it("aucune reponse pendant UNREACHABLE_AFTER_MS : serveur injoignable", () => {
  const s = run(Array<Probe>(Math.ceil(UNREACHABLE_AFTER_MS / POLL_MS)).fill(down));
  expect(s.phase).toEqual({ kind: "unreachable" });
});
