import { useQueryClient } from "@tanstack/react-query";
import { useId, useState } from "react";

import { Button, Icon, useToast } from "@/design-system";
import { useCanDeleteProject } from "@/features/projects/DeleteProjectModal";
import type { Project } from "@/features/projects/api";
import { cancelDeployment } from "@/features/deployments/api";
import { StepUpDialog } from "@/features/servers/ServerActions";

import { moveStatusQueryKey, useCancelMove, useFinishMove, useMoveStatus, type EnvironmentView, type MoveDns, type MoveStatus } from "./api";
import "./environments.css";

// Bandeau d'un déplacement en cours, sur toutes les pages du projet : état du
// déploiement sur le nouveau serveur, cible DNS de chaque domaine (relue toutes
// les 15 s), « Terminer le déplacement » (actif après un déploiement réussi ;
// volumes de l'ancien serveur gardés par défaut, D6) et « Annuler ». Tant que le
// déploiement du déplacement est en file ou en cours, l'annulation est refusée
// par le serveur : le bandeau propose d'annuler ce déploiement (P08, m3).
// Annonce : seule la phrase « prêt à terminer » est dans une zone de statut ;
// la liste relue n'est jamais annoncée.

const DNS_TEXT: Record<MoveDns, string> = {
  old: "vise encore l'ancien serveur",
  new: "vise le nouveau",
  elsewhere: "vise une autre adresse que ces deux serveurs",
  unknown: "état DNS inconnu pour le moment",
};

const DEPLOY_TEXT = { queued: "en file", running: "en cours", success: "réussi", failed: "en échec", cancelled: "annulé" } as const;

// Le bandeau s'affiche quel que soit l'environnement choisi en haut de la page, alors que
// « Redéployer » vise ce dernier : le texte nomme l'environnement à choisir d'abord.
function deploymentLine(status: MoveStatus | undefined, to: string, env: string): string {
  const d = status?.deployment;
  const redeploy = `choisissez ${env} en haut de la page, puis lancez « Redéployer »`;
  if (!d) return `Aucun déploiement sur ${to} pour l'instant : ${redeploy}.`;
  const tail = d.status === "failed" || d.status === "cancelled" ? ` Pour relancer : ${redeploy}.` : "";
  return `Déploiement #${d.number} sur ${to} : ${DEPLOY_TEXT[d.status]}.${tail}`;
}

type Dialog = "finish" | "cancel" | null;

