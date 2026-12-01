import { api } from "@/lib/api/client";
import { errorCode } from "@/lib/api/errors";
import type { components } from "@/lib/api/schema";

export type Workspace = components["schemas"]["Workspace"];
export type UpdateWorkspace = components["schemas"]["UpdateWorkspace"];

export const WORKSPACE_QUERY_KEY = ["workspace"] as const;

/** Taille maximale de l'image envoyee (verifiee aussi par le serveur). */
export const WORKSPACE_AVATAR_MAX_BYTES = 512 * 1024;

export type Outcome = { ok: true } | { ok: false; message: string };

const UNREACHABLE = "Serveur injoignable. Réessayez.";
const FORBIDDEN = "Seuls les administrateurs et le propriétaire peuvent modifier l'espace.";

function serverMessage(error: unknown): string | undefined {
  const message = (error as { error?: { message?: unknown } } | undefined)?.error?.message;
  return typeof message === "string" ? message : undefined;
}

/**
 * GET /api/workspace. L'en-tete est du decor : un echec (reseau, 5xx, instance non configuree)
 * ne remplace jamais la page ; l'en-tete garde alors son apparence par defaut (`null`).
 */
export async function fetchWorkspace(): Promise<Workspace | null> {
  try {
    const result = await api.GET("/api/workspace");
    return result.data ?? null;
  } catch {
    return null;
  }
}

export type SaveOutcome = { ok: true; workspace: Workspace } | { ok: false; message: string };

/** PATCH /api/workspace : nom, couleur de l'avatar, couleurs du dashboard. */
export async function updateWorkspace(body: UpdateWorkspace): Promise<SaveOutcome> {
  let result;
  try {
    result = await api.PATCH("/api/workspace", { body });
  } catch {
    return { ok: false, message: UNREACHABLE };
  }
  if (result.data) return { ok: true, workspace: result.data };
  const { status } = result.response;
  // 403 de role seulement : un 403 CSRF (jeton expire) n'est pas un refus de droits.
  if (status === 403 && errorCode(result.error) === "forbidden") return { ok: false, message: FORBIDDEN };
  if (status === 422) return { ok: false, message: serverMessage(result.error) ?? "Valeur refusée." };
  return { ok: false, message: "Enregistrement impossible pour le moment. Réessayez." };
}

/** Format d'image lu dans les premiers octets (meme regle que le serveur) : PNG, JPEG ou WebP. */
export function sniffImage(bytes: Uint8Array): "image/png" | "image/jpeg" | "image/webp" | null {
  const at = (i: number) => bytes[i];
  if (bytes.length >= 8 && [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a].every((b, i) => at(i) === b)) return "image/png";
  if (bytes.length >= 3 && at(0) === 0xff && at(1) === 0xd8 && at(2) === 0xff) return "image/jpeg";
  const ascii = (from: number, to: number) => String.fromCharCode(...bytes.subarray(from, to));
  if (bytes.length >= 12 && ascii(0, 4) === "RIFF" && ascii(8, 12) === "WEBP") return "image/webp";
  return null;
}

export type PickedImage = { ok: true; file: File; preview: string } | { ok: false; message: string };

function readAs<T extends "arrayBuffer" | "dataURL">(file: Blob, kind: T): Promise<T extends "arrayBuffer" ? ArrayBuffer : string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(reader.result as T extends "arrayBuffer" ? ArrayBuffer : string);
    reader.onerror = () => reject(reader.error);
    if (kind === "arrayBuffer") reader.readAsArrayBuffer(file);
    else reader.readAsDataURL(file);
  });
}

/**
 * Controle local d'une image choisie (taille, format lu dans les octets) et apercu en `data:`
 * (autorise par la CSP `img-src 'self' data:`), avec le type detecte et non celui du fichier.
 * Le serveur refait tous les controles et re-encode l'image.
 */
export async function pickImage(file: File): Promise<PickedImage> {
  if (file.size > WORKSPACE_AVATAR_MAX_BYTES) return { ok: false, message: "L'image dépasse 512 Ko." };
  let head: ArrayBuffer;
  try {
    head = await readAs(file.slice(0, 16), "arrayBuffer");
  } catch {
    return { ok: false, message: "Lecture de l'image impossible." };
  }
  const type = sniffImage(new Uint8Array(head));
  if (!type) return { ok: false, message: "Formats acceptés : PNG, JPEG ou WebP." };
  try {
    const data = await readAs(new Blob([file], { type }), "dataURL");
    if (!data.startsWith(`data:${type};base64,`)) return { ok: false, message: "Lecture de l'image impossible." };
    return { ok: true, file, preview: data };
  } catch {
    return { ok: false, message: "Lecture de l'image impossible." };
  }
}

/** PUT /api/workspace/avatar : fichier brut, recadre et re-encode par le serveur. */
export async function uploadWorkspaceAvatar(file: File): Promise<Outcome> {
  let result;
  try {
    result = await api.PUT("/api/workspace/avatar", {
      // Corps binaire tel quel (le schema decrit des octets).
      body: file as unknown as number[],
      bodySerializer: (b: unknown) => b as Blob,
      headers: { "Content-Type": "application/octet-stream" },
    });
  } catch {
    return { ok: false, message: UNREACHABLE };
  }
  if (result.data) return { ok: true };
  const { status } = result.response;
  if (status === 413) return { ok: false, message: "L'image dépasse 512 Ko." };
  if (status === 415 || status === 422) return { ok: false, message: serverMessage(result.error) ?? "Image refusée." };
  if (status === 429) return { ok: false, message: serverMessage(result.error) ?? "Trop d'envois d'image. Réessayez dans une minute." };
  if (status === 403 && errorCode(result.error) === "forbidden") return { ok: false, message: FORBIDDEN };
  return { ok: false, message: "Envoi de l'image impossible pour le moment. Réessayez." };
}

/** DELETE /api/workspace/avatar : retour a la pastille de couleur. */
export async function deleteWorkspaceAvatar(): Promise<Outcome> {
  try {
    const result = await api.DELETE("/api/workspace/avatar");
    if (result.response.ok) return { ok: true };
    if (result.response.status === 403 && errorCode(result.error) === "forbidden") return { ok: false, message: FORBIDDEN };
    return { ok: false, message: "Suppression de l'image impossible pour le moment. Réessayez." };
  } catch {
    return { ok: false, message: UNREACHABLE };
  }
}
