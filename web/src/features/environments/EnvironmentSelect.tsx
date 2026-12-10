import { useId, useState } from "react";

import { Select, type SelectOption } from "@/design-system";
import type { Project } from "@/features/projects/api";
import { useCanWriteProjects } from "@/features/projects/overview/ProjectServices";

import { serverBadge, useEnvironments } from "./api";
import { NewEnvironmentModal } from "./NewEnvironmentModal";
import { useEnvironment } from "./useEnvironment";
import "./environments.css";

// Selecteur d'environnement de l'en-tete d'un projet : nom, serveur et pastille
// (hors ligne, drainage, en deplacement) ; « Nouvel environnement… » pour les
// roles qui ont Projects:Write. Le choix vit dans l'URL (`?env=`), partage par
// tous les onglets. Liste deroulante du design system : fleches, Entree, Echap,
// saisie de la premiere lettre.

/** Valeur reservee de l'option « Nouvel environnement… » (jamais un nom valide). */
const NEW = "\u0000nouveau";

export function EnvironmentSelect({ project }: { project: Project }) {
  const { env, setEnv } = useEnvironment();
  const query = useEnvironments(project.id);
  const canCreate = useCanWriteProjects();
  const [creating, setCreating] = useState(false);
  const noteId = useId();
  const views = query.data?.length ? query.data : null;
  const items: SelectOption[] = views
    ? views.map((e) => ({ value: e.name, hint: e.server?.name, badge: serverBadge(e) ?? undefined }))
    : project.environments.map((e) => ({ value: e.name }));
  if (canCreate) items.push({ value: NEW, label: "Nouvel environnement…", action: true });
  return (
    <>
      <Select ariaLabel="Environnement" ariaDescribedBy={query.data === null ? noteId : undefined} items={items} value={env} mono onChange={(v) => (v === NEW ? setCreating(true) : setEnv(v))} style={{ maxWidth: "100%" }} />
      {query.data === null && (
        <span id={noteId} className="env-unknown">
          État des serveurs indisponible
        </span>
      )}
      {creating && (
        <NewEnvironmentModal
          project={project}
          environments={views ?? []}
          onClose={() => setCreating(false)}
          onOpen={(name) => {
            setCreating(false);
            setEnv(name);
          }}
        />
      )}
    </>
  );
}
