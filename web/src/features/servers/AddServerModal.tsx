import { useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useEffect, useId, useRef, useState, type FormEvent, type ReactNode } from "react";

import { Button, CodeBlock, Icon, Modal, TextField } from "@/design-system";
import { FormError } from "@/features/auth/ui";
import { useStepUp } from "@/features/settings/StepUpModal";
import { ApiError } from "@/lib/api/errors";

import { joinTokenLapsed, SERVERS_QUERY_KEY, useCreateJoinToken, useJoinTokenStatus, type CreatedJoinToken, type Failure, type StepUp } from "./api";
import { countdown, nameProblem } from "./format";

// Servers.jsx#AddServerModal branché sur POST /api/servers/join-tokens et
// GET /api/servers/join-tokens/{id} : nom → confirmation par mot de passe →
// commande à copier (jeton valable 1 h) → sondage toutes les 2 s → serveur
// ajouté, ou jeton expiré. Le choix « conteneur Docker » de la maquette n'est
// pas porté : l'agent s'installe seulement par le script.
//
// La commande contient le jeton : elle ne vit que dans l'état de cette fenêtre
// (ni stockage du navigateur, ni URL, ni journal, ni cache de react-query) et
// disparaît dès que le serveur est ajouté, que le jeton expire ou que la
// fenêtre se ferme. Tant qu'elle est affichée, la fenêtre ne se ferme qu'après
// confirmation : le nom reste réservé jusqu'à l'expiration du jeton.
// La commande renvoyée par le serveur lit la chaîne de jonction à l'invite
// (`--join-prompt`, saisie sans écho) : la chaîne n'apparaît jamais dans la
// liste des processus du serveur ; elle est montrée à part, à coller quand
// l'installeur la demande.

/** Refus du lien des agents (agents::enroll::LinkRefusal) : rien à corriger dans la fenêtre. */
const LINK_REFUSALS = new Set(["link_not_reachable", "public_ip_unknown", "public_ip_not_ipv4", "link_family_mismatch"]);

export const OPERATIONS_DOC = "docs/operations/serveurs.md";

/**
 * 409 `ops_signer_unavailable` (vérifié avant le mot de passe) : la clé de signature des ordres du
 * panneau est illisible. Rien à corriger dans la fenêtre : la marche à suivre est celle de
 * `docs/operations/serveurs.md` § 7.
 */
export const OPS_SIGNER_STEPS =
  "La clé de signature des ordres de ce panneau est illisible : un serveur ajouté maintenant ne pourrait recevoir aucune action. Sur le plan de contrôle, consultez le journal du service (journalctl -u ciphera), rendez le fichier /etc/ciphera/tls/ops-sign.key au compte ciphera en mode 600 (chown ciphera /etc/ciphera/tls/ops-sign.key && chmod 600 /etc/ciphera/tls/ops-sign.key), puis redémarrez le service.";

type Step = { kind: "name" } | { kind: "confirm" } | { kind: "link"; message: string } | { kind: "signer" } | { kind: "command"; token: CreatedJoinToken } | { kind: "ready"; serverId?: string } | { kind: "expired" };

const DESCRIPTION: Record<Step["kind"], string> = {
  name: "L'agent Ciphera s'installe sur la machine à ajouter et rejoint ce panneau par un lien chiffré (QUIC, mTLS).",
  confirm: "Confirmez votre identité pour créer la commande d'installation. Elle n'est affichée qu'une fois.",
  link: "Aucun serveur distant ne pourrait joindre ce panneau pour le moment.",
  signer: "Le panneau ne peut pas signer les actions des serveurs : aucun serveur ne peut être ajouté pour le moment.",
  command: "Lancez cette commande en root sur la machine à ajouter, puis collez la chaîne de jonction quand elle est demandée. La chaîne contient un jeton à usage unique : ne la partagez pas. Le nom reste réservé jusqu'à l'expiration du jeton.",
  ready: "Le serveur a rejoint l'instance.",
  expired: "Le jeton n'a pas été utilisé à temps.",
};

