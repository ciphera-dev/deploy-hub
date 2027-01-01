import { useId, type CSSProperties } from "react";

import { Badge, Select, TextField } from "@/design-system";
import type { ExpectedDatabase } from "@/features/connectors/api";
import { ENGINE_LABELS, ENGINE_ORDER, type EngineView } from "@/features/databases/api";
import { EngineLogo } from "@/features/databases/DatabaseRow";
import "@/features/databases/databases.css";

import type { NewProject } from "./api";
import type { SecretMode, VariableToSend, VarInput } from "./ComposePlan";

// Bloc « Base de données » de l'assistant « Nouveau projet » (D11) : une base par entrée
// `expected_databases` de l'analyse (Compose, ou `env-analysis` pour un Dockerfile ou Railpack).
// Par défaut, Ciphera crée la base sur le serveur de la production et fournit la variable ; la
// case « J'utilise ma propre base » (décochée, sauf en mode « Connecter à l'existant » ou sans
// droit de création) fait saisir l'adresse comme un secret, et aucune base n'est créée. Les
// variables liées restent à fournir, mais facultatives tant que la base est créée (M14).
// Aucun texte venu du dépôt n'est rendu comme HTML.

const lbl: CSSProperties = { font: "400 12px/1.4 var(--font-sans)", color: "var(--text-subtle)" };
const body: CSSProperties = { margin: 0, font: "400 12px/1.5 var(--font-sans)", color: "var(--text-body)" };
const hair = "1px solid var(--border-default)";
const box: CSSProperties = { display: "flex", flexDirection: "column", gap: 14, padding: "14px", borderRadius: "var(--radius-lg)", border: hair };

/** Choix de l'utilisateur pour une base ; absent : celui de l'analyse et du mode. */
export interface DatabaseChoice {
  engine?: string;
  version?: string;
  own?: boolean;
}

/** Base attendue et ce qui en sera fait. */
export interface PlannedDatabase {
  expected: ExpectedDatabase;
  engine: string;
  /** Version choisie ; `null` : la plus récente, choisie par le serveur. */
  version: string | null;
  versions: string[];
  /** « J'utilise ma propre base » : aucune base créée, l'adresse est saisie. */
  own: boolean;
  /** Variables liées, sans celles d'une autre base. */
  related: string[];
}

export type NewProjectDatabase = NonNullable<NewProject["databases"]>[number];

/**
 * Bases à proposer. `canCreate` : le rôle a `Databases:Write` et `Variables:Write` (sinon la case
 * est cochée d'office). En mode « Connecter à l'existant », la case est cochée tant que
 * l'utilisateur ne l'a pas changée.
 */
export function plannedDatabases(expected: ExpectedDatabase[], choices: Record<string, DatabaseChoice>, mode: SecretMode, canCreate: boolean, engines: EngineView[] | undefined): PlannedDatabase[] {
  const seen = new Set<string>();
  const unique = expected.filter((e) => !seen.has(e.variable) && !!seen.add(e.variable));
  const mains = new Set(unique.map((e) => e.variable));
  return unique.map((e) => {
    const choice = choices[e.variable] ?? {};
    const engine = !e.engine_certain && choice.engine && ENGINE_ORDER.includes(choice.engine as (typeof ENGINE_ORDER)[number]) ? choice.engine : e.engine;
    const versions = engines?.find((x) => x.engine === engine)?.versions ?? [];
    const version = choice.version && versions.includes(choice.version) ? choice.version : (versions[0] ?? null);
    return { expected: e, engine, version, versions, own: !canCreate || (choice.own ?? mode === "existing"), related: e.related.filter((r) => !mains.has(r)) };
  });
}

/** Noms pris en charge par le bloc (variable de chaque base et variables liées). */
export function databaseNames(expected: ExpectedDatabase[]): Set<string> {
  return new Set(expected.flatMap((e) => [e.variable, ...e.related]));
}

