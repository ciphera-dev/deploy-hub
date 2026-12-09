import { useQuery } from "@tanstack/react-query";
import { useEffect, useMemo, useState, type CSSProperties, type ReactNode } from "react";

import { Badge, Button, Icon, Select, SegmentedBar, type IconName } from "@/design-system";
import { KEEP_PAGE_ON_REFETCH_ERROR } from "@/app/query-client";
import { ApiError } from "@/lib/api/errors";

import { fetchMetrics, metricsQueryKey, RANGES, REFRESH_MS, type ContainerUsage, type LiveMetrics, type MetricsPoint, type MetricsRange, type ServerMetrics } from "./api";
import { ago, appendLive, diskPercent, formatBytes, formatPercent, formatRate, gaugeColor, pointLabel, RANGE_SECS, SERIES_COLOR, summary } from "./format";
import { ChartTable, MultiChart, type ChartSeries } from "./MultiChart";
import { useLiveMetrics, type LiveState } from "./useLiveMetrics";
import "./monitoring.css";

// Fusion de Pages2.jsx#MonitoringV2 (en-tête de l'infrastructure, dernière
// collecte, direct) et de Monitoring.jsx (sélecteurs, cartes à graduations,
// MultiChart, conteneurs les plus gourmands, stockage). Tout vient de
// GET /api/metrics et du flux GET /api/ws/metrics : aucune valeur inventée.
// Alertes et seuils de la maquette : hors v0.1.2 (non affichés).

const lbl: CSSProperties = { font: "400 12px/1 var(--font-sans)", color: "var(--text-subtle)" };
const mono = (v: ReactNode, c = "var(--text-body)", s = 12) => <span style={{ font: `400 ${s}px/1 var(--font-mono)`, color: c, whiteSpace: "nowrap" }}>{v}</span>;

type Metric = "cpu" | "mem" | "net";
const METRIC_LABEL: Record<Metric, string> = { cpu: "CPU", mem: "Mémoire", net: "Réseau" };

/** Horloge de l'écran (âge des mesures), une fois par seconde. */
function useNow(ms = 1000): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const id = setInterval(() => setNow(Date.now()), ms);
    return () => clearInterval(id);
  }, [ms]);
  return now;
}

/** Graduations (Monitoring.jsx#Ticks) : jauge lisible par les lecteurs d'écran. */
function Ticks({ value, label, n = 40 }: { value: number | null; label: string; n?: number }) {
  const v = value ?? 0;
  const on = Math.round((Math.min(100, v) / 100) * n);
  return (
    <div role="meter" aria-label={label} aria-valuemin={0} aria-valuemax={100} aria-valuenow={value ?? undefined} aria-valuetext={formatPercent(value)} className="mon-ticks">
      {Array.from({ length: n }, (_, i) => (
        <span key={i} style={{ background: value != null && i < on ? gaugeColor(v) : "var(--viz-4)" }} />
      ))}
    </div>
  );
}

function Bar({ v }: { v: number }) {
  return (
    <span className="mon-bar">
      <span style={{ width: `${Math.min(100, Math.max(0, v))}%`, background: gaugeColor(v) }} />
    </span>
  );
}

export function MonitoringPage() {
  const [server, setServer] = useState<string | undefined>();
  const [range, setRange] = useState<MetricsRange>("1h");
  const query = useQuery({
    queryKey: metricsQueryKey(server, range),
    queryFn: ({ signal }) => fetchMetrics(server, range, signal),
    placeholderData: (prev) => prev,
    refetchInterval: REFRESH_MS,
    // Rafraichissement en echec : la page garde ses mesures et le signale (bandeau).
    meta: KEEP_PAGE_ON_REFETCH_ERROR,
  });
  // Serveur supprimé ou révoqué entre-temps : retour au serveur par défaut.
  const gone = query.error instanceof ApiError && query.error.status === 404 && server !== undefined;
  // Ajustement pendant le rendu (aucun effet) : une seule fois, le serveur devient indéfini.
  if (gone) setServer(undefined);
  const data = query.data;
  const live = useLiveMetrics(data?.server?.id);
  if (!data) {
    if (query.isError) {
      return (
        <div className="mon-page">
          <div role="alert" className="mon-card mon-empty">
            <Icon name="TriangleExclamationPoint" size={18} color="#e5b454" />
            <span>Mesures indisponibles pour le moment : le plan de contrôle ne répond pas.</span>
            <Button size="sm" icon="RefreshCw" onClick={() => void query.refetch()}>
              Réessayer
            </Button>
          </div>
        </div>
      );
    }
    return (
      <div className="mon-page" aria-busy="true">
        <span style={lbl}>Chargement des mesures…</span>
      </div>
    );
  }
  return <MonitoringView data={data} range={range} onRange={setRange} onServer={setServer} live={live} refreshFailed={query.isError} updatedAt={query.dataUpdatedAt} />;
}

