import { useQueryClient } from "@tanstack/react-query";
import { useEffect, useId, useState, type FormEvent, type ReactNode } from "react";

import { Button, CodeBlock, Icon, Modal, TextField } from "@/design-system";
import { FormError } from "@/features/auth/ui";
import { useStepUp } from "@/features/settings/StepUpModal";

import { SERVERS_QUERY_KEY, useCreateJoinToken, useJoinTokenStatus, type CreatedJoinToken, type Failure, type JoinTokenState, type StepUp } from "./api";
import { countdown, nameProblem } from "./format";

// Servers.jsx#AddServerModal branché sur POST /api/servers/join-tokens et
// GET /api/servers/join-tokens/{id} : nom → confirmation par mot de passe →
// commande à copier (jeton valable 1 h) → sondage toutes les 2 s → serveur
// ajouté, ou jeton expiré. Le choix « conteneur Docker » de la maquette n'est
// pas porté : l'agent s'installe seulement par le script.
//
// La commande contient le jeton : elle ne vit que dans l'état de cette fenêtre
// (ni stockage du navigateur, ni URL, ni journal) et disparaît dès que le
// serveur est ajouté, que le jeton expire ou que la fenêtre se ferme.

/** Refus du lien des agents (agents::enroll::LinkRefusal) : rien à corriger dans la fenêtre. */
const LINK_REFUSALS = new Set(["link_not_reachable", "public_ip_unknown", "public_ip_not_ipv4", "link_family_mismatch"]);
/** Refus portant sur le nom : retour à la première étape. */
const NAME_REFUSALS = new Set(["name_taken", "validation_failed"]);

export const OPERATIONS_DOC = "docs/operations/serveurs.md";

type Step = { kind: "name" } | { kind: "confirm" } | { kind: "link"; message: string } | { kind: "command"; token: CreatedJoinToken } | { kind: "ready"; serverId: string } | { kind: "expired" };

const DESCRIPTION: Record<Step["kind"], string> = {
  name: "L'agent Ciphera s'installe sur la machine à ajouter et rejoint ce panneau par un lien chiffré (QUIC, mTLS).",
  confirm: "Confirmez votre identité pour créer la commande d'installation. Elle n'est affichée qu'une fois.",
  link: "Aucun serveur distant ne pourrait joindre ce panneau pour le moment.",
  command: "Lancez cette commande en root sur la machine à ajouter. Elle contient un jeton à usage unique : ne la partagez pas.",
  ready: "Le serveur a rejoint l'instance.",
  expired: "Le jeton n'a pas été utilisé à temps.",
};

/** Message annoncé (région `role="status"`) pour l'état du jeton. */
function joinMessage(state: JoinTokenState | undefined): string {
  if (state === "connecting") return "Le serveur se connecte…";
  return "En attente du serveur : la commande n'a pas encore été lancée.";
}

function useNow(active: boolean): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!active) return;
    const id = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(id);
  }, [active]);
  return now;
}

