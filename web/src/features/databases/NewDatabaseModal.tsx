import { useId, useState } from "react";

import { Button, Icon, Modal, Select, TextField, useToast } from "@/design-system";
import { useServerChoices } from "@/features/environments/ServerField";
import type { Server } from "@/features/servers/api";

import { defaultVariable, ENGINE_LABELS, nameProblem, refusalMessage, STORAGE_SIZES, useCreateDatabase, useEngines, type DatabaseRights, type NewDatabaseBody } from "./api";
import { EngineLogo } from "./DatabaseRow";
import { LinkFields, NO_PROJECT, useProjectName, type LinkChoice } from "./LinkDatabaseModal";

// Databases.jsx#NewDbModal : moteur, nom, version (selon le moteur), serveur, stockage, et le
// projet relié quand le rôle peut écrire ses variables (D1). L'interrupteur « Sauvegardes
// quotidiennes » n'est pas porté (tranche 4, D14).

/** Protocole d'agent minimal des bases managées (D12). */
export const DATABASE_PROTO = 8;

/** Raison pour laquelle un serveur ne peut pas recevoir une base (`null` : il le peut). */
export function databaseServerUnavailable(s: Pick<Server, "status" | "draining" | "proto_version">): string | null {
  if (s.status === "revoked") return "révoqué";
  if (s.draining) return "en drainage, ne reçoit plus de nouvelle base";
  if (s.proto_version == null) return "agent jamais connecté";
  if (s.proto_version < DATABASE_PROTO) return "agent à mettre à jour pour les bases managées";
  return null;
}

const capital = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);