export interface MonitoringViewProps {
  data: ServerMetrics;
  range: MetricsRange;
  onRange: (r: MetricsRange) => void;
  onServer: (id: string) => void;
  live: LiveState;
  refreshFailed: boolean;
  updatedAt: number;
}

export function MonitoringView({ data, range, onRange, onServer, live, refreshFailed, updatedAt }: MonitoringViewProps) {
  const now = useNow();
  const [metric, setMetric] = useState<Metric>("cpu");
  const [project, setProject] = useState("");
  const [sortBy, setSortBy] = useState<"cpu" | "mem">("cpu");
  const [all, setAll] = useState(false);
  const srv = data.server;

  // Mesures reçues en direct depuis la dernière réponse de l'API.
  const key = `${srv?.id ?? ""}|${range}|${updatedAt}`;
  const [extra, setExtra] = useState<{ key: string; points: MetricsPoint[]; msg: LiveMetrics | null }>({ key, points: [], msg: null });
  const liveMsg = live.last && live.last.server_id === srv?.id ? live.last : null;
  // Chaque nouveau message s'ajoute une fois, pendant le rendu (aucun effet en cascade).
  if (liveMsg && liveMsg !== extra.msg) {
    setExtra((e) => ({ key, msg: liveMsg, points: [...(e.key === key ? e.points : []), liveMsg.point].slice(-400) }));
  }
  const extras = useMemo(() => (extra.key === key ? extra.points : []), [extra, key]);
  const points = useMemo(() => extras.reduce((acc, p) => appendLive(acc, p, data.step_secs, RANGE_SECS[range]), data.points), [extras, data.points, data.step_secs, range]);

  const liveNewer = liveMsg && liveMsg.point.t > (data.last_at ?? 0);
  const current = liveNewer ? liveMsg.point : (data.current ?? null);
  const containersAll = liveNewer ? liveMsg.containers : data.containers;
  const lastAt = liveNewer ? liveMsg.point.t : (data.last_at ?? null);
  const fresh = lastAt != null && now - lastAt <= data.stale_after_secs * 1000;
  const online = srv?.online ?? false;
  const streaming = live.status === "open" && fresh && online;

  const projects = useMemo(() => {
    const m = new Map<string, string>();
    for (const c of containersAll) m.set(c.project_id, c.project_name);
    return [...m.entries()].sort((a, b) => a[1].localeCompare(b[1], "fr"));
  }, [containersAll]);
  const containers = useMemo(() => {
    const list = containersAll.filter((c) => !project || c.project_id === project);
    return [...list].sort((a, b) => byUsage(a, b, sortBy));
  }, [containersAll, project, sortBy]);

  if (!srv) {
    return (
      <div className="mon-page">
        <div className="mon-card mon-empty" role="status">
          <Icon name="Server" size={18} color="var(--text-muted)" />
          <span>Aucun serveur enregistré. Les mesures apparaîtront dès qu'un agent sera connecté.</span>
        </div>
      </div>
    );
  }

  const serverNames = data.servers.map((s, i) => (data.servers.findIndex((o) => o.name === s.name) === i ? s.name : `${s.name} (${i + 1})`));
  const selectedName = serverNames[data.servers.findIndex((s) => s.id === srv.id)] ?? srv.name;
  const onlineCount = data.servers.filter((s) => s.online).length;
  const state: { tone: "positive" | "negative" | "neutral"; text: string } = !online
    ? { tone: "negative", text: "Agent déconnecté" }
    : lastAt == null
      ? { tone: "neutral", text: "En attente de mesures" }
      : !fresh
        ? { tone: "negative", text: "Mesures périmées" }
        : { tone: "positive", text: "Opérationnel" };
  const liveText = streaming ? "En direct" : live.status === "closed" ? "Direct interrompu" : live.status === "reconnecting" || live.status === "connecting" ? "Reconnexion…" : "Aucune mesure récente";

  const labels = points.map((p) => pointLabel(p.t, range));
  const SERIES: Record<Metric, ChartSeries[]> = {
    cpu: [{ name: "CPU", data: points.map((p) => p.cpu_percent), color: SERIES_COLOR.cpu, fmt: formatPercent }],
    mem: [{ name: "Mémoire", data: points.map((p) => p.mem_percent), color: SERIES_COLOR.mem, fmt: formatPercent }],
    net: [
      { name: "Entrant", data: points.map((p) => p.net_rx_bps), color: SERIES_COLOR.rx, fmt: formatRate },
      { name: "Sortant", data: points.map((p) => p.net_tx_bps), color: SERIES_COLOR.tx, fmt: formatRate },
    ],
  };
  const chart = SERIES[metric];
  const percent = metric !== "net";
  const stats = chart.map((s) => ({ s, sum: summary(s.data) }));
  const chartLabel =
    points.length === 0
      ? `${METRIC_LABEL[metric]} : aucune mesure sur la période.`
      : `${METRIC_LABEL[metric]} sur ${RANGES.find((r) => r.value === range)?.label} : ` +
        stats.map(({ s, sum }) => (sum ? `${s.name} moyenne ${s.fmt(sum.avg)}, pic ${s.fmt(sum.max)}, minimum ${s.fmt(sum.min)}, dernier ${s.fmt(sum.last)}` : `${s.name} sans mesure`)).join(" ; ") +
        ".";

  const disk = current ? diskPercent(current) : null;
  const dim = !fresh;
  const KPI: [IconName, string, string, number | null, string][] = [
    ["Cpu", "CPU", current ? formatPercent(current.cpu_percent) : "—", current?.cpu_percent ?? null, "Charge totale du serveur"],
    ["MemoryStick", "Mémoire", current ? `${formatBytes(current.mem_used_bytes)} / ${formatBytes(current.mem_total_bytes)}` : "—", current?.mem_percent ?? null, current?.mem_percent != null ? `${formatPercent(current.mem_percent)} utilisés` : "Taille inconnue"],
    ["HardDrive", "Disque", current ? `${formatBytes(current.disk_used_bytes)} / ${formatBytes(current.disk_total_bytes)}` : "—", disk, current ? `${formatBytes(Math.max(0, current.disk_total_bytes - current.disk_used_bytes))} libres` : "—"],
  ];
  const shown = all ? containers : containers.slice(0, 10);

  return (
    <div className="mon-page">
      <section aria-label="Infrastructure" className="mon-card mon-hero">
        <div className="mon-hero__top">
          <span className="mon-hero__icon">
            <Icon name="Activity" size={22} color="#f2f2f2" />
          </span>
          <div className="mon-hero__title">
            <span className="mon-hero__name">
              <h1 className="mon-h1" title={srv.name}>
                {srv.name}
              </h1>
              <Badge tone={state.tone}>{state.text}</Badge>
            </span>
            <span className="mon-hero__meta">
              <span>{srv.kind === "local" ? "Serveur local" : "Serveur distant"}</span>
              <span aria-hidden="true">·</span>
              <span className="mon-nowrap">
                Agents : {onlineCount} / {data.servers.length} connectés
              </span>
            </span>
          </div>
          <span className={`mon-live${streaming ? " mon-live--on" : ""}`} role="status" aria-live="polite">
            <span className="mon-live__dot" aria-hidden="true" />
            {liveText}
          </span>
        </div>
        <div className="mon-strip">
          <span>
            Dernière mesure : <span style={{ color: "var(--text-strong)" }}>{lastAt != null ? ago(lastAt, now) : "aucune"}</span>
            {lastAt != null && <span style={{ ...lbl, marginLeft: 6 }}>({new Date(lastAt).toLocaleTimeString("fr-FR")})</span>}
          </span>
          <span className="mon-strip__sep" />
          <span>
            Collecte : <span style={{ color: "var(--text-strong)" }}>toutes les {data.live_interval_secs} s</span>
          </span>
        </div>
      </section>

      {lastAt != null && !fresh && (
        <div role="alert" className="mon-banner mon-banner--warn">
          <Icon name="Unplug" size={16} color="#e5b454" />
          <span>
            <strong>Plus de mesure depuis {ago(lastAt, now).replace("il y a ", "")}</strong> (dernière à {new Date(lastAt).toLocaleString("fr-FR")}).{" "}
            {online ? "L'agent est connecté mais n'envoie plus de mesures : vérifiez Docker sur ce serveur." : "L'agent de ce serveur est déconnecté : le serveur est peut-être arrêté ou injoignable."}
            {!online && srv.link_error && <span style={{ display: "block", marginTop: 4, color: "var(--text-muted)" }}>{srv.link_error}</span>}
          </span>
        </div>
      )}
      {lastAt == null && (
        <div role="status" className="mon-banner">
          <Icon name="Info" size={16} color="var(--text-muted)" />
          <span>{online ? "Aucune mesure reçue de ce serveur pour l'instant : la première arrive dans quelques secondes." : "Aucune mesure reçue : l'agent de ce serveur n'est pas connecté."}</span>
        </div>
      )}
      {refreshFailed && (
        <div role="status" className="mon-banner">
          <Icon name="RefreshCw" size={16} color="var(--text-muted)" />
          <span>Actualisation impossible : affichage de la dernière réponse, nouvel essai automatique.</span>
        </div>
      )}
      {live.status === "closed" && (
        <div role="status" className="mon-banner">
          <Icon name="CirclePause" size={16} color="var(--text-muted)" />
          <span>Direct interrompu par le serveur. Rechargez la page pour le reprendre.</span>
        </div>
      )}

      <div className="mon-toolbar">
        <Select icon="Server" options={serverNames} value={selectedName} onChange={(name) => {
          const i = serverNames.indexOf(name);
          if (i >= 0) onServer(data.servers[i]!.id);
        }} />
        <div role="group" aria-label="Période" className="mon-seg">
          {RANGES.map((r) => (
            <button key={r.value} type="button" aria-pressed={range === r.value} onClick={() => onRange(r.value)}>
              {r.label}
            </button>
          ))}
        </div>
        {projects.length > 0 && <Select icon="Layers" options={["Tous les projets", ...projects.map((p) => p[1])]} value={projects.find((p) => p[0] === project)?.[1] ?? "Tous les projets"} onChange={(name) => setProject(projects.find((p) => p[1] === name)?.[0] ?? "")} />}
      </div>

      <section aria-label="Mesures courantes" className="mon-kpis">
        {KPI.map(([ic, k, v, p, sub]) => (
          <div key={k} className={`mon-card mon-kpi${dim ? " mon-kpi--stale" : ""}`}>
            <span className="mon-kpi__head">
              <Icon name={ic} size={14} color="var(--text-muted)" />
              {k}
              <span style={{ flex: 1 }} />
              {p != null && mono(formatPercent(p), p >= 85 ? "#f87171" : p >= 70 ? "#e5b454" : "var(--text-subtle)", 11)}
            </span>
            <span className="mon-kpi__value">{v}</span>
            <Ticks value={p} label={`${k} utilisé`} />
            <span style={{ ...lbl, fontSize: 11 }}>{sub}</span>
          </div>
        ))}
        <div className={`mon-card mon-kpi${dim ? " mon-kpi--stale" : ""}`}>
          <span className="mon-kpi__head">
            <Icon name="ArrowDownUp" size={14} color="var(--text-muted)" />
            Réseau
          </span>
          <span className="mon-kpi__value">
            <span aria-label={`Entrant ${formatRate(current?.net_rx_bps)}`}>↓ {formatRate(current?.net_rx_bps)}</span>{" "}
            <span aria-label={`Sortant ${formatRate(current?.net_tx_bps)}`} style={{ marginLeft: 8 }}>
              ↑ {formatRate(current?.net_tx_bps)}
            </span>
          </span>
          <span style={{ ...lbl, fontSize: 11 }}>Débit entrant / sortant (interfaces du serveur)</span>
        </div>
      </section>

      <section aria-label="Graphiques" className="mon-card mon-panel">
        <div className="mon-panel__head">
          <div role="group" aria-label="Indicateur" className="mon-seg">
            {(Object.keys(METRIC_LABEL) as Metric[]).map((m) => (
              <button key={m} type="button" aria-pressed={metric === m} onClick={() => setMetric(m)}>
                {METRIC_LABEL[m]}
              </button>
            ))}
          </div>
          <span style={{ flex: 1 }} />
          <div className="mon-stats">
            {stats.map(({ s, sum }) => (
              <span key={s.name} className="mon-stats__item">
                <span style={{ width: 10, height: 2, background: s.color }} />
                {s.name}
                {sum && <span style={{ color: "var(--text-strong)" }}> · moy. {s.fmt(sum.avg)} · pic {s.fmt(sum.max)}</span>}
              </span>
            ))}
          </div>
        </div>
        {points.length === 0 ? (
          <div className="mon-chart-empty">Aucune mesure sur cette période.</div>
        ) : (
          <MultiChart key={metric + range} series={chart} labels={labels} yMax={percent ? 100 : undefined} yFmt={percent ? (v) => `${Math.round(v)} %` : (v) => formatRate(v)} label={chartLabel} />
        )}
        <ChartTable series={chart} labels={labels} />
      </section>

      <div className="mon-grid">
        <section aria-label="Conteneurs les plus gourmands" className={`mon-card mon-panel mon-panel--flush${dim ? " mon-panel--stale" : ""}`}>
          <div className="mon-panel__head mon-panel__head--pad">
            <h2 className="mon-h2">Conteneurs les plus gourmands</h2>
            {dim && lastAt != null && <span style={{ ...lbl, fontSize: 11 }}>État à {new Date(lastAt).toLocaleTimeString("fr-FR", { hour: "2-digit", minute: "2-digit" })}</span>}
            <span style={{ flex: 1 }} />
            <div role="group" aria-label="Trier par" className="mon-seg mon-seg--sm">
              <button type="button" aria-pressed={sortBy === "cpu"} onClick={() => setSortBy("cpu")}>
                CPU
              </button>
              <button type="button" aria-pressed={sortBy === "mem"} onClick={() => setSortBy("mem")}>
                Mémoire
              </button>
            </div>
          </div>
          {containers.length === 0 ? (
            <div className="mon-panel__empty">{lastAt == null ? "Aucune mesure de conteneur." : "Aucun conteneur déployé par Ciphera sur ce serveur."}</div>
          ) : (
            <div className="mon-scroll">
              <table className="mon-table">
                <caption className="mon-sr">Conteneurs de la dernière mesure, triés par {sortBy === "cpu" ? "CPU" : "mémoire"}</caption>
                <thead>
                  <tr>
                    <th scope="col">#</th>
                    <th scope="col">Conteneur</th>
                    <th scope="col">CPU</th>
                    <th scope="col" className="mon-col-wide">
                      Mémoire
                    </th>
                    <th scope="col" className="mon-col-wide">
                      État
                    </th>
                  </tr>
                </thead>
                <tbody>
                  {shown.map((c, i) => (
                    <ContainerRow key={`${c.service_id}|${c.role}|${c.name}`} c={c} rank={i + 1} />
                  ))}
                </tbody>
              </table>
            </div>
          )}
          {containers.length > 10 && (
            <div className="mon-panel__foot">
              <Button size="sm" variant="ghost" onClick={() => setAll((v) => !v)}>
                {all ? "Afficher les 10 premiers" : `Afficher les ${containers.length} conteneurs`}
              </Button>
            </div>
          )}
        </section>
        <section aria-label="Stockage" className="mon-card mon-panel">
          <div className="mon-panel__head">
            <h2 className="mon-h2">Stockage</h2>
            <span style={{ flex: 1 }} />
            {current && mono(`${formatBytes(current.disk_used_bytes)} / ${formatBytes(current.disk_total_bytes)}`, "var(--text-strong)", 13)}
          </div>
          {current && current.disk_total_bytes > 0 ? (
            <SegmentedBar
              segments={[
                { value: Math.max(1, disk ?? 0), label: formatPercent(disk), name: `Utilisé (${formatBytes(current.disk_used_bytes)})`, color: gaugeColor(disk ?? 0) },
                { value: Math.max(1, 100 - (disk ?? 0)), label: formatPercent(100 - (disk ?? 0)), name: `Libre (${formatBytes(current.disk_total_bytes - current.disk_used_bytes)})`, color: "var(--viz-4)" },
              ]}
            />
          ) : (
            <div className="mon-panel__empty" style={{ padding: 0 }}>
              Taille du disque inconnue.
            </div>
          )}
          <span style={{ ...lbl, fontSize: 11, lineHeight: 1.4 }}>Partition des données Docker du serveur. Le détail images / volumes / journaux arrivera avec l'écran Conteneurs.</span>
        </section>
      </div>
    </div>
  );
}

