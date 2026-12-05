import { useId, type CSSProperties, type ReactNode } from "react";

import type { ComposeAction, ComposeAnalysis, ComposeVariable } from "@/features/connectors/api";
import { Badge, Switch, TextField } from "@/design-system";

// Analyse du fichier Compose dans l'assistant « Nouveau projet » : ce que
// Ciphera va adapter (groupé comme la règle B5) et les variables à renseigner.
// Tout texte venu du dépôt (noms, emplacements, raisons) est rendu comme texte
// React, jamais comme HTML ; le serveur a déjà retiré les caractères invisibles.

const lbl: CSSProperties = { font: "400 12px/1.4 var(--font-sans)", color: "var(--text-subtle)" };
const hair = "1px solid var(--border-default)";
const box: CSSProperties = { display: "flex", flexDirection: "column", gap: 14, padding: "14px", borderRadius: "var(--radius-lg)", border: hair };
const title: CSSProperties = { margin: 0, font: "500 13px/1.2 var(--font-sans)", color: "var(--text-strong)" };
const mono: CSSProperties = { font: "400 12px/1.4 var(--font-mono)", color: "var(--text-body)", overflowWrap: "anywhere" };

/** Ordre et libellés des groupes (B5) ; les points gardés sont repliés à part. */
const GROUPS: { action: ComposeAction; label: string; note?: string }[] = [
  { action: "removed", label: "Retiré" },
  { action: "converted", label: "Converti" },
  { action: "confirm", label: "À confirmer" },
  { action: "refused", label: "Refusé", note: "À corriger dans le dépôt avant de déployer." },
  {
    action: "unsupported",
    label: "Pas encore pris en charge",
    note: "Aujourd'hui, le fichier est refusé tant que ces lignes restent : retirez-les du dépôt pour déployer. Plus tard, Ciphera les retirera lui-même avec un avertissement.",
  },
];

const ACTION_LABEL: Record<ComposeAction, string> = {
  kept: "gardé",
  removed: "retiré",
  converted: "converti",
  confirm: "à confirmer",
  refused: "refusé",
  unsupported: "pas encore pris en charge",
};

function Point({ location, reason, alternative, today, action }: ComposeAnalysis["points"][number]) {
  return (
    <li style={{ display: "flex", flexDirection: "column", gap: 4, padding: "8px 0", borderTop: hair }}>
      <span style={mono}>{location}</span>
      <span style={lbl}>
        {reason}
        {alternative ? ` Alternative : ${alternative}` : ""}
      </span>
      {today && today !== action && (
        <span>
          <Badge>{`Aujourd'hui : ${ACTION_LABEL[today]}`}</Badge>
        </span>
      )}
    </li>
  );
}

/** Le fichier serait-il refusé tel quel par Ciphera aujourd'hui ? */
export function refusedToday(analysis: ComposeAnalysis): boolean {
  return analysis.points.some((p) => (p.today ?? p.action) === "refused");
}

/** Encadré « Ce que Ciphera va adapter ». */
export function AdaptBox({ analysis }: { analysis: ComposeAnalysis }) {
  const id = useId();
  const refused = refusedToday(analysis);
  const kept = analysis.points.filter((p) => p.action === "kept");
  const groups = GROUPS.map((g) => ({ ...g, points: analysis.points.filter((p) => p.action === g.action) })).filter((g) => g.points.length);
  return (
    <section aria-labelledby={id} style={box}>
      <h3 id={id} style={title}>
        Ce que Ciphera va adapter
      </h3>
      {refused && (
        <div role="alert" style={{ padding: "10px 14px", borderRadius: "var(--radius-lg)", background: "rgba(239,68,68,.05)", border: "1px solid rgba(239,68,68,.18)", font: "400 12px/1.4 var(--font-sans)", color: "var(--text-body)" }}>
          Tel quel, ce fichier sera refusé aujourd'hui : corrigez dans le dépôt les points « Refusé » et ceux marqués « Aujourd'hui : refusé », sinon le premier déploiement échouera.
        </div>
      )}
      {!groups.length && <span style={lbl}>Aucune adaptation prévue.</span>}
      {groups.map((g) => (
        <div key={g.action} style={{ display: "flex", flexDirection: "column", gap: 4 }}>
          <h4 style={{ margin: 0, font: "500 12px/1.2 var(--font-sans)", color: "var(--text-muted)" }}>{`${g.label} (${g.points.length})`}</h4>
          {g.note && <span style={lbl}>{g.note}</span>}
          <ul style={{ listStyle: "none", margin: 0, padding: 0 }}>
            {g.points.map((p, i) => (
              <Point key={i} {...p} />
            ))}
          </ul>
        </div>
      ))}
      {kept.length > 0 && (
        <details>
          <summary style={{ ...lbl, cursor: "pointer" }}>{`Gardé tel quel (${kept.length})`}</summary>
          <ul style={{ listStyle: "none", margin: 0, padding: 0 }}>
            {kept.map((p, i) => (
              <Point key={i} {...p} />
            ))}
          </ul>
        </details>
      )}
      {analysis.notices.length > 0 && (
        <ul aria-label="Remarques" style={{ listStyle: "none", margin: 0, padding: 0, display: "flex", flexDirection: "column", gap: 4 }}>
          {analysis.notices.map((n, i) => (
            <li key={i} style={lbl}>
              {n.service ? <span style={mono}>{n.service} : </span> : null}
              {n.message}
            </li>
          ))}
        </ul>
      )}
      {analysis.truncated && <span style={lbl}>Analyse partielle : fichier très volumineux.</span>}
    </section>
  );
}

export interface VarInput {
  value: string;
  /** Choix de l'utilisateur ; absent : celui de l'analyse. */
  secret?: boolean;
}

