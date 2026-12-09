import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useState, type ReactNode } from "react";

import { KEEP_PAGE_ON_REFETCH_ERROR } from "@/app/query-client";
import { Badge, CopyButton, Icon, type IconName } from "@/design-system";
import { fetchMe, ME_QUERY_KEY, MFA_PENDING } from "@/features/auth/api";
import { fetchMetrics, metricsQueryKey, REFRESH_MS } from "@/features/monitoring/api";
import { diskPercent, formatBytes, formatPercent, pointLabel } from "@/features/monitoring/format";
import { MultiChart } from "@/features/monitoring/MultiChart";
import { ApiError } from "@/lib/api/errors";

import { isRunning, useServer, useServerOps, type Server, type ServerOperation, type ServerStatus } from "./api";
import { dateTime, displayAddress, NONE, OP_KIND_LABEL, opOutcome, REPORTED, STATUS_LABEL } from "./format";
import { ServerActions, type Role } from "./ServerActions";
import { ServerSshKeys } from "./SshKeysTab";
import "./servers.css";

// Portage de ServerManage.jsx#ServerDetail branché sur GET /api/servers/{id},
// /ops et /api/metrics : en-tête (nom du panneau, état), accès (adresse vue par
// le panneau), actions, mesures (composants de Monitoring), informations, clés
// SSH et historique des actions. Non portés : carte du monde (CDN, aucune
// donnée de position), logo du système (il serait choisi d'après une valeur
// déclarée par l'agent), offre et pare-feu, terminal (hors de cette tranche).
//
// Valeurs déclarées par l'agent (nom d'hôte, système, noyau, architecture,
// version) : texte isolé dans <bdi>, avec la mention, jamais utilisé pour une
// décision. Le rôle du compte ne sert qu'à l'affichage : le panneau refait les
// contrôles.

const STATUS_ICON: Record<ServerStatus, [IconName, string]> = {
  online: ["CircleCheck", "var(--green-500)"],
  offline: ["CircleX", "var(--text-negative)"],
  draining: ["CirclePause", "var(--srv-warn)"],
  revoked: ["Ban", "var(--text-muted)"],
};

function useRole(): Role {
  const me = useQuery({ queryKey: ME_QUERY_KEY, queryFn: fetchMe, retryOnMount: false, refetchOnMount: false });
  const role = me.data && me.data !== MFA_PENDING ? me.data.role : undefined;
  return role === "owner" || role === "admin" ? role : "other";
}

/** Valeur déclarée par l'agent : texte isolé, « — » si absente. */
function Declared({ value }: { value: string | null | undefined }) {
  return value ? <bdi>{value}</bdi> : <span>{NONE}</span>;
}

