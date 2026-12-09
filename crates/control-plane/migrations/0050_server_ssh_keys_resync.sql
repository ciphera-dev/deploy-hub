-- Cles SSH a resynchroniser (v0.2, tranche 1, tache 16 ; revue T14 I2).
-- Migration additive : une colonne nullable, aucune ligne existante touchee.
--
-- ssh_keys_resync_at : pose (heure de l'horloge, `clock_timestamp()`) sur
--   chaque serveur non revoque qui portait une cle SSH supprimee : la cle
--   reste dans son `authorized_keys` tant que la liste n'y est pas
--   redeposee. Efface par un depot (`server_ops.kind = 'ssh_keys'`) conclu
--   `done` et demande apres la suppression (`created_at` de l'action posterieur
--   ou egal au marqueur) ; un depot refuse, echoue ou sans reponse le laisse.

ALTER TABLE servers ADD COLUMN ssh_keys_resync_at timestamptz;
