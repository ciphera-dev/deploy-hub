import { useMutation, useQuery, useQueryClient, type UseMutationResult, type UseQueryResult } from "@tanstack/react-query";

import { KEEP_PAGE_ON_REFETCH_ERROR } from "@/app/query-client";
import { stepUpRefusal } from "@/features/auth/step-up";
import { PROJECTS_QUERY_KEY, projectQueryKey } from "@/features/projects/api";
import type { Result, StepUp } from "@/features/settings/api";
import { api } from "@/lib/api/client";
import { ApiError, errorCode, unwrap } from "@/lib/api/errors";
import type { components } from "@/lib/api/schema";

export type EnvironmentView = components["schemas"]["EnvironmentView"];
export type EnvironmentServer = components["schemas"]["EnvironmentServer"];
export type EnvironmentCreated = components["schemas"]["EnvironmentCreated"];
export type NewEnvironmentBody = components["schemas"]["NewEnvironmentBody"];
export type MoveStatus = components["schemas"]["MoveStatus"];
export type MoveDns = components["schemas"]["MoveDns"];

/** Environnement par défaut d'un projet (et de l'URL sans `?env=`). */
export const PRODUCTION = "production";
/** Nom d'un environnement (même règle que le serveur). */
export const ENV_NAME_RE = /^[a-z0-9][a-z0-9-]{0,62}$/;

export const environmentsQueryKey = (projectId: string) => ["projects", projectId, "environments"] as const;

/** GET /api/projects/{id}/environments (viewer et plus). */
export async function fetchEnvironments(projectId: string): Promise<EnvironmentView[]> {
  return unwrap(await api.GET("/api/projects/{id}/environments", { params: { path: { id: projectId } } }));
}

/**
 * Environnements d'un projet. Le sélecteur n'est qu'un complément de la page : une lecture en
 * échec (hors session expirée) donne `null`, et l'en-tête se rabat sur les noms portés par le
 * projet (en le disant) au lieu de remplacer la page par un écran d'erreur.
 */
export function useEnvironments(projectId: string): UseQueryResult<EnvironmentView[] | null> {
  return useQuery({
    queryKey: environmentsQueryKey(projectId),
    // Relue pendant un déplacement : « Terminer » s'active dès qu'un déploiement a réussi.
    refetchInterval: (q) => (q.state.data?.some((e) => e.moving) ? MOVE_POLL_MS : false),
    queryFn: async () => {
      try {
        return await fetchEnvironments(projectId);
      } catch (e) {
        if (e instanceof ApiError && e.status === 401) throw e;
        return null;
      }
    },
  });
}

/** Refus de la création : statut, code stable et message du serveur (jamais le corps entier). */
export class EnvironmentRefusal extends ApiError {
  readonly code: string | undefined;
  readonly reason: string;
  constructor(status: number, reason: string, code?: string) {
    super(status, "/api/projects/{id}/environments");
    this.code = code;
    this.reason = reason;
  }
}

function refusal(status: number, error: unknown): EnvironmentRefusal {
  const code = errorCode(error);
  const message = (error as { error?: { message?: unknown } } | undefined)?.error?.message;
  if (status === 403) return new EnvironmentRefusal(status, code === "copy_secrets_forbidden" ? "Copier les secrets demande le rôle administrateur." : "Accès refusé : créer un environnement demande le rôle développeur.", code);
  if ((status === 404 || status === 409 || status === 422) && typeof message === "string") return new EnvironmentRefusal(status, message, code);
  return new EnvironmentRefusal(status, "Création impossible pour le moment. Réessayez.", code);
}

/** POST /api/projects/{id}/environments (developer et plus ; copie des secrets : admin et propriétaire). */
export async function createEnvironment(projectId: string, body: NewEnvironmentBody): Promise<EnvironmentCreated> {
  let result;
  try {
    result = await api.POST("/api/projects/{id}/environments", { params: { path: { id: projectId } }, body });
  } catch {
    throw new EnvironmentRefusal(0, "Serveur injoignable. Réessayez.");
  }
  if (result.response.ok && result.data) return result.data;
  throw refusal(result.response.status, result.error);
}

