import { useId, type CSSProperties, type ReactNode } from "react";

import type { ComposeAction, ComposeAnalysis, ComposeBuildArg, ComposeVariable } from "@/features/connectors/api";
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

/** Construction des points D18 (`compose_analysis.rs`) : nom de service avec un point. */
export const DOTTED_SERVICE = "nom de service";

/** Services refusés par D18 : leur nom, qui contient un point, pourrait prendre l'adresse d'une base. */
export function dottedServices(analysis: ComposeAnalysis): string[] {
  return analysis.points.filter((p) => p.construction === DOTTED_SERVICE && p.action === "refused").map((p) => p.location);
}

/** Encadré « Ce que Ciphera va adapter ». */
export function AdaptBox({ analysis }: { analysis: ComposeAnalysis }) {
  const id = useId();
  const refused = refusedToday(analysis);
  const dotted = dottedServices(analysis);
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
      {dotted.length > 0 && (
        <p role="note" style={{ margin: 0, ...lbl, color: "var(--text-body)" }}>
          {`Nom de service refusé : ${dotted.join(", ")}. Un nom de service avec un point pourrait prendre l'adresse réservée à une base de données (<nom>.db.internal). Renommez-le sans point dans le dépôt, par exemple api-internal.`}
        </p>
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
  /** Choix « Générer » de l'utilisateur ; absent : celui du mode. */
  generate?: boolean;
}

/** « Projet neuf » : Ciphera génère les secrets internes ; « Connecter à l'existant » : rien n'est généré. */
export type SecretMode = "new" | "existing";

type GenerateSpec = NonNullable<ComposeVariable["generate"]>;

/** Noms repris par le bloc « Base de données » (variable de la base et variables liées). */
export type Skip = ReadonlySet<string>;
const NONE: Skip = new Set();

/**
 * Variables saisissables, dans l'ordre d'affichage (obligatoires d'abord, défauts à la fin),
 * sans celles que le bloc « Base de données » prend en charge (`skip`).
 */
export function orderedVariables(analysis: ComposeAnalysis, skip: Skip = NONE): ComposeVariable[] {
  const rank = { required: 0, empty: 1, suggested: 2, default: 3 } as const;
  return analysis.variables.filter((v) => v.settable && !skip.has(v.name)).sort((a, b) => rank[a.need] - rank[b.need]);
}

/** La valeur sera-t-elle générée par Ciphera ? Jamais pour une variable « à fournir ». */
export function isGenerated(v: ComposeVariable, input: VarInput | undefined, mode: SecretMode): boolean {
  return v.class === "generate" && !!v.generate && (input?.generate ?? mode === "new");
}

/** Valeur proposée envoyée si le champ reste vide : projet neuf, variable ordinaire, sans défaut dans le fichier. */
function proposal(v: ComposeVariable, mode: SecretMode): string | null {
  return mode === "new" && v.class === "ordinary" && v.need !== "default" && v.proposed ? v.proposed : null;
}

/** Noms des variables obligatoires encore vides (ni générées, ni proposées). */
export function missingRequired(analysis: ComposeAnalysis | null, inputs: Record<string, VarInput>, mode: SecretMode, skip: Skip = NONE): string[] {
  if (!analysis) return [];
  return orderedVariables(analysis, skip)
    .filter((v) => v.need === "required" && !isGenerated(v, inputs[v.name], mode) && !proposal(v, mode) && !(inputs[v.name]?.value ?? "").trim())
    .map((v) => v.name);
}

export type VariableToSend = { key: string; value: string; secret: boolean; mode: "generate" | "provide" | "default"; generate?: GenerateSpec };

/**
 * Variables à envoyer avec le projet : celles à générer (format seulement, la
 * valeur est tirée par le serveur), celles qui ont une valeur et, en projet
 * neuf, les valeurs proposées laissées vides. Une variable vide n'est jamais envoyée.
 */
export function variablesToSend(analysis: ComposeAnalysis | null, inputs: Record<string, VarInput>, mode: SecretMode, skip: Skip = NONE): VariableToSend[] {
  if (!analysis) return [];
  return orderedVariables(analysis, skip).flatMap((v): VariableToSend[] => {
    const input = inputs[v.name];
    if (isGenerated(v, input, mode) && v.generate) return [{ key: v.name, value: "", secret: true, mode: "generate", generate: v.generate }];
    const secret = input?.secret ?? v.secret;
    const value = input?.value ?? "";
    if (value !== "") return [{ key: v.name, value, secret, mode: "provide" }];
    const proposed = proposal(v, mode);
    return proposed ? [{ key: v.name, value: proposed, secret, mode: "default" }] : [];
  });
}

const KIND_LABEL: Record<GenerateSpec["kind"], string> = { hex: "hex", base64: "base64", base64url: "base64url", uuid: "UUID", alnum: "alphanumériques" };

/** Longueur affichée d'une valeur générée (même calcul que le serveur). */
export function formatLabel(spec: GenerateSpec): string {
  const n = spec.length;
  const chars = { hex: 2 * n, base64: 4 * Math.ceil(n / 3), base64url: Math.ceil((4 * n) / 3), uuid: 36, alnum: n }[spec.kind];
  return spec.kind === "uuid" ? "UUID, 36 caractères" : `${chars} caractères ${KIND_LABEL[spec.kind]}`;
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

function VariableField({ v, input, mode, onChange }: { v: ComposeVariable; input: VarInput | undefined; mode: SecretMode; onChange: (next: VarInput) => void }) {
  const generated = isGenerated(v, input, mode);
  const secret = generated || (input?.secret ?? v.secret);
  const value = input?.value ?? "";
  const proposed = proposal(v, mode);
  const hint = [v.build ? "figée dans l'image (build.args)" : null, v.places.length ? `utilisée par ${v.places.join(", ")}` : null].filter(Boolean).join(" · ");
  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 8, paddingTop: 12, borderTop: hair }}>
      <div style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
        {v.need === "required" ? <Badge>Obligatoire</Badge> : <span style={lbl}>{NEED_LABEL[v.need]}</span>}
        {v.class === "provide" && <Badge>À fournir</Badge>}
        {TODAY_LABEL[v.today] && <Badge>{TODAY_LABEL[v.today]}</Badge>}
        <span style={{ flex: 1 }} />
        {v.class === "generate" && v.generate && (
          <span style={{ display: "flex", alignItems: "center", gap: 8, ...lbl }}>
            Générer
            <Switch ariaLabel={`Générer ${v.name}`} checked={generated} onChange={(g) => onChange({ ...input, value, generate: g })} />
          </span>
        )}
        {!generated && (
          <span style={{ display: "flex", alignItems: "center", gap: 8, ...lbl }}>
            Secret
            <Switch ariaLabel={`Secret ${v.name}`} checked={secret} onChange={(s) => onChange({ ...input, value, secret: s })} />
          </span>
        )}
      </div>
      {v.class === "provide" && v.purpose && <span style={lbl}>{v.purpose}</span>}
      {generated && v.generate ? (
        <div style={{ display: "flex", flexDirection: "column", gap: 4 }}>
          <span style={mono}>{v.name}</span>
          <span style={{ ...lbl, color: "var(--text-body)" }}>{`Sera générée par Ciphera (${formatLabel(v.generate)}${v.format_from ? `, d'après ${v.format_from}` : ""})`}</span>
          {hint && <span style={lbl}>{hint}</span>}
        </div>
      ) : (
        <>
          <TextField label={v.name} mono type={secret ? "password" : "text"} autoComplete={secret ? "new-password" : "off"} value={value} onChange={(val) => onChange({ ...input, value: val })} hint={hint} />
          {proposed && <span style={lbl}>{`Proposée : ${proposed} (envoyée si le champ reste vide)`}</span>}
        </>
      )}
    </div>
  );
}

/** Choix « Projet neuf » / « Connecter à l'existant », affiché quand une variable peut être générée. */
function SecretModeChoice({ mode, onMode }: { mode: SecretMode; onMode: (next: SecretMode) => void }) {
  const name = useId();
  const options: { value: SecretMode; label: string; description: string }[] = [
    { value: "new", label: "Projet neuf", description: "Ciphera génère les secrets internes sur le serveur." },
    { value: "existing", label: "Connecter à l'existant", description: "Rien n'est généré : saisissez les valeurs déjà utilisées par vos données." },
  ];
  return (
    <fieldset style={{ display: "flex", flexDirection: "column", gap: 8, margin: 0, padding: 0, border: 0 }}>
      <legend style={{ ...lbl, padding: 0, marginBottom: 8 }}>Secrets internes</legend>
      {options.map((o) => (
        <label key={o.value} style={{ display: "flex", alignItems: "flex-start", gap: 10, cursor: "pointer", font: "400 12px/1.4 var(--font-sans)", color: "var(--text-body)" }}>
          <input type="radio" name={name} checked={mode === o.value} onChange={() => onMode(o.value)} style={{ accentColor: "#8b7cf6", width: 16, height: 16, marginTop: 1, flex: "none" }} />
          <span style={{ display: "flex", flexDirection: "column", gap: 2 }}>
            <span style={{ color: "var(--text-strong)" }}>{o.label}</span>
            <span style={lbl}>{o.description}</span>
          </span>
        </label>
      ))}
      <span style={lbl}>
        Choix modifiable variable par variable. Une valeur générée est enregistrée comme secret et n'est jamais réaffichée, ni dans le panneau, ni dans les journaux.
        Les clés de services tiers ne sont jamais inventées : renseignez-les vous-même.
      </span>
    </fieldset>
  );
}

/** Champs « Variables à renseigner ». */
export function VariableFields({ analysis, inputs, mode, onMode, onChange, skip = NONE }: { analysis: ComposeAnalysis; inputs: Record<string, VarInput>; mode: SecretMode; onMode: (next: SecretMode) => void; onChange: (name: string, next: VarInput) => void; skip?: Skip }) {
  const id = useId();
  const all = orderedVariables(analysis, skip);
  const main = all.filter((v) => v.need !== "default");
  const defaults = all.filter((v) => v.need === "default");
  const unsettable = analysis.variables.filter((v) => !v.settable);
  // Toutes les variables, noms non acceptés compris (`${db_pass:?}` échoue aussi).
  const notYet = analysis.variables.some((v) => v.today !== "applied");
  const unsettableFails = unsettable.some((v) => v.today === "fails");
  const generable = all.some((v) => v.class === "generate" && v.generate);
  if (!all.length && !unsettable.length) return null;
  const field = (v: ComposeVariable): ReactNode => <VariableField key={v.name} v={v} input={inputs[v.name]} mode={mode} onChange={(next) => onChange(v.name, next)} />;
  return (
    <section aria-labelledby={id} style={box}>
      <h3 id={id} style={title}>
        Variables à renseigner
      </h3>
      <span style={lbl}>Enregistrées dans l'environnement production. Les valeurs ne sont jamais réaffichées pour un secret.</span>
      {generable && <SecretModeChoice mode={mode} onMode={onMode} />}
      {notYet && (
        <span role="note" style={{ ...lbl, color: "var(--text-body)" }}>
          Pour l'instant, Ciphera garde ces valeurs et les donne aux services sous le même nom, mais il ne les écrit pas encore à leur place dans votre fichier
          Compose (sauf dans les arguments de build, build.args, qu'il remplace lui-même). Tant que l'étape « interpolation par Ciphera » n'est pas livrée, un fichier qui exige une valeur (écrit {"${NOM:?}"}) ou qui assemble des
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

/** Libellé de la case qui accepte de figer une valeur secrète dans l'image. */
export const FREEZE_LABEL = "Figer cette valeur secrète dans l'image (elle restera lisible dans l'historique de l'image)";
/** Ce qu'on peut faire à la place. */
export const FREEZE_ALTERNATIVES = "Pour ne rien figer, passez plutôt la valeur en variable d'exécution du service, ou lisez-la au build avec RUN --mount=type=secret (prise en charge prévue).";

/** D'où vient la valeur d'un argument (jamais la valeur elle-même). */
function argSource(a: ComposeBuildArg): string {
  const vars = a.variables.join(", ");
  if (a.source === "literal") return "texte du fichier";
  if (a.source === "composed") return `texte du fichier assemblé avec ${vars}`;
  return `variable ${vars} du projet${a.required ? " (obligatoire)" : a.has_default ? ", sinon défaut du fichier" : ", sinon vide"}`;
}

/** Couple confirmable : l'argument et la variable secrète dont sa valeur viendrait. */
export type SecretBuildArg = { arg: string; variable: string };

/** Clé d'une case (argument et variable). */
export const freezeKey = (c: SecretBuildArg) => `${c.arg}/${c.variable}`;

/** Couples distincts (argument, variable secrète générée ou saisie non vide) : une confirmation par couple. */
export function secretBuildArgs(analysis: ComposeAnalysis | null, inputs: Record<string, VarInput>, mode: SecretMode): SecretBuildArg[] {
  if (!analysis) return [];
  const byName = new Map(analysis.variables.map((v) => [v.name, v]));
  const secretVar = (name: string) => {
    const v = byName.get(name);
    const input = inputs[name];
    if (!v) return false;
    // Un secret généré est figé comme un secret saisi : même confirmation.
    if (v.settable && isGenerated(v, input, mode)) return true;
    return (input?.value ?? "") !== "" && (input?.secret ?? v.secret);
  };
  const out = new Map<string, SecretBuildArg>();
  for (const a of analysis.build_args ?? []) {
    for (const variable of a.variables.filter(secretVar)) {
      const c = { arg: a.name, variable };
      out.set(freezeKey(c), c);
    }
  }
  return [...out.values()];
}

/** Confirmations à envoyer avec le projet : cases cochées des couples encore concernés. */
export function buildArgConfirmations(analysis: ComposeAnalysis | null, inputs: Record<string, VarInput>, mode: SecretMode, checked: Record<string, boolean>): SecretBuildArg[] {
  return secretBuildArgs(analysis, inputs, mode).filter((c) => checked[freezeKey(c)]);
}

/** Case « Figer cette valeur secrète dans l'image » (décochée par défaut), qui nomme la variable source quand elle est connue. */
export function FreezeCheckbox({ checked, onChange, disabled, variable }: { checked: boolean; onChange: (next: boolean) => void; disabled?: boolean; variable?: string }) {
  return (
    <label style={{ display: "flex", alignItems: "flex-start", gap: 10, cursor: disabled ? "not-allowed" : "pointer", font: "400 12px/1.4 var(--font-sans)", color: "var(--text-body)" }}>
      <input type="checkbox" checked={checked} disabled={disabled} onChange={(e) => onChange(e.target.checked)} style={{ accentColor: "#8b7cf6", width: 16, height: 16, marginTop: 1, flex: "none" }} />
      {variable ? `${FREEZE_LABEL} : valeur de la variable secrète ${variable}` : FREEZE_LABEL}
    </label>
  );
}

/** Ce que Ciphera garantit sur les valeurs, et ce qu'il ne peut pas empêcher. */
export const BUILD_LOG_NOTE = "Ciphera n'affiche pas ces valeurs et ne les écrit pas dans ses journaux ; votre Dockerfile peut les afficher pendant le build.";

/** Encadré « Arguments de build » : chaque argument, l'origine de sa valeur et, pour un secret, la case à cocher. */
export function BuildArgsBox({ analysis, inputs, mode, checked, onCheck }: { analysis: ComposeAnalysis; inputs: Record<string, VarInput>; mode: SecretMode; checked: Record<string, boolean>; onCheck: (key: string, next: boolean) => void }) {
  const id = useId();
  const args = analysis.build_args ?? [];
  if (!args.length) return null;
  const secret = secretBuildArgs(analysis, inputs, mode);
  const shown = new Set<string>();
  return (
    <section aria-labelledby={id} style={box}>
      <h3 id={id} style={title}>
        Arguments de build
      </h3>
      <span style={lbl}>{`Passés au build de l'image, variables remplacées par Ciphera. ${BUILD_LOG_NOTE}`}</span>
      {secret.length > 0 && <span style={lbl}>{FREEZE_ALTERNATIVES}</span>}
      <ul style={{ listStyle: "none", margin: 0, padding: 0 }}>
        {args.map((a, i) => {
          // Une confirmation vaut pour le nom et la variable : une case par couple, au premier argument de ce nom.
          const ask = shown.has(a.name) ? [] : secret.filter((c) => c.arg === a.name);
          shown.add(a.name);
          const missing = ask.filter((c) => !checked[freezeKey(c)]);
          return (
            <li key={i} style={{ display: "flex", flexDirection: "column", gap: 6, padding: "8px 0", borderTop: hair }}>
              <span data-arg style={mono}>
                {a.name}
              </span>
              <span style={lbl}>{`${a.service} · ${argSource(a)}`}</span>
              {ask.map((c) => (
                <FreezeCheckbox key={c.variable} variable={c.variable} checked={!!checked[freezeKey(c)]} onChange={(next) => onCheck(freezeKey(c), next)} />
              ))}
              {missing.length > 0 && (
                <span role="note" style={{ ...lbl, color: "var(--text-body)" }}>
                  {`Sans cette case, le déploiement sera refusé : ${a.name} vient de la variable secrète ${missing.map((c) => c.variable).join(", ")}.`}
                </span>
              )}
            </li>
          );
        })}
      </ul>
    </section>
  );
}