function ServerChoice({ servers, value, onChange }: { servers: Server[]; value: string; onChange: (id: string) => void }) {
  const id = useId();
  const unavailable = servers.map((s) => [s, databaseServerUnavailable(s)] as const).filter((x): x is readonly [Server, string] => x[1] !== null);
  return (
    <div className="db-group">
      <span id={`${id}-l`} className="db-label">
        Serveur
      </span>
      <Select
        ariaLabelledBy={`${id}-l`}
        ariaDescribedBy={unavailable.length ? `${id}-n` : undefined}
        icon="Server"
        mono
        placeholder="Choisir un serveur"
        items={servers.map((s) => {
          const reason = databaseServerUnavailable(s);
          return { value: s.id, label: s.name, hint: reason ? capital(reason) : !s.online ? "Hors ligne : créée à son retour" : undefined, disabled: reason !== null };
        })}
        value={value || undefined}
        onChange={onChange}
        style={{ width: "100%", height: 36 }}
      />
      {unavailable.length === servers.length && (
        <p className="db-error" role="alert">
          Aucun serveur ne peut recevoir une base pour le moment.
        </p>
      )}
      {unavailable.length > 0 && (
        <ul id={`${id}-n`} className="db-reasons">
          {unavailable.map(([s, reason]) => (
            <li key={s.id}>
              <span className="db-mono">{s.name}</span> : {reason}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

export function NewDatabaseModal({ rights, taken, onClose }: { rights: DatabaseRights; taken: (name: string) => boolean; onClose: () => void }) {
  const { flash } = useToast();
  const engines = useEngines();
  const servers = useServerChoices();
  const create = useCreateDatabase();
  const versionId = useId();
  const [engine, setEngine] = useState("postgresql");
  const [version, setVersion] = useState("");
  const [name, setName] = useState("");
  const [chosenServer, setServerId] = useState("");
  const [storage, setStorage] = useState<number>(20);
  const [link, setLink] = useState<LinkChoice>({ projectId: NO_PROJECT, environment: "" });
  const [err, setErr] = useState("");
  const project = useProjectName(link.projectId);

  const catalog = engines.data ?? [];
  const current = catalog.find((e) => e.engine === engine);
  const versions = current?.versions ?? [];
  // Version : la plus récente du moteur choisi, tant que l'utilisateur n'en a pas choisi une autre.
  const chosenVersion = versions.includes(version) ? version : (versions[0] ?? "");
  const list = servers.data ?? [];
  // Serveur : le premier qui peut recevoir une base (le local d'abord), tant qu'aucun n'est choisi.
  const serverId = chosenServer || (list.find((s) => !databaseServerUnavailable(s))?.id ?? "");

  const n = name.trim().toLowerCase();
  const problem = nameProblem(n, taken);
  const server = list.find((s) => s.id === serverId);
  const serverOk = !!server && !databaseServerUnavailable(server);
  const linking = link.projectId !== NO_PROJECT;
  const linkOk = !linking || !!link.environment;
  const variable = current?.default_variable ?? defaultVariable(engine);
  const ready = !!n && !problem && !!chosenVersion && serverOk && linkOk && !create.isPending;

  const submit = () => {
    if (!ready) return;
    setErr("");
    const body: NewDatabaseBody = { engine, version: chosenVersion, name: n, server_id: serverId, storage_gb: storage, ...(linking ? { link: { project_id: link.projectId, environment: link.environment } } : {}) };
    create.mutate(body, {
      onSuccess: (view) => {
        flash(`Création de ${view.name}…`);
        onClose();
      },
      onError: (e) => setErr(refusalMessage(e)),
    });
  };

  return (
    <Modal
      title="Nouvelle base de données"
      description="Créée sur un de vos serveurs, joignable seulement depuis le réseau privé de l'environnement relié."
      width={620}
      onClose={onClose}
      footer={
        <>
          <Button onClick={onClose}>Annuler</Button>
          <Button variant="inverse" icon={create.isPending ? "Loader" : undefined} disabled={!ready} onClick={submit}>
            Créer la base
          </Button>
        </>
      }
    >
      <div className="db-form">
        <fieldset className="db-group">
          <legend className="db-label">Moteur</legend>
          <div className="db-engines">
            {(catalog.length ? catalog.map((e) => e.engine) : Object.keys(ENGINE_LABELS)).map((k) => (
              <button
                key={k}
                type="button"
                className="db-engine"
                aria-pressed={engine === k}
                onClick={() => {
                  setEngine(k);
                  setVersion("");
                }}
              >
                <EngineLogo engine={k} size={34} />
                {catalog.find((e) => e.engine === k)?.label ?? ENGINE_LABELS[k] ?? k}
              </button>
            ))}
          </div>
        </fieldset>
        <div className="db-two">
          <div className="db-group">
            <TextField label="Nom" placeholder="prod-main" mono autoComplete="off" ariaDescribedBy={`${versionId}-name-error`} value={name} onChange={(v) => { setName(v); setErr(""); }} />
            <p id={`${versionId}-name-error`} className="db-error db-live" aria-live="polite">
              {problem ?? ""}
            </p>
          </div>
          <div className="db-group">
            <span id={versionId} className="db-label">
              Version
            </span>
            <Select ariaLabelledBy={versionId} mono items={versions.map((v) => ({ value: v }))} value={chosenVersion || undefined} onChange={setVersion} style={{ width: "100%", height: 36 }} />
          </div>
        </div>
        {servers.data === null ? (
          <p className="db-hint">Liste des serveurs indisponible pour le moment.</p>
        ) : (
          <ServerChoice
            servers={list}
            value={serverId}
            onChange={(id) => {
              setServerId(id);
              setLink((l) => ({ ...l, environment: "" }));
            }}
          />
        )}
        {rights.link && <LinkFields optional serverId={serverId} value={link} onChange={setLink} />}
        <div className="db-group">
          <span className="db-label" id={`${versionId}-s`}>
            Stockage <span className="db-mono">{storage} Go</span>
          </span>
          <div className="db-sizes" role="group" aria-labelledby={`${versionId}-s`}>
            {STORAGE_SIZES.map((c) => (
              <button key={c} type="button" className="db-size" aria-pressed={storage === c} onClick={() => setStorage(c)}>
                {c} Go
              </button>
            ))}
          </div>
          <p className="db-hint">Taille indicative, qui pourra être augmentée : le panneau prévient à 85 %.</p>
        </div>
        <p className="db-note">
          <Icon name="Archive" size={13} />
          Sauvegardes : disponibles avec une prochaine version de Ciphera.
        </p>
        {err && (
          <p className="db-error" role="alert">
            {err}
          </p>
        )}
        {linking && link.environment ? (
          <p className="db-announce">
            <Icon name="Braces" size={12} />
            <span>
              La variable <code>{variable}</code> sera ajoutée à {project} / {link.environment}.
            </span>
          </p>
        ) : (
          <p className="db-announce">
            <Icon name="Braces" size={12} />
            <span>Aucune variable n'est ajoutée tant que la base n'est reliée à aucun environnement.</span>
          </p>
        )}
      </div>
    </Modal>
  );
}