/** Corps `databases[]` de `POST /api/projects` : les bases à créer, rien pour « J'utilise ma propre base ». */
export function databasesToSend(planned: PlannedDatabase[]): NewProjectDatabase[] {
  return planned.filter((p) => !p.own).map((p) => ({ engine: p.engine, variable: p.expected.variable, ...(p.version ? { version: p.version } : {}) }));
}

/**
 * Variables du bloc à envoyer dans `variables[]` : l'adresse saisie pour « J'utilise ma propre
 * base » (secrète), et les variables liées renseignées. Une valeur vide n'est jamais envoyée ; la
 * variable d'une base créée n'y figure jamais (elle est gérée par la base).
 */
export function databaseVariablesToSend(planned: PlannedDatabase[], inputs: Record<string, VarInput>, secretOf: (name: string) => boolean | undefined): VariableToSend[] {
  return planned.flatMap((p) => {
    const out: VariableToSend[] = [];
    const main = inputs[p.expected.variable]?.value ?? "";
    if (p.own && main !== "") out.push({ key: p.expected.variable, value: main, secret: true, mode: "provide" });
    for (const r of p.related) {
      const value = inputs[r]?.value ?? "";
      if (value !== "") out.push({ key: r, value, secret: inputs[r]?.secret ?? secretOf(r) ?? true, mode: "provide" });
    }
    return out;
  });
}

/**
 * Saisies qui manquent : l'adresse de « J'utilise ma propre base » ; une variable liée seulement
 * si la base n'est pas créée et que le fichier l'exige (`requiredOf`). Une base créée ne bloque
 * jamais sur ses variables liées (M14).
 */
export function missingDatabaseInputs(planned: PlannedDatabase[], inputs: Record<string, VarInput>, requiredOf: (name: string) => boolean): string[] {
  const empty = (name: string) => !(inputs[name]?.value ?? "").trim();
  return planned.flatMap((p) => (p.own ? [p.expected.variable, ...p.related.filter(requiredOf)].filter(empty) : []));
}

export interface ExpectedDatabasesProps {
  planned: PlannedDatabase[];
  /** Serveur de la production (nom affiché). */
  serverName: string | null;
  /** Raison pour laquelle ce serveur ne peut pas recevoir de base, `null` s'il le peut. */
  serverProblem: string | null;
  /** Droit de créer une base ; `null` : rôle pas encore connu. */
  canCreate: boolean | null;
  inputs: Record<string, VarInput>;
  secretOf: (name: string) => boolean | undefined;
  requiredOf: (name: string) => boolean;
  onChoice: (variable: string, next: DatabaseChoice) => void;
  onInput: (name: string, next: VarInput) => void;
}

const label = (engine: string) => ENGINE_LABELS[engine] ?? engine;

