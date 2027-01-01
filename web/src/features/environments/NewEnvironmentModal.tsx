import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useEffect, useId, useState, type CSSProperties } from "react";

import { Button, Icon, Modal, Select, Switch, TextField } from "@/design-system";
import { fetchGithubBranches, githubBranchesQueryKey } from "@/features/connectors/api";
import type { Project } from "@/features/projects/api";
import { useCanDeleteProject } from "@/features/projects/DeleteProjectModal";
import { ScanField, type ScanStatus } from "@/features/projects/ScanField";

import { ENV_NAME_RE, EnvironmentRefusal, globalsReachMessage, PRODUCTION, useCreateEnvironment, useGlobalsReach, type EnvironmentCreated, type EnvironmentView } from "./api";
import { defaultServer, ServerField, serverUnavailable, useServerChoices } from "./ServerField";
import { envSearch } from "./useEnvironment";
import "./environments.css";

// Fenetre « Nouvel environnement » (Projects:Write) : nom, branche (projet Git ;
// branches du depot lues sur GitHub, celles deja suivies par un environnement
// retirees), serveur (en ligne et non draine), environnement dont les reglages
// sont copies. Les secrets ne sont pas copies par defaut (D3) : la case
// « Copier aussi les secrets » n'existe que pour l'administrateur et le
// proprietaire (Variables:Admin). Apres la creation : cles des secrets a
// fournir (jamais de valeur) et lien vers les variables de l'environnement ;
// variables fournies par une base reliée à la source, jamais copiées
// (`not_copied_managed`) : reliez une base au nouvel environnement pour les obtenir.
// Les variables globales ciblent un environnement par son nom : si des globales
// visent deja le nom saisi, la fenetre le dit (compteurs seulement, R24).
// Aucun champ de cette fenetre n'est garde dans le stockage du navigateur.

const lbl: CSSProperties = { font: "400 12px/1 var(--font-sans)", color: "var(--text-muted)" };
const small: CSSProperties = { font: "400 12px/1.45 var(--font-sans)", color: "var(--text-subtle)" };
const box: CSSProperties = { padding: "10px 14px", borderRadius: "var(--radius-lg)", border: "1px solid var(--border-default)", font: "400 12px/1.45 var(--font-sans)", color: "var(--text-body)" };
const danger: CSSProperties = { ...box, background: "rgba(239,68,68,.05)", border: "1px solid rgba(239,68,68,.18)" };

const NAME_HINT = "Minuscules, chiffres et tirets (63 caractères au plus). Le nom ne se change plus ensuite.";

/** Message d'erreur du nom saisi (`null` : valide ou vide). */
export function nameProblem(name: string, taken: string[]): string | null {
  if (!name) return null;
  if (name === PRODUCTION) return "« production » est réservé.";
  if (!ENV_NAME_RE.test(name)) return "Nom invalide : minuscules, chiffres et tirets, sans tiret au début, 63 caractères au plus.";
  if (taken.includes(name)) return "Ce nom est déjà pris dans ce projet.";
  return null;
}

export interface NewEnvironmentModalProps {
  project: Project;
  /** Environnements connus (vue complète si chargée). */
  environments: EnvironmentView[];
  onClose: () => void;
  /** « Ouvrir l'environnement » après la création. */
  onOpen: (name: string) => void;
}

