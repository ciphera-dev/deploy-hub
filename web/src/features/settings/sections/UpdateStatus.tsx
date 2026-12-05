import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useId, useState, type FormEvent } from "react";

import { Button, Icon, Modal, Switch, TextField } from "@/design-system";
import { fetchMe, ME_QUERY_KEY, MFA_PENDING } from "@/features/auth/api";
import { FormError } from "@/features/auth/ui";

import { fetchGeneral, fetchSystemVersion, GENERAL_QUERY_KEY, requestUpdate, saveGeneral, SYSTEM_VERSION_PREFIX, SYSTEM_VERSION_QUERY_KEY, type UpdateRequested } from "../api";
import { Card, Note, Pill, Row } from "../ui";
import { runningUpdate, useRunningUpdate } from "../update/update-store";
import { isNewer } from "../update/version";
import { isFinalStep } from "../update/watch";

export { isNewer };

/** Avertissement d'un `latest.json` dont la signature a plus de 120 jours (rien n'est bloque). */
export const LATEST_EXPIRED_MESSAGE = "Impossible de garantir que Ciphera est à jour (métadonnées de version de plus de 120 jours)";

/** Avertissement montre avant la demande (le serveur renvoie le sien avec le 202). */
const BEFORE_UPDATE =
  "Le panneau redémarre pendant l'opération. En cas d'échec, Ciphera revient automatiquement à la version précédente et restaure la base sauvegardée juste avant la mise à jour : les modifications faites pendant la mise à jour (jusqu'à 60 s après le redémarrage) sont perdues.";

const mono = { font: "400 13px/1 var(--font-mono)", color: "var(--text-strong)" } as const;

/** Role du compte charge par le shell, sans nouvelle requete. */
function useRole(): string | null {
  const me = useQuery({ queryKey: ME_QUERY_KEY, queryFn: fetchMe, retryOnMount: false, refetchOnMount: false });
  return me.data && me.data !== MFA_PENDING ? me.data.role : null;
}

/** Confirmation de la mise a jour : avertissement, mot de passe redemande (exige par la route). */
function ConfirmUpdate({ current, target, changelog, onClose, onAccepted }: { current: string; target: string; changelog?: string; onClose: () => void; onAccepted: (r: UpdateRequested) => void }) {
  const formId = useId();
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState("");
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (!password || busy) return;
    setBusy(true);
    const result = await requestUpdate(target, password);
    setBusy(false);
    if (!result.ok) {
      setPassword("");
      setErr(result.message);
      return;
    }
    onAccepted(result.data);
  };
  return (
    <Modal
      title="Mettre à jour Ciphera"
      description={`De ${current} vers ${target}.`}
      width={480}
      onClose={busy ? undefined : onClose}
      footer={
        <>
          <Button onClick={onClose} disabled={busy}>
            Annuler
          </Button>
          <Button type="submit" form={formId} variant="inverse" icon={busy ? "Loader" : "Download"} disabled={!password || busy} aria-busy={busy || undefined}>
            Mettre à jour
          </Button>
        </>
      }
    >
      <form id={formId} onSubmit={(e) => void submit(e)} noValidate style={{ display: "flex", flexDirection: "column", gap: 14 }}>
        <p style={{ margin: 0, display: "flex", gap: 10, padding: "10px 12px", borderRadius: 10, background: "var(--surface-raised)", font: "400 12px/1.45 var(--font-sans)", color: "var(--text-muted)" }}>
          <Icon name="TriangleExclamationPoint" size={14} color="var(--amber-500)" style={{ marginTop: 1 }} />
          <span>{BEFORE_UPDATE}</span>
        </p>
        {changelog && (
          <a href={changelog} target="_blank" rel="noreferrer noopener" style={{ font: "400 12px/1 var(--font-sans)", color: "var(--text-strong)" }}>
            Notes de version de {target}
          </a>
        )}
        <TextField label="Votre mot de passe" type="password" autoComplete="current-password" value={password} onChange={(v) => { setPassword(v); setErr(""); }} />
        {err && <FormError>{err}</FormError>}
      </form>
    </Modal>
  );
}

