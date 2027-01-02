# Journal (append-only)

Ne jamais réécrire ni supprimer une entrée : pour corriger, ajouter une nouvelle entrée.
Chaque entrée indique l'agent qui l'a écrite.

## 2026-11-21 12:37 — Session préproduction — claude-code — Étape 0 : Cadrage
- fait : cadrage — source ciphera-deploy-main, cible Projets/ciphera-deploy, mode complet, stack à recommander, mémoire partagée claude+codex
- résultat : périmètre limité à ciphera-deploy-main (les autres dossiers ciphera de Projets sont hors sujet)

## 2026-11-21 12:37 — Session préproduction — claude-code — Étape 1 : Inventaire
- fait : inventory + scan — 545 fichiers (uploads 271 = 53 %, assets 85, ui_kits 50, components 105)
- résultat : mode fresh, intention dashboard web + API, aucun framework, 36 pages (35 static, 1 wired), 92 doublons, 181 pasted, 1 référence cassée (Avatar.jsx)
- vigilance : avatars = personnages sous droits (GTA, Naruto, Suits, Solo Leveling…), 87 fichiers personal-data?, Lucide via CDN

## 2026-11-21 12:46 — Session préproduction — claude-code — Étape 2 : Sous-agents
- fait : 6 sous-agents (uploads, assets/scraps, code+components, docs-tooling, architecte+intent+stack, écrans+data-contract)
- résultat : intention dashboard + backend (confiance 0.95), React gardé et porté, ~45 écrans réutilisables, 14 écrans manquants, contrat ~90 endpoints, avatars sous droits, PII dans 13 captures + side.png + data.js

## 2026-11-21 12:48 — Session préproduction — claude-code — Étape 3 : Plan de nettoyage
- fait : plan.json fusionné, plan-check 0 erreur
- résultat : 223 gardés/déplacés, 322 supprimés (avatars, PII, uploads, cloud), 0 review

## 2026-11-21 12:51 — Session préproduction — design-to-dev — Étape 4 : Application — installation de la mémoire
- Objectif : rendre le projet reprenable par n'importe quel agent
- Fait : mémoire `.agents/memory/`, graphe `.agents/graph/`, hooks et fichiers d'instructions installés
- Commandes importantes lancées : scaffold_memory.py
- Problèmes : voir problemes.md
- Décisions : voir decisions.md

## 2026-11-21 12:51 — Session préproduction — claude-code — Étape 4 : Application
- fait : apply (234 copiés, 311 supprimés, 297 chemins réécrits), chemins dynamiques corrigés, sections Licence + Plan/factures retirées de Paramètres (Pages2.jsx), SSO sans mention de plan, Efferd → Ciphera (namespace CipheraDesignSystem, CIPHERA_PAGES/NAV, préfixe cph_), identité de l'auteur du template anonymisée (Alex Martin / AM)
- résultat : verify = 1 seul signalement, faux positif (+bg.img+ dans Avatar.jsx) ; galerie d'avatars sans images (supprimées volontairement) ; bundle vendor contient encore une copie compilée périmée des écrans (écrasée par Babel au chargement)

## 2026-11-21 12:51 — Session préproduction — claude-code — Étape 4 : 4b Traces d'IA
- fait : ai_traces clean (dry-run puis réel)
- résultat : 183 fichiers analysés, 0 trace retirable, 0 à vérifier

## 2026-11-21 12:55 — Session préproduction — claude-code — Étape 5 : Fichiers racine
- fait : README.md, .gitignore complété, .env.example (noms seuls), docs/design/screens.md (contrat ~45 écrans + 14 manquants), docs/architecture/stack.md, ADR 0001 structure / 0002 terminal / 0003 installation curl, docs/research/analyse-paas (copie), README DS + oxlint + skill ciphera-design aux nouveaux chemins
- résultat : LICENSE non créé — choix de licence à demander

## 2026-11-21 12:57 — Session préproduction — claude-code — Étape 6 : Fondations et sécurité
- fait : foundations (9 ✅, 15 ⚠️, 0 ❌), scan (4 candidats + 2 à valider au déploiement), requirements dashboard+backend, baseline.md trié, exigences Ciphera ajoutées
- résultat : aucun ❌ ; ⚠️ = bundle maquette, manifestes C2PA dans les SVG de marque (sans danger), commandes curl|sh voulues ; 38 dépendances non vérifiées en ligne

## 2026-11-21 12:59 — Session préproduction — claude-code — Étape 6 : Fondations et sécurité
- fait : fondations relancées après retrait C2PA (10 ✅, 12 ⚠️, 0 ❌), deps --online 0 faille, kit sécurité 9 skills installé, LICENSE AGPL-3.0, baseline.md + exigences.md
- résultat : base saine, aucun ❌ — tâches backend autorisées

## 2026-11-21 13:13 — Session préproduction — claude-code — Étape 7 : Plan superpowers
- fait : plan v0.1 en 35 tâches et 10 phases (Phase 0 fondations : aucun ❌), Review Focus en 5 points, feuille de route v0.2/v0.3
- résultat : docs/superpowers/plans/2026-11-21-ciphera-v0.1.md

## 2026-11-21 13:15 — Session préproduction — claude-code — Étape 8 : Audit Cloudflare
- fait : guidance security-audit sur stack.md, exigences.md et le plan
- résultat : 7 manques de conception confirmés, reportés avec leurs tests (Tasks 12, 19, 24, 25, 30, 31-32, 33) ; lignes génériques sans objet signalées

## 2026-11-21 13:19 — Session préproduction — claude-code — Étape 9 : Clôture
- fait : git init, .gitattributes, commit 71cb2ec, push vers le dépôt privé
- résultat : projet agent-ready, plan prêt, exécution par sous-agents

## 2026-11-21 13:30 — Session v0.1-sdd — claude-code (orchestrateur) — Task 1 : Workspace Cargo et CI
- fait : 8 crates (bins ciphera, ciphera-agent, ciphera-proxy, ciphera-cli), rust-toolchain, deny.toml, justfile, ci.yml (actions épinglées par SHA, actionlint vérifié par SHA-256) ; Task 0 vérifiée (foundations --strict exit 0)
- résultat : commits 8d3ee41, c65e009 ; relecture OK après 1 correction

## 2026-11-21 13:41 — Session v0.1-sdd — claude-code (orchestrateur) — Task 2 : Initialisation de web/
- fait : Vite + React 19 + TS, Tailwind v4 (@theme sur tokens), fontsource Geist (plus de Google Fonts), Vitest, MSW (dev seulement, worker hors dist + contrôle postbuild), Playwright config, components.json shadcn ; versions dans decisions.md
- résultat : commits 464e488, 4a9acca ; relecture OK après 1 correction

## 2026-11-21 13:55 — Session v0.1-sdd — claude-code (orchestrateur) — Task 3 : Composants core, forms, overlay en TSX
- fait : 12 composants portés en TSX (.jsx/.d.ts retirés), Menu, Toast, CopyButton, Avatar, index.ts ; primitives Radix (shadcn) restylées ; Icon via lucide-react (aucune requête) ; web/.oxlintrc.json dérivé + npm run lint
- résultat : commits 348acbd, f90b9e4, 2561350 ; relecture OK après 2 corrections

## 2026-11-21 14:03 — Session v0.1-sdd — claude-code (orchestrateur) — Task 4 : Composants data, navigation, cards en TSX
- fait : 20 composants portés (data, navigation, cards), Tile/Spark/Bar créés, DataTable loading (5 lignes skeleton) et empty ; Tabs natif avec tabindex mobile
- résultat : commits 19d32f1, 0f1a329 ; relecture OK après 1 correction

## 2026-11-21 14:12 — Session v0.1-sdd — claude-code (orchestrateur) — Task 5 : Contrat d'API et génération des clients
- fait : shared (ids Uuid, ApiError + IntoResponse derrière feature axum, sqlx derrière feature sqlx, Config CIPHERA_* avec Debug masqué), api-types (utoipa, /api/health), gen-openapi, openapi.json + schema.d.ts générés, client openapi-fetch à la racine de l'origine, justfile windows-shell, job CI gen-is-fresh. Phase 0 terminée.
- résultat : commits 8b6b9c3, 1e2d753 ; relecture approuvée

