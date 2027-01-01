import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useCallback, useEffect, useState, type FormEvent, type ReactNode } from "react";

import { KEEP_PAGE_ON_REFETCH_ERROR } from "@/app/query-client";
import { Badge, Button, CopyButton, Icon, TextField, type IconName } from "@/design-system";
import { fetchMe, ME_QUERY_KEY, MFA_PENDING } from "@/features/auth/api";
import { FormError } from "@/features/auth/ui";
import { envSearch } from "@/features/environments/useEnvironment";
import { fetchMetrics, metricsQueryKey, REFRESH_MS } from "@/features/monitoring/api";
import { diskPercent, formatBytes, formatPercent, pointLabel, SERIES_COLOR } from "@/features/monitoring/format";
import { MultiChart } from "@/features/monitoring/MultiChart";
import { useStepUp } from "@/features/settings/StepUpModal";
import { ApiError } from "@/lib/api/errors";

import { isRunning, serverRights, LOCAL_SERVER_IPS, serverQueryKey, SERVERS_QUERY_KEY, setPublicIps, useServer, useServerEnvironments, useServerOps, type Server, type ServerOperation, type ServerRights, type ServerStatus } from "./api";
import { dateTime, displayAddress, NONE, OP_KIND_LABEL, opOutcome, REPORTED, STATUS_LABEL } from "./format";
import { ROOT_PASSWORD_WINDOW_MS, RootPasswordModal, ServerActions } from "./ServerActions";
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

/** Droits (affichage seulement) et identifiant du compte connecté. */
function useAccount(): { rights: ServerRights; id: string | null } {
  const me = useQuery({ queryKey: ME_QUERY_KEY, queryFn: fetchMe, retryOnMount: false, refetchOnMount: false });
  const account = me.data && me.data !== MFA_PENDING ? me.data : null;
  return { rights: serverRights(account?.role), id: account?.id ?? null };
}

/**
 * Le mot de passe root de cette action peut encore être lu : réinitialisation demandée par ce
 * compte, en cours ou réussie depuis moins de 10 minutes, pas encore affichée ici. Le panneau
 * refait le contrôle (demandeur, délai, lecture unique) et fait foi.
 */
function rootPasswordReadable(op: ServerOperation, accountId: string | null, now: number): boolean {
  if (op.kind !== "reset_root_password" || !accountId || op.actor_id !== accountId) return false;
  if (op.status === "sent") return true;
  return op.status === "done" && !!op.finished_at && now - Date.parse(op.finished_at) < ROOT_PASSWORD_WINDOW_MS;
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
                { name: "CPU", data: data.points.map((p) => p.cpu_percent), color: SERIES_COLOR.cpu, fmt: (v) => formatPercent(v) },
                { name: "Mémoire", data: data.points.map((p) => p.mem_percent), color: SERIES_COLOR.mem, fmt: (v) => formatPercent(v) },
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

/** Environnements placés sur ce serveur (ou en partance), avec un lien vers chacun. */
function HostedEnvironments({ server }: { server: Server }) {
  const query = useServerEnvironments(server.id);
  const list = query.data;
  return (
    <section aria-label="Environnements hébergés" className="srv-card srv-section">
      <h2 className="srv-h2">Environnements hébergés</h2>
      {!list ? (
        <p className="srv-sub">{query.isError ? "Liste indisponible pour le moment." : "Chargement…"}</p>
      ) : list.length === 0 ? (
        <p className="srv-sub">Aucun environnement n'est placé sur ce serveur.</p>
      ) : (
        <ul className="srv-list srv-hosted">
          {list.map((e) => (
            <li key={`${e.project_id}/${e.environment}`} className="srv-hosted__item">
              <Link to="/projects/$projectId" params={{ projectId: e.project_id }} search={envSearch(e.environment)} className="srv-link srv-mono">
                {`${e.project} / ${e.environment}`}
              </Link>
              {e.moving && <Badge>en partance</Badge>}
            </li>
          ))}
        </ul>
      )}
      <p className="srv-sub">
        {server.databases === 0 ? (
          "Aucune base de données managée sur ce serveur."
        ) : (
          <>
            {server.databases === 1 ? "1 base de données managée" : `${server.databases} bases de données managées`} sur ce serveur :{" "}
            <Link to="/databases" className="srv-link">
              voir les bases
            </Link>
          </>
        )}
      </p>
      <p className="srv-sub">Un serveur qui héberge des environnements ou des bases de données ne se révoque pas : déplacez ou supprimez les environnements, et supprimez les bases d'abord.</p>
    </section>
  );
}

/**
 * IP publiques : celles que visent les enregistrements DNS des domaines de ses environnements.
 * Modifiables avec le droit « Servers » administrateur (propriétaire, administrateur, ops) pour un serveur distant ; le serveur local les prend dans la
 * configuration du panneau. Un changement demande la confirmation renforcée (mot de passe, plus le
 * code du second facteur) : il redirige le domaine généré de ses environnements. Le panneau refait
 * chaque contrôle (adresse publique, rôle, mot de passe).
 */
function PublicIps({ server: s, admin }: { server: Server; admin: boolean }) {
  const [saved, setSaved] = useState("");
  // Formulaire remonté après un succès : le mot de passe ne reste pas dans l'état.
  const [round, setRound] = useState(0);
  const editable = admin && s.kind === "remote" && s.status !== "revoked";
  return (
    <section aria-label="Adresses IP publiques" className="srv-card srv-section">
      <h2 className="srv-h2">Adresses IP publiques</h2>
      <p className="srv-sub">Les enregistrements DNS des domaines de ses environnements doivent viser ces adresses.</p>
      {editable ? (
        <PublicIpsForm
          key={round}
          server={s}
          saved={saved}
          onEdit={() => setSaved("")}
          onSaved={() => {
            setSaved("IP publiques enregistrées. Le domaine généré de ses environnements est recréé avec elles.");
            setRound((n) => n + 1);
          }}
        />
      ) : (
        <>
          <dl className="srv-dl">
            <Row label="IPv4">
              <span className="srv-mono">{s.public_ipv4 ?? NONE}</span>
            </Row>
            <Row label="IPv6">
              <span className="srv-mono">{s.public_ipv6 ?? NONE}</span>
            </Row>
          </dl>
          {s.kind === "local" ? <p className="srv-sub">{LOCAL_SERVER_IPS}</p> : !admin && <p className="srv-sub">Seuls le propriétaire, les administrateurs et les comptes ops changent ces adresses.</p>}
        </>
      )}
    </section>
  );
}

/**
 * Appel direct (`setPublicIps`), sans `useMutation` : le mot de passe ne reste dans aucun cache de
 * react-query. Champs du mot de passe vidés après un refus.
 */
function PublicIpsForm({ server: s, saved, onEdit, onSaved }: { server: Server; saved: string; onEdit: () => void; onSaved: () => void }) {
  const client = useQueryClient();
  const stepUp = useStepUp();
  const [v4, setV4] = useState(s.public_ipv4 ?? "");
  const [v6, setV6] = useState(s.public_ipv6 ?? "");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState("");
  const edit = () => {
    setErr("");
    onEdit();
  };
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (busy || !stepUp.ready) return;
    setBusy(true);
    edit();
    const result = await setPublicIps(s.id, { public_ipv4: v4.trim() || null, public_ipv6: v6.trim() || null }, stepUp.value());
    setBusy(false);
    if (!result.ok) {
      setErr(result.message);
      stepUp.refused(result);
      return;
    }
    client.setQueryData(serverQueryKey(s.id), result.data);
    void client.invalidateQueries({ queryKey: SERVERS_QUERY_KEY, exact: true });
    onSaved();
  };
  return (
    <form className="srv-form" onSubmit={(e) => void submit(e)}>
      <TextField label="IPv4 publique" mono autoComplete="off" placeholder="203.0.113.7" value={v4} onChange={(v) => { setV4(v); edit(); }} />
      <TextField label="IPv6 publique" mono autoComplete="off" placeholder="2001:db8::7" value={v6} onChange={(v) => { setV6(v); edit(); }} hint="Laissez un champ vide pour effacer l'adresse." />
      <p className="srv-sub">Le changement redirige le domaine généré de ses environnements : confirmez avec votre mot de passe.</p>
      {stepUp.fields(edit)}
      {err && <FormError>{err}</FormError>}
      <p role="status" className="srv-sub">{saved}</p>
      <Button type="submit" icon={busy ? "Loader" : "Check"} disabled={busy || !stepUp.ready} style={{ alignSelf: "flex-start" }}>
        Enregistrer les IP
      </Button>
    </form>
  );
}

