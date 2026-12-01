import type { CSSProperties } from "react";

/**
 * Colonnes d'une grille `.r-grid` (styles/responsive.css) : pistes du bureau,
 * du bureau etroit (< 1280 px), puis de la tablette (< 1024 px) et du mobile (< 768 px, une colonne par
 * defaut). Les valeurs passent par des variables CSS : la media query choisit.
 */
export function gridCols(desktop: string, { lg, md, sm }: { lg?: string; md?: string; sm?: string } = {}): CSSProperties {
  return { "--cols": desktop, ...(lg ? { "--cols-lg": lg } : {}), ...(md ? { "--cols-md": md } : {}), ...(sm ? { "--cols-sm": sm } : {}) } as CSSProperties;
}

/** Marges d'une page `.r-page` : bureau, et mobile si elles different du defaut (16 px 8 px 32 px). */
export function pagePad(desktop: string, sm?: string): CSSProperties {
  return { "--pad": desktop, ...(sm ? { "--pad-sm": sm } : {}) } as CSSProperties;
}

/** Largeur utile des lignes d'un tableau `.r-table` sur mobile (il defile alors dans sa carte). */
export function tableMin(px: number): CSSProperties {
  return { "--minw": `${px}px` } as CSSProperties;
}
