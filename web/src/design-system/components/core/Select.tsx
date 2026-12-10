import type { CSSProperties } from "react";
import { Select as UiSelect, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Badge } from "./Badge";
import { Icon, type IconName } from "./Icon";

/** Option enrichie : indication discrete et badge a droite du libelle. */
export interface SelectOption {
  value: string;
  /** libelle affiche (defaut : `value`) */
  label?: string;
  /** indication courte, dans la liste seulement (ex. "port 3000 · build") */
  hint?: string;
  /** badge, dans la liste et le declencheur (ex. "Recommandé") */
  badge?: string;
  /** option d'action (ex. "Autre…") : police sans empattement, meme avec `mono` */
  action?: boolean;
  /** option visible mais non selectionnable (la raison va dans `hint` ou `badge`) */
  disabled?: boolean;
}

export interface SelectProps {
  options?: string[];
  /** options enrichies (remplacent `options`) */
  items?: SelectOption[];
  value?: string;
  onChange?: (v: string) => void;
  /** icone lucide en tete (ex. "Calendar") */
  icon?: IconName;
  /** sans bordure, pour l'usage dans un ButtonGroup */
  bare?: boolean;
  /** texte affiche sans valeur choisie (avec `items`) */
  placeholder?: string;
  /** police Geist Mono pour les libelles (chemins, noms techniques) */
  mono?: boolean;
  /** nom accessible du declencheur */
  ariaLabel?: string;
  /** id de l'element qui nomme le declencheur (prioritaire sur `ariaLabel`) */
  ariaLabelledBy?: string;
  /** ids des elements qui decrivent le declencheur (note, message) */
  ariaDescribedBy?: string;
  style?: CSSProperties;
}

export function Select({ options = [], items, value, onChange, icon, bare = false, placeholder, mono = false, ariaLabel, ariaLabelledBy, ariaDescribedBy, style }: SelectProps) {
  const list: SelectOption[] = items ?? options.map((o) => ({ value: o }));
  const cur = items ? (value ?? "") : (value ?? options[0] ?? "");
  const badge = list.find((o) => o.value === cur)?.badge;
  const full = Boolean(style && style.width);
  const font = mono ? "var(--font-mono)" : "var(--font-sans)";
  // Colonne de badge commune : les indications restent alignees d'une ligne a l'autre.
  const badgeColumn = list.some((o) => o.badge);
  const rich = badgeColumn || list.some((o) => o.hint);
  return (
    <div style={{ position: "relative", display: "inline-flex", ...style }}>
      <UiSelect value={cur} onValueChange={(v) => onChange?.(v)}>
        <SelectTrigger
          aria-label={ariaLabelledBy ? undefined : ariaLabel}
          aria-labelledby={ariaLabelledBy}
          aria-describedby={ariaDescribedBy}
          className="hover:!bg-[var(--surface-control-hover)] [&>svg:last-child]:!size-[13px] [&>svg:last-child]:!opacity-100 [&>svg:last-child]:!text-[color:var(--text-muted)]"
          style={{
            display: "inline-flex",
            alignItems: "center",
            justifyContent: "flex-start",
            gap: 7,
            width: full ? "100%" : undefined,
            height: style?.height ?? 32,
            padding: "0 10px",
            borderRadius: "var(--radius-md)",
            background: bare ? "transparent" : "var(--surface-control)",
            border: bare ? "1px solid transparent" : "1px solid var(--border-strong)",
            boxShadow: bare ? "none" : "var(--shadow-control)",
            color: "var(--text-body)",
            font: `500 13px/1 ${font}`,
            cursor: "pointer",
            whiteSpace: "nowrap",
          }}
        >
          {icon && <Icon name={icon} size={14} className="size-[14px]" />}
          <span style={{ flex: full ? 1 : undefined, minWidth: 0, textAlign: "left", overflow: "hidden", textOverflow: "ellipsis", color: cur ? undefined : "var(--text-faint)" }}>
            <SelectValue placeholder={placeholder} />
          </span>
          {badge && <Badge style={{ height: 18 }}>{badge}</Badge>}
        </SelectTrigger>
        <SelectContent
          position="popper"
          sideOffset={4}
          style={{ zIndex: 1000, maxHeight: 280, maxWidth: "calc(100vw - 32px)", padding: 4, background: "var(--surface-tooltip)", border: 0, borderRadius: "var(--radius-lg)", boxShadow: "var(--shadow-tooltip)", color: "var(--text-body)" }}
        >
          {list.map((o) => (
            <SelectItem
              key={o.value}
              value={o.value}
              disabled={o.disabled}
              // Option désactivée : pas d'opacité de 50 % héritée (la raison reste lisible), libellé
              // estompé seul, curseur « interdit » visible (le clic reste ignoré par Radix).
              className="data-[highlighted]:!bg-[var(--surface-control-hover)] data-[disabled]:!opacity-100 data-[disabled]:!pointer-events-auto"
              aside={
                o.hint || o.badge ? (
                  <span style={{ display: "inline-flex", alignItems: "center", gap: 8, marginLeft: "auto", paddingLeft: 16, minWidth: 0, overflow: "hidden" }}>
                    {o.hint && (
                      <span title={o.hint} style={{ minWidth: 0, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap", font: "400 12px/1.2 var(--font-sans)", color: "var(--text-subtle)" }}>
                        {o.hint}
                      </span>
                    )}
                    {badgeColumn && <span style={{ display: "inline-flex", justifyContent: "flex-end", minWidth: 88, flexShrink: 0 }}>{o.badge && <Badge style={{ height: 18 }}>{o.badge}</Badge>}</span>}
                  </span>
                ) : undefined
              }
              style={{ padding: "7px 8px", paddingRight: rich ? 28 : 8, borderRadius: 6, font: `400 13px/1.2 ${o.action ? "var(--font-sans)" : font}`, color: o.disabled ? "var(--text-faint)" : o.value === cur ? "var(--text-strong)" : "var(--text-muted)", background: o.value === cur ? "var(--surface-selected)" : "transparent", cursor: o.disabled ? "not-allowed" : "pointer", whiteSpace: "nowrap" }}
            >
              {o.label ?? o.value}
            </SelectItem>
          ))}
        </SelectContent>
      </UiSelect>
    </div>
  );
}
