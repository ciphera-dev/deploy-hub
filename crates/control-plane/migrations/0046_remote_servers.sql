-- Serveurs distants (v0.2, tranche 1). Migration additive : aucune colonne
-- existante modifiee, aucune ligne existante touchee.
--
-- 1. servers : adresse et informations remontees par l'agent (NodeInfo),
--    version du protocole negociee, derniere connexion, drainage, et role
--    (`control` : machine du plan de controle, `node` : serveur ajoute par
--    jeton). Les serveurs deja enregistres prennent le role `control`.
-- 2. join_tokens : jetons de jonction a usage unique (1 h), seul le SHA-256
--    du jeton est stocke ; lie a la cle de l'agent (spki_sha256) a la
--    premiere utilisation, puis au certificat emis.
-- 3. server_ops : actions serveur envoyees a un agent (redemarrage, mises a
--    jour, cles SSH, mot de passe root, certificat) et leur issue.
-- 4. ssh_keys : cles SSH publiques de l'instance (jamais de cle privee).
-- 5. server_ssh_keys : cles deposees sur chaque serveur.

ALTER TABLE servers
    -- Adresse distante de la derniere connexion QUIC.
    ADD COLUMN address        text,
    ADD COLUMN hostname       text,
    ADD COLUMN os             text,
    ADD COLUMN kernel         text,
    ADD COLUMN arch           text,
    ADD COLUMN agent_version  text,
    ADD COLUMN proto_version  integer,
    ADD COLUMN role           text NOT NULL DEFAULT 'control' CHECK (role IN ('control', 'node')),
    ADD COLUMN last_seen_at   timestamptz,
    ADD COLUMN draining_at    timestamptz;

-- Nom unique (sans tenir compte de la casse) parmi les serveurs distants non
-- revoques. Le serveur local (toujours nomme `local`, un seul : index
-- servers_single_local) est hors de l'index : `register_local` (ON CONFLICT
-- DO NOTHING) ne peut donc pas etre bloque par le nom d'un serveur distant.
-- Une instance v0.1.3 n'a que son serveur local : aucune ligne ne viole cet
-- index.
CREATE UNIQUE INDEX servers_active_remote_name ON servers (lower(name))
    WHERE kind = 'remote' AND revoked_at IS NULL;

CREATE TABLE join_tokens (
    id           uuid        PRIMARY KEY,
    -- SHA-256 du jeton, jamais le jeton.
    token_hash   bytea       NOT NULL UNIQUE CHECK (octet_length(token_hash) = 32),
    server_name  text        NOT NULL CHECK (char_length(server_name) BETWEEN 1 AND 64),
    created_by   uuid        REFERENCES users (id) ON DELETE SET NULL,
    created_at   timestamptz NOT NULL DEFAULT now(),
    expires_at   timestamptz NOT NULL,
    used_at      timestamptz,
    -- Empreinte de la cle publique de l'agent, fixee a la premiere
    -- utilisation, au format de pki::fingerprint_sha256 (`AB:CD:...`).
    spki_sha256  text        CHECK (spki_sha256 ~ '^([0-9A-F]{2}:){31}[0-9A-F]{2}$'),
    -- Tire a la creation du jeton. Pas de cle etrangere vers servers : la
    -- ligne servers n'existe qu'apres signature du certificat.
    server_id    uuid        NOT NULL UNIQUE,
    issued_at    timestamptz,
    cert_pem     text,
    -- Coherence du cycle de vie : en attente, puis utilise (cle liee), puis
    -- certificat emis.
    CHECK (expires_at > created_at),
    CHECK (spki_sha256 IS NULL OR used_at IS NOT NULL),
    CHECK (issued_at IS NULL OR used_at IS NOT NULL),
    CHECK (cert_pem IS NULL OR issued_at IS NOT NULL)
);
-- Purge des jetons expires : applicative (taches 6 et 7), par cet index.
CREATE INDEX join_tokens_expires_at ON join_tokens (expires_at);

CREATE TABLE server_ops (
    id           uuid        PRIMARY KEY,
    server_id    uuid        NOT NULL REFERENCES servers (id) ON DELETE CASCADE,
    kind         text        NOT NULL CHECK (kind IN ('reboot', 'system_update', 'agent_update',
                                                      'ssh_keys', 'reset_root_password', 'renew_cert')),
    actor_id     uuid        REFERENCES users (id) ON DELETE SET NULL,
    status       text        NOT NULL CHECK (status IN ('sent', 'done', 'refused', 'failed', 'no_reply')),
    -- Motif d'un refus ou d'un echec (meme borne que ServerOpOutcome) ; jamais
    -- de mot de passe.
    detail       text        CHECK (octet_length(detail) <= 4096),
    created_at   timestamptz NOT NULL DEFAULT now(),
    finished_at  timestamptz
);
CREATE INDEX server_ops_server_created ON server_ops (server_id, created_at DESC);
-- Une seule action en cours par serveur (deux demandes simultanees : la
-- seconde echoue sur cet index).
CREATE UNIQUE INDEX server_ops_one_in_progress ON server_ops (server_id) WHERE status = 'sent';

CREATE TABLE ssh_keys (
    id           uuid        PRIMARY KEY,
    name         text        NOT NULL CHECK (char_length(name) BETWEEN 1 AND 64),
    -- Une ligne OpenSSH (meme borne que ServerOp::SetSshKeys).
    public_key   text        NOT NULL CHECK (octet_length(public_key) BETWEEN 1 AND 1024),
    -- SHA-256 au format OpenSSH.
    fingerprint  text        NOT NULL UNIQUE,
    created_by   uuid        REFERENCES users (id) ON DELETE SET NULL,
    created_at   timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE server_ssh_keys (
    server_id  uuid NOT NULL REFERENCES servers (id) ON DELETE CASCADE,
    key_id     uuid NOT NULL REFERENCES ssh_keys (id) ON DELETE CASCADE,
    PRIMARY KEY (server_id, key_id)
);
-- Suppression d'une cle : retrouver ses serveurs sans parcourir la table.
CREATE INDEX server_ssh_keys_key ON server_ssh_keys (key_id);