function State({ running }: { running: boolean }) {
  return (
    <span className="mon-state">
      <span style={{ width: 7, height: 7, borderRadius: 99, background: running ? "var(--green-500)" : "var(--red-500)" }} aria-hidden="true" />
      {running ? "En marche" : "Arrêté"}
    </span>
  );
}

/**
 * Tri du tableau : valeur décroissante (CPU ou mémoire), puis l'autre ; une mesure indisponible
 * (`null`) passe en dernier, jamais classée comme un 0.
 */
function byUsage(a: ContainerUsage, b: ContainerUsage, by: "cpu" | "mem"): number {
  const keys = by === "cpu" ? (["cpu_percent", "mem_used_bytes"] as const) : (["mem_used_bytes", "cpu_percent"] as const);
  for (const k of keys) {
    const x = a[k];
    const y = b[k];
    if ((x == null) !== (y == null)) return x == null ? 1 : -1;
    if (x != null && y != null && x !== y) return y - x;
  }
  return 0;
}

function ContainerRow({ c, rank }: { c: ContainerUsage; rank: number }) {
  // En marche mais non lu à temps par l'agent : « — », jamais 0.
  const unknown = c.running && c.cpu_percent == null;
  const mem = c.running && c.mem_used_bytes != null ? formatBytes(c.mem_used_bytes) : "—";
  return (
    <tr className={c.running ? undefined : "mon-row--off"}>
      <td>{mono(rank, "var(--text-subtle)", 11)}</td>
      <td>
        <span className="mon-cell-name">
          {mono(c.name, "var(--text-strong)")}
          {c.role === "component" && <Badge>Compose</Badge>}
        </span>
        {/* Mobile : colonne État masquée, état à côté du nom. */}
        <span className="mon-only-narrow mon-cell-state">
          <State running={c.running} />
        </span>
        <span style={{ ...lbl, fontSize: 11, display: "block", marginTop: 5 }}>
          {c.project_name}
          {c.role === "component" ? ` · service ${c.service_name}` : ""}
        </span>
      </td>
      <td>
        {unknown ? (
          <span className="mon-cell-cpu" title="Mesure indisponible : l'agent n'a pas pu lire ce conteneur à temps.">
            {mono("—", "var(--text-muted)", 11)}
            <span style={{ ...lbl, fontSize: 11 }}>Mesure indisponible</span>
          </span>
        ) : (
          <span className="mon-cell-cpu">
            <Bar v={Math.min(100, c.cpu_percent ?? 0)} />
            {mono(formatPercent(c.cpu_percent), "var(--text-body)", 11)}
          </span>
        )}
        {/* Mobile : colonne Mémoire masquée, mémoire sous le CPU. */}
        <span className="mon-only-narrow mon-cell-mem">Mémoire {mono(mem, "var(--text-muted)", 11)}</span>
      </td>
      <td className="mon-col-wide">{mono(mem, "var(--text-muted)", 11)}</td>
      <td className="mon-col-wide">
        <State running={c.running} />
      </td>
    </tr>
  );
}
