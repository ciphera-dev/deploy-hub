import { useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useRef, useState, type CSSProperties, type ReactNode } from "react";

import { Button, Icon, StatusDot, useToast } from "@/design-system";
import { useDeploymentActions } from "@/features/deployments/useDeploymentActions";
import { PRODUCTION, useEnvironments } from "@/features/environments/api";
import { EnvironmentSelect } from "@/features/environments/EnvironmentSelect";
import { MoveBanners } from "@/features/environments/MoveBanner";
import { envSearch, useEnvironment } from "@/features/environments/useEnvironment";
import { pagePad } from "@/lib/responsive";

import { projectQueryKey, type Project } from "./api";
import { DeleteProjectModal, useCanDeleteProject } from "./DeleteProjectModal";
import { restartProject } from "./git/api";
import { failedBehindOnline, sourceLabel, statusLabel, STATUS_VIEW } from "./format";
import "./projects.css";

// Projects.jsx#ProjectDetail : en-tete et onglets. Les onglets deviennent des
// routes enfants ; ceux dont l'ecran arrive plus tard sont portes mais
// inactifs (ni lien, ni 404). Visiter est porte et desactive (aucun domaine) ;
// Redémarrer redemarre le deploiement servi et Redéployer lance un deploiement
// manuel (developer et plus, garde « déjà en cours » cote serveur aussi).
// Supprimer (owner et admin) ouvre la confirmation ; les volumes ne sont
// supprimes que sur demande. Environnement choisi dans l'en-tete (`?env=`) :
// statut, actions, onglets et leur compteur suivent cet environnement.

const TAB_STYLE: CSSProperties = { flex: "none", whiteSpace: "nowrap", minHeight: 38, padding: 0, background: "none", border: 0, font: "500 13px/1 var(--font-sans)", display: "flex", alignItems: "center", gap: 6, textDecoration: "none" };
const COUNT: CSSProperties = { font: "400 11px/1 var(--font-sans)", color: "var(--text-faint)" };

/** Onglets de la maquette ; `to` absent : l'ecran arrive avec une tache suivante. */
const TABS = ["Services", "Déploiements", "Logs", "Variables", "Domaines", "Git", "Environnements"] as const;

const ACTIVE: CSSProperties = { ...TAB_STYLE, borderBottom: "1px solid var(--gray-950)", color: "var(--text-strong)" };
const IDLE: CSSProperties = { ...TAB_STYLE, borderBottom: "1px solid transparent", color: "var(--text-subtle)" };

const UNKNOWN_ENV = "Environnement introuvable dans ce projet";

export function ProjectTabs({ project, env = PRODUCTION }: { project: Project; env?: string }) {
  const search = envSearch(env);
  const services = project.services.filter((s) => s.environment === env).length;
  return (
    <nav aria-label="Onglets du projet" className="proj-subtabs" style={{ display: "flex", gap: 22, boxShadow: "inset 0 -1px 0 var(--border-subtle)" }}>
      <Link to="/projects/$projectId" params={{ projectId: project.id }} search={search} activeOptions={{ exact: true }} style={IDLE} activeProps={{ style: ACTIVE }}>
        Aperçu
      </Link>
      {TABS.map((label) =>
        label === "Services" ? (
          <Link key={label} to="/projects/$projectId/services" params={{ projectId: project.id }} search={search} aria-label={`${label}, ${services}`} style={IDLE} activeProps={{ style: ACTIVE }}>
            {label}
            <span style={COUNT}>{services}</span>
          </Link>
        ) : label === "Déploiements" ? (
          <Link key={label} to="/projects/$projectId/deployments" params={{ projectId: project.id }} search={search} style={IDLE} activeProps={{ style: ACTIVE }}>
            {label}
          </Link>
        ) : label === "Logs" ? (
          <Link key={label} to="/projects/$projectId/logs" params={{ projectId: project.id }} search={search} style={IDLE} activeProps={{ style: ACTIVE }}>
            {label}
          </Link>
        ) : label === "Variables" ? (
          <Link key={label} to="/projects/$projectId/variables" params={{ projectId: project.id }} search={search} style={IDLE} activeProps={{ style: ACTIVE }}>
            {label}
          </Link>
        ) : label === "Domaines" ? (
          <Link key={label} to="/projects/$projectId/domains" params={{ projectId: project.id }} search={search} style={IDLE} activeProps={{ style: ACTIVE }}>
            {label}
          </Link>
        ) : label === "Git" ? (
          <Link key={label} to="/projects/$projectId/git" params={{ projectId: project.id }} search={search} style={IDLE} activeProps={{ style: ACTIVE }}>
            {label}
          </Link>
        ) : label === "Environnements" ? (
          <Link key={label} to="/projects/$projectId/environments" params={{ projectId: project.id }} search={search} style={IDLE} activeProps={{ style: ACTIVE }}>
            {label}
          </Link>
        ) : (
          <span key={label} aria-disabled="true" title="Bientôt disponible" style={{ ...TAB_STYLE, borderBottom: "1px solid transparent", color: "var(--text-faint)", cursor: "not-allowed" }}>
            {label}
          </span>
        ),
      )}
    </nav>
  );
}

