import type { ServerStatus } from "./api";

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
