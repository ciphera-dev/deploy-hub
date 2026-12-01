import type { components } from "@/lib/api/schema";

import type { GithubStatus } from "./api";

export type GithubInstallation = components["schemas"]["GithubInstallation"];

/**
 * Etat de l'installation de la GitHub App, tel que le panneau l'affiche :
 * - `unknown` : GitHub n'a pas repondu, rien n'est affirme ;
 * - `none` : aucune installation (« À installer ») ;
 * - `suspended` : toutes les installations sont suspendues ;
 * - `all` / `selected` : une installation active ;
 * - `several` : plusieurs comptes ou organisations.
 */
export type InstallSummary =
  | { kind: "unknown" }
  | { kind: "none" }
  | { kind: "suspended"; installation: GithubInstallation; count: number }
  | { kind: "all"; installation: GithubInstallation }
  | { kind: "selected"; installation: GithubInstallation }
  | { kind: "several"; count: number };

export function summarize(status: GithubStatus): InstallSummary {
  const list = status.installations ?? [];
  const [first] = list;
  if (!first) return status.installations_state === "unknown" ? { kind: "unknown" } : { kind: "none" };
  // Toutes suspendues (une ou plusieurs) : aucun depot n'est accessible.
  if (list.every((i) => i.suspended)) return { kind: "suspended", installation: first, count: list.length };
  if (list.length > 1) return { kind: "several", count: list.length };
  return first.repository_selection === "all" ? { kind: "all", installation: first } : { kind: "selected", installation: first };
}

/** « 1 dépôt », « 12 dépôts », ou « Dépôts choisis » si le nombre est inconnu. */
export function repositoriesLabel(installation: GithubInstallation): string {
  if (installation.repository_selection === "all") return "Tous les dépôts";
  const n = installation.repository_count;
  if (n === null || n === undefined) return "Dépôts choisis";
  return n + (n > 1 ? " dépôts" : " dépôt");
}

/** Lien externe affiche seulement s'il pointe vers https://github.com/ (construit par le serveur). */
export function githubHref(url: string | null | undefined): string | undefined {
  return typeof url === "string" && url.startsWith("https://github.com/") ? url : undefined;
}
