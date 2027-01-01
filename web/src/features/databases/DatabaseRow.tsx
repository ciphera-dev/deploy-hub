import { useQueryClient } from "@tanstack/react-query";
import { useState, type ReactNode } from "react";

import mariadbLogo from "@/assets/images/db/mariadb.png";
import mongodbLogo from "@/assets/images/db/mongodb.png";
import mysqlLogo from "@/assets/images/db/mysql.png";
import postgresqlLogo from "@/assets/images/db/postgresql.png";
import redisLogo from "@/assets/images/db/redis.svg";
import { Badge, Button, Icon, Menu, Modal, StatusDot, useToast, type MenuItem } from "@/design-system";
import { SERVERS_QUERY_KEY } from "@/features/servers/api";

import { databasesQueryKey, ENGINE_LABELS, formatGb, refusalMessage, storagePercent, STORAGE_SIZES, useRestart, useResize, useRetryOp, useRotate, useSetReplicas, useUnlink, useUpdateImage, type DatabaseRights, type DatabaseView } from "./api";
import { blockedReason, DatabaseDetail, type DatabaseAction } from "./DatabaseDetail";
import { DeleteDatabaseModal } from "./DeleteDatabaseModal";
import { LinkDatabaseModal } from "./LinkDatabaseModal";

// Ligne de Databases.jsx#DatabasesPage (base, projet · serveur, stockage, connexions,
// sauvegarde, menu), dépliée en détail au clic. Le menu suit les droits (matrix.rs) : aucun
// pour le lecteur ; « Relier » seulement avec le droit d'écrire les variables ; « Supprimer »
// pour l'administration. Les gestes qui changent la spec sont grisés pendant une opération (D15).

const LOGOS: Record<string, string> = { postgresql: postgresqlLogo, mysql: mysqlLogo, mariadb: mariadbLogo, mongodb: mongodbLogo, redis: redisLogo };

export function EngineLogo({ engine, size = 36 }: { engine: string; size?: number }) {
  const src = LOGOS[engine];
  return (
    <span className="db-logo" style={{ width: size, height: size, borderRadius: size * 0.26 }}>
      {src ? <img src={src} alt={ENGINE_LABELS[engine] ?? engine} width={Math.round(size * 0.66)} height={Math.round(size * 0.66)} /> : <Icon name="Database" size={Math.round(size * 0.5)} color="#26262c" />}
    </span>
  );
}

/** Niveau de la barre de stockage : couleur à 70 et 85 % (maquette). */
export const storageLevel = (pct: number) => (pct >= 85 ? "full" : pct >= 70 ? "warn" : "ok");

function Field({ label, className, children }: { label: string; className?: string; children: ReactNode }) {
  return (
    <div className={`db-field${className ? ` ${className}` : ""}`}>
      <span className="db-field__k">{label}</span>
      {children}
    </div>
  );
}

/** Pastille et mentions de la ligne : état, opération en attente, stockage presque plein. */
function stateLine(d: DatabaseView): ["ok" | "error" | "pending", string[]] {
  const notes: string[] = [];
  if (d.state === "failed") notes.push("en échec");
  else if (d.state === "creating") notes.push("création…");
  if (d.pending_op === "rotate") notes.push("rotation en cours");
  else if (d.pending_op) notes.push("redémarrage en cours");
  if (d.storage_warning) notes.push("stockage presque plein");
  return [d.state === "failed" ? "error" : notes.length ? "pending" : "ok", notes];
}

type Dialog = "rotate" | "restart" | "update" | "unlink" | "resize" | "link" | "delete";

function Confirm({ title, description, action, icon, busy, onClose, onConfirm }: { title: string; description: string; action: string; icon: "KeyRound" | "RotateCcw" | "CircleArrowUp" | "Unlink"; busy: boolean; onClose: () => void; onConfirm: () => void }) {
  return (
    <Modal
      title={title}
      description={description}
      width={460}
      onClose={onClose}
      footer={
        <>
          <Button onClick={onClose}>Annuler</Button>
          <Button variant="inverse" icon={busy ? "Loader" : icon} disabled={busy} onClick={onConfirm}>
            {action}
          </Button>
        </>
      }
    />
  );
}

