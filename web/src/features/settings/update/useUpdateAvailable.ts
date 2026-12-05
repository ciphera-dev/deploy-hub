import { useQuery } from "@tanstack/react-query";

import { fetchMe, ME_QUERY_KEY, MFA_PENDING } from "@/features/auth/api";

import { fetchSystemVersionQuiet, SYSTEM_VERSION_BADGE_QUERY_KEY, type SystemVersion } from "../api";
import { isNewer } from "./version";

/** Le serveur garde la derniere version 6 h : inutile de la redemander plus souvent qu'a l'heure. */
const STALE_MS = 60 * 60_000;

/**
 * `GET /api/system/version` pour la pastille et la reprise d'une attente de mise a jour, `null`
 * sinon. Reserve aux administrateurs : aucune requete pour les autres roles. Une erreur n'est
 * jamais affichee (la pastille ne remplace jamais la page).
 */
export function useUpdateInfo(): SystemVersion | null {
  const me = useQuery({ queryKey: ME_QUERY_KEY, queryFn: fetchMe, retryOnMount: false, refetchOnMount: false });
  const role = me.data && me.data !== MFA_PENDING ? me.data.role : null;
  const admin = role === "owner" || role === "admin";
  const version = useQuery({ queryKey: SYSTEM_VERSION_BADGE_QUERY_KEY, queryFn: fetchSystemVersionQuiet, enabled: admin, staleTime: STALE_MS, retry: false });
  return admin ? (version.data ?? null) : null;
}

/**
 * Version publiee plus recente que l'installee, pour les pastilles de la barre laterale et de la
 * barre d'onglets ; `null` sinon. Verification coupee : pas de `latest`, donc pas de pastille.
 */
export function useUpdateAvailable(): string | null {
  const v = useUpdateInfo();
  return v?.latest && isNewer(v.latest, v.current) ? v.latest : null;
}