/** Variables saisissables, dans l'ordre d'affichage (obligatoires d'abord, défauts à la fin). */
export function orderedVariables(analysis: ComposeAnalysis): ComposeVariable[] {
  const rank = { required: 0, empty: 1, suggested: 2, default: 3 } as const;
  return analysis.variables.filter((v) => v.settable).sort((a, b) => rank[a.need] - rank[b.need]);
}

/** Noms des variables obligatoires encore vides. */
export function missingRequired(analysis: ComposeAnalysis | null, inputs: Record<string, VarInput>): string[] {
  if (!analysis) return [];
  return orderedVariables(analysis)
    .filter((v) => v.need === "required" && !(inputs[v.name]?.value ?? "").trim())
    .map((v) => v.name);
}

/** Variables à envoyer avec le projet : seulement celles qui ont une valeur. */
export function variablesToSend(analysis: ComposeAnalysis | null, inputs: Record<string, VarInput>) {
  if (!analysis) return [];
  return orderedVariables(analysis)
    .filter((v) => (inputs[v.name]?.value ?? "") !== "")
    .map((v) => ({ key: v.name, value: inputs[v.name]!.value, secret: inputs[v.name]?.secret ?? v.secret }));
}

/** Ce que Ciphera fait aujourd'hui de la valeur (seulement quand elle ne sert pas telle quelle). */
const TODAY_LABEL: Partial<Record<ComposeVariable["today"], string>> = {
  fails: "Aujourd'hui : le déploiement échoue, Compose exige cette valeur dans le fichier",
  not_applied: "Aujourd'hui : enregistrée, mais pas remplacée dans le fichier",
};

const NEED_LABEL: Record<ComposeVariable["need"], string> = {
  required: "Obligatoire",
  empty: "Vide si absente",
  default: "Valeur par défaut",
  suggested: "Proposée par .env.example",
};

function VariableField({ v, input, onChange }: { v: ComposeVariable; input: VarInput | undefined; onChange: (next: VarInput) => void }) {
  const secret = input?.secret ?? v.secret;
  const value = input?.value ?? "";
  const hint = [v.build ? "figée dans l'image (build.args)" : null, v.places.length ? `utilisée par ${v.places.join(", ")}` : null].filter(Boolean).join(" · ");
  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 8, paddingTop: 12, borderTop: hair }}>
      <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
        {v.need === "required" ? <Badge>Obligatoire</Badge> : <span style={lbl}>{NEED_LABEL[v.need]}</span>}
        {TODAY_LABEL[v.today] && <Badge>{TODAY_LABEL[v.today]}</Badge>}
        <span style={{ flex: 1 }} />
        <span style={{ display: "flex", alignItems: "center", gap: 8, ...lbl }}>
          Secret
          <Switch ariaLabel={`Secret ${v.name}`} checked={secret} onChange={(s) => onChange({ value, secret: s })} />
        </span>
      </div>
      <TextField label={v.name} mono type={secret ? "password" : "text"} autoComplete="off" value={value} onChange={(val) => onChange({ value: val, secret: input?.secret })} hint={hint} />
    </div>
  );
}

/** Champs « Variables à renseigner ». */
export function VariableFields({ analysis, inputs, onChange }: { analysis: ComposeAnalysis; inputs: Record<string, VarInput>; onChange: (name: string, next: VarInput) => void }) {
  const id = useId();
  const all = orderedVariables(analysis);
  const main = all.filter((v) => v.need !== "default");
  const defaults = all.filter((v) => v.need === "default");
  const unsettable = analysis.variables.filter((v) => !v.settable);
  // Toutes les variables, noms non acceptés compris (`${db_pass:?}` échoue aussi).
  const notYet = analysis.variables.some((v) => v.today !== "applied");
  const unsettableFails = unsettable.some((v) => v.today === "fails");
  if (!all.length && !unsettable.length) return null;
  const field = (v: ComposeVariable): ReactNode => <VariableField key={v.name} v={v} input={inputs[v.name]} onChange={(next) => onChange(v.name, next)} />;
  return (
    <section aria-labelledby={id} style={box}>
      <h3 id={id} style={title}>
        Variables à renseigner
      </h3>
      <span style={lbl}>Enregistrées dans l'environnement production. Les valeurs ne sont jamais réaffichées pour un secret.</span>
      {notYet && (
        <span role="note" style={{ ...lbl, color: "var(--text-body)" }}>
          Pour l'instant, Ciphera garde ces valeurs et les donne aux services sous le même nom, mais il ne les écrit pas encore à leur place dans votre fichier
          Compose. Tant que l'étape « interpolation par Ciphera » n'est pas livrée, un fichier qui exige une valeur (écrit {"${NOM:?}"}) ou qui assemble des
          variables (par exemple {"${HOTE}:${PORT}"}) échouera au déploiement, avec le message d'erreur de Compose.
        </span>
      )}
      {main.map(field)}
      {defaults.length > 0 && (
        <details>
          <summary style={{ ...lbl, cursor: "pointer" }}>{`Avec une valeur par défaut (${defaults.length})`}</summary>
          <div style={{ display: "flex", flexDirection: "column", gap: 12, marginTop: 8 }}>{defaults.map(field)}</div>
        </details>
      )}
      {unsettable.length > 0 && (
        <span style={lbl}>
          {"Noms non acceptés comme variables Ciphera (à renommer dans le dépôt) : "}
          <span style={mono}>{unsettable.map((v) => v.name).join(", ")}</span>
          {unsettableFails && ". Certains sont obligatoires dans le fichier : le déploiement échouera tant que ces noms restent."}
        </span>
      )}
    </section>
  );
}
