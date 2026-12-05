/**
 * Suivi d'une mise a jour demandee depuis le panneau (`POST /api/system/update`, 202).
 *
 * L'updater (`crates/cli/src/updater.rs`, root) ecrit chaque etape dans `update-status.json`, que le
 * plan de controle rend dans `GET /api/system/update-status` (`update_status`) une fois rapproche de
 * la demande. Le panneau s'y fie d'abord :
 * - `done` : termine (seul cas de succes) ;
 * - `rolled_back` (meme apres une nouvelle version servie un moment) ou `refused` : echec, avec la
 *   cause donnee par l'updater ;
 * - `failed` : le retour arriere n'a pas abouti, intervention necessaire ; le panneau montre la
 *   version qui repond et ce qu'il faut verifier, sans pretendre a un retour arriere ;
 * - autre etape : attente, etape affichee.
 *
 * Sans avancement (updater anterieur, fichier absent ou ignore), repli sur la version que sert
 * `GET /api/health` :
 * - version demandee servie sans interruption pendant [`NEW_VERSION_CONFIRM_MS`] : termine (l'updater
 *   a eu le temps de constater la stabilite, ou de revenir en arriere) ;
 * - coupure constatee (au moins [`OUTAGE_MIN_POLLS`] sondes en echec d'affilee), puis ancienne
 *   version stable pendant [`ROLLBACK_CONFIRM_MS`] : retour arriere ;
 * - ancienne version sans coupure apres [`NO_CHANGE_DEADLINE_MS`] (duree maximale de l'updater,
 *   plus une marge), compte depuis la demande (meme apres un rechargement de la page) : la mise a
 *   jour n'a pas eu lieu ; jamais avant.
 *
 * Dans tous les cas, aucune reponse pendant [`UNREACHABLE_AFTER_MS`] : message neutre, l'interrogation
 * s'arrete (jamais de boucle infinie silencieuse) ; l'utilisateur peut relancer l'attente.
 */

/** Intervalle entre deux sondes. */
export const POLL_MS = 3_000;
/** Une sonde sans reponse au bout de ce delai compte comme une coupure. */
export const REQUEST_TIMEOUT_MS = 5_000;
/** Sondes en echec d'affilee qui font une coupure (une erreur isolee n'est pas un redemarrage). */
export const OUTAGE_MIN_POLLS = 2;
/** Repli : ancienne version servie apres une coupure pendant ce delai : retour arriere. */
export const ROLLBACK_CONFIRM_MS = 30_000;
/**
 * Repli : nouvelle version servie sans interruption pendant ce delai avant de conclure au succes.
 * Couvre l'attente de `/api/health` par l'updater (60 s) et la fenetre de stabilite (15 s).
 */
export const NEW_VERSION_CONFIRM_MS = 90_000;
/**
 * Repli : ancienne version sans coupure, echec apres ce delai. L'updater tourne 30 min au plus
 * (`TimeoutStartSec=30min` de `ciphera-updater.service`) : avant, rien ne permet de conclure.
 */
export const NO_CHANGE_DEADLINE_MS = 35 * 60_000;
/**
 * Aucune reponse pendant ce delai : « le serveur ne répond pas encore ». Couvre un redemarrage
 * (60 s d'attente de l'updater + 15 s de stabilite), puis un retour arriere complet (restauration
 * de la base et nouvelle attente de 60 s).
 */
export const UNREACHABLE_AFTER_MS = 5 * 60_000;
/** Ecran de fin affiche avant le rechargement de la page (nouveau panneau embarque). */
export const RELOAD_DELAY_MS = 2_500;

/** Etape ecrite par l'updater (`UpdateStep` de l'API). */
export type Step = "requested" | "downloading" | "verifying" | "backing_up" | "installing" | "restarting" | "stabilizing" | "done" | "rolled_back" | "refused" | "failed";

/** Avancement rendu par l'API (`UpdateProgress`). */
export interface Progress {
  version: string;
  from: string;
  /** Heure de la demande (secondes Unix), qui rapproche l'avancement de la demande. */
  requested_at: number;
  state: Step;
  at: number;
  detail?: string | null;
}

/** Etape finale : l'updater a fini. */
export function isFinalStep(step: Step): boolean {
  return step === "done" || step === "rolled_back" || step === "refused" || step === "failed";
}

/**
 * Resultat d'une sonde : version servie et avancement (absent : fichier absent, ignore ou requete en
 * echec), ou coupure (reseau, delai, 502/503/504, version absente).
 */
export type Probe = { kind: "version"; version: string; progress: Progress | null } | { kind: "down" };

