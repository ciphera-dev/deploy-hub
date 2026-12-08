-- Actions serveur (v0.2, tranche 1, tache 13). Migration additive : deux
-- colonnes, aucune ligne existante touchee.
--
-- version : version demandee par une mise a jour de l'agent
--   (`agent_update`), pour conclure l'action quand l'agent revient avec
--   cette version (l'assistant root peut repondre `failed` apres 30 min
--   alors que l'updater finit avec succes).
-- reported_by_server : issue rapportee par l'agent du serveur (sans preuve
--   que l'assistant root l'a produite), par opposition a une issue posee
--   par le panneau (ordre non transmis, sans reponse, certificat).

ALTER TABLE server_ops
    ADD COLUMN version text
        CHECK (version IS NULL OR version ~ '^v[0-9]{1,9}\.[0-9]{1,9}\.[0-9]{1,9}$'),
    ADD COLUMN reported_by_server boolean NOT NULL DEFAULT false;
