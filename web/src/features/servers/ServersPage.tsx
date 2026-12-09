import { useQuery } from "@tanstack/react-query";
import { useState } from "react";

import { Button, Icon, Tabs } from "@/design-system";
import { fetchMe, ME_QUERY_KEY, MFA_PENDING } from "@/features/auth/api";

import { AddServerModal } from "./AddServerModal";
import { useServers } from "./api";
import { ServerRow } from "./ServerRow";
import "./servers.css";

// Portage de ServersPage.jsx#ServersList (onglets, lignes) branché sur
// GET /api/servers. Non portés : le globe (aucune donnée de position), les
// jauges CPU/RAM/disque (page Monitoring) et le menu d'actions (page du
// serveur). L'onglet « Clés SSH » arrive avec la page de gestion.

/** Rôle du compte chargé par le shell, sans nouvelle requête. */
function useIsOwner(): boolean {
  const me = useQuery({ queryKey: ME_QUERY_KEY, queryFn: fetchMe, retryOnMount: false, refetchOnMount: false });
  return !!me.data && me.data !== MFA_PENDING && me.data.role === "owner";
}

export function ServersPage() {
  const query = useServers();
  const owner = useIsOwner();
  const [adding, setAdding] = useState(false);
  const list = query.data;

  return (
    <div className="srv-page r-page">
      <div className="srv-head">
        <Tabs tabs={[{ value: "servers", label: "Serveurs", count: list?.servers.length }]} value="servers" label="Sections des serveurs" />
        {owner && (
          <Button variant="inverse" icon="Plus" onClick={() => setAdding(true)}>
            Ajouter un serveur
          </Button>
        )}
      </div>

      {!list ? (
        query.isError ? (
          <div role="alert" className="srv-card srv-empty">
            <Icon name="TriangleExclamationPoint" size={18} color="var(--srv-warn)" />
            <span>Liste des serveurs indisponible pour le moment.</span>
            <Button size="sm" icon="RefreshCw" onClick={() => void query.refetch()}>
              Réessayer
            </Button>
          </div>
        ) : (
          <div className="srv-card srv-empty" aria-busy="true">
            Chargement des serveurs…
          </div>
        )
      ) : (
        <section aria-label="Serveurs" className="srv-card">
          {query.isError && (
            <div role="status" className="srv-banner">
              <Icon name="TriangleExclamationPoint" size={14} color="var(--srv-warn)" />
              Actualisation impossible : la liste affichée peut être dépassée.
            </div>
          )}
          <div className="srv-cols" aria-hidden="true">
            <span>Serveur</span>
            <span>Adresse</span>
            <span>État</span>
            <span>
              Système <small>déclaré par l'agent</small>
            </span>
            <span className="srv-cols__agent">
              Agent <small>déclaré par l'agent</small>
            </span>
          </div>
          <ul className="srv-list">
            {list.servers.map((s) => (
              <ServerRow key={s.id} server={s} />
            ))}
          </ul>
          {list.truncated && <p className="srv-note">Liste limitée aux 500 premiers serveurs.</p>}
          <p className="srv-note">
            Nom d'hôte, système, noyau, architecture et version de l'agent sont déclarés par l'agent du serveur : le panneau ne les vérifie pas.
          </p>
        </section>
      )}

      {adding && <AddServerModal onClose={() => setAdding(false)} />}
    </div>
  );
}
