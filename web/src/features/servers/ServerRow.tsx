import { Link } from "@tanstack/react-router";
import type { ReactNode } from "react";

import { Badge, Icon, type IconName } from "@/design-system";

import type { Server, ServerStatus } from "./api";
import { displayAddress, keysDesynced, NONE, STATUS_LABEL } from "./format";

// Ligne de ServersPage.jsx#ServerRow, réduite aux données de GET /api/servers :
// nom (servers.name), adresse vue par le panneau, état (registre des agents),
// système et version de l'agent. Les champs venus de NodeInfo (nom d'hôte,
// système, noyau, architecture, version de l'agent) sont déclarés par l'agent :
// texte seul, isolé dans <bdi>, jamais utilisés pour une décision (ni logo, ni
// lien, ni action). Aucune action ici (révocation, drainage : page du serveur,
// ouverte par le nom). « clés SSH désynchronisées » : dernier dépôt refusé,
// échoué ou sans réponse, ou clé supprimée depuis (revue T14, I1 et I2).

const STATUS_ICON: Record<ServerStatus, [IconName, string]> = {
  online: ["CircleCheck", "var(--green-500)"],
  offline: ["CircleX", "var(--text-negative)"],
  draining: ["CirclePause", "var(--srv-warn)"],
  revoked: ["Ban", "var(--text-muted)"],
};

/** Valeur déclarée par l'agent : texte isolé, « — » si absente. */
function Declared({ value }: { value: string | null | undefined }) {
  return value ? <bdi>{value}</bdi> : <span>{NONE}</span>;
}

/** Champ d'une ligne : libellé masqué sur bureau (en-têtes de colonnes), visible sur mobile. */
function Field({ label, className, children }: { label: string; className?: string; children: ReactNode }) {
  return (
    <div className={`srv-field${className ? ` ${className}` : ""}`}>
      <span className="srv-field__k">{label}</span>
      <div className="srv-field__v">{children}</div>
    </div>
  );
}

export function ServerRow({ server: s }: { server: Server }) {
  const [icon, color] = STATUS_ICON[s.status];
  return (
    <li className="srv-row" data-testid={`server-${s.id}`}>
      <div className="srv-field srv-field--name">
        <span className="srv-icon" aria-hidden="true">
          <Icon name="Server" size={18} color={s.status === "offline" ? "var(--text-subtle)" : "var(--text-strong)"} />
        </span>
        <div className="srv-stack">
          <span className="srv-title">
            <Link className="srv-name srv-name--link" to="/servers/$serverId" params={{ serverId: s.id }}>
              {s.name}
            </Link>
            {s.outdated_agent && <Badge>agent à mettre à jour</Badge>}
            {s.kind === "remote" && keysDesynced(s) && <Badge>clés SSH désynchronisées</Badge>}
          </span>
          <span className="srv-sub">
            <span className="srv-declared">hôte déclaré par l'agent : </span>
            <Declared value={s.hostname} />
          </span>
        </div>
      </div>
      <Field label="Adresse" className="srv-field--addr">
        <span className="srv-mono">{displayAddress(s.address)}</span>
      </Field>
      <Field label="État">
        <span className="srv-status">
          <Icon name={icon} size={15} color={color} />
          <span>{STATUS_LABEL[s.status]}</span>
        </span>
        {s.status === "offline" && s.link_error && <span className="srv-sub">{s.link_error}</span>}
      </Field>
      <Field label="Système (déclaré par l'agent)">
        <span className="srv-text">
          <Declared value={s.os} />
        </span>
        {(s.arch || s.kernel) && (
          <span className="srv-sub">
            {s.arch && <bdi>{s.arch}</bdi>}
            {s.arch && s.kernel && " · "}
            {s.kernel && (
              <>
                noyau <bdi>{s.kernel}</bdi>
              </>
            )}
          </span>
        )}
      </Field>
      <Field label="Agent (déclaré par l'agent)" className="srv-field--agent">
        <span className="srv-mono">
          <Declared value={s.agent_version} />
        </span>
      </Field>
    </li>
  );
}
