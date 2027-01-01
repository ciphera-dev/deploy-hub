import { useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useEffect, useId, useRef, useState, type FormEvent, type ReactNode } from "react";

import { Button, CopyButton, Icon, Modal, TextField, type IconName } from "@/design-system";
import { FormError } from "@/features/auth/ui";
import { useStepUp } from "@/features/settings/StepUpModal";

import { ApiError } from "@/lib/api/errors";

import { fetchServerEnvironments, fetchServerOp, hostedEnvironmentsMessage, isRunning, revokeServer, serverEnvironmentsQueryKey, serverOpsQueryKey, serverQueryKey, SERVERS_QUERY_KEY, setDraining, startServerOp, type Failure, type Server, type ServerOperation, type ServerOpKind, type ServerRights, type StepUp } from "./api";
import { OP_KIND_LABEL, opOutcome, REPORTED, validVersion } from "./format";

// Actions de ServerManage.jsx (bouton « Redémarrer » et son menu, lien
// « Réinitialiser le mot de passe root ») branchées sur POST
// /api/servers/{id}/ops, PATCH (drainage) et DELETE (révocation). Le rôle sert
// seulement l'affichage : le plan de contrôle refait chaque contrôle (rôle,
// serveur local, agent hors ligne, action en cours) et fait foi.
//
// Mot de passe du compte et mot de passe root : jamais dans react-query (appels
// directs, sans useMutation), ni stockage, ni URL, ni console. Le mot de passe
// root ne vit que dans l'état de sa fenêtre et disparaît à sa fermeture ; tant
// que le panneau le garde (10 minutes, demandeur seulement), il se relit depuis
// l'historique tant qu'il n'a pas été affiché.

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
          <Button variant={danger ? "danger" : "inverse"} type="submit" form={formId} icon={busy ? "Loader" : icon} disabled={!stepUp.ready || !ready || busy}>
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

type Dialog = { kind: Exclude<ServerOpKind, "ssh_keys"> } | { kind: "revoke" };

const OP_TEXT: Record<Exclude<ServerOpKind, "ssh_keys">, { label: string; hint: string; icon: IconName; title: string; description: string; action: string }> = {
  reboot: { label: "Redémarrer", hint: "Redémarre la machine ; ses conteneurs s'arrêtent le temps du redémarrage.", icon: "RotateCw", title: "Redémarrer le serveur ?", description: "Les applications de ce serveur sont indisponibles pendant le redémarrage.", action: "Redémarrer" },
  system_update: { label: "Mettre à jour le système", hint: "Installe les mises à jour des paquets (apt ou dnf).", icon: "Download", title: "Mettre à jour le système ?", description: "Les paquets du système sont mis à jour par l'assistant root du serveur. Cela peut prendre jusqu'à 30 minutes.", action: "Mettre à jour" },
  agent_update: { label: "Mettre à jour l'agent", hint: "Installe une autre version de l'agent Ciphera.", icon: "CircleArrowUp", title: "Mettre à jour l'agent ?", description: "L'agent est remplacé par la version indiquée, puis se reconnecte.", action: "Mettre à jour" },
  renew_cert: { label: "Renouveler le certificat", hint: "Demande un nouveau certificat pour le lien chiffré de l'agent.", icon: "ShieldCheck", title: "Renouveler le certificat de l'agent ?", description: "Le panneau demande le renouvellement ; l'agent installe le nouveau certificat à sa prochaine reconnexion.", action: "Renouveler" },
  reset_root_password: { label: "Réinitialiser le mot de passe root", hint: "Le serveur génère un nouveau mot de passe, affiché une seule fois.", icon: "KeyRound", title: "Réinitialiser le mot de passe root ?", description: "Un nouveau mot de passe root est généré sur le serveur. Il vous est affiché une seule fois, à vous seulement.", action: "Réinitialiser" },
};

/** Bouton d'action : le libellé fait le nom accessible, l'aide sa description. */
function ActionButton({ icon, label, hint, disabled, danger, onClick }: { icon: IconName; label: string; hint: string; disabled?: boolean; danger?: boolean; onClick: () => void }) {
  const hintId = useId();
  return (
    <button type="button" className={`srv-action${danger ? " srv-action--danger" : ""}`} disabled={disabled} onClick={onClick} aria-describedby={hintId}>
      <Icon name={icon} size={15} />
      <span className="srv-stack srv-stack--tight">
        <span className="srv-action__label">{label}</span>
        <span className="srv-sub" id={hintId} aria-hidden="true">
          {hint}
        </span>
      </span>
    </button>
  );
}

