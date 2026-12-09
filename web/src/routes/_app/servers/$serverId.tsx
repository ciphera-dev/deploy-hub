import { createFileRoute } from "@tanstack/react-router";

import { ServerManage } from "@/features/servers/ServerManage";

// Page d'un serveur : /servers/:id (viewer et plus ; actions selon le rôle,
// contrôlées par le panneau). Pas de titre statique : la page porte le nom du
// serveur en en-tête.
export const Route = createFileRoute("/_app/servers/$serverId")({
  component: ServerPage,
});

function ServerPage() {
  const { serverId } = Route.useParams();
  return <ServerManage key={serverId} serverId={serverId} />;
}