export function AddServerModal({ onClose }: { onClose: () => void }) {
  const client = useQueryClient();
  const create = useCreateJoinToken();
  const [name, setName] = useState("");
  const [nameError, setNameError] = useState("");
  const [step, setStep] = useState<Step>({ kind: "name" });
  const token = step.kind === "command" ? step.token : undefined;
  const status = useJoinTokenStatus(token?.id);
  const state = status.data?.status;
  const now = useNow(step.kind === "command");
  const formId = useId();

  // Fin du sondage, ajustée pendant le rendu : la commande (et son jeton) quitte l'état.
  if (step.kind === "command") {
    if (state === "ready" && status.data?.server_id) setStep({ kind: "ready", serverId: status.data.server_id });
    else if (state === "expired") setStep({ kind: "expired" });
  }
  // Serveur ajouté : la liste le montre.
  const added = step.kind === "ready";
  useEffect(() => {
    if (added) void client.invalidateQueries({ queryKey: SERVERS_QUERY_KEY });
  }, [added, client]);

  // Fenêtre fermée : rien ne reste dans le cache des mutations.
  const { reset } = create;
  useEffect(() => () => reset(), [reset]);

  const submitName = (e: FormEvent) => {
    e.preventDefault();
    const problem = nameProblem(name);
    if (problem) return setNameError(problem);
    if (!name.trim()) return;
    setNameError("");
    setStep({ kind: "confirm" });
  };

  const confirm = async (stepUp: StepUp): Promise<Failure | null> => {
    const result = await create.mutateAsync({ name: name.trim(), stepUp });
    // Mot de passe (variables) et jeton (réponse) quittent aussitôt le cache des mutations.
    create.reset();
    if (result.ok) {
      setStep({ kind: "command", token: result.data });
      return null;
    }
    if (LINK_REFUSALS.has(result.code)) {
      setStep({ kind: "link", message: result.message });
      return null;
    }
    if (NAME_REFUSALS.has(result.code)) {
      setNameError(result.message);
      setStep({ kind: "name" });
      return null;
    }
    return result;
  };

  const live = step.kind === "command" ? joinMessage(state) : step.kind === "ready" ? `Serveur ajouté : « ${name.trim()} » a rejoint l'instance.` : step.kind === "expired" ? "Jeton expiré : la commande ne fonctionne plus." : "";

  let body: ReactNode;
  let footer: ReactNode;
  switch (step.kind) {
    case "name":
      body = (
        <form id={formId} onSubmit={submitName} className="srv-form">
          <TextField label="Nom du serveur" placeholder="srv-par-03" mono autoComplete="off" value={name} onChange={(v) => { setName(v); setNameError(""); }} hint="Lettres, chiffres, « - », « _ » et « . » ; 64 caractères au plus." />
          {nameError && <FormError>{nameError}</FormError>}
        </form>
      );
      footer = (
        <>
          <Button onClick={onClose}>Annuler</Button>
          <Button variant="inverse" type="submit" form={formId} disabled={!name.trim()} iconRight="ArrowRight">
            Continuer
          </Button>
        </>
      );
      break;
    case "confirm":
      body = <ConfirmStep name={name.trim()} onBack={() => setStep({ kind: "name" })} run={confirm} />;
      footer = null;
      break;
    case "link":
      body = (
        <div role="alert" className="srv-alert">
          <Icon name="Unplug" size={16} color="#e5b454" />
          <div className="srv-stack">
            <span>{step.message}</span>
            <span>
              Marche à suivre détaillée : <span className="srv-mono">{OPERATIONS_DOC}</span> (« Ouvrir le lien des agents »).
            </span>
          </div>
        </div>
      );
      footer = <Button onClick={onClose}>Annuler</Button>;
      break;
    case "command":
      body = (
        <div className="srv-stack srv-stack--gap">
          <span className="srv-label">Commande à lancer sur le serveur</span>
          <CodeBlock code={step.token.command} />
          <span role="timer" className="srv-label">
            Le jeton expire dans {countdown(step.token.expires_at, now)}
          </span>
        </div>
      );
      footer = null;
      break;
    case "ready":
      body = (
        <a className="srv-link" href={`/servers/${encodeURIComponent(step.serverId)}`}>
          Voir le serveur
          <Icon name="ArrowRight" size={14} />
        </a>
      );
      footer = (
        <Button variant="inverse" onClick={onClose}>
          Terminé
        </Button>
      );
      break;
    case "expired":
      body = <p className="srv-text">Créez un nouveau jeton : une nouvelle commande sera affichée, valable 1 heure.</p>;
      footer = (
        <>
          <Button onClick={onClose}>Annuler</Button>
          <Button variant="inverse" icon="RefreshCw" onClick={() => setStep({ kind: "confirm" })}>
            Créer un nouveau jeton
          </Button>
        </>
      );
      break;
  }

  return (
    <Modal title="Ajouter un serveur" description={DESCRIPTION[step.kind]} width={580} onClose={onClose} footer={footer}>
      {body}
      <p role="status" className="srv-live" data-step={step.kind}>
        {live && <Icon name={step.kind === "ready" ? "CircleCheck" : step.kind === "expired" ? "Clock" : "Loader"} size={13} color={step.kind === "ready" ? "var(--green-500)" : step.kind === "expired" ? "#e5b454" : "var(--text-subtle)"} />}
        {live}
      </p>
    </Modal>
  );
}

/**
 * Confirmation par mot de passe (et code du second facteur) : composant à part, pour que rien
 * n'en reste dans l'état une fois l'étape quittée. Boutons dans le corps de la fenêtre (Entrée
 * valide le formulaire).
 */
function ConfirmStep({ name, onBack, run }: { name: string; onBack: () => void; run: (stepUp: StepUp) => Promise<Failure | null> }) {
  const stepUp = useStepUp();
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState("");
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (!stepUp.ready || busy) return;
    setBusy(true);
    const failure = await run(stepUp.value());
    if (!failure) return;
    setBusy(false);
    setErr(failure.message);
    stepUp.refused(failure);
  };
  return (
    <form onSubmit={(e) => void submit(e)} className="srv-form">
      <p className="srv-text">
        Nouveau serveur : <span className="srv-mono">{name}</span>
      </p>
      {stepUp.fields(() => setErr(""))}
      {err && <FormError>{err}</FormError>}
      <div className="srv-actions">
        <Button onClick={onBack} icon="ArrowLeft">
          Retour
        </Button>
        <Button variant="inverse" type="submit" icon={busy ? "Loader" : "Terminal"} disabled={!stepUp.ready || busy}>
          Créer la commande
        </Button>
      </div>
    </form>
  );
}