function DatabaseBlock({ p, serverName, serverProblem, canCreate, inputs, secretOf, requiredOf, onChoice, onInput }: Omit<ExpectedDatabasesProps, "planned"> & { p: PlannedDatabase }) {
  const v = p.expected.variable;
  const noteId = useId();
  const choice = (patch: DatabaseChoice) => onChoice(v, { engine: p.engine, version: p.version ?? undefined, own: p.own, ...patch });
  const server = serverName ?? "le serveur de la production";
  return (
    <section aria-label={`Base de données ${v}`} style={box}>
      <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
        <EngineLogo engine={p.engine} size={28} />
        <h3 style={{ margin: 0, font: "500 13px/1.2 var(--font-sans)", color: "var(--text-strong)" }}>
          Base de données
        </h3>
      </div>
      {p.own ? (
        <p style={body}>{`Aucune base n'est créée : ${v} recevra l'adresse de votre base, saisie ci-dessous.`}</p>
      ) : (
        <p style={body}>
          {`Ciphera va créer une base ${label(p.engine)} sur ${server} et fournir `}
          <span style={{ font: "400 12px/1.5 var(--font-mono)", color: "var(--text-strong)" }}>{v}</span>
          {". 10 Go, reliée à production ; le premier déploiement attend qu'elle soit prête."}
        </p>
      )}
      {!p.own && (
        <div style={{ display: "flex", flexWrap: "wrap", gap: 16, alignItems: "flex-start" }}>
          {!p.expected.engine_certain && (
            <div style={{ display: "flex", flexDirection: "column", gap: 8, flex: "1 1 200px", minWidth: 0 }}>
              <span style={lbl}>Moteur</span>
              <Select ariaLabel={`Moteur de ${v}`} items={ENGINE_ORDER.map((e) => ({ value: e, label: label(e) }))} value={p.engine} onChange={(engine) => choice({ engine, version: undefined })} style={{ width: "100%", height: 36 }} />
              <span style={lbl}>{`Moteur deviné : aucune adresse lue dans ${v}. PostgreSQL par défaut.`}</span>
            </div>
          )}
          {p.versions.length > 0 && (
            <div style={{ display: "flex", flexDirection: "column", gap: 8, flex: "1 1 160px", minWidth: 0 }}>
              <span style={lbl}>Version</span>
              <Select ariaLabel={`Version de ${v}`} items={p.versions.map((x, i) => ({ value: x, label: `${label(p.engine)} ${x}`, badge: i === 0 ? "Récente" : undefined }))} value={p.version ?? p.versions[0]} onChange={(version) => choice({ version })} style={{ width: "100%", height: 36 }} />
            </div>
          )}
        </div>
      )}
      {!p.own && serverProblem && (
        <p role="note" style={body}>{`${server} ne peut pas accueillir de base (${serverProblem}) : la création sera refusée. Choisissez un autre serveur, ou cochez « J'utilise ma propre base ».`}</p>
      )}
      <label style={{ display: "flex", alignItems: "flex-start", gap: 10, cursor: canCreate ? "pointer" : "not-allowed", ...body }}>
        <input type="checkbox" checked={p.own} disabled={!canCreate} aria-describedby={canCreate ? undefined : noteId} onChange={(e) => choice({ own: e.target.checked })} style={{ accentColor: "#8b7cf6", width: 16, height: 16, marginTop: 1, flex: "none" }} />
        J'utilise ma propre base
      </label>
      {canCreate === null && (
        <p id={noteId} role="status" style={lbl}>
          Vérification de vos droits…
        </p>
      )}
      {canCreate === false && (
        <p id={noteId} role="note" style={lbl}>
          Votre rôle ne permet pas de créer une base de données : fournissez l'adresse de la vôtre. La création demande d'écrire les bases et les variables (propriétaire, administrateur ou développeur).
        </p>
      )}
      {p.own && <TextField label={v} mono type="password" autoComplete="new-password" value={inputs[v]?.value ?? ""} onChange={(value) => onInput(v, { ...inputs[v], value, secret: true })} hint="Adresse de connexion de votre base, enregistrée comme secret." />}
      {p.related.length > 0 && (
        <div style={{ display: "flex", flexDirection: "column", gap: 10, paddingTop: 12, borderTop: hair }}>
          <span style={lbl}>{p.own ? "Variables liées" : "Variables liées, facultatives. Valeurs visibles dans Bases de données après création."}</span>
          {p.related.map((r) => {
            const secret = inputs[r]?.secret ?? secretOf(r) ?? true;
            const required = p.own && requiredOf(r);
            return (
              <div key={r} style={{ display: "flex", flexDirection: "column", gap: 6 }}>
                <span style={{ display: "flex", gap: 6 }}>
                  <Badge>À fournir</Badge>
                  <Badge>{required ? "Obligatoire" : "Facultative"}</Badge>
                </span>
                <TextField label={r} mono type={secret ? "password" : "text"} autoComplete={secret ? "new-password" : "off"} value={inputs[r]?.value ?? ""} onChange={(value) => onInput(r, { ...inputs[r], value })} />
              </div>
            );
          })}
        </div>
      )}
    </section>
  );
}

/** Un bloc « Base de données » par base attendue. */
export function ExpectedDatabases({ planned, ...rest }: ExpectedDatabasesProps) {
  if (!planned.length) return null;
  return (
    <>
      {planned.map((p) => (
        <DatabaseBlock key={p.expected.variable} p={p} {...rest} />
      ))}
    </>
  );
}
