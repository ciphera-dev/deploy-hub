-- Bases managees, durcissement (v0.2, tranche 3, tache 18). Migration
-- additive : colonnes nouvelles, aucune ligne ni colonne existante modifiee
-- hors du remplissage de `creating_since`.
--
-- 1. database_ops : suivi des envois d'une operation en attente (rotation,
--    redemarrage). `attempts` compte les envois partis a l'agent,
--    `last_sent_at` date le dernier, `next_attempt_at` l'echeance du
--    prochain renvoi (delai croissant 1, 2, 5, 10 puis 30 min). Une
--    operation sans accuse 24 h apres sa demande est close en echec par le
--    plan de controle.
-- 2. databases.creating_since : debut du dernier passage en `creating`
--    (creation, ou base recreee par l'agent). La borne d'attente d'un
--    deploiement part de cet instant, et non plus de la creation (revue Q13,
--    M1). Rempli avec `created_at` pour les bases qui se creent deja.

ALTER TABLE database_ops
    ADD COLUMN attempts        integer     NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    ADD COLUMN last_sent_at    timestamptz,
    ADD COLUMN next_attempt_at timestamptz;
-- Renvois dus (balayage periodique).
CREATE INDEX database_ops_pending_due ON database_ops (next_attempt_at)
    WHERE finished_at IS NULL;

ALTER TABLE databases
    ADD COLUMN creating_since timestamptz DEFAULT now();
UPDATE databases SET creating_since = created_at;
