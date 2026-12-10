import { useQuery } from "@tanstack/react-query";
import { createFileRoute, Link, Outlet } from "@tanstack/react-router";

import { KEEP_PAGE_ON_REFETCH_ERROR } from "@/app/query-client";
import { POLL_MS } from "@/features/deployments/api";
import { validateEnvSearch } from "@/features/environments/useEnvironment";
import { fetchProject, projectQueryKey } from "@/features/projects/api";
import { ProjectDetail } from "@/features/projects/ProjectDetail";
import { ApiError } from "@/lib/api/errors";
import { pagePad } from "@/lib/responsive";

// Pas de titre statique : ProjectDetail porte son propre en-tete. `?env=` :
// environnement choisi (production sans parametre), lu par tous les onglets.
export const Route = createFileRoute("/_app/projects/$projectId")({
  validateSearch: validateEnvSearch,
  component: ProjectLayout,
});

function ProjectLayout() {
  const { projectId } = Route.useParams();
  // Relu tant qu'un déploiement est en cours : l'en-tête passe en ligne ou en échec sans recharger.
  // Une relecture en échec garde la page affichée.
  const project = useQuery({ queryKey: projectQueryKey(projectId), queryFn: () => fetchProject(projectId), meta: KEEP_PAGE_ON_REFETCH_ERROR, refetchInterval: (q) => (q.state.data?.status === "building" ? POLL_MS : false) });
  if (project.isPending) return null;
  if (!project.data) {
    const missing = project.error instanceof ApiError && project.error.status === 404;
    return (
      <div className="r-page" style={{ ...pagePad("24px 32px"), display: "flex", flexDirection: "column", gap: 12, font: "400 13px/1.5 var(--font-sans)", color: "var(--text-muted)" }}>
        <span>{missing ? "Projet introuvable." : "Chargement du projet impossible pour le moment."}</span>
        <Link to="/projects" style={{ color: "var(--text-strong)" }}>
          Retour aux projets
        </Link>
      </div>
    );
  }
  return (
    <ProjectDetail project={project.data}>
      <Outlet />
    </ProjectDetail>
  );
}