function Row({ label, declared, children }: { label: string; declared?: boolean; children: ReactNode }) {
  return (
    <div className="srv-kv">
      <dt>
        {label}
        {declared && <small> déclaré par l'agent</small>}
      </dt>
      <dd>{children}</dd>
    </div>
  );
}

function Metrics({ server }: { server: Server }) {
  const query = useQuery({
    queryKey: metricsQueryKey(server.id, "24h"),
    queryFn: ({ signal }) => fetchMetrics(server.id, "24h", signal),
    refetchInterval: REFRESH_MS,
    meta: KEEP_PAGE_ON_REFETCH_ERROR,
  });
  const data = query.data;
  const current = data?.current;
  const disk = current ? diskPercent(current) : null;
  return (
    <section aria-label="Mesures du serveur" className="srv-card srv-section">
      <div className="srv-section__head">
        <h2 className="srv-h2">Mesures, dernières 24 h</h2>
        <Link className="srv-link srv-sub" to="/monitoring">
          Ouvrir le monitoring
        </Link>
      </div>
      {!data ? (
        <p className="srv-sub">{query.isError ? "Mesures indisponibles pour le moment." : "Chargement des mesures…"}</p>
      ) : (
        <>
          {!data.fresh && <p className="srv-sub">{data.last_at ? `Plus de mesure depuis le ${dateTime(new Date(data.last_at).toISOString())}.` : "Aucune mesure reçue de ce serveur."}</p>}
          <div className="srv-tiles">
            <div className="srv-tile">
              <span className="srv-label">CPU</span>
              <span className="srv-tile__v">{formatPercent(current?.cpu_percent)}</span>
            </div>
            <div className="srv-tile">
              <span className="srv-label">Mémoire</span>
              <span className="srv-tile__v">{formatPercent(current?.mem_percent)}</span>
              {current && <span className="srv-sub">{`${formatBytes(current.mem_used_bytes)} / ${formatBytes(current.mem_total_bytes)}`}</span>}
            </div>
            <div className="srv-tile">
              <span className="srv-label">Disque</span>
              <span className="srv-tile__v">{formatPercent(disk)}</span>
              {current && <span className="srv-sub">{`${formatBytes(current.disk_used_bytes)} / ${formatBytes(current.disk_total_bytes)}`}</span>}
            </div>
          </div>
          {data.points.length > 1 && (
            <MultiChart
              label="CPU et mémoire du serveur sur 24 heures"
              labels={data.points.map((p) => pointLabel(p.t, "24h"))}
              series={[
                { name: "CPU", data: data.points.map((p) => p.cpu_percent), color: "#8b7cf6", fmt: (v) => formatPercent(v) },
                { name: "Mémoire", data: data.points.map((p) => p.mem_percent), color: "#22c08a", fmt: (v) => formatPercent(v) },
              ]}
              yMax={100}
              yFmt={(v) => `${Math.round(v)} %`}
              height={140}
            />
          )}
        </>
      )}
    </section>
  );
}

function OpItem({ op }: { op: ServerOperation }) {
  const tone = op.status === "done" ? "var(--green-500)" : op.status === "sent" ? "var(--text-subtle)" : op.status === "no_reply" ? "var(--srv-warn)" : "var(--text-negative)";
  const icon: IconName = op.status === "done" ? "CircleCheck" : op.status === "sent" ? "Loader" : op.status === "no_reply" ? "Clock" : "CircleX";
  return (
    <li className="srv-op">
      <Icon name={icon} size={15} color={tone} />
      <div className="srv-stack srv-stack--tight">
        <span className="srv-text">
          {OP_KIND_LABEL[op.kind]}
          {op.version && <span className="srv-mono"> {op.version}</span>} : <strong>{opOutcome(op)}</strong>
          {op.reported_by_server && <span className="srv-sub"> · {REPORTED}</span>}
        </span>
        {op.detail && (
          <span className="srv-sub">
            <bdi>{op.detail}</bdi>
          </span>
        )}
      </div>
      <span className="srv-sub srv-op__when">{dateTime(op.created_at)}</span>
    </li>
  );
}

/** Message de la zone d'annonce : action suivie en cours, puis son issue. */
function liveText(ops: ServerOperation[] | undefined, watched: string | null, message: string): string {
  const running = ops?.find(isRunning);
  if (running) return `${OP_KIND_LABEL[running.kind]} en cours : demandé le ${dateTime(running.created_at)}, en attente de l'issue rapportée par le serveur.`;
  const done = watched ? ops?.find((o) => o.id === watched) : undefined;
  if (done) return `${OP_KIND_LABEL[done.kind]} : ${opOutcome(done)}${done.reported_by_server ? ` (${REPORTED})` : ""}.`;
  return message;
}

export function ServerManage({ serverId }: { serverId: string }) {
  const query = useServer(serverId);
  const ops = useServerOps(serverId);
  const role = useRole();
  const [watched, setWatched] = useState<string | null>(null);
  const [message, setMessage] = useState("");
  const s = query.data;

  const back = (
    <Link to="/servers" className="srv-back">
      <Icon name="ArrowLeft" size={14} />
      Tous les serveurs
    </Link>
  );

  if (!s) {
    const missing = query.error instanceof ApiError && query.error.status === 404;
    return (
      <div className="srv-page r-page">
        {back}
        <p className="srv-text">{query.isError ? (missing ? "Serveur introuvable." : "Chargement du serveur impossible pour le moment.") : "Chargement du serveur…"}</p>
      </div>
    );
  }

  const [icon, color] = STATUS_ICON[s.status];
  const remoteAddress = s.kind === "remote" && s.address ? s.address : null;
  const started = (opId: string) => {
    setWatched(opId);
    setMessage("");
  };

  return (
    <div className="srv-page r-page">
      {back}
      <header className="srv-card srv-hero">
        <span className="srv-icon srv-icon--lg" aria-hidden="true">
          <Icon name="Server" size={22} color="var(--text-strong)" />
        </span>
        <div className="srv-stack">
          <span className="srv-title">
            <h1 className="srv-h1">{s.name}</h1>
            <span className="srv-status">
              <Icon name={icon} size={15} color={color} />
              {STATUS_LABEL[s.status]}
            </span>
            {s.outdated_agent && <Badge>agent à mettre à jour</Badge>}
          </span>
          <span className="srv-sub">
            {s.kind === "local" ? "Serveur local (plan de contrôle)" : "Serveur distant"} · système déclaré par l'agent : <Declared value={s.os} />
          </span>
          {s.status === "offline" && s.link_error && <span className="srv-sub">{s.link_error}</span>}
        </div>
        <div className="srv-access">
          <span className="srv-label">Adresse vue par le panneau</span>
          <span className="srv-inline">
            <span className="srv-mono">{displayAddress(s.address)}</span>
            {remoteAddress && <CopyButton value={remoteAddress} label="Copier l'adresse" size={26} />}
          </span>
          {remoteAddress && (
            <span className="srv-inline">
              <span className="srv-mono">ssh root@{remoteAddress}</span>
              <CopyButton value={`ssh root@${remoteAddress}`} label="Copier la commande SSH" size={26} />
            </span>
          )}
        </div>
      </header>

      <p role="status" aria-live="polite" className="srv-live srv-live--page" data-testid="server-op-live">
        {liveText(ops.data, watched, message)}
      </p>

      <div className="srv-grid">
        <ServerActions server={s} role={role} ops={ops.data} onStarted={started} announce={setMessage} />
        <Metrics server={s} />
      </div>

      <div className="srv-grid">
        <section aria-label="Informations du serveur" className="srv-card srv-section">
          <h2 className="srv-h2">Informations</h2>
          <dl className="srv-dl">
            <Row label="Nom dans le panneau">
              <span className="srv-mono">{s.name}</span>
            </Row>
            <Row label="Rôle">{s.role === "control" ? "Plan de contrôle" : "Nœud"}</Row>
            <Row label="Nom d'hôte" declared>
              <Declared value={s.hostname} />
            </Row>
            <Row label="Système" declared>
              <Declared value={s.os} />
            </Row>
            <Row label="Noyau" declared>
              <Declared value={s.kernel} />
            </Row>
            <Row label="Architecture" declared>
              <Declared value={s.arch} />
            </Row>
            <Row label="Version de l'agent" declared>
              <Declared value={s.agent_version} />
            </Row>
            <Row label="Protocole">{s.proto_version ?? NONE}</Row>
            <Row label="Certificat de l'agent">{s.cert_expires_at ? `valable jusqu'au ${dateTime(s.cert_expires_at)}` : NONE}</Row>
            <Row label="Dernière connexion">{dateTime(s.last_seen_at)}</Row>
            <Row label="Ajouté le">{dateTime(s.created_at)}</Row>
            {s.revoked_at && <Row label="Révoqué le">{dateTime(s.revoked_at)}</Row>}
          </dl>
          <p className="srv-sub">Les valeurs « déclaré par l'agent » viennent de l'agent du serveur : le panneau ne les vérifie pas.</p>
        </section>
        <ServerSshKeys server={s} role={role} ops={ops.data} onStarted={started} />
      </div>

      <section aria-label="Historique des actions" className="srv-card srv-section">
        <h2 className="srv-h2">Historique des actions</h2>
        {!ops.data ? (
          <p className="srv-sub">{ops.isError ? "Historique indisponible pour le moment." : "Chargement…"}</p>
        ) : ops.data.length === 0 ? (
          <p className="srv-sub">Aucune action pour le moment.</p>
        ) : (
          <ul className="srv-list srv-list--ops">
            {ops.data.map((op) => (
              <OpItem key={op.id} op={op} />
            ))}
          </ul>
        )}
        <p className="srv-sub">Les issues marquées « {REPORTED} » viennent de l'agent du serveur, sans preuve indépendante. 50 dernières actions.</p>
      </section>
    </div>
  );
}
