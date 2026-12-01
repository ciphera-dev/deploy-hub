import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef, useState, type CSSProperties, type ReactNode } from "react";

import { KEEP_PAGE_ON_REFETCH_ERROR } from "@/app/query-client";
import cipheraIcon from "@/assets/brand/ciphera-icon.svg";
import { Badge, Button, Icon, IconButton, Modal, StatusDot, Switch, useToast, type IconName } from "@/design-system";
import { gridCols, pagePad } from "@/lib/responsive";

import { completeGithubManifest, disconnectGithub, fetchGithubStatus, GITHUB_STATUS_QUERY_KEY, startGithubManifest, type GithubStatus } from "./api";
import { CATS, LIB, rgb, type Connector } from "./catalog";
import "./connectors.css";
import { ConnectorCard, Mark } from "./GithubCard";
import { githubHref, repositoriesLabel, summarize, type GithubInstallation, type InstallSummary } from "./installations";

// Connectors.jsx#ConnectorsPageV2. Etat reel : la GitHub App de l'instance
// (`/api/connectors/github`), plus rien dans localStorage. Retires faute de
// source en v0.1 : activite et volume d'evenements, declencheurs et journal du
// tiroir de configuration, mise en pause. Les connecteurs non branches sont
// visibles avec leur version (v0.2/v0.3).

const lbl: CSSProperties = { font: "400 12px/1 var(--font-sans)", color: "var(--text-subtle)" };
const line = "1px solid rgba(255,255,255,.06)";
const box: CSSProperties = { borderRadius: 20, border: "1px solid rgba(255,255,255,.08)", background: "#0c0c0f" };
const github = LIB.find((c) => c.id === "github")!;

/** Permissions demandees par le manifest de l'App (lecture seule, webhook push). */
const PERMS: [string, boolean][] = [
  ["Lire les dépôts et branches", true],
  ["Créer des webhooks de déploiement", true],
  ["Publier le statut des builds", false],
];

const STEPS: [IconName, string, string][] = [
  ["LayoutGrid", "Choisissez un service", "Code source, DNS, sécurité, base de données ou IA : chaque connecteur s'active en un clic."],
  ["KeyRound", "Autorisez l'accès", "Connexion OAuth ou clé d'API. Vous choisissez les permissions, révocables à tout moment."],
  ["Zap", "Laissez Ciphera travailler", "Déploiements, DNS, bannissements et analyses de logs se synchronisent automatiquement."],
];

function ConnectHero({ c, busy }: { c: Connector; busy: boolean }) {
  const C = rgb(c.col);
  const side = (child: ReactNode, name: string, sub: string, brand?: boolean) => (
    <div style={{ display: "flex", flexDirection: "column", alignItems: "center", gap: 10, width: 104, flex: "none" }}>
      <span style={{ width: 60, height: 60, borderRadius: 17, display: "flex", alignItems: "center", justifyContent: "center", background: brand ? "linear-gradient(160deg,rgba(" + C + ",.20),rgba(" + C + ",.05)) , #131316" : "linear-gradient(160deg,#1d1d22,#121215)", border: "1px solid " + (brand ? "rgba(" + C + ",.32)" : "rgba(255,255,255,.12)"), boxShadow: "inset 0 1px 0 rgba(255,255,255,.08)" }}>{child}</span>
      <span style={{ display: "flex", flexDirection: "column", alignItems: "center", gap: 4 }}>
        <span style={{ font: "600 12px/1 var(--font-sans)", color: "var(--text-strong)", whiteSpace: "nowrap" }}>{name}</span>
        <span style={{ font: "400 11px/1 var(--font-sans)", color: "var(--text-subtle)", whiteSpace: "nowrap" }}>{sub}</span>
      </span>
    </div>
  );
  return (
    <div style={{ position: "relative", display: "flex", alignItems: "flex-start", justifyContent: "center", padding: "24px 20px 20px", borderRadius: 16, overflow: "hidden", isolation: "isolate", border: "1px solid rgba(255,255,255,.07)", background: "linear-gradient(90deg,rgba(255,255,255,.025),rgba(" + C + ",.07)),#0e0e11" }}>
      {side(<img src={cipheraIcon} alt="Ciphera" style={{ width: 28, height: "auto", display: "block" }} />, "Ciphera", "Votre espace")}
      <div style={{ position: "relative", flex: 1, maxWidth: 200, height: 60, display: "flex", alignItems: "center", justifyContent: "center" }}>
        <span style={{ position: "absolute", left: -6, right: -6, top: "50%", height: 1, background: "linear-gradient(90deg,rgba(255,255,255,.16),rgba(" + C + ",.45))" }} />
        <span style={{ position: "relative", display: "flex", alignItems: "center", gap: 6, height: 26, padding: "0 10px", borderRadius: 99, background: "#141417", border: "1px solid rgba(255,255,255,.12)", font: "500 11px/1 var(--font-sans)", color: "var(--text-body)", whiteSpace: "nowrap" }}>
          <Icon name={busy ? "Loader" : "Lock"} size={11} color="var(--text-subtle)" />
          {busy ? "Redirection…" : "GitHub App"}
        </span>
      </div>
      {side(c.img ? <img src={c.img} alt="" style={{ width: 28, height: 28, objectFit: "contain" }} /> : null, c.n, c.org || c.cat, true)}
    </div>
  );
}

