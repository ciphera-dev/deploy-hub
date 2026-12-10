import { createFileRoute, useNavigate } from "@tanstack/react-router";

import { envSearch } from "@/features/environments/useEnvironment";
import { ProjectsList } from "@/features/projects/ProjectsList";

export const Route = createFileRoute("/_app/projects/")({
  staticData: { title: "Projets" },
  component: ProjectsPage,
});

function ProjectsPage() {
  const navigate = useNavigate();
  return <ProjectsList open={(projectId, env) => void navigate({ to: "/projects/$projectId", params: { projectId }, search: env ? envSearch(env) : {} })} openDeployment={(deploymentId) => void navigate({ to: "/deployments/$deploymentId", params: { deploymentId } })} />;
}