export type GlobalVariablesReach = components["schemas"]["GlobalVariablesReach"];

export const globalsReachQueryKey = (projectId: string, env: string) => ["projects", projectId, "variables", "globals", env] as const;

/**
 * GET /api/projects/{id}/variables/globals?env= (lecture des variables) : nombre de variables
 * globales qui s'appliqueraient à ce nom d'environnement, existant ou non. Compteurs seulement,
 * ni clé ni valeur. Désactivée tant que le nom n'est pas valide ; une erreur (rôle sans lecture des
 * variables…) n'affiche rien.
 */
export function useGlobalsReach(projectId: string, env: string, enabled: boolean): UseQueryResult<GlobalVariablesReach> {
  return useQuery({
    queryKey: globalsReachQueryKey(projectId, env),
    queryFn: async ({ signal }) => unwrap(await api.GET("/api/projects/{id}/variables/globals", { params: { path: { id: projectId }, query: { env } }, signal })),
    enabled,
    retry: false,
    staleTime: 30_000,
  });
}

/** Avertissement de la création : globales qui ciblent déjà ce nom (`null` : aucune). */
export function globalsReachMessage(reach: GlobalVariablesReach | undefined): string | null {
  if (!reach || reach.variables <= 0) return null;
  const n = reach.variables;
  const head = n === 1 ? `1 variable globale s'applique à l'environnement « ${reach.environment} »` : `${n} variables globales s'appliquent à l'environnement « ${reach.environment} »`;
  const secrets = reach.secrets === 1 ? ", dont 1 secret" : reach.secrets > 1 ? `, dont ${reach.secrets} secrets` : "";
  return `${head}${secrets}. Elles seront injectées dès son premier déploiement.`;
}

/**
 * Création d'un environnement. Le corps ne porte aucun secret (seulement la case
 * « copier les secrets ») ; la réponse ne nomme que les clés à fournir.
 */
export function useCreateEnvironment(projectId: string): UseMutationResult<EnvironmentCreated, ApiError, NewEnvironmentBody> {
  const client = useQueryClient();
  return useMutation<EnvironmentCreated, ApiError, NewEnvironmentBody>({
    mutationFn: (body) => createEnvironment(projectId, body),
    onSuccess: () => {
      void client.invalidateQueries({ queryKey: environmentsQueryKey(projectId) });
      void client.invalidateQueries({ queryKey: PROJECTS_QUERY_KEY });
    },
  });
}

/** Pastille d'état du serveur d'un environnement (la plus importante d'abord), `null` si rien à signaler. */
export function serverBadge(env: Pick<EnvironmentView, "server" | "moving">): string | null {
  if (env.moving) return "En déplacement";
  if (!env.server) return "Sans serveur";
  if (env.server.revoked) return "Serveur révoqué";
  if (!env.server.online) return "Hors ligne";
  if (env.server.draining) return "Drainage";
  return null;
}

// --- Réglages, déplacement et suppression (tâche 12) ----------------------------------------

/** Sondage de l'état d'un déplacement (chaque lecture résout le DNS des domaines côté serveur). */
export const MOVE_POLL_MS = 15_000;

export const moveStatusQueryKey = (projectId: string, env: string) => ["projects", projectId, "environments", env, "move"] as const;

/**
 * GET /api/projects/{id}/environments/{env}/move (viewer et plus) : dernier déploiement sur le
 * nouveau serveur et cible DNS de chaque domaine. Relu toutes les 15 s tant que le bandeau est là.
 */
export function useMoveStatus(projectId: string, env: string, enabled: boolean): UseQueryResult<MoveStatus> {
  return useQuery({
    queryKey: moveStatusQueryKey(projectId, env),
    queryFn: async ({ signal }) => unwrap(await api.GET("/api/projects/{id}/environments/{env}/move", { params: { path: { id: projectId, env } }, signal })),
    enabled,
    refetchInterval: MOVE_POLL_MS,
    retry: false,
    meta: KEEP_PAGE_ON_REFETCH_ERROR,
  });
}

