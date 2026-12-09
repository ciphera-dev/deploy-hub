import { createFileRoute } from "@tanstack/react-router";

import { ServersPage } from "@/features/servers/ServersPage";

/** Onglet affiché (`?tab=keys` : clés SSH de l'instance). */
export interface ServersSearch {
  tab?: "keys";
}

export const Route = createFileRoute("/_app/servers/")({
  staticData: { title: "Serveurs" },
  validateSearch: (search: Record<string, unknown>): ServersSearch => (search.tab === "keys" ? { tab: "keys" } : {}),
  component: ServersPage,
});
