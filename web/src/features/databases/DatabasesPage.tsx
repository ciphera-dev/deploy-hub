import { useQuery } from "@tanstack/react-query";
import { useSearch } from "@tanstack/react-router";
import { useEffect, useState } from "react";

import { Button, Icon } from "@/design-system";
import { fetchMe, ME_QUERY_KEY, MFA_PENDING } from "@/features/auth/api";

import { databaseRights, ENGINE_LABELS, ENGINE_ORDER, formatGb, GB, useDatabases, type DatabaseRights, type DatabaseView } from "./api";
import { DatabaseRow, EngineLogo } from "./DatabaseRow";
import { NewDatabaseModal } from "./NewDatabaseModal";
import "./databases.css";

// Portage de prototypes/dashboard/Databases.jsx#DatabasesPage branché sur GET /api/databases,
// avec D14 : en-tête et compteurs (stockage, connexions ; « Requêtes / s » à « — » jusqu'à la
// tranche 5 ; sauvegardes annoncées, tranche 4), puces par moteur (Redis à la place de
// CouchDB, D3), recherche, tableau, détail déplié et fenêtre « Nouvelle base de données ».

/** Paramètres d'URL de la page : `open`, base à déplier (identifiant UUID), rien d'autre. */
export type DatabasesSearch = { open?: string };

const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/** `validateSearch` de `/databases` : un identifiant de base valide est gardé, tout le reste retiré. */
export function validateDatabasesSearch(search: Record<string, unknown>): DatabasesSearch {
  const open = search.open;
  return typeof open === "string" && UUID_RE.test(open) ? { open: open.toLowerCase() } : {};
}

/** Droits du compte chargé par le shell, sans nouvelle requête. */
function useRights(): DatabaseRights {
  const me = useQuery({ queryKey: ME_QUERY_KEY, queryFn: fetchMe, retryOnMount: false, refetchOnMount: false });
  return databaseRights(me.data && me.data !== MFA_PENDING ? me.data.role : undefined);
}

function Tile({ title, value, unit, bar }: { title: string; value: string; unit?: string; bar?: number | null }) {
  return (
    <div className="db-tile">
      <span className="db-tile__t">{title}</span>
      <span className="db-tile__row">
        <span className="db-tile__v">
          {value}
          {unit && <span className="db-tile__u">{unit}</span>}
        </span>
        {bar != null && (
          <span className="db-tile__bar" aria-hidden="true">
            <span style={{ width: `${Math.min(100, bar)}%` }} />
          </span>
        )}
      </span>
    </div>
  );
}

function Hero({ list, rights, onNew }: { list: DatabaseView[]; rights: DatabaseRights; onNew: () => void }) {
  const engines = ENGINE_ORDER.filter((k) => list.some((d) => d.engine === k));
  const used = list.reduce((a, d) => a + (d.used_bytes ?? 0), 0);
  const cap = list.reduce((a, d) => a + d.storage_gb, 0);
  const conn = list.reduce((a, d) => a + (d.connections ?? 0), 0);
  const failed = list.filter((d) => d.state === "failed").length;
  const full = list.filter((d) => d.storage_warning).length;
  const pill = failed ? ["db-pill db-pill--bad", `${failed} en échec`] : full ? ["db-pill db-pill--warn", `${full} presque pleine${full > 1 ? "s" : ""}`] : ["db-pill", list.length ? "Toutes en marche" : "Aucune base"];
  return (
    <section className="db-hero" aria-label="Résumé des bases">
      <div className="db-hero__top">
        <span className="db-hero__mark" aria-hidden="true">
          <Icon name="Database" size={24} color="#f2f2f2" />
        </span>
        <span className="db-hero__title">
          <span className="db-hero__name">
            <h1 className="db-h1">Bases de données</h1>
            <span className={pill[0]}>{pill[1]}</span>
          </span>
          <span className="db-lbl">{list.length} base{list.length > 1 ? "s" : ""} · réseau privé · sans accès extérieur</span>
        </span>
        {engines.length > 0 && (
          <span className="db-logos" aria-hidden="true">
            {engines.map((k) => (
              <EngineLogo key={k} engine={k} size={34} />
            ))}
          </span>
        )}
        {rights.write && (
          <Button variant="inverse" icon="Plus" onClick={onNew}>
            Nouvelle base
          </Button>
        )}
      </div>
      <div className="db-strip">
        <span>
          Moteurs : <b>{engines.length}</b>
        </span>
        <span className="db-strip__sep" aria-hidden="true" />
        <span>
          Sauvegardes : <b>prochaine version</b>
        </span>
        <span className="db-strip__sep" aria-hidden="true" />
        <span>
          Identifiants : <b>affichés après confirmation</b>
        </span>
      </div>
      <div className="db-tiles">
        <Tile title="Stockage utilisé" value={formatGb(used).replace(" Go", "")} unit={`/ ${cap} Go`} bar={cap ? (used / (cap * GB)) * 100 : 0} />
        <Tile title="Connexions actives" value={String(conn)} />
        <Tile title="Requêtes / s" value="—" />
      </div>
    </section>
  );
}

