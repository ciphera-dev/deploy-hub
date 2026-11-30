import { useEffect, useState } from "react";

import { probeSession } from "@/features/logs/useLogStream";
import { openJsonSocket, wsUrl, type SocketStatus } from "@/lib/ws";

import type { LiveMetrics } from "./api";

export interface LiveState {
  /** État du flux ; « idle » sans serveur. */
  status: SocketStatus | "idle";
  /** Dernière mesure reçue de ce serveur. */
  last: LiveMetrics | null;
}

/**
 * Mesures en direct d'un serveur : GET /api/ws/metrics (même mécanisme que les journaux en direct :
 * reconnexion avec délai croissant, sonde de session après des échecs, arrêt sur un accès refusé).
 * Un changement de serveur repart de zéro.
 */
export function useLiveMetrics(server: string | undefined): LiveState {
  const [state, setState] = useState<{ server: string | undefined } & LiveState>({ server, status: server ? "connecting" : "idle", last: null });

  useEffect(() => {
    if (!server) return;
    // L'état d'un autre serveur est ignoré au rendu (ci-dessous) et remplacé au premier évènement.
    const mine = (s: { server: string | undefined } & LiveState) => (s.server === server ? s : { server, status: "connecting" as const, last: null });
    return openJsonSocket<LiveMetrics>(wsUrl("/api/ws/metrics", { server }), {
      onMessage: (message) => {
        if (message.server_id !== server) return;
        setState((s) => ({ ...mine(s), last: message }));
      },
      onStatus: (status) => setState((s) => ({ ...mine(s), status })),
      onUnreachable: probeSession,
    });
  }, [server]);

  if (state.server !== server) return { status: server ? "connecting" : "idle", last: null };
  return { status: state.status, last: state.last };
}
