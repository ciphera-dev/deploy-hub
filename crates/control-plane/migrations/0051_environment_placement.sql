-- Placement des environnements (v0.2, tranche 2). Migration additive :
-- colonnes et tables nouvelles, rattrapage depuis les donnees existantes ;
-- aucune ligne ni colonne retiree.

-- 1. environments : serveur, branche, deplacement en cours, auteur.
-- `server_id` reste nullable : une base sans serveur enregistre ne doit pas
-- faire echouer la migration ; une ligne restee NULL recoit le serveur
-- local au premier besoin (domaine `environments`).
ALTER TABLE environments
    ADD COLUMN server_id       uuid
        CONSTRAINT environments_server_fk REFERENCES servers (id) ON DELETE RESTRICT,
    -- Meme regle que `shared::validate::branch`, qui reste la validation de
    -- reference : ASCII `[A-Za-z0-9._/-]`, 255 caracteres au plus, ni option
    -- (`-`), ni `/` ou `.` en tete, ni `/` ou `.` en fin, ni `..`, `//`,
    -- `/.`, `.lock` en fin ou `.lock/`.
    ADD COLUMN branch          text CONSTRAINT environments_branch_format
        CHECK (branch IS NULL OR (branch ~ '^[A-Za-z0-9_][A-Za-z0-9._/-]{0,254}$'
               AND branch !~ '(\.\.|//|/\.|\.lock/|[/.]$|\.lock$)')),
    -- Deplacement en cours : serveur quitte et debut de la procedure.
    ADD COLUMN moving_from     uuid
        CONSTRAINT environments_moving_from_fk REFERENCES servers (id) ON DELETE RESTRICT,
    ADD COLUMN move_started_at timestamptz,
    ADD COLUMN created_by      uuid
        CONSTRAINT environments_created_by_fk REFERENCES users (id) ON DELETE SET NULL,
    ADD CONSTRAINT environments_move_pair
        CHECK ((moving_from IS NULL) = (move_started_at IS NULL)),
    -- Un deplacement part d'un autre serveur que celui de l'environnement,
    -- qui doit donc etre connu.
    ADD CONSTRAINT environments_move_other
        CHECK (moving_from IS NULL OR (server_id IS NOT NULL AND moving_from <> server_id));

-- Production : branche lue dans git_sources ; jamais renseignee ici.
ALTER TABLE environments ADD CONSTRAINT environments_production_branch
    CHECK (name <> 'production' OR branch IS NULL);
-- Une branche par environnement dans un projet.
CREATE UNIQUE INDEX environments_branch_per_project
    ON environments (project_id, branch) WHERE branch IS NOT NULL;
CREATE INDEX environments_server ON environments (server_id);
CREATE INDEX environments_moving_from ON environments (moving_from) WHERE moving_from IS NOT NULL;

-- Rattrapage : serveur du dernier deploiement place sur un serveur non
-- revoque (a date egale, le plus grand numero), sinon le serveur local.
-- Un serveur revoque ne recoit jamais d'environnement : il ne deploie plus
-- et ne peut plus etre vide. Un serveur en drainage garde les siens (D2).
-- Ne touche que les lignes encore sans serveur : rejouer cette instruction
-- ne change rien.
UPDATE environments e SET server_id = COALESCE(
    (SELECT d.server_id FROM deployments d JOIN servers s ON s.id = d.server_id
      WHERE d.environment_id = e.id AND s.revoked_at IS NULL
      ORDER BY d.created_at DESC, d.number DESC LIMIT 1),
    (SELECT s.id FROM servers s WHERE s.kind = 'local' AND s.revoked_at IS NULL
      ORDER BY s.created_at LIMIT 1))
WHERE e.server_id IS NULL;

-- 2. servers : IP publiques visees par le DNS des domaines du serveur ;
-- une adresse d'hote, jamais un reseau.
ALTER TABLE servers
    ADD COLUMN public_ipv4 inet CONSTRAINT servers_public_ipv4_host
        CHECK (public_ipv4 IS NULL OR (family(public_ipv4) = 4 AND masklen(public_ipv4) = 32)),
    ADD COLUMN public_ipv6 inet CONSTRAINT servers_public_ipv6_host
        CHECK (public_ipv6 IS NULL OR (family(public_ipv6) = 6 AND masklen(public_ipv6) = 128));

-- 3. Retraits d'environnement a confirmer par un agent (modele :
-- project_removals, 0035). Une ligne par environnement et par serveur ;
-- elle disparait a l'accuse de l'agent.
CREATE TABLE environment_removals (
    -- Sans cle etrangere : l'environnement peut deja etre supprime.
    environment_id uuid        NOT NULL,
    project_id     uuid        NOT NULL,
    server_id      uuid        NOT NULL
                   CONSTRAINT environment_removals_server_fk REFERENCES servers (id) ON DELETE CASCADE,
    -- Volumes de l'environnement supprimes aussi (choix de l'utilisateur).
    purge_volumes  boolean     NOT NULL,
    reason         text        NOT NULL CONSTRAINT environment_removals_reason
                   CHECK (reason IN ('deleted', 'moved')),
    requested_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (environment_id, server_id)
);
CREATE INDEX environment_removals_server ON environment_removals (server_id);

-- 4. Volumes restes sur un serveur apres le retrait d'un environnement :
-- deplacement termine sans purge (D6), ou agent v6/v7 qui ne sait retirer
-- que les deploiements (volumes jamais purges). La ligne survit a l'accuse
-- de l'agent (`environment_removals` disparait) et a la suppression de
-- l'environnement ; `purged_at` est note quand les volumes sont effaces.
CREATE TABLE environment_leftovers (
    -- Sans cle etrangere : l'environnement peut etre supprime, ses volumes
    -- restent sur le serveur.
    environment_id   uuid        NOT NULL,
    project_id       uuid        NOT NULL
                     CONSTRAINT environment_leftovers_project_fk
                     REFERENCES projects (id) ON DELETE CASCADE,
    -- Nom au moment du retrait (affichage apres suppression).
    environment_name text        NOT NULL CONSTRAINT environment_leftovers_name
                     CHECK (environment_name ~ '^[a-z0-9][a-z0-9-]{0,62}$'),
    server_id        uuid        NOT NULL
                     CONSTRAINT environment_leftovers_server_fk
                     REFERENCES servers (id) ON DELETE CASCADE,
    reason           text        NOT NULL CONSTRAINT environment_leftovers_reason
                     CHECK (reason IN ('deleted', 'moved')),
    left_at          timestamptz NOT NULL DEFAULT now(),
    purged_at        timestamptz,
    CONSTRAINT environment_leftovers_purged_after CHECK (purged_at IS NULL OR purged_at >= left_at),
    PRIMARY KEY (environment_id, server_id)
);
CREATE INDEX environment_leftovers_server ON environment_leftovers (server_id);
CREATE INDEX environment_leftovers_project ON environment_leftovers (project_id);
