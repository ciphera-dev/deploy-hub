import { useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useState, type ReactNode } from "react";

import { Badge, Button, Icon, IconButton } from "@/design-system";

import { assignSshKeys, deleteSshKey, isRunning, serverOpsQueryKey, serverQueryKey, SERVERS_QUERY_KEY, SSH_KEYS_QUERY_KEY, useServers, useSshKeys, type Server, type ServerOperation, type ServerRights, type SshKey } from "./api";
import { KeyModal } from "./KeyModal";
import { StepUpDialog } from "./ServerActions";
import { dateTime, depositLabel, desyncedStatus, REPORTED } from "./format";

// Clés SSH (ServerManage.jsx#SshView) branchées sur /api/ssh-keys et
// PUT /api/servers/{id}/ssh-keys. Deux vues :
// - SshKeysTab (onglet de la page Serveurs) : les clés de l'instance, ajout
//   (droit « Servers » administrateur : propriétaire, administrateur, ops) et
//   suppression (même droit + mot de passe) ; après une suppression, les
//   serveurs qui portaient la clé sont listés : elle reste dans leur
//   authorized_keys tant que la liste n'y est pas redéposée ;
// - ServerSshKeys (page d'un serveur) : statut du dernier dépôt, indicateur
//   « désynchronisé » (dépôt refusé, échoué ou sans réponse) et marqueur « à
//   resynchroniser » (clé supprimée depuis le dernier dépôt réussi), choix des
//   clés et dépôt (propriétaire + mot de passe).
// Nom et commentaire d'une clé : saisis par un membre, affichés comme du texte.

const plural = (n: number, one: string, many: string) => `${n} ${n > 1 ? many : one}`;

function KeyIdentity({ k }: { k: SshKey }) {
  return (
    <div className="srv-stack srv-stack--tight">
      <span className="srv-key__name">
        <bdi>{k.name}</bdi>
      </span>
      <span className="srv-mono srv-sub srv-ellipsis">
        {k.key_type} · {k.fingerprint}
      </span>
    </div>
  );
}

