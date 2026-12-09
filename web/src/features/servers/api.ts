import { useQuery } from "@tanstack/react-query";

import { KEEP_PAGE_ON_REFETCH_ERROR } from "@/app/query-client";
import { api } from "@/lib/api/client";
import { unwrap } from "@/lib/api/errors";
import type { components } from "@/lib/api/schema";
import type { Failure, Result, StepUp } from "@/features/settings/api";

export type { Failure, Result, StepUp };

export type Server = components["schemas"]["Server"];
export type ServerStatus = components["schemas"]["ServerStatus"];
export type CreatedJoinToken = components["schemas"]["CreatedJoinToken"];
export type JoinTokenStatus = components["schemas"]["JoinTokenStatus"];
export type JoinTokenState = components["schemas"]["JoinTokenState"];

export const SERVERS_QUERY_KEY = ["servers"] as const;
export const joinTokenQueryKey = (id: string) => ["servers", "join-tokens", id] as const;

/** Rafraîchissement de la liste (état en ligne lu dans le registre des agents). */
export const SERVERS_REFRESH_MS = 30_000;
/** Sondage de l'état d'un jeton de jonction (le projet n'a pas de SSE). */
export const JOIN_POLL_MS = 2_000;

export interface ServerList {
  servers: Server[];
  /** Liste coupée à 500 serveurs par l'API (`X-Truncated: true`). */
  truncated: boolean;
}

/** GET /api/servers : serveurs non révoqués, le local d'abord. */
export async function fetchServers(signal?: AbortSignal): Promise<ServerList> {
  const result = await api.GET("/api/servers", { signal });
  const servers = unwrap(result);
  return { servers, truncated: result.response.headers.get("x-truncated") === "true" };
}

export function useServers() {
  return useQuery({
    queryKey: SERVERS_QUERY_KEY,
    queryFn: ({ signal }) => fetchServers(signal),
    refetchInterval: SERVERS_REFRESH_MS,
    meta: KEEP_PAGE_ON_REFETCH_ERROR,
  });
}

/**
 * POST /api/servers/join-tokens (propriétaire, confirmation renforcée). La réponse contient le
 * jeton (dans `command` et `join`) : elle ne quitte jamais la mémoire de la fenêtre d'ajout
 * (ni stockage du navigateur, ni URL, ni journal).
 */
export async function createJoinToken(name: string, stepUp: StepUp): Promise<Result<CreatedJoinToken>> {
  let result;
  try {
    result = await api.POST("/api/servers/join-tokens", { body: { name, password: stepUp.password, ...(stepUp.code ? { code: stepUp.code } : {}) } });
  } catch {
    return { ok: false, status: 0, code: "unreachable", message: "Serveur injoignable. Réessayez." };
  }
  const { status } = result.response;
  if (result.response.ok && result.data) return { ok: true, data: result.data };
  const err = (result.error as { error?: { code?: unknown; message?: unknown } } | undefined)?.error;
  const code = typeof err?.code === "string" ? err.code : "";
  const serverMessage = typeof err?.message === "string" ? err.message : "";
  let message = "Création impossible pour le moment. Réessayez.";
  if (status === 403) message = "Accès refusé : seul le propriétaire ajoute un serveur.";
  else if (status === 429) message = "Trop de tentatives. Réessayez dans quelques minutes.";
  else if (serverMessage && [401, 409, 422].includes(status)) message = serverMessage;
  return { ok: false, status, code, message };
}

/**
 * Création d'un jeton, sans `useMutation` : ni le mot de passe (variables) ni la commande
 * (réponse) n'entrent dans le cache des mutations de react-query.
 */
export function useCreateJoinToken(): typeof createJoinToken {
  return createJoinToken;
}

/** GET /api/servers/join-tokens/{id} : état, jamais le jeton. */
export async function fetchJoinTokenStatus(id: string, signal?: AbortSignal): Promise<JoinTokenStatus> {
  return unwrap(await api.GET("/api/servers/join-tokens/{id}", { params: { path: { id } }, signal, cache: "no-store" }));
}

/** États après lesquels le sondage s'arrête. */
export const isFinalJoinState = (s: JoinTokenState | undefined) => s === "ready" || s === "expired";

/** Marge pour l'écart d'horloge avant de tenir le jeton pour expiré côté client. */
export const EXPIRY_MARGIN_MS = 5_000;
/**
 * Délai pendant lequel un jeton utilisé avant l'échéance reste `connecting` côté serveur
 * (`shared::join::ENROLL_GRACE`, 600 s) : borne dure du sondage.
 */
export const ENROLL_GRACE_MS = 600_000;

/**
 * Le jeton est-il expiré, vu du navigateur ?
 * - au-delà de l'échéance + 600 s (+ marge) : oui, quel que soit l'état ;
 * - au-delà de l'échéance (+ marge) : oui, si une réponse obtenue après l'échéance ne dit pas
 *   `connecting` (un jeton pris juste avant l'échéance n'est donc jamais déclaré expiré à tort) ;
 * - sinon : non.
 */
export function joinTokenLapsed(expiresAt: string, state: JoinTokenState | undefined, updatedAt: number, now: number): boolean {
  const deadline = Date.parse(expiresAt);
  if (now >= deadline + ENROLL_GRACE_MS + EXPIRY_MARGIN_MS) return true;
  return now >= deadline + EXPIRY_MARGIN_MS && state !== "connecting" && updatedAt >= deadline;
}

/**
 * Sondage toutes les 2 s tant que le jeton n'est ni utilisé (`ready`) ni expiré. Il part de l'état
 * connu à la création (`pending`, données de date 0 : sondé tout de suite) : une erreur, même à la
 * première requête, garde la page et la fenêtre (méta `KEEP_PAGE_ON_REFETCH_ERROR`) au lieu de
 * l'écran d'erreur plein page. Après l'échéance, il continue tant que le serveur dit `connecting`
 * (au plus 600 s), et s'arrête dès qu'une réponse postérieure à l'échéance dit autre chose.
 */
export function useJoinTokenStatus(token: { id: string; expires_at: string } | undefined) {
  return useQuery({
    queryKey: joinTokenQueryKey(token?.id ?? ""),
    queryFn: ({ signal }) => fetchJoinTokenStatus(token!.id, signal),
    enabled: !!token,
    initialData: token ? { status: "pending" as const, expires_at: token.expires_at, server_id: null } : undefined,
    initialDataUpdatedAt: 0,
    refetchInterval: (query) => {
      const s = query.state.data?.status;
      if (!token || isFinalJoinState(s) || joinTokenLapsed(token.expires_at, s, query.state.dataUpdatedAt, Date.now())) return false;
      return JOIN_POLL_MS;
    },
    refetchIntervalInBackground: true,
    gcTime: 0,
    meta: KEEP_PAGE_ON_REFETCH_ERROR,
  });
}
