# Revue de sécurité — v0.2, tranche 3 (bases de données managées)

- **Statut : terminée.** Ce document reprend les constats des revues par tâche (Q01 à Q17) et leur état, les suivis traités par le durcissement Q18a, puis la revue finale de la tranche avec les skills du kit (Q18c) et ses corrections.
- Date : 2027-01-01 (tâches Q18b et Q18c)
- Périmètre : `d1f5b29..f32c5ee` sur `main` (tâches Q01 à Q17, 56 commits, 157 fichiers), puis `f32c5ee..1e68833` (durcissement Q18a, 8 commits, 40 fichiers). Revue finale (Q18c) : `d1f5b29..e12403c` relu en entier avec les skills du kit, documentation de Q18b comprise ; corrections de S1 et S2 et de la documentation dans la branche `v02t3/Q18c`.
- Décision : `docs/adr/0006-bases-de-donnees-managees.md` ; modèle de menaces : `docs/security/threat-model.md` § 3.8 et R62 à R73 ; exploitation : `docs/operations/bases.md`.
- Base : chaque tâche a été relue par un relecteur indépendant, en 1 à 3 tours (mutations comprises pour plusieurs tâches), puis passée en CI (dont `agent-docker` pour `database_it.rs` et `deploy_it.rs` sur vrai Docker). Rapports et revues : `.superpowers/sdd/v0.2-t3/` (non versionné). Suivis ouverts : `.agents/memory/problemes.md`, sections « Suivis de v0.2 T3 … ».

