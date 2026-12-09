import { useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useEffect, useId, useRef, useState, type FormEvent, type ReactNode } from "react";

import { Button, CopyButton, Icon, Modal, TextField, type IconName } from "@/design-system";
import { FormError } from "@/features/auth/ui";
import { useStepUp } from "@/features/settings/StepUpModal";

import { fetchServerOp, isRunning, revokeServer, serverOpsQueryKey, serverQueryKey, SERVERS_QUERY_KEY, setDraining, startServerOp, type Failure, type Server, type ServerOperation, type ServerOpKind, type StepUp } from "./api";
import { OP_KIND_LABEL, opOutcome, REPORTED, validVersion } from "./format";

// Actions de ServerManage.jsx (bouton « Redémarrer » et son menu, lien
// « Réinitialiser le mot de passe root ») branchées sur POST
// /api/servers/{id}/ops, PATCH (drainage) et DELETE (révocation). Le rôle sert
// seulement l'affichage : le plan de contrôle refait chaque contrôle (rôle,
// serveur local, agent hors ligne, action en cours) et fait foi.
//
// Mot de passe du compte et mot de passe root : jamais dans react-query (appels
// directs, sans useMutation), ni stockage, ni URL, ni console. Le mot de passe
// root ne vit que dans l'état de sa fenêtre et disparaît à sa fermeture.

export type Role = "owner" | "admin" | "other";

/**
 * Confirmation par mot de passe (et code du second facteur) d'une action sensible. Le champ du mot
 * de passe prend le focus ; Entrée valide ; un refus vide les champs et s'annonce (role="alert").
 * `run` rend `null` en cas de succès (la fenêtre se ferme alors par `onDone`).
 */
export function StepUpDialog({
  title,
  description,
  action,
  icon,
  danger,
  ready = true,
  children,
  run,
  onClose,
  onDone,
}: {
  title: string;
  description: ReactNode;
  action: string;
  icon: IconName;
  danger?: boolean;
  ready?: boolean;
  children?: ReactNode;
  run: (stepUp: StepUp) => Promise<Failure | null>;
  onClose: () => void;
  onDone: () => void;
}) {
  const stepUp = useStepUp();
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState("");
  const formId = useId();
  const formRef = useRef<HTMLFormElement>(null);
  useEffect(() => {
    const timer = setTimeout(() => formRef.current?.querySelector<HTMLInputElement>("input[type='password']")?.focus(), 0);
    return () => clearTimeout(timer);
  }, []);
  const submit = async (e: FormEvent) => {
    e.preventDefault();
    if (!stepUp.ready || !ready || busy) return;
    setBusy(true);
    const failure = await run(stepUp.value());
    if (!failure) return onDone();
    setBusy(false);
    setErr(failure.message);
    stepUp.refused(failure);
  };
  return (
    <Modal
      title={title}
      description={description}
      width={480}
      onClose={busy ? undefined : onClose}
      footer={
        <>
          <Button onClick={onClose} disabled={busy}>
            Annuler
          </Button>
          <Button variant="inverse" type="submit" form={formId} icon={busy ? "Loader" : icon} disabled={!stepUp.ready || !ready || busy} style={danger ? { background: "var(--red-500)", color: "#fff" } : undefined}>
            {action}
          </Button>
        </>
      }
    >
      <form id={formId} ref={formRef} onSubmit={(e) => void submit(e)} className="srv-form">
        {children}
        {stepUp.fields(() => setErr(""))}
        {err && <FormError>{err}</FormError>}
      </form>
    </Modal>
  );
}

type Dialog = { kind: Exclude<ServerOpKind, "ssh_keys"> } | { kind: "revoke" } | { kind: "root-password"; opId: string };

