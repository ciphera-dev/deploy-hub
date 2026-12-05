import { expect, it } from "vitest";

import { initialWatch, NEW_VERSION_CONFIRM_MS, NO_CHANGE_DEADLINE_MS, OUTAGE_MIN_POLLS, POLL_MS, resume, ROLLBACK_CONFIRM_MS, step, UNREACHABLE_AFTER_MS, type Probe, type Step, type WatchState } from "./watch";

const FROM = "v0.1.0";
const TO = "v0.2.0";
const down: Probe = { kind: "down" };
/** Version servie, sans avancement (repli : updater anterieur). */
const at = (version: string): Probe => ({ kind: "version", version, progress: null });
/** Version servie et etape ecrite par l'updater. */
const st = (version: string, state: Step, detail?: string, target = TO): Probe => ({ kind: "version", version, progress: { version: target, from: FROM, requested_at: 0, state, at: 0, detail } });
const n = (ms: number) => Math.ceil(ms / POLL_MS) + 1;

/** Applique `probes` a raison d'une sonde toutes les POLL_MS. */
function run(probes: Probe[], start = initialWatch(0)): WatchState {
  return probes.reduce((s, p, i) => step(s, p, (i + 1) * POLL_MS, FROM, TO), start);
}

it("avancement : chaque etape est suivie, succes seulement sur done", () => {
  expect(run([st(FROM, "downloading")]).phase).toEqual({ kind: "waiting", step: "downloading" });
  expect(run([st(FROM, "backing_up"), st(FROM, "installing")]).phase).toEqual({ kind: "waiting", step: "installing" });
  // Nouvelle version servie, mais stabilite en cours : pas encore un succes.
  const apparent = run([st(FROM, "restarting"), down, down, ...Array<Probe>(n(NEW_VERSION_CONFIRM_MS)).fill(st(TO, "stabilizing"))]);
  expect(apparent.phase).toEqual({ kind: "waiting", step: "stabilizing" });
  expect(step(apparent, st(TO, "done"), 10 * 60_000, FROM, TO).phase).toEqual({ kind: "done" });
});

it("avancement : rolled_back apres un succes apparent, avec la cause", () => {
  const s = run([st(FROM, "restarting"), down, down, at(TO), st(TO, "stabilizing"), st(FROM, "rolled_back", "Services instables après le redémarrage.")]);
  expect(s.phase).toEqual({ kind: "failed", current: FROM, rolledBack: true, detail: "Services instables après le redémarrage." });
});

it("avancement : refus immediat annonce aussitot", () => {
  expect(run([st(FROM, "refused", "Release invalide.")]).phase).toEqual({ kind: "failed", current: FROM, rolledBack: false, detail: "Release invalide." });
  expect(run([st(FROM, "refused", "  ")]).phase).toEqual({ kind: "failed", current: FROM, rolledBack: false, detail: null });
});

it("avancement d'une autre version : ignore (repli)", () => {
  expect(run([st(FROM, "done", undefined, "v0.3.0")]).phase).toEqual({ kind: "waiting", step: null });
});

it("coupure pendant le redemarrage : l'etape connue reste affichee", () => {
  expect(run([st(FROM, "restarting"), down, down]).phase).toEqual({ kind: "waiting", step: "restarting" });
});

it("reprise apres rechargement : etape de depart, finale ignoree", () => {
  expect(initialWatch(0, "backing_up").phase).toEqual({ kind: "waiting", step: "backing_up" });
  expect(initialWatch(0, "done").phase).toEqual({ kind: "waiting", step: null });
});

it("repli : nouvelle version stable NEW_VERSION_CONFIRM_MS, terminee ; avant, attente", () => {
  const probes = [at(FROM), down, down, ...Array<Probe>(n(NEW_VERSION_CONFIRM_MS)).fill(at(TO))];
  expect(run(probes.slice(0, -1)).phase).toEqual({ kind: "restarting" });
  expect(run(probes).phase).toEqual({ kind: "done" });
});

