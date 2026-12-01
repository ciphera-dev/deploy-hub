import { useSyncExternalStore } from "react";

/** Couleurs du dashboard (`WorkspaceTheme` de l'API). */
export type ThemePreset = "default" | "ocean" | "aurore" | "braise" | "foret" | "mono" | "custom";
export interface WorkspaceTheme {
  preset: ThemePreset;
  colors?: string[] | null;
}

/** Prereglages de la maquette (prototypes/dashboard/Workspace.jsx, THEMES) : cinq lueurs chacun. */
export const PRESETS: { id: Exclude<ThemePreset, "custom">; name: string; colors: readonly string[] }[] = [
  { id: "default", name: "Par défaut", colors: ["#7c4dff", "#38bdf8", "#f97316", "#ec4899", "#22c08a"] },
  { id: "ocean", name: "Océan", colors: ["#2563eb", "#06b6d4", "#0ea5e9", "#6366f1", "#14b8a6"] },
  { id: "aurore", name: "Aurore", colors: ["#a855f7", "#ec4899", "#f472b6", "#8b5cf6", "#f0abfc"] },
  { id: "braise", name: "Braise", colors: ["#ef4444", "#f97316", "#f59e0b", "#dc2626", "#fb923c"] },
  { id: "foret", name: "Forêt", colors: ["#16a34a", "#22c55e", "#84cc16", "#10b981", "#65a30d"] },
  { id: "mono", name: "Sobre", colors: ["#71717a", "#a1a1aa", "#52525b", "#3f3f46", "#d4d4d8"] },
];

export const DEFAULT_THEME: WorkspaceTheme = { preset: "default" };
export const CUSTOM_DEFAULT: [string, string] = ["#7c4dff", "#f97316"];

/** Opacite de chaque lueur (maquette, A). */
const ALPHA = [0.28, 0.16, 0.22, 0.14, 0.1] as const;

const HEX = /^#[0-9a-f]{6}$/;

/** Meme regle que le serveur : `#rrggbb` en minuscules. */
export function isHexColor(value: unknown): value is string {
  return typeof value === "string" && HEX.test(value);
}

/** Cinq couleurs du theme ; tout theme invalide retombe sur le theme par defaut. */
export function themeColors(theme: WorkspaceTheme | null | undefined): readonly string[] {
  if (!theme || theme.preset === "default") return PRESETS[0]!.colors;
  if (theme.preset === "custom") {
    const [a, b] = theme.colors ?? [];
    return isHexColor(a) && isHexColor(b) ? [a, b, a, b, a] : PRESETS[0]!.colors;
  }
  return (PRESETS.find((p) => p.id === theme.preset) ?? PRESETS[0]!).colors;
}

/** `rgba(r,g,b,a)` d'une couleur deja validee (`#rrggbb`). */
export function rgba(hex: string, alpha: number): string {
  const n = Number.parseInt(hex.slice(1), 16);
  return `rgba(${(n >> 16) & 255},${(n >> 8) & 255},${n & 255},${alpha})`;
}

/**
 * Pose les lueurs du theme sur `el` en proprietes CSS (`--ws-glow-0` a `--ws-glow-4`), par le
 * CSSOM (`style.setProperty`) : ni balise `<style>`, ni chaine HTML (CSP `style-src 'self'`).
 * Chaque valeur est recalculee a partir d'entiers : aucune chaine recue n'est recopiee.
 */
export function applyTheme(el: HTMLElement, theme: WorkspaceTheme | null | undefined, alphas: readonly number[] = ALPHA): void {
  applyColors(el, themeColors(theme), alphas);
}

/** Variante de `applyTheme` pour des couleurs deja resolues ; une couleur invalide n'est pas posee. */
export function applyColors(el: HTMLElement, colors: readonly string[], alphas: readonly number[] = ALPHA): void {
  colors.forEach((c, i) => {
    if (isHexColor(c)) el.style.setProperty(`--ws-glow-${i}`, rgba(c, alphas[i] ?? 0.2));
  });
}

// Apercu en direct : theme montre tant que la fenetre « Modifier l'espace » est ouverte, rien
// n'est enregistre. `null` : le theme enregistre de l'espace.
let preview: WorkspaceTheme | null = null;
const listeners = new Set<() => void>();

export function setThemePreview(theme: WorkspaceTheme | null): void {
  preview = theme;
  listeners.forEach((f) => f());
}

export function useThemePreview(): WorkspaceTheme | null {
  return useSyncExternalStore(
    (f) => {
      listeners.add(f);
      return () => listeners.delete(f);
    },
    () => preview,
  );
}
