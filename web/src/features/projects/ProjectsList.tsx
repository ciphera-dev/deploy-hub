import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useState, type CSSProperties } from "react";

import cloudflareMark from "@/assets/images/cloudflare/cloudflare-mark.png";
import githubMark from "@/assets/images/connectors/github-mark.png";
import supabaseMark from "@/assets/images/connectors/supabase-mark.png";
import { KEEP_PAGE_ON_REFETCH_ERROR } from "@/app/query-client";
import { Button, Icon, Menu, Tabs, type IconName } from "@/design-system";
import { POLL_MS } from "@/features/deployments/api";
import { stageLabel } from "@/features/deployments/format";
import { envLabel } from "@/features/variables/api";

import { fetchProjects, PROJECTS_QUERY_KEY, type ProjectSummary } from "./api";
import { branchOf, buildLabel, CATEGORIES, CATEGORY_OF, failedBehindOnline, sourceLabel, statusLabel, timeAgo, type ProjectCategory } from "./format";
import { NewProjectModal } from "./NewProjectModal";
import "./projects.css";

// Pages2.jsx#ProjectsListV2. Differences avec la maquette, faute de donnees en
// v0.1 : pas de colonne Domaine (aucun domaine tant que les domaines ne sont
// pas branches), « Mis à jour » a la place de « Déployé », pas de serveur ;
// onglets d'environnement (Projects.jsx:90 : Tous, Production, Staging puis
// les autres noms, sans Preview fixe) montres seulement quand un projet a
// plus que la production ; onglets d'apres l'etat reel (R63) ; actions de
// menu sans endpoint desactivees. Le statut d'une ligne reste celui de la
// production (`ProjectSummary.status`) : dit tel quel sous un autre
// environnement.

const lbl: CSSProperties = { font: "400 12px/1 var(--font-sans)", color: "var(--text-subtle)" };
const hair = "1px solid var(--border-subtle)";
const card: CSSProperties = { borderRadius: "var(--radius-xl)", border: "1px solid var(--border-default)", background: "var(--surface-app)" };

const mono = (v: string, color = "var(--text-body)", size = 12) => <span style={{ font: `400 ${size}px/1 var(--font-mono)`, color, whiteSpace: "nowrap" }}>{v}</span>;

const FW: Record<string, IconName> = { railpack: "Package", dockerfile: "FileCode", compose: "Boxes" };
const ST_ICON = {
  none: ["CircleDashed", "var(--text-subtle)"],
  building: ["CircleExclamationPoint", "#e5b454"],
  running: ["CircleCheck", "var(--green-500)"],
  failed: ["CircleX", "#f87171"],
  stopped: ["CircleMinus", "var(--text-subtle)"],
  unreachable: ["Unplug", "#e5b454"],
  down: ["CircleX", "#f87171"],
} as const;

type Filter = "all" | ProjectCategory;

/** Environnements de la liste : production, staging, puis les autres par ordre alphabetique. */
function environmentTabs(all: ProjectSummary[]): string[] {
  const rank = (n: string) => (n === "production" ? 0 : n === "staging" ? 1 : 2);
  const names = new Set(all.flatMap((p) => (p.environments.length ? p.environments : [p.environment])));
  return [...names].sort((a, b) => rank(a) - rank(b) || a.localeCompare(b));
}
type SortKey = "name" | "status" | "updated_at";

/**
 * `envFilter` : filtre d'environnement (absent : « Tous »), tenu par le parent (l'URL, `?env=`) ;
 * `onEnvFilter` le change.
 */
