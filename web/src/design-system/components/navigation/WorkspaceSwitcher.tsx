import { useState, type ButtonHTMLAttributes, type CSSProperties, type MouseEvent, type ReactNode, type Ref } from "react";
import { Icon } from "../core/Icon";

export interface WorkspaceSwitcherProps extends Omit<ButtonHTMLAttributes<HTMLButtonElement>, "style" | "onClick" | "name"> {
  name?: string;
  /** avatar seul */
  collapsed?: boolean;
  /** logo de l'espace (pastille de la marque par defaut) */
  logo?: ReactNode;
  onClick?: (e: MouseEvent<HTMLButtonElement>) => void;
  style?: CSSProperties;
  ref?: Ref<HTMLButtonElement>;
}

/** Largeur maximale de la pilule : au-dela, le nom est tronque (nom complet en infobulle). */
const MAX_WIDTH = 240;

/**
 * Pilule compacte (maquette dashboard/Workspace.jsx) : elle prend la largeur de son contenu,
 * jamais celle de l'en-tete qui la contient. Declencheur du menu « Espaces » quand `onClick`
 * est fourni (directement ou par un `asChild` de Radix) ; inactive sinon.
 */
export function WorkspaceSwitcher({ name = "Ciphera", collapsed = false, logo, onClick, style, ref, onMouseEnter, onMouseLeave, ...rest }: WorkspaceSwitcherProps) {
  const [h, setH] = useState(false);
  return (
    <button
      ref={ref}
      type="button"
      title={onClick ? name : `${name} : changement d'espace bientôt disponible`}
      aria-label={name}
      aria-disabled={onClick ? undefined : true}
      {...rest}
      onClick={onClick}
      onMouseEnter={(e) => {
        setH(true);
        onMouseEnter?.(e);
      }}
      onMouseLeave={(e) => {
        setH(false);
        onMouseLeave?.(e);
      }}
      style={{
        display: "flex",
        alignItems: "center",
        justifyContent: "center",
        gap: 8,
        flex: "0 1 auto",
        width: "fit-content",
        maxWidth: MAX_WIDTH,
        minWidth: 0,
        height: 30,
        padding: collapsed ? "0 6px" : "0 10px 0 6px",
        borderRadius: 99,
        background: h ? "rgba(10,10,14,.7)" : "var(--glass-bg)",
        backdropFilter: "blur(10px)",
        WebkitBackdropFilter: "blur(10px)",
        border: "1px solid var(--glass-border)",
        color: "var(--text-strong)",
        font: "500 12px/1 var(--font-sans)",
        cursor: onClick ? "pointer" : "default",
        ...style,
      }}
    >
      {logo ?? <span style={{ width: 18, height: 18, borderRadius: 99, background: "var(--grad-brand)", flex: "none" }} />}
      {!collapsed && (
        <>
          <span style={{ minWidth: 0, overflow: "hidden", textOverflow: "ellipsis", textAlign: "left", whiteSpace: "nowrap" }}>{name}</span>
          <Icon name="ChevronsUpDown" size={12} color="var(--text-subtle)" />
        </>
      )}
    </button>
  );
}
