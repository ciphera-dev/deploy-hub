import { useEffect, useId, useRef, type KeyboardEvent } from "react";
import { createPortal } from "react-dom";

import { Button, Icon } from "@/design-system";

import { useUpdateWatch } from "./useUpdateWatch";
import type { Phase, Step } from "./watch";
import "./update.css";

interface UpdateOverlayProps {
  /** Version installee au moment de la demande. */
  from: string;
  /** Version demandee. */
  to: string;
  /** Avertissement renvoye par le serveur (202). */
  notice: string;
  /** Etape deja connue (reprise apres un rechargement). */
  step?: Step | null;
  /** Heure de la demande (ms), connue a la reprise. */
  startedAt?: number;
  onClose: () => void;
}

/** Etapes montrees pendant l'attente, dans l'ordre de l'updater. */
const STEPS: { label: string; states: Step[] }[] = [
  { label: "Téléchargement", states: ["requested", "downloading"] },
  { label: "Vérification", states: ["verifying"] },
  { label: "Sauvegarde", states: ["backing_up"] },
  { label: "Installation", states: ["installing"] },
  { label: "Redémarrage", states: ["restarting"] },
  { label: "Vérification de stabilité", states: ["stabilizing"] },
];

/** Annonce de chaque etape (region `role="status"` unique). */
const STEP_TEXT: Partial<Record<Step, string>> = {
  requested: "Mise à jour demandée, en attente de l'updater…",
  downloading: "Téléchargement de la release…",
  verifying: "Vérification de la release…",
  backing_up: "Sauvegarde de la base…",
  installing: "Installation de la nouvelle version…",
  restarting: "Redémarrage du panneau sur la nouvelle version…",
  stabilizing: "Vérification de la stabilité des services…",
};

/** Elements joignables au clavier dans `root`, dans l'ordre du document. */
function focusables(root: HTMLElement): HTMLElement[] {
  return Array.from(root.querySelectorAll<HTMLElement>('button:not([disabled]), a[href], input:not([disabled]), [tabindex]:not([tabindex="-1"])'));
}

/** Texte de la region d'annonce pour `phase`. */
function announce(phase: Phase, to: string): string {
  switch (phase.kind) {
    case "done":
      return `Ciphera est à jour : ${to}. Rechargement de la page…`;
    case "failed":
      return phase.rolledBack ? `La mise à jour a échoué, Ciphera est revenu à ${phase.current}.` : `La mise à jour a échoué, Ciphera est toujours en ${phase.current}.`;
    case "intervention":
      return "La mise à jour a échoué et le retour arrière n'a pas abouti : intervention nécessaire.";
    case "unreachable":
      return "Le serveur ne répond pas encore.";
    case "restarting":
      return "Le panneau redémarre sur la nouvelle version…";
    case "waiting":
      return (phase.step && STEP_TEXT[phase.step]) || "Mise à jour en cours…";
  }
}

/** Coche tracee a la fin (le trace est anime en CSS, fixe avec prefers-reduced-motion). */
function Check() {
  return (
    <svg width="26" height="26" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.4" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M5 12.5l4.5 4.5L19 7.5" />
    </svg>
  );
}

/** Liste des etapes : faites, en cours (`aria-current="step"`), a venir. */
function Steps({ current }: { current: Step }) {
  const at = STEPS.findIndex((s) => s.states.includes(current));
  return (
    <ol className="upd-steps" aria-label="Étapes de la mise à jour">
      {STEPS.map((s, i) => (
        <li key={s.label} className="upd-step" data-state={i < at ? "done" : i === at ? "current" : "todo"} aria-current={i === at ? "step" : undefined}>
          <span className="upd-step__dot" aria-hidden="true" />
          {s.label}
          {i < at && <span className="sr-only"> (terminée)</span>}
        </li>
      ))}
    </ol>
  );
}

/**
 * Attente d'une mise a jour, au-dessus de tout le panneau (portail, rendu par le shell : une
 * navigation ou un ecran d'erreur ne la demonte pas). Le reste de la page est inerte pendant ce
 * temps ; le focus reste dans la carte (Tab boucle sur ses boutons, un focus parti ailleurs y
 * revient). Une seule region `role="status"`, dont le texte change a chaque etape.
 */
