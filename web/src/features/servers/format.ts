import type { Server, ServerOperation, ServerOpKind, ServerOpStatus, ServerStatus } from "./api";

/** Valeur absente (`null`, agent jamais connecté ou en version 6) : « — ». */
export const NONE = "—";

/** Adresse vue par le panneau ; boucle locale : « local ». */
export function displayAddress(address: string | null | undefined): string {
  if (!address) return NONE;
  return address === "127.0.0.1" || address === "::1" ? "local" : address;
}

export const STATUS_LABEL: Record<ServerStatus, string> = {
  online: "En ligne",
  offline: "Hors ligne",
  draining: "En drainage",
  revoked: "Révoqué",
};

/** Temps restant avant l'échéance du jeton : « 59:07 » (jamais négatif). */
export function countdown(expiresAt: string, now: number): string {
  const left = Math.max(0, Math.floor((Date.parse(expiresAt) - now) / 1000));
  const m = Math.floor(left / 60);
  const s = left % 60;
  return `${m}:${String(s).padStart(2, "0")}`;
}

/**
 * Règle du nom de serveur (agents::enroll::clean_server_name) : 1 à 64 caractères parmi les
 * lettres ASCII, chiffres, « - », « _ » et « . », le premier étant une lettre ou un chiffre ;
 * « local » est réservé. Le plan de contrôle refait le contrôle et fait foi.
 */
export function nameProblem(raw: string): string | null {
  const name = raw.trim();
  if (!name) return null;
  if (name.length > 64 || !/^[A-Za-z0-9][A-Za-z0-9._-]*$/.test(name)) return "Nom du serveur : 1 à 64 caractères parmi lettres, chiffres, « - », « _ » et « . », en commençant par une lettre ou un chiffre.";
  if (name.toLowerCase() === "local") return "Le nom « local » est réservé au serveur de cette instance.";
  return null;
}

export const OP_KIND_LABEL: Record<ServerOpKind, string> = {
  reboot: "Redémarrage",
  system_update: "Mise à jour du système",
  agent_update: "Mise à jour de l'agent",
  ssh_keys: "Dépôt des clés SSH",
  reset_root_password: "Nouveau mot de passe root",
  renew_cert: "Renouvellement du certificat",
};

/**
 * Issue d'une action, telle que le panneau la connaît. `refused` vient de l'assistant root du nœud
 * (politique du serveur, système non pris en charge, clé refusée : le motif est dans `detail`),
 * `no_reply` du délai dépassé côté panneau ; pour `renew_cert`, `done` veut dire que le
 * renouvellement a été demandé (le panneau ne voit pas l'installation du certificat).
 */
export function opOutcome(op: Pick<ServerOperation, "kind" | "status">): string {
  switch (op.status) {
    case "sent":
      return "en cours";
    case "done":
      return op.kind === "renew_cert" ? "renouvellement demandé" : "terminé";
    case "refused":
      return "refusé par le serveur";
    case "failed":
      return "échoué";
    case "no_reply":
      return "sans réponse";
  }
}

/** Mention d'une issue venue de l'agent du serveur (non authentifiée). */
export const REPORTED = "rapporté par le serveur";

/** Dernier dépôt de clés qui n'a pas abouti : `authorized_keys` peut différer de la liste du panneau. */
export const desyncedStatus = (s: ServerOpStatus | null | undefined) => s === "refused" || s === "failed" || s === "no_reply";

/** Clés du serveur peut-être différentes de celles du panneau (dépôt raté, ou clé supprimée depuis). */
export const keysDesynced = (s: Pick<Server, "ssh_keys_status" | "ssh_keys_resync">) => desyncedStatus(s.ssh_keys_status) || s.ssh_keys_resync;

/** Statut du dernier dépôt de clés, pour un serveur. */
export function depositLabel(s: ServerOpStatus | null | undefined): string {
  if (!s) return "aucun dépôt";
  if (s === "done") return "clés déposées";
  return opOutcome({ kind: "ssh_keys", status: s });
}

/** Date et heure locales : « 9 déc. 2026, 08:41 ». */
export function dateTime(iso: string | null | undefined): string {
  if (!iso) return NONE;
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? NONE : d.toLocaleString("fr-FR", { day: "numeric", month: "short", year: "numeric", hour: "2-digit", minute: "2-digit" });
}

/** Règle `vX.Y.Z` de la mise à jour de l'agent (agents::ops::valid_version) ; le serveur fait foi. */
export const validVersion = (v: string) => /^v[0-9]{1,9}\.[0-9]{1,9}\.[0-9]{1,9}$/.test(v.trim());
