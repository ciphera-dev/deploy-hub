import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useId, useRef, useState, type CSSProperties } from "react";

import { Button, TextField, useToast } from "@/design-system";
import { BUILD_LOG_NOTE, FREEZE_ALTERNATIVES, FreezeCheckbox } from "@/features/projects/ComposePlan";
import { timeAgo } from "@/features/projects/format";

import { buildArgConfirmationsQueryKey, confirmBuildArg, fetchBuildArgConfirmations, revokeBuildArg } from "./api";

// Arguments de build (`build.args` d'un projet Compose) qu'on accepte de figer
// dans l'image bien que leur valeur vienne d'une variable secrète, par couple
// (argument, variable source) : seules les variables citées ici partent au
// build. Le build refuse un tel argument sans confirmation et son message
// renvoie ici. Écriture réservée aux rôles qui écrivent les variables
// (developer et plus).

const lbl: CSSProperties = { font: "400 12px/1.4 var(--font-sans)", color: "var(--text-subtle)" };
const hair = "1px solid var(--border-subtle)";
const NAME = /^[A-Za-z_][A-Za-z0-9_]{0,127}$/;
const VARIABLE = /^[A-Z_][A-Z0-9_]{0,127}$/;

export function BuildArgConfirmations({ projectId, env, canEdit }: { projectId: string; env: string; canEdit: boolean }) {
  const id = useId();
  const client = useQueryClient();
  const { flash } = useToast();
  const key = buildArgConfirmationsQueryKey(projectId, env);
  const query = useQuery({ queryKey: key, queryFn: () => fetchBuildArgConfirmations(projectId, env) });
  const [name, setName] = useState("");
  const [variable, setVariable] = useState("");
  const [checked, setChecked] = useState(false);
  const busy = useRef(false);
  const trimmed = name.trim();
  const source = variable.trim();
  const validName = NAME.test(trimmed);
  const validVariable = VARIABLE.test(source);

  const guarded = async (fn: () => Promise<void>) => {
    if (busy.current) return;
    busy.current = true;
    try {
      await fn();
    } finally {
      busy.current = false;
    }
  };
  const confirm = () =>
    guarded(async () => {
      const result = await confirmBuildArg(projectId, env, trimmed, source);
      if (!result.ok) return flash(result.message, 5000);
      client.setQueryData(key, result.list);
      setName("");
      setVariable("");
      setChecked(false);
      flash(`${trimmed} pourra figer ${source} dans l'image au prochain déploiement`);
    });
  const revoke = (arg: string, from: string) =>
    guarded(async () => {
      const result = await revokeBuildArg(projectId, env, arg, from);
      if (!result.ok) return flash(result.message, 5000);
      await client.invalidateQueries({ queryKey: key });
      flash("Confirmation retirée");
    });

  // Lecture refusée ou en cours : rien à montrer (le tableau des variables dit déjà l'accès).
  if (!query.data) return null;
  const rows = query.data;
  return (
    <section aria-labelledby={id} style={{ display: "flex", flexDirection: "column", gap: 12, padding: "14px 16px", borderRadius: "var(--radius-lg)", border: "1px solid var(--border-default)" }}>
      <h3 id={id} style={{ margin: 0, font: "500 13px/1 var(--font-sans)", color: "var(--text-strong)" }}>
        Arguments de build secrets
      </h3>
      <span style={lbl}>
        {"Un argument de build (build.args du fichier Compose) qui vient d'une variable secrète est refusé tant que le couple argument et variable n'est pas confirmé ici : sa valeur resterait lisible dans l'historique de l'image. Seules les variables secrètes confirmées sont transmises au build. "}
        {`${BUILD_LOG_NOTE} `}
        {FREEZE_ALTERNATIVES}
      </span>
      {rows.map((r) => (
        <div key={`${r.arg}/${r.variable}`} data-testid={`build-arg-${r.arg}-${r.variable}`} style={{ display: "flex", flexWrap: "wrap", alignItems: "center", gap: 12, paddingTop: 10, borderTop: hair }}>
          <span style={{ font: "500 12px/1 var(--font-mono)", color: "var(--text-strong)", overflowWrap: "anywhere" }}>{r.arg}</span>
          <span style={{ ...lbl, flex: 1 }}>{`variable secrète ${r.variable} · confirmé ${timeAgo(r.confirmed_at)} par ${r.confirmed_by ?? "un compte supprimé"}`}</span>
          {canEdit && (
            <Button size="sm" onClick={() => void revoke(r.arg, r.variable)}>
              Retirer
            </Button>
          )}
        </div>
      ))}
      {!rows.length && <span style={lbl}>Aucun argument confirmé.</span>}
      {canEdit && (
        <div style={{ display: "flex", flexDirection: "column", gap: 10, paddingTop: 10, borderTop: hair }}>
          <TextField label="Nom de l'argument" mono autoComplete="off" value={name} onChange={setName} placeholder="API_TOKEN" hint={trimmed && !validName ? "Lettres, chiffres et _, sans commencer par un chiffre." : "Tel qu'il est écrit dans build.args."} />
          <TextField label="Variable secrète source" mono autoComplete="off" value={variable} onChange={setVariable} placeholder="SENTRY_TOKEN" hint={source && !validVariable ? "Majuscules, chiffres et _, sans commencer par un chiffre." : "La variable du projet dont l'argument prend la valeur."} />
          <FreezeCheckbox checked={checked} onChange={setChecked} variable={validVariable ? source : undefined} />
          <span>
            <Button variant="inverse" disabled={!validName || !validVariable || !checked} onClick={() => void confirm()}>
              Confirmer
            </Button>
          </span>
        </div>
      )}
    </section>
  );
}
