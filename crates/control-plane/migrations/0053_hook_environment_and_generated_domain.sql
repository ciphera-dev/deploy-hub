-- Deploy hooks par environnement et domaine genere par environnement
-- (v0.2, tranche 2, suivis P07 et P11). Migration additive : colonnes,
-- index et contrainte nouveaux, rattrapage depuis les donnees existantes ;
-- aucune ligne ni colonne retiree.

-- 1. Cle (id, project_id) des environnements : cible des cles etrangeres
-- qui doivent rester dans le projet de la ligne qui les porte.
CREATE UNIQUE INDEX environments_id_project_key ON environments (id, project_id);

-- 2. deploy_hooks.environment_id : environnement deploye par le hook, fixe
-- a sa creation (jamais choisi par l'URL publique : le secret ne doit pas
-- servir a deployer un autre environnement). Toujours un environnement du
-- projet du hook ; le hook disparait avec son environnement, il n'est
-- jamais reporte sur la production. Les hooks existants visent la
-- production, comme avant. Colonne nullable : une base ou un projet
-- n'aurait pas de production ne fait pas echouer la migration (le code lit
-- alors la production, comme avant).
ALTER TABLE deploy_hooks ADD COLUMN environment_id uuid;
UPDATE deploy_hooks h SET environment_id = e.id
FROM environments e
WHERE e.project_id = h.project_id AND e.name = 'production' AND h.environment_id IS NULL;
ALTER TABLE deploy_hooks ADD CONSTRAINT deploy_hooks_environment_fk
    FOREIGN KEY (environment_id, project_id) REFERENCES environments (id, project_id)
    ON DELETE CASCADE;
CREATE INDEX deploy_hooks_environment_idx ON deploy_hooks (environment_id);

-- 3. environments.generated_domain : domaine genere active pour cet
-- environnement (avant : un reglage pour tout le projet). Chaque
-- environnement reprend le reglage de son projet ; `projects.generated_domain`
-- reste, recopie de celui de la production.
ALTER TABLE environments ADD COLUMN generated_domain boolean NOT NULL DEFAULT true;
UPDATE environments e SET generated_domain = p.generated_domain
FROM projects p
WHERE p.id = e.project_id;
