import { Dialog, RadioGroup } from "radix-ui";
import { useEffect, useId, useLayoutEffect, useRef, useState, type DragEvent, type RefObject } from "react";

import { Button, Icon } from "@/design-system";

import { deleteWorkspaceAvatar, pickImage, updateWorkspace, uploadWorkspaceAvatar, type UpdateWorkspace, type Workspace } from "./api";
import { applyColors, CUSTOM_DEFAULT, isHexColor, PRESETS, setThemePreview, themeColors, type WorkspaceTheme } from "./theme";
import { AVATAR_COLORS, gradClass, WorkspaceLogo } from "./WorkspaceLogo";

const MAX_NAME = 100;

type ImageChange = { kind: "keep" } | { kind: "new"; file: File; preview: string } | { kind: "remove" };

function sameTheme(a: WorkspaceTheme, b: WorkspaceTheme): boolean {
  if (a.preset !== b.preset) return false;
  if (a.preset !== "custom") return true;
  return (a.colors ?? []).join() === (b.colors ?? []).join();
}

/** Element dont les couleurs sont posees par le CSSOM (`applyTheme`), jamais par une chaine de style. */
function useThemeVars<T extends HTMLElement>(theme: WorkspaceTheme, alphas?: readonly number[]): RefObject<T | null> {
  const ref = useRef<T>(null);
  // Couleurs resolues (liste fermee ou #rrggbb valides), en une chaine : pas de nouvelle pose a chaque rendu.
  const key = themeColors(theme).join(",");
  useLayoutEffect(() => {
    if (ref.current) applyColors(ref.current, key.split(","), alphas);
  }, [key, alphas]);
  return ref;
}

const SWATCH_ALPHAS = [0.85, 0.6, 0.8, 0.6, 0.6] as const;

function ThemeSwatch({ theme }: { theme: WorkspaceTheme }) {
  const ref = useThemeVars<HTMLSpanElement>(theme, SWATCH_ALPHAS);
  return (
    <span ref={ref} className="ws-swatch">
      {theme.preset === "custom" && <Icon name="Pipette" size={13} color="#fff" className="ws-swatch__pipette" />}
    </span>
  );
}

function Banner({ theme, color, logo }: { theme: WorkspaceTheme; color: number; logo: string | null }) {
  const ref = useThemeVars<HTMLDivElement>(theme);
  return (
    <div className={`ws-modal__banner ${logo ? "ws-modal__banner--logo" : gradClass(color)}`}>
      {theme.preset !== "default" && !logo && <div ref={ref} className="ws-modal__banner-theme" />}
      {logo && <img className="ws-modal__banner-blur" src={logo} alt="" />}
      <div className="ws-modal__banner-dots" />
      <div className="ws-modal__banner-fade" />
    </div>
  );
}

export interface WorkspaceModalProps {
  workspace: Workspace;
  onClose: () => void;
  /** apres un enregistrement (complet ou partiel) : l'espace renvoye par PATCH, s'il y en a un */
  onSaved: (workspace?: Workspace) => void | Promise<void>;
  /** element qui reprend le focus a la fermeture */
  returnFocus?: RefObject<HTMLElement | null>;
}

/**
 * Fenetre « Modifier l'espace » (maquette dashboard/Workspace.jsx, WsModal) : nom, avatar
 * (image importee ou couleur) et couleurs du dashboard, avec apercu en direct sur le dashboard
 * derriere la fenetre. Rien n'est enregistre avant « Enregistrer » ; Annuler, Echap ou la
 * fermeture rendent le theme enregistre. « Depuis un lien » n'existe pas (aucune image externe).
 */
