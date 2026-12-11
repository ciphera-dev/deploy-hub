# Revue de sécurité — v0.2, tranche 2 (placement des environnements)

- Date : 2026-12-11 (tâche P13c)
- Périmètre : `19ceeb5^..ab8b152` sur `main` (P01 à P13a, 63 commits, 172 fichiers), plus P13b (panneau) ; zoom sur `32b5115^..ab8b152` (P08 à P13a).
- Méthode : skills du kit du projet (`.claude/skills/`), en mode conseil, sans lancer leurs scripts ni aucune commande réseau : `threat-modeling` (STRIDE, § 3.7 et § 6 du modèle de menaces), `api-security` (OWASP API Top 10 sur les nouvelles routes), `secure-code-review` (ASVS 4.0.3, CWE Top 25), `sharp-edges` (réglages et défauts dangereux), `differential-review` (diff de la tranche, stratégie « chirurgicale » pour plus de 200 fichiers : chemins d'autorisation, de secrets, d'appels réseau et de suppression), `secrets-management` (secrets dans le code, les journaux, l'audit et les réponses).
- Base : chaque PR de la tranche a déjà été relue (1 à 3 tours, mutations comprises : `.superpowers/sdd/v0.2-t2/review-P*.md`). Cette revue cherche ce qu'une revue par tâche ne voit pas : les effets croisés entre tâches et les défauts par défaut.
- Résultat : **aucun constat critique ni important**. Six constats faibles ou informatifs, inscrits au modèle de menaces (R22 à R29). Aucun n'avait de correction petite et sûre sans décision au premier tour ; après les décisions du tour 2 (voir « Décisions »), F2 est corrigé (step-up sur le changement d'IP publique) et F1 réduit par un avertissement.

## Ce qui a été vérifié

