import { useMutation, useQuery } from "@tanstack/react-query";

import { KEEP_PAGE_ON_REFETCH_ERROR } from "@/app/query-client";
import { api } from "@/lib/api/client";
import { unwrap } from "@/lib/api/errors";
import type { components } from "@/lib/api/schema";

export type Server = components["schemas"]["Server"];
export type ServerStatus = components["schemas"]["ServerStatus"];
export type CreatedJoinToken = components["schemas"]["CreatedJoinToken"];
export type JoinTokenStatus = components["schemas"]["JoinTokenStatus"];
export type JoinTokenState = components["schemas"]["JoinTokenState"];

/** Confirmation renforcée : mot de passe, plus le code du second facteur s'il y en a un. */
export type StepUp = { password: string; code?: string };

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

/** Échec d'une création de jeton : code de l'API et message affichable. */
export type Failure = { ok: false; status: number; code: string; message: string };
export type Result<T> = { ok: true; data: T } | Failure;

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
 * Création d'un jeton. Le résultat (qui contient le jeton) n'est pas gardé dans le cache des
 * mutations après la fermeture de la fenêtre (`gcTime: 0`) ; la fenêtre appelle `reset()`.
 */
export function useCreateJoinToken() {
  return useMutation({
    mutationFn: ({ name, stepUp }: { name: string; stepUp: StepUp }) => createJoinToken(name, stepUp),
    gcTime: 0,
  });
}

/** GET /api/servers/join-tokens/{id} : état, jamais le jeton. */
export async function fetchJoinTokenStatus(id: string, signal?: AbortSignal): Promise<JoinTokenStatus> {
  return unwrap(await api.GET("/api/servers/join-tokens/{id}", { params: { path: { id } }, signal, cache: "no-store" }));
}

/** États après lesquels le sondage s'arrête. */
export const isFinalJoinState = (s: JoinTokenState | undefined) => s === "ready" || s === "expired";

/** Sondage toutes les 2 s tant que le jeton n'est ni utilisé (`ready`) ni expiré. */
export function useJoinTokenStatus(id: string | undefined) {
  return useQuery({
    queryKey: joinTokenQueryKey(id ?? ""),
    queryFn: ({ signal }) => fetchJoinTokenStatus(id!, signal),
    enabled: !!id,
    refetchInterval: (query) => (isFinalJoinState(query.state.data?.status) ? false : JOIN_POLL_MS),
    refetchIntervalInBackground: true,
    gcTime: 0,
    meta: KEEP_PAGE_ON_REFETCH_ERROR,
  });
}
