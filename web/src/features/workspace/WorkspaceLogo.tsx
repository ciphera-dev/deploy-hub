/** Pastilles de l'avatar sans image (maquette, GR) : classes `ws-grad-0` a `ws-grad-3`. */
export const AVATAR_COLORS = 4;

export function gradClass(color: number | undefined): string {
  const n = Number.isInteger(color) && color! >= 0 && color! < AVATAR_COLORS ? color! : 0;
  return `ws-grad-${n}`;
}

export interface WorkspaceLogoProps {
  name: string;
  /** URL de l'image (meme origine ou `data:` d'apercu) */
  src?: string | null;
  color?: number;
  size?: number;
  /** initiale affichee au-dela de 20 px (comme la maquette) */
  initial?: boolean;
}

/** Logo carre arrondi de l'espace : image, sinon pastille de couleur et initiale. */
export function WorkspaceLogo({ name, src, color, size = 18, initial = size > 20 }: WorkspaceLogoProps) {
  const radius = Math.round(size * 0.3);
  if (src) return <img className="ws-logo" src={src} alt="" width={size} height={size} style={{ width: size, height: size, borderRadius: radius }} />;
  return (
    <span className={`ws-logo ${gradClass(color)}`} aria-hidden="true" style={{ width: size, height: size, borderRadius: radius, fontSize: Math.round(size * 0.45) }}>
      {initial ? (name.trim()[0] ?? "?").toUpperCase() : null}
    </span>
  );
}