export function NewEnvironmentModal({ project, environments, onClose, onOpen }: NewEnvironmentModalProps) {
  const create = useCreateEnvironment(project.id);
  const canCopySecrets = useCanDeleteProject(); // même règle : propriétaire et administrateur
  const servers = useServerChoices();
  const copyId = useId();
  const [name, setName] = useState("");
  const [branch, setBranch] = useState("");
  const [branchManual, setBranchManual] = useState(false);
  const [serverId, setServerId] = useState("");
  const [copyFrom, setCopyFrom] = useState(PRODUCTION);
  const [copySecrets, setCopySecrets] = useState(false);
  const [created, setCreated] = useState<EnvironmentCreated | null>(null);

  const names = [...new Set([...project.environments.map((e) => e.name), ...environments.map((e) => e.name)])];
  const problem = nameProblem(name.trim(), names);

  // Globales qui ciblent déjà ce nom : lues après une courte pause de saisie.
  const [typed, setTyped] = useState("");
  useEffect(() => {
    const t = setTimeout(() => setTyped(name.trim()), 300);
    return () => clearTimeout(t);
  }, [name]);
  const reach = useGlobalsReach(project.id, typed, !!typed && nameProblem(typed, names) === null);
  const reachMessage = typed === name.trim() ? globalsReachMessage(reach.data) : null;

  // Branche : projet Git seulement (unique dans le projet, D4).
  const git = project.source.type === "git" ? project.source : null;
  const used = new Set([git?.branch, ...project.environments.map((e) => e.branch), ...environments.map((e) => e.branch)].filter((b): b is string => !!b));
  const branchesQuery = useQuery({ queryKey: githubBranchesQueryKey(git?.repository ?? ""), queryFn: () => fetchGithubBranches(git!.repository), enabled: !!git, retry: false, staleTime: 60_000 });
  const free = (branchesQuery.data?.branches ?? []).filter((b) => !used.has(b));
  const branchStatus: ScanStatus = branchesQuery.isError
    ? { kind: "error", message: `${branchesQuery.error.message} Saisissez le nom de la branche.` }
    : branchesQuery.isPending
      ? { kind: "loading", message: "Lecture des branches…" }
      : free.length === 0
        ? { kind: "empty", message: "Aucune branche libre : chaque branche ne sert qu'un environnement. Saisissez son nom." }
        : { kind: "ready", note: branchesQuery.data?.truncated ? "Liste partielle : dépôt très volumineux. « Autre… » pour saisir une branche." : undefined };
  const branchUsed = !!branch.trim() && used.has(branch.trim());

  const list = servers.data ?? null;
  const effServer = serverId || defaultServer(list);
  const chosen = list?.find((s) => s.id === effServer);
  const serverOk = !!chosen && !serverUnavailable(chosen);
  const sources = names.includes(PRODUCTION) ? names : [PRODUCTION, ...names];

  const ready = !!name.trim() && !problem && serverOk && (!git || (!!branch.trim() && !branchUsed)) && !create.isPending;
  const refusal = create.error instanceof EnvironmentRefusal ? create.error.reason : create.error ? "Création impossible pour le moment. Réessayez." : null;

  const submit = () => {
    if (!ready) return;
    create.mutate(
      { name: name.trim(), server_id: effServer, ...(git ? { branch: branch.trim() } : {}), copy_from: copyFrom, copy_secrets: canCopySecrets && copySecrets },
      { onSuccess: setCreated },
    );
  };

  if (created) {
    const env = created.environment;
    const ip = list?.find((s) => s.id === env.server?.id);
    const target = ip?.public_ipv4 ?? ip?.public_ipv6;
    return (
      <Modal
        title="Nouvel environnement"
        description={`« ${env.name} » est créé${env.server ? ` sur ${env.server.name}` : ""}.`}
        onClose={onClose}
        width={560}
        footer={
          <>
            <Button onClick={onClose}>Fermer</Button>
            <Button variant="inverse" iconRight="ArrowRight" onClick={() => onOpen(env.name)}>
              Ouvrir l'environnement
            </Button>
          </>
        }
      >
        <section aria-label="Secrets à fournir" className="env-stack">
          <span style={lbl}>Secrets à fournir</span>
          {created.secrets_to_provide.length === 0 ? (
            <span style={small}>Aucun secret à fournir : les réglages copiés suffisent.</span>
          ) : (
            <>
              <span style={small}>Ces secrets n'ont pas été copiés. Renseignez-les avant le premier déploiement.</span>
              <ul className="env-keys">
                {created.secrets_to_provide.map((k) => (
                  <li key={k}>{k}</li>
                ))}
              </ul>
              <Link to="/projects/$projectId/variables" params={{ projectId: project.id }} search={envSearch(env.name)} onClick={onClose} className="env-link">
                Renseigner les secrets de {env.name}
                <Icon name="ArrowRight" size={13} />
              </Link>
            </>
          )}
        </section>
        {(created.not_copied_managed ?? []).length > 0 && (
          <section aria-label="Variables fournies par une base" className="env-stack">
            <span style={lbl}>Variables fournies par une base</span>
            <span style={small}>{`Elles ne sont pas copiées : chaque base ne sert qu'un environnement. Reliez une base à ${env.name} pour les obtenir.`}</span>
            <ul className="env-keys">
              {created.not_copied_managed.map((k) => (
                <li key={k}>{k}</li>
              ))}
            </ul>
            <Link to="/databases" onClick={onClose} className="env-link">
              Ouvrir Bases de données
              <Icon name="ArrowRight" size={13} />
            </Link>
          </section>
        )}
        <p style={{ ...small, margin: 0 }}>
          {env.branch ? `Aucun déploiement n'est lancé : poussez sur ${env.branch} ou utilisez « Redéployer ». ` : "Aucun déploiement n'est lancé : utilisez « Redéployer ». "}
          {target ? `Vos domaines de cet environnement devront viser ${target}.` : "Domaines : les enregistrements DNS visent l'IP du serveur de cet environnement (onglet Domaines)."}
        </p>
      </Modal>
    );
  }

  return (
    <Modal
      title="Nouvel environnement"
      description="Un environnement a son serveur, sa branche, ses domaines et ses variables."
      onClose={onClose}
      width={560}
      footer={
        <>
          <Button onClick={onClose}>Annuler</Button>
          <Button variant="inverse" icon="Plus" disabled={!ready} onClick={submit}>
            Créer l'environnement
          </Button>
        </>
      }
    >
      <form
        className="env-stack env-stack--form"
        onSubmit={(e) => {
          e.preventDefault();
          submit();
        }}
      >
        <TextField label="Nom" mono value={name} onChange={setName} placeholder="staging" hint={problem ?? NAME_HINT} autoComplete="off" />
        {reachMessage && (
          <div role="note" style={box}>
            {reachMessage}
          </div>
        )}
        {git && (
          <ScanField
            label="Branche"
            status={branchStatus}
            items={free.map((b) => ({ value: b, badge: b === branchesQuery.data?.default_branch ? "Par défaut" : undefined }))}
            value={branch}
            onChange={setBranch}
            manual={branchManual}
            onManual={(m) => setBranchManual(m)}
            placeholder="Choisir une branche"
            hint="Un push sur cette branche déploie cet environnement."
          />
        )}
        {branchUsed && <span style={small}>Cette branche est déjà suivie par un autre environnement du projet.</span>}
        {servers.isPending ? (
          <span role="status" style={small}>
            Lecture des serveurs…
          </span>
        ) : list ? (
          <ServerField servers={list} value={effServer} onChange={setServerId} />
        ) : (
          <span role="alert" style={small}>
            Liste des serveurs indisponible pour le moment.
          </span>
        )}
        <div className="env-stack env-stack--tight">
          <span id={copyId} style={lbl}>
            Copier les réglages de
          </span>
          <Select ariaLabel="Copier les réglages de" ariaLabelledBy={copyId} mono options={sources} value={copyFrom} onChange={setCopyFrom} style={{ width: "100%", height: 36 }} />
          <span style={{ ...small, fontSize: 11 }}>Services et variables publiques sont copiés ; les secrets restent à fournir.</span>
        </div>
        {canCopySecrets && <Switch label="Copier aussi les secrets" description="Rechiffrés pour le nouvel environnement. L'opération est journalisée, sans les valeurs." checked={copySecrets} onChange={setCopySecrets} />}
        {canCopySecrets && copySecrets && (
          <div role="note" style={danger}>
            Les secrets de {copyFrom} seront utilisables par cet environnement.
          </div>
        )}
        {refusal && (
          <div role="alert" style={danger}>
            {refusal}
          </div>
        )}
      </form>
    </Modal>
  );
}
