import { useState, type CSSProperties } from "react";

import { useToast } from "@/design-system";
import type { Project } from "@/features/projects/api";
import { StepUpDialog } from "@/features/servers/ServerActions";
import type { Server } from "@/features/servers/api";

import { useMoveEnvironment, type EnvironmentView } from "./api";
import { defaultServer, ServerField, serverUnavailable, useServerChoices } from "./ServerField";
import "./environments.css";

// « Déplacer » (administrateur et propriétaire, D5) : choix du nouveau serveur
// (le serveur actuel n'est pas proposé ; ceux qui ne peuvent pas recevoir
// l'environnement restent visibles, grisés, avec leur raison), encadré qui dit
// ce qui se passe, puis confirmation renforcée. Le mot de passe ne vit que dans
// l'état de la fenêtre (appel direct, sans cache de react-query).

const box: CSSProperties = { margin: 0, padding: "10px 14px", borderRadius: "var(--radius-lg)", border: "1px solid var(--border-default)", font: "400 12px/1.5 var(--font-sans)", color: "var(--text-body)" };

/** Adresses que les domaines devront viser, lisibles dans une phrase. */
export function targetIps(server: Pick<Server, "public_ipv4" | "public_ipv6"> | undefined): string {
  const ips = [server?.public_ipv4, server?.public_ipv6].filter((ip): ip is string => !!ip);
  return ips.length ? ips.join(" et ") : "l'IP publique de ce serveur (à renseigner sur sa page)";
}

export function MoveEnvironmentModal({ project, env, onClose }: { project: Project; env: EnvironmentView; onClose: () => void }) {
  const { flash } = useToast();
  const move = useMoveEnvironment(project.id);
  const servers = useServerChoices();
  const [serverId, setServerId] = useState("");
  const others = (servers.data ?? []).filter((s) => s.id !== env.server?.id);
  const effServer = serverId || defaultServer(others);
  const chosen = others.find((s) => s.id === effServer);
  const ready = !!chosen && !serverUnavailable(chosen);

  return (
    <StepUpDialog
      title={`Déplacer ${env.name}`}
      description="Choisissez le serveur qui accueillera cet environnement."
      action="Déplacer"
      icon="ArrowRightLeft"
      ready={ready}
      run={async (stepUp) => {
        const result = await move(env.name, effServer, stepUp);
        return result.ok ? null : result;
      }}
      onClose={onClose}
      onDone={() => {
        onClose();
        flash(`Déplacement de ${env.name} démarré`);
      }}
    >
      {servers.isPending ? (
        <span role="status" className="env-note">
          Lecture des serveurs…
        </span>
      ) : servers.data ? (
        others.length ? (
          <ServerField servers={others} value={effServer} onChange={setServerId} />
        ) : (
          <span role="alert" className="env-note">
            Aucun autre serveur : ajoutez-en un depuis la page Serveurs.
          </span>
        )
      ) : (
        <span role="alert" className="env-note">
          Liste des serveurs indisponible pour le moment.
        </span>
      )}
      <p role="note" style={box}>
        Un déploiement est lancé sur le nouveau serveur. L'ancien continue à servir jusqu'à ce que vous terminiez. Les données des volumes ne sont pas copiées. Après le déplacement, faites pointer vos domaines vers {targetIps(chosen)}.
      </p>
    </StepUpDialog>
  );
}