## Méthode de la revue finale (Q18c)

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
| Q01 | M1 : tags exacts reconstruits par Docker Hub depuis l'épinglage | Corrigé (Q18a, digests rafraîchis, mêmes tags) |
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
| Q05 | M6 : MariaDB en `mysql_native_password` | Risque résiduel R72 |
| Q05 | M8 : droits du compte application non prouvés sur un vrai moteur ; Redis `-@dangerous` retire `INFO` | Risque résiduel R67 ; documenté (`bases.md`) |
| Q05 | Note : PostgreSQL garde `DAC_OVERRIDE` et `FOWNER`, garde « prête » sans contrôle d'initialisation complète | Suivi ouvert (`problemes.md`, Q05) |
| Q05 | Note : compte administration de Redis joignable par le réseau | Risque résiduel R65 |
| Q06 | I1 : D18 appliqué aussi au redéploiement d'un ancien ensemble sans base | Corrigé (build, plus déploiement d'un environnement lié seulement) |
| Q06 | I2 : restauration Compose qui rebranche un réseau de base délié ou supprimé | Corrigé (`database_networks` du déploiement, 404 ignoré, `reenforce`) |
| Q06 | Tour 3 : conteneur laissé en place quand le démarrage échoue après le branchement | Corrigé (`run` retire le conteneur) |
| Q06 | M6 : `links` et `extra_hosts` permis | Documenté (`compose.md`) |
| Q06 | Note : détachement de `reenforce` asynchrone ; câblage de `main.rs` sans test | Suivis ouverts (`problemes.md`, Q06) |
| Q07 | I1 : `ok: false` possible après une tentative d'issue inconnue | Corrigé (tentative persistée avant l'instruction) |
| Q07 | I2 : redépôt du fichier ACL de Redis jamais rattrapé | Corrigé (marque `secrets_stale`) |
| Q07 | I3 : aucune borne côté plan de contrôle pour une opération sans accusé | Corrigé (Q18a : renvoi à délai croissant, clôture à 24 h, « Relancer » ; envois sous verrou de l'opération) |
| Q07 | N1 : lecture en échec de `database_op_done` traitée comme jamais tentée | Corrigé (Q18a : issue inconnue, rien n'est rejoué) |
| Q07 | M1, M6 : fenêtre Redis avant `ACL LOAD` ; journal du moteur non relu après une rotation en échec | Suivis ouverts (`problemes.md`, Q07) |
| Q08 | I1 : slot de réplication orphelin ou perdu | Corrigé (entretien idempotent, invariant slot ↔ conteneur) |
| Q08 | I2 : attente des réplicas sous le verrou avant le rapport du primaire | Corrigé |
| Q08 | I3 : volume d'un réplica réutilisé avec un slot neuf | Corrigé (volume supprimé avant recréation) |
| Q08 | M4 : `samenet` laisse les applications liées tenter la réplication | Risque résiduel R66 |
| Q08 | M8 : `pg_hba.conf` réécrit en place | Risque résiduel R68 (non repris par Q18a : demande un test sous vrai Docker) |
| Q08 | Note : ensemble `synced` en mémoire ; volume des réplicas non mesuré | Suivis ouverts (`problemes.md`, Q08) |
| Q09 | I1 : `EnsureDatabase` tardif qui recrée une base supprimée | Corrigé (`FOR SHARE` à l'envoi, marque côté agent) |
| Q09 | I2 : état voulu avec l'ancien mot de passe pendant une rotation | Corrigé (ordre de `send_all`, renvoi après adoption) |
| Q09 | N1 : marque « retirée » après l'attente du verrou non prouvée par un test | Suivi ouvert (`problemes.md`, Q09) |
| Q10 | I1 : audits de `restart` et `update_image` écrits après la transaction | Corrigé (Q11) |
| Q10 | M1, M3, M4 : 500 après commit, code non documenté, tests de champ inconnu | Corrigés (Q11) |
| Q11 | M1 : audit « révélé » commité avant le descellement | Corrigé (Q12) |
| Q11 | M2 : audit d'échec du step-up sans la base visée | Corrigé (Q18a) |
| Q11 | M3 : révélation de l'ancien mot de passe pendant une rotation | Corrigé (Q16, « Afficher » grisé) |
| Q11 | M4, M5 : opération `INVALID_OP` sans audit de résultat ; bornes absentes d'OpenAPI | Corrigé (Q18a : `close_failed` avec `reason`, bornes OpenAPI) |
| Q11 | Note : corps JSON de la réponse des identifiants non effacé | Risque résiduel R73 |
| Q12 | M1 : suppression de projet concurrente d'un lien | Corrigé (Q13, verrou des environnements) |
| Q12 | M2 : mot de passe application seul non masqué dans les journaux | Corrigé (Q13) |
| Q12 | M3 : réécriture de variable sans effet non signalée | Corrigé (Q13, sans test de journal) |
| Q12 | Observation : lier une base libre donne l'URL sans step-up | Risque résiduel R63 |
| Q13 | M1, M2, M4, M5 : échéance depuis la création, dépassement de 30 s, message libre de l'agent, agent trop ancien non signalé aux déploiements en attente | Corrigé (Q18a : `creating_since`, reprise à `min(now + 30 s, échéance)`, liste fixe, `fail_outdated` règle l'attente) |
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
| R62 | D1, D13 (plan, tâche 18) | Identifiants de toutes les bases révélables par un rôle `Databases:Write` jusqu'à la tranche 6 |
| R63 | Revue Q12 | Lier une base libre donne l'URL sans step-up |
| R64 | § 3.8 | Nœud compromis : bases qu'il héberge |
| R65 | Revue Q05, D6 | Compte administration de Redis joignable par le réseau de la base |
| R66 | Revue Q08, M4 | Réplication ouverte au réseau de la base (`samenet`) |
| R67 | Revue Q05, M8 | Droits du compte application non prouvés ; Redis `-@dangerous` |
| R68 | Revue Q08, M8 | `pg_hba.conf` réécrit en place |
| R69 | D5 | Pas de quota dur sur le stockage |
| R70 | Q01 | Licences non OSI de MongoDB et Redis |
| R71 | § 3.8 (même nature que R29) | Rotation accusée par l'agent, non prouvée |
| R72 | Revue Q05, M6 | MariaDB en `mysql_native_password` |
| R73 | Q04, Q05, Q11 | Mots de passe en clair dans le conteneur et copies non effaçables |

## Revue finale avec les skills du kit

Mode conseil, lecture seule, au commit `e12403c` : aucun script des skills ni aucune commande réseau. Chaque constat a été confirmé par lecture du code. Bilan : 0 critique, 0 haute, 0 moyenne, 5 basses, 3 notes, et 4 écarts entre la documentation et le code (section suivante). Aucun constat ne touche l'autorisation, la révélation, les execs ni la suppression. Aucune consigne cachée trouvée dans les fichiers lus. Les suivis déjà inscrits et les risques R62 à R73 n'ont pas été repris : aucun n'a paru plus grave qu'indiqué.

### Constats

| Id | Gravité | Skill, catégorie | Constat | État |
|---|---|---|---|---|
| S1 | basse | sharp-edges, secrets-management ; CWE-538, CWE-212 | `DATABASE_URL` (variable gérée) pouvait être confirmée comme argument de build secret d'un projet Compose : l'URL, mot de passe compris, restait dans l'historique et les couches de l'image, après une rotation ou un délien, hors de l'audit de révélation. | **Corrigé (Q18c)** : `409 variable_managed_by_database` à la confirmation ; `resolve_build_vars` ne déchiffre jamais une variable gérée, même confirmée avant le lien. Tests `managed_variable_cannot_be_confirmed_as_build_arg`, `confirmation_made_before_the_link_sends_no_value_to_the_build`. |
| S2 | basse | sharp-edges ; CWE-706 | Une base `shop-r1` avait le même alias (`shop-r1.db.internal`) que le premier réplica de `shop` : un conteneur relié aux deux recevait deux adresses pour ce nom. | **Corrigé (Q18c)** : noms en `-r<chiffres>` refusés à la création (`valid_name`, panneau), nom automatique qui ne prend jamais cette forme ; contrôle sur le fil inchangé (Q03 I1). Tests `replica_alias_names_are_reserved`, `auto_name_never_takes_a_replica_alias` (unitaire et API), cas `main-r1` de `create_refusals_have_fixed_codes`. |
| S3 | basse | sharp-edges, owasp-top-10-web ; A04, CWE-212 | Supprimer un projet avec « Supprimer aussi les volumes » garde la base créée avec lui (D10), avec ses données et ses identifiants révélables ; la fenêtre ne le dit pas. | Suivi (`problemes.md`) ; décrit au § 3.8. |
| S4 | basse | sharp-edges ; CWE-1188 | `replace: true` au lien supprime définitivement la variable d'origine ; le délien ne la restaure pas, l'audit ne garde que `replaced: true`. | Suivi. |
| S5 | basse | api-security API4:2023 ; CWE-770 | Aucun plafond du nombre de bases par serveur ni limite de débit à la création ; chaque moteur peut prendre la moitié de la RAM du nœud. | Suivi (à côté de R69). |
| S6 | note | secure-code-review ; ASVS 1.4.3, CWE-272 | Le compte application PostgreSQL peut se connecter aux bases `postgres` et `template1` (`CONNECT` de `PUBLIC` non retiré). | Suivi ; § 3.8 et R67 corrigés (« sa seule base » était inexact). |
| S7 | note | owasp-top-10-web ; A04, CWE-200 | L'URL copiée, mot de passe compris, reste dans le presse-papiers sans limite ; l'effacement à 60 s ne vaut que pour l'écran. | Suivi. |
| S8 | note | api-security API6:2023, threat-modeling (D) | Une session volée peut délier, enchaîner rotations, redémarrages et mises à jour d'image sans step-up (choix de D7). | Écart assumé, décrit au § 3.8 (D). |

### Ce que chaque skill a vérifié

- **threat-modeling** : les contrôles S, T, R, I, D et E du § 3.8 se retrouvent dans le code (rapport pris du seul serveur de la base, image du catalogue à l'octet près, listes fixes de messages, borne de 24 h et relance atomique, réseau interne et chaîne `database_input`, politique Compose). Manquaient S1, S3 et S8, ajoutés.
- **api-security** : API1 et API5, chaque route passe par `Require<Databases, …>` avec sa ligne `MATRIX` ; lien et délien exigent aussi `Variables:Write` ; environnement cherché dans le projet donné. API2, API3, API8 : suppression `Admin` avec step-up et nom exact, refus de fond avant le step-up, `deny_unknown_fields`, corps de 4 Kio au plus, CSRF, vues sans secret, messages fixes. API4 (hors S5) : relance bornée (`429`), coût de `env-analysis` prélevé avant GitHub, 5 bases par projet. API7 et API10 : `env-analysis` ne lit jamais `.env` et ne garde qu'un mot de schéma.
- **secure-code-review** : SQL toujours paramétré (`AssertSqlSafe` sur des constantes seulement) ; noms validés avant toute instruction du moteur, mots de passe vérifiés à la réception ; execs à argv fixes, secrets sur stdin ; secrets scellés avec une étiquette liée à la base et au compte ; verrous dans un ordre constant. Rien d'exploitable hors S6.
- **sharp-edges** : quotas (R69, S5), Redis (R65, R67), `samenet` (R66) ; `replace: true` jamais implicite et globale de même nom sans effet (voir S4) ; « J'utilise ma propre base » devient un secret ordinaire. Autres pièges : S1, S2, S3.
- **differential-review** : révélation (descellement avant l'audit et le commit, preuve du step-up consommée dans la transaction, `no-store`) ; suppression (verrou de la base, réveil des déploiements en attente, retrait renvoyé jusqu'à l'accusé, pas d'`EnsureDatabase` tardif, révocation d'un serveur porteur refusée) ; execs (tentative persistée avant l'instruction) ; balayages de l'agent sans effet sur les bases.
- **secrets-management** : aucun mot de passe dans `tracing`, l'audit, les réponses (hors `credentials`) ni les `Debug` ; empreinte de spec sans les valeurs ; mots de passe des tests et des graines synthétiques ou assemblés ; MSW actifs en développement seulement. Écart relevé : S1.
- **owasp-top-10-web** : révélation hors du cache de react-query, clair dans l'état du composant, effacement à 60 s, au démontage et quand une opération attend ; réponse tardive ignorée après annulation ; `?open=` validé en UUID ; aucun `dangerouslySetInnerHTML`. Écart relevé : S7.

## Écarts doc/code

Relevés par la revue finale sur la documentation de Q18b, corrigés dans Q18c :

1. `docs/operations/bases.md` § 2 citait les variables « globales » parmi les cas de `409 variable_exists` : seules les variables de projet de l'environnement déclenchent ce refus.
2. `bases.md` § 4 présentait le délai de 3 min avant **Relancer** comme une règle générale : c'est une règle du panneau ; l'API accepte la relance 30 s après le dernier envoi, ou tout de suite si l'ordre n'est jamais parti.
3. `threat-model.md` § 3.8 (E) et R67 : « sa seule base » pour le compte application PostgreSQL, qui peut se connecter à `postgres` et `template1` (S6).
4. `threat-model.md` § 3.8 : rien sur S1, S3 ni S8 ; ajoutés.
5. Vu pendant Q18b : deux tests (`tests/databases.rs` et `domain/databases/readiness.rs`) envoyaient encore le texte libre « Processeur sans AVX », que l'agent ne produit plus (liste fixe `proto::database_messages` depuis Q18a). Adaptés : l'un passe une constante de la liste, l'autre vérifie qu'un texte libre devient « Cause inconnue. ».

## Reste à faire

- Confirmer en CI Linux : `database_it.rs` (cinq moteurs, rotations, réplicas) et `deploy_it.rs` (réseaux des bases) verts sur le dernier commit.
- Décider des suites de R66 (réplication limitée aux réplicas), R67 (test des droits du compte application) et R68 (écriture atomique de `pg_hba.conf`).
- Suite complète du plan (tâche 18, étape 5) et `security-kit verify` dans un worktree jetable.

## Non vérifié

- Aucune base sur un vrai nœud distant ; `database_it.rs` ne tourne qu'en CI (`agent-docker`), et sous Podman local pour une partie des moteurs (Q05).
- MongoDB sur un processeur sans AVX : non essayé.
- Clients réels des applications (MySQL 8.4 et `caching_sha2_password`, clients Redis qui appellent `INFO`) : documentés d'après les moteurs, non essayés.
- `cargo fuzz` des nouveaux messages : graines ajoutées (Q03), campagne non lancée.