export function DatabasesPage() {
  const query = useDatabases();
  const rights = useRights();
  const [filter, setFilter] = useState<string>("all");
  const [q, setQ] = useState("");
  // Lien vers une base (`?open=`) : dépliée dès l'arrivée (ou quand le lien change), puis
  // amenée à l'écran une fois la liste lue.
  const linked = (useSearch({ strict: false }) as DatabasesSearch).open ?? null;
  const [open, setOpen] = useState<string | null>(linked);
  const [seen, setSeen] = useState(linked);
  if (linked !== seen) {
    setSeen(linked);
    if (linked) setOpen(linked);
  }
  const listed = !!linked && !!query.data?.some((d) => d.id === linked);
  useEffect(() => {
    if (listed) document.querySelector(`[data-testid="database-${linked}"]`)?.scrollIntoView?.({ block: "nearest" });
  }, [linked, listed]);
  const [adding, setAdding] = useState(false);
  const list = query.data;

  const search = q.trim().toLowerCase();
  const rows = (list ?? []).filter((d) => (filter === "all" || d.engine === filter) && `${d.name} ${d.link?.project ?? ""} ${d.server.name}`.toLowerCase().includes(search));
  const chip = (k: string, label: string, logo: boolean) => {
    const n = k === "all" ? (list?.length ?? 0) : (list ?? []).filter((d) => d.engine === k).length;
    return (
      <button key={k} type="button" className={`db-chip${logo ? " db-chip--logo" : ""}`} aria-pressed={filter === k} onClick={() => setFilter(k)}>
        {logo && <EngineLogo engine={k} size={22} />}
        {label}
        <span className="db-chip__n">{n}</span>
      </button>
    );
  };

  return (
    <div className="db-page r-page">
      {!list ? (
        query.isError ? (
          <div role="alert" className="db-card db-empty">
            <Icon name="TriangleExclamationPoint" size={18} color="var(--db-warn)" />
            <span>Liste des bases indisponible pour le moment.</span>
            <Button size="sm" icon="RefreshCw" onClick={() => void query.refetch()}>
              Réessayer
            </Button>
          </div>
        ) : (
          <div className="db-card db-empty" aria-busy="true">
            Chargement des bases…
          </div>
        )
      ) : (
        <>
          <Hero list={list} rights={rights} onNew={() => setAdding(true)} />
          {list.length === 0 ? (
            <section aria-label="Bases de données" className="db-card db-empty db-empty--first">
              <span className="db-h2">Aucune base pour le moment.</span>
              <span>Créez une base PostgreSQL, MySQL, MariaDB, MongoDB ou Redis sur l'un de vos serveurs, puis reliez-la à un environnement : il reçoit son adresse dans une variable secrète.</span>
              {rights.write && (
                <Button variant="inverse" icon="Plus" onClick={() => setAdding(true)}>
                  Nouvelle base
                </Button>
              )}
            </section>
          ) : (
            <>
              <div className="db-filters" role="group" aria-label="Filtrer par moteur">
                {chip("all", "Toutes", false)}
                {ENGINE_ORDER.map((k) => chip(k, ENGINE_LABELS[k]!, true))}
                <label className="db-search">
                  <Icon name="Search" size={14} color="var(--text-subtle)" />
                  <input type="search" aria-label="Rechercher une base" placeholder="Rechercher" value={q} onChange={(e) => setQ(e.target.value)} />
                </label>
              </div>
              <section aria-label="Bases de données" className="db-card">
                {query.isError && (
                  <div role="status" className="db-banner">
                    <Icon name="TriangleExclamationPoint" size={14} color="var(--db-warn)" />
                    Actualisation impossible : la liste affichée peut être dépassée.
                  </div>
                )}
                <div className="db-cols" aria-hidden="true">
                  <span>Base</span>
                  <span>Projet · serveur</span>
                  <span>Stockage</span>
                  <span>Connexions</span>
                  <span>Sauvegarde</span>
                  <span />
                </div>
                <ul className="db-list">
                  {rows.map((d) => (
                    <DatabaseRow key={d.id} database={d} rights={rights} open={open === d.id} onToggle={() => setOpen((o) => (o === d.id ? null : d.id))} />
                  ))}
                </ul>
                {!rows.length && <div className="db-empty db-item">Aucune base ne correspond.</div>}
              </section>
            </>
          )}
        </>
      )}
      {adding && <NewDatabaseModal rights={rights} taken={(n) => !!list?.some((d) => d.name === n)} onClose={() => setAdding(false)} />}
    </div>
  );
}
