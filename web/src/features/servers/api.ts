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
export type ServerOperation = components["schemas"]["ServerOperation"];
export type ServerOpKind = components["schemas"]["ServerOpKind"];
export type ServerOpStatus = components["schemas"]["ServerOpStatus"];
export type SshKey = components["schemas"]["SshKey"];
export type DeletedSshKey = components["schemas"]["DeletedSshKey"];
export type CreatedServerOp = components["schemas"]["CreatedServerOp"];
export type ServerEnvironment = components["schemas"]["ServerEnvironment"];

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

// --- Un serveur, ses actions et les clés SSH (tâche 16) ---------------------------------------

export const serverQueryKey = (id: string) => ["servers", "one", id] as const;
export const serverOpsQueryKey = (id: string) => ["servers", "ops", id] as const;
export const SSH_KEYS_QUERY_KEY = ["ssh-keys"] as const;

/** Sondage de l'historique tant qu'une action est en cours (issue rapportée par l'agent). */
export const OPS_POLL_MS = 3_000;

/** GET /api/servers/{id} : un serveur, révoqué compris. */
export async function fetchServer(id: string, signal?: AbortSignal): Promise<Server> {
  return unwrap(await api.GET("/api/servers/{id}", { params: { path: { id } }, signal }));
}

export function useServer(id: string) {
  return useQuery({
    queryKey: serverQueryKey(id),
    queryFn: ({ signal }) => fetchServer(id, signal),
    refetchInterval: SERVERS_REFRESH_MS,
    meta: KEEP_PAGE_ON_REFETCH_ERROR,
  });
}

/**
 * GET /api/servers/{id}/ops : 50 dernières actions. La liste ne porte jamais le mot de passe root
 * (lu une seule fois par `fetchServerOp`, hors de react-query).
 */
export async function fetchServerOps(id: string, signal?: AbortSignal): Promise<ServerOperation[]> {
  return unwrap(await api.GET("/api/servers/{id}/ops", { params: { path: { id } }, signal }));
}

export const isRunning = (op: Pick<ServerOperation, "status">) => op.status === "sent";

export function useServerOps(id: string) {
  return useQuery({
    queryKey: serverOpsQueryKey(id),
    queryFn: ({ signal }) => fetchServerOps(id, signal),
    refetchInterval: (q) => (q.state.data?.some(isRunning) ? OPS_POLL_MS : SERVERS_REFRESH_MS),
    meta: KEEP_PAGE_ON_REFETCH_ERROR,
  });
}

const UNREACHABLE: Failure = { ok: false, status: 0, code: "unreachable", message: "Serveur injoignable. Réessayez." };

interface Raw<T> {
  data?: T;
  error?: unknown;
  response: Response;
}

/** Réponse d'openapi-fetch en succès ou en message (le message du serveur pour 401/404/409/422). */
async function settle<T>(request: () => Promise<Raw<T>>, okWithoutBody?: T): Promise<Result<T>> {
  let result: Raw<T>;
  try {
    result = await request();
  } catch {
    return UNREACHABLE;
  }
  const { status } = result.response;
  if (result.response.ok) return { ok: true, data: (result.data ?? okWithoutBody) as T };
  const err = (result.error as { error?: { code?: unknown; message?: unknown } } | undefined)?.error;
  const code = typeof err?.code === "string" ? err.code : "";
  const serverMessage = typeof err?.message === "string" ? err.message : "";
  let message = "Action impossible pour le moment. Réessayez.";
  if (status === 403) message = "Accès refusé : votre rôle ne permet pas cette action.";
  else if (status === 429) message = "Trop de tentatives. Réessayez dans quelques minutes.";
  else if (serverMessage && [400, 401, 404, 409, 422].includes(status)) message = serverMessage;
  return { ok: false, status, code, message };
}

/** Confirmation renforcée : le code n'est envoyé que s'il est demandé. */
const confirmation = (stepUp: StepUp) => ({ password: stepUp.password, ...(stepUp.code ? { code: stepUp.code } : {}) });

/**
 * POST /api/servers/{id}/ops. Appel direct, sans `useMutation` : le mot de passe (variables) ne
 * reste dans aucun cache de react-query.
 */
export function startServerOp(id: string, kind: Exclude<ServerOpKind, "ssh_keys">, stepUp: StepUp, version?: string): Promise<Result<CreatedServerOp>> {
  return settle(() => api.POST("/api/servers/{id}/ops", { params: { path: { id } }, body: { kind, ...(version ? { version } : {}), ...confirmation(stepUp) } }));
}

/**
 * GET /api/servers/{id}/ops/{opId} (`no-store`). Pour le mot de passe root : rendu une seule fois
 * au demandeur ; appelé directement, jamais par `useQuery` (ni cache, ni relecture).
 */
export async function fetchServerOp(id: string, opId: string, signal?: AbortSignal): Promise<ServerOperation> {
  return unwrap(await api.GET("/api/servers/{id}/ops/{opId}", { params: { path: { id, opId } }, signal, cache: "no-store" }));
}

/** PATCH /api/servers/{id} : drainage (admin). */
export function setDraining(id: string, draining: boolean): Promise<Result<Server>> {
  return settle(() => api.PATCH("/api/servers/{id}", { params: { path: { id } }, body: { draining } }));
}

/** Messages des refus des IP publiques (PATCH /api/servers/{id}). */
export const IP_NOT_PUBLIC =
  "Cette adresse n'est pas une adresse publique. Une IP publique est l'adresse que vos enregistrements DNS visent : une adresse privée (10.x, 172.16–31.x, 192.168.x), partagée par l'opérateur (CGNAT, 100.64.x), de boucle locale ou de lien local n'est pas joignable depuis Internet.";
