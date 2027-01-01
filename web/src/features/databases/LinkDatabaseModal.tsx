import { useQuery } from "@tanstack/react-query";
import { useId, useState } from "react";

import { Button, Icon, Modal, Select, TextField, useToast } from "@/design-system";
import { fetchEnvironments, environmentsQueryKey, type EnvironmentView } from "@/features/environments/api";
import { fetchProjects, PROJECTS_QUERY_KEY } from "@/features/projects/api";

import { blockedReason } from "./DatabaseDetail";
import { defaultVariable, refusalMessage, useLink, DatabaseRefusal, type DatabaseView, type LinkBody } from "./api";

// Lien d'une base à un environnement (D2) : un seul environnement d'un projet, sur le même
// serveur que la base. L'environnement reçoit l'URL dans une variable secrète gérée (ni
// modifiable ni supprimable à la main). Les champs servent aussi à la création d'une base.

export const NO_PROJECT = "";
const VARIABLE_RE = /^[A-Z_][A-Z0-9_]{0,127}$/;

/** Raison pour laquelle un environnement ne peut pas recevoir la base (`null` : il le peut). */
export function environmentUnavailable(env: EnvironmentView, serverId: string): string | null {
  if (env.moving) return "en cours de déplacement";
  if (!env.server) return "sans serveur";
  if (env.server.id !== serverId) return `sur ${env.server.name}, pas sur le serveur de la base`;
  return null;
}

export interface LinkChoice {
  projectId: string;
  environment: string;
}

/** Environnements d'un projet (lecture : tous les rôles), `[]` sans projet choisi. */
export function useProjectEnvironments(projectId: string) {
  return useQuery({ queryKey: environmentsQueryKey(projectId), queryFn: () => fetchEnvironments(projectId), enabled: projectId !== NO_PROJECT });
}

/** Projet puis environnement ; `optional` ajoute « Aucun » (création d'une base). */
export function LinkFields({ serverId, value, onChange, optional = false }: { serverId: string; value: LinkChoice; onChange: (v: LinkChoice) => void; optional?: boolean }) {
  const id = useId();
  const projects = useQuery({ queryKey: PROJECTS_QUERY_KEY, queryFn: fetchProjects });
  const envs = useProjectEnvironments(value.projectId);
  const list = envs.data ?? [];
  const unavailable = list.map((e) => [e, environmentUnavailable(e, serverId)] as const).filter((x): x is readonly [EnvironmentView, string] => x[1] !== null);

  const pickProject = (projectId: string) => onChange({ projectId, environment: "" });

  return (
    <div className="db-two db-two--even">
      <div className="db-group">
        <span id={`${id}-p`} className="db-label">
          Projet
        </span>
        <Select
          ariaLabelledBy={`${id}-p`}
          icon="Layers"
          mono
          placeholder="Choisir un projet"
          items={[...(optional ? [{ value: "none", label: "Aucun (relier plus tard)" }] : []), ...(projects.data ?? []).map((p) => ({ value: p.id, label: p.name }))]}
          value={value.projectId === NO_PROJECT ? (optional ? "none" : undefined) : value.projectId}
          onChange={(v) => pickProject(v === "none" ? NO_PROJECT : v)}
          style={{ width: "100%", height: 36 }}
        />
      </div>
      {value.projectId !== NO_PROJECT && (
        <div className="db-group">
          <span id={`${id}-e`} className="db-label">
            Environnement
          </span>
          <Select
            ariaLabelledBy={`${id}-e`}
            ariaDescribedBy={unavailable.length ? `${id}-n` : undefined}
            mono
            placeholder={envs.isLoading ? "Chargement…" : "Choisir un environnement"}
            items={list.map((e) => {
              const reason = environmentUnavailable(e, serverId);
              return { value: e.name, label: e.name, hint: reason ?? undefined, disabled: reason !== null };
            })}
            value={value.environment || undefined}
            onChange={(environment) => onChange({ ...value, environment })}
            style={{ width: "100%", height: 36 }}
          />
          {unavailable.length > 0 && (
            <ul id={`${id}-n`} className="db-reasons">
              {unavailable.map(([e, reason]) => (
                <li key={e.id}>
                  <span className="db-mono">{e.name}</span> : {reason}
                </li>
              ))}
            </ul>
          )}
        </div>
      )}
    </div>
  );
}