export function WorkspaceModal({ workspace, onClose, onSaved, returnFocus }: WorkspaceModalProps) {
  const ids = { name: useId(), file: useId(), error: useId(), left: useId(), right: useId() };
  const [name, setName] = useState(workspace.name);
  const [color, setColor] = useState(workspace.avatar_color);
  const saved: WorkspaceTheme = workspace.theme;
  const [theme, setTheme] = useState<WorkspaceTheme>(saved);
  const initialCustom: [string, string] = saved.preset === "custom" && saved.colors?.length === 2 && saved.colors.every(isHexColor) ? [saved.colors[0]!, saved.colors[1]!] : CUSTOM_DEFAULT;
  const [custom, setCustom] = useState<[string, string]>(initialCustom);
  const [image, setImage] = useState<ImageChange>({ kind: "keep" });
  const [drag, setDrag] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const fileRef = useRef<HTMLInputElement>(null);
  const nameRef = useRef<HTMLInputElement>(null);

  // Fenetre fermee (quelle que soit la facon) : fin de l'apercu.
  useEffect(() => () => setThemePreview(null), []);

  const logo = image.kind === "new" ? image.preview : image.kind === "remove" ? null : (workspace.avatar_url ?? null);

  const pickTheme = (t: WorkspaceTheme) => {
    setTheme(t);
    setThemePreview(t);
  };
  const setCustomColor = (index: 0 | 1, raw: string) => {
    const value = raw.toLowerCase();
    if (!isHexColor(value)) return;
    const next: [string, string] = index === 0 ? [value, custom[1]] : [custom[0], value];
    setCustom(next);
    pickTheme({ preset: "custom", colors: next });
  };

  const choose = async (file: File | undefined) => {
    if (!file) return;
    const picked = await pickImage(file);
    if (!picked.ok) {
      setError(picked.message);
      return;
    }
    setError(null);
    setImage({ kind: "new", file: picked.file, preview: picked.preview });
  };
  const onDrop = (e: DragEvent) => {
    e.preventDefault();
    setDrag(false);
    void choose(e.dataTransfer.files[0]);
  };

  const trimmed = name.trim();
  const save = async () => {
    if (!trimmed || saving) return;
    setSaving(true);
    setError(null);
    const body: UpdateWorkspace = {};
    if (trimmed !== workspace.name) body.name = trimmed;
    if (color !== workspace.avatar_color) body.avatar_color = color;
    if (!sameTheme(theme, saved)) body.theme = theme.preset === "custom" ? { preset: "custom", colors: [...custom] } : { preset: theme.preset };
    let updated: Workspace | undefined;
    if (Object.keys(body).length > 0) {
      const r = await updateWorkspace(body);
      if (!r.ok) {
        setSaving(false);
        setError(r.message);
        return;
      }
      updated = r.workspace;
    }
    const avatar = image.kind === "new" ? await uploadWorkspaceAvatar(image.file) : image.kind === "remove" ? await deleteWorkspaceAvatar() : { ok: true as const };
    await onSaved(updated);
    setSaving(false);
    if (!avatar.ok) {
      // Enregistrement partiel : Annuler ne defait plus le nom ni les couleurs, le dire.
      setError(updated ? `Nom et couleurs enregistrés. L'image n'a pas pu être enregistrée : ${avatar.message}` : avatar.message);
      return;
    }
    onClose();
  };
  // Pas de fermeture pendant l'enregistrement (X, overlay, Echap, Annuler) : la requete en vol
  // appliquerait son theme apres la restauration du theme enregistre.
  const close = () => {
    if (!saving) onClose();
  };

  const themeChoices = [...PRESETS.map((p) => ({ id: p.id, name: p.name })), { id: "custom" as const, name: "Personnalisé" }];
  const pickPreset = (id: string) => {
    if (id === "custom") pickTheme({ preset: "custom", colors: [...custom] });
    else {
      const preset = PRESETS.find((p) => p.id === id);
      if (preset) pickTheme({ preset: preset.id });
    }
  };

  return (
    <Dialog.Root open onOpenChange={(open) => { if (!open) close(); }}>
      <Dialog.Portal>
        <Dialog.Overlay className="ws-modal__overlay" />
        <Dialog.Content
          className="ws-modal"
          aria-describedby={undefined}
          onOpenAutoFocus={(e) => {
            e.preventDefault();
            nameRef.current?.focus();
          }}
          onCloseAutoFocus={(e) => {
            if (!returnFocus?.current) return;
            e.preventDefault();
            returnFocus.current.focus();
          }}
        >
          <Banner theme={theme} color={color} logo={logo} />
          <Dialog.Title className="ws-modal__eyebrow">Modifier l'espace</Dialog.Title>
          <Dialog.Close asChild>
            <button type="button" className="ws-modal__close" aria-label="Fermer" disabled={saving}>
              <Icon name="X" size={15} />
            </button>
          </Dialog.Close>

          <div className="ws-modal__identity">
            <button type="button" className="ws-modal__avatar" aria-label="Changer l'image de l'espace" onClick={() => fileRef.current?.click()}>
              <WorkspaceLogo name={trimmed || "?"} src={logo} color={color} size={72} />
              <span className="ws-modal__camera" aria-hidden="true">
                <Icon name="Camera" size={13} />
              </span>
            </button>
            <div className="ws-modal__who">
              <span className="ws-modal__name">{trimmed || "Sans nom"}</span>
              {workspace.slug && <span className="ws-modal__slug">{workspace.slug}</span>}
            </div>
          </div>

          <div className="ws-modal__body">
            <div className="ws-field">
              <label className="ws-label" htmlFor={ids.name}>
                Nom de l'espace
              </label>
              <input
                ref={nameRef}
                id={ids.name}
                className="ws-input"
                value={name}
                maxLength={MAX_NAME}
                autoComplete="off"
                aria-invalid={trimmed ? undefined : true}
                onChange={(e) => setName(e.target.value)}
              />
            </div>

            <div className="ws-field">
              <div className="ws-field__head">
                <span className="ws-label" id={ids.file}>
                  Avatar de l'espace
                </span>
                {logo && (
                  <button type="button" className="ws-link" onClick={() => setImage(workspace.avatar_url ? { kind: "remove" } : { kind: "keep" })}>
                    <Icon name="Trash" size={12} />
                    Retirer
                  </button>
                )}
              </div>
              <button
                type="button"
                className="ws-drop"
                data-drag={drag ? "true" : undefined}
                aria-describedby={ids.file}
                onClick={() => fileRef.current?.click()}
                onDragOver={(e) => {
                  e.preventDefault();
                  setDrag(true);
                }}
                onDragLeave={() => setDrag(false)}
                onDrop={onDrop}
              >
                <span className="ws-drop__icon">
                  <Icon name="ImageUp" size={18} />
                </span>
                <span className="ws-drop__text">
                  <span className="ws-drop__title">{drag ? "Déposez l'image" : "Glissez une image ou parcourez"}</span>
                  <span className="ws-drop__hint">PNG, JPG ou WebP · 512 Ko max · 256 × 256 px conseillé</span>
                </span>
                <span className="ws-drop__browse">Parcourir</span>
              </button>
              <input
                ref={fileRef}
                type="file"
                hidden
                aria-label="Choisir une image"
                accept="image/png,image/jpeg,image/webp"
                onChange={(e) => {
                  void choose(e.target.files?.[0]);
                  e.target.value = "";
                }}
              />
              {!logo && (
                <div className="ws-colors">
                  <span className="ws-colors__label" aria-hidden="true">
                    Ou une couleur
                  </span>
                  {/* Groupe radio (Radix) : un seul arret de tabulation, fleches pour changer. */}
                  <RadioGroup.Root className="ws-colors__group" aria-label="Couleur de l'avatar" orientation="horizontal" value={String(color)} onValueChange={(v) => setColor(Number(v))}>
                    {Array.from({ length: AVATAR_COLORS }, (_, i) => (
                      <RadioGroup.Item key={i} value={String(i)} aria-label={`Couleur ${i + 1}`} className={`ws-color ${gradClass(i)}`} />
                    ))}
                  </RadioGroup.Root>
                </div>
              )}
            </div>

            <div className="ws-field">
              <div className="ws-field__head">
                <span className="ws-label">Couleurs du dashboard</span>
                {theme.preset !== "default" && (
                  <button type="button" className="ws-link" onClick={() => pickTheme({ preset: "default" })}>
                    <Icon name="RotateCcw" size={12} />
                    Par défaut
                  </button>
                )}
              </div>
              <RadioGroup.Root className="ws-themes" aria-label="Couleurs du dashboard" value={theme.preset} onValueChange={pickPreset}>
                {themeChoices.map((p) => {
                  const t: WorkspaceTheme = p.id === "custom" ? { preset: "custom", colors: [...custom] } : { preset: p.id };
                  const on = theme.preset === p.id;
                  return (
                    <RadioGroup.Item key={p.id} value={p.id} className="ws-theme">
                      <ThemeSwatch theme={t} />
                      <span className="ws-theme__name">
                        {on && <Icon name="Check" size={11} />}
                        {p.name}
                      </span>
                    </RadioGroup.Item>
                  );
                })}
              </RadioGroup.Root>
              {theme.preset === "custom" && (
                <div className="ws-custom">
                  {([0, 1] as const).map((i) => (
                    <label key={i} className="ws-custom__field" htmlFor={i === 0 ? ids.left : ids.right}>
                      <span className="ws-custom__label">{i === 0 ? "Couleur gauche" : "Couleur droite"}</span>
                      <span className="ws-custom__hex">{custom[i]}</span>
                      <span className="ws-custom__chip">
                        <CustomChip color={custom[i]} />
                        <input id={i === 0 ? ids.left : ids.right} type="color" value={custom[i]} onChange={(e) => setCustomColor(i, e.target.value)} />
                      </span>
                    </label>
                  ))}
                </div>
              )}
              <span className="ws-hint">Aperçu en direct sur le dashboard derrière cette fenêtre.</span>
            </div>

            {error && (
              <p id={ids.error} role="alert" className="ws-error">
                {error}
              </p>
            )}
          </div>

          <div className="ws-modal__footer">
            <span className="ws-modal__visibility">
              <Icon name="Users" size={13} />
              Visible par tous les membres
            </span>
            <Button disabled={saving} onClick={close}>
              Annuler
            </Button>
            <Button variant="inverse" disabled={!trimmed || saving} onClick={() => void save()}>
              {saving ? "Enregistrement…" : "Enregistrer"}
            </Button>
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

/** Pastille de la couleur personnalisee (CSSOM). */
function CustomChip({ color }: { color: string }) {
  const ref = useRef<HTMLSpanElement>(null);
  useLayoutEffect(() => {
    if (ref.current && isHexColor(color)) ref.current.style.setProperty("--ws-chip", color);
  }, [color]);
  return <span ref={ref} className="ws-custom__swatch" aria-hidden="true" />;
}