function ConnectModal({ onClose }: { onClose: () => void }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const go = async () => {
    setBusy(true);
    setError(null);
    const result = await startGithubManifest();
    if (!result.ok) {
      setBusy(false);
      setError(result.message);
    }
  };
  return (
    <Modal
      title="Connecter GitHub"
      onClose={onClose}
      width={520}
      footer={
        <>
          <Button onClick={onClose}>Annuler</Button>
          <Button variant="inverse" icon={busy ? "Loader" : "ExternalLink"} disabled={busy} onClick={() => void go()}>
            {busy ? "En attente de GitHub…" : "Autoriser sur GitHub"}
          </Button>
        </>
      }
    >
      <div style={{ display: "flex", flexDirection: "column", gap: 20 }}>
        <ConnectHero c={github} busy={busy} />
        <div style={{ display: "flex", flexDirection: "column", gap: 6, textAlign: "center" }}>
          <span style={{ font: "400 13px/1.5 var(--font-sans)", color: "var(--text-muted)" }}>Ciphera crée une GitHub App propre à cette instance. Installez-la ensuite sur les dépôts à déployer.</span>
        </div>
        <div style={{ borderRadius: 12, border: line, overflow: "hidden" }}>
          {PERMS.map(([p, on], i) => (
            <div key={p} style={{ display: "flex", alignItems: "center", gap: 12, padding: "12px 14px", borderTop: i ? line : "none" }}>
              <Icon name={on ? "CircleCheck" : "Circle"} size={15} color={on ? github.col : "var(--text-faint)"} />
              <span style={{ flex: 1, font: "400 13px/1 var(--font-sans)", color: "var(--text-body)" }}>{p}</span>
              <Switch checked={on} disabled ariaLabel={p} />
            </div>
          ))}
        </div>
        {error && (
          <div role="alert" style={{ padding: "10px 14px", borderRadius: "var(--radius-lg)", background: "rgba(239,68,68,.05)", border: "1px solid rgba(239,68,68,.18)", font: "400 12px/1.4 var(--font-sans)", color: "var(--text-body)" }}>
            {error}
          </div>
        )}
        <span style={{ display: "flex", alignItems: "center", gap: 8, justifyContent: "center", ...lbl, fontSize: 11 }}>
          <Icon name="Lock" size={11} />
          Clé privée et secret de webhook chiffrés, jamais renvoyés par l'API.
        </span>
      </div>
    </Modal>
  );
}

/** Lien externe vers GitHub (nouvel onglet, sans `opener` ni `referer`) ; rien si l'URL ne vise pas https://github.com/. */
function GithubLink({ href, children, style }: { href: string | null | undefined; children: ReactNode; style?: CSSProperties }) {
  const safe = githubHref(href);
  if (!safe) return null;
  return (
    <a href={safe} target="_blank" rel="noopener noreferrer" style={{ display: "inline-flex", alignItems: "center", gap: 6, font: "500 12px/1 var(--font-sans)", color: "var(--text-strong)", ...style }}>
      <Icon name="ArrowUpRight" size={12} />
      {children}
    </a>
  );
}

/** Statut de la ligne GitHub selon l'installation. */
function rowStatus(summary: InstallSummary): { dot: "ok" | "error" | "pending" | "off"; label: string } {
  switch (summary.kind) {
    case "unknown":
      return { dot: "pending", label: "Non vérifié" };
    case "none":
      return { dot: "pending", label: "À installer" };
    case "suspended":
      return { dot: "error", label: "Suspendue" };
    default:
      return { dot: "ok", label: "Actif" };
  }
}

const dateFmt = new Intl.DateTimeFormat("fr-FR", { day: "numeric", month: "short", year: "numeric" });