## 2026-11-21 14:31 — Session v0.1-sdd — claude-code (orchestrateur) — Task 6 : Plan de contrôle HTTPS, SPA embarquée, santé, en-têtes
- fait : axum + rustls (ring, TLS 1.2/1.3) sur 8443, redirection 301 vers HTTPS (Host validé), SPA rust-embed (503 sans interface), /api/* inconnu en 404 JSON, CSP/HSTS/nosniff/no-referrer partout, migration 0001 (instance, users, sessions, audit_events), harnais de test PG17 (CIPHERA_TEST_DATABASE_URL local, testcontainers en CI)
- résultat : commits 6da1105, 5ebdc4f ; relecture approuvée

## 2026-11-21 14:51 — Session v0.1-sdd — claude-code (orchestrateur) — Task 7 : ciphera init — PKI, secrets d'instance, jeton de setup
- fait : crate pki (CA P-256, certs serveur/agent, séries aléatoires, clés Zeroizing), SecretBox age 0.11 (0.12 écarté : RUSTSEC-2026-0387), ciphera init (fichiers 0600 atomiques sans écrasement, dossiers vérifiés, chown ciphera si root, URL de setup + empreinte SHA-256), AppState.secrets, arrêt SIGTERM
- résultat : commits fd98934, 5f71a3c, e644b95 ; relecture OK après 1 correction

## 2026-11-21 15:22 — Session v0.1-sdd — claude-code (orchestrateur) — Task 8 : install.sh signé, unités systemd, release de test
- fait : install.sh POSIX (minisign + SHA-256 avant toute installation, surcharges de test verrouillées par CIPHERA_INSTALL_TEST=1), unités systemd durcies (test automatique), digests postgres:17 / buildkit, Config DB par champs (CIPHERA_DB_* + fichier de mot de passe), package.sh, release.yml (musl x86_64/aarch64, artefacts seulement), tests e2e Podman systemd Debian/Ubuntu/Fedora 48/48 en local ; redirection HTTP du panneau sur 8080, le port 80 ira au proxy (Task 20)
- résultat : commit f4c6512 ; relecture approuvée

## 2026-11-21 15:37 — Session v0.1-sdd — claude-code (orchestrateur) — Task 9 : Shell de l'application et écrans d'erreur
- fait : routes TanStack (fichiers), AppSidebar/DashboardHeader/404 portés, NAV typée (v0.2/v0.3 désactivées « Bientôt » : Serveurs, Clés API, Domaines globaux en v0.2), écrans 500/hors ligne/session expirée/403, politique d'erreurs (requêtes plein écran, mutations en toast, 401 → /login?expired=1 sauf /api/auth/*, cache vidé), e2e Playwright
- résultat : commits ecc0bc3, 6384575 ; relecture OK après 1 correction

## 2026-11-21 16:01 — Session v0.1-sdd — claude-code (orchestrateur) — Task 11 : Assistant d'installation branché
- fait : GET /api/setup/status, POST /api/setup/checks, POST /api/setup/complete (SERIALIZABLE + INSERT WHERE NOT EXISTS, 410 au rejeu, jeton à temps constant, mort dès qu'un utilisateur existe, fichier supprimé), auth::password argon2id + auth::session (cookie __Host-), migration 0002_setup, audit setup.completed, écran /setup porté (Tailscale masqué)
- résultat : commit 9e328d0 ; relecture approuvée (Review Focus 5 tenu)

## 2026-11-21 16:38 — Session v0.1-sdd — claude-code (orchestrateur) — Task 12 : Connexion, sessions, CSRF, limitation de débit
- fait : POST /api/auth/login (lower(email), hachage leurre, 401 générique), sessions tournantes (cookie __Host-, 12 h / 30 j), CSRF lié à la session (exemptions exactes), limitation atomique 5/15 min par (IP, e-mail) + 50/IP, X-Forwarded-For seulement depuis loopback, /api/me, logout, audit, migration 0003_auth ; LoginFlow porté, shell branché sur /api/me
- résultat : commits 9ff9802, 941d02f ; relecture OK après 1 correction

## 2026-11-21 17:16 — Session v0.1-sdd — claude-code (orchestrateur) — Task 13 : TOTP, codes de secours, enrôlement
- fait : TOTP (totp-rs), 10 codes de secours argon2id, enrôlement forcé /2fa-setup, rotation de session après 2FA, verrou de session contre les validations concurrentes
- résultat : commit d101ce1 ; relecture OK après 1 correction ; commit fait par l'orchestrateur avec accord utilisateur (commit refusé au sous-agent)

## 2026-11-21 19:54 — Session v0.1-sdd — claude-code (orchestrateur) — Task 14 : Passkeys WebAuthn
- fait : webauthn-rs 0.6.2 : enregistrement, suppression avec ré-auth, assertion en 2FA et connexion sans mot de passe (UV requise), cérémonies côté serveur à usage unique, indisponible sur IP ; codes de secours au premier facteur passkey ; verrou par compte sur les facteurs ; exception RUSTSEC-2023-0071 validée par l'utilisateur
- résultat : commits 9c985a4, 0353875 ; relecture OK après 1 correction

## 2026-11-21 20:20 — Session v0.1-sdd — claude-code (orchestrateur) — Task 15 : Rôles fixes, autorisation, invitations
- fait : matrice par défaut de Team.jsx (authz), extracteur Require<R, L> (403 forbidden), invitations à usage unique 72 h (jeton haché), écran d'acceptation /invite/$token, inscription publique fermée par défaut
- résultat : commits cad4cb1, ff3ef0b, a41b1f0 ; relecture OK après 2 corrections

## 2026-11-21 21:01 — Session v0.1-sdd — claude-code (orchestrateur) — Task 16 : SMTP, mot de passe oublié, réinitialisation
- fait : lettre (rustls), réglages SMTP admin avec mot de passe scellé en écriture seule, mot de passe oublié sans énumération (traitement en tâche de fond, délai 60 s), lien 30 min à usage unique qui révoque toutes les sessions, lien admin et CLI ciphera admin reset-password, CIPHERA_PUBLIC_URL, e-mail d'invitation
- résultat : commits a5838f9, d8b7978 ; relecture OK après 1 correction

## 2026-11-21 21:59 — Session v0.1-sdd — claude-code (orchestrateur) — Task 17 : Profil
- fait : GET/PATCH /api/me (langue, fuseau via jiff, e-mail avec ré-auth), avatar ré-encodé PNG 256 avec limites de décodage, changement de mot de passe gardé contre les courses, sessions listées et révocables, préférences e-mail, écrans ProfilePage/ProfileSecurity/ProfileNotif portés ; fin de la phase 2
- résultat : commits 287a2c4, 40796b6 ; relecture OK après 1 correction

## 2026-11-21 22:44 — Session v0.1-sdd — claude-code (orchestrateur) — Task 18 : Protocole v1 et transport QUIC + mTLS
- fait : crates/proto (messages, codec postcard 4 Mo), lien QUIC mTLS plan de contrôle ↔ agent (CA de l'instance seule, empreinte en base, limites de flux et de connexions), registre des agents, enrôlement de l'agent local par ciphera init, purge de /etc/ciphera-agent
- résultat : commits f5d8bfd, 26dc48f ; relecture OK après 1 correction ; e2e d'installation à confirmer en CI

## 2026-11-22 00:16 — Session v0.1-sdd — claude-code (orchestrateur) — Task 19 : Agent : Docker, état local, métriques, conteneurs d'infrastructure
- fait : bollard (étiquettes de propriété), état SQLite, métriques en dernière valeur toutes les 30 s, ciphera-postgres par socket Unix sans TCP, buildkitd rootless sur ciphera-build avec bac à sable, réseaux de projet, attente de la base avec causes ; registre des agents dans AppState ; jobs CI agent-docker et install-docker
- résultat : commits 3b49e68, 004f7e7, 2e8358e ; relecture OK après 2 corrections ; BLOQUANT avant Task 24 : uid dédié pour buildkitd

## 2026-11-22 03:23 — Session v0.1-sdd — claude-code (orchestrateur) — Task 20 : Proxy : table de routes pilotée par l'agent
- fait : ciphera-proxy Pingora (rustls) sur 80/443, table de routes atomique (ArcSwap) appliquée par l'agent via socket Unix (activation systemd), redirection 301 vers :8443 pour les hôtes IP, 404 sobre, en-têtes et chemins validés, plafonds de connexions (global, par IP, attentes TLS à part), journaux sans jetons ; côté plan de contrôle : IPv6 /64 et espace de débit séparé pour mot de passe oublié ; fin de la phase 3
- résultat : commits d8c524a, 78ce6db, 4e35de3 ; relecture OK après 2 corrections

## 2026-11-22 04:49 — Session v0.1-sdd — claude-code (orchestrateur) — Task 21 : File de tâches PostgreSQL
- fait : File SKIP LOCKED (migration 0010), bail de 5 min + heartbeat, dédup par index unique partiel, travailleur à concurrence bornée lancé par serve (commit 4229a9a)
- résultat : Relecture OK sans correction ; 11/11 tests jobs ; suite complète à confirmer en CI. Report Task 25 : arrêter le handler si le bail est perdu

## 2026-11-22 05:18 — Session v0.1-sdd — claude-code (orchestrateur) — Task 22 : Projets, environnements, services
- fait : Migration 0011, API /api/projects (CRUD, authz Read/Write/Admin, validation stricte), écrans liste/détail/nouveau projet portés (commit 98e9d4d)
- résultat : Relecture OK sans correction ; 8/8 tests projects + 176 tests web. Éléments de maquette sans backend reportés (sélecteur de dépôt T23, auto-deploy/animation T25, variables T29, colonne Domaine T30/31)

## 2026-11-22 06:07 — Session v0.1-sdd — claude-code (orchestrateur) — Task 23 : GitHub App par instance et webhooks entrants
- fait : Flux manifest (state lié à la session, usage unique), clé et secret scellés en écriture seule, JWT RS256 par ring, jeton d'installation en mémoire, webhook HMAC + anti-rejeu 24 h + refus des push périmés, carte GitHub et sélecteur de dépôt portés (commits 9f8824c, 6fe4997)
- résultat : Relecture : 1 Important corrigé (rejeu après purge) ; 19 tests github, 266 Rust, 182 web. rsa en dev-dependency pour clés de test (exception élargie aux tests, à signaler)

## 2026-11-22 08:15 — Session v0.1-sdd — claude-code (orchestrateur) — Task 24a : buildkitd sous un compte système dédié (prérequis Task 24)
- fait : Compte système ciphera-build + plage de sous-uids/gids dédiée sans collision, buildkitd lancé sous cet uid avec SETUID/SETGID seulement, état dans /var/lib/ciphera-buildkit, agent dégradé sans buildkitd (commits c2c6654, e4fe2eb, 790c387)
- résultat : CI réelle : uid de buildkitd = ciphera-build (ni 1000 ni root), build OK, install-e2e OK sur 3 distributions. BLOQUANT levé

## 2026-11-22 10:41 — Session v0.1-sdd — claude-code (orchestrateur) — Task 24 : Pipeline de build (clone, Railpack, Dockerfile, Compose)
- fait : Build sans shell : ValidatedArg, git durci (askpass, https seul), compose_policy, railpack prepare dans un conteneur isolé (réseau ciphera-prepare, mise épinglé), buildctl -> Docker, nettoyage du répertoire ; railpack/buildctl/mise épinglés par SHA-256 dans install.sh (commits 787ec52, b44cd1a, 2d91a4a)
- résultat : CI réelle : builds des 3 fixtures et prepare isolé OK ; install-e2e OK sur 3 distributions. Reports : réseau compose et promotion d'image (T25), filtrage de sortie (T34), outils dans l'archive signée (T35)

## 2026-11-22 12:37 — Session v0.1-sdd — claude-code (orchestrateur) — Task 25a : Agent : déploiement sans interruption et annulation
- fait : Démarrage sur ciphera-p-<projet>, healthcheck 5×5 s, bascule ApplyRoutes puis drainage 10 s, échec sans toucher l'ancien, Compose sur le réseau du projet, annulation durable, issues persistées (state.db v3), balayage au démarrage par étiquettes, protocole v2 (commits 5261e02, 8f40b2d, 937c547)
- résultat : CI réelle : v2 en échec garde v1, v3 saine bascule et arrête v1 ; Compose forcé sur le réseau du projet ; mise épinglé prouvé

## 2026-11-22 14:05 — Session v0.1-sdd — claude-code (orchestrateur) — Task 25b : Plan de contrôle des déploiements
- fait : Migration 0013, orchestrateur (job Deploy) avec verrou par environnement, jeton GitHub au moment de l'envoi, annulation, rollback sans rebuild, rétention 5 + Cleanup, chien de garde 10 min (échec présumé), réconciliation depuis les issues de l'agent, API /api/deployments (commits 3ab597a, a640c89)
- résultat : Relecture : 1 Important corrigé ; 18 tests deployments, 262 au total ; CI verte

## 2026-11-22 14:28 — Session v0.1-sdd — claude-code (orchestrateur) — Task 25c : Écrans des déploiements
- fait : Liste globale, onglet Déploiements du projet (timeline 6 étapes), détail partageable /deployments/:id, Redéployer avec garde serveur et verrou au clic, annulation/rollback selon statut et rôle (commits 5cb2e86, 2016f5a, 0db2736)
- résultat : Relecture : 2 tours de corrections ; 219 tests web

## 2026-11-22 16:36 — Session v0.1-sdd — claude-code (orchestrateur) — Task 26 : Logs en direct (build et exécution)
- fait : WS /api/ws/logs (session + Origin exacte, Logs Read), StopLogs dans proto, compteur d'abonnés, tampon 1024 lignes par client, masquage des secrets (multi-lignes, cache 10 s invalidable), canal dédié aux logs, migration 0014 (10 000 dernières lignes), logs.txt 4 Mio, LogViewer porté depuis ProjectLogs.jsx avec reconnexion ; dépôt déplacé vers ciphera-dev/deploy-hub
- résultat : TERMINÉ (relecture : 1 tour de corrections ; 445+ tests cargo, 234 tests web)

## 2026-11-22 18:10 — Session v0.1-sdd — claude-code (orchestrateur) — Task 27 : Git du projet, deploy hooks, redémarrage
- fait : GET/PATCH /api/projects/:id/git (branche, répertoire racine, chemins surveillés, déclencheurs, auto_deploy), deploy hooks dh_ (haché, affiché une fois, 404 identique à temps constant, débit limité) via le chemin de redéploiement de la Task 25, chemins surveillés appliqués au webhook push, redémarrage (nouvelle variante proto), répertoire racine appliqué au build (BuildSpec.root_directory), ProjectGit.jsx porté, TokenCreatedModal ; CI : espace disque libéré sur les runners
- résultat : TERMINÉ (relecture : 1 tour de corrections ; 473 tests cargo, 239 tests web)

## 2026-11-22 19:30 — Session v0.1-sdd — claude-code (orchestrateur) — Task 28 : Aperçu et services du projet
- fait : GET /api/projects/:id/overview et /services, redémarrage et arrêt par service (variante proto StopContainers, DeploySpec.service_name), alias réseau <service>.internal, statut du projet (servi → en ligne), ProjectOverview.jsx porté (aperçu + services), terminal et réplicas désactivés (v0.2), sparklines vides jusqu'à la Task 31
- résultat : TERMINÉ (relecture propre ; 483 tests cargo, 247 tests web)

## 2026-11-22 21:34 — Session v0.1-sdd — claude-code (orchestrateur) — Task 29 : Variables du projet et globales (age, écriture seule)
- fait : Variables chiffrées (age, clé de l'instance), secrets jamais renvoyés, export sans secrets, priorité projet > global, bannière « non appliquées » (suppressions incluses, verrou de résolution), injection dans DeploySpec.env (Compose compris, valeurs jamais sur disque via CIPHERA_VAR_*), masquage des logs branché et fermé en cas d'erreur, ProjectVariables.jsx et GlobalVariables.jsx portés
- résultat : TERMINÉ (relecture : 2 tours de corrections ; 461+ tests cargo, 260 tests web)

## 2026-11-23 00:29 — Session v0.1-sdd — claude-code (orchestrateur) — Task 30 : ACME et domaines
- fait : Certificats ACME HTTP-01 émis et gardés chiffrés par le proxy (instant-acme, Pebble en CI), domaines par projet (hôte unique dans l'instance, panneau réservé, sslip.io/nip.io refusés), vérification DNS A/AAAA stricte, émission limitée (un job par domaine, pas de réémission d'un certificat valide, DNS revérifié, reprise 5 min → 24 h), redirection 308 et 80→443 hors défi ACME, internal_port requis, clés supprimées seulement avec le domaine, ProjectDomains.jsx porté ; profil de dev allégé (target 244 Gio → 5,5 Gio)
- résultat : TERMINÉ (relecture : 2 tours de corrections)

## 2026-11-23 02:11 — Session v0.1-sdd — claude-code (orchestrateur) — Task 31 : Domaine du panneau, métriques agrégées, Vue d'ensemble
- fait : Métriques de l'agent (CPU/RAM par conteneur, santé) brutes 24 h et agrégats horaires 30 j (MetricsRollup), sparklines du projet et barre latérale des logs alimentées, statut du projet tenant compte de la santé, Vue d'ensemble (OverviewV2 porté), domaine du panneau (owner, DNS + ACME, route panel servie seulement avec certificat, 8443 gardé jusqu'à confirmation depuis le domaine, échéance 24 h, webhook GitHub migré, Setup URL à mettre à jour à la main)
- résultat : TERMINÉ (relecture : 1 tour de corrections ; 563 tests cargo, 273 tests web)

## 2026-11-23 09:42 — Session v0.1-sdd — claude-code (orchestrateur) — Task 32 : Paramètres (sections v0.1)
- fait : Sections Général, Domaine du panneau (bascule, confirmation, retrait avec retour du webhook GitHub vers 8443), Déploiements, Sécurité de l'organisation (mfa_required à la prochaine connexion, liste d'IP autorisées avec garde-fou anti-blocage et commande clear-ip-allowlist, routes de webhooks et ACME exemptées), Notifications montée, export JSON sans secrets, suppression de l'organisation selon la décision utilisateur du 2026-11-23 (contenu effacé, propriétaire et configuration gardés, projets restants listés), flux de logs coupés à la révocation
- résultat : TERMINÉ (relecture : 1 petit tour ; 583 tests cargo, 280 tests web)

## 2026-11-23 11:28 — Session v0.1-sdd — claude-code (orchestrateur) — Task 33 : Mises à jour de Ciphera
- fait : Mises à jour signées (minisign + SHA-256, version strictement supérieure, --allow-downgrade root avec --restore-db vérifié), demande HMAC écrite par le panneau (owner + ré-auth), sauvegarde pg_dump vérifiée avec métadonnées, remplacement par renommage, retour arrière binaires + base, reprise au démarrage non bloquante, configuration root isolée (/etc/ciphera-updater), programmes lancés par chemin absolu sans environnement, outils tiers mis à jour depuis le manifeste signé, PROTO_VERSION 3 avec refus clair à la poignée de main
- résultat : TERMINÉ sous réserve de la CI (relecture : 3 tours de corrections ; update.sh 42/42 en local)

## 2026-11-23 13:15 — Session v0.1-sdd — claude-code (orchestrateur) — Task 34a : Matrice d'autorisation, fuzzing du codec, threat model
- fait : authz_matrix.rs (tous les endpoints x 5 rôles + sans session), cible cargo-fuzz decode + job CI fuzz-proto, docs/security/threat-model.md
- résultat : relecture propre ; aucune incohérence d'autorisation ; 6 M exécutions de fuzzing sans plantage

## 2026-11-23 14:49 — Session v0.1-sdd — claude-code (orchestrateur) — Task 34b : Parcours complet e2e en CI
- fait : web/e2e/golden-path.spec.ts + job CI e2e-golden-path (installation réelle, faux GitHub, Pebble) ; correction : repli de CIPHERA_PUBLIC_IP sur l'IP du certificat du panneau (jamais implémenté)
- résultat : CI verte, parcours complet setup → TOTP → GitHub → déploiement → HTTPS → rollback

## 2026-11-23 16:56 — Session v0.1-sdd — claude-code (orchestrateur) — Task 34c-1 : Filtrage réseau des builds et durcissement du proxy
- fait : table nftables inet ciphera_egress (builds et prepare sans accès aux métadonnées cloud, à l'hôte ni aux réseaux privés), délai total de lecture des en-têtes, éviction de la plus ancienne poignée TLS en attente, contrôle SNI/Host (421), vérification clé/SAN des certificats, contrôle du dossier d'état, prérequis nft vérifié par le updater
- résultat : relecture propre après 2 tours ; CI et Release (test) vertes ; résiduels notés dans problemes.md (DNS 53 ouvert, réponses certificat appariées par hôte)

## 2026-11-23 19:53 — Session v0.1-sdd — claude-code (orchestrateur) — Task 34c-2 : Durcissement du plan de contrôle, de l'agent et des mises à jour
- fait : chiffrement age lié à la ligne (migration), logs et métriques liés au serveur, limites de débit par catégorie avec éviction, resynchronisation d'état avec anti-rebond à front descendant, AppShell robuste, updater (corps borné, verrou 0600, restauration atomique), PROTO_VERSION 4, foundations 0 ❌
- résultat : relecture propre après 2 tours ; CI et Release (test) vertes ; résiduels R8 (secrets GitHub/TOTP/SMTP non liés), ordre des lignes rejouées, compteurs remis à zéro au redémarrage

## 2026-11-24 01:18 — Session v0.1-sdd — claude-code (orchestrateur) — Task N : E-mails de notification et sources Git hors GitHub en v0.2 (décisions utilisateur)
- fait : Relecture finale (4 zones) et une vague de corrections : cycle systemd au démarrage, renouvellement des certificats, updater piloté par l'archive avec registre des unités, santé réelle avant succès, réinstallation sûre, commandes admin, limites du panneau, rotation des logs, routes persistées, 2FA après rechargement ; e-mails de déploiement et de certificats (file de tâches, idempotence, 2 budgets de 10/h, récapitulatif) ; sources Git hors GitHub déplacées en v0.2 dans le spec
- résultat : relectures propres ; CI et Release (test) vertes jusqu'à 77fd3ca ; résiduels dans problemes.md

## 2026-11-24 03:26 — Session v0.1-sdd — claude-code (orchestrateur) — Task 35 : Préparation de la publication (signature de production, cosign, SLSA, site get.ciphera[.]dev)
- fait : release.yml signé et approuvé (environnements release et github-pages), script de clé scripts/release/new-signing-key.ps1, docs/operations/release.md et docs/security/release-signing.md ; relecture propre après 2 tours
- résultat : CI, CodeQL et Release (test) verts sur 38b4e2b ; mineurs reportés dans le registre SDD

## 2026-11-24 12:22 — Session v0.1-sdd — claude-code (orchestrateur) — Task 35b : Domaine get.ciphera.ch, clé de production, tri CodeQL, SECURITY.md et CONTRIBUTING.md
- fait : domaine passé à get.ciphera.ch ; clé publique de production poussée ; 62 alertes CodeQL fermées, #63 corrigée ; signalement privé activé ; SECURITY.md, CONTRIBUTING.md
- résultat : relectures propres ; CI à confirmer sur le dernier commit

## 2026-11-24 — Session remediation audit — claude-code (implementeur) — Task R1 : Protocole v6
- fait : PROTO_VERSION 6 ; RemoveProject, DeploymentRemoved, ProjectRemoved (variantes en dernier) ; champs de fin BuildSpec.project_id/environment_id, DeploySpec.environment_id/run_as/read_only_rootfs, RunningDeployment.runs_as_root ; visiteur strict (champ absent seulement a la frontiere exacte, coupe au milieu d'un champ ou octets en trop = erreur) ; plan de controle remplit les identifiants, journalise les accuses ; agent ignore RemoveProject
- resultat : cargo fmt, clippy, tests proto/agent verts ; tests control-plane (Docker) en CI

## 2026-11-24 14:48 — Session v0.1-sdd — claude-code (orchestrateur) — Task R1 : Remédiation audit — protocole v6
- fait : PROTO_VERSION 6 ; variantes et champs de fin pour les tâches suivantes ; charges tronquées refusées
- résultat : relecture propre après 1 tour ; CI à confirmer

## 2026-11-24 15:21 — Session v0.1-sdd — claude-code (orchestrateur) — Task R2 : Remédiation audit — cloisonnement des caches de build
- fait : espace de cache par environnement, frontends limités, configuration buildkitd
- résultat : relecture propre après 1 tour ; job agent-docker à confirmer

## 2026-11-24 — Session remediation audit — claude-code (implementeur) — Task R3 : buildkitd, builds en serie, clone borne
- fait : buildkitd 4096 processus / 50 % RAM / CPU-1 (ContainerSpec.memory, nano_cpus) ; gckeepstorage (10 % disque, 5-50 Gio) dans buildkitd.toml ; semaphore de builds (1 par noeud, build::BUILD_SLOTS) ; image chargee plafonnee a 10 Gio ; groupe de processus tue au delai ; clone plafonne a 2 Gio (clone::exec_capped) ; AppArmor inchange (repli documente, R13)
- resultat : fmt, clippy, tests agent verts sous Windows ; tests Linux (agent-docker : builds_are_serialized, build_timeout_kills_children, clone_over_cap_fails, limites dans docker_it) a confirmer en CI
## 2026-11-24 16:22 — Session v0.1-sdd — claude-code (orchestrateur) — Task R3 : Remédiation audit — ressources du build
- fait : limites buildkitd, builds en série, plafonds d'image et de clone, groupe de processus
- résultat : relecture propre après 1 tour ; agent-docker à confirmer

## 2026-11-24 16:43 — Session v0.1-sdd — claude-code (orchestrateur) — Task R9 : Remédiation audit — Compose : redémarrage et étiquettes réservées
- fait : portée du redémarrage par projet, étiquettes réservées posées par l'agent
- résultat : relecture propre ; agent-docker à confirmer

## 2026-11-24 17:06 — Session v0.1-sdd — claude-code (orchestrateur) — Task R8 : Remédiation audit — proxy : échéance d'en-têtes par requête, plafonds de connexions, unité bornée
- fait : rebasé sur 31b0ef3, intégré (5272ae5, 68e14da)
- résultat : relecture approuvée (6 mineurs, consignés) ; tests proxy locaux sous podman verts

## 2026-11-24 17:13 — Session v0.1-sdd — claude-code (orchestrateur) — Task R10 : Remédiation audit — limites des services Compose
- fait : rebasé sur 289aeca, intégré (cf7675a, b604c6b)
- résultat : relecture : 1 Important corrigé (tmpfs de taille nulle), relecture ciblée approuvée

## 2026-11-24 17:22 — Session v0.1-sdd — claude-code (orchestrateur) — Task R5 : Remédiation audit — gestion de l'équipe (API)
- fait : rebasé sur bc6d067, intégré (c0bc89e, f3c6219)
- résultat : relecture : 1 Important corrigé (invitations du membre retiré), lien de réinitialisation borné par can_manage ; relecture ciblée approuvée

## 2026-11-24 18:32 — Session v0.1-sdd — claude-code (orchestrateur) — Task R6 : Remédiation audit — écran Équipe
- fait : intégré (277155a)
- résultat : relecture approuvée (écart accepté : nombre de hooks annoncé après le retrait) ; vitest 297 verts

## 2026-11-24 18:58 — Session v0.1-sdd — claude-code (orchestrateur) — Task R45 : Remédiation audit — un état BuildKit par projet
- fait : rebasé sur a3cfdd2, intégré (b37298e, ffe8491), tests de l'agent verts après rebase
- résultat : relecture : 1 Important corrigé (outil d'installation sorti du binaire), relecture ciblée approuvée

## 2026-11-24 20:04 — Session v0.1-sdd — claude-code (orchestrateur) — Task fixci : CI rouge après R45 et R6
- fait : corrigé (a30be27, 714aa39) : socket de test trop long, shellcheck, clippy, test Linux, sélecteur e2e
- résultat : reproduit sous Podman ; relectures approuvées

## 2026-11-24 20:17 — Session v0.1-sdd — claude-code (orchestrateur) — Task R7 : Remédiation audit — ré-authentification avant un second facteur
- fait : rebasé sur 97c89dc, intégré (bace1a6, 8812dc0)
- résultat : relecture : 1 Important corrigé (session d'enrôlement périmée), relecture ciblée approuvée

## 2026-11-24 20:48 — Session v0.1-sdd — claude-code (orchestrateur) — Task R3b : Profil AppArmor appliqué au buildkitd
- fait : intégré (fc3f797, ffb435e, 68293ee)
- résultat : relectures : 1 Important corrigé (variante AppArmor 3), rebase vérifié ; preuve d'exécution en CI

## 2026-11-24 20:54 — Session v0.1-sdd — claude-code (orchestrateur) — Task R16 : Remédiation audit — secrets liés à leur ligne, contrôle d'age.key
- fait : rebasé sur 4269329, intégré, compilation vérifiée après rebase
- résultat : relecture : 1 Critique corrigé (clé lue par l'updater root), relecture ciblée approuvée

## 2026-11-24 21:06 — Session v0.1-sdd — claude-code (orchestrateur) — Task R20 : Remédiation audit — anti-rejeu des webhooks sur l'empreinte du corps
- fait : Empreinte du corps des push GitHub stockée 24 h 5 min, doublon refusé ; tests à corps unique ; correctif actionlint du job AppArmor
- résultat : relecture : 1 Important corrigé, relecture ciblée approuvée

## 2026-11-24 21:23 — Session v0.1-sdd — claude-code (orchestrateur) — Task R11 : Remédiation audit — domaine du panneau, DNS et bascule sûre
- fait : Verdicts DNS négatifs comptés en transaction, bascule du panneau résistante à l'annulation, recheck limité, cert_error effacé au recheck
- résultat : relecture : 1 Important corrigé, relecture ciblée approuvée, tests DB panel_domain 12/12 et domains 23/23

## 2026-11-24 21:27 — Session v0.1-sdd — claude-code (orchestrateur) — Task R18 : Remédiation audit — secrets masqués dans les journaux avant toute coupe
- fait : Rassemblage des fragments Docker à 64 Kio, nettoyage puis masquage sur tous les chemins, coupe après masquage, lignes retenues bornées en octets
- résultat : relecture : 2 tours de correctifs, relecture ciblée approuvée ; tests Docker et DB en CI

## 2026-11-24 23:01 — Session v0.1-sdd — claude-code (orchestrateur) — Task fix-ci-zombie : CI : buildkitd zombie à la désinstallation
- fait : Arrêt propre avant suppression, init en PID 1, essais bornés, uninstall sort en erreur si des conteneurs restent, avertissement docker-init
- résultat : relecture approuvée après un tour

## 2026-11-24 23:10 — Session v0.1-sdd — claude-code (orchestrateur) — Task R13 : Remédiation audit — limites du second facteur, de la ré-authentification et de la connexion
- fait : Compteurs par compte et IP, plafond quotidien TOTP, un seul calcul Argon2 par compte sans blocage du titulaire, migration 0040
- résultat : relecture : 3 Importants corrigés en 2 tours, approuvée

## 2026-11-24 23:26 — Session v0.1-sdd — claude-code (orchestrateur) — Task R46 : Remédiation audit — utilisateur et racine en lecture seule des conteneurs
- fait : run_as et read_only_rootfs par service, migration 0039, option sans root à la création, badge root rafraîchi après déploiement, capacités réduites
- résultat : relecture : 3 Importants puis 1, corrigés en 2 tours, approuvée

## 2026-11-24 23:30 — Session v0.1-sdd — claude-code (orchestrateur) — Task R12 : Remédiation audit — 2FA imposée aux sessions ouvertes, sécurité réservée au propriétaire
- fait : Sessions ouvertes basculées en enrôlement, mot de passe toujours exigé pour un facteur, réglages de sécurité réservés au propriétaire
- résultat : relecture : 1 Important corrigé, approuvée ; vérifiée avec R13

## 2026-11-25 00:55 — Session v0.1-sdd — claude-code (orchestrateur) — Task R15 : Remédiation audit — vérification de l'adresse e-mail
- fait : Changement d'adresse et inscription ouverte confirmés par lien, mot de passe choisi à la confirmation, comptes en attente encadrés et purgés, délai mesuré sur les demandes
- résultat : relecture : 4 Importants corrigés en 3 tours, approuvée

## 2026-11-25 01:08 — Session v0.1-sdd — claude-code (orchestrateur) — Task R14 : Remédiation audit — origine des liens de réinitialisation, remise à zéro du second facteur
- fait : Origine des liens côté serveur, délai limité aux liens forgot, reset-mfa réservé aux gestionnaires avec mot de passe et CLI
- résultat : relecture : 2 Importants corrigés, approuvée

## 2026-11-25 01:12 — Session v0.1-sdd — claude-code (orchestrateur) — Task R21 : Remédiation audit — GitHub, dépôt identifié par son id, jeton restreint
- fait : Id du dépôt retenu, pas de repli anonyme, jeton limité au dépôt et en lecture, réponses bornées
- résultat : relecture approuvée, finitions relues

## 2026-11-25 01:14 — Session v0.1-sdd — claude-code (orchestrateur) — Task R17 : Remédiation audit — variables, import .env, masquage multi-motifs
- fait : Automate aho-corasick linéaire hors verrou, formes encodées et nettoyées masquées, import .env, plafonds sous verrou par projet
- résultat : relecture : 1 Important corrigé, approuvée

## 2026-11-25 02:28 — Session v0.1-sdd — claude-code (orchestrateur) — Task R23 : Remédiation audit — retrait complet d'un projet supprimé sur ses serveurs
- fait : Retrait par serveur jusqu'à l'accusé, purge des volumes, BuildKit du projet retiré, état gardé si Docker échoue
- résultat : TERMINÉ (relecture : 1 Important corrigé, approuvée)

## 2026-11-25 02:48 — Session v0.1-sdd — claude-code (orchestrateur) — Task R22 : Remédiation audit — nettoyage des déploiements confirmé par l'agent
- fait : Accusé de l'agent avant cleaned_at, renvois, rapprochement, balayage prudent des restes
- résultat : TERMINÉ (relecture : 1 Important corrigé, approuvée)

## 2026-11-25 03:03 — Session v0.1-sdd — claude-code (orchestrateur) — Task R19 : Remédiation audit — quotas des flux de journaux et bornes mémoire
- fait : Quota par compte, coupe et débit par agent avant la diffusion, origine du build
- résultat : TERMINÉ (relecture : 2 Importants corrigés, approuvée)

## 2026-11-25 03:33 — Session v0.1-sdd — claude-code (orchestrateur) — Task R24 : Remédiation audit — ordre des services Compose autour de la sonde, annulation tardive
- fait : Ordre en trois temps, retrait des services nouveaux, notes en état local v6 avec garde « servi », annulation relue avant l'envoi
- résultat : TERMINÉ (relecture : 1 Important corrigé, approuvée)

## 2026-11-25 04:18 — Session v0.1-sdd — claude-code (orchestrateur) — Task R55 : Remédiation audit — restauration des services Compose dépendants
- fait : Configuration relue en mémoire, recréation à l'identique en échec ou annulation, issue explicite si incomplète, verrou et garde par projet
- résultat : TERMINÉ (relecture : 2 Importants corrigés, approuvée)

## 2026-11-25 04:29 — Session v0.1-sdd — claude-code (orchestrateur) — Task R25 : Remédiation audit — file de tâches bornée, déploiements jamais orphelins
- fait : Notifications plafonnées, priorités, plafond de 10 en file, échecs GitHub et tâches mortes terminés, purge, déduplication, ordres après COMMIT
- résultat : TERMINÉ (relecture : 1 Important corrigé, approuvée)

## 2026-11-25 05:28 — Session v0.1-sdd — claude-code (orchestrateur) — Task R26 : Remédiation audit — images internes sous un registre non résoluble
- fait : ciphera.invalid/, références internes et par identifiant refusées, image Compose liée à son build, tirages bornés
- résultat : TERMINÉ (relecture : 1 Important corrigé, approuvée)

## 2026-11-25 05:32 — Session v0.1-sdd — claude-code (orchestrateur) — Task R27 : Remédiation audit — bac à sable de railpack prepare, askpass, .env de Compose
- fait : Sortie de prepare par l'API d'archive sans dossier de l'hôte, askpass strict, compose config sans .env ni COMPOSE_*
- résultat : TERMINÉ (relecture : 2 Importants corrigés, approuvée)

## 2026-11-25 05:44 — Session v0.1-sdd — claude-code (orchestrateur) — Task fix/R55-ci : CI : test d'annulation Compose de R55
- fait : Nombre d'essais de sonde admis, attente de l'étape signalée par l'agent
- résultat : TERMINÉ (relecture approuvée)

## 2026-11-25 07:28 — Session v0.1-sdd — claude-code (orchestrateur) — Task fix/ci-loglines : Journaux d'agent : aucune ligne partielle, aucun morceau de secret
- fait : Test corrigé ; ligne partielle jamais envoyée, première ligne de toute lecture remplacée, TTY sans horodatage Docker
- résultat : TERMINÉ (relecture approuvée, 4 tours)

## 2026-11-25 07:42 — Session v0.1-sdd — claude-code (orchestrateur) — Task R28 : Sortie réseau des applications et des builds, durcissement de l'agent
- fait : Pont cphp par projet, table nftables générée en Rust et rechargée toutes les 5 min, DNS vers les résolveurs de l'hôte, métadonnées rejetées, unité de l'agent durcie
- résultat : TERMINÉ (relecture approuvée, 1 tour)

## 2026-11-25 07:52 — Session v0.1-sdd — claude-code (orchestrateur) — Task R29 : Hôtes du panneau, X-Forwarded-For, RP ID des passkeys
- fait : 421 aux hôtes inconnus sur 8443, X-Forwarded-For seulement via le proxy local, noms réservés refusés aux domaines, passkeys à l'origine publique exacte
- résultat : TERMINÉ (relecture approuvée, 2 tours)

## 2026-11-25 09:07 — Session v0.1-sdd — claude-code (orchestrateur) — Task R31 : Proxy : délais d'écriture et de corps, en-têtes, cibles
- fait : Délai d'écriture 30 s, corps 300 s et 1 Kio/s, WebSocket exempté, amonts locaux refusés sur IP canonique, en-têtes d'identité retirés, Host normalisé
- résultat : TERMINÉ (relecture approuvée, 1 tour ; forward.rs compilé pour la première fois en CI)

## 2026-11-25 09:10 — Session v0.1-sdd — claude-code (orchestrateur) — Task R30 : PKI et lien agent
- fait : renew-certs limité au serveur local et à la CA, révocation d'agent, retry QUIC, écriture atomique de la paire avec verrou, CA:false, vérification côté agent
- résultat : TERMINÉ (relecture approuvée, 1 tour)

## 2026-11-25 10:15 — Session v0.1-sdd — claude-code (orchestrateur) — Task fix/ci-panel-witness : CI : témoin du panneau sondé avant son démarrage
- fait : panel_up avant les sondes de sortie dans run-docker-host.sh
- résultat : TERMINÉ

## 2026-11-25 10:16 — Session v0.1-sdd — claude-code (orchestrateur) — Task R32 : Proxy : socket de pilotage, certificats expirés
- fait : SO_PEERCRED root/ciphera-agent, délai par message, certificats expirés ni chargés ni servis
- résultat : TERMINÉ (relecture approuvée, 1 tour)

## 2026-11-25 10:17 — Session v0.1-sdd — claude-code (orchestrateur) — Task R33 : Panneau web : journaux, CSP des styles, copie, 401, jetons d'URL
- fait : Pas de reconnexion sur 1008, sonde /api/me, nonce CSP par réponse, Copié seulement si réussi, 401 distingués, jetons retirés par le routeur
- résultat : TERMINÉ (relecture approuvée, 1 tour)

## 2026-11-25 10:19 — Session v0.1-sdd — claude-code (orchestrateur) — Task R47 : Lien agent limité à la boucle locale, ADR 0004
- fait : Refus au chargement de la config hors boucle locale, ADR de l'enrôlement distant v0.2
- résultat : TERMINÉ (relecture approuvée)

## 2026-11-25 10:48 — Session v0.1-sdd — claude-code (orchestrateur) — Task fix/csp-fonts : CSP : polices servies en fichiers
- fait : assetsInlineLimit sans polices, garde check-dist contre les URI data: hors image
- résultat : TERMINÉ

## 2026-11-25 10:58 — Session v0.1-sdd — claude-code (orchestrateur) — Task R36 : Autorisations par objet, contraintes de schéma, OpenAPI
- fait : Migration 0037, chevauchement des globales, garde du port pour Ops, vues d'ensemble restreintes, sécurité OpenAPI des routes d'authentification
- résultat : TERMINÉ (relecture approuvée, 1 tour)

## 2026-11-25 11:37 — Session v0.1-sdd — claude-code (orchestrateur) — Task R34 : Écoute HTTP du panneau : SPA, en-têtes, santé, délais
- fait : Repli SPA GET/HEAD, CSP complétée, version de /api/health réservée, délai de corps, inactivité HTTP/2 par connexion
- résultat : TERMINÉ (relecture approuvée, 2 tours)

## 2026-11-25 11:46 — Session v0.1-sdd — claude-code (orchestrateur) — Task fix/ci-team-hooks : CI : empreintes de hooks distinctes dans le test d'équipe
- fait : Test team.rs adapté à la contrainte UNIQUE de 0037
- résultat : TERMINÉ

## 2026-11-25 12:06 — Session v0.1-sdd — claude-code (orchestrateur) — Task R35 : Variables globales : portée explicite des secrets
- fait : Secret + tous les projets interdit, migration 0036 à valeurs conservées, Appliquer à ce projet
- résultat : TERMINÉ (relecture approuvée, 1 tour)

## 2026-11-25 12:58 — Session v0.1-sdd — claude-code (orchestrateur) — Task R48 : Signataire de la CA séparé (root)
- fait : Signataire root séparé, dossier ca/ protégé, demandes mises de côté, docs
- résultat : TERMINÉ (relecture approuvée, 3 tours)

## 2026-11-25 13:08 — Session v0.1-sdd — claude-code (orchestrateur) — Task R4 : Réglages SMTP réservés au propriétaire
- fait : Propriétaire seul, adresses privées contrôlées à chaque connexion, refus classés en erreur de connexion, essai de 3 adresses
- résultat : TERMINÉ (relecture approuvée)

## 2026-11-25 13:20 — Session v0.1-sdd — claude-code (orchestrateur) — Task R38 : Hooks de déploiement, expiration, plafonds de domaines
- fait : Jeton par en-tête, expiration 90 j (plafond 365 j), mot de passe pour créer et rallonger, 20/100 domaines
- résultat : TERMINÉ (relecture approuvée, 1 tour)

## 2026-11-25 14:01 — Session v0.1-sdd — claude-code (orchestrateur) — Task R51 : Nom du panneau caché, HSTS des sous-domaines
- fait : 404 par IP après confirmation, alerte unrecognized_name, HSTS selon la PSL avec option apex, psl 2.1.263
- résultat : TERMINÉ (relecture approuvée, 3 tours)

## 2026-11-25 19:08 — Session v0.1-sdd — claude-code (orchestrateur) — Task R37 : Setup, step-up, organisation, audit
- fait : Jeton de setup 24 h en fragment, step-up mot de passe + second facteur, suppression d'organisation protégée, purge d'audit, env root
- résultat : TERMINÉ (relecture approuvée, 1 tour)

## 2026-11-25 19:29 — Session v0.1-sdd — claude-code (orchestrateur) — Task R39 : Profil release et dépendances non maintenues
- fait : overflow-checks en release, arithmétique ACME saturante, avis acceptés et documentés
- résultat : TERMINÉ (relecture approuvée)

## 2026-11-26 14:50 — Session v0.1-sdd — claude-code (orchestrateur) — Task R50 : Domaine généré en HTTPS
- fait : ACME pour le domaine sslip.io, repli HTTP, reprise quotidienne, certificats retirés
- résultat : TERMINÉ (relecture approuvée, 1 tour)

## 2026-11-26 15:02 — Session v0.1-sdd — claude-code (orchestrateur) — Task R49 : Rotation de la CA de l'instance
- fait : rotate-ca / --finish, confiance double, TrustedCas, migration 0041, /etc/ciphera root:ciphera 0750
- résultat : TERMINÉ (relecture approuvée, 3 tours)

## 2026-11-26 15:10 — Session v0.1-sdd — claude-code (orchestrateur) — Task R42 : Chaîne de release
- fait : site limité à la liste signée, design-to-dev figé, Assert-GitHubReady + -CheckOnly (2 relecteurs, prevent self-review, ruleset de tags, releases immuables), archives comparées avant signature
- résultat : TERMINÉ (relecture approuvée, 2 tours ; N1 mineur laissé)

## 2026-11-26 15:27 — Session v0.1-sdd — claude-code (orchestrateur) — Task R40 : install.sh / uninstall.sh durcis
- fait : script publié sans mode test, plafonds curl, compte ciphera existant vérifié, désinstallation ciblée, gardes des tests root
- résultat : TERMINÉ (relecture approuvée, 2 tours)

## 2026-11-26 15:47 — Session v0.1-sdd — claude-code (orchestrateur) — Task R43 : Hygiène du dépôt avant publication
- fait : données d'exemple réservées, masques du hook mémoire, CDN des prototypes, EXIF, CODEOWNERS @ciphera-dev/maintainers
- résultat : TERMINÉ (relecture approuvée après 2 tours de correction)

## 2026-11-26 16:22 — Session v0.1-sdd — claude-code (orchestrateur) — Task R54 : rsa 0.10.0, garde-fous Pingora
- fait : rsa 0.10.0 corrigée, exemption retirée, clippy interdit chargeurs YAML et clap Parser::parse, unmaintained = all
- résultat : TERMINÉ (relecture approuvée, 1 petit tour)

## 2026-11-26 16:23 — Session v0.1-sdd — claude-code (orchestrateur) — Task R41 : Updater root durci
- fait : téléchargements bornés, clé HMAC update-hmac.key atomique, restore.sql effacé, CA en lecture seule pour l'updater
- résultat : TERMINÉ (relecture approuvée, 2 tours)

## 2026-11-26 16:44 — Session v0.1-sdd — claude-code (orchestrateur) — Task R52 : Mode test retiré du binaire livré
- fait : feature install-test, CLI livré et ciphera-cli-test séparés, contrôle strings bloquant fail-closed, tests dans les deux configurations
- résultat : TERMINÉ (relecture approuvée, 1 petit tour)

## 2026-11-26 19:55 — Session v0.1-sdd — claude-code (orchestrateur) — Task R53 : latest.json signé, avec échéance
- fait : shared::latest, updater --latest, sign-latest/check-latest, refresh-latest.yml (clé de la release seulement), latest_expired dans l'API et le panneau
- résultat : TERMINÉ (relecture approuvée après 1 tour de correction)

## 2026-11-26 21:53 — Session v0.1-sdd — claude-code (orchestrateur) — Task R56 : Step-up pour les changements d'équipe privilégiés
- fait : step-up sur invitation, rôle, retrait, resets de membre et SMTP ; avis aux autres propriétaires toujours envoyés, destinataires figés ; recontrôle sous verrou ; agent 2 CA max
- résultat : TERMINÉ (relecture approuvée, 3 tours)

## 2026-11-26 21:59 — Session v0.1-sdd — claude-code (orchestrateur) — Task R44 : Clôture de l'audit
- fait : Document de clôture (139 constats : 132 résolus, 2 résiduels, 5 actions utilisateur), mémoire et docs de sécurité alignés sur R56
- résultat : Relecture approuvée après 1 tour

## 2026-11-26 23:00 — Session v0.1-sdd — claude-code (orchestrateur) — Task fixe2e : Test golden-path aligné sur le step-up de R56
- fait : Le parcours e2e saisit mot de passe et code TOTP frais pour créer l'invitation ; échec en 15 s si le bouton reste désactivé
- résultat : Relu par l'orchestrateur (diff de test seul)

## 2026-11-26 23:31 — Session v0.1-sdd — claude-code (orchestrateur) — Task readme : README refait, code de conduite, remerciements
- fait : README sur le modèle de Dokploy/Coolify, CODE_OF_CONDUCT.md, docs/operations/installation.md et builds.md, remerciements Kimi et Claude Code (exception AGENTS.md) ; H11-2 nettoyé en local
- résultat : Relu par l'orchestrateur ; ai-traces strict sans signalement

## 2026-11-27 00:33 — Session v0.1-sdd — claude-code (orchestrateur) — Task R58 : Affichage soigné de l'installeur
- fait : Logo bleu, 5 étapes animées, journal sûr /var/log/ciphera/install.log, sortie simple hors terminal
- résultat : Relecture approuvée après 2 tours

## 2026-11-27 00:44 — Session v0.1-sdd — claude-code (orchestrateur) — Task R59 : Landing page get.ciphera.ch
- fait : Site Pages refait (style de la référence, capture réelle du panneau, polices Geist locales, liens Releases/Deployments/Packages/docs, contact info@ciphera.ch), liste blanche des fichiers publiés, keep_signed inchangé
- résultat : Relecture approuvée, tour de finition fait

## 2026-11-27 01:07 — Session v0.1-sdd — claude-code (orchestrateur) — Task bump011 : Version 0.1.1
- fait : Cargo.toml/lock, fuzz lock, DEFAULT_VERSION, web package, openapi.json passés à 0.1.1
- résultat : Vérifié par l'orchestrateur (diff mécanique, cargo check)

## 2026-11-27 01:14 — Session v0.1-sdd — claude-code (orchestrateur) — Task R60 : Audit de design de la landing
- fait : 34 constats, 26 corrigés de 320 à 2560 px (impeccable + web-design-guidelines)
- résultat : Vérifié par l'orchestrateur sur captures ; release-scripts vert

## 2026-11-27 13:13 — Session v0.1-sdd — claude-code (orchestrateur) — Task R66 : En-tête conforme à la maquette et navigation mobile
- fait : Pilule d'espace compacte, en-tête de la maquette (dégradé, recherche, cloche, avatar), barre d'onglets en bas et feuille Plus sur mobile, rail en tablette
- résultat : Revue sonnet approuvée après un tour ; vitest 387/387

## 2026-11-30 21:56 — Session v0.1-sdd — claude-code (orchestrateur) — Task R61 : Fichiers Compose réels acceptés sans recul de l'isolation
- fait : Réseaux et noms neutralisés, cap_add et logging en liste blanche, ulimits bornés, montages ro copiés par build, toutes les violations listées, doc compose.md
- résultat : Revue sécurité opus approuvée après un tour ; tests agent Windows et Linux verts, clippy 0

## 2026-11-30 23:35 — Session v0.1-sdd — claude-code (orchestrateur) — Task R62 : Détection des branches, fichiers Compose et service exposé
- fait : Trois listes dans l'assistant Nouveau projet (branche, fichier Compose, service exposé recommandé), YAML borné, cache et limites GitHub
- résultat : Revue opus approuvée après un tour ; Rust lib 212, github 31, deployments 42, vitest et e2e (hors shell.spec connu) verts
## 2026-11-30 R69 — CI de main remise au vert
- fait : test e2e du menu du compte visé sur « Mon compte » (nom exact) ; exception datée RUSTSEC-2026-0620 dans deny.toml et .cargo/audit.toml (curve25519-dalek 4.1.3, nightly seulement, x25519 non touché)
- résultat : voir le rapport R69 ; install-docker (HTTP 618 sur railpack) laissé tel quel, `curl --retry 3` déjà présent

## 2026-11-30 23:37 — Session v0.1-sdd — claude-code (orchestrateur) — Task R69 : CI de main remise au vert
- fait : Test e2e du menu du compte ciblé sur « Mon compte » ; exception datée et justifiée pour RUSTSEC-2026-0620 (curve25519-dalek 4.1.3 via age, backend AVX-512 nightly seulement)
- résultat : cargo audit et cargo deny verts en local ; Playwright 8/8

## 2026-12-01 01:54 — Session v0.1-sdd — claude-code (orchestrateur) — Task R65 : Page Monitoring fonctionnelle, métriques en direct
- fait : API /api/metrics + WebSocket /api/ws/metrics, agent à 10 s, services Compose mesurés, page /monitoring (états périmés, mobile), onglet mobile Monitoring ; revue 2 tours
- résultat : Revue spec ✅ qualité ✅ (2 Minor suivis dans problemes.md) ; tests Windows verts, test Docker réel à confirmer en CI

## 2026-12-01 02:47 — Session v0.1-sdd — claude-code (orchestrateur) — Task R70 : Job install-display bloqué : spinner de l'installeur sous dash
- fait : Cause dash (TERM hérité après fork), spinner borné, délais par cas, timeout-minutes CI
- résultat : Revue spec ✅ qualité ✅ (1 Minor accepté) ; display.sh vert sous Podman ubuntu:24.04 et debian:12

## 2026-12-01 — Session v0.1-sdd — claude-code (orchestrateur) — Task R63 : Statut réel des projets et onglets de la liste
- fait : `last_failure` (étape de l'échec du dernier déploiement terminé) dans la liste et le détail des projets ; onglets Tous · En ligne · En cours · En erreur · Arrêtés · Jamais déployés ; liste et en-tête relus pendant un build, au lancement et à la fin d'un déploiement ; libellés d'échec par étape ; mise en page mobile
- résultat : Revue opus spec ✅ qualité ✅ après un tour ; clippy 0, Rust store 12 / deployments 47 / project_overview 7 / projects 9, vitest 423/423, OpenAPI à jour ; e2e et suite Rust complète laissés à la CI

## 2026-12-01 — Session v0.1-sdd — claude-code (orchestrateur) — Task R64 : Connecteur GitHub, état réel de l'installation
- fait : `installations[]` et `installations_state` dans le statut du connecteur (lecture de `GET /app/installations`, cache d'instance de 20 s vidé par les webhooks signés) ; ligne, tiroir et en-tête de la page Connecteurs selon l'installation (à installer, tous les dépôts, N dépôts, plusieurs comptes, suspendue, non vérifié) ; pastille « Tous les connecteurs disponibles sont connectés »
- résultat : Revue sécurité opus : spec ✅, qualité ✅ après un tour (1 Important corrigé) ; lib github 31, tests/github 43, authz_matrix 10, clippy 0, vitest 437/437 sur l'état fusionné, OpenAPI à jour ; vrai GitHub et e2e non vérifiés

## 2026-12-01 — Session v0.1-sdd — claude-code (orchestrateur) — Task R67 : Fenêtre « Modifier l'espace » et menu « Espaces »
- fait : routes `/api/workspace` (lecture pour tout membre, écriture owner/admin) et `/api/workspace/avatar`, migration 0045 (couleur d'avatar, thème, couleurs personnalisées, image), menu « Espaces » (bureau et feuille « Plus »), fenêtre avec aperçu en direct du thème ; redimensionnement des avatars corrigé pour l'espace et le profil ; test TOTP de LoginFlow stabilisé
- résultat : Revue sécurité opus : spec ✅, qualité ✅ après un tour (2 Important corrigés) ; lib 233, workspace 8, profile 13, settings 21, setup 14, authz_matrix 10, clippy 0 ; vitest 459/459 sur l'état fusionné, OpenAPI à jour ; envoi réel d'image depuis un navigateur et e2e non vérifiés

## 2026-12-01 — Session v0.1-sdd — claude-code (orchestrateur) — Task R68 : Responsivité mobile et tablette du panneau
- fait : utilitaires responsive partagés (`web/src/styles/responsive.css`, `web/src/lib/responsive.ts` : grilles qui se replient, tableaux qui défilent dans leur carte, cellules à filet, champs à 16 px sur écran tactile) ; connexion et assistant d'installation en une colonne sur mobile ; vue d'ensemble, projets, déploiements, journaux, domaines, variables, connecteurs, paramètres et profil de 320 à 1440 px ; `Modal`, `Tabs`, `TextField` et `Toast` adaptés (zones sûres, 44 px, nom accessible des onglets) ; test e2e `web/e2e/responsive.spec.ts` (47 écrans, 390 et 820 px dans le job e2e, matrice complète avec `CIPHERA_E2E_RESPONSIVE=full`)
- résultat : Revue opus spec ✅ qualité ✅ après un tour (4 Important corrigés : case grise des faits du projet, audit limité à la ligne de flottaison, écrans non couverts, pastille sur la barre d'onglets) ; tsc 0, oxlint 0, vitest 460/460, matrice responsive 423/423, suite e2e existante 8/8 ; WebKit réel, zoom 200 % et vrai iPhone non vérifiés

## 2026-12-03 — Session v0.1-sdd — claude-code (orchestrateur) — Landing : textes en langage clair (demande de l’utilisateur)
- fait : `install/site/index.html` réécrit pour un public non technique (titre « Vos applications en ligne, sur votre propre serveur », section « À quoi ça sert » avec le cas d’une application faite avec une IA, lexique de quatre mots, « ce qu’il vous faut » avant la commande, fonctionnalités et sécurité en mots simples avec le terme technique entre parenthèses) ; deux règles d’espacement dans `site.css` ; structure, CSP et liens inchangés
- résultat : rendu vérifié sur captures à 320, 390, 820, 1100 et 1440 px, sans débordement ; `release-scripts.sh` laissé à la CI ; mise en ligne seulement avec la prochaine release (le tag v0.1.2 pointe sur c5ad421, sans ce changement)

## 2026-12-03 — Session v0.2 — claude-code (orchestrateur) — Démarrage de la v0.2 : plan de la tranche 1 (serveurs distants)
- fait : carte du code relevée (`.superpowers/sdd/v0.2/carte-tranche-1.md`, non versionnée) ; plan écrit : `docs/superpowers/plans/2026-12-03-ciphera-v0.2-tranche-1-serveurs.md` (17 tâches : protocole 7 négocié, enrôlement par jeton et CSR, mode nœud, `install.sh --join`, API et pages Serveurs, assistant root, clés SSH)
- décisions de l’utilisateur (2026-12-03) : jeton de jonction 1 h ; création réservée au propriétaire avec confirmation renforcée ; clés SSH et actions root incluses dans la tranche 1
- résultat : plan à relire par l’utilisateur avant exécution ; aucun code v0.2 écrit

## 2026-12-03 — Session v0.2 — claude-code (orchestrateur) — Version 0.1.3 publiée
- fait : version 0.1.3 (60e64b3), `pin-project-lite` 0.2.19 après le retrait de la 0.2.18 (f79ca66), tag `v0.1.3` sur f79ca66, release de production approuvée par l'utilisateur (environnements `release` puis `github-pages`). Contenu depuis la 0.1.1 : R61 à R68, R70, R71, landing en langage clair. Le tag `v0.1.2` (c5ad421) reste sans release : run bloqué par un verrou de facturation GitHub, puis annulé sur décision de l'utilisateur.
- résultat : GitHub Release v0.1.3 publiée (13 fichiers) ; `get.ciphera.ch` sert `latest.json` = v0.1.3, `install.sh` avec `DEFAULT_VERSION='v0.1.3'` et la nouvelle landing (vérifié par lecture du site)

## 2026-12-03 — Session v0.2 — claude-code (orchestrateur) — v0.2 T01 : protocole 7 et négociation de version
- fait : `PROTO_VERSION = 7`, `MIN_PROTO_VERSION = 6`, `negotiate` ; le plan de contrôle parle la plus basse des deux versions et la mémorise par agent (`AgentRegistry::version`) ; `SendError::Unsupported` pour une variante que l'agent ne sait pas lire ; nouvelles variantes en fin d'enum (`ServerOp`, `NodeInfo`, `ServerOpResult`) avec limites vérifiées à la réception ; l'agent refuse explicitement toute action serveur (exécution : tâche 12) et expose la version négociée
- résultat : Revue opus spec ✅ qualité ✅ après un tour (1 Important : lockfile de fuzz) ; proto 44/44, agent lib 101/101, agent_link 24/24, clippy 0 ; fuzz non lancé

## 2026-12-03 — Session v0.2 — claude-code (orchestrateur) — v0.2 T04 : demande de signature (CSR) dans `pki`
- fait : `AgentKey::csr_pem()` (sujet vide, aucune extension) ; `pki::csr_public_key` vérifie la preuve de possession et rend la clé publique en forme canonique P-256 (SPKI DER de 91 octets) ; refus : plus de 4096 octets, PEM non strict, octets en trop, clé autre que P-256 non compressée, signature autre que `ecdsa-with-SHA256` sans paramètres, signature invalide
- résultat : Revue opus spec ✅ qualité ✅ après un tour (2 Mineurs corrigés) ; `cargo test -p pki` 32/32, clippy 0 ; vraie signature P-256/SHA-384 non testée

## 2026-12-03 — Session v0.2 — claude-code (orchestrateur) — v0.2 T02 : schéma des serveurs distants (migration 0046)
- fait : colonnes de `servers` (adresse, nom d'hôte, système, noyau, architecture, version de l'agent et du protocole, rôle, dernière connexion, drainage) ; tables `join_tokens`, `server_ops`, `ssh_keys`, `server_ssh_keys` ; une seule action `sent` par serveur (index partiel) ; nom unique parmi les serveurs distants actifs ; contraintes de cohérence des jetons
- résultat : Revue opus spec ✅ qualité ✅ après un tour (6 Mineurs) ; migration_0046 8/8, agent_link 24/24, metrics 4/4, monitoring 10/10, clippy 0 ; suite complète du plan de contrôle non relancée

## 2026-12-04 — Session v0.2 — claude-code (orchestrateur) — v0.2 T08 : ouverture du lien agent
- fait : `CIPHERA_AGENT_LINK_BIND` accepte une adresse hors boucle locale (défaut inchangé `127.0.0.1`) ; `ConfigError::NotLoopback` retiré ; le lien écoute toujours en plus sur `127.0.0.1` pour l'agent local ; module `agents/admission.rs` : délai de 10 s sur la poignée de main, 32 poignées en cours dont 4 par source (IPv4 ou /64), budget séparé de 16 pour la boucle locale, 64 agents authentifiés hors boucle locale ; `Config::agent_link_is_public()` ; ADR 0004 « accepté » avec ses écarts ; modèle de menaces et exigences mis à jour
- résultat : Revue opus spec ✅, qualité ✅ après un tour (2 Importants corrigés : adresse précise qui coupait l'agent local, blocage du lien par des poignées inachevées) ; shared 46, agent_link 27, lib 251, clippy 0 ; le diff du tour de corrections (≈ 1000 lignes) a été relu par l'orchestrateur seulement, à revoir dans la revue de sécurité de la tâche 17 ; `::` en double pile sous Linux non testé

## 2026-12-04 — Session v0.2 — claude-code (orchestrateur) — v0.2 T06 : jetons de jonction créés par le propriétaire
- fait : `POST /api/servers/join-tokens` (propriétaire, confirmation renforcée) et `GET /api/servers/join-tokens/{id}` (état : en attente, connexion, prêt, expiré) ; jeton `cj_` de 32 octets stocké haché, valable 1 h ; chaîne de jonction `cj1_…` (URL directe du panneau en IPv4, épingle de la clé publique de `tls/panel.crt`, jeton) ; commande `curl --proto '=https' --tlsv1.2 … | sudo sh -s -- --join …` ; 10 jetons en attente au plus ; nom unique parmi les serveurs distants actifs et les jetons utilisables, `local` réservé ; purge ; `agents/enroll.rs` (`ENROLL_GRACE`, `has_usable_tokens`, `check_link`) ; types `api-types/servers.rs`, OpenAPI régénéré
- résultat : Revue opus spec ✅ qualité ✅ après un tour (1 Critique venu du plan, 2 Importants) ; servers 16/16, authz_matrix 10/10, lib 256, api-types 25, clippy 0, tsc 0

- 2026-12-04 23:35 (claude) — v0.2 T03 intégrée (da8b889, 460d29e) : NodeInfo stocké, caractères invisibles et bidi retirés côté agent et plan de contrôle, connexion remplacée sans écriture (is_current), colonnes NodeInfo remises à NULL à chaque connexion. Revue tour 1 : I1 + 9 mineurs corrigés.

- 2026-12-05 13:56 (claude) — Compose C1 intégrée (4f541de..2c255b7) : journal du déploiement en direct dans la fenêtre Nouveau projet ; message d'échec = commande + dernière ligne significative (docker compose, git, buildctl, railpack prepare), sans « logs prochainement ». Revue : I1 + 7 mineurs corrigés, puis coupure sans espace.

- 2026-12-05 14:10 (claude) — v0.2 T05 intégrée (a11b0e6..c4bb2f4) : le signataire root signe les CSR d'enrôlement liées à un jeton consommé ; registre root ca/enrolled ; agent local inscrit depuis ciphera init ou /etc/ciphera-agent/agent.crt ; journal avant registre ; enrôlement possible après rotation de CA. Deux tours de revue (I1 serveur existant usurpable ; puis I1-I3 tests Linux, agent local, rotation). CI Linux verte sur la PR #1 (tests unix du signataire).

- 2026-12-05 15:03 (claude) — R71 intégrée (0c9e1f6..d5a68d7 après dernier rebase, PR #3 verte) : binaires release dépouillés + chemins remappés (contrôle bloquant), pas de sourcemap (ci.yml et release.yml), gitleaks 8.30.1 sur PR, main et avant release (configuration de la base sur PR). Premier passage réel : 5 faux positifs sk_test_ des tests, exception ciblée. Essai PQ CI (PR #2, fermée) concluant en x86_64 et aarch64.

- 2026-12-05 17:40 (claude) — U1 intégrée (6673666..5b1590b, PR #4 verte) : mise à jour de Ciphera depuis le panneau (pastille dans la barre latérale, bouton dans Paramètres, suivi des étapes, animation de fin, rechargement automatique). L'updater root écrit l'avancement dans /var/lib/ciphera/update-status.json ; route GET /api/system/update-status ; migration 0047 (vérification des versions activée par défaut). Deux tours de revue ; CodeQL : clé HMAC fausse du test dérivée de la vraie au lieu d'une valeur en dur.

- 2026-12-05 20:30 (claude) — Compose C2 intégrée (7626979..251e220, PR #6 verte) : l'assistant « Nouveau projet » analyse le fichier Compose avant le premier déploiement (services, service exposé, variables avec ce qui se passera vraiment, cibles de build, adaptations et refus). Listes et réponse bornées, cache borné en octets, quota GitHub en appels, règles de refus de l'agent partagées avec l'aperçu (`shared::compose_rules`, test de dérive). Trois tours de revue ; suivis de l'aperçu dans problemes.md.

- 2026-12-06 18:05 (claude) — Version 0.1.4 publiée (tag sur a51cac7, run Release vert, site get.ciphera.ch déployé) : U1 mise à jour depuis le panneau, Compose C1 et C2, R71. T07 non incluse.
- 2026-12-07 (claude) — Essais réels de l'utilisateur : fichier Compose refusé sur `build.args` (C6 lancée, case à cocher pour les secrets) ; second essai en échec sur `npm ci` (package-lock.json désynchronisé du package.json dans le dépôt de l'utilisateur, pas un défaut de Ciphera ; la cause affichée reste la dernière ligne « failed to solve » au lieu de la ligne npm utile, amélioration à prévoir).

- 2026-12-08 (claude) — v0.2 T07 intégrée (c9923d0..f5b18a9, PR #5 verte, tests Linux compris) : route d'enrôlement d'un agent distant par jeton de jonction et CSR, écoute réduite sur 8443 tant qu'un enrôlement est possible. Enrôlement dans la transaction du claim, état relu après le verrou ; 10 appels/min/IP ; budget d'échecs de l'instance (60/min, 503 compris), jeton utilisable toujours traité ; le signataire root retire les réponses déjà relevées. Quatre tours de revue ; cargo-deny a révélé RUSTSEC-2026-0649/0650 (serde_json, corrigé sur main) ; deux tests en échec sous Linux seulement (droits de ca-next.key, course de bascule de l'écoute), corrigés.

- 2026-12-08 (claude) — Compose C6 intégrée (d1d5089..005c2b7, PR #7 verte, test avec un vrai buildctl compris) : `build.args` pris en charge (valeurs des variables du projet, sinon défaut du fichier, `--opt build-arg:NOM=VALEUR`), migration 0048 `build_arg_confirmations`, protocole 8 (`BuildSpec.build_args`). Trois tours de revue ; le constat « injection par virgule » du tour 1 était un faux positif (buildctl coupe l'option au premier `=`, établi par le test réel), les guillemets ajoutés pour le corriger cassaient tous les arguments et ont été retirés.

- 2026-12-08 (claude) — PQ1 intégrée (7b6d3a3, PR #8 verte, release.yml à blanc vert) : fournisseur rustls commun `shared::tls::provider()` sur aws-lc-rs, échange de clés X25519MLKEM768 en tête (puis X25519, P-256, P-384), installé en première instruction de chaque `main` (arrêt si un autre fournisseur est déjà installé) ; ring retiré partout sauf dans le proxy (exigé par pingora-rustls 0.9.1) ; JWT de la GitHub App sur aws-lc-rs (sortie identique) ; `AWS_LC_SYS_USE_SYSTEM=0` en CI et release ; contrôle « aucun chemin de build » vert avec AWS-LC. Revue : approuvée au premier tour, 7 mineurs en suivi.

- 2026-12-08 (claude) — Compose C9 intégrée (1d0bad8..440b9f4, PR #9 verte après rebase sur PQ1) : variables du fichier Compose classées « à générer / à fournir / ordinaire » par règles fixes (sans IA) ; format déduit des indices du dépôt (`.env.example`, zod, pydantic ; jamais `.env`) ; assistant « Projet neuf » (par défaut) ou « Connecter à l'existant », modifiable par variable ; secrets internes tirés côté serveur (`SysRng`, `Zeroizing`), enregistrés en secret, jamais renvoyés ni journalisés (audit : noms seulement). Quatre tours de revue : réglages JWT/SESSION/CSRF pris pour des secrets, mot de passe de base généré sans correspondre à la base, adresse de base à saisir ou écrite en clair, `APP_KEY` Laravel, `RAILS_MASTER_KEY`, fournisseurs tiers manquants.

- 2026-12-08 (claude) — v0.2 T09 intégrée (5234f5b..f14e9cd, PR #10 verte, tests Linux compris) : agent en mode nœud (`CIPHERA_AGENT_ROLE=node`, sans le PostgreSQL du plan de contrôle) et `ciphera-agent join --join-file|--join-stdin` : client épinglé par SPKI (sha256 hex minuscule) sur le fournisseur PQ1, TLS 1.3 seul, sans proxy ni redirection ; sondage qui suit Retry-After (6 s min., recul plafonné à 60 s ; 202/429/5xx = attendre ; abandon à JOIN_TOKEN_TTL + ENROLL_GRACE) ; réponse 200 entièrement vérifiée avant écriture, `agent.crt` en dernier ; clé gardée liée à l'empreinte du jeton (`.join-token.sha256`) ; fichiers rendus au compte ciphera-agent (`shared::owner`, sans suivre les liens). Parseur de la chaîne de jonction déplacé dans `shared::join`. Deux tours de revue.

- 2026-12-08 (claude) — v0.2 T10 intégrée (24716f9..0171427, PR #12 verte, test join.sh de bout en bout compris) : `install.sh --join` installe un nœud (agent, proxy, CLI ; ni panneau, ni certsign, ni PostgreSQL, ni `ciphera init`) ; comptes créés avant `join`, chaîne dans un fichier 0600 sous `/run/ciphera-join.*` (0700) effacé dans tous les cas, trace `set -x` coupée dès le début, propriété et mode de l'identité contrôlés après `join` ; refus sur une machine déjà installée et sans Docker (jeton non consommé) ; marqueur root `/etc/ciphera-updater/role` = `node` ; l'updater refuse de tourner sur un nœud jusqu'à T12 ; `ciphera admin create-join-token` (root, audité `server.join_token.create.cli`) et `list-servers`, logique partagée avec la route dans `agents::enroll`. Deux tours de revue.

- 2026-12-08 (claude) — v0.2 T11 intégrée (a5a9108..fb0f15b, PR #13 verte) : API des serveurs — `GET /api/servers` (local d'abord ; `?revoked=true` du plus récent au plus ancien, 500 au plus, `X-Truncated: true` au-delà), `GET /api/servers/{id}`, `PATCH` `{name?, draining?}` (admin/ops), `DELETE` = révocation (propriétaire + step-up, audit `server.revoke`, déconnexion après commit, ligne gardée). Révocation partagée CLI/HTTP (`agents::servers::revoke`) ; agent révoqué refusé par `authenticate` sur le lien (test sur le vrai lien QUIC) ; serveur local ni révocable, ni drainable, ni renommable (409 `local_server`) ; `pick_server`/`local_server` ignorent les serveurs drainés. Revue approuvée au premier tour, finitions faites.

- 2026-12-08 (claude) — Compose C8 intégrée (e4ce7ce..c835915, PR #11 verte, test buildctl réel `failed_build_message_shows_the_real_cause` passé en CI) : quand un build échoue sur une ligne BuildKit générique (« failed to solve »), le message montre jusqu'à 3 lignes utiles de l'étape en échec (npm/yarn/pnpm, pip, cargo, go, apt/apk, COPY, traceback Python, `error:`), puis la ligne générique en contexte (code de sortie gardé). Fin de sortie bornée (64 Kio, 1000 lignes) ; secrets (env, jeton Git, build-args C6) masqués en une passe AVANT la sélection et la coupe ; sans ligne utile, message inchangé. Deux tours de revue (traitement mort des blocs `------`, tests hors chemin de production).

- 2026-12-08 (claude) — v0.2 T12 intégrée (408568e..ccf0f96, PR #14, CI entièrement verte : 27 contrôles, dont `install-docker` avec le vrai `node-op`, `units-boot` et CodeQL). Ajouts :
  - **assistant root du nœud** `ciphera-nodeop` : ordres typés (redémarrage, mise à jour système, mise à jour de l'agent, clés SSH, mot de passe root) reçus par l'agent et exécutés par l'assistant ;
  - **ordres signés** Ed25519 par le panneau (`tls/ops-sign.key`), contenus dans `shared::opsig-types` (enveloppe sans cryptographie, pour que `proto` reste sans aws-lc) et `opsig` (signature). Le nœud vérifie :
    - `ops.pub` et `server-id`, posés par `join` (root) dans `/etc/ciphera-nodeop/` ;
    - le rejeu, avec un journal dans `/var/lib/ciphera-nodeop/seen` ;
    - la validité : un ordre expire au bout de 10 min, avec 2 min de décalage d'horloge toléré ;
  - **politique par serveur** `/etc/ciphera-nodeop/policy` : absente, tout est permis ; mal formée, tout est refusé. `install.sh --no-root-access-ops` la pose.

  Trois tours de revue. Les deux derniers commits sont des correctifs de CI : le montage des tests sous Linux, et 6 alertes CodeQL corrigées en retirant les résultats des messages d'assertion.

- 2026-12-09 (claude) — v0.2 T13 intégrée (4e426c5..48901bf, PR #15, CI entièrement verte). Actions serveur côté panneau :
  - **Routes :** `POST/GET /api/servers/{id}/ops`, `GET …/ops/{op_id}`.
  - **Ordres signés à l'envoi** (`OpSigner::order`) :
    - jamais d'ordre non signé, 409 `ops_signer_unavailable` sans signataire ;
    - 409 `agent_offline`, `agent_outdated` (v6/v7) et `op_in_progress`, une seule action `sent` par serveur ;
    - 409 `already_on_version` avant le step-up.
  - **Résultats :**
    - passent par un canal dédié (mpsc), plus par le broadcast ;
    - dédoublonnés par `op_id`, ignorés après une issue finale ;
    - marqués `reported_by_server`, refus de politique compris (`Refused`) ;
    - `no_reply` après 35 min ;
    - `AgentUpdate` rapprochée de `agent_version` à la reconnexion.
  - **Mot de passe root :**
    - jamais en base ni dans les journaux ;
    - rendu une seule fois au demandeur (`no-store`) ;
    - lecture auditée (`server.op.root_password.read`) ;
    - effacé au bout de 10 min s'il n'est pas lu.
  - **Audit :** `server.op.<kind>` et `server.op.forbidden`.
  - **Migration 0049 :** colonnes `version` et `reported_by_server`.
  - **Déroulé :**
    - deux tours de revue ; le commit et le push ont été faits par l'orchestrateur, après refus de la permission à l'agent ;
    - `serde` passée de 1.0.229 (retirée de crates.io) à 1.0.230 ;
    - un test de timing d'`auth_login` a échoué une fois et est passé à la relance.

- 2026-12-09 (claude) — v0.2 T14 intégrée (943c4bf, PR #16, CI entièrement verte).
  - **Clés SSH, routes :**
    - `GET/POST /api/ssh-keys` ;
    - `DELETE /api/ssh-keys/{id}` (step-up), qui renvoie les serveurs à resynchroniser, lus avant la cascade ;
    - `PUT /api/servers/{id}/ssh-keys` (propriétaire + step-up), qui envoie l'ordre signé `SetSshKeys`.
  - **Validation commune :** elle vit dans `shared::ssh_key`, derrière la feature `ssh-key` (base64 + sha2, sans aws-lc). L'agent la réexporte.
  - **Règles :**
    - empreinte `SHA256:` au format OpenSSH ;
    - clé privée refusée où qu'elle soit dans le texte, jamais recopiée ;
    - caractères invisibles refusés ;
    - 50 clés par instance (sous verrou consultatif), 20 par serveur.
  - **Transaction :** l'association et la ligne `sent` sont écrites dans la même transaction. L'ordre est signé et envoyé après le commit ; s'il ne part pas, l'ancienne association est restaurée.
  - **Déroulé :** une revue approuvée, puis une finition. Les deux commits ont été fusionnés en un seul parce que gitleaks scanne l'historique : le premier commit contenait des en-têtes factices de clé privée dans les tests.

- 2026-12-09 (claude) — v0.2 T15 intégrée (9454327..8c49269, PR #17, CI entièrement verte). C'est la page Serveurs du panneau, avec une entrée de navigation vers `/servers`.
  - **Liste des serveurs :**
    - pour chaque serveur : état, adresse (« local » pour une adresse de boucle locale) et badge « agent à mettre à jour » ;
    - les champs que l'agent déclare sont affichés en texte dans `<bdi>`, avec la mention « déclaré par l'agent ».
  - **Ajout d'un serveur (propriétaire) :**
    - étapes : nom, puis confirmation (step-up), puis commande à copier avec compte à rebours, puis sondage toutes les 2 s ;
    - la fermeture demande confirmation tant que le jeton est valide ;
    - le sondage continue pendant `connecting` au-delà de l'échéance, et s'arrête au plus tard à l'échéance + 605 s ;
    - le jeton et le mot de passe restent dans l'état de la fenêtre : jamais de stockage, d'URL ni de cache de mutation.
  - **Revues :** trois tours, dont une régression R1 (sondage arrêté pendant `connecting`) corrigée au tour 2.
  - **CI :** l'orchestrateur a corrigé un test e2e `shell.spec.ts` qui attendait encore « Serveurs » désactivé.

- 2026-12-09 (claude) — v0.2 T16 intégrée (f9e2931..6d18271, PR #18, CI entièrement verte).
  - **API :**
    - migration 0050 : `servers.ssh_keys_resync_at` est posé quand une clé est supprimée (sous verrou, `clock_timestamp`, serveurs non révoqués), puis effacé par un dépôt `done` demandé après la suppression ;
    - `Server.ssh_keys_status` et `ssh_keys_resync` sont exposés.
  - **Panneau, page `/servers/$serverId` :**
    - actions avec step-up et historique, libellés « rapporté par le serveur », « sans réponse », « refusé par la politique du serveur », « renouvellement demandé » ;
    - serveur local : aucune action. Révocation et mot de passe root : propriétaire seulement ;
    - mot de passe root lu par un appel direct `no-store`, hors TanStack. En cas d'erreur, nouvel essai avec délai croissant pendant 10 min. Fermer la fenêtre demande une confirmation. « Afficher le mot de passe » reste disponible dans l'historique pour le demandeur.
  - **Panneau, onglet « Clés SSH » :**
    - paire de clés générée dans le navigateur (`sshKeygen.ts` : Ed25519, ou P-256 en repli), clé privée en PKCS#8 jamais envoyée ;
    - second téléchargement possible, case « J'ai bien enregistré la clé privée » obligatoire ;
    - indicateur « désynchronisé » et serveurs à resynchroniser.
  - **Autres :** variante `danger` du Button (contraste 5,6:1).
  - **Revue et CI :** deux tours de revue. Le job `apparmor-syntax` a été relancé une fois à cause d'un miroir Ubuntu en cours de synchronisation.

- 2026-12-09 (claude) — v0.2 T17 intégrée (4fa52ca..720cfd3, PR #19, CI entièrement verte). Avec elle, la **tranche 1 « serveurs distants » est terminée** : T01 à T17.
  - **Documentation :**
    - `docs/operations/serveurs.md` : lien, ajout, politique root, mises à jour, clés SSH, mot de passe root, clé des ordres, révocation, dépannage ;
    - modèle de menaces, §3.6 : STRIDE et risques R14 à R21 ;
    - exigences : 10 remplies, 4 ouvertes ;
    - `screens.md` : écrans serveurs marqués « branché ».
  - **Correctifs issus de la revue de sécurité de la tranche :**
    - création d'un jeton → 409 `ops_signer_unavailable` si la clé des ordres manque (avant le step-up) ;
    - rôle propriétaire revérifié à la lecture du mot de passe root ;
    - libellé « refusé par le serveur » ;
    - lien Serveurs de la vue d'ensemble.
  - **Fuzz :** graines v7/v8 dans `crates/proto/fuzz/seeds/decode/`, générées et vérifiées par `fuzz_seeds_v7_v8_are_current`.
  - **Suite complète :** `cargo test --workspace` 1836 verts, vitest 582, e2e et responsive verts, clippy, deny et audit OK. Revue approuvée au premier tour.

- 2026-12-09 (claude) — Tranche 2, P01 intégrée (19ceeb5..447a311, PR #20, CI verte, 2 tours de revue).
  - **Migration 0051 (uniquement des ajouts) :**
    - `environments` : `server_id`, `branch`, `moving_from`, `move_started_at`, `created_by` ;
    - `servers` : `public_ipv4` et `public_ipv6`, qui doivent être des adresses d'hôte ;
    - nouvelles tables `environment_removals` et `environment_leftovers` ;
    - toutes les contraintes sont nommées ;
    - la règle SQL des branches est alignée sur `validate::branch`.
  - **Rattrapage :** voir decisions.md.
  - **Tests :** `migration_0051` passe (8/8).

- 2026-12-09 (claude) — Tranche 2, P02 intégrée (373f5b6..e54beea, PR #21, CI 27/27, revue approuvée en 2 tours).
  - **Nouveau module `domain/environments.rs` :**
    - création d'environnements : 10 au plus, branche unique, serveur ni révoqué ni en drainage ;
    - copie des services et des variables publiques ; secrets copiés seulement sur option, rechiffrés ;
    - `placed_server` et `default_server` (avec verrou `FOR SHARE`).
  - **IP publiques :** celles du serveur local sont relevées au démarrage ; celle d'enrôlement est enregistrée après `verify_issued`.
  - **Nouveaux projets :** la production est placée dès sa création.
  - **Dépendance :** ecdsa 0.17.1 (3d1952f), la version 0.17.0 ayant été retirée de crates.io.
  - **Suivis reportés :**
    - dans le plan : tâche 6 (plafond des secrets) et tâche 8 (IP qui revient, `ip_not_public`) ;
    - bug `healthcheck_path` de la migration 0013 noté dans problemes.md.

- 2026-12-10 (claude) — Tranche 2, P03 intégrée (jusqu'à 10f4481, PR #22, CI 27/27, revue en 2 tours).
  - **Déploiements placés :** `start_next` passe par `placed_server` et ne se replie jamais sur un autre serveur ; `pick_server` est supprimé.
  - **Refus 409 :** `server_offline`, `server_revoked`, `no_server` et `rollback_other_server` (voir decisions.md).
  - **Webhook :** une tâche par environnement dont la branche correspond, clé `{delivery}:{project}:{environment}`.
  - **Redémarrage :** `Target::Environment`.
  - **Suivis :** reportés dans le plan (tâches 6 et 7).

- 2026-12-10 (claude) — Tranche 2 : P04 intégrée (jusqu'à 76244bc, PR #23). CI 27/27, revue approuvée en 2 tours.
  - **Routes :** une table de routes par serveur. Pendant un déplacement, le nouveau serveur ne prend la route qu'après un succès postérieur à `move_started_at` (`SUCCEEDED_ON_TARGET`), et ce succès déclenche l'envoi d'`ApplyRoutes`.
  - **Domaine généré :** un par environnement, `<env>.<projet>.<ip>.sslip.io`.
  - **DNS :** vérifié contre le serveur de l'environnement. Pendant un déplacement, un DNS qui vise encore l'ancien serveur, même en partie, reste « en attente ».
  - **Certificats :**
    - émis par le serveur de placement, jamais par un serveur révoqué (bug corrigé au passage) ;
    - `wait_route` avant l'émission.
  - **API :** paramètre `?environment=` ; codes 409 `no_node_ip` et `no_server`.
  - **Plan :** précisions ajoutées pour les tâches 6 et 8, en-tête corrigé.

- 2026-12-10 (claude) — Tranche 2, P05 intégrée (jusqu'à 533f18b, PR #24, CI 27/27). Revue : tour 1 et tour 2 approuvés, tour 3 relu par l'orchestrateur.
  - **Protocole v8 :**
    - `ControlToAgent::RemoveEnvironment { project_id, environment_id, purge_volumes, deployments }` (rang 21, `min_version` 8, au plus 1024 déploiements) ;
    - `AgentToControl::EnvironmentRemoved` (rang 11).
  - **Agent :**
    - `remove_environment` ne retire que ce qui appartient à l'environnement, et les volumes seulement sur purge (D6) ;
    - liste de déploiements vérifiée identifiant par identifiant ;
    - un seul retrait à la fois, opérations de l'environnement refusées pendant le retrait ;
    - état local v8 avec la colonne `environment_id`.
  - **Suivis :** reportés dans le plan (tâches 6 et 8).

- 2026-12-10 (claude) — Tranche 2, P06 intégrée (24498fa..c90c85d, PR #25, CI 27/27, revue en 2 tours).
  - **Routes :** API des environnements, `GET` et `POST /api/projects/{id}/environments`, `PATCH .../{env}` pour la branche.
  - **Droits :** D5 ; la copie des secrets exige `Variables:Admin` et passe par l'audit (D3).
  - **Création :**
    - `check_caps` vérifié dans la même transaction, 422 en cas de dépassement ;
    - domaine généré, puis `push_routes` ;
    - identifiant tiré à nouveau tant que son préfixe Compose est pris.
  - **Lectures :** elles n'écrivent plus en base (`SERVER_OR_LOCAL`).
  - **Push :** la branche est portée par la charge utile, et le push est sérialisé avec le changement de branche (`FOR SHARE` sur le projet).
  - **Branche de production :** 409 `branch_in_use` si elle est déjà prise par un autre environnement.
  - **Corrections faites par l'orchestrateur :**
    - CodeQL : mot de passe de test généré à l'exécution (c90c85d) ;
    - dépendance p521 0.14.1 (c59c0c3).
  - **Revue :** l'alerte « Security Weaken » venait des essais par neutralisation demandés au relecteur. Le worktree a été vérifié propre et `_target/p06r` supprimé.

- 2026-12-10 (claude) — Tranche 2 : P07 intégrée (7ab9442..b849103, PR #26, CI 27/27). La revue a approuvé, et le tour 2 court a été relu par l'orchestrateur.
  - **Paramètres d'environnement :** `?env=` sur overview, services, restart et redeploy, production par défaut ; `?environment=` sur `GET /api/deployments`.
  - **Erreurs :** 404 `environment_not_found`.
  - **Statut :** le statut d'un projet est celui de sa production, et chaque environnement a désormais son propre statut.
  - **Push ignoré :** enregistré comme ligne `cancelled`, exclue des statistiques par `deployments::LAUNCHED`.
  - **Dates :** `started_at` est désormais en millisecondes.
  - **Décision :** les deploy hooks auront une colonne `environment_id`, fixée à la création du hook (tâche 13).

- 2026-12-10 (claude) — Tranche 2 : P08 intégrée (96b1d4f..45f3e2b, PR #27, CI 27/27, revue en 3 tours).
  - **Gestes :** déplacement en deux temps (démarrer, terminer, annuler) et suppression d'un environnement ; Projects admin, step-up, précontrôle sans consommer d'essai, audit.
  - **Serveurs :** IP publiques modifiables (422 `ip_not_public`), `GET /api/servers/{id}/environments`, révocation refusée (409 `server_has_environments`) par l'API et la CLI.
  - **Migration 0052** (additive) : `environment_removals` (liste figée, nom, `merged`), `servers.public_ip_edited_at`.
  - **Revue :** I1 puis I2 (ordres et lectures visaient le serveur abandonné après une annulation) corrigés par `environments::served()`.
  - **Orchestrateur :** lettre 0.11.26 sur main (3d5bf39, RUSTSEC-2026-0665 à 0669) ; branche rebasée.
  - **Suivis :** reportés dans le plan (tâches 12 et 13).

- 2026-12-10 (claude) — Tranche 2 : P09 intégrée (fec6c46, PR #28, CI 27/27, revue approuvée au premier tour).
  - **Proxy :** `CIPHERA_PROXY_PANEL_REDIRECT` (`on` par défaut, `off`, toute autre valeur refusée au démarrage) ; avec `off`, un hôte IP reçoit le 404 sobre sans `Location`.
  - **Nœud :** drop-in `ciphera-proxy.service.d/10-node.conf` (root 0644) posé par `install.sh` et l'updater (exigé dans l'archive d'un nœud, remis au retour arrière), retiré par `uninstall.sh`.
  - **Tests :** les tests du proxy ne compilent que sous Unix ; vérifiés par la CI Linux (PR brouillon), `join.sh` dans `install-docker`.
  - **Suivis :** reportés dans le plan (tâche 13).

- 2026-12-10 (claude) — Tranche 2 : P10 intégrée (d2fc8eb..f9a5fa9, PR #29, CI 27/27, revue : un seul point, shellcheck, corrigé par l'orchestrateur).
  - **Enrôlement :** sans clé des ordres, `503 enroll_unavailable` avant toute lecture du jeton (aucun oracle) ; `ciphera admin create-join-token` refuse (`ops_signer_unavailable`).
  - **Agent :** `MissingOpsKey` avant toute écriture ; `ops.pub` et `server-id` toujours réécrits de façon atomique ; en root, compte `ciphera-agent` exigé et chown obligatoire ; `CIPHERA_AGENT_TRUST_DIR` ignorée en root.
  - **install.sh :** `--join-file` (contrôles sur le descripteur ouvert, effacé une fois la chaîne reconnue, jamais un fichier refusé), `--join-prompt`, avertissement pour `--join <chaîne>`, `--join=` refusé, trace `set -x` coupée.
  - **Suivis couverts :** T09 (compte, chown), T10 (`--join-prompt`, `--join-file`, `set +x`, `--join=`), T17, m1, T12. Restants reportés dans le plan (tâches 11 et 13).

- 2026-12-10 (claude) — Tranche 2 : P11 intégrée (a36db89..2cf29d9, PR #30, CI 27/27, revue en 2 tours).
  - **Panneau :** sélecteur d'environnement (pastilles en déplacement, hors ligne, drainage, révoqué, sans serveur), choix dans l'URL `?env=` suivi par tous les onglets (Services et Journaux compris), les actions et les clés de cache.
  - **Nouvel environnement :** nom, branche, serveur (indisponibles grisés avec la raison), copie des réglages, copie des secrets réservée à admin et propriétaire, secrets à fournir après création. Choix du serveur dans « Nouveau projet ».
  - **API :** `ProjectSummary.environments` (additif) ; onglets Tous / Production / Staging / autres dans la liste des projets.
  - **Jonction :** `enroll.rs` produit `command` en `--join-prompt`, sans la chaîne (restée dans `join`).
  - **Revue :** I1 (aucun test ne vérifiait que Redémarrer et Redéployer visent l'environnement choisi) corrigé. Suivis reportés dans le plan (tâches 12 et 13).

- 2026-12-10 (claude) — Tranche 2 : P12 intégrée (87a9f3c..b6a43a4, PR #31, CI 27/27, revue en 2 tours). Le premier implémenteur a été coupé trois fois par le réseau ; un second a repris son ébauche.
  - **Panneau :** onglet « Environnements » (branche, Déplacer et Supprimer réservés à admin et propriétaire, pas de Supprimer pour production, nom exact, case volumes décochée), bandeau de déplacement (Terminer, Annuler, Annuler le déploiement), page serveur (environnements hébergés, IP publiques, refus de révocation détaillé).
  - **API :** `GET /api/projects/{id}/environments/{env}/move` (`MoveStatus`, `MoveDns`), résolution DNS bornée (20 noms, 6 s), 409 `not_moving` sans résolution.
  - **Droits :** `canAdministerServers` (propriétaire, admin, ops) reprend `Servers:Admin` pour le formulaire des IP.
  - **Revue :** I1 (environnement visé par Déplacer, Terminer et Annuler non testé) corrigé. Suivis reportés dans le plan (tâche 13).

- 2026-12-10 (claude) — Tranche 2 : P13b intégrée (bc8995d..6693f7b, PR #32, CI 27/27, revue approuvée au premier tour).
  - **Droits :** `serverRights` remplace `canAdministerServers`, aligné route par route sur `matrix.rs` (ops : PATCH, actions, clés SSH ; propriétaire seul : jetons, révocation, mot de passe root, dépôt des clés).
  - **Déploiements :** Redéployer et Relancer visent l'environnement de la ligne ; la garde « déjà en cours » ne compte que cet environnement.
  - **Divers :** `ops_signer_unavailable` expliqué dans `AddServerModal` ; filtre d'environnement de la liste dans l'URL ; mock MSW avec rôle de session.
  - **Suivis (P13c) :** test du correctif « chaîne vide » (`useDeploymentActions.ts:84`), test de navigation des incidents, `replace: true` sur les onglets de la liste, mock des serveurs sans rôle, 9 fichiers de tests à délais fixes.

- 2026-12-11 (claude) — Tranche 2 : P13a intégrée (PR #34, CI 27/27, revue en 2 tours, puis 2 corrections de tests). La PR #33 a été fermée par erreur : la fusion a échoué (main avait avancé) et le nettoyage enchaîné a supprimé la branche ; branche restaurée depuis son commit, rebasée, nouvelle PR.
  - **Deploy hooks par environnement :** migration 0053 (`deploy_hooks.environment_id`, production pour les hooks existants) ; environnement fixé à la création, jamais par l'URL ni le corps ; supprimés explicitement (et nommés dans l'audit `environment.delete`) avec leur environnement.
  - **Domaine généré par environnement :** PATCH avec `?environment=` ; jamais recréé si l'hôte ne change pas ; certificat immédiat seulement en fin de déplacement (step-up).
  - **`GET .../move` :** cache de 10 s (résultats complets seulement) et plafond global de 64 résolutions ; le permis est rendu au vrai retour de `getaddrinfo` (`spawn_blocking`).
  - **Installeur :** `--join-file` n'ouvre plus qu'en lecture (`exec 8<`, aucune création), chaque dossier du chemin doit être à root seul (sticky admis avec un fichier de root) ; root détecté par `geteuid` ; chemin du drop-in du nœud factorisé.
  - **Revue :** I1 (régression P10 : `exec 8<>` créait un fichier de root), I2 (ACME immédiat répétable), I3 (plafond DNS), I4 (hooks supprimés sans trace) corrigés.
  - **Leçon :** séparer la fusion du nettoyage ; ne supprimer une branche qu'après avoir vérifié que main la contient.


- 2026-12-11 (claude) — Tranche 2 : P13c intégrée (00f3e4c..07999d6, PR #35, CI 27/27, implémentation en 3 tours, revue puis re-revue approuvée). **TRANCHE 2 TERMINÉE.**
  - **Docs :** ADR 0005 (placement des environnements), `docs/operations/environnements.md`, modèle de menaces §3.7 (R22–R29), `docs/security/revue-v0.2-tranche-2.md` (6 constats faibles ou informatifs F1–F6, aucun critique ni important), `CHANGELOG.md` (seul changelog du produit ; `changements.md` est le registre de la mémoire), mises à jour d'`exigences.md`, `serveurs.md`, `screens.md`.
  - **F2 :** step-up (mot de passe + second facteur) sur le changement d'IP publique d'un serveur ; refus de fond (dont nom déjà pris) avant le mot de passe ; échec audité `server.public_ip.failure` ; panneau par `useStepUp`.
  - **F1 :** `GET /api/projects/{id}/variables/globals?env=` (`Variables:Read`, compteurs seulement, `no-store`) ; « Nouvel environnement » annonce les globales qui ciblent le nom saisi.
  - **Suivis P13b :** test « chaîne vide », filtre de la liste, tests `--join-file` par lien de dossier et chemin relatif.
  - **Revue :** I1 (ADR qui disait « sans step-up ») et M1–M3, M5, M6 corrigés au tour 3 ; M4 et M7 notés dans `problemes.md`.

- 2026-12-11 (claude) — Hook mémoire passé à Kosmos 3.2.2, `.agents/hooks.lock.json` régénéré, anciens tests du hook retirés : `security-kit verify` à 0 ❌. Avant cela, Kosmos 3.2.1 et 3.2.2 publiés (PR duckysface/kosmos #1 et #2) pour reprendre les protections de l'ancien hook (clé minisign, jetons GitLab, sujet d'une note). Disque de Podman compacté (77 → 11,9 Go, mode sparse retiré).

- 2026-12-15 (claude) — Tranche 3 (bases managées) : plan écrit (18 tâches, D1–D18), relu deux fois par un agent indépendant (1 critique, 15 importants, puis 3 importants, tous corrigés ; réseau de la base au moindre privilège). Exécution par sous-agents à partir de la tâche 1.

- 2027-01-01 (claude) — PR #39 intégrée : js-yaml 4.3.3 et @redocly/openapi-core 1.34.25 (avis GHSA-2xrw-5p2q-h55j publié le 2026-12-31, bloquait `npm audit` de la CI). Q01 : correctifs CI (CodeQL, verrou du fuzz) et I1 de la revue (noms de rôle `public` et `none` réservés, D17 complété) ; Q01 rebasée sur `main`. Q02 et Q03 en cours en parallèle.

- 2027-01-01 (claude) — Q01 intégrée (PR #38) : catalogue des moteurs, noms (D17 avec `public` et `none`), `connection_url`, 8 images épinglées. Revue indépendante : I1 corrigé ; mineurs notés dans `problemes.md`.

- 2027-01-01 (claude) — Q03 intégrée (PR #41) : protocole v8, ordres `EnsureDatabase`/`RemoveDatabase`/`DatabaseOp` et rapports, `DeploySpec.database_networks` (trame v7 identique si vide), graines du fuzz. Revue : I1 corrigé (le fil ne contrôle que la forme du nom, `valid_name_shape`) ; I2–I4 reportés aux tâches 4, 7, 9 et 12 (voir `problemes.md`).

- 2027-01-01 (claude) — Q02 intégrée (PR #40) : migration 0054 (`databases`, `database_ops`, liens), domaine `databases` (store, scellement `seal_bound`, D10, D15). Revue : APPROUVÉ ; mineurs dans `problemes.md`.

- 2027-01-01 (claude) — Q04 intégrée (PR #42) : socle des bases côté agent (réseau interne `cphd*`, secrets déposés en tar 0400, vérificateur SCRAM, état local v9, pare-feu) et moteur PostgreSQL ; I2 et I4 de la revue Q03 corrigés. Revue : 2 tours, APPROUVÉ. Tests Docker réels (`database_it`) verts en CI au premier passage.

- 2027-01-01 (claude) — PR #44 intégrée : e2e-golden-path ne dépend plus de 127.0.0.2:443 libre (échec intermittent 3 fois sur ~15). Vu aussi une panne passagère de Docker Hub (502 sur auth.docker.io) dans `agent-docker`, réglée par une relance.

- 2027-01-01 (claude) — Q09 intégrée (PR #43) : envoi des ordres des bases (`ops.rs`, `push_locked` en `FOR SHARE`), rotation adoptée à l'accusé avec réécriture et redéploiement, cycle de vie (409 au déplacement et à la révocation, D10, suppression de l'organisation), marque « retirée » côté agent contre un `ensure` tardif. Revue : 2 tours (I1 base recréée après suppression, I2 ancien mot de passe rétabli pendant une rotation), APPROUVÉ. Plan, tâche 7 : le rejeu d'un `op_id` déjà `ok` réapplique l'instruction.

- 2027-01-01 (claude) — Q05 intégrée (PR #46) : MySQL, MariaDB, MongoDB et Redis côté agent. Revue : 2 tours (I1 compte admin MongoDB joignable si l'initialisation s'interrompt), APPROUVÉ ; gardes « prête » qui exigent une initialisation complète, capacités réduites, télémétrie de mongosh coupée, X Plugin de MySQL coupé, stdin attaché seulement s'il n'est pas vide.

- 2027-01-01 (claude) — Q06 intégrée (PR #45) : applications simples et services Compose de l'environnement lié sur le réseau de la base (`extra_networks`, `join_databases`, priorité du réseau `default`), empreinte inchangée sans base, politique Compose (`ciphera-db-*` refusé, point refusé au build et seulement avec une base au déploiement). Revue : 2 tours (I1 régression des redéploiements avec un point, I2 restauration qui rebranchait une base déliée), APPROUVÉ ; un vrai bug trouvé par le test Docker (conteneur laissé si le démarrage échoue) corrigé.

- 2027-01-01 (claude) — Q10 intégrée (PR #47) : ressource `Databases` dans la matrice des droits (D1), routes liste, moteurs, détail, création (202), stockage, redémarrage, mise à jour d'image et suppression (nom exact puis step-up). Revue : APPROUVÉ ; I1 (audit écrit après le geste) à corriger au début de Q11.

- 2027-01-01 (claude) — Q11 intégrée (PR #50) : `POST /api/databases/{id}/credentials` (Databases:Write + step-up, compte application seul, no-store, Zeroizing), `POST …/rotate` (202, 409 `op_pending`), `PUT …/replicas` (PostgreSQL, 3 au plus) ; suivis Q10 I1 (audits dans la transaction du geste), M1, M3, M4 corrigés. Revue : APPROUVÉ, mineurs notés dans problemes.md.

- 2027-01-01 (claude) — Q07 intégrée (PR #48) : rotation des mots de passe et redémarrage des bases côté agent (tentative inscrite avant l'instruction, marque `secrets_stale` persistée, code 3 de psql = refus certain, 3 redémarrages par heure au plus, état local v10). Revue : 2 tours (I1 rejeu d'un `op_id` à issue inconnue, I2 secrets non redéposés, I3 refus certain), APPROUVÉ.

- 2027-01-01 (claude) — Q14 intégrée (PR #49) : détection des bases attendues par moteur (`connectors/github/database_detect.rs`, Compose, `.env.example`/`.sample`/`.template`, `ENV`/`ARG` du Dockerfile), route `GET /api/git/providers/github/env-analysis` (Projects:Write, `.env` jamais lu, bornes 64/256 Kio), refus D18 en aperçu. Revue : 2 tours (I1 service de base au moteur inconnu, I2 même `DATABASE_URL` pour deux bases), APPROUVÉ.

- 2027-01-01 (claude) — Q12 intégrée (PR #51) : `PUT`/`DELETE /api/databases/{id}/link` et option `link` à la création (`domain/databases/link.rs`), variable gérée scellée et protégée (API, import `.env`, copie d'environnement, garde SQL), réécrite à l'adoption d'une rotation, 8 liens au plus, `database_networks` dans le DeploySpec, `agent_outdated` pour un agent v7 ; suivi M1 de Q11 (descellement avant commit). Revue : APPROUVÉ.

- 2027-01-01 (claude) — Q08 intégrée (PR #52) : réplicas en lecture PostgreSQL côté agent (copie `pg_basebackup` avec slot, 999:999 sans capacité, `.pgpass` 0400, `pg_hba` qui refuse le compte de réplication hors flux, garde « prêt » = attente + flux WAL), N → M idempotent, entretien du primaire à chaque ordre (slots alignés, slot perdu reconstruit, pg_hba réécrit), primaire signalé avant les réplicas. Revue : 3 tours (I1 slots orphelins, I2 attente sous verrou, I3 volume réutilisé avec un slot neuf), APPROUVÉ ; `database_it` vert en CI.

- 2027-01-01 (claude) — Q16 intégrée (PR #53) : page `/databases` du panneau (compteurs, puces par moteur avec Redis, tableau, détail, carte Connexion URI/CLI/.env avec révélation par step-up en mémoire du composant seulement, rotation, réplicas, lien, stockage, suppression), nouvelle base, droits selon `matrix.rs`, D15 pendant une opération. Revue : APPROUVÉ, 6 mineurs corrigés (révélation après annulation, effacement à la rotation, crédits du logo, ARIA) ; un échec CI révélait un vrai défaut (effacement dépendant du cache), corrigé par une `key` sur la carte. Higgsfield non utilisé (charte sans illustration).

- 2027-01-01 (claude) — Q13 intégrée (PR #54) : un déploiement attend sa base liée encore `creating` (`domain/databases/readiness.rs`, reprise persistée dans `jobs` toutes les 30 s, relance immédiate au passage `running`, échec de la file au passage `failed`, borne de 10 min) ; suivis Q12 M1 (verrou des environnements dans `delete_project`), M2 (mot de passe seul masqué et compté dans les plafonds), M3 (erreur journalisée si la réécriture n'écrit rien). Revue : APPROUVÉ.

- 2027-01-01 (claude) — Q15 intégrée (PR #55) : `NewProject.databases[]` (5 au plus) crée chaque base et la relie à `production` dans la transaction du projet (SAVEPOINT pour réessayer le nom, audits `auto: true`), réponse `201 ProjectCreated`, codes `no_server` et `database_variable_conflict`, premier déploiement qui attend la base. Revue : APPROUVÉ.

- 2027-01-01 (claude) — Q17 intégrée (PR #56) : l'assistant « Nouveau projet » propose les bases attendues (Compose ou `env-analysis`), case « J'utilise ma propre base », mode « Connecter à l'existant » en Compose, variables liées facultatives (M14), aperçu D18 ; variable gérée « Fournie par la base » sans Modifier ni Supprimer, `managed_by_database` à l'import, `not_copied_managed`, environnement lié non déplaçable, ancre `/databases?open=<uuid>`. Revue : APPROUVÉ, 7 mineurs corrigés.

- 2027-01-01 (claude) — Q18a intégrée (PR #57) : empreintes des images, liste fixe des messages d'état, renvoi des ordres non accusés et clôture après 24 h (migration 0055), `POST /api/databases/{id}/ops/retry` et bouton « Relancer », suivis Q07/Q11/Q13. Revue : 2 tours, I1 (ordre clos renvoyé) corrigé par verrou à l'envoi, APPROUVÉ.

- 2027-01-01 (claude) — Q18b intégrée (PR #58) : ADR 0006 bases managées, `docs/operations/bases.md`, modèle de menaces § 3.8 et risques R62 à R73, exigences, écrans, revue de la tranche (squelette). Revue de sécurité finale Q18c faite (skills du kit) : 0 critique/haute/moyenne, 5 basses, 3 notes ; S1 (variable gérée en argument de build) et S2 (alias `-rN` en collision) en correction dans Q18c.

- 2027-01-01 (claude) — Q18c (branche `v02t3/Q18c`) : S1 corrigé (variable gérée jamais confirmée comme argument de build, `409 variable_managed_by_database`, jamais déchiffrée pour le build), S2 corrigé (noms de base en `-r<chiffres>` réservés à la création et dans le panneau, nom automatique qui évite cette forme, contrôle sur le fil inchangé) ; doc de Q18b corrigée (`bases.md`, `compose.md`, ADR 0006 D17, § 3.8 du modèle de menaces, revue de la tranche terminée) ; tests « Processeur sans AVX » adaptés.

- 2027-01-02 (claude) — Q18c intégrée (PR #59) : S1 (variable gérée jamais argument de build, `409 variable_managed_by_database`), S2 (noms `-rN` réservés), revue de la tranche marquée terminée. Relecture : APPROUVÉ (2 mineurs en suivi). Suite complète sur main : fmt, clippy, deny, audit OK, 1035 tests + `server_ops` relancé seul OK (base partagée). TRANCHE 3 TERMINÉE.

- 2027-01-02 (claude) — Release v0.1.5 préparée (PR #60 : version 0.1.5, CHANGELOG depuis v0.1.4, protocole v8 publié) ; tag annoté `v0.1.5` poussé sur 3776f05. Le run Release attend l'approbation des environnements `release` puis `github-pages` par les relecteurs.

- 2027-01-02 (claude) — Tranche 4 (sauvegardes et restauration) : plan écrit, 16 tâches B01–B16, choix D1–D18 (signature S3 dans le plan de contrôle et URL présignées pour les nœuds, age par serveur et clé de secours, dump logique par moteur, volumes par l'archive Docker, planification par serveur, restauration vérifiée en deux passes après une sauvegarde de sécurité, protocole v9, migration 0056). Reprend les suivis S3, S5 et R69. Branche `v02t4/plan`.

- 2027-01-02 (claude, v02t4-B01) — B01 : `shared::backups` (fréquences, fournisseurs, sortes de jeux, limites D14, manifeste `cphb1`, clés d'objet, endpoint S3, bucket, région, préfixe, Supabase, ordre des versions), image auxiliaire busybox 1.36.1 épinglée (`deploy/backup/helper.digest`), table d'adresses déplacée dans `shared::net` et réutilisée par `mail.rs`. Branche `v02t4/B01`.

- 2027-01-02 (claude, v02t4-B01) — B01, corrections après revue : I1 (hôtes numériques WHATWG), I2 (feature `backups-manifest`, le fuzz de `proto` ne tire plus `serde_json`), M1 (préfixes de transition IPv6 refusés), M2 (`http` seulement vers une IP privée), M3 (table SMTP figée), manifeste et buckets durcis.

- 2027-01-02 (claude) — B01 intégrée (PR #61) : `shared::backups` (feature `backups`, manifeste `cphb1` derrière `backups-manifest` pour garder `proto` sans `serde_json`), garde d'endpoint S3 (hôtes numériques WHATWG, préfixes de transition IPv6, `http` réservé au privé), `shared::net` commun avec le SMTP, image busybox épinglée. Revue : 2 tours (I1 hôtes hexadécimaux, I2 fuzz-proto), APPROUVÉ. Note : doc `::ffff:0:0/96` de `ip_allowed`/`is_transition` à corriger en B04.

- 2027-01-02 (claude, v02t4-B02) — B02 : migration 0056 (destinations versionnées, clés age par serveur, clé de secours, planification, interrupteurs, jeux, éléments, restaurations, `databases.backups_enabled`), domaine `backups` (destinations scellées en écriture seule, `lock_server`, `purge_retired`, clés et clé de secours, planification par défaut, cibles), étiquettes scellées. Branche `v02t4/B02`.

- 2027-01-02 (claude, v02t4-B02) — B02, corrections après revue : rebase sur main (B01 intégrée) ; tests ajoutés (indice à 12 caractères, clés remplacées en place, préréglage Supabase, restauration en cours qui bloque le retrait, verrou tenu jusqu'au commit) ; fonctions verrouillantes sur `Transaction` ; contraintes (échéance ⇔ jeu planifié, compteurs positifs) et index ajoutés à 0056 ; `targets` limité aux bases en marche et au serveur local pour les environnements sans serveur ; Supabase en style de chemin ; `updated_by` au retrait.

- 2027-01-02 (claude) — B02 intégrée (PR #63) : migration 0056 (destinations S3 scellées, versionnées, en écriture seule ; clés age par serveur, clé de secours ; planification ; jeux, éléments, restaurations), domaine `domain/backups` sous `lock_server` en transaction. Revue : 2 tours (tests de sécurité manquants, transaction imposée, contraintes et index), APPROUVÉ.

- 2027-01-02 (claude, v02t4-B03) — B03 : protocole v9 (`PROTO_VERSION` 9, `MIN_PROTO_VERSION` 6). Ordres `StartBackup`, `BackupPartUrls`, `StartRestore`, `CancelRun`, `RestoreUrl` (rangs 25 à 29, `min_version` 9) ; rapports `BackupPartsWanted`, `RunProgress`, `BackupFinished`, `RestoreFinished`, `RestoreUrlWanted` (rangs 15 à 19) ; `PresignedUrl` (Debug et Display réduits à `https://<hôte>/…`), `RestoreSpec` (identité en `EnvValue`) ; messages fixes `proto::backup_messages` (17 + `UNKNOWN`) ; 14 graines de fuzz v9. Branche `v02t4/B03`.

- 2027-01-02 (claude, v02t4-B03) — B03, corrections après revue : I1 (`PresignedUrl` validée par `shared::backups::parse_endpoint` : hôtes numériques WHATWG, `%`, `\`, `[::1]`, `http` seulement vers une IP privée), M1 (`checked(allow_private) -> CheckedUrl`, seul accès en clair), M3 (version attendue `^[0-9]+(\.[0-9]+)*$`), N9 (URL forgée lue puis refusée, `Display` « <URL invalide> »).

- 2027-01-02 — B03 (protocole v9, ordres et rapports des sauvegardes) intégrée : PR #62, ff 52a7fb9, CI 27/27, revue tour 2 approuvée ; suivis M2/N2/N3/N6/N7/N8 recopiés dans problemes.md.
- 2027-01-02 (claude, v02t4-B05) — B05 : flux chiffré de l'agent (`backup::pipeline` : zstd 3 puis age, parties de 32 Mio, deux en mémoire au plus, lecture vérifiée en taille, SHA-256 et dernier bloc, zstd borné à 8 Mio de fenêtre), envoi et lecture par URL présignées (`backup::transfer` : garde d'adresse et épinglage, sans proxy ni redirection, deux URL d'avance, redemandées après 60 s, `If-Match`), travaux un à la fois (`backup::Backups`, trait `Sources` pour B06 et B07), routage des ordres v9 dans `main.rs`. Branche `v02t4/B05`.
- 2027-01-02 (claude, v02t4-B05) — B05, corrections après revue de la PR #64 : fin de session → `Backups::cancel_current` (I1), doublon de `run_id` ignoré (M6), fenêtres zstd 24/27 testées (M1), TLS 1.2 et 1.3 vers les stockages (M2), en-tête age borné à 16 Kio et lu tamponné (M3), tests du proxy et du disque en processus enfant (M4, M5), annulation et arrêt précoce pendant `apply` testés (M7) ; suivis I1(b), N1, N3, N4 dans problemes.md.

- 2027-01-02 — B05 (flux de sauvegarde chiffré de l'agent, URL présignées) intégrée : PR #64, ff a7f9808, CI 27/27, revue tour 2 approuvée (I1 annulation à la fin de session ; suivi ferme B08 dans problemes.md). Note B16 : toute fin de session annule le travail en cours, y compris une reconnexion de routine.
- 2027-01-02 (claude, v02t4-B04) — B04 : client S3 du plan de contrôle (`domain/backups/s3.rs`, `rusty-s3` 0.13.0 avec aws-lc-rs) : URL présignées des parties (15 min) et de lecture (60 min), multipart, `head`, suppression unitaire et par préfixe bornée, test de destination ; garde d'adresse à la résolution avec épinglage, ni proxy ni redirection, corps bornés, erreurs à textes fixes. Job CI `s3-it` contre SeaweedFS 4.60 épinglé. Doc `::ffff:0:0:0/96` corrigée dans `shared`. Branche `v02t4/B04`.
- 2027-01-02 (claude, v02t4-B04) — B04 corrections après revue (PR #65) : rebase sur main (B03, B05) ; suppression typée `delete_server`/`delete_set` avec filtre de forme des clés et bilan `Purge` ; `check_key` sous `<préfixe>ciphera/` sans `.`/`..` ; signature des requêtes 900 s et erreur `Expired` distincte ; `proto::PresignedUrl` et `PartEtag` dans l'API, `MAX_UPLOAD_ID_LEN` 512 ; messages d'assertion sans secret (CodeQL). Suivis dans `problemes.md`.

