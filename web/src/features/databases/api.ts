import { useMutation, useQuery, useQueryClient, type UseMutationResult, type UseQueryResult } from "@tanstack/react-query";

import { KEEP_PAGE_ON_REFETCH_ERROR } from "@/app/query-client";
import type { Failure, Result, StepUp } from "@/features/settings/api";
import { SERVERS_QUERY_KEY } from "@/features/servers/api";
import { api } from "@/lib/api/client";
import { ApiError, errorCode, unwrap } from "@/lib/api/errors";
import type { components } from "@/lib/api/schema";

export type { Failure, Result, StepUp };

export type DatabaseView = components["schemas"]["DatabaseView"];
export type EngineView = components["schemas"]["EngineView"];
export type DatabaseCredentials = components["schemas"]["DatabaseCredentials"];
export type NewDatabaseBody = components["schemas"]["NewDatabaseBody"];
export type LinkBody = components["schemas"]["LinkBody"];
export type RevealBody = StepUp;

export const databasesQueryKey = ["databases"] as const;
export const enginesQueryKey = ["databases", "engines"] as const;

/** Sondage tant qu'une base se crée ou qu'une opération attend l'agent (plan, tâche 16). */
export const DATABASES_POLL_MS = 10_000;
/** Rafraîchissement ordinaire : les connexions sont mesurées chaque minute par l'agent. */
export const DATABASES_REFRESH_MS = 60_000;
/** Durée de vie d'un mot de passe révélé dans la mémoire du composant. */
export const REVEAL_MS = 60_000;

/** Tailles proposées (D5) : on ne peut qu'augmenter. */
export const STORAGE_SIZES = [10, 20, 50, 100, 200] as const;
/** Réplicas en lecture au plus (D8). */
export const MAX_REPLICAS = 3;
/** 1 Go = 10^9 octets, comme l'API. */
export const GB = 1_000_000_000;

/** Schéma de l'URL par moteur (`shared::databases::Engine::scheme`). */
export const SCHEMES: Record<string, string> = { postgresql: "postgres", mysql: "mysql", mariadb: "mysql", mongodb: "mongodb", redis: "redis" };
/** Nom affiché d'un moteur, quand le catalogue n'est pas encore lu. */
export const ENGINE_LABELS: Record<string, string> = { postgresql: "PostgreSQL", mysql: "MySQL", mariadb: "MariaDB", mongodb: "MongoDB", redis: "Redis" };
export const ENGINE_ORDER = ["postgresql", "mysql", "mariadb", "mongodb", "redis"] as const;
export const defaultVariable = (engine: string) => (engine === "redis" ? "REDIS_URL" : "DATABASE_URL");

/** Une base se crée ou une opération (rotation, redémarrage) attend l'accusé de l'agent. */
export const isBusy = (d: Pick<DatabaseView, "state" | "pending_op">) => d.state === "creating" || !!d.pending_op;

/**
 * « Relancer » s'affiche quand une opération attend l'agent depuis ce délai, compté depuis sa
 * demande (pas depuis son dernier envoi : le bouton ne disparaît pas à chaque renvoi). Le serveur
 * la renvoie déjà seul, après 1, 2, 5, 10 puis 30 min, et la clôt en échec après 24 h ; il refuse
 * une relance moins de 30 s après un envoi (`retry_too_soon`).
 */
export const RETRY_AFTER_MS = 3 * 60_000;

/** Opération demandée il y a au moins `RETRY_AFTER_MS` (dates RFC 3339 de l'API). */
export function canRetry(d: Pick<DatabaseView, "pending_op" | "pending_op_since">, now = Date.now()): boolean {
  if (!d.pending_op) return false;
  const since = Date.parse(d.pending_op_since ?? "");
  return Number.isFinite(since) && now - since >= RETRY_AFTER_MS;
}

/** GET /api/databases (lecture : tous les rôles). */
export async function fetchDatabases(signal?: AbortSignal): Promise<DatabaseView[]> {
  return unwrap(await api.GET("/api/databases", { signal }));
}

export function useDatabases(enabled = true): UseQueryResult<DatabaseView[]> {
  return useQuery({
    queryKey: databasesQueryKey,
    enabled,
    queryFn: ({ signal }) => fetchDatabases(signal),
    refetchInterval: (q) => (q.state.data?.some(isBusy) ? DATABASES_POLL_MS : DATABASES_REFRESH_MS),
    meta: KEEP_PAGE_ON_REFETCH_ERROR,
  });
}

/**
 * GET /api/databases/engines : catalogue des moteurs et versions (fixe pour une version de
 * Ciphera). `enabled` : lu seulement quand il sert (assistant « Nouveau projet » avec une base attendue).
 */