function OpItem({ op, onShowPassword }: { op: ServerOperation; onShowPassword?: () => void }) {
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
      {onShowPassword && (
        <div className="srv-op__extra">
          <Button size="sm" icon="KeyRound" onClick={onShowPassword}>
            Afficher le mot de passe
          </Button>
        </div>
      )}
    </li>
  );
}

/** Pas de l'horloge de la page. */
const CLOCK_MS = 15_000;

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
  const account = useAccount();
  const rights = account.rights;
  const [watched, setWatched] = useState<string | null>(null);
  const [message, setMessage] = useState("");
  // Fenêtre du mot de passe root (après la demande ou depuis l'historique) et actions déjà lues.
  const [rootView, setRootView] = useState<{ opId: string; since?: number } | null>(null);
  const [seen, setSeen] = useState<ReadonlySet<string>>(() => new Set());
  // Horloge de la page : retire le bouton « Afficher le mot de passe » une fois le délai passé.
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), CLOCK_MS);
    return () => clearInterval(timer);
  }, []);
  const markSeen = useCallback(() => {
    const id = rootView?.opId;
    if (id) setSeen((prev) => (prev.has(id) ? prev : new Set(prev).add(id)));
  }, [rootView?.opId]);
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
        <ServerActions server={s} rights={rights} ops={ops.data} onStarted={started} onRootPassword={(opId) => setRootView({ opId })} announce={setMessage} />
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
        <ServerSshKeys server={s} rights={rights} ops={ops.data} onStarted={started} />
      </div>

      <div className="srv-grid">
        <HostedEnvironments server={s} />
        <PublicIps key={s.id} server={s} admin={rights.administer} />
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
              <OpItem
                key={op.id}
                op={op}
                onShowPassword={rights.owner && !seen.has(op.id) && rootPasswordReadable(op, account.id, now) ? () => setRootView({ opId: op.id, since: op.finished_at ? Date.parse(op.finished_at) : undefined }) : undefined}
              />
            ))}
          </ul>
        )}
        <p className="srv-sub">Les issues marquées « {REPORTED} » viennent de l'agent du serveur, sans preuve indépendante. 50 dernières actions.</p>
      </section>
      {rootView && <RootPasswordModal key={rootView.opId} serverId={s.id} opId={rootView.opId} since={rootView.since} onShown={markSeen} onClose={() => setRootView(null)} />}
    </div>
  );
}
