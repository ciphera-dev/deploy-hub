import type { CreatedJoinToken, JoinTokenStatus, Server } from "@/features/servers/api";

// Serveurs simulés (mode MSW et tests) : le serveur local du panneau, un nœud
// en ligne dont l'agent est à mettre à jour, un nœud hors ligne qui n'a jamais
// déclaré ses informations (champs `null`) et un nœud en drainage. Formes de
// GET /api/servers et des jetons de jonction. Aucun jeton réel : la commande
// factice ne contient qu'une chaîne d'exemple.

export const LOCAL_SERVER_ID = "00000000-0000-4000-8000-00000000a001";
export const NODE_ID = "00000000-0000-4000-8000-00000000a002";
export const OFFLINE_ID = "00000000-0000-4000-8000-00000000a003";
export const DRAINING_ID = "00000000-0000-4000-8000-00000000a004";
export const JOIN_TOKEN_ID = "00000000-0000-4000-8000-00000000b001";

export const SERVERS: Server[] = [
  {
    id: LOCAL_SERVER_ID,
    name: "local",
    kind: "local",
    role: "control",
    status: "online",
    online: true,
    address: "127.0.0.1",
    hostname: "srv-par-01",
    os: "Debian GNU/Linux 13 (trixie)",
    kernel: "6.12.48-1-amd64",
    arch: "x86_64",
    agent_version: "0.2.0",
    proto_version: 7,
    last_seen_at: "2026-12-09T08:12:04.000Z",
    created_at: "2026-11-02T09:30:00.000Z",
    draining: false,
    cert_expires_at: "2027-03-14T00:00:00.000Z",
    outdated_agent: false,
  },
  {
    id: NODE_ID,
    name: "srv-fra-01",
    kind: "remote",
    role: "node",
    status: "online",
    online: true,
    address: "203.0.113.24",
    hostname: "fra-01.example.net",
    os: "Ubuntu 24.04.3 LTS",
    kernel: "6.8.0-71-generic",
    arch: "aarch64",
    agent_version: "0.1.4",
    proto_version: 6,
    last_seen_at: "2026-12-09T08:11:58.000Z",
    created_at: "2026-12-04T14:02:00.000Z",
    draining: false,
    cert_expires_at: "2027-03-04T14:02:00.000Z",
    outdated_agent: true,
  },
  {
    id: OFFLINE_ID,
    name: "srv-iad-01",
    kind: "remote",
    role: "node",
    status: "offline",
    online: false,
    address: "198.51.100.7",
    hostname: null,
    os: null,
    kernel: null,
    arch: null,
    agent_version: null,
    proto_version: null,
    last_seen_at: "2026-12-08T21:40:00.000Z",
    created_at: "2026-12-06T10:15:00.000Z",
    draining: false,
    cert_expires_at: null,
    outdated_agent: false,
  },
  {
    id: DRAINING_ID,
    name: "srv-ams-02",
    kind: "remote",
    role: "node",
    status: "draining",
    online: true,
    address: "192.0.2.41",
    hostname: "ams-02",
    os: "Debian GNU/Linux 12 (bookworm)",
    kernel: "6.1.0-40-amd64",
    arch: "x86_64",
    agent_version: "0.2.0",
    proto_version: 7,
    last_seen_at: "2026-12-09T08:10:30.000Z",
    created_at: "2026-12-07T16:45:00.000Z",
    draining: true,
    cert_expires_at: "2027-03-07T16:45:00.000Z",
    outdated_agent: false,
  },
];

/** Réponse de création d'un jeton : commande d'exemple, valable 1 h à partir de `now`. */
export function createdJoinToken(now = Date.now(), id = JOIN_TOKEN_ID): CreatedJoinToken {
  const join = "cj1_exemple-de-chaine-de-jonction";
  return {
    id,
    join,
    command: `curl --proto '=https' --tlsv1.2 -fsSL https://releases.example.com/install.sh | sudo sh -s -- --join ${join}`,
    expires_at: new Date(now + 3600_000).toISOString(),
  };
}

export function joinTokenStatus(status: JoinTokenStatus["status"], expiresAt: string, serverId = NODE_ID): JoinTokenStatus {
  return { status, expires_at: expiresAt, server_id: status === "ready" ? serverId : null };
}

/** 409 `link_not_reachable` : texte du plan de contrôle (agents::enroll::LinkRefusal). */
export const LINK_NOT_REACHABLE = {
  error: {
    code: "link_not_reachable",
    message:
      "Le lien des agents n'écoute que cette machine : un serveur distant ne pourrait pas s'y connecter. Ouvrez-le avec CIPHERA_AGENT_LINK_BIND (par exemple 0.0.0.0), autorisez le port UDP du lien dans le pare-feu, puis redémarrez Ciphera.",
  },
};
