import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useState } from "react";

import { Badge, Button, IconButton, Modal, TextField } from "@/design-system";
import { fetchMe, ME_QUERY_KEY, MFA_PENDING } from "@/features/auth/api";
import { useDatabases, type DatabaseView } from "@/features/databases/api";
import type { Project } from "@/features/projects/api";
import { dateTime } from "@/features/servers/format";

import { EnvironmentRefusal, PRODUCTION, serverBadge, useEnvironments, useUpdateBranch, type EnvironmentView } from "./api";
import { DeleteEnvironmentModal } from "./DeleteEnvironmentModal";
import { MoveEnvironmentModal } from "./MoveEnvironmentModal";
import { envSearch } from "./useEnvironment";
import "./environments.css";

// Onglet « Environnements » d'un projet : nom, serveur, branche (modifiable par
// les rôles qui écrivent sur les projets ; production suit la branche des
// réglages Git), domaines, dernier déploiement, actions. « Déplacer » et
// « Supprimer » : administrateur et propriétaire (D5) ; production ne se
// supprime pas. Un environnement relié à une base ne se déplace pas (D10,
// `409 environment_has_database`) : à la place de « Déplacer », la ligne nomme la
// base et renvoie vers elle. Le rôle ne sert qu'à l'affichage : le serveur refait
// chaque contrôle et fait foi.

type Dialog = { kind: "move" | "delete" | "branch"; env: EnvironmentView } | null;

/** Droits d'affichage du compte : écrire sur les projets (développeur et plus), les administrer. */
function useProjectRights(): { write: boolean; admin: boolean } {
  const me = useQuery({ queryKey: ME_QUERY_KEY, queryFn: fetchMe, retryOnMount: false, refetchOnMount: false });
  const role = me.data && me.data !== MFA_PENDING ? me.data.role : null;
  const admin = role === "owner" || role === "admin";
  return { write: admin || role === "developer", admin };
}

function BranchModal({ project, env, onClose }: { project: Project; env: EnvironmentView; onClose: () => void }) {
  const update = useUpdateBranch(project.id);
  const [branch, setBranch] = useState(env.branch ?? "");
  const value = branch.trim();
  const ready = !!value && value !== env.branch && !update.isPending;
  const refusal = update.error instanceof EnvironmentRefusal ? update.error.reason : update.error ? "Enregistrement impossible pour le moment. Réessayez." : null;
  const submit = () => {
    if (ready) update.mutate({ env: env.name, branch: value }, { onSuccess: onClose });
  };
  return (
    <Modal
      title={`Branche de ${env.name}`}
      description="Un push sur cette branche déploie cet environnement. Chaque branche ne sert qu'un environnement du projet."
      width={460}
      onClose={onClose}
      footer={
        <>
          <Button onClick={onClose}>Annuler</Button>
          <Button variant="inverse" icon={update.isPending ? "Loader" : "Check"} disabled={!ready} onClick={submit}>
            Enregistrer
          </Button>
        </>
      }
    >
      <form
        className="env-stack"
        onSubmit={(e) => {
          e.preventDefault();
          submit();
        }}
      >
        <TextField label="Branche" mono autoComplete="off" value={branch} onChange={(v) => { setBranch(v); update.reset(); }} placeholder="develop" />
        {refusal && (
          <p role="alert" className="env-error">
            {refusal}
          </p>
        )}
      </form>
    </Modal>
  );
}

function BranchCell({ project, env, canWrite, onEdit }: { project: Project; env: EnvironmentView; canWrite: boolean; onEdit: () => void }) {
  if (project.source.type !== "git") return <span className="env-note">—</span>;
  if (env.name === PRODUCTION)
    return (
      <span className="env-cell">
        <span className="env-mono">{project.source.branch}</span>
        <Link to="/projects/$projectId/git" params={{ projectId: project.id }} search={{}} className="env-link env-link--small">
          dans les réglages Git
        </Link>
      </span>
    );
  return (
    <span className="env-cell">
      <span className="env-mono">{env.branch ?? "—"}</span>
      {canWrite && <IconButton size={26} variant="ghost" icon="Pencil" label={`Modifier la branche de ${env.name}`} onClick={onEdit} />}
    </span>
  );
}

/** Bases reliées à un environnement du projet (lecture des bases : tous les rôles). */
function linkedTo(databases: DatabaseView[] | undefined, projectId: string, env: string): DatabaseView[] {
  return (databases ?? []).filter((d) => d.link?.project_id === projectId && d.link.environment === env);
}

