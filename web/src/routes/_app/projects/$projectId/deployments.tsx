import { createFileRoute } from "@tanstack/react-router";

import { ProjectDeployments } from "@/features/deployments/ProjectDeployments";
import { useEnvironment } from "@/features/environments/useEnvironment";

export const Route = createFileRoute("/_app/projects/$projectId/deployments")({
  component: DeploymentsTab,
});

function DeploymentsTab() {
  const { projectId } = Route.useParams();
  const { env } = useEnvironment();
  return <ProjectDeployments projectId={projectId} env={env} />;
}
