-- Bases de donnees managees (v0.2, tranche 3). Migration additive : tables
-- nouvelles et colonne nullable `project_variables.database_id` ; aucune
-- ligne ni colonne existante modifiee.
--
-- 1. databases : etat voulu d'une base (moteur, version, image epinglee par
--    digest, serveur, stockage indicatif), mots de passe scelles
--    (`SecretBox::seal_bound`, etiquettes `databases|<id>|app|admin|replication`),
--    etat et mesures remontes par l'agent. Le compte de replication existe
--    pour PostgreSQL seulement. Le nom suit `^[a-z][a-z0-9-]{1,30}$` ; le
--    `-` final, `--` et les noms reserves (D17) sont refuses par le code
--    (`shared::databases::valid_name`).
-- 2. database_links : environnement relie (un seul par base) et nom de la
--    variable geree qui y porte l'URL de connexion.
-- 3. database_replicas : replicas en lecture (PostgreSQL, 3 au plus).
-- 4. database_ops : rotation du mot de passe application et redemarrage ;
--    une seule operation en attente par base. Le nouveau mot de passe d'une
--    rotation est scelle sur la ligne (`database_ops|<id>|password`).
-- 5. database_removals : bases supprimees a retirer de leur serveur, sans
--    cle etrangere vers `databases` (la ligne de la base n'existe plus).
-- 6. project_variables.database_id : variable geree par une base, toujours
--    secrete, supprimee avec sa base.

CREATE TABLE databases (
    id                          uuid        PRIMARY KEY,
    name                        text        NOT NULL UNIQUE CHECK (name ~ '^[a-z][a-z0-9-]{1,30}$'),
    engine                      text        NOT NULL
                                CHECK (engine IN ('postgresql', 'mysql', 'mariadb', 'mongodb', 'redis')),
    version                     text        NOT NULL CHECK (length(version) BETWEEN 1 AND 16),
    image                       text        NOT NULL CHECK (image ~ '@sha256:[0-9a-f]{64}$'),
    server_id                   uuid        NOT NULL REFERENCES servers (id) ON DELETE RESTRICT,
    storage_gb                  integer     NOT NULL CHECK (storage_gb IN (10, 20, 50, 100, 200)),
    app_password_sealed         bytea       NOT NULL,
    admin_password_sealed       bytea       NOT NULL,
    replication_password_sealed bytea,
    state                       text        NOT NULL DEFAULT 'creating'
                                CHECK (state IN ('creating', 'running', 'failed')),
    state_message               text        CHECK (octet_length(state_message) <= 512),
    used_bytes                  bigint,
    connections                 integer,
    measured_at                 timestamptz,
    auto_created                boolean     NOT NULL DEFAULT false,
    created_by                  uuid        REFERENCES users (id) ON DELETE SET NULL,
    created_at                  timestamptz NOT NULL DEFAULT now(),
    CHECK ((engine = 'postgresql') = (replication_password_sealed IS NOT NULL))
);
CREATE INDEX databases_server ON databases (server_id);

CREATE TABLE database_links (
    database_id    uuid PRIMARY KEY REFERENCES databases (id) ON DELETE CASCADE,
    environment_id uuid NOT NULL REFERENCES environments (id) ON DELETE CASCADE,
    variable       text NOT NULL CHECK (variable ~ '^[A-Z_][A-Z0-9_]{0,127}$'),
    UNIQUE (environment_id, variable)
);

CREATE TABLE database_replicas (
    database_id   uuid        NOT NULL REFERENCES databases (id) ON DELETE CASCADE,
    replica_index smallint    NOT NULL CHECK (replica_index BETWEEN 1 AND 3),
    state         text        NOT NULL DEFAULT 'creating'
                  CHECK (state IN ('creating', 'running', 'failed')),
    state_message text        CHECK (octet_length(state_message) <= 512),
    created_at    timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (database_id, replica_index)
);

CREATE TABLE database_ops (
    id              uuid        PRIMARY KEY,
    database_id     uuid        NOT NULL REFERENCES databases (id) ON DELETE CASCADE,
    kind            text        NOT NULL CHECK (kind IN ('rotate', 'restart')),
    -- Nouveau mot de passe du compte application (rotation, D7).
    password_sealed bytea,
    requested_by    uuid        REFERENCES users (id) ON DELETE SET NULL,
    requested_at    timestamptz NOT NULL DEFAULT now(),
    finished_at     timestamptz,
    outcome         text        CHECK (outcome IN ('done', 'failed')),
    message         text        CHECK (octet_length(message) <= 512),
    CHECK ((kind = 'rotate') = (password_sealed IS NOT NULL))
);
CREATE UNIQUE INDEX database_ops_one_pending ON database_ops (database_id) WHERE finished_at IS NULL;
-- Historique d'une base (lecture, suppression en cascade).
CREATE INDEX database_ops_database ON database_ops (database_id, requested_at);

CREATE TABLE database_removals (
    database_id  uuid        NOT NULL,
    server_id    uuid        NOT NULL REFERENCES servers (id) ON DELETE CASCADE,
    requested_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (database_id, server_id)
);

ALTER TABLE project_variables
    ADD COLUMN database_id uuid REFERENCES databases (id) ON DELETE CASCADE;
ALTER TABLE project_variables
    ADD CONSTRAINT project_variables_managed_secret CHECK (database_id IS NULL OR secret);
-- Variables gerees d'une base (suppression en cascade, rotation).
CREATE INDEX project_variables_database_idx ON project_variables (database_id)
    WHERE database_id IS NOT NULL;