/** Heure locale d'une échéance : « 14:32 ». */
const clock = (iso: string) => new Date(iso).toLocaleTimeString("fr-FR", { hour: "2-digit", minute: "2-digit" });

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
  const createJoinToken = useCreateJoinToken();
  const [name, setName] = useState("");
  const [nameError, setNameError] = useState("");
  const [step, setStep] = useState<Step>({ kind: "name" });
  // Demande de fermeture pendant l'affichage de la commande : confirmation.
  const [closing, setClosing] = useState(false);
  const token = step.kind === "command" ? step.token : undefined;
  const now = useNow(step.kind === "command");
  const status = useJoinTokenStatus(token);
  const state = status.data?.status;
  const gone = status.error instanceof ApiError && status.error.status === 404;
  // Échéance passée, jeton pris : le serveur termine sa connexion (la commande ne sert plus).
  const late = !!token && now >= Date.parse(token.expires_at);
  const formId = useId();
  const bodyRef = useRef<HTMLDivElement>(null);

  // Fin du sondage, ajustée pendant le rendu : la commande (et son jeton) quitte l'état.
  if (step.kind === "command") {
    if (state === "ready") setStep({ kind: "ready", serverId: status.data?.server_id ?? undefined });
    else if (state === "expired" || gone || joinTokenLapsed(step.token.expires_at, state, status.dataUpdatedAt, now)) {
      setStep({ kind: "expired" });
      setClosing(false);
    }
  }
  // Serveur ajouté : la liste le montre.
  const added = step.kind === "ready";
  useEffect(() => {
    if (added) void client.invalidateQueries({ queryKey: SERVERS_QUERY_KEY });
  }, [added, client]);

  // Focus à chaque étape : élément marqué, sinon premier champ, sinon premier bouton du corps.
  const focusKey = `${step.kind}:${closing}`;
  useEffect(() => {
    const timer = setTimeout(() => {
      const dialog = bodyRef.current?.closest<HTMLElement>("[role='dialog']");
      const target = dialog?.querySelector<HTMLElement>("[data-autofocus]") ?? bodyRef.current?.querySelector<HTMLElement>("input, button, a[href]");
      target?.focus();
    }, 0);
    return () => clearTimeout(timer);
  }, [focusKey]);

  // Fermeture (fond, Échap, croix, boutons) : confirmée tant que la commande est affichée.
  const requestClose = () => (step.kind === "command" && !late ? setClosing(true) : onClose());

  const submitName = (e: FormEvent) => {
    e.preventDefault();
    const problem = nameProblem(name);
    if (problem) return setNameError(problem);
    if (!name.trim()) return;
    setNameError("");
    setStep({ kind: "confirm" });
  };

  const confirm = async (stepUp: StepUp): Promise<Failure | null> => {
    const result = await createJoinToken(name.trim(), stepUp);
    if (result.ok) {
      setStep({ kind: "command", token: result.data });
      return null;
    }
    if (LINK_REFUSALS.has(result.code)) {
      setStep({ kind: "link", message: result.message });
      return null;
    }
    // Refus d'avant le mot de passe : aucun essai consommé, rien à ressaisir.
    if (result.code === "ops_signer_unavailable") {
      setStep({ kind: "signer" });
      return null;
    }
    // Nom pris : retour à la première étape. Un 422 (code trop long, corps refusé) reste ici.
    if (result.code === "name_taken") {
      setNameError(result.message);
      setStep({ kind: "name" });
      return null;
    }
    return result;
  };

  let live = "";
  if (step.kind === "command") {
    if (status.isError) live = "Suivi momentanément interrompu, nouvelle tentative…";
    else if (state === "connecting") live = late ? "Le jeton a été utilisé à temps : le serveur termine sa connexion…" : "Le serveur se connecte…";
    else live = "En attente du serveur : la commande n'a pas encore été lancée.";
  } else if (step.kind === "ready") live = `Serveur ajouté : « ${name.trim()} » a rejoint l'instance.`;
  else if (step.kind === "expired") live = "Jeton expiré : la commande ne fonctionne plus.";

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
          <Icon name="Unplug" size={16} color="var(--srv-warn)" />
          <div className="srv-stack">
            <span>{step.message}</span>
            <span>
              Marche à suivre détaillée : <span className="srv-mono">{OPERATIONS_DOC}</span> (« Ouvrir le lien des agents »).
            </span>
          </div>
        </div>
      );
      footer = (
        <Button data-autofocus onClick={onClose}>
          Annuler
        </Button>
      );
      break;
    case "signer":
      body = (
        <div role="alert" className="srv-alert">
          <Icon name="KeyRound" size={16} color="var(--srv-warn)" />
          <div className="srv-stack">
            <span>{OPS_SIGNER_STEPS}</span>
            <span>
              Marche à suivre détaillée : <span className="srv-mono">{OPERATIONS_DOC}</span> (« Clé de signature des ordres »).
            </span>
          </div>
        </div>
      );
      footer = (
        <Button data-autofocus onClick={onClose}>
          Fermer
        </Button>
      );
      break;
    case "command":
      if (closing && !late) {
        body = (
          <div className="srv-alert" role="group" aria-label="Fermer sans la commande ?">
            <Icon name="TriangleExclamationPoint" size={16} color="var(--srv-warn)" />
            <div className="srv-stack">
              <strong>Fermer la fenêtre ?</strong>
              <span>
                La commande ne sera plus affichée. Le nom « {name.trim()} » reste réservé jusqu'à {clock(step.token.expires_at)}, expiration du jeton. Si elle n'a pas été lancée, un nouvel ajout sous ce nom ne sera possible qu'après.
              </span>
            </div>
          </div>
        );
        footer = (
          <>
            <Button data-autofocus onClick={() => setClosing(false)}>
              Revenir à la commande
            </Button>
            <Button variant="inverse" onClick={onClose}>
              Fermer définitivement
            </Button>
          </>
        );
        break;
      }
      // Échéance passée : la commande ne fonctionne plus, elle n'est plus affichée.
      if (late) {
        body = null;
        footer = <Button onClick={onClose}>Fermer la fenêtre</Button>;
        break;
      }
      body = (
        <div className="srv-stack srv-stack--gap">
          <span className="srv-label">1. Commande à lancer sur le serveur</span>
          <CodeBlock code={step.token.command} copyLabel="Copier la commande" />
          <span className="srv-label">2. Chaîne de jonction, à coller quand l'installeur la demande (la saisie reste masquée)</span>
          <CodeBlock code={step.token.join} copyLabel="Copier la chaîne de jonction" />
          <span role="timer" className="srv-label">
            Le jeton expire dans {countdown(step.token.expires_at, now)}
          </span>
        </div>
      );
      footer = (
        <Button icon="Check" onClick={requestClose}>
          J'ai copié la commande, fermer
        </Button>
      );
      break;
    case "ready":
      body = step.serverId ? (
        <Link className="srv-link" to="/servers/$serverId" params={{ serverId: step.serverId }}>
          Voir le serveur
          <Icon name="ArrowRight" size={14} />
        </Link>
      ) : null;
      footer = (
        <Button variant="inverse" data-autofocus onClick={onClose}>
          Terminé
        </Button>
      );
      break;
    case "expired":
      body = <p className="srv-text">Créez un nouveau jeton : une nouvelle commande sera affichée, valable 1 heure.</p>;
      footer = (
        <>
          <Button onClick={onClose}>Annuler</Button>
          <Button variant="inverse" icon="RefreshCw" data-autofocus onClick={() => setStep({ kind: "confirm" })}>
            Créer un nouveau jeton
          </Button>
        </>
      );
      break;
  }

  return (
    <Modal title="Ajouter un serveur" description={DESCRIPTION[step.kind]} width={580} onClose={requestClose} footer={footer}>
      <div ref={bodyRef} className="srv-body">
        {body}
      </div>
      <p role="status" className="srv-live" data-step={step.kind}>
        {live && <Icon name={step.kind === "ready" ? "CircleCheck" : step.kind === "expired" || status.isError ? "Clock" : "Loader"} size={13} color={step.kind === "ready" ? "var(--green-500)" : step.kind === "expired" || status.isError ? "var(--srv-warn)" : "var(--text-subtle)"} />}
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
        <Button onClick={onBack} icon="ArrowLeft" disabled={busy}>
          Retour
        </Button>
        <Button variant="inverse" type="submit" icon={busy ? "Loader" : "Terminal"} disabled={!stepUp.ready || busy}>
          Créer la commande
        </Button>
      </div>
    </form>
  );
}
