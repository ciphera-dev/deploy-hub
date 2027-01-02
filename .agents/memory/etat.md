# État courant — mis à jour le 2027-01-02 (tag v0.1.5 poussé, signature en attente d'approbation ; v0.2 tranche 4 en cours)

## Objectif global
Exécuter la v0.2 tranche par tranche (spec : docs/superpowers/specs/2026-11-21-ciphera-v0.2-design.md) par sous-agents (subagent-driven-development) ; tranche 1 : docs/superpowers/plans/2026-12-03-ciphera-v0.2-tranche-1-serveurs.md (17 tâches)

## Tâche en cours
v0.2 tranche 1 (serveurs distants) — statut : EN COURS (intégrées : T01 à T11, plus C1 Compose, U1 mise à jour depuis le panneau, R71 durcissement release ; C2 Compose ; v0.1.4 publiée le 2026-12-06 ; T07 intégrée ; Compose C6 build.args intégrée ; essai post-quantique PQ0 concluant ; PQ1 fournisseur TLS aws-lc-rs intégrée ; Compose C9 secrets générés intégrée ; T09 agent en mode nœud et join intégrée ; T10 install.sh --join intégrée ; T11 API des serveurs intégrée ; Compose C8 cause d'échec de build intégrée ; T12 assistant root du nœud, ordres signés et politique par serveur intégrée ; T13 actions serveur côté panneau intégrée ; T14 clés SSH intégrée ; T15 page Serveurs intégrée ; T16 gestion d'un serveur et clés SSH intégrée ; T17 durcissement et documentation intégrée — TRANCHE 1 TERMINÉE le 2026-12-09)

## Tâche précédente
Task 35b : Domaine get.ciphera.ch, clé de production, tri CodeQL, SECURITY.md et CONTRIBUTING.md — statut : TERMINÉ (relectures propres ; CI à confirmer sur le dernier commit)

## Fait récemment
- v0.2 T17 : durcissement et documentation, fin de la tranche 1 (2026-12-09)
- v0.2 T16 : gestion d'un serveur et clés SSH générées dans le navigateur (2026-12-09)
- v0.2 T15 : page Serveurs et ajout d'un serveur (2026-12-09)
- v0.2 T14 : clés SSH publiques et dépôt sur un serveur (2026-12-09)
- v0.2 T13 : actions serveur côté panneau (2026-12-09)
- v0.2 T12 : assistant root du nœud, ordres signés, politique par serveur (2026-12-08)
- Compose C8 : cause réelle d'un échec de build (2026-12-08)
- v0.2 T11 : API des serveurs (liste, détail, renommer, drainer, révoquer) (2026-12-08)
- v0.2 T10 : installation d'un nœud avec --join (2026-12-08)
- v0.2 T09 : agent en mode nœud et ciphera-agent join (2026-12-08)
- Compose C9 : secrets générés à partir des variables détectées (2026-12-08)
- PQ1 : fournisseur TLS commun aws-lc-rs, X25519MLKEM768 en tête (2026-12-08)
- Compose C6 : build.args (2026-12-08)
- v0.2 T07 : enrôlement d'un agent distant (2026-12-08)
- Version 0.1.4 publiée (2026-12-06)
- Compose C2 : analyse du fichier Compose avant le premier déploiement (2026-12-05)
- U1 : mise à jour de Ciphera depuis le panneau (2026-12-05)
- Version 0.1.3 publiée (2026-12-03)
- Landing en langage clair
- Task R68 : Responsivité mobile et tablette du panneau
- Task R67 : Fenêtre « Modifier l'espace » et menu « Espaces »
- Task R64 : Connecteur GitHub, état réel de l'installation
- Task R63 : Statut réel des projets et onglets de la liste
- Task R70 : Job install-display bloqué : spinner de l'installeur sous dash
- Task R65 : Page Monitoring fonctionnelle, métriques en direct
- Task R69 : CI de main remise au vert
- Task R62 : Détection des branches, fichiers Compose et service exposé
- Task R61 : Fichiers Compose réels acceptés sans recul de l'isolation
- Task R66 : En-tête conforme à la maquette et navigation mobile
- Task R60 : Audit de design de la landing
- Task bump011 : Version 0.1.1

