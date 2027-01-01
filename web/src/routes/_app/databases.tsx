import { createFileRoute } from "@tanstack/react-router";

import { DatabasesPage, validateDatabasesSearch } from "@/features/databases/DatabasesPage";

// Bases de données managées : /databases (lecture : tous les rôles ; actions selon le rôle,
// recopiées de la matrice de l'API). Pas de titre statique : la page porte son titre dans
// son en-tête (maquette Databases.jsx). `?open=<id>` déplie une base (lien « Fournie par la
// base <nom> » de l'onglet Variables).
export const Route = createFileRoute("/_app/databases")({
  validateSearch: validateDatabasesSearch,
  component: DatabasesPage,
});