/** Messages des refus des gestes (codes stables de l'API), sans dépendre du texte du serveur. */
const GESTURE_MESSAGES: Record<string, string> = {
  same_server: "L'environnement est déjà sur ce serveur : choisissez-en un autre.",
  server_offline: "L'agent du serveur choisi n'est pas connecté : impossible d'y déployer maintenant. Réessayez quand il sera en ligne.",
  server_draining: "Ce serveur est en drainage : il ne reçoit plus de nouvel environnement.",
  server_revoked: "Ce serveur est révoqué : choisissez-en un autre.",
  unknown_server: "Serveur introuvable : il a peut-être été révoqué. Rechargez la page.",
  not_moving: "Aucun déplacement n'est en cours pour cet environnement (il vient peut-être d'être terminé ou annulé).",
  deployment_in_progress: "Un déploiement de cet environnement est en file ou en cours : attendez sa fin ou annulez-le, puis réessayez.",
  move_in_progress: "Un déplacement de cet environnement est déjà en cours : terminez-le ou annulez-le d'abord.",
  move_not_ready: "Aucun déploiement n'a encore réussi sur le nouveau serveur : attendez sa réussite pour terminer.",
  removal_pending: "Ce serveur n'a pas encore confirmé le retrait précédent de cet environnement : réessayez quand il sera en ligne.",
  production_environment: "L'environnement de production ne se supprime pas : supprimez le projet pour le retirer.",
  environment_has_database: "Une base de données est reliée à cet environnement : elle reste sur son serveur. Déliez-la dans Bases de données avant de déplacer l'environnement.",
  second_factor_unavailable: "La vérification du second facteur est indisponible pour le moment. Réessayez plus tard.",
};

/** Message d'un refus de geste : code connu, échec de la confirmation, sinon le message du serveur. */
export function gestureMessage(status: number, code: string, serverMessage: string): string {
  if (status === 0) return "Serveur injoignable. Réessayez.";
  if (status === 401) return stepUpRefusal(code);
  if (status === 403) return "Accès refusé : réservé aux administrateurs et au propriétaire.";
  if (status === 429) return "Trop de tentatives. Réessayez dans quelques minutes.";
  if (GESTURE_MESSAGES[code]) return GESTURE_MESSAGES[code]!;
  if (status === 404) return "Projet ou environnement introuvable : il a peut-être été supprimé.";
  if (serverMessage && [409, 422].includes(status)) return serverMessage;
  return "Action impossible pour le moment. Réessayez.";
}

interface Raw<T> {
  data?: T;
  error?: unknown;
  response: Response;
}

async function gesture<T>(request: () => Promise<Raw<T>>, okWithoutBody?: T): Promise<Result<T>> {
  let result: Raw<T>;
  try {
    result = await request();
  } catch {
    return { ok: false, status: 0, code: "unreachable", message: gestureMessage(0, "unreachable", "") };
  }
  const { status } = result.response;
  if (result.response.ok) return { ok: true, data: (result.data ?? okWithoutBody) as T };
  const code = errorCode(result.error) ?? "";
  const message = (result.error as { error?: { message?: unknown } } | undefined)?.error?.message;
  return { ok: false, status, code, message: gestureMessage(status, code, typeof message === "string" ? message : "") };
}

/** Confirmation renforcée : le code n'est envoyé que s'il est demandé. */
const confirmation = (stepUp: StepUp) => ({ password: stepUp.password, ...(stepUp.code ? { code: stepUp.code } : {}) });

/** POST …/move (admin, propriétaire). Appel direct : le mot de passe n'entre dans aucun cache. */
export function moveEnvironment(projectId: string, env: string, serverId: string, stepUp: StepUp): Promise<Result<EnvironmentView>> {
  return gesture(() => api.POST("/api/projects/{id}/environments/{env}/move", { params: { path: { id: projectId, env } }, body: { server_id: serverId, ...confirmation(stepUp) } }));
}

/** POST …/move/finish : volumes de l'ancien serveur gardés sauf demande (D6). */
export function finishMove(projectId: string, env: string, purgeVolumes: boolean, stepUp: StepUp): Promise<Result<null>> {
  return gesture(() => api.POST("/api/projects/{id}/environments/{env}/move/finish", { params: { path: { id: projectId, env } }, body: { purge_volumes: purgeVolumes, ...confirmation(stepUp) } }), null);
}