const OP_TEXT: Record<Exclude<ServerOpKind, "ssh_keys">, { label: string; hint: string; icon: IconName; title: string; description: string; action: string }> = {
  reboot: { label: "Redémarrer", hint: "Redémarre la machine ; ses conteneurs s'arrêtent le temps du redémarrage.", icon: "RotateCw", title: "Redémarrer le serveur ?", description: "Les applications de ce serveur sont indisponibles pendant le redémarrage.", action: "Redémarrer" },
  system_update: { label: "Mettre à jour le système", hint: "Installe les mises à jour des paquets (apt ou dnf).", icon: "Download", title: "Mettre à jour le système ?", description: "Les paquets du système sont mis à jour par l'assistant root du serveur. Cela peut prendre jusqu'à 30 minutes.", action: "Mettre à jour" },
  agent_update: { label: "Mettre à jour l'agent", hint: "Installe une autre version de l'agent Ciphera.", icon: "CircleArrowUp", title: "Mettre à jour l'agent ?", description: "L'agent est remplacé par la version indiquée, puis se reconnecte.", action: "Mettre à jour" },
  renew_cert: { label: "Renouveler le certificat", hint: "Demande un nouveau certificat pour le lien chiffré de l'agent.", icon: "ShieldCheck", title: "Renouveler le certificat de l'agent ?", description: "Le panneau demande le renouvellement ; l'agent installe le nouveau certificat à sa prochaine reconnexion.", action: "Renouveler" },
  reset_root_password: { label: "Réinitialiser le mot de passe root", hint: "Le serveur génère un nouveau mot de passe, affiché une seule fois.", icon: "KeyRound", title: "Réinitialiser le mot de passe root ?", description: "Un nouveau mot de passe root est généré sur le serveur. Il vous est affiché une seule fois, à vous seulement.", action: "Réinitialiser" },
};

function ActionButton({ icon, label, hint, disabled, danger, onClick }: { icon: IconName; label: string; hint: string; disabled?: boolean; danger?: boolean; onClick: () => void }) {
  return (
    <button type="button" className={`srv-action${danger ? " srv-action--danger" : ""}`} disabled={disabled} onClick={onClick}>
      <Icon name={icon} size={15} />
      <span className="srv-stack srv-stack--tight">
        <span className="srv-action__label">{label}</span>
        <span className="srv-sub">{hint}</span>
      </span>
    </button>
  );
}

