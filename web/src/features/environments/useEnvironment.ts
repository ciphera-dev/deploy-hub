import { useNavigate, useSearch } from "@tanstack/react-router";

import { ENV_NAME_RE, PRODUCTION } from "./api";

/** Paramètres d'URL d'une page de projet : `env` absent = production. */
export type EnvSearch = { env?: string };

/**
 * `validateSearch` de `/projects/$projectId` : un nom d'environnement valide est gardé, tout
 * autre valeur (ou `production`) est retirée. Aucune autre donnée ne passe par l'URL.
 */
export function validateEnvSearch(search: Record<string, unknown>): EnvSearch {
  const env = search.env;
  return typeof env === "string" && env !== PRODUCTION && ENV_NAME_RE.test(env) ? { env } : {};
}

/**
 * `validateSearch` de la liste des projets (`/projects?env=staging`) : filtre d'environnement de la
 * liste. Tout nom valide est gardé, `production` compris (onglet distinct de « Tous ») ; toute autre
 * valeur est retirée.
 */
export function validateEnvFilter(search: Record<string, unknown>): EnvSearch {
  const env = search.env;
  return typeof env === "string" && ENV_NAME_RE.test(env) ? { env } : {};
}

/** Paramètres de recherche d'un lien vers un onglet du projet, pour garder l'environnement. */
export const envSearch = (env: string): EnvSearch => (env === PRODUCTION ? {} : { env });

/**
 * Environnement choisi, lu dans l'URL (`?env=staging`) : partagé par tous les onglets du projet,
 * gardé au rechargement et dans les liens. `setEnv` remplace le paramètre sans changer d'onglet.
 */
export function useEnvironment(): { env: string; setEnv: (name: string) => void } {
  const search = useSearch({ strict: false }) as EnvSearch;
  const navigate = useNavigate();
  const env = search.env ?? PRODUCTION;
  const setEnv = (name: string) => {
    void navigate({ to: ".", search: (prev: Record<string, unknown>) => ({ ...prev, env: name === PRODUCTION ? undefined : name }) } as never);
  };
  return { env, setEnv };
}