it("repli : nouvelle version puis retour de l'ancienne : retour arriere, pas de succes", () => {
  const s = run([down, down, at(TO), at(TO), down, down, ...Array<Probe>(n(ROLLBACK_CONFIRM_MS)).fill(at(FROM))]);
  expect(s.phase).toEqual({ kind: "failed", current: FROM, rolledBack: true, detail: null });
});

it("repli : ancienne version sans coupure, rien conclu avant NO_CHANGE_DEADLINE_MS (35 min)", () => {
  expect(NO_CHANGE_DEADLINE_MS).toBeGreaterThanOrEqual(30 * 60_000);
  expect(step(initialWatch(0), at(FROM), 25 * 60_000, FROM, TO).phase).toEqual({ kind: "waiting", step: null });
  const s = step(initialWatch(0), at(FROM), NO_CHANGE_DEADLINE_MS, FROM, TO);
  expect(s.phase).toEqual({ kind: "failed", current: FROM, rolledBack: false, detail: null });
});

it("repli : coupure puis ancienne version stable : retour arriere constate", () => {
  const outage = Array<Probe>(OUTAGE_MIN_POLLS).fill(down);
  const confirm = Array<Probe>(n(ROLLBACK_CONFIRM_MS)).fill(at(FROM));
  expect(run([...outage, ...confirm.slice(0, -1)]).phase).toEqual({ kind: "restarting" });
  expect(run([...outage, ...confirm]).phase).toEqual({ kind: "failed", current: FROM, rolledBack: true, detail: null });
});

it("erreur isolee (moins de OUTAGE_MIN_POLLS) : pas un redemarrage", () => {
  const s = run([down, ...Array<Probe>(n(ROLLBACK_CONFIRM_MS)).fill(at(FROM))]);
  expect(s.phase).toEqual({ kind: "waiting", step: null });
});

it("aucune reponse pendant UNREACHABLE_AFTER_MS : serveur injoignable, puis nouvel essai", () => {
  const s = run(Array<Probe>(Math.ceil(UNREACHABLE_AFTER_MS / POLL_MS)).fill(down), initialWatch(0, "restarting"));
  expect(s.phase).toEqual({ kind: "unreachable" });
  // Termine : plus aucune sonde ne change l'etat.
  expect(step(s, st(TO, "done"), UNREACHABLE_AFTER_MS + POLL_MS, FROM, TO).phase).toEqual({ kind: "unreachable" });
  expect(resume(s, UNREACHABLE_AFTER_MS + POLL_MS).phase).toEqual({ kind: "waiting", step: "restarting" });
});

it("avancement failed : intervention necessaire, avec la version qui repond (ni retour arriere ni rien de modifie)", () => {
  const s = run([st(FROM, "restarting"), down, down, st(TO, "failed", "Retour arrière incomplet : intervention nécessaire.")]);
  expect(s.phase).toEqual({ kind: "intervention", serving: TO, detail: "Retour arrière incomplet : intervention nécessaire." });
  // Termine : plus aucune sonde ne change l'etat.
  expect(step(s, st(TO, "done"), 60 * POLL_MS, FROM, TO).phase.kind).toBe("intervention");
  expect(initialWatch(0, "failed").phase).toEqual({ kind: "waiting", step: null });
});

it("attente reprise : le delai de repli part de la demande, pas du rechargement", () => {
  // Page rechargee 30 min apres la demande : plus que 5 min avant de conclure.
  const resumed = initialWatch(30 * 60_000, null, 0);
  expect(step(resumed, at(FROM), 34 * 60_000, FROM, TO).phase).toEqual({ kind: "waiting", step: null });
  expect(step(resumed, at(FROM), NO_CHANGE_DEADLINE_MS, FROM, TO).phase).toEqual({ kind: "failed", current: FROM, rolledBack: false, detail: null });
  // Sans reponse : le delai « ne répond pas » part, lui, du rechargement.
  expect(step(resumed, down, 31 * 60_000, FROM, TO).phase.kind).not.toBe("unreachable");
});
