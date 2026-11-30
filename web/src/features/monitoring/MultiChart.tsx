import { useEffect, useId, useRef, useState } from "react";

// Monitoring.jsx#MultiChart : plusieurs séries sur un même axe, graduations,
// curseur et info-bulle au survol, cinq libellés en bas. Une valeur absente
// (débit inconnu) coupe la courbe au lieu d'inventer un point. Le tracé est
// décoratif pour les lecteurs d'écran : le résumé (aria-label) et le tableau
// des valeurs (ChartTable) en donnent l'équivalent.

export interface ChartSeries {
  name: string;
  data: (number | null | undefined)[];
  color: string;
  fmt: (v: number) => string;
}

export interface MultiChartProps {
  series: ChartSeries[];
  labels: string[];
  /** Maximum de l'axe ; par défaut le plus grand point (+15 %). */
  yMax?: number;
  yFmt: (v: number) => string;
  /** Résumé lu par les lecteurs d'écran. */
  label: string;
  height?: number;
}

function segments(data: (number | null | undefined)[], x: (i: number) => number, y: (v: number) => number): string {
  let d = "";
  let open = false;
  data.forEach((v, i) => {
    if (v == null) {
      open = false;
      return;
    }
    d += `${open ? "L" : "M"}${x(i).toFixed(1)},${y(v).toFixed(1)} `;
    open = true;
  });
  return d.trim();
}

export function MultiChart({ series, labels, yMax, yFmt, label, height = 200 }: MultiChartProps) {
  const ref = useRef<HTMLDivElement>(null);
  const [w, setW] = useState(700);
  const [idx, setIdx] = useState<number | null>(null);
  const gid = useId().replace(/:/g, "");
  useEffect(() => {
    if (!ref.current || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver((e) => setW(e[0]!.contentRect.width));
    ro.observe(ref.current);
    return () => ro.disconnect();
  }, []);
  const n = labels.length;
  const known = series.flatMap((s) => s.data.filter((v): v is number => v != null));
  const top = yMax ?? Math.max(1, ...known) * 1.15;
  const x = (i: number) => (n > 1 ? (i / (n - 1)) * w : w / 2);
  const y = (v: number) => height - (Math.min(v, top) / top) * height;
  const ticks = [0, 0.25, 0.5, 0.75, 1].map((f) => top * f);
  const at = idx != null && idx < n ? idx : null;
  const first = series[0];
  const area = first && n > 1 ? segments(first.data, x, y) : "";
  return (
    <div className="mon-chart">
      <div className="mon-chart__axis" style={{ height }} aria-hidden="true">
        {ticks.map((t) => (
          <span key={t} style={{ top: y(t) - 6 }}>
            {yFmt(t)}
          </span>
        ))}
      </div>
      <div
        ref={ref}
        role="img"
        aria-label={label}
        onMouseMove={(e) => {
          if (!ref.current || n === 0) return;
          const r = ref.current.getBoundingClientRect();
          setIdx(Math.max(0, Math.min(n - 1, Math.round(((e.clientX - r.left) / (w || 1)) * (n - 1)))));
        }}
        onMouseLeave={() => setIdx(null)}
        style={{ position: "relative", height, cursor: n ? "crosshair" : "default" }}
      >
        <svg width={w} height={height} style={{ position: "absolute", inset: 0, overflow: "visible" }} aria-hidden="true">
          <defs>
            <linearGradient id={`mon-a-${gid}`} x1="0" x2="0" y1="0" y2="1">
              <stop offset="0" stopColor={first?.color ?? "#fff"} stopOpacity=".16" />
              <stop offset="1" stopColor={first?.color ?? "#fff"} stopOpacity="0" />
            </linearGradient>
          </defs>
          {ticks.map((t) => (
            <line key={t} x1="0" x2={w} y1={y(t)} y2={y(t)} stroke="rgba(255,255,255,.07)" strokeDasharray="2 3" />
          ))}
          {area && !area.slice(1).includes("M") && <path d={`${area} L${x(n - 1)},${height} L${x(first!.data.findIndex((v) => v != null))},${height} Z`} fill={`url(#mon-a-${gid})`} />}
          {series.map((s) => (
            <path key={s.name} d={segments(s.data, x, y)} fill="none" stroke={s.color} strokeWidth={1.6} strokeLinejoin="round" />
          ))}
          {n === 1 &&
            series.map((s) => (s.data[0] != null ? <circle key={s.name} cx={x(0)} cy={y(s.data[0])} r="3" fill={s.color} /> : null))}
          {at != null && (
            <>
              <line x1={x(at)} x2={x(at)} y1="0" y2={height} stroke="#555" />
              {series.map((s) => {
                const v = s.data[at];
                return v == null ? null : <circle key={s.name} cx={x(at)} cy={y(v)} r="3.5" fill={s.color} stroke="#0b0b0b" strokeWidth="1.5" />;
              })}
            </>
          )}
        </svg>
        {at != null && (
          <div className="mon-chart__tip" style={x(at) > w * 0.6 ? { right: w - x(at) + 12 } : { left: x(at) + 12 }}>
            <span style={{ font: "500 11px/1 var(--font-sans)", color: "var(--text-strong)" }}>{labels[at]}</span>
            {series.map((s) => {
              const v = s.data[at];
              return (
                <span key={s.name} style={{ display: "flex", alignItems: "center", gap: 8, font: "400 12px/1 var(--font-sans)" }}>
                  <span style={{ width: 8, height: 2, background: s.color }} />
                  <span style={{ flex: 1, color: "var(--text-muted)" }}>{s.name}</span>
                  <span style={{ fontFamily: "var(--font-mono)", color: "var(--text-strong)" }}>{v == null ? "—" : s.fmt(v)}</span>
                </span>
              );
            })}
          </div>
        )}
      </div>
      <div />
      <div className="mon-chart__labels" aria-hidden="true">
        {n > 0 && [0, 0.25, 0.5, 0.75, 1].map((f) => <span key={f}>{labels[Math.round(f * (n - 1))]}</span>)}
      </div>
    </div>
  );
}

/** Tableau équivalent au graphique : au plus `max` lignes réparties sur la série, la plus récente d'abord. */
export function ChartTable({ series, labels, max = 24 }: { series: ChartSeries[]; labels: string[]; max?: number }) {
  const n = labels.length;
  const rows: number[] = [];
  if (n) {
    const stride = Math.max(1, Math.ceil(n / max));
    for (let i = n - 1; i >= 0; i -= stride) rows.push(i);
  }
  return (
    <details className="mon-table-details">
      <summary>Valeurs (tableau)</summary>
      {rows.length === 0 ? (
        <p style={{ margin: "10px 0 0", font: "400 12px/1.4 var(--font-sans)", color: "var(--text-muted)" }}>Aucune mesure sur la période.</p>
      ) : (
        <div className="mon-scroll">
          <table className="mon-table mon-table--compact">
            <thead>
              <tr>
                <th scope="col">Heure</th>
                {series.map((s) => (
                  <th key={s.name} scope="col">
                    {s.name}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {rows.map((i) => (
                <tr key={i}>
                  <th scope="row">{labels[i]}</th>
                  {series.map((s) => {
                    const v = s.data[i];
                    return <td key={s.name}>{v == null ? "—" : s.fmt(v)}</td>;
                  })}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </details>
  );
}