function ResizeModal({ database: d, onClose }: { database: DatabaseView; onClose: () => void }) {
  const { flash } = useToast();
  const resize = useResize(d.id);
  const bigger = STORAGE_SIZES.filter((s) => s > d.storage_gb);
  const [size, setSize] = useState<number | undefined>(bigger[0]);
  const [err, setErr] = useState("");
  // Opération en attente (D15) : le changement est refusé (`409 op_pending`), la fenêtre le dit.
  const blocked = blockedReason(d);
  return (
    <Modal
      title={`Augmenter le stockage de ${d.name}`}
      description={`Taille actuelle : ${d.storage_gb} Go. Le stockage ne peut qu'augmenter ; il reste indicatif, sans quota dur sur le serveur.`}
      width={460}
      onClose={onClose}
      footer={
        <>
          <Button onClick={onClose}>Annuler</Button>
          <Button
            variant="inverse"
            icon={resize.isPending ? "Loader" : "HardDrive"}
            disabled={!!blocked || !size || resize.isPending}
            onClick={() =>
              size &&
              resize.mutate(size, {
                onSuccess: () => {
                  flash(`${d.name} : ${size} Go`);
                  onClose();
                },
                onError: (e) => setErr(refusalMessage(e)),
              })
            }
          >
            Augmenter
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
        <div className="db-sizes" role="group" aria-label="Nouvelle taille">
          {bigger.map((c) => (
            <button key={c} type="button" className="db-size" aria-pressed={size === c} onClick={() => setSize(c)}>
              {c} Go
            </button>
          ))}
        </div>
        {err && (
          <p className="db-error" role="alert">
            {err}
          </p>
        )}
      </div>
    </Modal>
  );
}

export function DatabaseRow({ database: d, rights, open, onToggle }: { database: DatabaseView; rights: DatabaseRights; open: boolean; onToggle: () => void }) {
  const client = useQueryClient();
  const { flash } = useToast();
  const [dialog, setDialog] = useState<Dialog | null>(null);
  // Rotations réussies : remonte la carte Connexion, ce qui efface le mot de passe révélé.
  const [rotations, setRotations] = useState(0);
  const rotate = useRotate(d.id);
  const restart = useRestart(d.id);
  const update = useUpdateImage(d.id);
  const unlink = useUnlink(d.id);
  const replicas = useSetReplicas(d.id);
  const retry = useRetryOp(d.id);
  const blocked = blockedReason(d);
  const pct = storagePercent(d);
  const engine = ENGINE_LABELS[d.engine] ?? d.engine;
  const [dot, notes] = stateLine(d);
  const close = () => setDialog(null);
  const fail = (e: unknown) => {
    close();
    flash(refusalMessage(e));
  };

  const act = (a: DatabaseAction) => {
    if (a === "replica-add" || a === "replica-remove") {
      const count = d.replicas.length + (a === "replica-add" ? 1 : -1);
      replicas.mutate(count, { onSuccess: () => flash(a === "replica-add" ? "Réplica en lecture demandé." : "Réplica retiré."), onError: fail });
      return;
    }
    if (a === "retry") {
      if (!retry.isPending) retry.mutate(undefined, { onSuccess: () => flash("Opération renvoyée à l'agent."), onError: fail });
      return;
    }
    setDialog(a);
  };

  const items: MenuItem[] = [];
  if (rights.write) {
    items.push({ icon: "HardDrive", label: "Augmenter le stockage", disabled: !!blocked || d.storage_gb >= STORAGE_SIZES[STORAGE_SIZES.length - 1]!, onSelect: () => setDialog("resize") });
    items.push({ icon: "RotateCcw", label: "Redémarrer", disabled: !!blocked, onSelect: () => setDialog("restart") });
    if (d.update_available) items.push({ icon: "CircleArrowUp", label: "Mettre à jour", disabled: !!blocked, onSelect: () => setDialog("update") });
  }
  if (rights.link) items.push(d.link ? { icon: "Unlink", label: "Délier", disabled: !!blocked, onSelect: () => setDialog("unlink") } : { icon: "Link2", label: "Relier à un projet", disabled: !!blocked, onSelect: () => setDialog("link") });
  if (rights.admin) items.push("separator", { icon: "Trash", label: "Supprimer", danger: true, onSelect: () => setDialog("delete") });

  const env = d.link?.environment ?? "l'environnement relié";
  let modal: ReactNode = null;
  if (dialog === "rotate")
    modal = (
      <Confirm
        title={`Régénérer le mot de passe de ${d.name} ?`}
        description={d.link ? `Les nouvelles connexions échoueront jusqu'au redéploiement de ${d.link.project} / ${env}, lancé automatiquement.` : "La base n'est reliée à aucun environnement : mettez à jour vos applications avec le nouveau mot de passe."}
        action="Régénérer"
        icon="KeyRound"
        busy={rotate.isPending}
        onClose={close}
        onConfirm={() => rotate.mutate(undefined, { onSuccess: () => { setRotations((n) => n + 1); close(); flash("Rotation du mot de passe demandée."); }, onError: fail })}
      />
    );
  else if (dialog === "restart")
    modal = <Confirm title={`Redémarrer ${d.name} ?`} description="La base est indisponible quelques secondes ; les connexions ouvertes sont coupées." action="Redémarrer" icon="RotateCcw" busy={restart.isPending} onClose={close} onConfirm={() => restart.mutate(undefined, { onSuccess: () => { close(); flash(`${d.name} redémarre.`); }, onError: fail })} />;
  else if (dialog === "update")
    modal = <Confirm title={`Mettre à jour ${d.name} ?`} description={`Image plus récente de ${engine} ${d.version}, même branche de version. La base redémarre quelques secondes.`} action="Mettre à jour" icon="CircleArrowUp" busy={update.isPending} onClose={close} onConfirm={() => update.mutate(undefined, { onSuccess: () => { close(); flash(`Mise à jour de ${d.name} lancée.`); }, onError: fail })} />;
  else if (dialog === "unlink" && d.link)
    modal = (
      <Confirm
        title={`Délier ${d.name} ?`}
        description={`La variable ${d.link.variable} est retirée de ${d.link.project} / ${d.link.environment}, et ses conteneurs quittent le réseau de la base. La base et ses données restent.`}
        action="Délier"
        icon="Unlink"
        busy={unlink.isPending}
        onClose={close}
        onConfirm={() => unlink.mutate(undefined, { onSuccess: () => { close(); flash(`${d.name} n'est plus reliée.`); }, onError: fail })}
      />
    );
  else if (dialog === "resize") modal = <ResizeModal database={d} onClose={close} />;
  else if (dialog === "link") modal = <LinkDatabaseModal database={d} onClose={close} />;
  else if (dialog === "delete")
    modal = (
      <DeleteDatabaseModal
        database={d}
        onClose={close}
        onDone={() => {
          close();
          client.setQueryData<DatabaseView[]>(databasesQueryKey, (list) => list?.filter((x) => x.id !== d.id));
          void client.invalidateQueries({ queryKey: databasesQueryKey });
          void client.invalidateQueries({ queryKey: SERVERS_QUERY_KEY });
          flash(`${d.name} supprimée.`);
        }}
      />
    );

  return (
    <li className="db-item" data-open={open} data-testid={`database-${d.id}`}>
      <div className="db-row" onClick={onToggle}>
        <div className="db-field db-field--name">
          <EngineLogo engine={d.engine} />
          <div className="db-stack">
            <span className="db-title">
              <button type="button" className="db-toggle" aria-expanded={open} onClick={(e) => { e.stopPropagation(); onToggle(); }}>
                {d.name}
              </button>
              {d.replicas.length > 0 && <Badge>{`${d.replicas.length} réplica${d.replicas.length > 1 ? "s" : ""}`}</Badge>}
              {d.update_available && <Badge>Mise à jour disponible</Badge>}
            </span>
            <span className={`db-sub${d.storage_warning || d.state === "failed" ? " db-sub--warn" : ""}`}>
              <StatusDot status={dot} />
              {engine} {d.version}
              {notes.map((n) => ` · ${n}`).join("")}
            </span>
          </div>
        </div>
        <Field label="Projet · serveur">
          <span className="db-mono">{d.link ? `${d.link.project} / ${d.link.environment}` : <span className="db-faint">non reliée</span>}</span>
          <span className="db-mono">
            <small>{d.server.name}</small>
          </span>
        </Field>
        <Field label="Stockage">
          <span className="db-storage">
            <span>{d.used_bytes == null ? "—" : formatGb(d.used_bytes)}</span>
            <span className="db-faint">{pct == null ? `${d.storage_gb} Go` : `${pct} % de ${d.storage_gb} Go`}</span>
          </span>
          <span className="db-bar" data-level={storageLevel(pct ?? 0)} aria-hidden="true">
            <span style={{ width: `${Math.min(100, pct ?? 0)}%` }} />
          </span>
        </Field>
        <Field label="Connexions">
          <span className="db-mono" data-testid="connections">
            {d.connections ?? "—"}
            {d.max_connections != null && <small> / {d.max_connections}</small>}
          </span>
        </Field>
        <Field label="Sauvegarde">
          <span className="db-backup">Bientôt</span>
        </Field>
        <div className="db-menu" onClick={(e) => e.stopPropagation()}>
          {items.length > 0 && <Menu items={items} label={`Actions sur ${d.name}`} />}
        </div>
      </div>
      {open && <DatabaseDetail database={d} rights={rights} revealKey={rotations} onAction={act} />}
      {modal}
    </li>
  );
}
