# Revue de sécurité — v0.2, tranche 3 (bases de données managées)

- **Statut : squelette.** Ce document reprend les constats des revues par tâche (Q01 à Q17) et leur état. La revue de la tranche avec les skills du kit se fera après le durcissement Q18a ; ses constats seront ajoutés ici.
- Date : 2027-01-01 (tâche Q18b)
- Périmètre : `d1f5b29..f32c5ee` sur `main` (tâches Q01 à Q17, 56 commits, 157 fichiers). Q18a (durcissement du code) est en cours et n'est pas couverte ; les passages qui en dépendent sont marqués.
- Décision : `docs/adr/0006-bases-de-donnees-managees.md` ; modèle de menaces : `docs/security/threat-model.md` § 3.8 et R30 à R41 ; exploitation : `docs/operations/bases.md`.
- Base : chaque tâche a été relue par un relecteur indépendant, en 1 à 3 tours (mutations comprises pour plusieurs tâches), puis passée en CI (dont `agent-docker` pour `database_it.rs` et `deploy_it.rs` sur vrai Docker). Rapports et revues : `.superpowers/sdd/v0.2-t3/` (non versionné). Suivis ouverts : `.agents/memory/problemes.md`, sections « Suivis de v0.2 T3 … ».

## Méthode prévue pour la revue finale (après Q18a)

Skills du kit du projet (`.claude/skills/`), en mode conseil, sans lancer leurs scripts ni aucune commande réseau :