/** Nom du projet choisi (pour l'annonce de la variable). */
export function useProjectName(projectId: string): string | undefined {
  const projects = useQuery({ queryKey: PROJECTS_QUERY_KEY, queryFn: fetchProjects });
  return projects.data?.find((p) => p.id === projectId)?.name;
}

export function LinkDatabaseModal({ database: d, onClose }: { database: DatabaseView; onClose: () => void }) {
  const { flash } = useToast();
  const link = useLink(d.id);
  const [choice, setChoice] = useState<LinkChoice>({ projectId: NO_PROJECT, environment: "" });
  const [variable, setVariable] = useState(defaultVariable(d.engine));
  const [replace, setReplace] = useState(false);
  const [err, setErr] = useState("");
  const [exists, setExists] = useState(false);
  const project = useProjectName(choice.projectId);
  const variableOk = VARIABLE_RE.test(variable);
  // Opération en attente (D15) : le lien est refusé (`409 op_pending`), la fenêtre le dit d'emblée.
  const blocked = blockedReason(d);
  const ready = !blocked && choice.projectId !== NO_PROJECT && !!choice.environment && variableOk && !link.isPending;

  const submit = () => {
    if (!ready) return;
    setErr("");
    const body: LinkBody = { project_id: choice.projectId, environment: choice.environment, variable, ...(replace ? { replace: true } : {}) };
    link.mutate(body, {
      onSuccess: () => {
        flash(`${d.name} reliée à ${project ?? "projet"} / ${choice.environment}.`);
        onClose();
      },
      onError: (e) => {
        if (e instanceof DatabaseRefusal && e.code === "variable_exists") setExists(true);
        setErr(refusalMessage(e));
      },
    });
  };

  return (
    <Modal
      title={`Relier ${d.name} à un projet`}
      description="L'environnement choisi reçoit l'adresse de la base dans une variable secrète gérée par Ciphera, et ses conteneurs rejoignent le réseau privé de la base au prochain déploiement."
      width={560}
      onClose={onClose}
      footer={
        <>
          <Button onClick={onClose}>Annuler</Button>
          <Button variant="inverse" icon={link.isPending ? "Loader" : "Link2"} disabled={!ready} onClick={submit}>
            Relier
          </Button>
        </>
      }
    >
      <div className="db-form">
        {blocked && (
          <p className="db-alert" role="status">
            <Icon name="Loader" size={14} color="var(--db-warn)" />
            {blocked}
          </p>
        )}
        <LinkFields serverId={d.server.id} value={choice} onChange={(v) => { setChoice(v); setErr(""); setExists(false); }} />
        <TextField label="Variable" mono value={variable} onChange={(v) => { setVariable(v.toUpperCase()); setErr(""); setExists(false); }} hint="Majuscules, chiffres et _ ; DATABASE_URL par défaut (REDIS_URL pour Redis)." />
        {!variableOk && variable && <p className="db-error">Nom de variable invalide.</p>}
        {exists && (
          <label className="db-check">
            <input type="checkbox" checked={replace} onChange={(e) => setReplace(e.target.checked)} />
            Remplacer la variable {variable} déjà définie dans cet environnement
          </label>
        )}
        {err && (
          <p className="db-error" role="alert">
            {err}
          </p>
        )}
        {ready && (
          <p className="db-announce">
            <Icon name="Braces" size={12} />
            <span>
              La variable <code>{variable}</code> sera ajoutée à {project} / {choice.environment}.
            </span>
          </p>
        )}
      </div>
    </Modal>
  );
}