export function ProjectsList({ open, openDeployment, envFilter, onEnvFilter }: { open: (id: string, env?: string) => void; openDeployment?: (id: string) => void; envFilter?: string; onEnvFilter: (env: string | undefined) => void }) {
  const queryClient = useQueryClient();
  // Relue tant qu'un deploiement est en cours : l'echec (ou la mise en ligne)
  // apparait sans recharger la page. Une relecture en echec garde la liste affichee.
  const projects = useQuery({ queryKey: PROJECTS_QUERY_KEY, queryFn: fetchProjects, meta: KEEP_PAGE_ON_REFETCH_ERROR, refetchInterval: (q) => (q.state.data?.some((p) => p.status === "building") ? POLL_MS : false) });
  const [tab, setTab] = useState<Filter>("all");
  const [expanded, setExpanded] = useState<string | null>(null);
  const [hover, setHover] = useState<string | null>(null);
  const [sort, setSort] = useState<[SortKey, 1 | -1]>(["name", 1]);
  const [creating, setCreating] = useState(false);

  const every = projects.data ?? [];
  const envNames = environmentTabs(every);
  // Filtre par environnement seulement quand il y a autre chose que la production.
  const byEnv = envNames.length > 1;
  const env = byEnv && envFilter && envNames.includes(envFilter) ? envFilter : null;
  const envsOf = (p: ProjectSummary) => (p.environments.length ? p.environments : [p.environment]);
  const all = env ? every.filter((p) => envsOf(p).includes(env)) : every;
  // Nom d'environnement inconnu (supprimé depuis, lien ancien) : retiré de l'URL une fois la liste
  // chargée, au lieu d'afficher « Tous » sous un filtre qui ne s'applique pas.
  const staleFilter = projects.isSuccess && !!envFilter && env === null;
  useEffect(() => {
    if (staleFilter) onEnvFilter(undefined);
  }, [staleFilter, onEnvFilter]);
  const inTab = (f: Filter) => (p: ProjectSummary) => f === "all" || CATEGORY_OF[p.status] === f;
  const key = (p: ProjectSummary) => (sort[0] === "status" ? p.status : p[sort[0]]);
  const rows = all.filter(inTab(tab)).sort((x, y) => (key(x) > key(y) ? 1 : -1) * sort[1]);
  const closeModal = () => {
    setCreating(false);
    // Le premier deploiement part apres la creation : statut relu a la fermeture.
    void queryClient.invalidateQueries({ queryKey: PROJECTS_QUERY_KEY });
  };

  const head = (k: SortKey, label: string) => (
    <button
      type="button"
      onClick={() => setSort((s) => [k, s[0] === k ? (-s[1] as 1 | -1) : 1])}
      style={{ display: "flex", alignItems: "center", gap: 6, padding: 0, border: 0, background: "transparent", cursor: "pointer", font: "500 12px/1 var(--font-sans)", color: sort[0] === k ? "var(--text-strong)" : "var(--text-muted)" }}
    >
      {label}
      <Icon name="ArrowDownUp" size={12} />
    </button>
  );

  return (
    <div className="proj-page">
      <div className="proj-hero" style={{ ...card, borderRadius: 18, position: "relative", overflow: "hidden" }}>
        <span style={{ position: "absolute", inset: 0, background: "radial-gradient(50% 140% at 100% 0%,rgba(139,124,246,.16),transparent 70%)", pointerEvents: "none" }} />
        <span style={{ position: "relative", display: "flex", flexDirection: "column", gap: 10, flex: "1 1 260px", minWidth: 0 }}>
          <span style={{ font: "600 18px/1.2 var(--font-sans)", color: "var(--text-strong)" }}>Déployez un dépôt en quelques secondes</span>
          <span style={{ font: "400 13px/1.55 var(--font-sans)", color: "var(--text-muted)", maxWidth: 520 }}>Importez depuis GitHub : Ciphera détecte le framework, construit l'image et la déploie sur vos serveurs.</span>
        </span>
        <div style={{ position: "relative", display: "flex", flexWrap: "wrap", alignItems: "center", gap: 12 }}>
          <span style={{ display: "flex" }}>
            {[githubMark, supabaseMark, cloudflareMark].map((src, i) => (
              <span key={i} style={{ marginLeft: i ? -8 : 0, width: 34, height: 34, borderRadius: 10, display: "flex", alignItems: "center", justifyContent: "center", background: "#16161a", border: "1px solid rgba(255,255,255,.12)", boxShadow: "0 0 0 3px #0c0c0f" }}>
                <img src={src} alt="" style={{ width: 17, height: 17, objectFit: "contain" }} />
              </span>
            ))}
          </span>
          <Button variant="inverse" icon="Plus" onClick={() => setCreating(true)}>
            Importer un dépôt
          </Button>
        </div>
      </div>

      {byEnv && (
        <div className="proj-tabs">
          <Tabs
            label="Filtrer les projets par environnement"
            tabs={[{ value: "all", label: "Tous", count: every.length }, ...envNames.map((n) => ({ value: n, label: envLabel(n), count: every.filter((p) => envsOf(p).includes(n)).length }))]}
            value={env ?? "all"}
            onChange={(v) => onEnvFilter(v === "all" ? undefined : v)}
            style={{ minWidth: "max-content" }}
          />
        </div>
      )}

      <div className="proj-tabs">
        <Tabs
          label="Filtrer les projets par état"
          tabs={[{ value: "all", label: "Tous", count: all.length }, ...CATEGORIES.map((c) => ({ ...c, count: all.filter(inTab(c.value)).length }))]}
          value={tab}
          onChange={(v) => setTab(v as Filter)}
          style={{ minWidth: "max-content" }}
        />
      </div>

      <div style={{ ...card, overflow: "visible" }}>
        <div className="proj-grid proj-grid--head">
          <span className="proj-col-chevron" />
          {head("name", "Détails")}
          <span className="proj-col-status">{head("status", "Statut")}</span>
          <span className="proj-col-updated">{head("updated_at", "Mis à jour")}</span>
          <span className="proj-col-actions" />
        </div>
        {projects.isSuccess && rows.length === 0 && (
          <div style={{ borderTop: hair, padding: "28px 16px", ...lbl }}>{all.length === 0 ? "Aucun projet pour l'instant." : "Aucun projet dans cette vue."}</div>
        )}
        {rows.map((x) => {
          const isOpen = expanded === x.id;
          const hovered = hover === x.id;
          const [stIcon, stColor] = ST_ICON[x.status];
          const branch = branchOf(x.source);
          const detail = [env ?? envsOf(x).join(", "), buildLabel(x.build), branch].filter(Boolean).join(" · ");
          const behind = failedBehindOnline(x);
          const git = x.source.type === "git" ? x.source : null;
          return (
            <div key={x.id} data-project={x.name} style={{ borderTop: hair }} onMouseEnter={() => setHover(x.id)} onMouseLeave={() => setHover(null)}>
              <div
                onClick={() => setExpanded(isOpen ? null : x.id)}
                className="proj-grid"
                style={{ cursor: "pointer", background: hovered && !isOpen ? "var(--surface-raised)" : "transparent" }}
              >
                <span className="proj-col-chevron" style={{ display: "flex" }}>
                  <Icon name="ChevronDown" size={15} color="var(--text-muted)" style={{ transform: isOpen ? "rotate(180deg)" : "none", transition: "transform var(--dur-fast)" }} />
                </span>
                <div style={{ display: "flex", alignItems: "center", gap: 12, minWidth: 0 }}>
                  <span style={{ width: 40, height: 40, borderRadius: 10, flex: "none", display: "flex", alignItems: "center", justifyContent: "center", background: "var(--surface-selected)" }}>
                    <Icon name={x.build ? FW[x.build.kind] : "Container"} size={18} color="var(--text-strong)" />
                  </span>
                  <div style={{ display: "flex", flexDirection: "column", gap: 7, minWidth: 0 }}>
                    <span title={x.name} style={{ minWidth: 0, whiteSpace: "nowrap", overflow: "hidden", textOverflow: "ellipsis" }}>{mono(x.name, "var(--text-strong)", 13)}</span>
                    <span style={{ ...lbl, whiteSpace: "nowrap", overflow: "hidden", textOverflow: "ellipsis" }}>{detail}</span>
                  </div>
                </div>
                <span className="proj-col-status" style={{ display: "flex", alignItems: "center", gap: 8, minWidth: 0 }}>
                  <Icon name={stIcon} size={16} color={stColor} />
                  <span style={{ display: "flex", flexDirection: "column", gap: 4, minWidth: 0 }}>
                    <span style={{ font: "400 13px/1.2 var(--font-sans)", color: "var(--text-body)" }}>{statusLabel(x)}</span>
                    {env && env !== "production" && <span style={{ font: "400 11px/1.2 var(--font-sans)", color: "var(--text-faint)" }}>État de la production</span>}
                    {behind && (
                      <span data-hint="last-failure" style={{ display: "flex", alignItems: "center", gap: 4, font: "400 11px/1.2 var(--font-sans)", color: "#f87171" }}>
                        <Icon name="TriangleExclamationPoint" size={11} color="#f87171" />
                        Dernier déploiement en échec
                      </span>
                    )}
                  </span>
                </span>
                <span className="proj-col-updated">
                  <span style={{ display: "inline-flex", alignItems: "center", height: 22, padding: "0 8px", borderRadius: 6, background: "var(--surface-selected)", font: "500 12px/1 var(--font-mono)", color: "var(--text-body)" }}>{timeAgo(x.updated_at)}</span>
                </span>
                <div className="proj-col-actions" style={{ display: "flex", gap: 6, justifyContent: "flex-end", position: "relative" }} onClick={(e) => e.stopPropagation()}>
                  <Button size="sm" onClick={() => (env ? open(x.id, env) : open(x.id))}>
                    Gérer
                  </Button>
                  <Menu
                    label={`Actions de ${x.name}`}
                    width={210}
                    items={[
                      { icon: "RotateCw", label: "Redéployer", onSelect: () => undefined, disabled: true, tag: "Bientôt" },
                      { icon: "ScrollText", label: "Voir les logs", onSelect: () => undefined, disabled: true, tag: "Bientôt" },
                      { icon: "ArrowUpRight", label: "Ouvrir le site", onSelect: () => undefined, disabled: true, tag: "Bientôt" },
                      {
                        icon: "GitBranch",
                        label: "Voir le dépôt",
                        disabled: !git,
                        onSelect: () => {
                          if (git) window.open(`https://github.com/${git.repository}`, "_blank", "noopener,noreferrer");
                        },
                      },
                    ]}
                  />
                </div>
              </div>
              {isOpen && (
                <div style={{ padding: "0 16px 16px" }}>
                  {(x.status === "failed" || behind) && (
                    <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 12, padding: "14px 18px", borderRadius: 12, background: "rgba(239,68,68,.05)", border: "1px solid rgba(239,68,68,.18)", marginBottom: 10 }}>
                      <Icon name="CircleX" size={15} color="#f87171" />
                      <span style={{ flex: "1 1 200px", font: "400 12px/1.4 var(--font-sans)", color: "var(--text-body)" }}>
                        {x.last_failure?.stage ? `Le dernier déploiement a échoué à l'étape ${stageLabel(x.last_failure.stage)}.` : "Le dernier déploiement a échoué."} {!behind ? "Aucune version n'est en ligne." : x.status === "running" ? "La version précédente reste en ligne." : "La version précédente reste en place."}
                      </span>
                      <Button size="sm" disabled title="Disponible avec les déploiements">
                        Relancer
                      </Button>
                    </div>
                  )}
                  <div className="proj-facts">
                    {(
                      [
                        [x.source.type === "git" ? "Dépôt" : "Image", sourceLabel(x.source)],
                        [envsOf(x).length > 1 ? "Environnements" : "Environnement", envsOf(x).join(", ")],
                        ["Services", String(x.services)],
                        ["Branche", branch ?? "—"],
                      ] as const
                    ).map(([k, v]) => (
                      <div key={k} style={{ display: "flex", flexDirection: "column", gap: 10, minWidth: 0 }}>
                        <span style={{ font: "400 13px/1 var(--font-sans)", color: "var(--text-body)" }}>{k}</span>
                        <span style={{ font: "500 14px/1 var(--font-sans)", color: "var(--text-strong)", whiteSpace: "nowrap", overflow: "hidden", textOverflow: "ellipsis" }}>{v}</span>
                      </div>
                    ))}
                  </div>
                </div>
              )}
            </div>
          );
        })}
      </div>

      {creating && (
        <NewProjectModal
          onClose={closeModal}
          onOpen={(id) => {
            closeModal();
            open(id);
          }}
          onCreated={() => void queryClient.invalidateQueries({ queryKey: PROJECTS_QUERY_KEY })}
          onOpenDeployment={
            openDeployment &&
            ((id) => {
              closeModal();
              openDeployment(id);
            })
          }
        />
      )}
    </div>
  );
}