- `threat-modeling` : relecture du § 3.8 contre le code final (Q18a comprise) ;
- `api-security` : OWASP API Top 10 sur les routes `/api/databases…`, `POST /api/projects` (`databases[]`), `GET …/env-analysis`, et la route de relance de Q18a ;
- `secure-code-review` : ASVS 4.0.3 et CWE Top 25 sur `domain/databases/`, `http/databases.rs`, `agent/src/database/` ;
- `sharp-edges` : défauts et réglages dangereux (D5 sans quota, Redis, `samenet`, `replace: true`, « J'utilise ma propre base ») ;
- `differential-review` : diff de la tranche, stratégie « chirurgicale » (chemins d'autorisation, de secrets, d'exec et de suppression) ;
- `secrets-management` : mots de passe dans le code, les journaux, l'audit, les réponses et les graines de fuzz ;
- `owasp-top-10-web` : panneau (révélation, cache, copie, ancre `?open=`).

## Ce que les revues par tâche ont vérifié

| Sujet | Où | Conclusion des revues |
|---|---|---|
| Autorisation (API1, API5) | `authz/matrix.rs` (colonne `db`), `http/databases.rs` (`Require<Databases, …>`), `tests/authz_matrix.rs`, `tests/databases_api.rs` | Conforme à D1 ; chaque route a sa ligne `MATRIX` ; lien à double droit testé par rôle (`link_forbidden` pour ops) ; suppression `Admin` + step-up + nom exact, refus de fond avant le step-up sans consommer d'essai. |
| Révélation (D13) | `reveal`, `store::open_app_password` | Step-up, compte application seul, descellement avant l'audit et le commit (Q12), `no-store`, `Debug` masqués. |
| Mots de passe dans les journaux | `no_password_in_logs` (plan de contrôle), `agent_logs_never_contain_a_password` (agent), `views_never_contain_a_password`, `database_it.rs` (`inspect`, `/proc/1/cmdline`, `/proc/1/environ`, journaux du moteur) | Aucun mot de passe, vérificateur, empreinte ni instruction dans les captures `trace` ni dans les réponses et audits. |
| Execs et argv | `engines.rs`, tests `exec_argv_never_use_a_shell`, `no_password_in_any_exec_argv_or_env`, `rotation_password_never_in_argv_or_env` | Argv fixes sans shell, secrets sur stdin ou en fichiers déposés. |
| Réseau (D9) | `docker.rs` (`extra_networks`), `deploy/compose.rs` (`join_databases`), `runner.rs` (`enforce_link`), `egress.rs`, `deploy_it.rs` | Seul l'environnement lié joint la base ; détachement au délien sans redéploiement ; pont fermé vers l'hôte ; témoin positif et négatif en CI réelle. |
| Balayages de l'agent (point de revue 1) | `deploy.rs` (`sweep_orphans`, `sweep_networks`, `remove_project`, `remove_environment`, `sweep`) | Aucun ne touche au conteneur, au volume ni au réseau d'une base (5 tests). |
| Rotation interrompue (point de revue 2) | `runner.rs` (`op`, tentative persistée), `ops.rs` (`on_op_result`, `send_all`) | Même `op_id` rejoué, adoption à l'accusé seulement, issue inconnue jamais accusée ; borne de 24 h côté plan de contrôle laissée à Q18a. |
| Premier déploiement (point de revue 3) | `readiness.rs`, `first_deploy_waits_for_the_auto_created_database` | Attente d'une base `creating`, reprise immédiate, échec avec la raison après 10 min. |
| `DATABASE_URL` déjà déclarée (point de revue 5) | `link.rs`, `variables.rs`, environnements | Jamais écrasée sans `replace: true` ; globale de même nom sans effet ; variable gérée jamais copiée. |

## Constats des revues par tâche

Gravités des revues : **I** important, **M** mineur, **N** note. « Corrigé » = corrigé avant l'intégration de la tâche, ou par la tâche indiquée.

| Tâche | Constat | État |
|---|---|---|
| Q01 | I1 : noms de rôle `public` et `none` acceptés (PostgreSQL les refuse) | Corrigé (b472991, D17 complété) |
| Q01 | M1 : tags exacts reconstruits par Docker Hub depuis l'épinglage | <!-- Q18a --> Q18a (digests rafraîchis avant la release) <!-- /Q18a --> |
| Q01 | M2 : test `url_encodes_user_and_password` ne vérifie que le mot de passe | Suivi ouvert (`problemes.md`, Q01) |
| Q02 | M1, M2 : contrainte visée par un test de 0054 ; cas de `unique_name` non testés | Suivis ouverts (`problemes.md`, Q02) |
| Q02 | M4 : `MIN_AGENT_PROTO` non relié à `proto` | Corrigé (Q09, test d'égalité) |
| Q03 | I1 : noms réservés jugés sur le fil (une évolution de la liste aurait fait refuser des ordres) | Corrigé (`valid_name_shape`) |
| Q03 | I2 : ordre de base hors limites ignoré sans réponse (opération ou création sans fin) | Corrigé (Q04, refus à message fixe) |
| Q03 | I3 : au plus 8 liens par environnement, réseaux sans doublon, `validate()` avant envoi | Corrigé (Q09, Q12) |
| Q03 | I4 : rapport hors limites qui ferait fermer le lien en boucle | Corrigé (Q04, rapports bornés et validés avant l'envoi) |
| Q04 | I1 : `database_it` ne prouvait ni la fermeture de stdin, ni la mesure, ni l'environnement du processus | Corrigé |
| Q04 | M2 : un `ensure` tardif après `remove` pouvait recréer la base | Corrigé (Q09, marque « retirée » et ordre par verrou) |
| Q04 | M5 : un exec expiré continue dans le conteneur | Corrigé (Q07, redémarrage borné à 3 par heure) |
| Q04 | M6, M7 : faux Docker trop permissif ; bruit dans les journaux PostgreSQL | Suivis ouverts (`problemes.md`, Q04) |
| Q05 | I1 : MongoDB, restriction de `ciphera_admin` posée après `createUser` et non vérifiée | Corrigé (restriction d'abord, garde « prête » stricte) |
| Q05 | M1, M2, M3, M5, M7, M9, M10 : capacités, garde MySQL/MariaDB, télémétrie de `mongosh`, X Protocol, stdin vide | Corrigés |
| Q05 | M4 : `/data/configdb` partage le volume des données (MongoDB) | Accepté, suivi (`problemes.md`, Q05) |
| Q05 | M6 : MariaDB en `mysql_native_password` | Risque résiduel R40 |
| Q05 | M8 : droits du compte application non prouvés sur un vrai moteur ; Redis `-@dangerous` retire `INFO` | Risque résiduel R35 ; documenté (`bases.md`) |
| Q05 | Note : PostgreSQL garde `DAC_OVERRIDE` et `FOWNER`, garde « prête » sans contrôle d'initialisation complète | Suivi ouvert (`problemes.md`, Q05) |
| Q05 | Note : compte administration de Redis joignable par le réseau | Risque résiduel R33 |
| Q06 | I1 : D18 appliqué aussi au redéploiement d'un ancien ensemble sans base | Corrigé (build, plus déploiement d'un environnement lié seulement) |
| Q06 | I2 : restauration Compose qui rebranche un réseau de base délié ou supprimé | Corrigé (`database_networks` du déploiement, 404 ignoré, `reenforce`) |
| Q06 | Tour 3 : conteneur laissé en place quand le démarrage échoue après le branchement | Corrigé (`run` retire le conteneur) |
| Q06 | M6 : `links` et `extra_hosts` permis | Documenté (`compose.md`) |
| Q06 | Note : détachement de `reenforce` asynchrone ; câblage de `main.rs` sans test | Suivis ouverts (`problemes.md`, Q06) |
| Q07 | I1 : `ok: false` possible après une tentative d'issue inconnue | Corrigé (tentative persistée avant l'instruction) |
| Q07 | I2 : redépôt du fichier ACL de Redis jamais rattrapé | Corrigé (marque `secrets_stale`) |
| Q07 | I3 : aucune borne côté plan de contrôle pour une opération sans accusé | <!-- Q18a --> Q18a (renvoi à délai croissant, 24 h, « Relancer ») <!-- /Q18a --> |
| Q07 | N1 : lecture en échec de `database_op_done` traitée comme jamais tentée | <!-- Q18a --> Q18a <!-- /Q18a --> |
| Q07 | M1, M6 : fenêtre Redis avant `ACL LOAD` ; journal du moteur non relu après une rotation en échec | Suivis ouverts (`problemes.md`, Q07) |
| Q08 | I1 : slot de réplication orphelin ou perdu | Corrigé (entretien idempotent, invariant slot ↔ conteneur) |
| Q08 | I2 : attente des réplicas sous le verrou avant le rapport du primaire | Corrigé |
| Q08 | I3 : volume d'un réplica réutilisé avec un slot neuf | Corrigé (volume supprimé avant recréation) |
| Q08 | M4 : `samenet` laisse les applications liées tenter la réplication | Risque résiduel R34 |
| Q08 | M8 : `pg_hba.conf` réécrit en place | Risque résiduel R36 (non repris par Q18a : demande un test sous vrai Docker) |
| Q08 | Note : ensemble `synced` en mémoire ; volume des réplicas non mesuré | Suivis ouverts (`problemes.md`, Q08) |
| Q09 | I1 : `EnsureDatabase` tardif qui recrée une base supprimée | Corrigé (`FOR SHARE` à l'envoi, marque côté agent) |
| Q09 | I2 : état voulu avec l'ancien mot de passe pendant une rotation | Corrigé (ordre de `send_all`, renvoi après adoption) |
| Q09 | N1 : marque « retirée » après l'attente du verrou non prouvée par un test | Suivi ouvert (`problemes.md`, Q09) |
| Q10 | I1 : audits de `restart` et `update_image` écrits après la transaction | Corrigé (Q11) |
| Q10 | M1, M3, M4 : 500 après commit, code non documenté, tests de champ inconnu | Corrigés (Q11) |
| Q11 | M1 : audit « révélé » commité avant le descellement | Corrigé (Q12) |
| Q11 | M2 : audit d'échec du step-up sans la base visée | <!-- Q18a --> Q18a <!-- /Q18a --> |
| Q11 | M3 : révélation de l'ancien mot de passe pendant une rotation | Corrigé (Q16, « Afficher » grisé) |
| Q11 | M4, M5 : opération `INVALID_OP` sans audit de résultat ; bornes absentes d'OpenAPI | <!-- Q18a --> Q18a <!-- /Q18a --> |
| Q11 | Note : corps JSON de la réponse des identifiants non effacé | Risque résiduel R41 |
| Q12 | M1 : suppression de projet concurrente d'un lien | Corrigé (Q13, verrou des environnements) |
| Q12 | M2 : mot de passe application seul non masqué dans les journaux | Corrigé (Q13) |
| Q12 | M3 : réécriture de variable sans effet non signalée | Corrigé (Q13, sans test de journal) |
| Q12 | Observation : lier une base libre donne l'URL sans step-up | Risque résiduel R31 |
| Q13 | M1, M2, M4, M5 : échéance depuis la création, dépassement de 30 s, message libre de l'agent, agent trop ancien non signalé aux déploiements en attente | <!-- Q18a --> Q18a <!-- /Q18a --> |
| Q13 | M3 : horloges différentes (`now()` PostgreSQL et horloge de l'application) | Suivi ouvert, effet en test seulement |
| Q14 | I1, I2, M1 à M5, M7 : service de base au moteur inconnu, variable en double, schémas, chemins | Corrigés |
| Q14 | Notes : `mariadb://` dans un groupe `MYSQL_*`, image d'outil classée base, tests en parallèle | Suivis ouverts (`problemes.md`, Q14) |
| Q15 | M1 : garde `databases_forbidden` inatteignable avec la matrice actuelle | Gardée pour la tranche 6, suivi ouvert |
| Q15 | M2, M4, M5 : `name_taken` ambigu, documentation de `Project`, tests manquants | Suivis ouverts (`problemes.md`, Q15) |
| Q16 | M1 à M6 : révélation après annulation, effacement après rotation, crédits du logo, accessibilité, raisons de D15 | Corrigés (dont l'échec CI de l'effacement après rotation, 70e6b19) |
| Q16 | Note : contrastes repris de la maquette sous AA | Suivi ouvert (`problemes.md`, Q16) |
| Q17 | M1 à M7 : erreurs d'analyse, mode « existant », quota payé deux fois, accessibilité, `autocomplete`, test M14, « Déplacer » avant lecture des bases | Corrigés |

## Risques inscrits au modèle de menaces

| Risque | Origine | Résumé |
|---|---|---|
| R30 | D1, D13 (plan, tâche 18) | Identifiants de toutes les bases révélables par un rôle `Databases:Write` jusqu'à la tranche 6 |
| R31 | Revue Q12 | Lier une base libre donne l'URL sans step-up |
| R32 | § 3.8 | Nœud compromis : bases qu'il héberge |
| R33 | Revue Q05, D6 | Compte administration de Redis joignable par le réseau de la base |
| R34 | Revue Q08, M4 | Réplication ouverte au réseau de la base (`samenet`) |
| R35 | Revue Q05, M8 | Droits du compte application non prouvés ; Redis `-@dangerous` |
| R36 | Revue Q08, M8 | `pg_hba.conf` réécrit en place |
| R37 | D5 | Pas de quota dur sur le stockage |
| R38 | Q01 | Licences non OSI de MongoDB et Redis |
| R39 | § 3.8 (même nature que R29) | Rotation accusée par l'agent, non prouvée |
| R40 | Revue Q05, M6 | MariaDB en `mysql_native_password` |
| R41 | Q04, Q05, Q11 | Mots de passe en clair dans le conteneur et copies non effaçables |

## À faire à la revue finale

- Vérifier le code de Q18a contre les passages marqués `<!-- Q18a -->` (ADR 0006, `bases.md`, `threat-model.md`, `exigences.md`, `screens.md`, ce document) et retirer les marques.
- Passer les skills du kit (méthode ci-dessus) sur le diff complet de la tranche, Q18a comprise ; corriger chaque constat confirmé ou le noter dans `problemes.md` et ici.
- Confirmer en CI Linux : `database_it.rs` (cinq moteurs, rotations, réplicas) et `deploy_it.rs` (réseaux des bases) verts sur le dernier commit.
- Décider des suites de R34 (réplication limitée aux réplicas), R35 (test des droits du compte application) et R36 (écriture atomique de `pg_hba.conf`).
- Suite complète du plan (tâche 18, étape 5) et `security-kit verify` dans un worktree jetable.

## Non vérifié

- Aucune base sur un vrai nœud distant ; `database_it.rs` ne tourne qu'en CI (`agent-docker`), et sous Podman local pour une partie des moteurs (Q05).
- MongoDB sur un processeur sans AVX : non essayé.
- Clients réels des applications (MySQL 8.4 et `caching_sha2_password`, clients Redis qui appellent `INFO`) : documentés d'après les moteurs, non essayés.
- `cargo fuzz` des nouveaux messages : graines ajoutées (Q03), campagne non lancée.