export function MoveBanner({ project, env }: { project: Project; env: EnvironmentView }) {
  const moving = env.moving!;
  const from = moving.from.name;
  const to = env.server?.name ?? "le nouveau serveur";
  const ready = moving.ready_to_finish;
  const admin = useCanDeleteProject(); // propriétaire et administrateur (D5)
  const client = useQueryClient();
  const { flash } = useToast();
  const titleId = useId();
  const status = useMoveStatus(project.id, env.name, true);
  const finish = useFinishMove(project.id);
  const cancel = useCancelMove(project.id);
  const [dialog, setDialog] = useState<Dialog>(null);
  const [purge, setPurge] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const deployment = status.data?.deployment;
  const active = deployment && (deployment.status === "queued" || deployment.status === "running") ? deployment : null;

  const cancelDeploymentNow = async () => {
    if (!active || cancelling) return;
    setCancelling(true);
    const result = await cancelDeployment(active.id);
    setCancelling(false);
    flash(result.ok ? `Annulation du déploiement #${active.number} demandée` : result.message, result.ok ? undefined : 5000);
    await client.invalidateQueries({ queryKey: moveStatusQueryKey(project.id, env.name) });
  };

  const close = () => {
    setDialog(null);
    setPurge(false);
  };

  return (
    <section aria-labelledby={titleId} className="env-banner">
      <div className="env-banner__head">
        <Icon name="ArrowRightLeft" size={16} color="var(--text-strong)" />
        <div className="env-stack env-stack--tight">
          <h2 id={titleId} className="env-banner__title">
            Déplacement de {env.name}
          </h2>
          <span className="env-note">
            <span className="env-mono">
              {from} → {to}
            </span>
            {ready ? ` · Prêt à terminer : un déploiement a réussi sur ${to}.` : ` · Terminer devient possible après un déploiement réussi sur ${to}.`}
          </span>
        </div>
      </div>
      <p className="env-banner__text">{status.isError && !status.data ? "État du déplacement indisponible pour le moment." : status.data ? deploymentLine(status.data, to, env.name) : "Lecture de l'état du déplacement…"}</p>
      <p className="env-banner__text env-note">Jusqu'à la fin du déplacement, Redémarrer et Arrêter visent le serveur de la version la plus récente : l'autre serveur continue de servir jusqu'à la fin du déplacement. Les données des volumes ne sont pas copiées.</p>
      {status.data && status.data.domains.length > 0 && (
        <ul aria-label="Domaines" className="env-dns">
          {status.data.domains.map((d) => (
            <li key={d.host}>
              <span className="env-mono env-dns__host">{d.host}</span>
              <span className={`env-dns__state env-dns__state--${d.generated ? "generated" : (d.dns ?? "unknown")}`}>{d.generated ? `domaine généré : recréé avec l'IP de ${to} à la fin` : DNS_TEXT[d.dns ?? "unknown"]}</span>
            </li>
          ))}
        </ul>
      )}
      {admin && (
        <div className="env-banner__actions">
          {active && (
            <Button size="sm" icon={cancelling ? "Loader" : "CircleStop"} disabled={cancelling} onClick={() => void cancelDeploymentNow()}>
              {`Annuler le déploiement #${active.number}`}
            </Button>
          )}
          <Button size="sm" disabled={!!active} title={active ? "Annulez d'abord le déploiement en cours du déplacement" : undefined} onClick={() => setDialog("cancel")}>
            Annuler
          </Button>
          <Button size="sm" variant="inverse" icon="Check" disabled={!ready} title={ready ? undefined : `Disponible après un déploiement réussi sur ${to}`} onClick={() => setDialog("finish")}>
            Terminer le déplacement
          </Button>
        </div>
      )}
      {active && admin && <p className="env-note">Le déploiement du déplacement est {DEPLOY_TEXT[active.status]} : annulez-le avant d'annuler le déplacement.</p>}
      {/* Seule annonce : le passage à « prêt à terminer » (jamais la liste relue). */}
      <p role="status" className="env-live">
        {ready ? `Déplacement de ${env.name} prêt à terminer.` : ""}
      </p>
      {dialog === "finish" && (
        <StepUpDialog
          title={`Terminer le déplacement de ${env.name} ?`}
          description={`${env.name} est retiré de ${from}. Son domaine généré est recréé avec l'IP de ${to} ; vos domaines doivent maintenant viser ${to}.`}
          action="Terminer le déplacement"
          icon="Check"
          run={async (stepUp) => {
            const result = await finish(env.name, purge, stepUp);
            return result.ok ? null : result;
          }}
          onClose={close}
          onDone={() => {
            close();
            flash(`Déplacement de ${env.name} terminé`);
          }}
        >
          <label className="env-check">
            <input type="checkbox" checked={purge} onChange={(e) => setPurge(e.target.checked)} />
            <span>
              Supprimer aussi les volumes sur l'ancien serveur
              <span className="env-check__hint">{purge ? `Définitif : les données de ${env.name} sur ${from} sont effacées.` : `Les volumes restent sur ${from}, signalés dans l'onglet Environnements.`}</span>
            </span>
          </label>
        </StepUpDialog>
      )}
      {dialog === "cancel" && (
        <StepUpDialog
          title={`Annuler le déplacement de ${env.name} ?`}
          description={`${env.name} revient sur ${from}. Ce qui a été déployé sur ${to} en est retiré ; ses volumes y restent.`}
          action="Annuler le déplacement"
          icon="Undo2"
          run={async (stepUp) => {
            const result = await cancel(env.name, stepUp);
            return result.ok ? null : result;
          }}
          onClose={close}
          onDone={() => {
            close();
            flash(`Déplacement de ${env.name} annulé`);
          }}
        />
      )}
    </section>
  );
}

/** Bandeaux des déplacements en cours du projet (un par environnement en déplacement). */
export function MoveBanners({ project, environments }: { project: Project; environments: EnvironmentView[] | null | undefined }) {
  const moving = (environments ?? []).filter((e) => e.moving);
  if (!moving.length) return null;
  return (
    <div className="env-banners">
      {moving.map((e) => (
        <MoveBanner key={e.id} project={project} env={e} />
      ))}
    </div>
  );
}