export function EnvironmentsTab({ project }: { project: Project }) {
  const query = useEnvironments(project.id);
  const rights = useProjectRights();
  // Seul « Déplacer » s'en sert : lu pour l'administration seulement. Tant qu'elle n'est pas
  // lue, « Déplacer » reste grisé (un environnement relié serait refusé par le serveur).
  const databases = useDatabases(rights.admin);
  const [dialog, setDialog] = useState<Dialog>(null);
  const list = query.data;
  const close = () => setDialog(null);

  if (!list)
    return (
      <p role={query.isPending ? "status" : "alert"} className="env-note">
        {query.isPending ? "Chargement des environnements…" : "Environnements indisponibles pour le moment."}
      </p>
    );

  return (
    <div className="env-stack">
      <div className="env-stack env-stack--tight">
        <h2 className="env-h2">Environnements</h2>
        <p className="env-note">Chaque environnement a son serveur, sa branche, ses domaines et ses variables. Déplacer un environnement le reconstruit sur un autre serveur ; les données des volumes ne suivent pas.</p>
      </div>
      <div className="r-table env-table-wrap" style={{ ["--minw" as string]: "760px" }}>
        <table aria-label="Environnements du projet" className="env-table">
          <thead>
            <tr>
              <th scope="col">Environnement</th>
              <th scope="col">Serveur</th>
              <th scope="col">Branche</th>
              <th scope="col">Domaines</th>
              <th scope="col">Dernier déploiement</th>
              <th scope="col">
                <span className="env-sr">Actions</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {list.map((env) => {
              const badge = serverBadge(env);
              const linked = linkedTo(databases.data, project.id, env.name);
              return (
                <tr key={env.id}>
                  <th scope="row">
                    <span className="env-stack env-stack--tight">
                      <Link to="/projects/$projectId" params={{ projectId: project.id }} search={envSearch(env.name)} className="env-link env-mono">
                        {env.name}
                      </Link>
                      {env.volumes_left_on.length > 0 && <span className="env-note">{`Volumes restés sur ${env.volumes_left_on.join(", ")}`}</span>}
                      {/* Raison visible (et lue avec la ligne) de « Déplacer » inactif : un bouton désactivé ne prend pas le focus. */}
                      {env.moving && <span id={`env-moving-${env.id}`} className="env-note">{`En déplacement depuis ${env.moving.from.name} : terminez-le ou annulez-le depuis le bandeau.`}</span>}
                    </span>
                  </th>
                  <td>
                    <span className="env-cell">
                      <span className="env-mono">{env.server?.name ?? "Aucun serveur"}</span>
                      {badge && <Badge>{badge}</Badge>}
                    </span>
                  </td>
                  <td>
                    <BranchCell project={project} env={env} canWrite={rights.write} onEdit={() => setDialog({ kind: "branch", env })} />
                  </td>
                  <td>{env.domains}</td>
                  <td>{env.last_deployment_at ? dateTime(env.last_deployment_at) : "Jamais"}</td>
                  <td>
                    {rights.admin && (
                      <span className="env-cell env-cell--end">
                        {linked.length > 0 ? (
                          <span className="env-note env-linked">
                            {`Reliée à la base ${linked.map((d) => d.name).join(", ")} : une base reste sur son serveur. Déliez-la avant de déplacer cet environnement. `}
                            <Link to="/databases" search={{ open: linked[0]!.id }} className="env-link env-link--small">
                              Voir la base
                            </Link>
                          </span>
                        ) : (
                          <Button size="sm" icon="ArrowRightLeft" aria-label={`Déplacer ${env.name}`} disabled={!!env.moving || databases.isPending} title={databases.isPending ? "Vérification des bases reliées…" : undefined} aria-describedby={env.moving ? `env-moving-${env.id}` : undefined} onClick={() => setDialog({ kind: "move", env })}>
                            Déplacer
                          </Button>
                        )}
                        {env.name !== PRODUCTION && (
                          <Button size="sm" icon="Trash" aria-label={`Supprimer ${env.name}`} onClick={() => setDialog({ kind: "delete", env })}>
                            Supprimer
                          </Button>
                        )}
                      </span>
                    )}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
      {dialog?.kind === "move" && <MoveEnvironmentModal project={project} env={dialog.env} onClose={close} />}
      {dialog?.kind === "delete" && <DeleteEnvironmentModal project={project} env={dialog.env} onClose={close} />}
      {dialog?.kind === "branch" && <BranchModal project={project} env={dialog.env} onClose={close} />}
    </div>
  );
}