export function ServerActions({ server: s, role, ops, onStarted, announce }: { server: Server; role: Role; ops: ServerOperation[] | undefined; onStarted: (opId: string) => void; announce: (text: string) => void }) {
  const client = useQueryClient();
  const navigate = useNavigate();
  const [dialog, setDialog] = useState<Dialog | null>(null);
  const [version, setVersion] = useState("");
  const [draining, setDrainingBusy] = useState(false);
  const running = ops?.find(isRunning);
  const admin = role === "owner" || role === "admin";

  const refresh = () => {
    void client.invalidateQueries({ queryKey: serverOpsQueryKey(s.id) });
    void client.invalidateQueries({ queryKey: serverQueryKey(s.id) });
  };

  let note: ReactNode = null;
  if (s.kind === "local") note = "Le serveur local fait tourner le panneau : redémarrage, mises à jour, mot de passe root, drainage et révocation ne se font pas depuis le panneau pour lui.";
  else if (s.status === "revoked") note = "Ce serveur est révoqué : aucune action n'est possible.";
  else if (!admin) note = "Votre rôle permet de consulter ce serveur, pas d'agir dessus.";

  const close = () => {
    setDialog(null);
    setVersion("");
  };

  const runOp = (kind: Exclude<ServerOpKind, "ssh_keys">) => async (stepUp: StepUp) => {
    const result = await startServerOp(s.id, kind, stepUp, kind === "agent_update" ? version.trim() : undefined);
    if (!result.ok) return result;
    onStarted(result.data.op_id);
    refresh();
    if (kind === "reset_root_password") setDialog({ kind: "root-password", opId: result.data.op_id });
    return null;
  };

  const toggleDrain = async () => {
    setDrainingBusy(true);
    const result = await setDraining(s.id, !s.draining);
    setDrainingBusy(false);
    if (!result.ok) return announce(result.message);
    client.setQueryData(serverQueryKey(s.id), result.data);
    void client.invalidateQueries({ queryKey: SERVERS_QUERY_KEY, exact: true });
    announce(result.data.draining ? "Serveur en drainage : il n'est plus choisi pour les nouveaux déploiements." : "Serveur remis en service : il peut de nouveau recevoir des déploiements.");
  };

  const offline = !s.online;
  const rootBlocked = offline || !!running;
  const opKinds: Exclude<ServerOpKind, "ssh_keys">[] = ["reboot", "system_update", "agent_update", "renew_cert"];

  let body: ReactNode;
  if (note) body = <p className="srv-text">{note}</p>;
  else
    body = (
      <>
        {offline && (
          <p className="srv-alert srv-alert--inline">
            <Icon name="Unplug" size={14} color="var(--srv-warn)" />
            L'agent de ce serveur n'est pas connecté : les actions qui passent par lui attendent son retour.
          </p>
        )}
        {s.outdated_agent && (
          <p className="srv-alert srv-alert--inline">
            <Icon name="TriangleExclamationPoint" size={14} color="var(--srv-warn)" />
            Agent à mettre à jour : il ne lit peut-être pas encore les actions signées ; le panneau le dira à l'envoi.
          </p>
        )}
        <div className="srv-actions-grid">
          {opKinds.map((k) => (
            <ActionButton key={k} icon={OP_TEXT[k].icon} label={OP_TEXT[k].label} hint={OP_TEXT[k].hint} disabled={k === "renew_cert" ? offline || !!running : rootBlocked} onClick={() => setDialog({ kind: k })} />
          ))}
          <ActionButton
            icon={s.draining ? "CirclePlay" : "CirclePause"}
            label={s.draining ? "Remettre en service" : "Mettre en drainage"}
            hint={s.draining ? "Le serveur peut de nouveau recevoir des déploiements." : "Plus de nouveaux déploiements ici ; ceux en place restent."}
            disabled={draining}
            onClick={() => void toggleDrain()}
          />
          {role === "owner" && (
            <>
              <ActionButton icon="KeyRound" label={OP_TEXT.reset_root_password.label} hint={OP_TEXT.reset_root_password.hint} disabled={rootBlocked} onClick={() => setDialog({ kind: "reset_root_password" })} />
              <ActionButton icon="Ban" label="Révoquer le serveur" hint="Coupe définitivement son lien avec le panneau." danger onClick={() => setDialog({ kind: "revoke" })} />
            </>
          )}
        </div>
        {running && <p className="srv-sub">Une action est en cours : les actions root attendent son issue.</p>}
      </>
    );

  let modal: ReactNode = null;
  if (dialog?.kind === "revoke")
    modal = (
      <StepUpDialog
        title={`Révoquer ${s.name} ?`}
        description="Le certificat de son agent est refusé dès maintenant et le serveur ne peut plus se reconnecter. Sa ligne et ses mesures restent pour l'historique. Pour le rajouter, il faudra un nouveau jeton."
        action="Révoquer"
        icon="Ban"
        danger
        run={async (stepUp) => {
          const result = await revokeServer(s.id, stepUp);
          return result.ok ? null : result;
        }}
        onClose={close}
        onDone={() => {
          close();
          void client.invalidateQueries({ queryKey: SERVERS_QUERY_KEY });
          void navigate({ to: "/servers" });
        }}
      />
    );
  else if (dialog?.kind === "root-password") modal = <RootPasswordModal serverId={s.id} opId={dialog.opId} onClose={close} />;
  else if (dialog) {
    const t = OP_TEXT[dialog.kind];
    const versionOk = dialog.kind !== "agent_update" || validVersion(version);
    modal = (
      <StepUpDialog title={t.title} description={t.description} action={t.action} icon={t.icon} ready={versionOk} run={runOp(dialog.kind)} onClose={close} onDone={() => (dialog.kind === "reset_root_password" ? undefined : close())}>
        {dialog.kind === "agent_update" && <TextField label="Version visée" placeholder="v0.3.0" mono autoComplete="off" value={version} onChange={setVersion} hint="Au format vX.Y.Z, par exemple v0.3.0." />}
      </StepUpDialog>
    );
  }

  return (
    <section aria-label="Actions sur le serveur" className="srv-card srv-section">
      <h2 className="srv-h2">Actions</h2>
      {body}
      {modal}
    </section>
  );
}

/** Sondage de l'issue du mot de passe root. */
const ROOT_POLL_MS = 2_000;

type RootState = { kind: "waiting" } | { kind: "shown"; password: string } | { kind: "gone" } | { kind: "ended"; op: ServerOperation } | { kind: "error" };

