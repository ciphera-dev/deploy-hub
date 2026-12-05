import { useCallback, useEffect, useRef, useState } from "react";

import { probeUpdate } from "../api";
import { page } from "./reload";
import { initialWatch, isSettled, POLL_MS, RELOAD_DELAY_MS, REQUEST_TIMEOUT_MS, resume, step, type Phase, type Step, type WatchState } from "./watch";

/**
 * Interroge `GET /api/health` et `GET /api/system/update-status` toutes les [`POLL_MS`] apres une
 * demande acceptee (ou reprise : `initialStep`, `startedAt` = heure de la demande en ms), jusqu'a une phase terminale ; `done` :
 * rechargement de la page apres [`RELOAD_DELAY_MS`]. `retry` relance l'attente apres « le serveur
 * ne répond pas encore ». Demonte : plus aucune sonde.
 */
export function useUpdateWatch(from: string, to: string, initialStep: Step | null = null, startedAt?: number): { phase: Phase; retry: () => void } {
  // Debut de l'attente : la demande si elle est connue (reprise), sinon le premier affichage
  // (initialisation paresseuse, une seule fois).
  const [start] = useState(() => {
    const now = Date.now();
    return initialWatch(now, initialStep, startedAt ?? now);
  });
  const state = useRef<WatchState>(start);
  const [phase, setPhase] = useState<Phase>(start.phase);
  const [round, setRound] = useState(0);

  useEffect(() => {
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const poll = async () => {
      const probe = await probeUpdate(REQUEST_TIMEOUT_MS);
      if (stopped) return;
      state.current = step(state.current, probe, Date.now(), from, to);
      setPhase(state.current.phase);
      if (state.current.phase.kind === "done") timer = setTimeout(() => page.reload(), RELOAD_DELAY_MS);
      else if (!isSettled(state.current.phase)) timer = setTimeout(() => void poll(), POLL_MS);
    };
    if (!isSettled(state.current.phase)) timer = setTimeout(() => void poll(), POLL_MS);
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, [from, to, round]);

  const retry = useCallback(() => {
    if (state.current.phase.kind !== "unreachable") return;
    state.current = resume(state.current, Date.now());
    setPhase(state.current.phase);
    setRound((r) => r + 1);
  }, []);

  return { phase, retry };
}
