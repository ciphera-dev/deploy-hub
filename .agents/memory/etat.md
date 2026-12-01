# État courant — mis à jour le 2026-12-01 (R67 intégré)

## Objectif global
Exécuter le plan v0.1 (docs/superpowers/plans/2026-11-21-ciphera-v0.1.md) par sous-agents (subagent-driven-development), commit + push par tâche

## Tâche en cours
Task R67 : Fenêtre « Modifier l'espace » et menu « Espaces » — statut : TERMINÉ (Revue sécurité spec ✅ qualité ✅ après un tour ; vitest 459/459 ; CI à confirmer)

## Tâche précédente
Task 35b : Domaine get.ciphera.ch, clé de production, tri CodeQL, SECURITY.md et CONTRIBUTING.md — statut : TERMINÉ (relectures propres ; CI à confirmer sur le dernier commit)

## Fait récemment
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
R68 (responsivité mobile et tablette, en cours sur audit/R68 ; à rebaser sur main après R67), puis, avec l'accord de l'utilisateur du 2026-12-01 : version 0.1.2, tag v0.1.2 et release (CI de main verte exigée ; approbation de l'environnement release par l'utilisateur)

## Action en cours au moment de l'arrêt (si applicable)
- Commande / modification : aucune
- Fichiers concernés : aucun
- Résultat connu : terminé

## Commandes pour reprendre
- Registre SDD (non versionné) : .superpowers/sdd/2026-11-21-ciphera-v0.1/progress.md ; sinon git log
- cargo test --workspace (PowerShell) ; npm --prefix web test

## Fichiers clés touchés dans cette tâche
- `crates/control-plane/src/http/workspace.rs`
- `crates/control-plane/src/avatar.rs`
- `crates/control-plane/migrations/0045_workspace_appearance.sql`
- `web/src/features/workspace/WorkspaceModal.tsx`
- `web/src/app/layout/AppShell.tsx`

## Questions ouvertes pour l'utilisateur
- Qui se connecte (admin seul, admin + utilisateurs) ? MFA obligatoire ?
- Le backend sert-il plusieurs clients (web + mobile + desktop) ?

## Points de vigilance
- Base vérifiée le 2026-11-23 — 0 point(s) bloquant(s) ouvert(s) (docs/security/fondations.md)
- connexion présente : Argon2id, cookies HttpOnly, rate limit (voir docs/security/exigences.md)
- Pages2.jsx (Paramètres) contient une section Licence (clé cph_live_, mode limité 1 serveur/2 membres, vérif Ciphera Cloud, lien cloud-billing.html) : à retirer de la copie et à ne pas porter — Ciphera 100 % open source