export function SshKeysTab({ rights }: { rights: ServerRights }) {
  const keys = useSshKeys();
  const servers = useServers();
  const client = useQueryClient();
  const admin = rights.administer;
  const [adding, setAdding] = useState(false);
  const [removing, setRemoving] = useState<SshKey | null>(null);
  const [resync, setResync] = useState<{ name: string; ids: string[] } | null>(null);
  const [live, setLive] = useState("");
  const names = new Map((servers.data?.servers ?? []).map((s) => [s.id, s.name]));
  const list = keys.data;

  return (
    <section aria-label="Clés SSH de l'instance" className="srv-card">
      <div className="srv-section__head">
        <div className="srv-stack srv-stack--tight">
          <h2 className="srv-h2">{list ? plural(list.length, "clé SSH", "clés SSH") : "Clés SSH"}</h2>
          <span className="srv-sub">Clés publiques de secours, déposées par le propriétaire dans /root/.ssh/authorized_keys des serveurs choisis. Ciphera ne se connecte jamais en SSH.</span>
        </div>
        {admin && (
          <Button variant="inverse" icon="Plus" onClick={() => setAdding(true)}>
            Ajouter une clé
          </Button>
        )}
      </div>

      {resync && (
        <section aria-label="Serveurs à resynchroniser" className="srv-alert srv-alert--block">
          <Icon name="TriangleExclamationPoint" size={16} color="var(--srv-warn)" />
          <div className="srv-stack">
            <strong>
              Clé « <bdi>{resync.name}</bdi> » supprimée du panneau
            </strong>
            {resync.ids.length ? (
              <>
                <span>Elle reste dans /root/.ssh/authorized_keys de ces serveurs tant que leurs clés n'y sont pas redéposées. Ouvrez chaque serveur pour redéposer ses clés (propriétaire).</span>
                <ul className="srv-links">
                  {resync.ids.map((id) => (
                    <li key={id}>
                      <Link className="srv-link" to="/servers/$serverId" params={{ serverId: id }}>
                        {names.get(id) ?? id}
                        <Icon name="ArrowRight" size={14} />
                      </Link>
                    </li>
                  ))}
                </ul>
              </>
            ) : (
              <span>Elle n'était déposée sur aucun serveur.</span>
            )}
          </div>
          <IconButton variant="ghost" size={28} icon="X" label="Masquer" onClick={() => setResync(null)} />
        </section>
      )}

      {!list ? (
        <p className="srv-empty" aria-busy={!keys.isError}>
          {keys.isError ? "Clés SSH indisponibles pour le moment." : "Chargement des clés…"}
        </p>
      ) : list.length === 0 ? (
        <p className="srv-empty">Aucune clé enregistrée. {admin ? "Ajoutez une clé publique, ou générez une paire dans le navigateur." : ""}</p>
      ) : (
        <ul className="srv-list">
          {list.map((k) => (
            <li key={k.id} className="srv-key" data-testid={`ssh-key-${k.id}`}>
              <span className="srv-icon" aria-hidden="true">
                <Icon name="KeyRound" size={15} color="var(--text-strong)" />
              </span>
              <KeyIdentity k={k} />
              <span className="srv-sub">{k.server_ids.length ? `Déposée sur ${plural(k.server_ids.length, "serveur", "serveurs")}` : "Sur aucun serveur"}</span>
              <span className="srv-sub">Ajoutée le {dateTime(k.created_at)}</span>
              {admin && <IconButton variant="ghost" size={30} icon="Trash" label={`Supprimer la clé ${k.name}`} onClick={() => setRemoving(k)} />}
            </li>
          ))}
        </ul>
      )}
      <p role="status" aria-live="polite" className="srv-note">
        {live}
      </p>

      {adding && (
        <KeyModal
          onClose={() => setAdding(false)}
          onAdded={(name) => {
            setAdding(false);
            setLive(`Clé « ${name} » ajoutée. Déposez-la depuis la page d'un serveur.`);
          }}
        />
      )}
      {removing && (
        <StepUpDialog
          title={`Supprimer la clé « ${removing.name} » ?`}
          description={removing.server_ids.length ? `Elle est déposée sur ${plural(removing.server_ids.length, "serveur", "serveurs")} : elle y restera tant que leurs clés ne sont pas redéposées.` : "Elle n'est déposée sur aucun serveur."}
          action="Supprimer"
          icon="Trash"
          danger
          run={async (stepUp) => {
            const result = await deleteSshKey(removing.id, stepUp);
            if (!result.ok) return result;
            setResync({ name: removing.name, ids: result.data.resync_server_ids });
            return null;
          }}
          onClose={() => setRemoving(null)}
          onDone={() => {
            setLive(`Clé « ${removing.name} » supprimée.`);
            setRemoving(null);
            void client.invalidateQueries({ queryKey: SSH_KEYS_QUERY_KEY });
            void client.invalidateQueries({ queryKey: SERVERS_QUERY_KEY });
          }}
        />
      )}
    </section>
  );
}

