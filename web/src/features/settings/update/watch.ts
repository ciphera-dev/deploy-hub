/**
 * Suivi d'une mise a jour demandee depuis le panneau (`POST /api/system/update`, 202).
 *
 * L'updater (`crates/cli/src/updater.rs`) telecharge et verifie la release pendant que l'ancien
 * panneau tourne encore (archive : 10 min au plus, metadonnees : 2 min), sauvegarde la base, remplace
 * les fichiers, redemarre les services et attend `GET /api/health` 60 s (puis 15 s de stabilite).
 * Sans reponse : retour aux fichiers et a la base d'avant, puis nouveau redemarrage. Il ne laisse
 * aucune trace lisible par le panneau (seulement le journal systemd) : le panneau deduit l'issue de
 * la version que sert `GET /api/health` (session ouverte : version donnee, 503 tant que la base ne
 * repond pas).
 *
 * - version demandee : termine ;
 * - coupure constatee (au moins [`OUTAGE_MIN_POLLS`] sondes en echec d'affilee), puis ancienne
 *   version stable pendant [`ROLLBACK_CONFIRM_MS`] : retour arriere ;
 * - ancienne version sans aucune coupure apres [`NO_CHANGE_DEADLINE_MS`] : la mise a jour n'a pas eu
 *   lieu (verification ou sauvegarde en echec : l'updater s'arrete avant de toucher a quoi que ce soit) ;
 * - aucune reponse pendant [`UNREACHABLE_AFTER_MS`] : message neutre, l'interrogation s'arrete
 *   (jamais de boucle infinie silencieuse) ; l'utilisateur peut relancer l'attente.
 */

/** Intervalle entre deux sondes. */
export const POLL_MS = 3_000;
/** Une sonde sans reponse au bout de ce delai compte comme une coupure. */
export const REQUEST_TIMEOUT_MS = 5_000;
/** Sondes en echec d'affilee qui font une coupure (une erreur isolee n'est pas un redemarrage). */
export const OUTAGE_MIN_POLLS = 2;
/**
 * Ancienne version servie apres une coupure pendant ce delai : retour arriere. Le retour arriere ne
 * redemarre les services qu'une fois fichiers et base remis : l'ancienne version revenue y reste.
 */
export const ROLLBACK_CONFIRM_MS = 30_000;
/**
 * Ancienne version sans coupure : echec apres ce delai. Couvre les bornes de telechargement de
 * l'updater (2 min de metadonnees + 10 min d'archive) et la sauvegarde de la base.
 */
export const NO_CHANGE_DEADLINE_MS = 20 * 60_000;
/**
 * Aucune reponse pendant ce delai : « le serveur ne répond pas encore ». Couvre un redemarrage
 * (60 s d'attente de l'updater + 15 s de stabilite), puis un retour arriere complet (restauration
 * de la base et nouvelle attente de 60 s).
 */
export const UNREACHABLE_AFTER_MS = 5 * 60_000;
/** Ecran de fin affiche avant le rechargement de la page (nouveau panneau embarque). */
export const RELOAD_DELAY_MS = 2_500;

/** Resultat d'une sonde : version servie, ou coupure (reseau, delai, 502/503/504, version absente). */
export type Probe = { kind: "version"; version: string } | { kind: "down" };

export type Phase =
  /** L'ancien panneau repond : telechargement et verification en cours. */
  | { kind: "waiting" }
  /** Coupure constatee : redemarrage en cours (ou ancienne version en cours de confirmation). */
  | { kind: "restarting" }
  | { kind: "done" }
  /** `rolledBack` : coupure puis ancienne version ; sinon la mise a jour n'a pas eu lieu. */
  | { kind: "failed"; current: string; rolledBack: boolean }
  | { kind: "unreachable" };

export interface WatchState {
  phase: Phase;
  /** Sondes en echec d'affilee. */
  downPolls: number;
  outageSeen: boolean;
  startedAt: number;
  /** Derniere reponse du serveur (ou debut de l'attente). */
  lastAnswerAt: number;
  /** Ancienne version servie depuis (apres une coupure). */
  oldSince: number | null;
}

export function initialWatch(now: number): WatchState {
  return { phase: { kind: "waiting" }, downPolls: 0, outageSeen: false, startedAt: now, lastAnswerAt: now, oldSince: null };
}

/** Phase terminale : plus aucune sonde. */
export function isSettled(phase: Phase): boolean {
  return phase.kind === "done" || phase.kind === "failed" || phase.kind === "unreachable";
}

/** Nouvel essai apres « le serveur ne répond pas encore » : l'attente repart de maintenant. */
export function resume(s: WatchState, now: number): WatchState {
  return { ...s, phase: { kind: s.outageSeen ? "restarting" : "waiting" }, downPolls: 0, lastAnswerAt: now };
}

/** Etat apres la sonde `probe`, faite a `now` (ms), pour une mise a jour de `from` vers `to`. */
export function step(s: WatchState, probe: Probe, now: number, from: string, to: string): WatchState {
  if (isSettled(s.phase)) return s;
  if (probe.kind === "down") {
    const downPolls = s.downPolls + 1;
    const outageSeen = s.outageSeen || downPolls >= OUTAGE_MIN_POLLS;
    const phase: Phase = now - s.lastAnswerAt >= UNREACHABLE_AFTER_MS ? { kind: "unreachable" } : outageSeen ? { kind: "restarting" } : s.phase;
    return { ...s, downPolls, outageSeen, oldSince: null, phase };
  }
  const answered = { ...s, downPolls: 0, lastAnswerAt: now };
  if (probe.version === to) return { ...answered, phase: { kind: "done" } };
  if (s.outageSeen) {
    const oldSince = s.oldSince ?? now;
    const phase: Phase = now - oldSince >= ROLLBACK_CONFIRM_MS ? { kind: "failed", current: probe.version, rolledBack: true } : { kind: "restarting" };
    return { ...answered, oldSince, phase };
  }
  if (now - s.startedAt >= NO_CHANGE_DEADLINE_MS) return { ...answered, phase: { kind: "failed", current: probe.version, rolledBack: probe.version !== from } };
  return { ...answered, phase: { kind: "waiting" } };
}