export function UpdateOverlay({ from, to, notice, step, startedAt, onClose }: UpdateOverlayProps) {
  const { phase, retry } = useUpdateWatch(from, to, step ?? null, startedAt);
  const titleId = useId();
  const liveId = useId();
  const card = useRef<HTMLDivElement>(null);

  // Focus dans la carte a l'ouverture ; tout focus parti hors de la carte (fenetre de confirmation
  // qui rend le focus a son bouton, par exemple) y est ramene.
  useEffect(() => {
    const el = card.current;
    if (!el) return;
    el.focus();
    const keep = (e: FocusEvent) => {
      if (e.target instanceof Node && !el.contains(e.target)) el.focus();
    };
    document.addEventListener("focusin", keep);
    return () => document.removeEventListener("focusin", keep);
  }, []);
  // Bouton retire par un changement de phase : le focus revient sur la carte.
  useEffect(() => {
    const el = card.current;
    if (el && !el.contains(document.activeElement)) el.focus();
  }, [phase.kind]);

  const trap = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key !== "Tab" || !card.current) return;
    const items = focusables(card.current);
    const active = document.activeElement;
    if (items.length === 0) {
      e.preventDefault();
      return;
    }
    const first = items[0];
    const last = items[items.length - 1];
    if (e.shiftKey && (active === first || active === card.current)) {
      e.preventDefault();
      last.focus();
    } else if (!e.shiftKey && active === last) {
      e.preventDefault();
      first.focus();
    }
  };

  let mark = (
    <span className="upd-mark">
      <span className="upd-ring" />
    </span>
  );
  let details;
  if (phase.kind === "done") {
    mark = (
      <span className="upd-check">
        <Check />
      </span>
    );
  } else if (phase.kind === "failed") {
    mark = (
      <span className="upd-warn">
        <Icon name="TriangleExclamationPoint" size={24} />
      </span>
    );
    details = (
      <>
        {phase.detail && <p className="upd-small upd-cause">Cause : {phase.detail}</p>}
        <p className="upd-small">
          {phase.rolledBack
            ? "L'updater a remis les fichiers et la base sauvegardée juste avant la mise à jour : les modifications faites pendant l'opération sont perdues."
            : "Rien n'a été modifié sur le serveur."}
        </p>
        <p className="upd-small">
          Pour le détail, sur le serveur : <span className="upd-code">sudo journalctl -u ciphera-updater.service</span>. Une fois la cause corrigée, relancez la mise à jour depuis Paramètres › Général.
        </p>
        <div className="upd-actions">
          <Button variant="inverse" onClick={onClose}>
            Fermer
          </Button>
        </div>
      </>
    );
  } else if (phase.kind === "intervention") {
    mark = (
      <span className="upd-warn">
        <Icon name="TriangleExclamationPoint" size={24} />
      </span>
    );
    details = (
      <>
        <p className="upd-small">Version qui répond : {phase.serving}</p>
        {phase.detail && <p className="upd-small upd-cause">Cause : {phase.detail}</p>}
        <p className="upd-small">
          L'updater n'a pas pu remettre en place la version précédente et la sauvegarde de la base : vérifiez l'état du serveur avant toute autre opération. Le détail est dans <span className="upd-code">sudo journalctl -u ciphera-updater.service</span>, l'état des services dans <span className="upd-code">sudo systemctl status ciphera ciphera-updater</span>. Ne relancez pas de mise à jour avant d'avoir corrigé la cause.
        </p>
        <div className="upd-actions">
          <Button variant="inverse" onClick={onClose}>
            Fermer
          </Button>
        </div>
      </>
    );
  } else if (phase.kind === "unreachable") {
    mark = (
      <span className="upd-wait">
        <Icon name="WifiOff" size={22} />
      </span>
    );
    details = (
      <>
        <p className="upd-small">
          La mise à jour ou le retour à {from} peut être encore en cours. Réessayez dans un moment ; sur le serveur, <span className="upd-code">sudo systemctl status ciphera ciphera-updater</span> donne l'état des services.
        </p>
        <div className="upd-actions">
          <Button variant="inverse" icon="RefreshCw" onClick={retry}>
            Réessayer de joindre le serveur
          </Button>
          <Button onClick={onClose}>Fermer</Button>
        </div>
      </>
    );
  } else {
    const current = phase.kind === "waiting" ? phase.step : "restarting";
    details = (
      <>
        {current && <Steps current={current} />}
        <p className="upd-small">{notice}</p>
        <p className="upd-small">Gardez cette page ouverte : elle se recharge seule une fois la mise à jour terminée.</p>
      </>
    );
  }

  return createPortal(
    <div className="upd-overlay">
      <div ref={card} className="upd-card" role="dialog" aria-modal="true" aria-labelledby={titleId} aria-describedby={liveId} tabIndex={-1} onKeyDown={trap}>
        {mark}
        <h2 id={titleId} className="upd-title">
          Mise à jour vers {to}
        </h2>
        <p id={liveId} role="status" aria-live="polite" aria-atomic="true" className="upd-text" data-tone={phase.kind === "failed" || phase.kind === "intervention" ? "strong" : undefined}>
          {announce(phase, to)}
        </p>
        {details}
      </div>
    </div>,
    document.body,
  );
}
