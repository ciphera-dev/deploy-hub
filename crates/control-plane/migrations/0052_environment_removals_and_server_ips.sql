-- Retraits d'environnement et IP publiques modifiees par un administrateur
-- (v0.2, tranche 2, tache 8). Migration additive : colonnes nouvelles,
-- aucune ligne ni colonne retiree.

-- 1. environment_removals : ce que l'ordre `RemoveEnvironment` doit porter,
-- fige quand le retrait est demande. Un environnement supprime n'a plus ni
-- ligne ni deploiements (cascade) : sans cette copie, ni la liste des
-- deploiements faits sur le serveur (deploiements enregistres sans
-- environnement par un agent v6/v7, precision P05) ni le nom de
-- l'environnement (volumes restes d'un agent v6/v7) ne survivraient a la
-- suppression.
ALTER TABLE environment_removals
    -- Deploiements de l'environnement faits sur ce serveur, pas encore
    -- nettoyes ; au plus `proto::MAX_REMOVE_DEPLOYMENTS` (un agent ignore un
    -- ordre plus long).
    ADD COLUMN deployments      uuid[] NOT NULL DEFAULT '{}'
        CONSTRAINT environment_removals_deployments_max
        CHECK (cardinality(deployments) <= 1024),
    -- Nom au moment de la demande (vide pour une ligne plus ancienne).
    ADD COLUMN environment_name text
        CONSTRAINT environment_removals_name
        CHECK (environment_name IS NULL OR environment_name ~ '^[a-z0-9][a-z0-9-]{0,62}$'),
    -- Ligne fusionnee avec une nouvelle demande depuis le dernier envoi :
    -- l'accuse suivant peut repondre a l'ordre d'avant (sans la purge ou
    -- sans les deploiements ajoutes). Il ne ferme pas la ligne, il fait
    -- renvoyer l'ordre fusionne (precision P08, revue m1).
    ADD COLUMN merged           boolean NOT NULL DEFAULT false;

-- 2. servers : IP publiques fixees par un administrateur. Une fois posee,
-- l'enrolement ne propose plus l'adresse vue sur le lien (precision P02 :
-- une IP effacee n'est jamais remise par un sondage d'enrolement rejoue).
ALTER TABLE servers ADD COLUMN public_ip_edited_at timestamptz;
