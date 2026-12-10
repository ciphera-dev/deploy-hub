import { useQuery } from "@tanstack/react-query";
import { createFileRoute } from "@tanstack/react-router";

import { EnvironmentsTab } from "@/features/environments/EnvironmentsTab";
import { fetchProject, projectQueryKey } from "@/features/projects/api";
import { pagePad } from "@/lib/responsive";

export const Route = createFileRoute("/_app/projects/$projectId/environments")({
  component: EnvironmentsRoute,
});

function EnvironmentsRoute() {
  const { projectId } = Route.useParams();
  // Projet déjà chargé par la mise en page.
  const project = useQuery({ queryKey: projectQueryKey(projectId), queryFn: () => fetchProject(projectId), refetchOnMount: false });
  if (!project.data) return null;
  return (
    <div className="r-page" style={pagePad("20px 32px 40px 46px", "16px 8px 32px")}>
      <EnvironmentsTab project={project.data} />
    </div>
  );
}
