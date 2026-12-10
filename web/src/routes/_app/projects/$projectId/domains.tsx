import { useQuery } from "@tanstack/react-query";
import { createFileRoute } from "@tanstack/react-router";

import { ProjectDomains } from "@/features/domains/ProjectDomains";
import { useEnvironment } from "@/features/environments/useEnvironment";
import { fetchProject, projectQueryKey } from "@/features/projects/api";
import { pagePad } from "@/lib/responsive";

export const Route = createFileRoute("/_app/projects/$projectId/domains")({
  component: DomainsTab,
});

function DomainsTab() {
  const { projectId } = Route.useParams();
  const { env } = useEnvironment();
  // Projet déjà chargé par la mise en page.
  const project = useQuery({ queryKey: projectQueryKey(projectId), queryFn: () => fetchProject(projectId), refetchOnMount: false });
  if (!project.data) return null;
  return (
    <div className="r-page" style={pagePad("16px 32px 40px 34px")}>
      <ProjectDomains project={project.data} env={env} />
    </div>
  );
}
