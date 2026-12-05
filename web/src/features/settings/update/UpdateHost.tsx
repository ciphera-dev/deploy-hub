import { useQueryClient } from "@tanstack/react-query";
import { useEffect } from "react";

import { SYSTEM_VERSION_PREFIX } from "../api";
import { UpdateOverlay } from "./UpdateOverlay";
import { listenOtherTabs, runningUpdate, useRunningUpdate } from "./update-store";
import { useUpdateInfo } from "./useUpdateAvailable";
import { isFinalStep } from "./watch";

/** Avertissement d'une attente reprise (rechargement, autre onglet) : celui du 202 n'est plus connu. */
export const RESUMED_NOTICE =
  "Une mise à jour demandée depuis le panneau est en cours sur le serveur. En cas d'échec, Ciphera revient automatiquement à la version précédente et restaure la base sauvegardée juste avant la mise à jour.";

/**
 * Ecran d'attente d'une mise a jour, rendu par le shell au-dessus de tout le reste (une navigation
 * ou un ecran d'erreur ne le demonte pas). Reprend l'attente apres un rechargement ou dans un
 * second onglet : avancement `update_status` non final et recent (le serveur ignore un avancement
 * perime), ou annonce d'un autre onglet.
 */
export function UpdateHost() {
  const client = useQueryClient();
  const running = useRunningUpdate();
  const info = useUpdateInfo();
  const progress = info?.update_status;

  useEffect(() => listenOtherTabs(), []);
  useEffect(() => {
    if (progress && !isFinalStep(progress.state) && !runningUpdate.get()) {
      // Delai de repli compte depuis la demande, pas depuis le rechargement.
      runningUpdate.start({ from: progress.from, to: progress.version, notice: RESUMED_NOTICE, step: progress.state, startedAt: progress.requested_at * 1000 }, { broadcast: false });
    }
  }, [progress]);
  // Shell demonte (deconnexion, changement d'arbre) : l'attente s'arrete avec lui.
  useEffect(() => () => runningUpdate.stop(), []);

  if (!running) return null;
  return (
    <UpdateOverlay
      key={running.to}
      from={running.from}
      to={running.to}
      notice={running.notice}
      step={running.step}
      startedAt={running.startedAt}
      onClose={() => {
        runningUpdate.stop();
        void client.invalidateQueries({ queryKey: SYSTEM_VERSION_PREFIX });
        // Focus rendu a l'action de mise a jour si elle est visible et active (sinon au contenu
        // principal) : jamais sur un bouton desactive, qui le perdrait.
        setTimeout(() => (document.querySelector<HTMLElement>("[data-update-action]:not([disabled])") ?? document.querySelector<HTMLElement>("main"))?.focus(), 0);
      }}
    />
  );
}
