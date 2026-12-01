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
  | { kind: "suspended" }
  | { kind: "all"; installation: GithubInstallation }
  | { kind: "selected"; installation: GithubInstallation }
  | { kind: "several"; count: number };

export function summarize(status: GithubStatus): InstallSummary {
  const list = status.installations ?? [];
  if (list.length === 0) return status.installations_state === "unknown" ? { kind: "unknown" } : { kind: "none" };
  if (list.length > 1) return { kind: "several", count: list.length };
  const [one] = list;
  if (one.suspended) return { kind: "suspended" };
  return one.repository_selection === "all" ? { kind: "all", installation: one } : { kind: "selected", installation: one };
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
