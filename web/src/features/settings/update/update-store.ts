import { useSyncExternalStore } from "react";

import type { Step } from "./watch";

/** Mise a jour suivie par le panneau (ecran d'attente au-dessus du shell). */
export interface RunningUpdate {
  /** Version installee au moment de la demande. */
  from: string;
  /** Version demandee. */
  to: string;
  /** Avertissement a afficher pendant l'attente. */
  notice: string;
  /** Etape deja connue (reprise apres un rechargement). */
  step?: Step | null;
  /** Heure de la demande (ms), connue a la reprise : le delai de repli en part. */
  startedAt?: number;
}

/** Version au format `vX.Y.Z` (donnee recue d'un autre onglet : verifiee avant usage). */
const VERSION = /^v\d{1,9}\.\d{1,9}\.\d{1,9}$/;
const CHANNEL = "ciphera-update";
const MAX_NOTICE = 1_000;

let current: RunningUpdate | null = null;
const listeners = new Set<() => void>();

function emit() {
  for (const l of listeners) l();
}

function openChannel(): BroadcastChannel | null {
  try {
    return typeof BroadcastChannel === "undefined" ? null : new BroadcastChannel(CHANNEL);
  } catch {
    return null;
  }
}

/**
 * Etat partage de l'attente : pose par la confirmation (202), par la reprise apres un rechargement
 * (`update_status` non final) ou par un autre onglet (BroadcastChannel). Tant qu'il est pose, le
 * shell est inerte et les erreurs plein ecran sont suspendues.
 */
export const runningUpdate = {
  get: (): RunningUpdate | null => current,
  start(run: RunningUpdate, { broadcast = true }: { broadcast?: boolean } = {}) {
    if (current?.to === run.to) return;
    current = run;
    emit();
    if (!broadcast) return;
    const channel = openChannel();
    channel?.postMessage(run);
    channel?.close();
  },
  stop() {
    if (!current) return;
    current = null;
    emit();
  },
  subscribe(listener: () => void): () => void {
    listeners.add(listener);
    return () => listeners.delete(listener);
  },
};

/** Message d'un autre onglet, verifie : versions `vX.Y.Z`, avertissement borne. */
export function parseRunning(data: unknown): RunningUpdate | null {
  if (typeof data !== "object" || data === null) return null;
  const { from, to, notice, startedAt } = data as Record<string, unknown>;
  if (typeof from !== "string" || typeof to !== "string" || typeof notice !== "string") return null;
  if (!VERSION.test(from) || !VERSION.test(to) || notice.length > MAX_NOTICE) return null;
  if (startedAt !== undefined && (typeof startedAt !== "number" || !Number.isFinite(startedAt) || startedAt < 0)) return null;
  return startedAt === undefined ? { from, to, notice } : { from, to, notice, startedAt };
}

/** Suit les mises a jour lancees dans un autre onglet du meme panneau ; renvoie l'arret de l'ecoute. */
export function listenOtherTabs(): () => void {
  const channel = openChannel();
  if (!channel) return () => undefined;
  channel.onmessage = (e: MessageEvent) => {
    const run = parseRunning(e.data);
    if (run) runningUpdate.start(run, { broadcast: false });
  };
  return () => channel.close();
}

export function useRunningUpdate(): RunningUpdate | null {
  return useSyncExternalStore(runningUpdate.subscribe, runningUpdate.get, runningUpdate.get);
}