/** DELETE …/move : retour sur l'ancien serveur (volumes du nouveau gardés). */
export function cancelMove(projectId: string, env: string, stepUp: StepUp): Promise<Result<null>> {
  return gesture(() => api.DELETE("/api/projects/{id}/environments/{env}/move", { params: { path: { id: projectId, env } }, body: confirmation(stepUp) }), null);
}

/** DELETE …/{env} : jamais production ; volumes seulement sur demande. */
export function deleteEnvironment(projectId: string, env: string, purgeVolumes: boolean, stepUp: StepUp): Promise<Result<null>> {
  return gesture(() => api.DELETE("/api/projects/{id}/environments/{env}", { params: { path: { id: projectId, env } }, body: { purge_volumes: purgeVolumes, ...confirmation(stepUp) } }), null);
}

/** Relit tout ce qu'un geste change : environnements, projet, liste des projets, serveurs. */
function useAfterGesture(projectId: string) {
  const client = useQueryClient();
  return (env: string) => {
    client.removeQueries({ queryKey: moveStatusQueryKey(projectId, env) });
    void client.invalidateQueries({ queryKey: environmentsQueryKey(projectId) });
    void client.invalidateQueries({ queryKey: projectQueryKey(projectId), exact: true });
    void client.invalidateQueries({ queryKey: PROJECTS_QUERY_KEY, exact: true });
    void client.invalidateQueries({ queryKey: ["servers"] });
  };
}

/**
 * Gestes confirmés par mot de passe, sans `useMutation` : ni le mot de passe ni le code n'entrent
 * dans le cache des mutations de react-query (ni stockage du navigateur, ni URL).
 */
export function useMoveEnvironment(projectId: string) {
  const after = useAfterGesture(projectId);
  return async (env: string, serverId: string, stepUp: StepUp) => {
    const result = await moveEnvironment(projectId, env, serverId, stepUp);
    if (result.ok) after(env);
    return result;
  };
}

export function useFinishMove(projectId: string) {
  const after = useAfterGesture(projectId);
  return async (env: string, purgeVolumes: boolean, stepUp: StepUp) => {
    const result = await finishMove(projectId, env, purgeVolumes, stepUp);
    if (result.ok) after(env);
    return result;
  };
}

export function useCancelMove(projectId: string) {
  const after = useAfterGesture(projectId);
  return async (env: string, stepUp: StepUp) => {
    const result = await cancelMove(projectId, env, stepUp);
    if (result.ok) after(env);
    return result;
  };
}

export function useDeleteEnvironment(projectId: string) {
  const after = useAfterGesture(projectId);
  return async (env: string, purgeVolumes: boolean, stepUp: StepUp) => {
    const result = await deleteEnvironment(projectId, env, purgeVolumes, stepUp);
    if (result.ok) after(env);
    return result;
  };
}

/** PATCH …/{env} `{ branch }` (développeur et plus). Le corps ne porte aucun secret. */
export function useUpdateBranch(projectId: string): UseMutationResult<EnvironmentView, ApiError, { env: string; branch: string }> {
  const after = useAfterGesture(projectId);
  return useMutation<EnvironmentView, ApiError, { env: string; branch: string }>({
    mutationFn: async ({ env, branch }) => {
      let result;
      try {
        result = await api.PATCH("/api/projects/{id}/environments/{env}", { params: { path: { id: projectId, env } }, body: { branch } });
      } catch {
        throw new EnvironmentRefusal(0, "Serveur injoignable. Réessayez.");
      }
      if (result.response.ok && result.data) return result.data;
      const code = errorCode(result.error);
      const message = (result.error as { error?: { message?: unknown } } | undefined)?.error?.message;
      const status = result.response.status;
      if (status === 403) throw new EnvironmentRefusal(status, "Accès refusé : changer la branche demande le rôle développeur.", code);
      throw new EnvironmentRefusal(status, (status === 404 || status === 409 || status === 422) && typeof message === "string" ? message : "Enregistrement impossible pour le moment. Réessayez.", code);
    },
    onSuccess: (_data, { env }) => after(env),
  });
}