export function ProjectDetail({ project, children }: { project: Project; children: ReactNode }) {
  const { env } = useEnvironment();
  const environments = useEnvironments(project.id);
  const actions = useDeploymentActions(project.id, env);
  const { flash } = useToast();
  const client = useQueryClient();
  const [restarting, setRestarting] = useState(false);
  const canDelete = useCanDeleteProject();
  const [deleting, setDeleting] = useState(false);
  const restartInFlight = useRef(false);
  const restart = async () => {
    if (restartInFlight.current) return;
    restartInFlight.current = true;
    setRestarting(true);
    try {
      const result = await restartProject(project.id, env);
      flash(result.ok ? "Redémarrage demandé" : result.message, result.ok ? undefined : 5000);
      // Un service arrêté repart : aperçu et services relus.
      if (result.ok) await client.invalidateQueries({ queryKey: projectQueryKey(project.id) });
    } finally {
      restartInFlight.current = false;
      setRestarting(false);
    }
  };
  const current = project.environments.find((e) => e.name === env);
  // Statut de l'environnement choisi ; l'indice d'échec du projet est celui de la production.
  const shown = { status: current?.status ?? project.status, last_failure: env === PRODUCTION ? project.last_failure : null };
  const status = STATUS_VIEW[shown.status];
  return (
    <div>
      <div className="r-page" style={{ ...pagePad("20px 32px 0 46px", "16px 8px 0"), display: "flex", flexDirection: "column", gap: 20 }}>
        <Link to="/projects" style={{ alignSelf: "flex-start", display: "flex", alignItems: "center", gap: 6, color: "var(--text-subtle)", font: "400 12px/1 var(--font-sans)", textDecoration: "none" }}>
          <Icon name="ArrowLeft" size={13} />
          Projets
        </Link>
        <div style={{ display: "flex", flexWrap: "wrap", alignItems: "flex-end", justifyContent: "space-between", gap: "16px 24px" }}>
          <div style={{ display: "flex", flexDirection: "column", gap: 10, minWidth: 0 }}>
            <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 12 }}>
              <h1 style={{ margin: 0, minWidth: 0, overflowWrap: "anywhere", font: "500 22px/1.1 var(--font-sans)", color: "var(--text-strong)" }}>{project.name}</h1>
              <EnvironmentSelect project={project} />
            </div>
            <div style={{ display: "flex", flexWrap: "wrap", gap: "10px 18px", alignItems: "center", font: "400 12px/1 var(--font-sans)", color: "var(--text-subtle)" }}>
              <StatusDot status={status.dot} label={statusLabel(shown)} />
              {failedBehindOnline(shown) && (
                <span data-hint="last-failure" style={{ display: "flex", gap: 5, alignItems: "center", color: "#f87171" }}>
                  <Icon name="TriangleExclamationPoint" size={12} color="#f87171" />
                  Dernier déploiement en échec
                </span>
              )}
              <span style={{ display: "flex", gap: 6, alignItems: "center" }}>
                <Icon name={project.source.type === "git" ? "GitBranch" : "Container"} size={13} />
                <span style={{ fontFamily: "var(--font-mono)", fontSize: 12, overflowWrap: "anywhere" }}>{sourceLabel(project.source)}</span>
              </span>
              {current?.branch && (
                <span style={{ display: "flex", gap: 6, alignItems: "center" }}>
                  <Icon name="GitBranch" size={13} />
                  <span style={{ fontFamily: "var(--font-mono)", fontSize: 12, overflowWrap: "anywhere" }}>{current.branch}</span>
                </span>
              )}
            </div>
          </div>
          <div style={{ display: "flex", flexWrap: "wrap", gap: 8 }}>
            <Button icon="ExternalLink" disabled title="Aucun domaine configuré">
              Visiter
            </Button>
            <Button icon="RotateCcw" disabled={!current || !actions.canDeploy || restarting} title={!current ? UNKNOWN_ENV : actions.canDeploy ? undefined : "Réservé aux rôles développeur et plus"} onClick={() => void restart()}>
              Redémarrer
            </Button>
            <Button variant="inverse" icon="Rocket" disabled={!current || !actions.canRedeploy || actions.busy} title={!current ? UNKNOWN_ENV : actions.canDeploy ? actions.redeployHint : "Réservé aux rôles développeur et plus"} onClick={() => void actions.redeploy()}>
              Redéployer
            </Button>
            {canDelete && (
              <Button icon="Trash" title="Supprimer le projet" onClick={() => setDeleting(true)}>
                Supprimer
              </Button>
            )}
          </div>
        </div>
        <MoveBanners project={project} environments={environments.data} />
        <ProjectTabs project={project} env={env} />
      </div>
      {current ? (
        children
      ) : (
        <div role="alert" className="r-page" style={{ ...pagePad("24px 32px"), display: "flex", flexDirection: "column", gap: 12, font: "400 13px/1.5 var(--font-sans)", color: "var(--text-muted)" }}>
          <span>{`Environnement « ${env} » introuvable dans ce projet.`}</span>
          <Link to="/projects/$projectId" params={{ projectId: project.id }} search={{}} style={{ alignSelf: "flex-start", color: "var(--text-strong)" }}>
            Revenir à la production
          </Link>
        </div>
      )}
      {deleting && <DeleteProjectModal project={project} onClose={() => setDeleting(false)} />}
    </div>
  );
}
