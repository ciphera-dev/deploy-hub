import { useState } from "react";

import { TextField, useToast } from "@/design-system";
import type { Project } from "@/features/projects/api";
import { StepUpDialog } from "@/features/servers/ServerActions";

import { PRODUCTION, useDeleteEnvironment, type EnvironmentView } from "./api";
import { useEnvironment } from "./useEnvironment";
import "./environments.css";

// « Supprimer » un environnement autre que production (administrateur et
// propriétaire, D5) : saisie du nom exact, case « volumes » décochée par défaut
// (D6), puis confirmation renforcée. Aucun champ n'est gardé ailleurs que dans
// l'état de la fenêtre.

export function DeleteEnvironmentModal({ project, env, onClose }: { project: Project; env: EnvironmentView; onClose: () => void }) {
  const { flash } = useToast();
  const remove = useDeleteEnvironment(project.id);
  const current = useEnvironment();
  const [typed, setTyped] = useState("");
  const [purge, setPurge] = useState(false);
  return (
    <StepUpDialog
      title={`Supprimer ${env.name} ?`}
      description="Cette action est définitive. L'environnement est retiré de chaque serveur où il a tourné ; ses domaines, services, variables et déploiements sont supprimés."
      action="Supprimer"
      icon="Trash"
      danger
      ready={typed === env.name}
      run={async (stepUp) => {
        const result = await remove(env.name, purge, stepUp);
        return result.ok ? null : result;
      }}
      onClose={onClose}
      onDone={() => {
        onClose();
        // L'environnement supprimé était celui de l'URL : retour sur production.
        if (current.env === env.name) current.setEnv(PRODUCTION);
        flash(`Environnement ${env.name} supprimé`);
      }}
    >
      <TextField label="Nom de l'environnement" mono autoComplete="off" placeholder={env.name} value={typed} onChange={setTyped} hint={`Saisissez « ${env.name} » pour confirmer.`} />
      <label className="env-check">
        <input type="checkbox" checked={purge} onChange={(e) => setPurge(e.target.checked)} />
        <span>
          Supprimer aussi les volumes (données)
          <span className="env-check__hint">{purge ? "Les données enregistrées par ses services sont effacées de chaque serveur, définitivement." : "Les volumes restent sur les serveurs où l'environnement a tourné."}</span>
        </span>
      </label>
    </StepUpDialog>
  );
}
