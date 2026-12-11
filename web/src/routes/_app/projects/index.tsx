import { createFileRoute, useNavigate } from "@tanstack/react-router";

import { envSearch, validateEnvFilter } from "@/features/environments/useEnvironment";
import { ProjectsList } from "@/features/projects/ProjectsList";

// `?env=` : filtre d'environnement de la liste, gardé au rechargement.
export const Route = createFileRoute("/_app/projects/")({
  staticData: { title: "Projets" },
  validateSearch: validateEnvFilter,
  component: ProjectsPage,
});

function ProjectsPage() {
  const navigate = useNavigate();
  const { env } = Route.useSearch();
  return (
    <ProjectsList
      envFilter={env}
      // Remplace l'entrée d'historique : le retour arrière quitte la liste au lieu de parcourir les onglets.
      onEnvFilter={(next) => void navigate({ to: "/projects", search: next ? { env: next } : {}, replace: true })}
      open={(projectId, target) => void navigate({ to: "/projects/$projectId", params: { projectId }, search: target ? envSearch(target) : {} })}
      openDeployment={(deploymentId) => void navigate({ to: "/deployments/$deploymentId", params: { deploymentId } })}
    />
  );
}
