import { useEffect, useId, useRef } from "react";
import { createPortal } from "react-dom";

import { Button, Icon } from "@/design-system";

import { useUpdateWatch } from "./useUpdateWatch";
import "./update.css";

interface UpdateOverlayProps {
  /** Version installee au moment de la demande. */
  from: string;
  /** Version demandee. */
  to: string;
  /** Avertissement renvoye par le serveur (202). */
  notice: string;
  onClose: () => void;
}

/** Coche tracee a la fin (le trace est anime en CSS, fixe avec prefers-reduced-motion). */
function Check() {
  return (
    <svg width="26" height="26" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.4" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M5 12.5l4.5 4.5L19 7.5" />
    </svg>
  );
}

/**
 * Attente d'une mise a jour, au-dessus de tout le panneau (portail : un ecran d'erreur de la page ne
 * la remplace pas pendant les coupures). Annonces dans une region `role="status"` (echec :
 * `role="alert"`) ; le focus est place sur la carte, ses boutons restent joignables au clavier.
 */
export function UpdateOverlay({ from, to, notice, onClose }: UpdateOverlayProps) {
  const { phase, retry } = useUpdateWatch(from, to);
  const titleId = useId();
  const card = useRef<HTMLDivElement>(null);
  useEffect(() => card.current?.focus(), []);

  let mark = (
    <span className="upd-mark">
      <span className="upd-ring" />
    </span>
  );
  let body;
  if (phase.kind === "done") {
    mark = (
      <span className="upd-check">
        <Check />
      </span>
    );
    body = (
      <p role="status" aria-live="polite" className="upd-text">
        Ciphera est à jour : {to}. Rechargement de la page…
      </p>
    );
  } else if (phase.kind === "failed") {
    mark = (
      <span className="upd-warn">
        <Icon name="TriangleExclamationPoint" size={24} />
      </span>
    );
    body = (
      <>
        <p role="alert" className="upd-text" style={{ color: "var(--text-strong)" }}>
          {phase.rolledBack ? `La mise à jour a échoué, Ciphera est revenu à ${phase.current}.` : `La mise à jour a échoué, Ciphera est toujours en ${phase.current}.`}
        </p>
        <p className="upd-small">
          {phase.rolledBack
            ? "L'updater a remis les fichiers et la base sauvegardée juste avant la mise à jour : les modifications faites pendant l'opération sont perdues."
            : "Rien n'a été modifié : la release n'a pas pu être téléchargée, vérifiée ou sauvegardée à temps."}
        </p>
        <p className="upd-small">
          Pour connaître la cause, sur le serveur : <span className="upd-code">sudo journalctl -u ciphera-updater.service</span>. Une fois la cause corrigée, relancez la mise à jour depuis cette page.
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
    body = (
      <>
        <p role="status" aria-live="polite" className="upd-text">
          Le serveur ne répond pas encore.
        </p>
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
    body = (
      <>
        <p role="status" aria-live="polite" className="upd-text">
          {phase.kind === "restarting" ? "Le panneau redémarre sur la nouvelle version…" : "Mise à jour en cours : téléchargement et vérification de la release…"}
        </p>
        <p className="upd-small">{notice}</p>
        <p className="upd-small">Gardez cette page ouverte : elle se recharge seule une fois la mise à jour terminée.</p>
      </>
    );
  }

  return createPortal(
    <div className="upd-overlay">
      <div ref={card} className="upd-card" role="dialog" aria-modal="true" aria-labelledby={titleId} tabIndex={-1}>
        {mark}
        <h2 id={titleId} className="upd-title">
          Mise à jour vers {to}
        </h2>
        {body}
      </div>
    </div>,
    document.body,
  );
}
