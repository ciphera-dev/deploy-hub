# Exigences de sécurité

Intentions : dashboard, backend. Source : `references/stacks.md` + écrans du design.

## dashboard

- [ ] Mots de passe hachés en Argon2id (jamais MD5/SHA) — ASVS V2.4.1
- [ ] Session en cookie `HttpOnly; Secure; SameSite=Strict`, rotation de l'identifiant au login — ASVS V3.2.1, V3.4.1–3
- [ ] MFA TOTP (obligatoire pour les admins) — ASVS V2.8
- [ ] Rôles admin/utilisateur vérifiés côté serveur sur chaque route et chaque requête (contrôle d'accès objet par objet) — ASVS V4.1.1, V4.2.1
- [ ] Rate limiting (tower-governor) + verrouillage progressif du compte — ASVS V2.2.1
- [ ] Limites du second facteur, de la ré-authentification et de la connexion — ASVS V2.2.1, V2.8 :
  - TOTP : 5 échecs par compte en 15 min et 20 en 24 h, comptés pour les seules tentatives TOTP ; le plafond de 24 h n'est remis à zéro que par une réinitialisation (ou un changement) du mot de passe, jamais par une connexion réussie ;
  - passkey et code de secours : 5 échecs par session et 20 par IP en 15 min, sans lien avec les échecs TOTP du compte ;
  - ré-authentification d'une session complète : 5 échecs par session en 15 min, sans lien avec les autres sessions ;
  - connexion : un seul calcul Argon2 en vol par compte (les autres reçoivent 429 `busy`), et au-delà de 10 échecs de mot de passe en 15 min sur le compte, un délai de 1 à 30 s par tentative, sans blocage (le titulaire garde la passkey) ;
  - session en attente du second facteur : expire après 10 min.
- [ ] Jeton CSRF sur toute requête d'écriture — ASVS V4.2.2
- [ ] En-têtes de sécurité (CSP, HSTS, X-Content-Type-Options, Referrer-Policy) — ASVS V14.4
- [ ] Journal d'audit : connexions, échecs, actions admin (sans mot de passe ni donnée personnelle) — ASVS V7.1.1, V7.2.1
- [ ] Supabase si choisi : RLS activé sur toutes les tables exposées, clé service_role jamais côté client — ASVS V4.1.1

## backend

- [ ] Requêtes SQLx paramétrées uniquement (`query!` / `bind`) — ASVS V5.3.4
- [ ] Validation de chaque entrée (crate `validator`), taille max des corps de requête — ASVS V5.1.1
- [ ] JWT ≤ 15 min + refresh token en cookie HttpOnly avec rotation, ou sessions serveur — ASVS V3.5
- [ ] Rate limiting par IP et par compte — ASVS V2.2.1
- [ ] CORS : liste explicite d'origines — ASVS V14.5.3
- [ ] Secrets en variables d'environnement, `.env.example` sans valeurs — ASVS V2.10.4
- [ ] Erreurs génériques côté client, détails seulement dans les logs serveur — ASVS V7.4.1
- [ ] `cargo audit` + `npm audit` + Dependabot en CI — ASVS V14.2.1

## Exigences issues du design

- [ ] Écran de connexion détecté → anti brute-force, message d'erreur identique pour email inconnu / mauvais mot de passe
- [ ] Écran MFA détecté → codes TOTP à usage unique, codes de récupération hachés
- [ ] Upload détecté → type MIME vérifié côté serveur, taille max, stockage hors webroot, nom de fichier régénéré
- [ ] Paiement détecté → jamais de numéro de carte sur nos serveurs (Stripe Elements / Checkout), webhooks signés
- [ ] Rôles admin, user → matrice d'autorisations par endpoint, testée

## Endpoints à protéger

| Endpoint | Auth | Rôle | Validation | Rate limit |
|---|---|---|---|---|
| `GET /api/me` | oui | à définir | oui | standard |
| `POST /api/auth/login` | non | public | oui | strict |
| `POST /api/auth/logout` | oui | à définir | oui | standard |
| `POST /api/auth/mfa/setup` | oui | à définir | oui | standard |
| `POST /api/auth/mfa/verify` | oui | à définir | oui | standard |
| `POST /api/auth/refresh` | oui | à définir | oui | standard |
| `POST /api/auth/register` | non | public | oui | strict |

## Contrôle

- [ ] `python $SKILL/scripts/security_check.py scan <projet>` sans candidat ouvert
- [ ] Audit `security-audit` (Cloudflare) en mode guidance avant la mise en production
- [ ] En-têtes vérifiés sur l'environnement déployé

## Exigences propres à Ciphera (ajoutées le 2026-11-21)

### Agent de nœud et plan de contrôle
- [ ] L'agent accepte seulement les messages du schéma versionné `crates/proto`. Toute exécution arbitraire est refusée (ASVS V5, CWE-78). Le pare-feu et le scan malware passent par des actions typées, avec validation des ports, CIDR et chemins.
- [ ] mTLS obligatoire plan de contrôle ↔ agent :
  - certificats émis par la mini-PKI (`crates/pki`), rotation automatique ;
  - révocation à la suppression d'un serveur ;
  - le jeton d'enrôlement est à usage unique, expire en 1 h (décision de l'utilisateur du 2026-12-03, ADR 0004 ; 15 min auparavant) et n'est stocké que sous forme de hash.
  - État v0.1 : un seul agent, local ; révocation par `ciphera admin revoke-agent`, rotation de la CA par `ciphera admin rotate-ca`.
  - État v0.2 (en cours) : le lien écoute toujours `127.0.0.1` (agent local) ; l'administrateur peut l'ouvrir en plus avec `CIPHERA_AGENT_LINK_BIND` (adresse précise, `0.0.0.0` ou `::` ; nom, port, IPv4 mappée ou compatible, lien-local IPv6, diffusion et multicast refusés au démarrage avec la raison ; avertissement journalisé quand il est ouvert). Poignées de main bornées : 10 s, 32 en cours hors boucle locale dont 4 par source (IPv4 ou /64 IPv6), budget séparé pour la boucle locale ; 64 agents authentifiés au plus hors boucle locale. Enrôlement par jeton livré (tranche 1, `docs/adr/0004-enrolement-des-agents.md`) : la création d'un jeton est refusée tant que le lien reste en boucle locale ; exigences détaillées dans « Serveurs distants (v0.2, tranche 1) » plus bas.