/**
 * Nouveau mot de passe root : lu une seule fois (GET de l'action, `no-store`, hors react-query),
 * gardé dans l'état de cette fenêtre seulement, effacé à sa fermeture.
 */
function RootPasswordModal({ serverId, opId, onClose }: { serverId: string; opId: string; onClose: () => void }) {
  const [state, setState] = useState<RootState>({ kind: "waiting" });
  const [copied, setCopied] = useState("");
  const bodyRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const abort = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    const poll = async () => {
      try {
        const op = await fetchServerOp(serverId, opId, abort.signal);
        if (abort.signal.aborted) return;
        if (op.status === "sent") {
          timer = setTimeout(() => void poll(), ROOT_POLL_MS);
          return;
        }
        if (op.status === "done") setState(op.root_password ? { kind: "shown", password: op.root_password } : { kind: "gone" });
        else setState({ kind: "ended", op });
      } catch {
        if (!abort.signal.aborted) setState({ kind: "error" });
      }
    };
    void poll();
    return () => {
      abort.abort();
      clearTimeout(timer);
    };
  }, [serverId, opId]);

  // Issue connue : focus sur le bouton de fermeture (le mot de passe et sa copie juste avant).
  useEffect(() => {
    if (state.kind === "waiting") return;
    bodyRef.current?.closest<HTMLElement>("[role='dialog']")?.querySelector<HTMLElement>("[data-autofocus]")?.focus();
  }, [state.kind]);

  let body: ReactNode;
  let live = "";
  switch (state.kind) {
    case "waiting":
      live = "Demande envoyée : en attente du nouveau mot de passe rapporté par le serveur…";
      body = null;
      break;
    case "shown":
      live = "Nouveau mot de passe root reçu.";
      body = (
        <>
          <div className="srv-alert" role="note">
            <Icon name="TriangleExclamationPoint" size={16} color="var(--srv-warn)" />
            <span>Il est affiché une seule fois : copiez-le maintenant dans votre gestionnaire de mots de passe. Le panneau ne le garde pas et ne pourra plus le montrer.</span>
          </div>
          <div className="srv-secret">
            <span className="srv-mono srv-secret__value">{state.password}</span>
            <CopyButton value={state.password} label="Copier le mot de passe" onCopied={() => setCopied("Mot de passe copié.")} onFailed={() => setCopied("Copie refusée par le navigateur : sélectionnez le texte.")} />
          </div>
          <p className="srv-sub">Mot de passe {REPORTED}.</p>
        </>
      );
      break;
    case "gone":
      live = "Mot de passe déjà affiché ou expiré.";
      body = <p className="srv-text">Le mot de passe a été changé sur le serveur, mais il a déjà été affiché ou il a expiré (10 minutes). Relancez la réinitialisation pour en obtenir un nouveau.</p>;
      break;
    case "ended":
      live = `Réinitialisation : ${opOutcome(state.op)}.`;
      body = (
        <p className="srv-text">
          {OP_KIND_LABEL[state.op.kind]} : {opOutcome(state.op)}
          {state.op.reported_by_server && ` (${REPORTED})`}
          {state.op.detail && (
            <>
              {" "}
              — <bdi>{state.op.detail}</bdi>
            </>
          )}
        </p>
      );
      break;
    case "error":
      live = "Suivi impossible pour le moment.";
      body = <p className="srv-text">Le suivi de l'action a échoué. Son issue apparaîtra dans l'historique du serveur ; le mot de passe, lui, ne pourra plus être lu après 10 minutes.</p>;
      break;
  }

  return (
    <Modal
      title="Nouveau mot de passe root"
      description="Affiché une seule fois, à vous seulement."
      width={500}
      onClose={onClose}
      footer={
        <Button data-autofocus variant="inverse" onClick={onClose}>
          {state.kind === "shown" ? "J'ai noté le mot de passe" : "Fermer"}
        </Button>
      }
    >
      <div ref={bodyRef} className="srv-body">
        {body}
      </div>
      <p role="status" aria-live="polite" className="srv-live">
        {state.kind === "waiting" && <Icon name="Loader" size={13} color="var(--text-subtle)" />}
        {copied || live}
      </p>
    </Modal>
  );
}