function InstallationItem({ installation }: { installation: GithubInstallation }) {
  const created = installation.created_at ? new Date(installation.created_at) : null;
  return (
    <div data-testid="github-installation" style={{ display: "flex", flexDirection: "column", gap: 10, padding: "12px 14px", borderTop: line }}>
      <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
        <Icon name={installation.account_type === "organization" ? "Building" : "User"} size={13} color="var(--text-subtle)" />
        <span style={{ font: "500 12px/1 var(--font-mono)", color: "var(--text-strong)" }}>{installation.account}</span>
        <span style={{ ...lbl, fontSize: 11 }}>{installation.account_type === "organization" ? "Organisation" : "Compte personnel"}</span>
        <span style={{ flex: 1 }} />
        {installation.suspended ? <Badge tone="negative">Suspendue</Badge> : <Badge tone={installation.repository_selection === "all" ? "positive" : "neutral"}>{repositoriesLabel(installation)}</Badge>}
      </div>
      <div style={{ display: "flex", alignItems: "center", gap: 12, flexWrap: "wrap" }}>
        <GithubLink href={installation.manage_url}>{installation.repository_selection === "all" ? "Gérer l'accès sur GitHub" : "Ajouter des dépôts"}</GithubLink>
        <span style={{ flex: 1 }} />
        {created && !Number.isNaN(created.getTime()) && <span style={{ ...lbl, fontSize: 11 }}>Installée le {dateFmt.format(created)}</span>}
      </div>
    </div>
  );
}

function InstallationsSection({ status, summary }: { status: GithubStatus; summary: InstallSummary }) {
  const installUrl = status.app?.install_url;
  const note = (text: string) => <span style={{ font: "400 12px/1.5 var(--font-sans)", color: "var(--text-muted)" }}>{text}</span>;
  return (
    <section style={{ display: "flex", flexDirection: "column", gap: 10 }}>
      <span style={{ font: "500 12px/1 var(--font-sans)", color: "var(--text-muted)" }}>Installations</span>
      {summary.kind === "unknown" && (
        <>
          {note("GitHub ne répond pas : l'état des installations n'a pas pu être vérifié.")}
          <GithubLink href={installUrl}>Installer sur des dépôts</GithubLink>
        </>
      )}
      {summary.kind === "none" && (
        <>
          {note("L'App n'est installée sur aucun compte.")}
          <GithubLink href={installUrl} style={{ alignSelf: "flex-start", height: 32, padding: "0 12px", borderRadius: 8, background: "#ededed", color: "#0b0b0b" }}>
            Installer sur GitHub
          </GithubLink>
        </>
      )}
      {status.installations.length > 0 && (
        <>
          {status.installations_state === "stale" && note("Dernier état connu : GitHub ne répond pas pour le moment.")}
          <div style={{ borderRadius: 12, border: line, overflow: "hidden", marginTop: -1 }}>
            {status.installations.map((i) => (
              <InstallationItem key={i.manage_url} installation={i} />
            ))}
          </div>
          <GithubLink href={installUrl}>Installer sur un autre compte</GithubLink>
        </>
      )}
    </section>
  );
}

function ConfigDrawer({ status, onClose, onDisconnect }: { status: GithubStatus; onClose: () => void; onDisconnect: () => void }) {
  const C = rgb(github.col);
  const app = status.app;
  const summary = summarize(status);
  const { dot, label } = rowStatus(summary);
  return (
    <div style={{ position: "fixed", inset: 0, zIndex: 70, display: "flex", justifyContent: "flex-end", background: "rgba(0,0,0,.5)", backdropFilter: "blur(2px)" }} onClick={onClose}>
      <div role="dialog" aria-label="Configuration de GitHub" onClick={(e) => e.stopPropagation()} style={{ width: "min(440px, 100vw)", height: "100%", boxSizing: "border-box", paddingBottom: "env(safe-area-inset-bottom)", display: "flex", flexDirection: "column", background: "#0c0c0f", borderLeft: "1px solid rgba(255,255,255,.08)", boxShadow: "-24px 0 60px rgba(0,0,0,.5)", animation: "drawerIn .3s cubic-bezier(.2,.8,.2,1)" }}>
        <div style={{ position: "relative", padding: "22px 20px 18px", background: "radial-gradient(120% 100% at 0% 0%,rgba(" + C + ",.18),transparent 60%)", borderBottom: line }}>
          <div style={{ display: "flex", alignItems: "center", gap: 14 }}>
            <Mark c={github} size={48} />
            <span style={{ display: "flex", flexDirection: "column", gap: 7, flex: 1, minWidth: 0 }}>
              <span style={{ font: "600 17px/1 var(--font-sans)", color: "var(--text-strong)" }}>{github.n}</span>
              <StatusDot status={dot} label={label + " · " + (app?.owner ?? "")} />
            </span>
            <IconButton size={30} variant="ghost" icon="X" label="Fermer" onClick={onClose} />
          </div>
        </div>
        <div style={{ flex: 1, overflow: "auto", padding: 20, display: "flex", flexDirection: "column", gap: 22 }} className="log-scroll">
          <section style={{ display: "flex", flexDirection: "column", gap: 10 }}>
            <span style={{ font: "500 12px/1 var(--font-sans)", color: "var(--text-muted)" }}>Permissions accordées</span>
            <div style={{ display: "flex", gap: 6, flexWrap: "wrap" }}>
              {["Contenu (lecture)", "Métadonnées (lecture)", "Pull requests (lecture)", "Webhook push"].map((s) => (
                <span key={s} style={{ display: "flex", alignItems: "center", gap: 6, height: 26, padding: "0 10px", borderRadius: 8, background: "rgba(" + C + ",.08)", border: "1px solid rgba(" + C + ",.22)", font: "500 12px/1 var(--font-sans)", color: "var(--text-strong)" }}>
                  <Icon name="Check" size={11} color={github.col} />
                  {s}
                </span>
              ))}
            </div>
          </section>
          {app && <InstallationsSection status={status} summary={summary} />}
          {app && (
            <section style={{ display: "flex", flexDirection: "column", gap: 10 }}>
              <span style={{ font: "500 12px/1 var(--font-sans)", color: "var(--text-muted)" }}>Application</span>
              <span style={{ font: "400 12px/1 var(--font-mono)", color: "var(--text-body)" }}>{app.name}</span>
            </section>
          )}
        </div>
        <div style={{ display: "flex", gap: 8, padding: "14px 20px", borderTop: line }}>
          <Button icon="Unplug" variant="ghost" onClick={onDisconnect}>
            Déconnecter
          </Button>
          <span style={{ flex: 1 }} />
          <Button variant="inverse" onClick={onClose}>
            Fermer
          </Button>
        </div>
      </div>
    </div>
  );
}

