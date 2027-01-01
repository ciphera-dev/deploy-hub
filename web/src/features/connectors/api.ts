import { api } from "@/lib/api/client";
import { unwrap } from "@/lib/api/errors";
import type { components } from "@/lib/api/schema";

export type GithubStatus = components["schemas"]["GithubStatus"];
export type GithubRepo = components["schemas"]["GithubRepo"];

export const GITHUB_STATUS_QUERY_KEY = ["connectors", "github"] as const;
export const GITHUB_REPOS_QUERY_KEY = ["git", "github", "repos"] as const;

type Failure = { ok: false; message: string };

function messageOf(error: unknown): string | undefined {
  const message = (error as { error?: { message?: unknown } } | undefined)?.error?.message;
  return typeof message === "string" ? message : undefined;
}

/**
 * GET /api/connectors/github (owner et admin) : aucun secret n'est renvoye.
 * Utilisable tel quel comme `queryFn` : la requete suit le `signal` de la requete.
 */
export async function fetchGithubStatus({ signal }: { signal?: AbortSignal } = {}): Promise<GithubStatus> {
  return unwrap(await api.GET("/api/connectors/github", { signal }));
}

/**
 * Demande le manifest puis soumet le formulaire GitHub (le navigateur quitte
 * le panneau). Le `state` est porte par `post_url` ; rien n'est garde cote navigateur.
 */
export async function startGithubManifest(submit: (postUrl: string, manifest: unknown) => void = submitManifest): Promise<Failure | { ok: true }> {
  let result;
  try {
    result = await api.POST("/api/connectors/github/manifest", { body: { panel_url: globalThis.location?.origin ?? null } });
  } catch {
    return { ok: false, message: "Serveur injoignable. Réessayez." };
  }
  if (result.data) {
    submit(result.data.post_url, result.data.manifest);
    return { ok: true };
  }
  const { status } = result.response;
  if (status === 403) return { ok: false, message: "Accès refusé : réservé aux administrateurs." };
  return { ok: false, message: messageOf(result.error) ?? "Connexion à GitHub impossible pour le moment. Réessayez." };
}

/** Formulaire POST vers GitHub (flux « manifest » : champ `manifest` en JSON). */
function submitManifest(postUrl: string, manifest: unknown) {
  const form = document.createElement("form");
  form.method = "post";
  form.action = postUrl;
  const field = document.createElement("input");
  field.type = "hidden";
  field.name = "manifest";
  field.value = JSON.stringify(manifest);
  form.appendChild(field);
  document.body.appendChild(form);
  form.submit();
}

/** GET /api/connectors/github/callback : convertit le code renvoye par GitHub en App. */
export async function completeGithubManifest(code: string, state: string): Promise<Failure | { ok: true; status: GithubStatus }> {
  let result;
  try {
    result = await api.GET("/api/connectors/github/callback", { params: { query: { code, state } } });
  } catch {
    return { ok: false, message: "Serveur injoignable. Réessayez." };
  }
  if (result.data) return { ok: true, status: result.data };
  return { ok: false, message: messageOf(result.error) ?? "Connexion à GitHub impossible. Recommencez." };
}

/** DELETE /api/connectors/github : l'App reste a supprimer sur GitHub. */
export async function disconnectGithub(): Promise<boolean> {
  try {
    const result = await api.DELETE("/api/connectors/github");
    return result.response.ok;
  } catch {
    return false;
  }
}

/** GET /api/git/providers/github/repos : `null` si GitHub n'est pas connecte (saisie libre). */
export async function fetchGithubRepos(): Promise<GithubRepo[] | null> {
  let result;
  try {
    result = await api.GET("/api/git/providers/github/repos");
  } catch {
    return null;
  }
  if (result.data) return result.data;
  return null;
}

export type GithubBranches = components["schemas"]["GithubBranches"];
export type ComposeFiles = components["schemas"]["ComposeFiles"];
export type ComposeServices = components["schemas"]["ComposeServices"];

