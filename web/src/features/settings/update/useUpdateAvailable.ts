import { useQuery } from "@tanstack/react-query";

import { fetchMe, ME_QUERY_KEY, MFA_PENDING } from "@/features/auth/api";

import { fetchSystemVersionQuiet, SYSTEM_VERSION_BADGE_QUERY_KEY } from "../api";
import { isNewer } from "./version";

/** Le serveur garde la derniere version 6 h : inutile de la redemander plus souvent qu'a l'heure. */
const STALE_MS = 60 * 60_000;

/**
 * Version publiee plus recente que l'installee, pour la pastille de la barre laterale ; `null`
 * sinon. `GET /api/system/version` est reserve aux administrateurs : aucune requete pour les autres
 * roles. Verification coupee : pas de `latest`, donc pas de pastille.
 */
export function useUpdateAvailable(): string | null {
  const me = useQuery({ queryKey: ME_QUERY_KEY, queryFn: fetchMe, retryOnMount: false, refetchOnMount: false });
  const role = me.data && me.data !== MFA_PENDING ? me.data.role : null;
  const admin = role === "owner" || role === "admin";
  const version = useQuery({ queryKey: SYSTEM_VERSION_BADGE_QUERY_KEY, queryFn: fetchSystemVersionQuiet, enabled: admin, staleTime: STALE_MS, retry: false });
  const v = admin ? version.data : null;
  return v?.latest && isNewer(v.latest, v.current) ? v.latest : null;
}