/** Compte de la ligne : celui de l'installation montree ; sans installation, le proprietaire de l'App ; plusieurs comptes : aucun (badge). */
function rowAccount(status: GithubStatus, summary: InstallSummary): string | undefined {
  switch (summary.kind) {
    case "all":
    case "selected":
      return summary.installation.account;
    case "suspended":
      return summary.count === 1 ? summary.installation.account : undefined;
    case "several":
      return undefined;
    default:
      return status.app?.owner;
  }
}

/** Badge de la ligne : etendue de l'installation. */
function scopeBadge(summary: InstallSummary): ReactNode {
  switch (summary.kind) {
    case "all":
      return <Badge tone="positive">Tous les dépôts</Badge>;
    case "selected":
      return <Badge>{repositoriesLabel(summary.installation)}</Badge>;
    case "several":
      return <Badge>{summary.count} comptes</Badge>;
    case "suspended":
      return summary.count > 1 ? <Badge>{summary.count} comptes</Badge> : null;
    default:
      return null;
  }
}

/** Action de la ligne : installer (aucune installation), ajouter des depots (certains depots). */
function rowAction(status: GithubStatus, summary: InstallSummary): ReactNode {
  if (summary.kind === "none" || summary.kind === "unknown") {
    const href = githubHref(status.app?.install_url);
    if (!href) return null;
    const strong = summary.kind === "none";
    return (
      <a href={href} target="_blank" rel="noopener noreferrer" style={strong ? { display: "inline-flex", alignItems: "center", gap: 6, height: 28, padding: "0 10px", borderRadius: 8, background: "#ededed", color: "#0b0b0b", font: "600 12px/1 var(--font-sans)", whiteSpace: "nowrap" } : { font: "500 12px/1 var(--font-sans)", color: "var(--text-muted)", padding: "0 8px" }}>
        {strong && <Icon name="Download" size={12} />}
        Installer
      </a>
    );
  }
  if (summary.kind === "selected") {
    const href = githubHref(summary.installation.manage_url);
    if (!href) return null;
    return (
      <a href={href} target="_blank" rel="noopener noreferrer" style={{ font: "500 12px/1 var(--font-sans)", color: "var(--text-muted)", padding: "0 8px", whiteSpace: "nowrap" }}>
        Ajouter des dépôts
      </a>
    );
  }
  return null;
}