/** Echec d'une route de detection : message affichable (jamais de detail interne). */
export class ScanError extends Error {
  readonly code: string | undefined;
  constructor(message: string, code?: string) {
    super(message);
    this.name = "ScanError";
    this.code = code;
  }
}

export type ComposeAnalysis = components["schemas"]["ComposeAnalysis"];
export type ComposeAction = components["schemas"]["ComposeAction"];
export type ComposeVariable = components["schemas"]["ComposeVariable"];
export type ComposeBuildArg = components["schemas"]["ComposeBuildArg"];
export type EnvAnalysis = components["schemas"]["EnvAnalysis"];
export type ExpectedDatabase = components["schemas"]["ExpectedDatabaseView"];

type ScanPath = "/api/git/providers/github/branches" | "/api/git/providers/github/compose-files" | "/api/git/providers/github/compose-services" | "/api/git/providers/github/compose-analysis" | "/api/git/providers/github/env-analysis";

async function scan<T>(path: ScanPath, query: Record<string, string>, fallback: string): Promise<T> {
  let result;
  try {
    // Les trois routes partagent la meme forme de requete (`repo`, `branch`, `path`).
    result = await api.GET(path, { params: { query: query as never } });
  } catch {
    throw new ScanError("Serveur injoignable. Réessayez.");
  }
  if (result.data) return result.data as T;
  const code = (result.error as { error?: { code?: unknown } } | undefined)?.error?.code;
  throw new ScanError(messageOf(result.error) ?? fallback, typeof code === "string" ? code : undefined);
}

export const githubBranchesQueryKey = (repo: string) => ["git", "github", "branches", repo] as const;
export const composeFilesQueryKey = (repo: string, branch: string) => ["git", "github", "compose-files", repo, branch] as const;
export const composeServicesQueryKey = (repo: string, branch: string, path: string) => ["git", "github", "compose-services", repo, branch, path] as const;

/** GET /api/git/providers/github/branches : branche par defaut en tete. */
export function fetchGithubBranches(repo: string): Promise<GithubBranches> {
  return scan("/api/git/providers/github/branches", { repo }, "Branches du dépôt illisibles.");
}

/** GET /api/git/providers/github/compose-files : fichiers Compose de la branche. */
export function fetchComposeFiles(repo: string, branch: string): Promise<ComposeFiles> {
  return scan("/api/git/providers/github/compose-files", { repo, branch }, "Analyse du dépôt impossible.");
}

export const composeAnalysisQueryKey = (repo: string, branch: string, path: string) => ["git", "github", "compose-analysis", repo, branch, path] as const;

/** GET /api/git/providers/github/compose-analysis : variables, points adaptes et candidats (jamais de valeur). */
export function fetchComposeAnalysis(repo: string, branch: string, path: string): Promise<ComposeAnalysis> {
  return scan("/api/git/providers/github/compose-analysis", { repo, branch, path }, "Analyse du fichier Compose impossible.");
}

export const envAnalysisQueryKey = (repo: string, branch: string, path: string) => ["git", "github", "env-analysis", repo, branch, path] as const;

/**
 * GET /api/git/providers/github/env-analysis : noms lus dans le Dockerfile et les modèles
 * d'environnement, et bases attendues (projet Dockerfile ou Railpack ; jamais de valeur, jamais
 * `.env`). Sans `path`, le serveur lit `Dockerfile`.
 */
export function fetchEnvAnalysis(repo: string, branch: string, path: string): Promise<EnvAnalysis> {
  return scan("/api/git/providers/github/env-analysis", path ? { repo, branch, path } : { repo, branch }, "Analyse du dépôt impossible.");
}

/** GET /api/git/providers/github/compose-services : services du fichier, recommande en tete. */
export function fetchComposeServices(repo: string, branch: string, path: string): Promise<ComposeServices> {
  return scan("/api/git/providers/github/compose-services", { repo, branch, path }, "Fichier Compose illisible.");
}
