import type { DeploymentStage } from "@/features/deployments/api";

import type { Build, LastFailure, ProjectStatus, Source } from "./api";

export const STATUS_VIEW: Record<ProjectStatus, { dot: "ok" | "error" | "pending" | "off"; label: string }> = {
  none: { dot: "off", label: "Pas encore déployé" },
  building: { dot: "pending", label: "Build en cours" },
  running: { dot: "ok", label: "En ligne" },
  failed: { dot: "error", label: "Échec du déploiement" },
  stopped: { dot: "off", label: "Arrêté" },
  unreachable: { dot: "error", label: "Serveur injoignable" },
  down: { dot: "error", label: "Hors ligne" },
};

/** Échec nommé d'après l'étape en cause : « Échec du build » seulement si c'est le build. */
const FAILED_AT: Record<DeploymentStage, string> = {
  clone: "Échec du clonage",
  build: "Échec du build",
  image: "Échec de l'image",
  start: "Échec du démarrage",
  healthcheck: "Échec du healthcheck",
  switch: "Échec de la bascule",
};

/** Libellé d'un échec de déploiement ; générique si l'étape est inconnue (échec avant toute étape). */
export const failureLabel = (failure: LastFailure | null | undefined): string => (failure?.stage ? FAILED_AT[failure.stage] : "Échec du déploiement");

/** Libellé du statut d'un projet : un échec est nommé d'après son étape. */
export function statusLabel(p: { status: ProjectStatus; last_failure?: LastFailure | null }): string {
  return p.status === "failed" ? failureLabel(p.last_failure) : STATUS_VIEW[p.status].label;
}

/** Une version précédente sert encore alors que le dernier déploiement a échoué (indice à afficher). */
export const failedBehindOnline = (p: { status: ProjectStatus; last_failure?: LastFailure | null }): boolean => p.status !== "failed" && p.status !== "building" && p.status !== "none" && !!p.last_failure;

/** Onglets de la liste, d'après l'état réel (et non l'environnement). */
export type ProjectCategory = "online" | "progress" | "error" | "stopped" | "never";

export const CATEGORY_OF: Record<ProjectStatus, ProjectCategory> = {
  running: "online",
  building: "progress",
  failed: "error",
  down: "error",
  unreachable: "error",
  stopped: "stopped",
  none: "never",
};

export const CATEGORIES: { value: ProjectCategory; label: string }[] = [
  { value: "online", label: "En ligne" },
  { value: "progress", label: "En cours" },
  { value: "error", label: "En erreur" },
  { value: "stopped", label: "Arrêtés" },
  { value: "never", label: "Jamais déployés" },
];

export function buildLabel(build: Build | null | undefined): string {
  if (!build) return "Image";
  return { railpack: "Railpack", dockerfile: "Dockerfile", compose: "Compose" }[build.kind];
}

/** Dépôt (`propriétaire/nom`) ou image, tel qu'affiché. */
export function sourceLabel(source: Source): string {
  return source.type === "git" ? source.repository : source.image;
}

export const branchOf = (source: Source): string | null => (source.type === "git" ? source.branch : null);

/** « il y a 4 min », « il y a 2 j »… (le serveur envoie des dates RFC 3339). */
export function timeAgo(iso: string, now = Date.now()): string {
  const seconds = Math.round((now - Date.parse(iso)) / 1000);
  if (Number.isNaN(seconds)) return "—";
  if (seconds < 60) return "à l'instant";
  if (seconds < 3600) return `il y a ${Math.floor(seconds / 60)} min`;
  if (seconds < 86400) return `il y a ${Math.floor(seconds / 3600)} h`;
  if (seconds < 86400 * 30) return `il y a ${Math.floor(seconds / 86400)} j`;
  return `il y a ${Math.floor(seconds / (86400 * 30))} mois`;
}