function ConnRow({ status, onConfig, onDisconnect }: { status: GithubStatus; onConfig: () => void; onDisconnect: () => void }) {
  const [h, setH] = useState(false);
  const summary = summarize(status);
  const { dot, label } = rowStatus(summary);
  return (
    <div data-testid="connected-github" className="conn-grid" onMouseEnter={() => setH(true)} onMouseLeave={() => setH(false)} style={{ display: "grid", gap: 20, alignItems: "center", padding: "14px 16px 14px 18px", background: h ? "rgba(255,255,255,.02)" : "transparent", transition: "background .15s" }}>
      <div style={{ display: "flex", alignItems: "center", gap: 12, minWidth: 0 }}>
        <span style={{ width: 34, height: 34, borderRadius: 9, flex: "none", display: "flex", alignItems: "center", justifyContent: "center", background: "#16161a", border: "1px solid rgba(255,255,255,.08)" }}>
          <img src={github.img} alt="" style={{ width: 18, height: 18, objectFit: "contain" }} />
        </span>
        <span style={{ display: "flex", flexDirection: "column", gap: 6, minWidth: 0 }}>
          <span style={{ font: "500 13px/1 var(--font-sans)", color: "var(--text-strong)" }}>{github.n}</span>
          <span style={{ ...lbl, fontSize: 11 }}>{github.cat}</span>
        </span>
      </div>
      <span style={{ display: "flex", alignItems: "center", gap: 8, minWidth: 0, font: "400 12px/1 var(--font-mono)", color: "var(--text-muted)" }}>
        {rowAccount(status, summary) && <span style={{ overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>{rowAccount(status, summary)}</span>}
        {scopeBadge(summary)}
      </span>
      <StatusDot status={dot} label={label} />
      <div style={{ display: "flex", alignItems: "center", gap: 4, justifyContent: "flex-end" }}>
        {rowAction(status, summary)}
        <Button size="sm" variant="ghost" onClick={onConfig}>
          Configurer
        </Button>
        <IconButton size={28} variant="ghost" icon="Unplug" label="Déconnecter" onClick={onDisconnect} />
      </div>
    </div>
  );
}

const headerButton: CSSProperties = { display: "flex", alignItems: "center", gap: 8, height: 38, padding: "0 16px", borderRadius: 11, border: 0, background: "#ededed", color: "#0b0b0b", font: "600 13px/1 var(--font-sans)", boxShadow: "0 0 0 1px rgba(167,139,250,.5), 0 6px 18px -6px rgba(139,92,246,.6)" };

/**
 * Action de l'en-tete : « Ajouter un connecteur » tant qu'un connecteur disponible n'est pas
 * connecte ; « Installer GitHub » si l'App n'est installee nulle part ; sinon un etat (non cliquable).
 */
function HeaderAction({ allConnected, installUrl, manageUrl, onAdd }: { allConnected: boolean; installUrl?: string; manageUrl?: string; onAdd: () => void }) {
  if (!allConnected) {
    return (
      <button type="button" className="conn-swap" onClick={onAdd} style={{ ...headerButton, cursor: "pointer" }}>
        <Icon name="Plus" size={14} />
        Ajouter un connecteur
      </button>
    );
  }
  const install = githubHref(installUrl);
  if (install) {
    return (
      <a href={install} target="_blank" rel="noopener noreferrer" className="conn-swap" style={headerButton}>
        <Icon name="Download" size={14} />
        Installer GitHub
      </a>
    );
  }
  const manage = githubHref(manageUrl);
  if (manage) {
    return (
      <a href={manage} target="_blank" rel="noopener noreferrer" className="conn-swap" style={headerButton}>
        <Icon name="CirclePause" size={14} />
        Réactiver GitHub
      </a>
    );
  }
  return (
    <span role="status" aria-label="Tous les connecteurs disponibles sont connectés" className="conn-swap" style={{ display: "flex", alignItems: "center", gap: 8, minHeight: 38, padding: "8px 14px", boxSizing: "border-box", borderRadius: 11, background: "var(--green-900)", border: "1px solid rgba(34,192,138,.28)", color: "var(--text-positive)", font: "500 13px/1.35 var(--font-sans)" }}>
      <Icon name="Check" size={14} />
      Tous les connecteurs disponibles sont connectés
    </span>
  );
}

export interface ConnectorsPageProps {
  /** Parametres de retour de GitHub (`/connectors?code=…&state=…` ou `?installation_id=…`). */
  search: { code?: string; state?: string; installation_id?: string };
  /** Retire ces parametres de l'URL. */
  clearSearch: () => void;
}

export function ConnectorsPage({ search, clearSearch }: ConnectorsPageProps) {
  const queryClient = useQueryClient();
  const { flash } = useToast();
  const statusQuery = useQuery({ queryKey: GITHUB_STATUS_QUERY_KEY, queryFn: fetchGithubStatus, meta: KEEP_PAGE_ON_REFETCH_ERROR });
  const status = statusQuery.data;
  const { refetch } = statusQuery;
  // Retour depuis GitHub (onglet rouvert, fenetre de nouveau active) : statut relu, une seule
  // requete meme si `visibilitychange` et `focus` arrivent ensemble (pas d'annulation d'une
  // lecture en cours, qui en relancerait une seconde).
  useEffect(() => {
    const relire = () => {
      if (document.visibilityState !== "hidden") void refetch({ cancelRefetch: false });
    };
    window.addEventListener("focus", relire);
    document.addEventListener("visibilitychange", relire);
    return () => {
      window.removeEventListener("focus", relire);
      document.removeEventListener("visibilitychange", relire);
    };
  }, [refetch]);
  const isOn = (c: Connector) => c.id === "github" && !!status?.connected;
  const [cat, setCat] = useState("Tous");
  const [q, setQ] = useState("");
  const [connecting, setConnecting] = useState(false);
  const [config, setConfig] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const [callbackError, setCallbackError] = useState<string | null>(null);
  const [leftover, setLeftover] = useState<{ name: string; url: string } | null>(null);
  const handled = useRef(false);

  // Retour du flux manifest : le code n'est converti qu'une fois.
  const { code, state, installation_id } = search;
  useEffect(() => {
    if (handled.current) return;
    if (code && state) {
      handled.current = true;
      void completeGithubManifest(code, state).then((result) => {
        clearSearch();
        if (!result.ok) return setCallbackError(result.message);
        queryClient.setQueryData(GITHUB_STATUS_QUERY_KEY, result.status);
        flash("GitHub connecté : installez l'App sur vos dépôts");
      });
    } else if (installation_id) {
      handled.current = true;
      clearSearch();
      void queryClient.invalidateQueries({ queryKey: GITHUB_STATUS_QUERY_KEY });
      flash("GitHub App installée");
    }
  }, [code, state, installation_id, clearSearch, queryClient, flash]);

  const match = (c: Connector) => (cat === "Tous" || c.cat === cat) && (c.n + c.d).toLowerCase().includes(q.toLowerCase());
  const nOn = LIB.filter(isOn).length;
  const available = LIB.filter((c) => !isOn(c) && match(c));
  const showConnected = !!status?.connected && match(github);
  // Connecteurs disponibles (hors versions a venir) : tous connectes, le bouton laisse place a un etat.
  const ready = LIB.filter((c) => !c.soon);
  const allConnected = ready.length > 0 && ready.every(isOn);
  const summary = status?.connected ? summarize(status) : null;
  const needsInstall = summary?.kind === "none";
  const suspended = summary?.kind === "suspended" ? summary.installation : undefined;

  const disconnect = async () => {
    const app = status?.app;
    setConfirm(false);
    setConfig(false);
    if (await disconnectGithub()) {
      await queryClient.invalidateQueries({ queryKey: GITHUB_STATUS_QUERY_KEY });
      // GitHub n'offre pas d'API de suppression d'une App : on renvoie vers ses reglages.
      if (app) setLeftover({ name: app.name, url: app.html_url });
      flash("GitHub déconnecté");
    } else flash("Déconnexion impossible. Réessayez.");
  };

  return (
    <div className="r-page" style={{ ...pagePad("20px 32px 40px 34px"), display: "flex", flexDirection: "column", gap: 16 }}>
      <div className="r-grid conn-hero" style={{ ...box, ...gridCols("minmax(0,1.1fr) minmax(0,1fr)", { md: "minmax(0,1fr)" }), gap: 32, alignItems: "center", position: "relative", overflow: "hidden", isolation: "isolate" }}>
        <span style={{ position: "absolute", inset: 0, zIndex: -1, background: "radial-gradient(60% 90% at 100% 0%,rgba(139,92,246,.10),transparent 70%)" }} />
        <div style={{ display: "flex", flexDirection: "column", gap: 16, alignItems: "flex-start" }}>
          <span style={{ display: "flex", alignItems: "center", gap: 6, height: 24, padding: "0 10px", borderRadius: 99, background: "rgba(167,139,250,.10)", border: "1px solid rgba(167,139,250,.22)", font: "500 11px/1 var(--font-sans)", color: "#c4b5fd" }}>
            <Icon name="PlugZap" size={12} />
            {nOn} {nOn > 1 ? "connectés" : "connecté"} sur {LIB.length}
          </span>
          <span className="conn-hero__title" style={{ font: "600 30px/1.15 var(--font-sans)", color: "var(--text-strong)", letterSpacing: "-0.02em", textWrap: "balance" }}>Connectez vos outils à votre infrastructure</span>
          <span style={{ font: "400 14px/1.6 var(--font-sans)", color: "var(--text-muted)", maxWidth: 480, textWrap: "pretty" }}>Reliez vos dépôts, votre DNS, votre sécurité et vos modèles d'IA. Ciphera synchronise tout en arrière-plan, sans configuration manuelle.</span>
          <div style={{ display: "flex", flexWrap: "wrap", gap: 8, marginTop: 4, minHeight: 38 }}>
            {!statusQuery.isPending && <HeaderAction key={!allConnected ? "add" : needsInstall ? "install" : suspended ? "suspended" : "done"} allConnected={allConnected} installUrl={needsInstall ? status?.app?.install_url : undefined} manageUrl={suspended?.manage_url} onAdd={() => setConnecting(true)} />}
          </div>
        </div>
        <div style={{ position: "relative", padding: "28px 28px 44px", borderRadius: 16, background: "rgba(255,255,255,.025)", border: "1px solid rgba(255,255,255,.05)" }}>
          <div style={{ borderRadius: 12, border: "1px solid rgba(255,255,255,.09)", background: "#111115", overflow: "hidden" }}>
            <div style={{ display: "flex", alignItems: "center", gap: 8, padding: "10px 12px", borderBottom: line, font: "500 12px/1 var(--font-mono)", color: "var(--text-body)" }}>
              <Icon name="Layers" size={12} color="var(--text-subtle)" />
              ciphera-web
              <span style={{ flex: 1 }} />
              <span style={{ display: "flex", alignItems: "center", gap: 5, ...lbl, fontSize: 11 }}>
                <Icon name="Star" size={11} />
                Production
              </span>
            </div>
            <div style={{ display: "flex", flexDirection: "column", gap: 10, padding: "14px 12px" }}>
              {["github", "cloudflare", "claude"].map((id, i) => {
                const c = LIB.find((x) => x.id === id)!;
                return (
                  <div key={c.id} style={{ display: "flex", alignItems: "center", gap: 10 }}>
                    <Mark c={c} size={26} />
                    <span style={{ flex: 1, font: "500 12px/1 var(--font-sans)", color: "var(--text-strong)" }}>{c.n}</span>
                    <span style={{ height: 5, width: [70, 52, 38][i], borderRadius: 99, background: "rgba(255,255,255,.07)" }} />
                    <Icon name="CircleCheck" size={13} color="#86efac" />
                  </div>
                );
              })}
            </div>
          </div>
          <div style={{ position: "absolute", left: 44, right: 16, bottom: 14, display: "flex", alignItems: "center", gap: 10, padding: "10px 12px", borderRadius: 11, background: "#18181c", border: "1px solid rgba(255,255,255,.1)", boxShadow: "0 14px 30px -10px rgba(0,0,0,.7)" }}>
            <span style={{ width: 18, height: 18, borderRadius: 99, display: "flex", alignItems: "center", justifyContent: "center", background: "rgba(134,239,172,.15)" }}>
              <Icon name="Check" size={11} color="#86efac" />
            </span>
            <span style={{ display: "flex", flexDirection: "column", gap: 4 }}>
              <span style={{ font: "600 12px/1 var(--font-sans)", color: "var(--text-strong)" }}>Webhook GitHub reçu</span>
              <span style={{ ...lbl, fontSize: 11 }}>Déploiement de main lancé automatiquement</span>
            </span>
          </div>
        </div>
      </div>
      <div className="conn-how" style={{ ...box, display: "flex", flexDirection: "column", gap: 18 }}>
        <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
          <span style={{ font: "600 16px/1 var(--font-sans)", color: "var(--text-strong)" }}>Comment ça marche</span>
          <span className="r-lh" style={{ font: "400 13px/1 var(--font-sans)", color: "var(--text-muted)" }}>Choisissez, autorisez, c'est synchronisé.</span>
        </div>
        <div className="r-grid" style={{ ...gridCols("repeat(3,minmax(0,1fr))"), gap: 12 }}>
          {STEPS.map(([ic, t, d], i) => (
            <div key={t} style={{ display: "flex", flexDirection: "column", gap: 14, padding: 18, borderRadius: 14, background: "rgba(255,255,255,.03)", border: "1px solid rgba(255,255,255,.05)" }}>
              <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between" }}>
                <span style={{ width: 38, height: 38, borderRadius: 10, display: "flex", alignItems: "center", justifyContent: "center", background: "#16161a", border: "1px solid rgba(255,255,255,.1)" }}>
                  <Icon name={ic} size={16} color="var(--text-strong)" />
                </span>
                <span style={{ ...lbl, fontSize: 11 }}>Étape {i + 1}</span>
              </div>
              <span style={{ font: "600 14px/1.2 var(--font-sans)", color: "var(--text-strong)" }}>{t}</span>
              <span style={{ font: "400 12px/1.55 var(--font-sans)", color: "var(--text-muted)", textWrap: "pretty" }}>{d}</span>
            </div>
          ))}
        </div>
        <div style={{ display: "flex", gap: 12, padding: "14px 16px", borderRadius: 12, background: "rgba(139,92,246,.08)", border: "1px solid rgba(139,92,246,.18)" }}>
          <Icon name="ShieldCheck" size={16} color="#c4b5fd" />
          <span style={{ display: "flex", flexDirection: "column", gap: 5, minWidth: 0 }}>
            <span className="r-lh" style={{ font: "600 13px/1 var(--font-sans)", color: "var(--text-strong)" }}>Vos identifiants restent chiffrés.</span>
            <span style={{ font: "400 12px/1.5 var(--font-sans)", color: "var(--text-muted)" }}>Clés et secrets sont chiffrés avec age côté serveur, jamais renvoyés par l'API, et peuvent être révoqués à tout moment.</span>
          </span>
        </div>
      </div>
      {leftover && (
        <div role="status" style={{ padding: "10px 14px", borderRadius: "var(--radius-lg)", background: "rgba(139,92,246,.08)", border: "1px solid rgba(139,92,246,.18)", font: "400 12px/1.5 var(--font-sans)", color: "var(--text-body)" }}>
          L'App « {leftover.name} » a été retirée de Ciphera mais existe encore sur GitHub : supprimez-la aussi sur GitHub.{" "}
          <a href={leftover.url} target="_blank" rel="noreferrer noopener" style={{ color: "var(--text-strong)" }}>
            Ouvrir les réglages de l'App
          </a>
        </div>
      )}
      {callbackError && (
        <div role="alert" style={{ padding: "10px 14px", borderRadius: "var(--radius-lg)", background: "rgba(239,68,68,.05)", border: "1px solid rgba(239,68,68,.18)", font: "400 12px/1.4 var(--font-sans)", color: "var(--text-body)" }}>
          {callbackError}
        </div>
      )}
      <div style={{ display: "flex", alignItems: "center", gap: 10, flexWrap: "wrap", marginTop: 8 }}>
        <div style={{ display: "flex", gap: 2, padding: 3, borderRadius: 11, border: "1px solid rgba(255,255,255,.07)", background: "rgba(255,255,255,.02)", flexWrap: "wrap" }}>
          {CATS.map((x) => {
            const on = cat === x;
            const n = x === "Tous" ? LIB.length : LIB.filter((c) => c.cat === x).length;
            return (
              <button key={x} type="button" onClick={() => setCat(x)} style={{ display: "flex", alignItems: "center", gap: 6, height: 30, padding: "0 11px", border: 0, borderRadius: 8, cursor: "pointer", font: "500 12px/1 var(--font-sans)", background: on ? "rgba(255,255,255,.09)" : "transparent", color: on ? "var(--text-strong)" : "var(--text-muted)", transition: "all .15s" }}>
                {x}
                <span style={{ font: "500 10px/1 var(--font-mono)", color: on ? "var(--text-muted)" : "var(--text-faint)" }}>{n}</span>
              </button>
            );
          })}
        </div>
        <span style={{ flex: 1 }} />
        <div className="r-full-sm" style={{ display: "flex", alignItems: "center", gap: 8, height: 34, padding: "0 12px", width: 240, borderRadius: 10, border: "1px solid rgba(255,255,255,.08)", background: "rgba(255,255,255,.02)" }}>
          <Icon name="Search" size={14} color="var(--text-subtle)" />
          <input value={q} onChange={(e) => setQ(e.target.value)} placeholder="Rechercher un service" aria-label="Rechercher un service" style={{ flex: 1, minWidth: 0, background: "transparent", border: 0, outline: "none", color: "var(--text-strong)", font: "400 13px/1 var(--font-sans)" }} />
        </div>
      </div>
      {showConnected && status && (
        <section style={{ display: "flex", flexDirection: "column", gap: 12 }}>
          <span style={{ display: "flex", alignItems: "center", gap: 8, font: "600 14px/1 var(--font-sans)", color: "var(--text-strong)" }}>
            Connectés<span style={{ ...lbl, fontFamily: "var(--font-mono)" }}>1</span>
          </span>
          <div style={{ borderRadius: 14, border: "1px solid rgba(255,255,255,.08)", background: "#0c0c0f", overflow: "hidden" }}>
            <div className="conn-grid conn-grid-head" style={{ display: "grid", gap: 20, padding: "10px 16px 10px 18px", borderBottom: line, ...lbl, fontSize: 11 }}>
              <span>Service</span>
              <span>Compte</span>
              <span>Statut</span>
              <span />
            </div>
            <ConnRow status={status} onConfig={() => setConfig(true)} onDisconnect={() => setConfirm(true)} />
          </div>
        </section>
      )}
      {!status?.connected && statusQuery.isSuccess && <div style={{ padding: "12px 0", textAlign: "center", ...lbl }}>Aucun connecteur actif.</div>}
      {statusQuery.isError && <div role="alert" style={{ padding: "12px 0", textAlign: "center", ...lbl }}>État des connecteurs indisponible.</div>}
      {available.length > 0 && (
        <section style={{ display: "grid", gridTemplateColumns: "repeat(auto-fill,minmax(min(260px,100%),1fr))", gap: 12 }}>
          {available.map((c) => (
            <ConnectorCard key={c.id} c={c} connected={false} onConnect={c.id === "github" ? () => setConnecting(true) : undefined} />
          ))}
        </section>
      )}
      {connecting && <ConnectModal onClose={() => setConnecting(false)} />}
      {config && status && <ConfigDrawer status={status} onClose={() => setConfig(false)} onDisconnect={() => setConfirm(true)} />}
      {confirm && (
        <Modal
          title="Déconnecter GitHub ?"
          description="Ciphera oublie la GitHub App et ses clés ; les déploiements par push s'arrêtent. Supprimez-la aussi sur GitHub : elle y reste tant que vous ne l'avez pas supprimée. Vos projets restent en ligne."
          onClose={() => setConfirm(false)}
          width={440}
          footer={
            <>
              <Button onClick={() => setConfirm(false)}>Annuler</Button>
              <Button variant="inverse" icon="Unplug" onClick={() => void disconnect()}>
                Déconnecter
              </Button>
            </>
          }
        />
      )}
    </div>
  );
}