/** Clés du serveur : dernier dépôt, désynchronisation, choix et dépôt (propriétaire). */
export function ServerSshKeys({ server: s, rights, ops, onStarted }: { server: Server; rights: ServerRights; ops: ServerOperation[] | undefined; onStarted: (opId: string) => void }) {
  const keys = useSshKeys();
  const client = useQueryClient();
  const [picked, setPicked] = useState<Set<string> | null>(null);
  const [confirming, setConfirming] = useState(false);
  const owner = rights.owner;
  const list = keys.data ?? [];
  const current = new Set(list.filter((k) => k.server_ids.includes(s.id)).map((k) => k.id));
  const selected = picked ?? current;
  const ids = list.filter((k) => selected.has(k.id)).map((k) => k.id);
  const running = ops?.some(isRunning);
  const lastDeposit = ops?.find((o) => o.kind === "ssh_keys");
  const desynced = desyncedStatus(s.ssh_keys_status);

  let blocked: ReactNode = null;
  if (s.kind === "local") blocked = "Le serveur local n'a pas d'assistant root : ses clés ne se déposent pas depuis le panneau.";
  else if (s.status === "revoked") blocked = "Serveur révoqué : aucun dépôt possible.";
  else if (!owner) blocked = "Seul le propriétaire dépose les clés sur un serveur.";
  else if (!s.online) blocked = "L'agent de ce serveur n'est pas connecté : le dépôt attend son retour.";
  else if (running) blocked = "Une action est en cours sur ce serveur : le dépôt attend son issue.";
  const editable = owner && s.kind !== "local" && s.status !== "revoked";

  const toggle = (id: string) => {
    const next = new Set(selected);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    setPicked(next);
  };

  const title = ids.length ? `Déposer ${plural(ids.length, "clé", "clés")} sur ${s.name} ?` : `Retirer toutes les clés de ${s.name} ?`;

  return (
    <section aria-label="Clés SSH du serveur" className="srv-card srv-section">
      <div className="srv-section__head">
        <h2 className="srv-h2">Clés SSH</h2>
        <Link className="srv-link srv-sub" to="/servers" search={{ tab: "keys" }}>
          Gérer les clés de l'instance
        </Link>
      </div>
      {s.kind !== "local" && (
        <div className="srv-sync">
          <span className="srv-text">
            Dernier dépôt : <strong>{depositLabel(s.ssh_keys_status)}</strong>
            {lastDeposit?.reported_by_server && <span className="srv-sub"> ({REPORTED})</span>}
          </span>
          {desynced && (
            <p className="srv-alert srv-alert--inline">
              <Icon name="TriangleExclamationPoint" size={14} color="var(--srv-warn)" />
              <span>
                <Badge>désynchronisé</Badge> Les clés présentes sur le serveur peuvent différer de cette liste : une clé retirée ici peut y être restée, avec un accès root.
              </span>
            </p>
          )}
          {s.ssh_keys_resync && (
            <p className="srv-alert srv-alert--inline">
              <Icon name="RefreshCw" size={14} color="var(--srv-warn)" />
              <span>Clés à resynchroniser : une clé a été supprimée du panneau depuis le dernier dépôt réussi. Redéposez la liste pour la retirer du serveur.</span>
            </p>
          )}
        </div>
      )}
      {!keys.data ? (
        <p className="srv-sub">{keys.isError ? "Clés SSH indisponibles pour le moment." : "Chargement des clés…"}</p>
      ) : list.length === 0 ? (
        <p className="srv-sub">Aucune clé enregistrée dans l'instance : ajoutez-en depuis l'onglet « Clés SSH » de la page Serveurs.</p>
      ) : (
        <ul className="srv-list srv-list--keys">
          {list.map((k) => (
            <li key={k.id} className="srv-key srv-key--pick">
              <input type="checkbox" className="srv-check" aria-label={k.name} checked={selected.has(k.id)} disabled={!editable} onChange={() => toggle(k.id)} />
              <KeyIdentity k={k} />
            </li>
          ))}
        </ul>
      )}
      {blocked && <p className="srv-sub">{blocked}</p>}
      {editable && keys.data && (
        <div className="srv-actions">
          <Button variant="inverse" icon="Upload" disabled={!!blocked} onClick={() => setConfirming(true)}>
            Déposer les clés
          </Button>
        </div>
      )}
      {confirming && (
        <StepUpDialog
          title={title}
          description="La liste remplace les clés déposées par Ciphera dans /root/.ssh/authorized_keys de ce serveur (les autres lignes du fichier ne sont pas touchées)."
          action="Déposer"
          icon="Upload"
          run={async (stepUp) => {
            const result = await assignSshKeys(s.id, ids, stepUp);
            if (!result.ok) return result;
            onStarted(result.data.op_id);
            return null;
          }}
          onClose={() => setConfirming(false)}
          onDone={() => {
            setConfirming(false);
            setPicked(null);
            void client.invalidateQueries({ queryKey: SSH_KEYS_QUERY_KEY });
            void client.invalidateQueries({ queryKey: serverOpsQueryKey(s.id) });
            void client.invalidateQueries({ queryKey: serverQueryKey(s.id) });
          }}
        />
      )}
    </section>
  );
}
