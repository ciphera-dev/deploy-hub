import { Link } from "@tanstack/react-router";
import type { ReactNode } from "react";

import { Button, Icon, type IconName } from "@/design-system";
import { envSearch } from "@/features/environments/useEnvironment";

import { canRetry, defaultVariable, ENGINE_LABELS, MAX_REPLICAS, type DatabaseRights, type DatabaseView } from "./api";
import { RevealCredentials } from "./RevealCredentials";

// Détail déplié de Databases.jsx#Detail, avec D14 : carte Connexion (onglets, mot de passe
// révélé après re-authentification, statistiques), sans bouton « Console » (tranche 7),
// « Requêtes/s » à « — » (tranche 5) ; carte Sauvegardes sans interrupteur actif (tranche 4).
// Les gestes qui changent la spec sont grisés tant qu'une opération attend (D15).

export type DatabaseAction = "rotate" | "replica-add" | "replica-remove" | "update" | "link" | "unlink" | "retry";

/** Raison pour laquelle les changements de la base attendent (`null` : aucun). */
export function blockedReason(d: Pick<DatabaseView, "pending_op" | "state">): string | null {
  if (d.pending_op === "rotate") return "Rotation du mot de passe en cours : attendez qu'elle se termine.";
  if (d.pending_op) return "Redémarrage en cours : attendez qu'il se termine.";
  return null;
}

function Panel({ icon, title, right, children, foot }: { icon: IconName; title: string; right?: ReactNode; children: ReactNode; foot?: ReactNode }) {
  return (
    <section className="db-panel" aria-label={title}>
      <div className="db-panel__head">
        <span className="db-panel__icon" aria-hidden="true">
          <Icon name={icon} size={13} color="var(--text-body)" />
        </span>
        <h3 className="db-h2">{title}</h3>
        {right}
      </div>
      {children}
      {foot && <div className="db-panel__foot">{foot}</div>}
    </section>
  );
}

function Stat({ icon, label, value }: { icon: IconName; label: string; value: ReactNode }) {
  return (
    <div className="db-stat">
      <span className="db-stat__k">
        <Icon name={icon} size={11} />
        {label}
      </span>
      <span className="db-stat__v">{value}</span>
    </div>
  );
}

/**
 * `revealKey` change à chaque rotation réussie : la carte Connexion est remontée, et le mot de
 * passe révélé (périmé) est effacé sans dépendre d'un état transitoire du cache (`pending_op`),
 * qu'une relecture rapide de la liste peut écraser avant le rendu.
 */