## Prochaine étape exacte
Tranche 4 (sauvegardes et restauration) : plan écrit le 2027-01-02, docs/superpowers/plans/2027-01-02-ciphera-v0.2-tranche-4-sauvegardes.md (16 tâches B01–B16, choix D1–D18 dans decisions.md) ; EN COURS (intégrées : B01 catalogue partagé le 2027-01-02, B02 schéma et domaine (migration 0056) le 2027-01-02, B03 protocole v9 le 2027-01-02, B05 flux chiffré de l'agent le 2027-01-02) ; registre .superpowers/sdd/v0.2-t4/progress.md (non versionné), branche v02t4/plan poussée ; prochaine étape : revue du plan par un agent indépendant, puis exécution par sous-agents à partir de B01.

Tranche 2 (placement des environnements), plan docs/superpowers/plans/2026-12-09-ciphera-v0.2-tranche-2-placement.md (13 tâches, choix D1–D7 dans decisions.md) : P01 à P13 intégrées (P13 en P13a, P13b, P13c) — TRANCHE 2 TERMINÉE le 2026-12-11. Tranche 3 (bases managées) TERMINÉE le 2027-01-02 (intégrées : Q01 catalogue des moteurs le 2027-01-01, Q02 schéma et domaine (migration 0054) et Q03 protocole v8 le 2027-01-01, Q04 agent socle et PostgreSQL le 2027-01-01, Q05 MySQL/MariaDB/MongoDB/Redis, Q06 applications sur le réseau de la base, Q09 envoi aux agents, rotation et cycle de vie, Q10 droits et API des bases le 2027-01-01, Q11 identifiants avec step-up, rotation et replicas côté API le 2027-01-01, Q07 agent rotation et redémarrage le 2027-01-01, Q14 détection des bases attendues le 2027-01-01, Q12 lien à un environnement et variable gérée le 2027-01-01, Q08 réplicas PostgreSQL côté agent le 2027-01-01, Q16 page Bases de données du panneau le 2027-01-01, Q13 un déploiement attend sa base le 2027-01-01, Q15 création automatique des bases à la création du projet le 2027-01-01, Q17 assistant « Nouveau projet » et variables gérées dans le panneau le 2027-01-01, Q18a durcissement du code (renvoi des ordres, 24 h, relance) le 2027-01-01 , Q18b documentation le 2027-01-01, Q18c revue de sécurité finale et corrections S1/S2 le 2027-01-02 ; prochaine étape : release v0.1.5, puis tranches 4 à 10) : plan docs/superpowers/plans/2026-12-15-ciphera-v0.2-tranche-3-bases.md (18 tâches, choix D1–D18 dans decisions.md) ; registre .superpowers/sdd/v0.2-t3/progress.md (non versionné). Autres chantiers : Compose C3–C5, C7 ; PQ2–PQ7. Registre : .superpowers/sdd/v0.2-t2/progress.md (non versionné). Autres chantiers : Compose C3–C5, C7 ; PQ2–PQ7.

## Action en cours au moment de l'arrêt (si applicable)
- Commande / modification : aucune
- Fichiers concernés : aucun
- Résultat connu : terminé

## Commandes pour reprendre
- Registre SDD (non versionné) : .superpowers/sdd/2026-11-21-ciphera-v0.1/progress.md ; sinon git log
- cargo test --workspace (PowerShell) ; npm --prefix web test

## Fichiers clés touchés dans cette tâche
- `web/src/styles/responsive.css`
- `web/src/lib/responsive.ts`
- `web/e2e/responsive.spec.ts`
- `web/e2e/layout-audit.ts`
- `web/playwright.config.ts`

## Questions ouvertes pour l'utilisateur
- Qui se connecte (admin seul, admin + utilisateurs) ? MFA obligatoire ?
- Le backend sert-il plusieurs clients (web + mobile + desktop) ?

## Points de vigilance
- Base vérifiée le 2026-11-23 — 0 point(s) bloquant(s) ouvert(s) (docs/security/fondations.md)
- connexion présente : Argon2id, cookies HttpOnly, rate limit (voir docs/security/exigences.md)
- Pages2.jsx (Paramètres) contient une section Licence (clé cph_live_, mode limité 1 serveur/2 membres, vérif Ciphera Cloud, lien cloud-billing.html) : à retirer de la copie et à ne pas porter — Ciphera 100 % open source

