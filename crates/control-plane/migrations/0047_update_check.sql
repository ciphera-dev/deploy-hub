-- Verification des nouvelles versions (Parametres › General, interrupteur
-- « Vérifier les nouvelles versions »).
--
-- Activee par defaut, nouvelles installations comme instances existantes
-- (decision du 2026-12-04). `CIPHERA_UPDATE_CHECK=0` dans l'environnement du
-- service reste prioritaire : la verification est alors coupee quel que soit
-- ce reglage. Ce que la verification envoie : deux requetes GET
-- (`latest.json` et sa signature), sans aucune donnee de l'instance.

ALTER TABLE instance
    ADD COLUMN update_check boolean NOT NULL DEFAULT true;