- [ ] Terminal (ADR 0002) :
  - désactivé par défaut ;
  - réservé aux rôles owner/admin, avec re-auth + MFA ;
  - session enregistrée dans l'audit ;
  - expiration après inactivité ;
  - refusable par l'agent (`terminal = false`).
- [ ] Docker via bollard uniquement, aucune commande shell construite à partir d'entrées utilisateur. Les builds BuildKit tournent avec des secrets de build non persistés dans les couches.

### Serveurs distants (v0.2, tranche 1)

Revue de sécurité de la tranche (tâche 17, 2026-12-09) ; modèle de menaces : `docs/security/threat-model.md` § 3.6 ; exploitation : `docs/operations/serveurs.md`.

- [x] **Jeton de jonction** : propriétaire + step-up (ou root par `ciphera admin create-join-token`) ; 32 octets `SysRng`, SHA-256 en base, comparaison par index de hache, usage unique, 1 h, lié à la clé du premier agent ; rendu une seule fois (`no-store`), jamais journalisé ni audité en clair ; 10 en attente au plus ; refusé tant que le lien est en boucle locale, que l'IP annoncée est inutilisable ou hors de la famille du lien, ou que la clé des ordres manque (ASVS V2.10, V3.5 ; CWE-330, CWE-294).
- [x] **Route d'enrôlement** `POST /v1/agents/enroll` : 10 appels par minute et par IP avant lecture du corps, corps de 8 Kio au plus, champ inconnu refusé, budget de 60 échecs par minute pour l'instance, réponse 403 identique pour tout jeton inutilisable, CSR strictement validée, ni jeton ni CSR dans les journaux (ASVS V5.1, V7.1 ; CWE-307, CWE-203).
- [x] **Écoute 8443 réduite** quand l'accès direct est fermé : seule la route d'enrôlement, 404 ailleurs, ouverte seulement tant qu'un jeton peut aboutir, mêmes plafonds de connexions que l'accès direct.
- [x] **Invariant de l'enrôlement** : le signataire root n'émet qu'un certificat d'agent (`issue_agent_cert` : SAN `urn:ciphera:agent:<id>` du jeton, usage client, `CA:false`) ; jamais `ServerAuth`, jamais de SAN DNS ou IP ; registre root `ca/enrolled` (identifiant et clé jamais réutilisés).
- [x] **Épinglage** : l'agent n'envoie le jeton qu'au serveur dont la SPKI a le SHA-256 de la chaîne ; réponse vérifiée (certificat de sa clé, émis par la CA, bon serveur) avant toute écriture (ASVS V9.2.1 ; CWE-295).
- [x] **Lien public** : mTLS obligatoire, certificat d'agent non révoqué relu après inscription, Retry QUIC, budgets de poignées de main, version négociée, jamais un message plus récent que la version de l'agent (CWE-306, CWE-400).
- [x] **Actions root** : variantes typées à arguments fixes, ordres signés Ed25519 au moment de l'envoi (serveur visé, échéance 10 min, tolérance d'horloge 2 min), journal de rejeu root, politique root par serveur, une action à la fois, audit `server.op.<kind>`, issue `no_reply` après 35 min (ASVS V1.4, V4.1.3 ; CWE-78, CWE-294, CWE-862).
- [x] **Mot de passe root** : propriétaire + step-up ; généré sur le nœud (`SysRng`), jamais sur disque, en mémoire seulement côté panneau, rendu une seule fois au demandeur (lecture auditée), effacé après 10 min (ASVS V2.10, V8.3 ; CWE-312, CWE-532).
- [x] **Clés SSH** : même validation au panneau et sur le nœud (une ligne, aucune option, types sûrs, RSA ≥ 3072, 1024 octets), clé privée jamais acceptée ni recopiée, bloc délimité de `authorized_keys`, état du dernier dépôt et marqueur « à resynchroniser » ; génération dans le navigateur (WebCrypto), clé privée jamais envoyée (CWE-20, CWE-522).
- [x] **Données déclarées par l'agent** (`NodeInfo`) : nettoyées, affichées comme telles, jamais utilisées pour une autorisation, un chemin ou une commande (CWE-20).
- [ ] **Révocation cryptographique** (CRL ou certificats courts) : non faite, la révocation repose sur `servers.revoked_at` (threat-model R14).
- [ ] **Rotation de la clé des ordres** : non faite ; perte ou fuite = réenrôlement de chaque nœud (R17).
- [ ] **Résultats signés par le nœud** : non faits ; résultats « rapportés par le serveur » (R18).
- [x] **Chaîne de jonction hors de l'argv** (`install.sh --join-prompt`, `--join-file`) : fait en tranche 2 (P10, P11, P13a) ; la commande du panneau utilise `--join-prompt` ; `--join <chaîne>` reste accepté avec un avertissement (R15).