/**
 * Droits du compte sur les serveurs, recopiés de l'API (seule fonction de droits du panneau pour
 * les serveurs ; jamais plus large que l'API) :
 * - `administer` : droit « Servers » administrateur (`crates/control-plane/src/authz/matrix.rs`,
 *   colonne srv : propriétaire, administrateur, ops) : drainage et IP publiques (`PATCH
 *   /api/servers/{id}`), redémarrage, mises à jour et renouvellement du certificat (`POST
 *   /api/servers/{id}/ops`), ajout et suppression des clés SSH de l'instance (`/api/ssh-keys`) ;
 * - `owner` : propriétaire seulement (`owner_only` ou contrôle du rôle dans la route) : ajout d'un
 *   serveur (jetons de jonction), révocation, mot de passe root, dépôt des clés SSH sur un serveur.
 * Affichage seulement : le serveur refait le contrôle et fait foi.
 */
export type ServerRights = { administer: boolean; owner: boolean };

export function serverRights(role: string | null | undefined): ServerRights {
  return { administer: role === "owner" || role === "admin" || role === "ops", owner: role === "owner" };
}

export const LOCAL_SERVER_IPS = "Le serveur local prend ses IP publiques dans la configuration du panneau : elles ne se changent pas ici.";

/**
 * PATCH /api/servers/{id} `{ public_ipv4, public_ipv6 }` (administrateur, serveur distant,
 * confirmation renforcée) : `null` efface une adresse. Un changement recrée le domaine généré de
 * ses environnements. Appel direct, sans `useMutation` : le mot de passe ne reste dans aucun cache.
 */
export async function setPublicIps(id: string, ips: { public_ipv4: string | null; public_ipv6: string | null }, stepUp: StepUp): Promise<Result<Server>> {
  const result = await settle(() => api.PATCH("/api/servers/{id}", { params: { path: { id } }, body: { ...ips, ...confirmation(stepUp) } }));
  if (result.ok) return result;
  if (result.code === "ip_not_public") return { ...result, message: IP_NOT_PUBLIC };
  if (result.code === "local_server") return { ...result, message: LOCAL_SERVER_IPS };
  if (result.status === 422 && result.code !== "password_required") return { ...result, message: `${result.message} Saisissez une adresse IPv4 (203.0.113.7) ou IPv6 (2001:db8::7), ou laissez le champ vide.` };
  return result;
}

export const serverEnvironmentsQueryKey = (id: string) => ["servers", "environments", id] as const;

/** GET /api/servers/{id}/environments : environnements placés sur ce serveur ou en partance. */
export async function fetchServerEnvironments(id: string, signal?: AbortSignal): Promise<ServerEnvironment[]> {
  return unwrap(await api.GET("/api/servers/{id}/environments", { params: { path: { id } }, signal }));
}

export function useServerEnvironments(serverId: string) {
  return useQuery({
    queryKey: serverEnvironmentsQueryKey(serverId),
    queryFn: ({ signal }) => fetchServerEnvironments(serverId, signal),
    refetchInterval: SERVERS_REFRESH_MS,
    meta: KEEP_PAGE_ON_REFETCH_ERROR,
  });
}

/** Message du refus de révocation : les environnements à déplacer, nommés `projet / environnement`. */
export function hostedEnvironmentsMessage(list: ServerEnvironment[]): string {
  const names = list.map((e) => `${e.project} / ${e.environment}`).join(", ");
  return `Ce serveur héberge encore des environnements : ${names}. Déplacez-les ou supprimez-les avant de révoquer ce serveur.`;
}

/** DELETE /api/servers/{id} : révocation (propriétaire, confirmation renforcée). */
export function revokeServer(id: string, stepUp: StepUp): Promise<Result<null>> {
  return settle(() => api.DELETE("/api/servers/{id}", { params: { path: { id } }, body: confirmation(stepUp) }), null);
}

/** GET /api/ssh-keys : clés publiques de l'instance et serveurs qui les portent. */
export async function fetchSshKeys(signal?: AbortSignal): Promise<SshKey[]> {
  return unwrap(await api.GET("/api/ssh-keys", { signal }));
}

export function useSshKeys(enabled = true) {
  return useQuery({ queryKey: SSH_KEYS_QUERY_KEY, queryFn: ({ signal }) => fetchSshKeys(signal), enabled, meta: KEEP_PAGE_ON_REFETCH_ERROR });
}

/** POST /api/ssh-keys : clé **publique** seulement (admin). */
export function addSshKey(name: string, publicKey: string): Promise<Result<SshKey>> {
  return settle(() => api.POST("/api/ssh-keys", { body: { name, public_key: publicKey } }));
}

/** DELETE /api/ssh-keys/{id} (admin, confirmation renforcée) : rend les serveurs à resynchroniser. */
export function deleteSshKey(id: string, stepUp: StepUp): Promise<Result<DeletedSshKey>> {
  return settle(() => api.DELETE("/api/ssh-keys/{id}", { params: { path: { id } }, body: confirmation(stepUp) }));
}

/** PUT /api/servers/{id}/ssh-keys (propriétaire, confirmation renforcée) : liste complète des clés. */
export function assignSshKeys(id: string, keyIds: string[], stepUp: StepUp): Promise<Result<CreatedServerOp>> {
  return settle(() => api.PUT("/api/servers/{id}/ssh-keys", { params: { path: { id } }, body: { key_ids: keyIds, ...confirmation(stepUp) } }));
}