export function ServerActions({
  server: s,
  rights,
  ops,
  onStarted,
  onRootPassword,
  announce,
}: {
  server: Server;
  rights: ServerRights;
  ops: ServerOperation[] | undefined;
  onStarted: (opId: string) => void;
  /** Réinitialisation acceptée : la page ouvre la fenêtre du mot de passe root. */
  onRootPassword: (opId: string) => void;
  announce: (text: string) => void;
}) {
  const client = useQueryClient();
  const navigate = useNavigate();
  const [dialog, setDialog] = useState<Dialog | null>(null);
  const [version, setVersion] = useState("");
  const [draining, setDrainingBusy] = useState(false);
  const running = ops?.find(isRunning);

  const refresh = () => {
    void client.invalidateQueries({ queryKey: serverOpsQueryKey(s.id) });
    void client.invalidateQueries({ queryKey: serverQueryKey(s.id) });
  };

  let note: ReactNode = null;
  if (s.kind === "local") note = "Le serveur local fait tourner le panneau : redémarrage, mises à jour, mot de passe root, drainage et révocation ne se font pas depuis le panneau pour lui.";
  else if (s.status === "revoked") note = "Ce serveur est révoqué : aucune action n'est possible.";
  else if (!rights.administer) note = "Votre rôle permet de consulter ce serveur, pas d'agir dessus.";

  const close = () => {
    setDialog(null);
    setVersion("");
  };

  const runOp = (kind: Exclude<ServerOpKind, "ssh_keys">) => async (stepUp: StepUp) => {
    const result = await startServerOp(s.id, kind, stepUp, kind === "agent_update" ? version.trim() : undefined);
    if (!result.ok) return result;
    onStarted(result.data.op_id);
    refresh();
    if (kind === "reset_root_password") onRootPassword(result.data.op_id);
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
          {rights.owner && (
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
        description="Le certificat de son agent est refusé dès maintenant et le serveur ne peut plus se reconnecter. Les conteneurs déjà présents sur ce serveur y restent : le panneau ne peut plus les retirer. Sa ligne et ses mesures restent pour l'historique. Pour le rajouter, il faudra un nouveau jeton."
        action="Révoquer"
        icon="Ban"
        danger
        run={async (stepUp) => {
          const result = await revokeServer(s.id, stepUp);
          if (result.ok) return null;
          // Bases encore présentes (nommées par le serveur) : supprimées depuis la page Bases de données.
          if (result.code === "server_has_databases") return { ...result, message: `${result.message} Supprimez-les depuis la page Bases de données avant de révoquer ce serveur.` };
          if (result.code !== "server_has_environments") return result;
          // Environnements encore placés : la liste à jour, nommée projet par projet.
          const hosted = await fetchServerEnvironments(s.id).catch(() => null);
          void client.invalidateQueries({ queryKey: serverEnvironmentsQueryKey(s.id) });
          return hosted?.length ? { ...result, message: hostedEnvironmentsMessage(hosted) } : result;
        }}
        onClose={close}
        onDone={() => {
          close();
          void client.invalidateQueries({ queryKey: SERVERS_QUERY_KEY });
          void navigate({ to: "/servers" });
        }}
      />
    );
  else if (dialog) {
    const t = OP_TEXT[dialog.kind];
    const versionOk = dialog.kind !== "agent_update" || validVersion(version);
    modal = (
      <StepUpDialog title={t.title} description={t.description} action={t.action} icon={t.icon} ready={versionOk} run={runOp(dialog.kind)} onClose={close} onDone={close}>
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
/** Plafond du délai entre deux essais après une erreur passagère. */
const ROOT_RETRY_MAX_MS = 10_000;
/** Durée pendant laquelle le panneau garde le mot de passe pour le demandeur (agents::ops::RootPasswords). */
export const ROOT_PASSWORD_WINDOW_MS = 10 * 60_000;

type RootState = { kind: "waiting"; retrying: boolean } | { kind: "shown"; password: string } | { kind: "gone" } | { kind: "ended"; op: ServerOperation } | { kind: "error"; denied: boolean };

/** Erreur définitive : action inconnue, refusée à ce compte, ou mot de passe expiré. */
const finalError = (e: unknown) => e instanceof ApiError && (e.status === 403 || e.status === 404 || e.status === 410);

/**
 * Nouveau mot de passe root : lu une seule fois (GET de l'action, `no-store`, hors react-query),
 * gardé dans l'état de cette fenêtre seulement, effacé à sa fermeture. Une erreur passagère
 * (réseau, 5xx) relance le suivi avec un délai croissant, jusqu'à la fin de la fenêtre de 10
 * minutes ; fermer avant d'avoir lu le mot de passe demande confirmation. `since` : fin de
 * l'action (ouverture depuis l'historique) ; à défaut, l'ouverture de la fenêtre.
 */
export function RootPasswordModal({ serverId, opId, since, onShown, onClose }: { serverId: string; opId: string; since?: number; onShown?: () => void; onClose: () => void }) {
  const [state, setState] = useState<RootState>({ kind: "waiting", retrying: false });
  const [confirming, setConfirming] = useState(false);
  const [copied, setCopied] = useState("");
  const bodyRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const abort = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    let deadline = (since ?? Date.now()) + ROOT_PASSWORD_WINDOW_MS;
    let failures = 0;
    const poll = async () => {
      try {
        const op = await fetchServerOp(serverId, opId, abort.signal);
        if (abort.signal.aborted) return;
        failures = 0;
        if (op.status === "sent") {
          // Le panneau garde le mot de passe 10 minutes après la fin de l'action.
          deadline = Date.now() + ROOT_PASSWORD_WINDOW_MS;
          setState({ kind: "waiting", retrying: false });
          timer = setTimeout(() => void poll(), ROOT_POLL_MS);
          return;
        }
        if (op.status === "done" && op.root_password) {
          setState({ kind: "shown", password: op.root_password });
        } else if (op.status === "done") setState({ kind: "gone" });
        else setState({ kind: "ended", op });
      } catch (e) {
        if (abort.signal.aborted) return;
        if (e instanceof ApiError && e.status === 410) return setState({ kind: "gone" });
        if (finalError(e)) return setState({ kind: "error", denied: true });
        failures += 1;
        const delay = Math.min(ROOT_POLL_MS * 2 ** (failures - 1), ROOT_RETRY_MAX_MS);
        if (Date.now() + delay > deadline) return setState({ kind: "error", denied: false });
        setState({ kind: "waiting", retrying: true });
        timer = setTimeout(() => void poll(), delay);
      }
    };
    void poll();
    return () => {
      abort.abort();
      clearTimeout(timer);
    };
  }, [serverId, opId, since]);

  // Mot de passe lu : le serveur ne le rendra plus, l'historique cesse de le proposer.
  const shown = state.kind === "shown";
  useEffect(() => {
    if (shown) onShown?.();
  }, [shown, onShown]);

  // Issue connue ou confirmation demandée : focus sur le bouton principal du pied de fenêtre.
  useEffect(() => {
    if (state.kind === "waiting" && !confirming) return;
    bodyRef.current?.closest<HTMLElement>("[role='dialog']")?.querySelector<HTMLElement>("[data-autofocus]")?.focus();
  }, [state.kind, confirming]);

  // Fermer avant d'avoir lu (ou noté) le mot de passe le perdrait : confirmation d'abord.
  const unread = state.kind === "waiting" || state.kind === "shown";
  const requestClose = () => (unread ? setConfirming(true) : onClose());

  let body: ReactNode;
  let live = "";
  switch (state.kind) {
    case "waiting":
      live = state.retrying ? "Suivi interrompu (réseau ou panneau indisponible) : nouvel essai automatique…" : "Demande envoyée : en attente du nouveau mot de passe rapporté par le serveur…";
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
      live = "Suivi impossible.";
      body = state.denied ? (
        <p className="srv-text">Cette action n'est pas lisible depuis votre compte : seul le compte qui a demandé la réinitialisation peut voir le mot de passe.</p>
      ) : (
        <p className="srv-text">Le panneau est resté injoignable jusqu'à la fin du délai de 10 minutes : le mot de passe ne peut plus être affiché. L'issue de l'action apparaîtra dans l'historique du serveur ; relancez la réinitialisation pour en obtenir un nouveau.</p>
      );
      break;
  }

  if (confirming)
    body = (
      <div className="srv-alert" role="alert">
        <Icon name="TriangleExclamationPoint" size={16} color="var(--srv-warn)" />
        <span>
          {state.kind === "shown"
            ? "Le mot de passe n'est affiché qu'ici : une fois la fenêtre fermée, le panneau ne pourra plus le montrer. Fermer quand même ?"
            : "Le serveur change le mot de passe root. Si vous fermez maintenant, vous pourrez encore l'afficher depuis l'historique des actions, jusqu'à 10 minutes après la fin de l'action. Fermer quand même ?"}
        </span>
      </div>
    );
  const shownBehind = confirming && state.kind === "shown";

  return (
    <Modal
      title="Nouveau mot de passe root"
      description="Affiché une seule fois, à vous seulement."
      width={500}
      onClose={confirming ? () => setConfirming(false) : requestClose}
      footer={
        confirming ? (
          <>
            <Button onClick={onClose}>Fermer quand même</Button>
            <Button data-autofocus variant="inverse" onClick={() => setConfirming(false)}>
              {shownBehind ? "Revenir au mot de passe" : "Continuer d'attendre"}
            </Button>
          </>
        ) : (
          <Button data-autofocus variant="inverse" onClick={state.kind === "shown" ? onClose : requestClose}>
            {state.kind === "shown" ? "J'ai noté le mot de passe" : "Fermer"}
          </Button>
        )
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
