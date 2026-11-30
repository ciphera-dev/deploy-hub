import { useId, type CSSProperties } from "react";

import { Select, TextField, type SelectOption } from "@/design-system";

/** Valeur reservee de l'option « Autre… » (jamais un chemin, une branche ni un service valides). */
const OTHER = "\u0000autre";

export type ScanStatus =
  /** detection indisponible (GitHub non connecte) : saisie libre seule */
  | { kind: "off" }
  | { kind: "loading"; message: string }
  | { kind: "error"; message: string }
  | { kind: "empty"; message: string }
  | { kind: "ready"; note?: string };

export interface ScanFieldProps {
  label: string;
  status: ScanStatus;
  items: SelectOption[];
  value: string;
  onChange: (v: string) => void;
  /** saisie libre choisie par l'utilisateur (« Autre… ») */
  manual: boolean;
  onManual: (manual: boolean) => void;
  placeholder?: string;
  /** indication du champ libre quand la detection est indisponible */
  hint?: string;
  /** sortie du champ libre (ex. lancer la detection sans attendre) */
  onBlur?: () => void;
  style?: CSSProperties;
}

const note: CSSProperties = { font: "400 11px/1.4 var(--font-sans)", color: "var(--text-faint)" };
const link: CSSProperties = { padding: 0, border: 0, background: "transparent", color: "var(--text-muted)", font: "500 11px/1.4 var(--font-sans)", textDecoration: "underline", cursor: "pointer" };

/**
 * Liste deroulante alimentee par la detection du depot, avec saisie libre de secours :
 * option « Autre… », ou champ texte d'office pendant le chargement, sans resultat ou en erreur.
 */
export function ScanField({ label, status, items, value, onChange, manual, onManual, placeholder, hint, onBlur, style }: ScanFieldProps) {
  const id = useId();
  const labelId = id + "-label";
  const noteId = id + "-note";
  if (status.kind === "ready" && !manual) {
    return (
      <div style={{ display: "flex", flexDirection: "column", gap: 8, minWidth: 0, ...style }}>
        <span id={labelId} style={{ font: "400 12px/1 var(--font-sans)", color: "var(--text-muted)" }}>
          {label}
        </span>
        <Select
          ariaLabel={label}
          ariaLabelledBy={labelId}
          ariaDescribedBy={status.note ? noteId : undefined}
          mono
          items={[...items, { value: OTHER, label: "Autre…", action: true }]}
          value={value}
          placeholder={placeholder}
          onChange={(v) => (v === OTHER ? onManual(true) : onChange(v))}
          style={{ width: "100%", height: 36 }}
        />
        {status.note && (
          <span id={noteId} style={note}>
            {status.note}
          </span>
        )}
      </div>
    );
  }
  const message = status.kind === "off" ? hint : status.kind === "ready" ? undefined : status.message;
  // Saisie pendant la detection : la valeur tapee devient le choix de l'utilisateur,
  // jamais remplacee par la valeur proposee quand la liste arrive.
  const type = (v: string) => {
    if (status.kind !== "off" && !manual) onManual(true);
    onChange(v);
  };
  return (
    <div onBlur={onBlur} style={{ display: "flex", flexDirection: "column", gap: 6, minWidth: 0, ...style }}>
      <TextField label={label} mono value={value} onChange={type} placeholder={placeholder} hint={message} />
      {status.kind === "ready" && (
        <span>
          <button type="button" style={link} onClick={() => onManual(false)}>
            Choisir dans la liste
          </button>
        </span>
      )}
    </div>
  );
}