| Sujet | Où | Conclusion |
|---|---|---|
| Autorisation des nouvelles routes (API1, API5) | `http/environments.rs` (`Require<Projects, …>`), `http/servers.rs` (`Require<Servers, …>`), `authz/matrix.rs`, `tests/authz_matrix.rs` | Conforme à D5 : lecture `Projects:Read`, création et branche `Projects:Write`, gestes `Projects:Admin` + step-up ; copie des secrets `Variables:Admin` contrôlée avant toute écriture ; chaque route a sa ligne dans la matrice testée. |
| Accès objet par objet (API1, BOLA) | `environments::requested`, `target`, `vars::environment`, `hooks::lookup` | Tout environnement est cherché par `(project_id, name)` ; un nom d'un autre projet donne 404. Hooks : clé étrangère composite `(environment_id, project_id)`. |
| Déploiement vers le bon serveur | `orchestrator::start_next`, `placed_server`, `server_refusal` | Jamais de repli sur un autre serveur ; variables résolues envoyées au seul serveur du déploiement. |
| Routes et certificats par serveur | `domains::route_table`, `acme.rs` | Un nœud ne reçoit que ses domaines ; certificats émis par le serveur de placement, jamais par un serveur révoqué. |
| Retrait d'un environnement | `environments::delete`, `queue_removal`, `removed` ; `agent/src/deploy.rs::remove_environment` | Accusé limité à la ligne du serveur qui répond ; agent : liste vérifiée, rien hors du projet et de l'environnement, volumes seulement sur purge. |
| Révocation | `agents::servers::revoke` | Refus `server_has_environments` contrôlé sous le verrou de la ligne du serveur (pas de course avec un déplacement). |
| Secrets (journaux, audit, réponses) | grep des `tracing::`, `eprintln!`, `die`/`warn` de l'installeur ajoutés par la tranche ; audits `environment.create`, `environment.delete` | Aucun secret journalisé ; audit de la copie : nombre seulement ; hooks supprimés : identifiant et nom, jamais l'empreinte ; chaîne de jonction jamais affichée ni en argument (sauf `--join` explicite). |
| Ressources (API4) | `move_status`, `resolve_bounded`, `MoveDnsLimits` | Bornes par requête et globales, cache, permis rendu au retour réel de `getaddrinfo`. |
| Défauts (sharp edges) | D3, D6, `CIPHERA_PROXY_PANEL_REDIRECT`, politique root, `--join` | Secrets non copiés et volumes gardés par défaut ; valeur de proxy inconnue refusée au démarrage. Défauts ouverts : politique root (R22, choix de l'utilisateur) et `--join <chaîne>` accepté (R15). |
| Fichier de jonction | `install/install.sh` (`read_join_file`, `join_file_dirs_root_only`), `install/tests/join.sh` | Revu au tour 2 de P13a ; deux cas ajoutés en P13c (chemin par un lien de dossier, chemin relatif). |

## Constats

| # | Gravité | Constat | Suite |
|---|---|---|---|
| F1 | Faible | **Globales par nom d'environnement** : `variables::global_rows` applique une globale aux environnements dont le nom est dans sa portée. Un développeur (`Projects:Write`) qui crée un environnement de ce nom lui fait recevoir ces globales, secrets compris, sans `Variables:Admin`, sur le serveur de son choix. Pas d'élévation stricte (il déploie déjà du code dans les environnements existants de la même portée), mais D3 ne couvre pas ce chemin. | Règle gardée, documentée (`environnements.md` § 1), R24. **Fait au tour 2** : « Nouvel environnement » annonce le nombre de globales qui ciblent le nom saisi, dont les secrets (`GET /api/projects/{id}/variables/globals?env=`, `Variables:Read`, compteurs seulement). |
| F2 | Faible | **IP publiques changées par ops sans step-up** : `PATCH /api/servers/{id}` (`Servers:Admin`, ops compris, lecture seule sur les projets) recrée le domaine généré des environnements du serveur avec la nouvelle IP et change la cible affichée pour leurs DNS. Une session ops volée peut diriger le domaine généré vers une adresse publique quelconque. Audité `server.public_ip`, adresses non publiques refusées, certificat reporté d'un jour. | R25. **Corrigé au tour 2** : step-up (mot de passe, plus le code du second facteur) sur le changement d'IP publique, refus de fond avant le mot de passe, échec audité `server.public_ip.failure` ; panneau par `useStepUp`. |
| F3 | Faible | **Accusé de retrait non prouvé** : `EnvironmentRemoved` vient du compte de l'agent ; un nœud compromis peut accuser une purge non faite, et le panneau marque les volumes comme purgés. | R29 (même famille que R18). |
| F4 | Faible | **Données restées sur un ancien serveur** : fin de déplacement sans purge (défaut), annulation, agent v6/v7, serveur révoqué (retraits abandonnés). Signalé dans le panneau. | R23, documenté. |
| F5 | Info | **Résolutions DNS de `GET …/move`** : un viewer fait résoudre des noms choisis par les développeurs ; arrêt du service retardé par un `getaddrinfo` en cours ; panne gardée 10 s. | R26 ; revue P13a tour 2, n2 et n3. |
| F6 | Info | **`--join <chaîne>` encore accepté** (avertissement) : expose la chaîne dans l'argv et le journal de `sudo` pour qui l'utilise. | R15 ; à retirer dans une version majeure. |

Au premier tour, aucun constat n'a été corrigé dans le code : F1 et F2 changeaient un comportement ou un contrat d'API et demandaient une décision. Décisions prises au tour 2 (ci-dessous) : F2 corrigé, F1 réduit par un avertissement. Les suivis simples de la tranche faits en P13c sont listés dans le rapport de tâche.

## Décisions (tour 2 de P13c)

- F1 : règle « globales par nom » gardée ; avertissement dans « Nouvel environnement » (compteurs, jamais de clé ni de valeur).
- F2 : step-up (mot de passe + second facteur) sur le changement d'IP publique d'un serveur : fait.
- R22 : la politique root reste ouverte par défaut (décision de l'utilisateur du 2026-12-08, maintenue) ; `--no-root-access-ops` reste une option.

## Non vérifié

- Aucun essai sur de vrais nœuds Linux (pare-feu, NAT, double pile) ; `join.sh` ne tourne qu'en CI (`install-docker`).
- La résolution sslip.io des noms d'environnement ou de projet entièrement numériques (suivi P04, m4) n'a pas été vérifiée.
- `cargo fuzz` n'a pas été lancé.