export function DatabaseDetail({ database: d, rights, revealKey = 0, onAction }: { database: DatabaseView; rights: DatabaseRights; revealKey?: number; onAction: (a: DatabaseAction) => void }) {
  const blocked = blockedReason(d);
  const variable = d.link?.variable ?? defaultVariable(d.engine);
  const engine = ENGINE_LABELS[d.engine] ?? d.engine;
  const postgres = d.engine === "postgresql";
  const replicas = d.replicas.length;
  // Opération sans accusé depuis quelques minutes : l'agent est peut-être injoignable.
  const retry = rights.write && canRetry(d) && (
    <Button size="sm" variant="ghost" icon="RotateCw" onClick={() => onAction("retry")}>
      Relancer
    </Button>
  );

  return (
    <div className="db-detail" onClick={(e) => e.stopPropagation()}>
      <Panel
        icon="Link2"
        title="Connexion"
        right={
          <span className="db-private">
            <Icon name="Lock" size={10} />
            Réseau privé
          </span>
        }
        foot={
          rights.write && (
            <>
              {postgres && (
                <Button size="sm" variant="ghost" icon="CopyPlus" disabled={!!blocked || replicas >= MAX_REPLICAS} title={blocked ?? (replicas >= MAX_REPLICAS ? "3 réplicas au plus." : undefined)} onClick={() => onAction("replica-add")}>
                  Ajouter un réplica
                </Button>
              )}
              {postgres && replicas > 0 && (
                <Button size="sm" variant="ghost" icon="CopyMinus" disabled={!!blocked} title={blocked ?? undefined} onClick={() => onAction("replica-remove")}>
                  Retirer un réplica
                </Button>
              )}
              <span className="db-spacer" />
              <Button size="sm" variant="ghost" icon="KeyRound" disabled={!!blocked} title={blocked ?? undefined} onClick={() => onAction("rotate")}>
                Régénérer le mot de passe
              </Button>
            </>
          )
        }
      >
        <div className="db-panel__body">
          {d.pending_op === "rotate" && (
            <p className="db-note db-note--warn" role="status">
              <Icon name="Loader" size={13} />
              <span>
                Rotation en cours : le nouveau mot de passe est appliqué par l'agent, puis l'environnement relié est redéployé.
                {retry && " L'agent n'a pas encore répondu."}
              </span>
              {retry}
            </p>
          )}
          {d.pending_op && d.pending_op !== "rotate" && (
            <p className="db-note db-note--warn" role="status">
              <Icon name="Loader" size={13} />
              <span>
                Redémarrage en cours.
                {retry && " L'agent n'a pas encore répondu."}
              </span>
              {retry}
            </p>
          )}
          {d.state === "failed" && (
            <p className="db-alert" role="alert">
              <Icon name="TriangleExclamationPoint" size={14} color="var(--db-warn)" />
              {d.state_message || "La base est en échec."}
            </p>
          )}
          <RevealCredentials key={revealKey} database={d} variable={variable} canReveal={rights.write} blocked={blocked} />
          <div className="db-stats">
            <Stat icon="Server" label="Hôte" value={d.host} />
            <Stat icon="Plug" label="Port" value={d.port} />
            <Stat icon="Activity" label="Requêtes/s" value="—" />
            <Stat icon="Copy" label="Réplicas" value={replicas || "—"} />
          </div>
          {d.link ? (
            <p className="db-note">
              <Icon name="Braces" size={12} />
              <span>
                Fournie à{" "}
                <Link className="db-link" to="/projects/$projectId/variables" params={{ projectId: d.link.project_id }} search={envSearch(d.link.environment)}>
                  {d.link.project} / {d.link.environment}
                </Link>{" "}
                dans la variable secrète <code className="db-mono">{d.link.variable}</code>.
              </span>
              {rights.link && (
                <Button size="sm" variant="ghost" icon="Unlink" disabled={!!blocked} title={blocked ?? undefined} onClick={() => onAction("unlink")}>
                  Délier
                </Button>
              )}
            </p>
          ) : (
            <p className="db-note">
              <Icon name="Braces" size={12} />
              <span>Non reliée : aucune application ne la joint.</span>
              {rights.link && (
                <Button size="sm" variant="ghost" icon="Link2" disabled={!!blocked} title={blocked ?? undefined} onClick={() => onAction("link")}>
                  Relier à un projet
                </Button>
              )}
            </p>
          )}
          {d.update_available && (
            <p className="db-note db-note--warn">
              <Icon name="CircleArrowUp" size={13} />
              <span>
                Mise à jour disponible : image plus récente de {engine} {d.version}. La base redémarre quelques secondes.
              </span>
              {rights.write && (
                <Button size="sm" icon="CircleArrowUp" disabled={!!blocked} title={blocked ?? undefined} onClick={() => onAction("update")}>
                  Mettre à jour
                </Button>
              )}
            </p>
          )}
        </div>
      </Panel>

      <Panel icon="Archive" title="Sauvegardes" right={<span className="db-lbl">Bientôt</span>}>
        <dl className="db-kv">
          <div>
            <dt>Prochaine</dt>
            <dd className="db-faint">—</dd>
          </div>
          <div>
            <dt>Rétention</dt>
            <dd className="db-faint">—</dd>
          </div>
          <div>
            <dt>Total</dt>
            <dd className="db-faint">—</dd>
          </div>
        </dl>
        <div className="db-panel__body">
          <p className="db-note">
            <Icon name="Info" size={13} />
            Disponible avec la prochaine étape de Ciphera, les sauvegardes. D'ici là, aucune sauvegarde de cette base n'existe : supprimer la base efface ses données.
          </p>
        </div>
      </Panel>
    </div>
  );
}
