# Écrans — contrat de production

Chaque écran existant est **porté et branché, jamais redessiné**.
- **Source** : la maquette d'origine, dans `prototypes/dashboard/`.
- **Route** : la route TanStack Router dans `web/src/routes/`.
- **Écran porté** : il vit dans `web/src/features/<domaine>/`.
- **Endpoints** : préfixe `/api` (REST Axum), décrits par `crates/api-types` (utoipa → OpenAPI).

**Statuts :**
- `static` : maquette sans données ;
- `mock` : données factices en dur ;
- `porté` : en TSX sur MSW ;
- `branché` : sur l'API réelle.

**Rôles** : `owner` › `admin` › `ops` / `developer` › `viewer`, plus un périmètre par projet.

**Règles transverses :**
- Re-auth + MFA pour les actions sensibles : reset root, révélation d'identifiants, création de jeton, restauration, suppression d'organisation, terminal. En v0.2 tranche 3, la révélation des identifiants d'une base et sa suppression passent par `StepUpModal` (`POST /api/databases/:id/credentials`, `DELETE /api/databases/:id`). En v0.1, le step-up (mot de passe + second facteur, `StepUpModal`) protège la suppression de l'organisation, la création d'un deploy hook et la prolongation de son expiration, les réglages SMTP et les changements d'équipe privilégiés (invitation, changement de rôle, retrait, lien de réinitialisation et remise à zéro du second facteur d'un membre, R56).
- Secrets toujours en écriture seule.
- Aucun CDN en production : d3-geo, world-atlas, lucide et les drapeaux sont embarqués.

## Shell et transverse

| Écran | Source | Route / vue cible | Statut | Données | Endpoint(s) | Rôle | Action prod |
|---|---|---|---|---|---|---|---|
| Shell (sidebar, header, ⌘B) | `index.html`, `AppSidebar.jsx`, `DashboardHeader.jsx` | `routes/__root.tsx` + `routes/_app.tsx` | branché (Task 12 : /api/me, déconnexion) | nav, badges, utilisateur | `GET /api/me`, SSE `/api/events` | viewer+ | adapter : if/else → routes, localStorage → URL |
| Sélecteur d'espace | `Workspace.jsx` | `features/workspace/WorkspaceSwitcher.tsx` | mock | espaces, logo, couleurs | `GET/POST/PATCH /api/workspaces` | owner/admin | adapter : window.* → contexte |
| Centre de notifications | `Notifications.jsx` | `features/notifications/NotificationsBell.tsx` | mock | notifications lu/non lu | `GET/PATCH /api/notifications`, SSE | tous | brancher |
| 404 | `404.html` | `__root.tsx` › `notFoundComponent` | branché (Task 9) | — | — | public | porter |

## Authentification et installation

| Écran | Source | Route / vue cible | Statut | Données | Endpoint(s) | Rôle | Action prod |
|---|---|---|---|---|---|---|---|
| Connexion (+ mot de passe oublié) | `login.html` | `features/auth/LoginFlow.tsx (routes/_auth/login.tsx)` | branché (Task 12 ; mot de passe oublié Task 16, réinitialisation sur routes/_auth/reset.$token.tsx) | e-mail, mot de passe, se souvenir | `POST /api/auth/login`, `POST /api/auth/password/forgot` | public | porter (login, register et 2fa sont **un seul composant** : à fusionner) |
| Inscription | `register.html` | `routes/_auth/register.tsx` | branché (Task 15 ; fermée par défaut, nom et e-mail seulement, mot de passe choisi en confirmant le lien reçu avant la première connexion, voir verify-email.$token.tsx ; acceptation d'invitation sur routes/_auth/invite.$token.tsx) | nom, e-mail, mot de passe | `POST /api/auth/register` | public si activée | porter ; ⚠️ politique d'inscription à décider (ouverte ou invitation seule) |
| Vérification 2FA | `2fa.html` | `routes/_auth/2fa.tsx` | branché | TOTP, passkey, code de secours, appareil de confiance 30 j | `POST /api/auth/mfa/verify`, `POST /api/auth/webauthn/assert/{options,verify}`, `POST /api/auth/recovery-code` | mfa_pending | porter ; remplacer « Simuler la validation » par webauthn-rs |
| Assistant d'installation | `install.html` | `routes/_setup/setup.tsx` | branché (Task 11) | prérequis, admin, organisation, domaine/Tailscale | `GET /api/setup/status`, `POST /api/setup/checks`, `POST /api/setup/complete` | jeton de setup à usage unique | porter ; route verrouillée dès qu'un admin existe |

## Pilotage

| Écran | Source | Route / vue cible | Statut | Données | Endpoint(s) | Rôle | Action prod |
|---|---|---|---|---|---|---|---|
| Vue d'ensemble | `Pages2.jsx#OverviewV2` | `routes/_app/index.tsx` → `features/overview/` | branché (Task 31 ; requêtes, latence p95 et taux d'erreur en état vide, sans source de données en v0.1) | à traiter, KPI, graphe 30 j, déploiements récents, charge serveurs | `GET /api/overview?period=` | viewer+ | adapter (extraire de Pages2) + brancher |
| Déploiements (global) | `Pages2.jsx#DeploymentsPage` | `routes/_app/deployments.tsx` | branché (Task 25) | liste tous projets | `GET /api/deployments` | viewer+ | brancher ; factoriser la ligne avec ProjectDeployments |
| Monitoring | `Pages2.jsx#MonitoringV2` (+ `Monitoring.jsx` pour MultiChart, top conteneurs, stockage) | `routes/_app/monitoring.tsx` → `features/monitoring/` | branché (R65 ; alertes et seuils hors périmètre) | CPU/RAM/disque/trafic, conteneurs (dont services Compose), stockage, direct | `GET /api/metrics?server=&project=&range=`, `GET /api/ws/metrics?server=` (WebSocket) ; plus tard `GET/PUT /api/alerts[/rules]` | viewer+ | voir `docs/operations/monitoring.md` |

## Projets

| Écran | Source | Route / vue cible | Statut | Données | Endpoint(s) | Rôle | Action prod |
|---|---|---|---|---|---|---|---|
| Liste des projets | `Pages2.jsx#ProjectsListV2` | `routes/_app/projects/index.tsx` | branché (Task 22 ; v0.2 tranche 2, P11, P13b, P13c : onglets d'environnement Tous / Production / Staging / autres quand un projet en a plusieurs, filtre dans l'URL `?env=` qui remplace l'entrée d'historique, nom inconnu retiré de l'URL ; environnements de chaque projet dans la ligne) | projets, env, statut | `GET /api/projects`, `GET /api/git/providers/:p/repos` | viewer+ | brancher |
| Nouveau projet | `Projects.jsx#NewProjectModal` | `features/projects/NewProjectModal.tsx` | branché (v0.2 tranche 3, Q17 : bloc « Base de données » par base attendue (`expected_databases` de l'analyse Compose, ou `env-analysis` pour un Dockerfile ou Railpack), moteur à choisir s'il est deviné, version, case « J'utilise ma propre base » (décochée par défaut, cochée en « Connecter à l'existant », cochée et grisée sans `Databases:Write` + `Variables:Write`), variables liées facultatives, liste « Bases créées » à la fin, nom de service Compose à point signalé (D18) ; v0.2 tranche 2, P11 : choix du serveur de la production, serveurs révoqués ou en drainage grisés avec la raison ; Task 22 ; GitLab, Gitea, Bitbucket et URL Git + clé de déploiement désactivés avec un badge v0.2, décision du 2026-11-23) | source Git/image, build Railpack/Dockerfile/Compose | `POST /api/projects` (`databases[]`, réponse `201 ProjectCreated`), `GET /api/git/providers/github/env-analysis` | developer+ | brancher ; ajouter l'état « échec de build » |
| Détail projet (onglets) | `Projects.jsx#ProjectDetail` | `routes/_app/projects/$projectId.tsx` (+ routes enfants) | branché (Task 22 ; v0.2 tranche 2, P11 et P12 : **sélecteur d'environnement** dans l'en-tête (pastilles en déplacement, hors ligne, drainage, révoqué, sans serveur ; choix dans l'URL `?env=` suivi par tous les onglets, les actions et les clés de cache), « Nouvel environnement » (nom, branche, serveur, copie des réglages, secrets à fournir ; copie des secrets réservée à admin et propriétaire ; avertissement quand des variables globales ciblent déjà le nom saisi, compteurs seulement ; après la création, « Variables fournies par une base » liste les variables gérées non copiées, `not_copied_managed`, v0.2 tranche 3), **bandeau de déplacement** sur toutes les pages du projet (déploiement sur le nouveau serveur, DNS de chaque domaine, Terminer avec case volumes décochée, Annuler, Annuler le déploiement)) | en-tête, Visiter/Redémarrer/Redéployer, Supprimer (owner/admin : nom à taper, case « Supprimer aussi les volumes (données) » décochée) | `GET/PATCH/DELETE /api/projects/:id`, `POST /api/projects/:id/{restart,redeploy}` | périmètre projet | adapter : onglets → routes enfants |
| › Aperçu / Services | `ProjectOverview.jsx` | `$projectId/index.tsx`, `$projectId/services.tsx` | branché (Task 28 ; sparklines vides jusqu'à la Task 31, terminal et réplicas désactivés en v0.2) | prod actuelle, sparklines, services, réplicas | `GET /api/projects/:id/overview`, `/services[/:sid]`, `POST …/services/:sid/{restart,stop,scale}` | developer+ | brancher |
| › Déploiements | `ProjectDeployments.jsx` | `$projectId/deployments.tsx` | branché (Task 25 ; logs live Task 26) | timeline, pipeline 6 étapes, logs live | `GET /api/deployments?project=`, `POST /api/projects/:id/deployments`, `POST /api/deployments/:id/{cancel,rollback}`, WS logs | developer+ | brancher |
| › Logs | `ProjectLogs.jsx` | `$projectId/logs.tsx` | branché (Task 26) | lignes par conteneur, niveaux | `GET /api/projects/:id/logs`, WS `/api/ws/logs` | viewer+ | brancher |
| › Variables | `ProjectVariables.jsx` | `$projectId/variables.tsx` | branché (Task 29 ; v0.2 tranche 2 : variables de l'environnement choisi, secrets « à fournir » après une création sans copie ; v0.2 tranche 3, Q17 : variable gérée « Fournie par la base <nom> » avec lien vers `/databases?open=<id>`, ni Modifier ni Supprimer, absente du mode `.env`, avertissement `managed_by_database` à l'import ; lecteur : la liste n'est pas demandée, l'onglet explique le refus) | clés, env, secrets | `GET/PUT /api/projects/:id/variables`, `PUT …/variables/bulk` | developer+ | brancher ; secrets jamais renvoyés |
| › Domaines | `ProjectDomains.jsx` + `ProjectCloudflare.jsx` (garde) | `$projectId/domains.tsx` | branché (v0.2 tranche 2, P04, P07, P13a : domaines de l'environnement choisi, DNS vérifié contre les IP du serveur de l'environnement, domaine généré `<env>.<projet>.<ip>.sslip.io` activable par environnement ; Task 30 ; Cloudflare annoncé v0.2 ; 20 domaines par projet et 100 par instance, badge « HTTP, non chiffré » tant qu'aucun certificat n'est servi, R38) | domaines, DNS, SSL, redirection 308 | `/api/domains…`, `/api/connectors/cloudflare…` | developer+ | brancher ; ACME via le proxy |
| › Git | `ProjectGit.jsx` | `$projectId/git.tsx` | partiel (v0.2 tranche 2, P13a : deploy hooks par environnement, choisi à la création, jamais par l'URL ; supprimés avec leur environnement ; Task 27 : branche, répertoire racine, chemins surveillés, deploy hooks (jeton par en-tête `X-Ciphera-Hook-Token`, expiration 90 jours par défaut, création et prolongation avec step-up, R37/R38), redémarrage ; aperçus, commentaires de PR, secret de webhook et livraisons récentes désactivés ; webhook générique Gitea/GitLab en v0.2) | dépôt, branches, webhook HMAC, deploy hooks | `/api/projects/:id/webhook…`, `/deploy-hooks`, `POST /v1/webhooks/:provider/:projectId`, `POST /v1/hooks/deploy/:hookId` | admin / developer+ | brancher |
| › Environnements | — (écran nouveau, v0.2 tranche 2) | `$projectId/environments.tsx` → `features/environments/EnvironmentsTab.tsx` | branché (P12 ; `docs/operations/environnements.md` ; v0.2 tranche 3, Q17 : pour un environnement relié à une base, « Déplacer » remplacé par « Reliée à la base <nom> : une base reste sur son serveur. Déliez-la avant de déplacer cet environnement. » avec un lien vers la base, `409 environment_has_database` expliqué) | nom, serveur, branche modifiable, domaines, dernier déploiement, volumes restés sur un ancien serveur ; Déplacer (choix du serveur, encadré « l'ancien continue à servir, les volumes ne sont pas copiés », step-up) ; Supprimer (nom exact, case volumes décochée, deploy hooks supprimés annoncés, step-up ; absent pour production) | `GET/POST /api/projects/:id/environments`, `PATCH/DELETE …/environments/:env`, `POST/GET/DELETE …/environments/:env/move`, `POST …/move/finish` | viewer+ (lecture), developer+ (création, branche), admin/owner (déplacer, supprimer) | fait ; Déplacer et Supprimer masqués pour developer, ops et viewer |

## Ressources

| Écran | Source | Route / vue cible | Statut | Données | Endpoint(s) | Rôle | Action prod |
|---|---|---|---|---|---|---|---|
| Serveurs (+ clés SSH) | `ServersPage.jsx` | `routes/_app/servers/index.tsx` | branché (v0.2 tranche 2, P13b : droits alignés sur `matrix.rs` par `serverRights` ; v0.2 tranche 1, tâches 15 et 16 ; globe non porté faute de position ; « agent à mettre à jour », « clés SSH désynchronisées ») | liste, état, adresse, système déclaré par l'agent, clés SSH de l'instance | `GET /api/servers[?revoked=true]`, `GET/POST /api/ssh-keys`, `DELETE /api/ssh-keys/:id` (step-up) | viewer+ / ops (clés : ops) | fait ; génération de clé via WebCrypto (Ed25519, repli ECDSA P-256), clé privée jamais envoyée |
| Ajouter un serveur | `Servers.jsx#AddServerModal` | `features/servers/AddServerModal.tsx` | branché (v0.2 tranche 2, P11 et P13b : commande en `--join-prompt` et chaîne de jonction affichée à part, chacune avec son bouton de copie ; refus `ops_signer_unavailable` expliqué ; v0.2 tranche 1, tâche 15 ; `docs/adr/0004-enrolement-des-agents.md`, `docs/operations/serveurs.md`) | nom, step-up, commande `install.sh --join` à usage unique valable 1 h, états en attente / connexion / ajouté / expiré | `POST /api/servers/join-tokens`, sondage `GET /api/servers/join-tokens/:id` toutes les 2 s (pas de SSE) | owner | fait ; lien fermé (`409 link_not_reachable` …) expliqué avec renvoi au guide |
| Gérer un serveur | `ServerManage.jsx` | `routes/_app/servers/$serverId.tsx` | branché (v0.2 tranche 3, Q16 : **nombre de bases** du serveur avec un lien vers Bases de données, révocation refusée tant qu'il porte des bases, `409 server_has_databases` expliqué ; v0.2 tranche 2, P12 et P13b : **environnements hébergés** (lien vers chacun, départs en cours), **IP publiques** modifiables (propriétaire, admin, ops ; serveurs distants ; mot de passe + second facteur ; `422 ip_not_public` expliqué), refus de révocation qui liste les environnements à déplacer ; v0.2 tranche 1, tâche 16 ; serveur local sans révocation, drainage, renommage ni actions root) | informations, métriques, actions avec historique (« rapporté par le serveur »), drainage, révocation, clés SSH du serveur, mot de passe root affiché une fois | `GET/PATCH/DELETE /api/servers/:id`, `GET/POST /api/servers/:id/ops`, `GET /api/servers/:id/ops/:opId`, `PUT /api/servers/:id/ssh-keys` | ops/admin (révocation, clés, mot de passe root : owner) | fait ; step-up (mot de passe + second facteur) sur chaque action |
| › Pare-feu / Malware | `ServerSecurity.jsx` | `$serverId/security.tsx` | mock | règles nftables, scans, quarantaine | `/api/servers/:id/firewall…`, `/api/servers/:id/malware/…` | ops/admin | brancher via **actions typées** de `crates/proto` |
| › Sauvegardes | `Backups.jsx` | `$serverId/backups.tsx` | mock | destination S3/Supabase, rétention | `/api/servers/:id/backups`, `PUT …/backup-target`, `POST /api/backups/:id/restore` | ops/admin | brancher ; retirer le stockage des clés S3 en localStorage |
| Terminal | `Terminal.jsx` | `features/servers/TerminalModal.tsx` | simulé | session PTY | WS `/api/ws/terminal` (via l'agent) | owner/admin | porter selon l'**ADR 0002** : xterm.js, terminal désactivable, re-auth + MFA, session auditée |
| Conteneurs | `Docker.jsx` | `routes/_app/containers.tsx` | mock | stacks, images, volumes | `/api/servers/:id/{containers,images,volumes}`, `POST …/docker/prune` | viewer+ / ops | brancher (bollard côté agent) |
| Bases de données | `Databases.jsx` | `routes/_app/databases.tsx` → `features/databases/` | branché (v0.2 tranche 3, Q16 et Q17 ; `docs/operations/bases.md`, ADR 0006 : Redis à la place de CouchDB (D3) ; carte Sauvegardes sans interrupteur actif, bouton Console retiré, Requêtes/s à « — » (D14) ; ancre `?open=<uuid>` qui déplie une base) | moteurs, versions, serveur, stockage indicatif (barre à 70 et 85 %), connexions sur le plafond du moteur (nombre seul pour MongoDB), lien projet/environnement et variable gérée, réplicas PostgreSQL, opération en attente, mise à jour disponible ; carte Connexion (URI, CLI, `.env`) avec mot de passe masqué, « Afficher » par `StepUpModal`, clair 60 s au plus, effacé au repli, quand une opération attend et après une rotation ; Régénérer le mot de passe (confirmation, coupure des nouvelles connexions annoncée) <!-- Q18a --> ; « Relancer » une opération en attente depuis plus de 3 min (Q18a) <!-- /Q18a --> ; Supprimer (nom exact, step-up, « aucune sauvegarde ») | `GET/POST /api/databases`, `GET /api/databases/engines`, `GET/PATCH/DELETE /api/databases/:id`, `POST …/:id/{restart,update,rotate,credentials}`, `PUT …/:id/replicas`, `PUT/DELETE …/:id/link` <!-- Q18a -->, `POST …/:id/ops/retry` <!-- /Q18a --> | viewer+ (lecture), developer/ops (écriture, révélation avec step-up), developer+ sans ops (relier, délier : `Variables:Write` en plus), admin/owner (suppression) | fait ; révélation en `POST` (D13, un `GET` ne porte pas le step-up) ; identifiants de toutes les bases révélables par un rôle d'écriture jusqu'au périmètre par projet (tranche 6, R30) |
| Domaines (global) | `DomainsPage.jsx` | `routes/_app/domains.tsx` | mock | domaines, zones DNS, SSL | `/api/domains…`, `/api/dns/zones/:zone/records` | developer+ / admin | brancher |

## Plateforme et réglages

| Écran | Source | Route / vue cible | Statut | Données | Endpoint(s) | Rôle | Action prod |
|---|---|---|---|---|---|---|---|
| Sécurité | `Security.jsx` | `routes/_app/security.tsx` | mock | carte d'attaques, flux, règles IP | `GET /api/security/{stats,events}`, `/api/security/ip-rules`, SSE | ops/admin | brancher ; d3 + countries-110m embarqués |
| Connecteurs | `Connectors.jsx#ConnectorsPageV2` | `routes/_app/connectors.tsx` | partiel (carte GitHub, Task 23) | GitHub, Cloudflare, CrowdSec, Supabase, SMTP, OpenAI, Anthropic, Groq, OpenRouter | `/api/connectors…` (OAuth côté serveur) | admin | brancher ; retirer les tokens stockés en localStorage |
| Variables globales | `GlobalVariables.jsx` | `routes/_app/variables.tsx` | branché (Task 29) | portée env × projets, .env | `/api/variables…`, `/import`, `/export` | admin | brancher ; export sans les secrets |
| Équipe | `Team.jsx#MembersTab` | `routes/_app/settings/$section.tsx` (section `team`) | branché (membres, invitations) ; rôles/audit v0.2 | membres, rôle, 2FA, activité, invitations en attente ; onglets Rôles et Journal désactivés | `/api/team/members…`, `/api/team/invitations…` (v0.2 : `/api/team/roles`, `GET /api/audit`) | admin/owner | branché ; lien affiché une seule fois ; actions limitées au rang |
| Clés API / agents | `ApiPage.jsx` | `routes/_app/api-keys.tsx` | mock | jetons à permissions, MCP, CLI | `GET/POST/DELETE /api/tokens` | tous (limité à ses droits) | brancher ; jeton affiché une seule fois |
| Webhooks sortants | `Pages3.jsx#WebhooksPage` | `routes/_app/webhooks.tsx` | mock | URL, événements, livraisons | `/api/webhooks…` | admin | brancher ; favicons sans google.com/s2 |
| Raccourcis | `Pages3.jsx#ShortcutsPage` | `routes/_app/shortcuts.tsx` | static | — | — | tous | porter |
| Documentation | `Pages3.jsx#DocsPage` | `routes/_app/docs.tsx` | ébauche | guides | — | tous | adapter |
| Paramètres | `Pages2.jsx#SettingsV2` (+ `ResourcePage.jsx#SecretModal`) | `routes/_app/settings/$section.tsx` | branché (Task 32 ; SSO, transfert, VPN, Cloudflare et aperçus désactivés en v0.2) | général, domaine du panel + Tailscale, 404, déploiements, notifications (SMTP : lecture seule pour l'admin, « Réservé au propriétaire »), domaine du panneau avec option HSTS des sous-domaines (confirmation, R51), sécurité de l'organisation, zone de danger (v0.2 tranche 3 : la suppression de l'organisation annonce que les bases managées sont supprimées, sans sauvegarde) | `/api/settings[/:section]`, `/api/settings/panel-domain/…`, `/api/settings/tailscale/connect`, `DELETE /api/organization` | admin/owner | découper par section ; **Licence et Plan/factures retirés** (100 % open source) ; SSO libre |
| Profil | `ProfilePage.jsx`, `ProfileSecurity.jsx`, `ProfileNotif.jsx` | `routes/_app/profile.tsx` (+ sécurité, notifications) | branché (Tasks 13, 14, 17 ; e-mails de déploiement et de certificats envoyés depuis le 2026-11-23) | infos, mot de passe, TOTP, passkeys, sessions | `/api/me…` | tous | brancher ; retirer le bloc sécurité redondant de ProfilePage |
| Avatar | `Avatar.jsx` | `features/profile/Avatar.tsx` | mock | upload, initiales | `PUT /api/me/avatar` | tous | adapter : galerie de personnages **retirée** (images supprimées), initiales + upload |
| Tickets | `Tickets.jsx` | `routes/_app/tickets.tsx` | mock | fil, statut, votes | `/api/tickets…` | tous | brancher |
| Ticket assisté par IA | `TicketAI.jsx` | `features/tickets/TicketAICompose.tsx` | mock | brouillon, pièces jointes | `POST /api/tickets/ai-draft` (streaming SSE) | tous (connecteur LLM requis) | adapter ; appel LLM via le serveur, filtrage des secrets, consentement |

## Legacy (gardé dans `prototypes/`, non porté)

`Overview.jsx` (remplacé par OverviewV2) · `Projects.jsx#ProjectsList` · `Servers.jsx#ServersList/ServerDetail` · `ResourcePage.jsx` (sauf SecretModal) · `pages.js` · `tweaks-panel.jsx`, `DashTweaks.jsx` (outillage de l'outil de design) · `vendor/ds-bundle.js` (contient une copie compilée périmée des écrans, écrasée au chargement par Babel).

## Écrans manquants (à dessiner avec les composants et tokens existants)

1. Nouveau mot de passe : cible du lien de réinitialisation, avec les cas jeton expiré ou invalide (`POST /api/auth/password/reset`).
2. Acceptation d'invitation, et première connexion avec mot de passe temporaire (changement forcé).
3. Enrôlement 2FA : QR TOTP, vérification et codes de secours, plus l'enregistrement d'une passkey.
4. ~~Vérification d'e-mail, si l'inscription est ouverte.~~ Fait : `features/auth/VerifyEmail.tsx` (`routes/_auth/verify-email.$token.tsx`), pour l'inscription ouverte (le mot de passe se choisit sur cet écran) et le changement d'adresse (`GET` puis `POST /api/auth/email-verification/{token}[/confirm]`). Paramètres › Équipe : badge « En attente » sur les comptes non confirmés, sans rôle modifiable ni lien de réinitialisation.
5. Onboarding après installation : connecter GitHub, ajouter un premier serveur, créer un premier projet.
6. Erreurs 500, API injoignable et session expirée.
7. Accès refusé (403) et états en lecture seule selon le rôle.
8. États de chargement (skeletons), absents presque partout.
9. Détail d'un déploiement avec une URL partageable (`/deployments/:id`).
10. Journal d'audit global.
11. Modale standard « jeton créé, copiez-le maintenant » (API, deploy hook, secret de webhook). (composant `TokenCreatedModal` créé en Task 27, utilisé pour les deploy hooks)
12. Maintenance et mise à jour de l'instance (version, changelog). Fait : carte « Version de Ciphera » de Paramètres › Général (`features/settings/sections/UpdateStatus.tsx`, `GET /api/system/version`) : version installée, dernière version publiée (`latest.json` signé ; « Non vérifiée » sinon), notes de version, avertissement si les métadonnées ont plus de 120 jours ; interrupteur « Vérifier les nouvelles versions » (`PATCH /api/settings/general { update_check }`, administrateur ; désactivé quand `CIPHERA_UPDATE_CHECK=0`) ; bouton « Mettre à jour vers vX.Y.Z » pour le propriétaire (`POST /api/system/update`, mot de passe redemandé), désactivé tant qu'une mise à jour est en cours. Attente plein écran rendue par le shell (`features/settings/update/UpdateHost.tsx`, au-dessus de toute page, reste du shell `inert`, focus gardé dans la carte) : toutes les 3 s, `GET /api/health` et `GET /api/system/update-status` (étape écrite par l'updater) ; étapes affichées (Téléchargement, Vérification, Sauvegarde, Installation, Redémarrage, Vérification de stabilité) dans une seule région `role="status"` ; succès seulement sur `done` (écran de fin puis rechargement), échec sur `rolled_back` ou `refused` avec la cause, « le serveur ne répond pas encore » après 5 min sans réponse avec un bouton pour réessayer ; repli sur la version servie si l'updater n'écrit pas d'avancement (jamais de conclusion « rien n'a été modifié » avant 35 min). Reprise après un rechargement (`update_status` non final et récent) ou dans un second onglet (BroadcastChannel). Pastille « Mise à jour » dans la barre latérale et sur l'onglet « Plus » de la barre mobile (administrateurs) vers Paramètres › Général quand une version plus récente est publiée.
13. Recherche globale ⌘K (le bouton existe mais ne fait rien).
14. Détail d'une alerte et gestion des règles d'alerte.

## Composants à créer au portage (copiés-collés dans les maquettes)

- Menu contextuel « ⋯ » : 7 copies.
- Carte KPI : 8.
- Barre de progression / jauge : 6 + 2.
- Sparkline : 4.
- Bouton copier : 3.
- Avatar : 3.
- Formulaire de connexion : 3.
- Toast : 2.

Ils vont dans `web/src/design-system/components/` :
- `overlay/Menu` ;
- `overlay/Toast` ;
- `data/Tile` ;
- `data/Spark` ;
- `data/Bar` ;
- `core/CopyButton` ;
- `core/Avatar`.

État au 2026-11-21 : tous créés en TSX et exportés par `@/design-system` (Menu, Toast, CopyButton, Avatar : Task 3 ; Tile, Spark, Bar : Task 4). Le skeleton de chargement est fourni par `DataTable loading` (écran manquant 8, partiel).
