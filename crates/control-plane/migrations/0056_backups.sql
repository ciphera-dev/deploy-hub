-- Sauvegardes et restauration (v0.2, tranche 4). Migration additive :
-- tables nouvelles et colonne `databases.backups_enabled` (vraie par
-- defaut) ; aucune ligne ni colonne existante modifiee.
--
-- 1. backup_destinations : stockage S3 compatible d'un serveur (D2). Les
--    identifiants sont scelles (`SecretBox::seal_bound`, etiquettes
--    `backup_destinations|<id>|access_key|secret_key`) et jamais rendus par
--    l'API, qui ne montre que `access_key_hint`. Destinations versionnees
--    (D3) : changer l'endpoint, le bucket ou le fournisseur cree une nouvelle
--    ligne et retire l'ancienne (`retired_at`), que les elements deja
--    envoyes gardent. Une seule destination courante par serveur. Le CHECK
--    du bucket est plus large que `shared::backups::valid_bucket`, qui reste
--    la validation de reference.
-- 2. backup_keys : identite age de chaque serveur (D4), scellee
--    (`backup_keys|<id>|identity`) ; destinataire public en clair. Une seule
--    cle courante par serveur ; les cles retirees restent lisibles.
-- 3. backup_recovery_keys : cle de secours de l'instance, destinataire public
--    seulement (le secret n'est jamais stocke). Une seule courante.
-- 4. backup_schedules : planification par serveur (D7) ; sans ligne, les
--    valeurs par defaut s'appliquent.
-- 5. databases.backups_enabled et environment_backups : interrupteur par
--    cible (bases activees, environnements desactives par defaut).
-- 6. backup_sets et backup_items : jeux et elements. Un jeu planifie par
--    echeance et par serveur. L'identifiant d'envoi multipart est scelle
--    (`backup_items|<id>|upload_id`).
-- 7. restores : restaurations, une seule ouverte par cible.
--
-- Un seul travail en cours par serveur (element ou restauration) : controle
-- fait par le code sous le verrou consultatif du serveur, aucun index ne le
-- porte (deux tables).

CREATE TABLE backup_destinations (
    id                uuid        PRIMARY KEY,
    server_id         uuid        NOT NULL REFERENCES servers (id) ON DELETE RESTRICT,
    provider          text        NOT NULL CHECK (provider IN ('s3', 'supabase')),
    endpoint          text        NOT NULL CHECK (octet_length(endpoint) BETWEEN 8 AND 255),
    region            text        NOT NULL CHECK (region ~ '^[a-z0-9-]{1,32}$'),
    bucket            text        NOT NULL CHECK (bucket ~ '^[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]$'),
    prefix            text        NOT NULL DEFAULT '' CHECK (octet_length(prefix) <= 128),
    path_style        boolean     NOT NULL DEFAULT true,
    access_key_sealed bytea       NOT NULL,
    secret_key_sealed bytea       NOT NULL,
    access_key_hint   text        NOT NULL CHECK (octet_length(access_key_hint) <= 8),
    quota_gb          integer     CHECK (quota_gb BETWEEN 1 AND 1000000),
    verified_at       timestamptz,
    updated_by        uuid        REFERENCES users (id) ON DELETE SET NULL,
    updated_at        timestamptz NOT NULL DEFAULT now(),
    -- D3 : destinations versionnees.
    retired_at        timestamptz
);
CREATE UNIQUE INDEX backup_destinations_current ON backup_destinations (server_id)
    WHERE retired_at IS NULL;

CREATE TABLE backup_keys (
    id              uuid        PRIMARY KEY,
    server_id       uuid        NOT NULL REFERENCES servers (id) ON DELETE RESTRICT,
    recipient       text        NOT NULL CHECK (recipient ~ '^age1[02-9ac-hj-np-z]{58}$'),
    identity_sealed bytea       NOT NULL,
    created_at      timestamptz NOT NULL DEFAULT now(),
    retired_at      timestamptz
);
CREATE UNIQUE INDEX backup_keys_current ON backup_keys (server_id) WHERE retired_at IS NULL;

-- Cle de secours : destinataire public seulement.
CREATE TABLE backup_recovery_keys (
    id         uuid        PRIMARY KEY,
    recipient  text        NOT NULL CHECK (recipient ~ '^age1[02-9ac-hj-np-z]{58}$'),
    created_by uuid        REFERENCES users (id) ON DELETE SET NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    retired_at timestamptz
);
CREATE UNIQUE INDEX backup_recovery_keys_current ON backup_recovery_keys ((true))
    WHERE retired_at IS NULL;

CREATE TABLE backup_schedules (
    server_id       uuid        PRIMARY KEY REFERENCES servers (id) ON DELETE CASCADE,
    enabled         boolean     NOT NULL DEFAULT true,
    frequency       text        NOT NULL DEFAULT 'daily' CHECK (frequency IN ('6h', 'daily', 'weekly')),
    hour            smallint    NOT NULL DEFAULT 3 CHECK (hour BETWEEN 0 AND 23),
    timezone        text        NOT NULL DEFAULT 'UTC' CHECK (octet_length(timezone) BETWEEN 1 AND 64),
    retention_days  smallint    NOT NULL DEFAULT 7 CHECK (retention_days IN (7, 14, 30, 90)),
    next_run_at     timestamptz,
    failures_in_row smallint    NOT NULL DEFAULT 0 CHECK (failures_in_row >= 0),
    updated_by      uuid        REFERENCES users (id) ON DELETE SET NULL,
    updated_at      timestamptz NOT NULL DEFAULT now()
);

ALTER TABLE databases ADD COLUMN backups_enabled boolean NOT NULL DEFAULT true;

CREATE TABLE environment_backups (
    environment_id uuid    PRIMARY KEY REFERENCES environments (id) ON DELETE CASCADE,
    enabled        boolean NOT NULL DEFAULT false,
    quiesce        boolean NOT NULL DEFAULT false
);

CREATE TABLE backup_sets (
    id             uuid        PRIMARY KEY,
    server_id      uuid        NOT NULL REFERENCES servers (id) ON DELETE RESTRICT,
    kind           text        NOT NULL
                   CHECK (kind IN ('schedule', 'manual', 'snapshot', 'pre_restore', 'pre_delete')),
    retention_days smallint    NOT NULL CHECK (retention_days IN (7, 14, 30, 90)),
    -- Echeance planifiee (unicite des jeux planifies).
    due_at         timestamptz,
    requested_by   uuid        REFERENCES users (id) ON DELETE SET NULL,
    created_at     timestamptz NOT NULL DEFAULT now(),
    expires_at     timestamptz NOT NULL,
    deleted_at     timestamptz,
    -- Seul un jeu planifie a une echeance. La retention minimale de 30 jours
    -- des jeux de securite (D8) est appliquee par le code (B09).
    CHECK ((kind = 'schedule') = (due_at IS NOT NULL))
);
CREATE UNIQUE INDEX backup_sets_one_per_due ON backup_sets (server_id, due_at)
    WHERE kind = 'schedule';

CREATE TABLE backup_items (
    id               uuid        PRIMARY KEY,
    set_id           uuid        NOT NULL REFERENCES backup_sets (id) ON DELETE CASCADE,
    server_id        uuid        NOT NULL REFERENCES servers (id) ON DELETE RESTRICT,
    -- Bucket et cles ou se trouve l'objet (D3).
    destination_id   uuid        NOT NULL REFERENCES backup_destinations (id) ON DELETE RESTRICT,
    database_id      uuid        REFERENCES databases (id) ON DELETE SET NULL,
    environment_id   uuid        REFERENCES environments (id) ON DELETE SET NULL,
    source           text        NOT NULL CHECK (source IN ('database', 'environment')),
    source_name      text        NOT NULL CHECK (octet_length(source_name) <= 200),
    engine           text        CHECK (engine IN ('postgresql', 'mysql', 'mariadb', 'mongodb', 'redis')),
    engine_version   text        CHECK (length(engine_version) <= 16),
    key_id           uuid        NOT NULL REFERENCES backup_keys (id) ON DELETE RESTRICT,
    recovery_key_id  uuid        REFERENCES backup_recovery_keys (id) ON DELETE RESTRICT,
    state            text        NOT NULL DEFAULT 'queued'
                     CHECK (state IN ('queued', 'running', 'ok', 'failed')),
    message          text        CHECK (octet_length(message) <= 512),
    object_key       text        CHECK (octet_length(object_key) <= 512),
    -- Identifiant d'envoi multipart, scelle (jamais journalise).
    upload_id_sealed bytea,
    size_bytes       bigint      CHECK (size_bytes >= 0),
    sha256           bytea       CHECK (octet_length(sha256) = 32),
    -- Releve par HEAD a la finalisation ; If-Match de la passe 2 (D9).
    etag             text        CHECK (octet_length(etag) <= 128),
    bytes_done       bigint      NOT NULL DEFAULT 0 CHECK (bytes_done >= 0),
    agent_session    uuid,
    started_at       timestamptz,
    last_progress_at timestamptz,
    finished_at      timestamptz,
    deleted_at       timestamptz,
    CHECK ((source = 'database') = (engine IS NOT NULL)),
    CHECK (state <> 'ok' OR (size_bytes IS NOT NULL AND sha256 IS NOT NULL))
);
CREATE INDEX backup_items_set ON backup_items (set_id);
CREATE INDEX backup_items_database ON backup_items (database_id);
CREATE INDEX backup_items_environment ON backup_items (environment_id);
-- Cles etrangeres sans autre index (retrait, purge, suppression) et
-- travail en cours d'un serveur.
CREATE INDEX backup_items_destination ON backup_items (destination_id);
CREATE INDEX backup_items_key ON backup_items (key_id);
CREATE INDEX backup_items_running ON backup_items (server_id) WHERE state = 'running';

CREATE TABLE restores (
    id                    uuid        PRIMARY KEY,
    item_id               uuid        NOT NULL REFERENCES backup_items (id) ON DELETE RESTRICT,
    server_id             uuid        NOT NULL REFERENCES servers (id) ON DELETE RESTRICT,
    target_database_id    uuid        REFERENCES databases (id) ON DELETE CASCADE,
    target_environment_id uuid        REFERENCES environments (id) ON DELETE CASCADE,
    safety_set_id         uuid        REFERENCES backup_sets (id) ON DELETE SET NULL,
    state                 text        NOT NULL DEFAULT 'queued'
                          CHECK (state IN ('queued', 'safety', 'verifying', 'restoring', 'ok', 'failed')),
    message               text        CHECK (octet_length(message) <= 512),
    bytes_done            bigint      NOT NULL DEFAULT 0 CHECK (bytes_done >= 0),
    agent_session         uuid,
    requested_by          uuid        REFERENCES users (id) ON DELETE SET NULL,
    requested_at          timestamptz NOT NULL DEFAULT now(),
    started_at            timestamptz,
    last_progress_at      timestamptz,
    finished_at           timestamptz,
    CHECK ((target_database_id IS NULL) <> (target_environment_id IS NULL))
);
CREATE INDEX restores_item ON restores (item_id);
CREATE UNIQUE INDEX restores_one_open_db ON restores (target_database_id)
    WHERE state NOT IN ('ok', 'failed');
CREATE UNIQUE INDEX restores_one_open_env ON restores (target_environment_id)
    WHERE state NOT IN ('ok', 'failed');