/** Interrupteur de la verification (Parametres › General, administrateur) : enregistre aussitot. */
function CheckToggle() {
  const client = useQueryClient();
  const general = useQuery({ queryKey: GENERAL_QUERY_KEY, queryFn: fetchGeneral });
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState("");
  const g = general.data;
  const envOff = !!g?.update_check_env_off;
  const toggle = async (on: boolean) => {
    setBusy(true);
    setErr("");
    const result = await saveGeneral({ update_check: on });
    setBusy(false);
    if (!result.ok) {
      setErr(result.message);
      return;
    }
    client.setQueryData(GENERAL_QUERY_KEY, result.data);
    await client.invalidateQueries({ queryKey: SYSTEM_VERSION_PREFIX });
  };
  return (
    <>
      <Row
        t="Vérifier les nouvelles versions"
        d={
          envOff
            ? "Coupée sur le serveur par l'administrateur système (CIPHERA_UPDATE_CHECK=0), prioritaire sur ce réglage."
            : "Deux requêtes GET vers le site des releases (latest.json et sa signature), sans aucune donnée de l'instance."
        }
      >
        <Switch ariaLabel="Vérifier les nouvelles versions" checked={!!g && g.update_check && !envOff} disabled={!g || envOff || busy} onChange={(v) => void toggle(v)} />
      </Row>
      {err && (
        <div style={{ padding: "0 20px 16px" }}>
          <FormError>{err}</FormError>
        </div>
      )}
    </>
  );
}

/**
 * Parametres › General : etat de la mise a jour (`GET /api/system/version`, administrateur),
 * interrupteur de la verification et, pour le proprietaire, bouton de mise a jour. La derniere
 * version n'est connue que si la verification est active (reglage du panneau, sauf
 * `CIPHERA_UPDATE_CHECK=0`) et que `latest.json` est signe par une cle de confiance ; sinon
 * (coupee, injoignable, signature invalide) : « Non vérifiée ».
 */
export function UpdateStatus() {
  const role = useRole();
  const query = useQuery({ queryKey: SYSTEM_VERSION_QUERY_KEY, queryFn: fetchSystemVersion });
  const [confirming, setConfirming] = useState(false);
  const running = useRunningUpdate();
  if (!query.data) return null;
  const { current, latest, latest_expired, changelog_url, update_check_off, update_status } = query.data;
  const newer = latest ? isNewer(latest, current) : false;
  // Demande acceptee (ici, dans un autre onglet, ou en cours sur le serveur) : pas de seconde demande.
  const inProgress = !!running || (!!update_status && !isFinalStep(update_status.state));
  return (
    <Card title="Version de Ciphera" desc="Version installée et dernière version publiée, lue dans les métadonnées signées des releases.">
      <Row t="Version installée" first>
        <span style={mono}>{current}</span>
      </Row>
      <Row
        t="Dernière version publiée"
        d={
          latest
            ? changelog_url && (
                <a href={changelog_url} target="_blank" rel="noreferrer noopener" style={{ color: "var(--text-strong)" }}>
                  Notes de version
                </a>
              )
            : update_check_off
              ? "Vérification coupée."
              : "Vérification impossible pour le moment."
        }
      >
        {latest ? (
          <Pill tone={newer ? "muted" : "ok"} icon={newer ? "ArrowUpRight" : "CircleCheck"} mono>
            {newer ? `${latest} disponible` : latest === current ? `${latest} : à jour` : `À jour (dernière publiée : ${latest})`}
          </Pill>
        ) : (
          <Pill tone="muted" icon="CircleMinus">
            Non vérifiée
          </Pill>
        )}
      </Row>
      <CheckToggle />
      {latest && newer && (
        <Row t="Mise à jour" d="Téléchargée, vérifiée (signature et SHA-256) puis installée par l'updater du serveur, base sauvegardée avant.">
          {role === "owner" ? (
            <Button variant="inverse" icon={inProgress ? "Loader" : "Download"} disabled={inProgress} aria-busy={inProgress || undefined} data-update-action="" onClick={() => setConfirming(true)}>
              {inProgress ? "Mise à jour en cours…" : `Mettre à jour vers ${latest}`}
            </Button>
          ) : (
            <span style={{ font: "400 12px/1.4 var(--font-sans)", color: "var(--text-subtle)" }}>Seul le propriétaire peut lancer la mise à jour</span>
          )}
        </Row>
      )}
      {latest_expired && (
        <Note icon="TriangleExclamationPoint" color="var(--amber-500)">
          <span role="alert">{LATEST_EXPIRED_MESSAGE}</span>
        </Note>
      )}
      {confirming && latest && (
        <ConfirmUpdate
          current={current}
          target={latest}
          changelog={changelog_url ?? undefined}
          onClose={() => setConfirming(false)}
          onAccepted={(r) => {
            setConfirming(false);
            // Ecran d'attente rendu par le shell (UpdateHost), au-dessus de tout le panneau.
            runningUpdate.start({ from: current, to: r.version, notice: r.notice });
          }}
        />
      )}
    </Card>
  );
}