### Placement des environnements (v0.2, tranche 2)

Revue de sécurité de la tranche (P13c, 2026-12-11) ; décision : `docs/adr/0005-placement-des-environnements.md` ; modèle de menaces : `docs/security/threat-model.md` § 3.7 ; exploitation : `docs/operations/environnements.md`.

- [x] **Cloisonnement par serveur** : table des routes, certificats et variables résolues envoyés au seul serveur de l'environnement ; un domaine jamais déployé n'est servi que par le serveur de son environnement (ASVS V1.4, V4.1 ; CWE-668).
- [x] **Gestes de placement** (D5) : création et branche `Projects:Write` ; déplacement, fin, annulation et suppression `Projects:Admin` + step-up (mot de passe + second facteur), précontrôle sans consommer d'essai, audit de chaque geste et de chaque échec de confirmation ; matrice testée de bout en bout (ASVS V4.1.3, V4.2.1, V7.1 ; CWE-862, CWE-863).
- [x] **Secrets à la création d'un environnement** (D3) : non copiés par défaut, copie réservée à `Variables:Admin`, déchiffrés et rescellés côté serveur pour la nouvelle ligne, jamais renvoyés au navigateur, audit du seul nombre (ASVS V6.4, V8.3 ; CWE-200, CWE-312).
- [x] **Serveur visé par un déploiement** : jamais de repli sur un autre serveur ; refus explicites `server_offline` (action de l'utilisateur), `server_revoked`, `no_server`, `rollback_other_server` ; serveur révoqué ou en drainage refusé pour un nouvel environnement ; révocation refusée tant qu'un environnement y est placé (`server_has_environments`, contrôlé sous verrou) (CWE-284).
- [x] **Retrait d'un environnement** (protocole v8) : ordre typé, liste de déploiements bornée (1024) et vérifiée par l'agent, volumes seulement sur purge (D6, case décochée par défaut), accusé limité au serveur qui répond ; repli sans purge pour un agent v6/v7 (ASVS V5.1 ; CWE-20).
- [x] **Deploy hooks par environnement** : environnement fixé à la création, jamais par l'URL ni le corps ; clé étrangère composite dans le projet ; supprimés et audités avec leur environnement, sans secret dans l'audit (ASVS V4.2.1, V7.1 ; CWE-639, CWE-532).
- [x] **Résolution DNS bornée** (`GET …/move`) : 20 noms et 6 s par requête, cache de 10 s, plafond global de 64, permis rendu au retour réel de l'appel système, journaux sans nom ni adresse (ASVS V11.1.4 ; CWE-400, CWE-770).
- [x] **IP publiques des serveurs** : adresses non publiques refusées (privées, CGNAT, réservées, 6to4, Teredo, bancs d'essai, ORCHID), changement audité avec les anciennes valeurs (CWE-20).
- [x] **Fichier de jonction** (`--join-file`) : fichier de root 0600 au plus, 4 Kio au plus, pas un lien, dossiers réels du chemin à root seul, lecture seule, contrôles sur le descripteur, effacé seulement s'il garde son inode, jamais effacé s'il est refusé (ASVS V12.3 ; CWE-59, CWE-367).
- [x] **Step-up sur le changement d'IP publique d'un serveur** : mot de passe (+ second facteur), refus de fond avant le mot de passe sans consommer d'essai, échec audité `server.public_ip.failure` (R25).
- [ ] **Globales par nom d'environnement** : un environnement nouvellement créé reçoit les globales de sa portée, secrets compris, sans `Variables:Admin` (R24) : règle gardée ; « Nouvel environnement » l'annonce (compteurs seulement, jamais de clé ni de valeur), pas de garde.
- [ ] **Politique root fermée par défaut** : non faite (choix de l'utilisateur, tout permis par défaut) ; `--no-root-access-ops` à l'installation (R22).

### Bases managées (v0.2, tranche 3)

Décision : `docs/adr/0006-bases-de-donnees-managees.md` ; modèle de menaces : `docs/security/threat-model.md` § 3.8 ; exploitation : `docs/operations/bases.md` ; constats : `docs/security/revue-v0.2-tranche-3.md` (revue de sécurité de la tranche à faire : les cases cochées ci-dessous le sont d'après le code et les tests des tâches Q01 à Q18a).

- [x] **Identifiants après re-auth** (anti-objectif de la spec) : `POST /api/databases/{id}/credentials`, `Databases:Write` + step-up (mot de passe + second facteur), refus de fond sans consommer d'essai, compte application seul, descellement avant l'audit et le commit, réponse `no-store` ; audit `database.credentials.reveal` / `.failure` sans valeur (ASVS V2.8, V4.3.1, V8.3.1 ; CWE-306, CWE-525).
- [x] **Aucun mot de passe dans un journal** : ni `tracing` (plan de contrôle et agent, tests par capture au niveau `trace`), ni audit, ni `ApiError`, ni `Debug`, ni message d'état (liste fixe de l'agent), ni argv, environnement ou étiquette de conteneur ou d'exec ; journaux d'un projet masqués (URL gérée et mot de passe seul) (ASVS V7.1.1, V8.3.4 ; CWE-532, CWE-214).
- [x] **Secrets dans le conteneur** : fichiers 0400 déposés par l'API d'archive de Docker avant chaque démarrage, jamais en variable d'environnement, argument ou étiquette ; vérificateurs hachés quand le moteur le permet (SCRAM-SHA-256, `mysql_native_password`, `#sha256`) (ASVS V2.10.4, V6.4 ; CWE-312, CWE-526).
- [x] **Secrets scellés liés à leur ligne** : `SecretBox::seal_bound` avec `databases|<id>|<compte>` et `database_ops|<op>|password` ; URL de connexion en variable secrète gérée, ni modifiable ni supprimable à la main, jamais copiée vers un autre environnement (ASVS V6.2.1 ; CWE-311).
- [x] **Réseau au moindre privilège** (D9) : base seule sur un réseau interne sans sortie, pont fermé vers l'hôte, aucun port publié ; seul l'environnement lié le rejoint ; détachement à chaque état voulu et dès le délien ; `staging` ne joint jamais la base de `production` (ASVS V1.4.1, V14.3 ; CWE-668).
- [x] **Comptes administration fermés au réseau** : PostgreSQL, MySQL, MariaDB et MongoDB ; **sauf Redis** (R65) (ASVS V1.4.4 ; CWE-284).
- [x] **Détournement d'alias** (D18) : nom de service Compose à point refusé au build et au déploiement d'un environnement lié ; réseaux `ciphera-db-*` et alias `.db.internal` refusés dans un fichier Compose (CWE-350).
- [x] **Images épinglées** : catalogue compilé `dépôt:tag@sha256:<64 hex>`, image hors catalogue refusée par l'agent (ASVS V10.3.2, V14.2.4 ; CWE-494).
- [x] **Execs sans shell** : argv fixes, mots de passe sur l'entrée standard ou en fichiers déposés, sortie jamais journalisée ni remontée, délai borné (ASVS V5.3.8 ; CWE-78, CWE-88).
- [x] **Ordres et rapports bornés** (protocole v8) : noms, mots de passe et réplicas validés à la réception, refus à message fixe, rapports bornés par l'agent (ASVS V5.1 ; CWE-20).
- [x] **Rotation en deux temps** (D7) : mot de passe scellé sur l'opération, adopté à l'accusé `ok: true` seulement, `ok: false` = certainement pas appliqué, issue inconnue rejouée avec le même `op_id`, spec gelée pendant l'opération (D15) ; audit `database.rotate` et `.result` (ASVS V2.10.4 ; CWE-324).
- [x] **Droits** (D1) : ressource `Databases`, suppression `Admin` + step-up + nom exact, lien `Databases:Write` + `Variables:Write`, création à la détection avec les deux droits ; chaque route dans `MATRIX`, tests 403 nommés et test croisé par rôle (ASVS V4.1.3, V4.2.1 ; CWE-862, CWE-863).
- [x] **Cycle de vie** (D10) : supprimer un environnement ou un projet délie sans effacer ; déplacement d'un environnement lié et révocation d'un serveur porteur refusés ; serveur en drainage refusé ; suppression de la base annoncée sans sauvegarde (CWE-404).
- [x] **Borne des opérations sans accusé** (suivi Q07, Q18a) : renvoi à délai croissant sous le verrou de la ligne de l'opération, clôture en échec après 24 h (`reason: "no_ack"`), « Relancer » borné à une relance par 30 s de façon atomique et audité seulement s'il part ; messages de l'agent repris seulement s'ils sont dans la liste fixe partagée, sinon « Cause inconnue. » (CWE-400, CWE-117).
- [x] **Digests rafraîchis avant la release** (suivi Q01 M1, Q18a).
- [x] **Audits d'échec du step-up nommant la base** (suivi Q11 M2, Q18a) (ASVS V7.1.3).
- [ ] **Périmètre par projet** : **écart jusqu'à la tranche 6** : un développeur ou un ops (`Databases:Write`) peut révéler les identifiants de **toutes** les bases de l'instance, y compris celles des projets où il n'intervient pas, et relier une base libre à son environnement pour en obtenir l'URL sans step-up (R62, R63). Accroche : `databases::store::project_of` (ASVS V4.2.1 ; CWE-639).
- [ ] **Quota dur du stockage** : non fait, taille indicative seulement (R69).
- [ ] **Compte administration de Redis fermé au réseau** : impossible avec Redis (pas de filtre par adresse) ; borné par D9 (R65).
- [ ] **Réplication limitée aux réplicas** : la ligne `samenet` laisse les applications liées tenter une connexion de réplication (R66).
- [ ] **Écriture atomique de `pg_hba.conf`** : non faite (R68).
- [ ] **Droits limités du compte application prouvés sur un vrai moteur** : à ajouter à `database_it.rs` (R67).
- [ ] **Preuve de la rotation** : accusé rapporté par l'agent, non prouvé (R71).

### Secrets et données
- [ ] Variables secrètes, tokens de connecteurs, clés S3/Supabase, clé Tailscale : chiffrement enveloppe age côté serveur, **écriture seule** (l'API ne renvoie jamais la valeur), export `.env` sans les secrets.
- [ ] Jetons API `cph_*` stockés en hash (argon2/sha-256 + sel), affichés une seule fois. Préfixe et 4 derniers caractères seulement en liste, avec permissions, expiration et liste d'IP autorisées.
- [ ] Secrets de webhook (`whsec_*`) et URL de deploy hooks : rotation possible, comparaison à temps constant, signature HMAC SHA-256 vérifiée sur les webhooks Git entrants. État v0.1 : jeton de deploy hook lu dans l'en-tête `X-Ciphera-Hook-Token` (`?token=` déprécié), expiration de 90 jours par défaut (365 au plus).
- [ ] Données personnelles (profil, sessions avec IP et géolocalisation, audit) : minimisation, export et suppression (RGPD), rétention configurable des journaux d'accès et des IP d'attaquants.
- [ ] Le contenu des tickets envoyé à un LLM tiers passe par le serveur (clés jamais côté client), avec filtrage des secrets et consentement explicite.

### Authentification
- [ ] Le premier admin est créé par l'assistant d'installation, avec un jeton de setup à usage unique, en HTTPS / localhost / tunnel seulement. L'assistant est verrouillé ensuite.
- [ ] Inscription publique désactivée par défaut ; ajout des membres par invitation.
- [ ] WebAuthn (passkeys) + TOTP (seed chiffré) + codes de secours (hashés). 2FA obligatoire activable pour l'organisation, SSO SAML/OIDC sans licence.
- [ ] Re-auth + MFA pour : reset du mot de passe root, révélation des identifiants de base de données, création de jeton, restauration, suppression d'organisation, ouverture du terminal.
  - État v0.1 : step-up mot de passe + second facteur pour la suppression de l'organisation, la création d'un deploy hook et la prolongation de son expiration, la modification des réglages SMTP et les changements d'équipe privilégiés (invitation, changement de rôle, retrait d'un membre, lien de réinitialisation du mot de passe et remise à zéro du second facteur d'un membre, R56) ; chaque changement d'équipe est notifié aux autres propriétaires quand SMTP est configuré. Les autres actions de la liste n'existent pas encore en v0.1.
  - État v0.2 (tranche 1) : step-up aussi pour la création d'un jeton de jonction, la révocation d'un serveur, chaque action serveur (redémarrage, mises à jour, renouvellement du certificat, mot de passe root), le dépôt des clés SSH sur un serveur et la suppression d'une clé SSH de l'instance ; réservés au propriétaire : jeton de jonction, révocation, mot de passe root, dépôt des clés SSH.
  - État v0.2 (tranche 2) : step-up aussi pour déplacer un environnement, terminer ou annuler un déplacement et supprimer un environnement (admin et propriétaire).
  - État v0.2 (tranche 3) : step-up aussi pour la **révélation des identifiants d'une base** (`Databases:Write` : développeur, ops, admin, propriétaire) et la suppression d'une base (admin et propriétaire, nom exact en plus). La rotation du mot de passe d'une base ne révèle rien : confirmation dans le panneau et audit, sans step-up (D7).

### Livraison
- [ ] `install.sh` (ADR 0003) :
  - minisign obligatoire, puis SHA-256 ;
  - fonction `main` appelée à la dernière ligne, `--proto '=https' --tlsv1.2`, `mktemp` + `trap` ;
  - arrêt sans installer si une vérification échoue.
- [ ] Clé de signature des releases dans un environnement CI protégé, jamais dans le dépôt. Procédure de rotation et de révocation documentée (`docs/security/release-signing.md`).
- [ ] `latest.json` signé par la clé de release, avec une échéance (120 jours) ; vérifié par le plan de contrôle et l'updater ; re-signé chaque mois. Aucun mode test dans le script ni dans le binaire publiés.
- [ ] SPA servie avec CSP stricte, HSTS, `frame-ancestors 'none'` et sans aucune ressource tierce (CDN, polices, favicons).
- [ ] CI : `cargo audit`, `cargo deny`, `npm audit` / `osv-scanner`, `shellcheck`, `actionlint` et `npx design-to-dev ai-traces scan . --strict` avant chaque merge.

## Revue security-audit (guidance, étape 8, 2026-11-21)

Relecture de conception (pas encore de code), centrée sur les frontières de confiance. Chaque manque confirmé est reporté dans le plan `docs/superpowers/plans/2026-11-21-ciphera-v0.1.md`, avec son test.

- [ ] **Isolement réseau des apps** (Task 19, 25) : `ciphera-postgres` et `buildkitd` sur `ciphera-internal`, un réseau par projet, buildkitd en socket Unix seulement. *Risque évité : une app déployée lit la base du plan de contrôle ou pilote buildkitd.*
- [ ] **Politique Compose et BuildKit** (Task 24) : `privileged`, réseau/PID/IPC `host`, `cap_add`, `devices`, bind mounts, socket Docker et `ports` refusés ; entitlements BuildKit `security.insecure` et `network.host` refusés. *Risque évité : un rôle developer devient root sur le nœud, puis lit `age.key` et prend le contrôle de l'instance.*
- [ ] **Clone git** (Task 24) : `https://github.com/…` uniquement, `GIT_ALLOW_PROTOCOL=https`, `--no-recurse-submodules`. *Risque évité : `ext::`, `file://` et injection d'option.*
- [ ] **Unicité des hôtes** (Task 30) : un hôte appartient à un seul environnement de l'instance, et le domaine du panneau est réservé. *Risque évité : un projet capte le trafic d'un autre projet ou du panneau.*
- [ ] **Cookie `__Host-` et rotation de session** (Task 12). *Risque évité : une app sur un sous-domaine voisin pose ou écrase le cookie de session (cookie tossing), ou fixe la session.*
- [ ] **`X-Forwarded-For` de confiance** (Task 12, 31, 32) : lu seulement depuis le proxy local, et remplacé par le proxy. *Risque évité : contournement de la limitation de débit et de la liste d'IP autorisées.*
- [ ] **Anti-retour de version** (Task 33) : l'updater refuse une version inférieure ou égale à celle installée, sauf commande root explicite. *Risque évité : un processus `ciphera` compromis réinstalle une release signée mais vulnérable.*

**Lignes génériques sans objet pour Ciphera :**
- JWT + refresh : remplacés par des sessions serveur, donc pas de `/api/auth/refresh`.
- Supabase RLS : Supabase n'est pas la base de Ciphera.
- Paiement / Stripe : il n'y a aucune facturation.

La colonne « Rôle » du tableau des endpoints est remplacée par la matrice `authz::allowed` (Task 15), testée de façon exhaustive (Task 34).