export function useEngines(enabled = true): UseQueryResult<EngineView[]> {
  return useQuery({
    queryKey: enginesQueryKey,
    queryFn: async ({ signal }) => unwrap(await api.GET("/api/databases/engines", { signal })),
    staleTime: Infinity,
    enabled,
  });
}

// --- Droits ------------------------------------------------------------------------------------

/**
 * Droits du compte sur les bases, recopiés de la matrice de l'API (`authz/matrix.rs`, colonne
 * `db`, D1) ; affichage seulement, le serveur refait chaque contrôle :
 * - `write` (propriétaire, administrateur, développeur, ops) : créer, stockage, redémarrer,
 *   mise à jour, réplicas, rotation, révéler ;
 * - `admin` (propriétaire, administrateur) : supprimer ;
 * - `link` : `write` et `Variables` en écriture (ops ne l'a pas : 403 `link_forbidden`).
 */
export type DatabaseRights = { write: boolean; admin: boolean; link: boolean };

export function databaseRights(role: string | null | undefined): DatabaseRights {
  const admin = role === "owner" || role === "admin";
  const write = admin || role === "developer" || role === "ops";
  return { write, admin, link: admin || role === "developer" };
}

// --- Noms ---------------------------------------------------------------------------------------

/** Noms réservés des moteurs (D17), refusés aussi par l'API (`valid_name`). */
export const RESERVED_NAMES = ["postgres", "public", "none", "template0", "template1", "admin", "local", "config", "mysql", "sys", "root", "default", "information-schema", "performance-schema"];

/** Raison du refus d'un nom, `null` s'il est accepté (même règle que l'API). */
export function nameProblem(name: string, taken: (n: string) => boolean): string | null {
  if (!name) return null;
  if (name.startsWith("ciphera") || name.startsWith("pg-")) return "Les noms qui commencent par « ciphera » ou « pg- » sont réservés.";
  if (RESERVED_NAMES.includes(name)) return `« ${name} » est un nom réservé par les moteurs de bases de données.`;
  if (!/^[a-z][a-z0-9-]{1,30}$/.test(name) || name.endsWith("-") || name.includes("--")) return "Nom invalide : 2 à 31 caractères, minuscules, chiffres et tirets, en commençant par une lettre, sans tiret final ni double tiret.";
  if (/.-r[0-9]+$/.test(name)) return "Les noms qui finissent par « -r » suivi de chiffres sont réservés aux réplicas (par exemple « shop-r1 », l'adresse du premier réplica de « shop »).";
  if (taken(name)) return "Une base porte déjà ce nom.";
  return null;
}

// --- Refus ------------------------------------------------------------------------------------

/** Refus d'une action : statut, code stable et message du serveur (jamais le corps entier). */
export class DatabaseRefusal extends ApiError {
  readonly code: string | undefined;
  readonly reason: string;
  constructor(status: number, reason: string, code?: string, path = "/api/databases") {
    super(status, path);
    this.code = code;
    this.reason = reason;
  }
}

const UNREACHABLE = "Serveur injoignable. Réessayez.";

/** Messages des codes que le panneau explique mieux que le serveur. */
const MESSAGES: Record<string, string> = {
  op_pending: "Une opération est en cours sur cette base : attendez qu'elle se termine.",
  link_forbidden: "Relier ou délier une base demande aussi le droit d'écrire les variables du projet.",
  agent_outdated: "L'agent de ce serveur est trop ancien pour les bases managées : mettez-le à jour.",
  server_draining: "Ce serveur est en drainage : il ne reçoit plus de nouvelle base.",
  storage_shrink: "Le stockage ne peut qu'augmenter.",
  retry_too_soon: "L'opération vient d'être renvoyée : attendez 30 secondes avant de relancer.",
  agent_offline: "L'agent de ce serveur est hors ligne : l'opération repartira à sa reconnexion.",
  op_abandoned: "L'opération ne pouvait pas être renvoyée et elle est close en échec : lancez une nouvelle rotation ou un nouveau redémarrage.",
  no_pending_op: "Aucune opération n'attend plus l'agent sur cette base.",
};

function reasonOf(status: number, error: unknown): [string, string | undefined] {
  const code = errorCode(error);
  const message = (error as { error?: { message?: unknown } } | undefined)?.error?.message;
  if (code && MESSAGES[code]) return [MESSAGES[code], code];
  if (status === 403) return ["Accès refusé : votre rôle ne permet pas cette action.", code];
  if (status === 429) return ["Trop de tentatives. Réessayez dans quelques minutes.", code];
  if ([400, 401, 404, 409, 422].includes(status) && typeof message === "string") return [message, code];
  return ["Action impossible pour le moment. Réessayez.", code];
}

