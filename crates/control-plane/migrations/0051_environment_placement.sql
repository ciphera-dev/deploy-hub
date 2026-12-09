-- Placement des environnements (v0.2, tranche 2). Migration additive :
-- colonnes nouvelles, une table nouvelle, rattrapage depuis les donnees
-- existantes ; aucune ligne ni colonne retiree.

-- 1. environments : serveur, branche, deplacement en cours, auteur.
-- `server_id` reste nullable : une base sans serveur enregistre ne doit pas
-- faire echouer la migration ; une ligne restee NULL recoit le serveur
-- local au premier besoin (domaine `environments`).
ALTER TABLE environments
    ADD COLUMN server_id       uuid REFERENCES servers (id) ON DELETE RESTRICT,
    -- Garde-fou seulement : la validation de reference reste
    -- `shared::validate::branch`.
    ADD COLUMN branch          text CHECK (branch IS NULL OR (length(branch) BETWEEN 1 AND 255
                                   AND branch !~ '[[:cntrl:][:space:]~^:?*\[\\]')),
    -- Deplacement en cours : serveur quitte et debut de la procedure.
    ADD COLUMN moving_from     uuid REFERENCES servers (id) ON DELETE RESTRICT,
    ADD COLUMN move_started_at timestamptz,
    ADD COLUMN created_by      uuid REFERENCES users (id) ON DELETE SET NULL,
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

-- Rattrapage : serveur (non revoque) du dernier deploiement place, sinon le
-- serveur local. Ne touche que les lignes encore sans serveur : rejouer
-- cette instruction ne change rien.
UPDATE environments e SET server_id = COALESCE(
    (SELECT d.server_id FROM deployments d JOIN servers s ON s.id = d.server_id
      WHERE d.environment_id = e.id AND s.revoked_at IS NULL
      ORDER BY d.created_at DESC, d.number DESC LIMIT 1),
    (SELECT s.id FROM servers s WHERE s.kind = 'local' AND s.revoked_at IS NULL
      ORDER BY s.created_at LIMIT 1))
WHERE e.server_id IS NULL;

-- 2. servers : IP publiques visees par le DNS des domaines du serveur.
ALTER TABLE servers
    ADD COLUMN public_ipv4 inet CHECK (public_ipv4 IS NULL OR family(public_ipv4) = 4),
    ADD COLUMN public_ipv6 inet CHECK (public_ipv6 IS NULL OR family(public_ipv6) = 6);

-- 3. Retraits d'environnement a confirmer par un agent (modele :
-- project_removals, 0035). Une ligne par environnement et par serveur ;
-- elle disparait a l'accuse de l'agent.
CREATE TABLE environment_removals (
    -- Sans cle etrangere : l'environnement peut deja etre supprime.
    environment_id uuid        NOT NULL,
    project_id     uuid        NOT NULL,
    server_id      uuid        NOT NULL REFERENCES servers (id) ON DELETE CASCADE,
    -- Volumes de l'environnement supprimes aussi (choix de l'utilisateur).
    purge_volumes  boolean     NOT NULL,
    reason         text        NOT NULL CHECK (reason IN ('deleted', 'moved')),
    requested_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (environment_id, server_id)
);
CREATE INDEX environment_removals_server ON environment_removals (server_id);
