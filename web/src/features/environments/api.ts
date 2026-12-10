import { useMutation, useQuery, useQueryClient, type UseMutationResult, type UseQueryResult } from "@tanstack/react-query";

import { PROJECTS_QUERY_KEY } from "@/features/projects/api";
import { api } from "@/lib/api/client";
import { ApiError, errorCode, unwrap } from "@/lib/api/errors";
import type { components } from "@/lib/api/schema";

export type EnvironmentView = components["schemas"]["EnvironmentView"];
export type EnvironmentServer = components["schemas"]["EnvironmentServer"];
export type EnvironmentCreated = components["schemas"]["EnvironmentCreated"];
export type NewEnvironmentBody = components["schemas"]["NewEnvironmentBody"];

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