export type Phase =
  /** Mise a jour en cours ; `step` : derniere etape connue (absente : pas d'avancement lu). */
  | { kind: "waiting"; step: Step | null }
  /** Repli sans avancement : coupure constatee, redemarrage (ou ancienne version a confirmer). */
  | { kind: "restarting" }
  | { kind: "done" }
  /** `rolledBack` : version precedente remise ; sinon rien n'a ete modifie. `detail` : cause de l'updater. */
  | { kind: "failed"; current: string; rolledBack: boolean; detail: string | null }
  /** Retour arriere incomplet : intervention necessaire. `serving` : version qui repond. */
  | { kind: "intervention"; serving: string; detail: string | null }
  | { kind: "unreachable" };

export interface WatchState {
  phase: Phase;
  /** Derniere etape non finale lue. */
  step: Step | null;
  /** Sondes en echec d'affilee. */
  downPolls: number;
  outageSeen: boolean;
  /** Debut de l'attente : la demande (ms), meme quand l'attente est reprise apres un rechargement. */
  startedAt: number;
  /** Derniere reponse du serveur (ou debut de l'attente). */
  lastAnswerAt: number;
  /** Repli : ancienne version servie depuis (apres une coupure). */
  oldSince: number | null;
  /** Repli : nouvelle version servie depuis. */
  newSince: number | null;
}

/** `startedAt` : heure de la demande (ms) ; par defaut `now` (attente lancee depuis cette page). */
export function initialWatch(now: number, step: Step | null = null, startedAt: number = now): WatchState {
  const known = step && !isFinalStep(step) ? step : null;
  return { phase: { kind: "waiting", step: known }, step: known, downPolls: 0, outageSeen: false, startedAt: Math.min(startedAt, now), lastAnswerAt: now, oldSince: null, newSince: null };
}

/** Phase terminale : plus aucune sonde. */
export function isSettled(phase: Phase): boolean {
  return phase.kind === "done" || phase.kind === "failed" || phase.kind === "intervention" || phase.kind === "unreachable";
}

/** Attente sans conclusion : etape connue, sinon redemarrage (coupure vue) ou attente simple. */
function pending(s: WatchState): Phase {
  if (s.step) return { kind: "waiting", step: s.step };
  return s.outageSeen ? { kind: "restarting" } : { kind: "waiting", step: null };
}

/** Nouvel essai apres « le serveur ne répond pas encore » : l'attente repart de maintenant. */
export function resume(s: WatchState, now: number): WatchState {
  return { ...s, phase: pending(s), downPolls: 0, lastAnswerAt: now };
}

/** Etat apres la sonde `probe`, faite a `now` (ms), pour une mise a jour de `from` vers `to`. */
export function step(s: WatchState, probe: Probe, now: number, from: string, to: string): WatchState {
  if (isSettled(s.phase)) return s;
  if (probe.kind === "down") {
    const downPolls = s.downPolls + 1;
    const next = { ...s, downPolls, outageSeen: s.outageSeen || downPolls >= OUTAGE_MIN_POLLS, oldSince: null, newSince: null };
    return { ...next, phase: now - s.lastAnswerAt >= UNREACHABLE_AFTER_MS ? { kind: "unreachable" } : pending(next) };
  }
  const answered: WatchState = { ...s, downPolls: 0, lastAnswerAt: now };
  // Avancement de l'updater pour cette demande : il fait foi.
  const p = probe.progress && probe.progress.version === to ? probe.progress : null;
  if (p) {
    const detail = p.detail?.trim() ? p.detail : null;
    if (p.state === "done") return { ...answered, phase: { kind: "done" } };
    if (p.state === "rolled_back") return { ...answered, phase: { kind: "failed", current: p.from, rolledBack: true, detail } };
    if (p.state === "failed") return { ...answered, phase: { kind: "intervention", serving: probe.version, detail } };
    if (p.state === "refused") return { ...answered, phase: { kind: "failed", current: p.from, rolledBack: false, detail } };
    return { ...answered, step: p.state, oldSince: null, newSince: null, phase: { kind: "waiting", step: p.state } };
  }
  // Repli sur la version servie.
  if (probe.version === to) {
    const newSince = s.newSince ?? now;
    const next = { ...answered, newSince, oldSince: null };
    return { ...next, phase: now - newSince >= NEW_VERSION_CONFIRM_MS ? { kind: "done" } : pending(next) };
  }
  const old = { ...answered, newSince: null };
  if (s.outageSeen) {
    const oldSince = s.oldSince ?? now;
    const next = { ...old, oldSince };
    return { ...next, phase: now - oldSince >= ROLLBACK_CONFIRM_MS ? { kind: "failed", current: probe.version, rolledBack: true, detail: null } : pending(next) };
  }
  if (now - s.startedAt >= NO_CHANGE_DEADLINE_MS) return { ...old, phase: { kind: "failed", current: probe.version, rolledBack: probe.version !== from, detail: null } };
  return { ...old, phase: pending(old) };
}