interface Raw<T> {
  data?: T;
  error?: unknown;
  response: Response;
}

/** Réponse d'openapi-fetch en valeur, ou en `DatabaseRefusal` (pour react-query). */
async function orThrow<T>(request: () => Promise<Raw<T>>, okWithoutBody?: T): Promise<T> {
  let result: Raw<T>;
  try {
    result = await request();
  } catch {
    throw new DatabaseRefusal(0, UNREACHABLE);
  }
  if (result.response.ok) return (result.data ?? okWithoutBody) as T;
  const [reason, code] = reasonOf(result.response.status, result.error);
  throw new DatabaseRefusal(result.response.status, reason, code);
}

/** Réponse d'openapi-fetch en `Result` (fenêtres à confirmation renforcée). */
async function settle<T>(request: () => Promise<Raw<T>>, okWithoutBody?: T): Promise<Result<T>> {
  try {
    return { ok: true, data: await orThrow(request, okWithoutBody) };
  } catch (e) {
    const r = e as DatabaseRefusal;
    return { ok: false, status: r.status, code: r.code ?? (r.status === 0 ? "unreachable" : ""), message: r.reason };
  }
}

/** Message affichable d'une erreur de mutation. */
export const refusalMessage = (e: unknown) => (e instanceof DatabaseRefusal ? e.reason : "Action impossible pour le moment. Réessayez.");

/** Confirmation renforcée : le code n'est envoyé que s'il est demandé. */
const confirmation = (stepUp: StepUp) => ({ password: stepUp.password, ...(stepUp.code ? { code: stepUp.code } : {}) });

// --- Actions sans secret (react-query) --------------------------------------------------------

/** Remplace une base dans la liste en cache, puis relit la liste. */
function useApplyView() {
  const client = useQueryClient();
  return (view?: DatabaseView | null) => {
    if (view) client.setQueryData<DatabaseView[]>(databasesQueryKey, (list) => list?.map((d) => (d.id === view.id ? view : d)));
    void client.invalidateQueries({ queryKey: databasesQueryKey });
  };
}

/** POST /api/databases (écriture ; avec `link` : aussi `Variables` en écriture). Le corps ne porte aucun secret. */
export function useCreateDatabase(): UseMutationResult<DatabaseView, ApiError, NewDatabaseBody> {
  const client = useQueryClient();
  return useMutation<DatabaseView, ApiError, NewDatabaseBody>({
    mutationFn: (body) => orThrow(() => api.POST("/api/databases", { body })),
    onSuccess: (view) => {
      client.setQueryData<DatabaseView[]>(databasesQueryKey, (list) => (list ? [view, ...list.filter((d) => d.id !== view.id)] : list));
      void client.invalidateQueries({ queryKey: databasesQueryKey });
      void client.invalidateQueries({ queryKey: SERVERS_QUERY_KEY });
    },
  });
}

const path = (id: string) => ({ params: { path: { id } } });

/** POST /api/databases/{id}/rotate : nouveau mot de passe du compte application (D7). */
export function useRotate(id: string): UseMutationResult<void, ApiError, void> {
  const client = useQueryClient();
  return useMutation<void, ApiError, void>({
    mutationFn: async () => {
      await orThrow(() => api.POST("/api/databases/{id}/rotate", path(id)));
    },
    // Opération en attente posée tout de suite (D15) : le mot de passe révélé, désormais périmé,
    // est effacé et les changements sont grisés sans attendre la relecture de la liste.
    onSuccess: () => {
      client.setQueryData<DatabaseView[]>(databasesQueryKey, (list) => list?.map((d) => (d.id === id ? { ...d, pending_op: "rotate" } : d)));
      void client.invalidateQueries({ queryKey: databasesQueryKey });
    },
  });
}

/** PUT /api/databases/{id}/replicas (PostgreSQL seulement, 0 à 3). */
export function useSetReplicas(id: string): UseMutationResult<DatabaseView, ApiError, number> {
  const apply = useApplyView();
  return useMutation<DatabaseView, ApiError, number>({
    mutationFn: (count) => orThrow(() => api.PUT("/api/databases/{id}/replicas", { ...path(id), body: { count } })),
    onSuccess: apply,
  });
}

/** PUT /api/databases/{id}/link : relie la base à un environnement (variable secrète gérée). */
export function useLink(id: string): UseMutationResult<DatabaseView, ApiError, LinkBody> {
  const apply = useApplyView();
  return useMutation<DatabaseView, ApiError, LinkBody>({
    mutationFn: (body) => orThrow(() => api.PUT("/api/databases/{id}/link", { ...path(id), body })),
    onSuccess: apply,
  });
}

/** DELETE /api/databases/{id}/link : retire la variable gérée ; la base reste (D10). */
export function useUnlink(id: string): UseMutationResult<void, ApiError, void> {
  const apply = useApplyView();
  return useMutation<void, ApiError, void>({
    mutationFn: async () => {
      await orThrow(() => api.DELETE("/api/databases/{id}/link", path(id)), null);
    },
    onSuccess: () => apply(),
  });
}

/** PATCH /api/databases/{id} : stockage indicatif, jamais plus petit. */
export function useResize(id: string): UseMutationResult<DatabaseView, ApiError, number> {
  const apply = useApplyView();
  return useMutation<DatabaseView, ApiError, number>({
    mutationFn: (storage_gb) => orThrow(() => api.PATCH("/api/databases/{id}", { ...path(id), body: { storage_gb } })),
    onSuccess: apply,
  });
}

/** POST /api/databases/{id}/restart. */
export function useRestart(id: string): UseMutationResult<DatabaseView, ApiError, void> {
  const apply = useApplyView();
  return useMutation<DatabaseView, ApiError, void>({
    mutationFn: () => orThrow(() => api.POST("/api/databases/{id}/restart", path(id))),
    onSuccess: apply,
  });
}

/** POST /api/databases/{id}/ops/retry : renvoie tout de suite l'opération en attente (même opération). */
export function useRetryOp(id: string): UseMutationResult<DatabaseView, ApiError, void> {
  const apply = useApplyView();
  return useMutation<DatabaseView, ApiError, void>({
    mutationFn: () => orThrow(() => api.POST("/api/databases/{id}/ops/retry", path(id))),
    onSuccess: apply,
    // Opération close entre-temps (accusée, ou abandonnée après 24 h) : la liste est relue.
    onError: () => apply(),
  });
}

/** POST /api/databases/{id}/update : image plus récente de la même branche (redémarrage court). */
export function useUpdateImage(id: string): UseMutationResult<DatabaseView, ApiError, void> {
  const apply = useApplyView();
  return useMutation<DatabaseView, ApiError, void>({
    mutationFn: () => orThrow(() => api.POST("/api/databases/{id}/update", path(id))),
    onSuccess: apply,
  });
}

// --- Actions à confirmation renforcée (hors react-query) --------------------------------------

/**
 * POST /api/databases/{id}/credentials (écriture + step-up, `no-store`, D13). Appel direct, sans
 * `useMutation` : ni le mot de passe du compte (variables) ni celui de la base (réponse)
 * n'entrent dans un cache de react-query. La réponse ne vit que dans l'état du composant.
 */
export function revealCredentials(id: string, stepUp: StepUp): Promise<Result<DatabaseCredentials>> {
  return settle(() => api.POST("/api/databases/{id}/credentials", { ...path(id), body: confirmation(stepUp), cache: "no-store" }));
}

export function useRevealCredentials(id: string): (stepUp: StepUp) => Promise<Result<DatabaseCredentials>> {
  return (stepUp) => revealCredentials(id, stepUp);
}

/** DELETE /api/databases/{id} (administration + step-up) : nom exact, contrôlé avant le mot de passe. */
export function deleteDatabase(id: string, confirmName: string, stepUp: StepUp): Promise<Result<null>> {
  return settle(() => api.DELETE("/api/databases/{id}", { ...path(id), body: { confirm_name: confirmName, ...confirmation(stepUp) } }), null);
}

export function useDeleteDatabase(id: string): (confirmName: string, stepUp: StepUp) => Promise<Result<null>> {
  return (confirmName, stepUp) => deleteDatabase(id, confirmName, stepUp);
}

// --- Affichage ----------------------------------------------------------------------------------

/** Octets en Go, à la française (« 6,4 Go »). */
export function formatGb(bytes: number): string {
  const gb = bytes / GB;
  const rounded = gb >= 100 ? Math.round(gb) : Math.round(gb * 10) / 10;
  return `${String(rounded).replace(".", ",")} Go`;
}

/** Part du stockage occupée, en %, `null` tant que l'agent n'a rien mesuré. */
export function storagePercent(d: Pick<DatabaseView, "used_bytes" | "storage_gb">): number | null {
  if (d.used_bytes == null || d.storage_gb <= 0) return null;
  return Math.round((d.used_bytes / (d.storage_gb * GB)) * 100);
}

/** Base de l'URL : le compte application, `0` pour Redis (`shared::databases::connection_url`). */
export const databaseName = (d: Pick<DatabaseView, "engine" | "user">) => (d.engine === "redis" ? "0" : d.user);
