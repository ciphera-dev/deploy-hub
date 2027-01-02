# Journal des changements

Les versions publiées et leurs notes sont sur la page des releases du dépôt ; ce fichier note, pour les administrateurs et les clients de l'API, ce qui change d'une version à l'autre, à commencer par ce qui demande une action.

## v0.1.5 — 2027-01-02

Tranches 1 à 3 de la v0.2 : serveurs distants, placement des environnements, bases de données managées. Décisions : [ADR 0004](docs/adr/0004-enrolement-des-agents.md), [ADR 0005](docs/adr/0005-placement-des-environnements.md), [ADR 0006](docs/adr/0006-bases-de-donnees-managees.md). Exploitation : [serveurs.md](docs/operations/serveurs.md), [environnements.md](docs/operations/environnements.md), [bases.md](docs/operations/bases.md), [compose.md](docs/operations/compose.md).

### Nouveau

**Serveurs distants (tranche 1)**

- **Ajout d'un serveur** : le propriétaire crée un jeton de jonction (panneau, ou `sudo ciphera admin create-join-token --name <nom>`), puis lance `install.sh --join-prompt` en root sur le nouveau serveur. L'agent génère sa clé (ECDSA P-256, qui ne quitte pas le nœud), épingle la clé du panneau et obtient son certificat par `POST /v1/agents/enroll`. Le lien des agents doit être ouvert (`CIPHERA_AGENT_LINK_BIND`) ; pare-feu du plan de contrôle : UDP 7443 en permanence, TCP 8443 pendant un ajout. `ciphera admin list-servers` liste les serveurs.
- **Page Serveurs** : liste, détail (informations déclarées par l'agent), renommage, drainage, révocation (`GET /api/servers`, `GET/PATCH/DELETE /api/servers/{id}`).
- **Actions serveur** (`POST /api/servers/{id}/ops`, confirmation par mot de passe et second facteur) : redémarrage, mise à jour du système, mise à jour de l'agent, renouvellement du certificat, dépôt des clés SSH de root, réinitialisation du mot de passe root (montré une seule fois, `GET /api/servers/{id}/ops/{opId}`). Elles partent en ordres signés (Ed25519, `/etc/ciphera/tls/ops-sign.key`) qu'exécute l'assistant root du nœud (`ciphera-nodeop`), dans les limites de `/etc/ciphera-nodeop/policy`. `install.sh --no-root-access-ops` interdit les clés SSH et le mot de passe root dès l'installation.
- **Clés SSH de l'instance** (`/api/ssh-keys`, `PUT /api/servers/{id}/ssh-keys`) : 50 au plus, génération possible dans le navigateur (seule la clé publique est envoyée). Ciphera ne se connecte jamais en SSH.

**Placement des environnements (tranche 2)**

- **Environnements multiples** : jusqu'à 10 par projet (production comprise), chacun avec son serveur, sa branche (unique dans le projet), ses domaines et ses variables. `GET/POST /api/projects/{id}/environments`, `PATCH/DELETE …/environments/{env}`.
- **Déplacement d'un environnement** en deux temps (démarrer, terminer, annuler), avec bandeau de déplacement et état DNS de chaque domaine (`…/environments/{env}/move`, `…/move/finish`). Les volumes restent sur l'ancien serveur sauf demande explicite.
- **IP publiques par serveur** (`servers.public_ipv4`, `public_ipv6`) : le DNS des domaines et le domaine généré d'un environnement utilisent les IP du serveur de cet environnement. Modifiables sur la page d'un serveur distant (`PATCH /api/servers/{id}`, `422 ip_not_public`).
- **Domaine généré par environnement** : `<env>.<projet>.<ip>.sslip.io` hors production ; activable par environnement.
- **`install.sh --join-file <chemin>`** et **`--join-prompt`** : la chaîne de jonction n'apparaît plus dans la ligne de commande.
- **`GET /api/projects/{id}/variables/globals?env=<nom>`** (lecture des variables) : nombre de variables globales, dont secrets, qui s'appliqueraient à ce nom d'environnement, existant ou non ; ni clé ni valeur. « Nouvel environnement » l'affiche.

**Bases de données managées (tranche 3)**

- **Bases** PostgreSQL (17, 16), MySQL (8.4), MariaDB (11.4, 10.11), MongoDB (8.0, 7.0) et Redis (8), images épinglées par digest et tirées de Docker Hub par le serveur. Page **Bases de données**, `GET/POST /api/databases`, `GET/PATCH/DELETE /api/databases/{id}`, `GET /api/databases/engines`. Chaque base est seule sur son réseau interne, sans port publié ; stockage indicatif de 10 à 200 Go, qui ne fait qu'augmenter.
- **Lien à un environnement** du même serveur (`PUT/DELETE /api/databases/{id}/link`) : l'environnement reçoit une variable secrète gérée (`DATABASE_URL`, `REDIS_URL` ou le nom choisi), appliquée au prochain déploiement ; seuls ses conteneurs rejoignent le réseau de la base (`<nom>.db.internal`).
- **Identifiants** du compte application révélés après mot de passe et second facteur (`POST /api/databases/{id}/credentials`, audité `database.credentials.reveal`).
- **Rotation du mot de passe** (`POST /api/databases/{id}/rotate`) suivie d'un redéploiement automatique de l'environnement relié ; redémarrage, mise à jour d'image lancée par l'utilisateur, relance d'une opération sans accusé (`POST /api/databases/{id}/ops/retry`, renvoi automatique à délai croissant, clôture en échec après 24 h).
- **Réplicas en lecture PostgreSQL** : 0 à 3, sur le même serveur (`PUT /api/databases/{id}/replicas`).
- **Création à la détection** : l'assistant « Nouveau projet » repère les bases attendues par le dépôt (Compose, Dockerfile, `.env.example` ; jamais `.env`) et propose de les créer (`POST /api/projects` avec `databases[]`, `GET /api/git/providers/github/env-analysis`) ; le premier déploiement attend la base 10 min au plus. « J'utilise ma propre base » garde une adresse saisie.

**Builds et Compose**

- **`build.args`** pris en charge (auparavant refusé) : 64 arguments au plus par service, noms `BUILDKIT_*`, `*_PROXY`, `CACHE_KEY` et de plateforme refusés. Un argument tiré d'une variable secrète doit être confirmé par environnement (`GET /api/projects/{id}/build-args`, `PUT …/build-args/{arg}/{variable}?env=`), sa valeur restant lisible dans l'historique de l'image.
- **Secrets générés** à la création d'un projet Compose : l'assistant classe les variables (à générer, à fournir, ordinaire) par règles fixes ; `POST /api/projects` accepte `mode: generate` par variable, et le serveur tire la valeur sans jamais la renvoyer. Il refuse (422) de générer une clé reconnue d'un service externe.
- **Échec de build** : quand BuildKit ne donne qu'une ligne générique (« failed to solve »), le message montre jusqu'à 3 lignes utiles de l'étape en échec, secrets masqués.

**TLS**

- Fournisseur rustls commun aws-lc-rs pour le panneau, le proxy, le lien des agents et les connexions sortantes, avec l'échange de clés hybride post-quantique **X25519MLKEM768** en tête, puis X25519, P-256 et P-384 : un client classique se replie sans aller-retour de plus.

**Dépendances** : `serde_json` 1.0.157 (RUSTSEC-2026-0649, -0650), `lettre` 0.11.26 (RUSTSEC-2026-0665 à -0669), `js-yaml` 4.3.3 et `@redocly/openapi-core` 1.34.25 (GHSA-2xrw-5p2q-h55j), et des versions retirées de crates.io remplacées (`serde`, `ecdsa`, `p521`).

### Protocole des agents

- **Protocole 8 publié.** Le plan de contrôle et l'agent parlent les versions **6 à 8** et retiennent la plus basse des deux (v0.1.4 : 6 à 7). Ajouts de la v8 : ordres signés (`SignedServerOp`), `RemoveEnvironment` / `EnvironmentRemoved`, `BuildSpec::build_args`, bases managées (`EnsureDatabase`, `RemoveDatabase`, `DatabaseOp`, `DatabaseStatus`, `DatabaseRemoved`, `DatabaseOpResult`) et `DeploySpec::database_networks`.
- **Ordre de mise à jour : plan de contrôle d'abord, nœuds ensuite.** Un agent en protocole 6 ou 7 reste connecté, mais ne reçoit jamais de message de la v8 : `409 agent_outdated` pour toute action root (sauf le renouvellement du certificat) et pour la création d'une base ; `build.args` y est refusé comme avant ; `RemoveEnvironment` est remplacé par un retrait des conteneurs un par un, volumes laissés en place. Un tel nœud se met à jour sur place : `sudo ciphera-cli updater --version vX.Y.Z`.

### Changements de comportement (à lire avant la mise à jour)

- **Noms de services Compose avec un point refusés au build** (D18 de l'ADR 0006) : sinon un service pourrait prendre l'alias `<nom>.db.internal` d'une base. Un projet existant dont un service a un point dans son nom **échoue au build suivant** : le renommer dans le dépôt (et mettre à jour `depends_on`, `links` et les adresses qui le citent). Un ensemble déjà construit se redéploie tant que l'environnement n'est relié à aucune base. Les réseaux nommés `ciphera-db-*` sont aussi refusés.
- **Variable gérée par une base** : elle ne se modifie ni ne se supprime dans l'onglet Variables, et ne peut pas devenir un argument de build secret (`409 variable_managed_by_database`) ; l'import d'un `.env` la laisse intacte. Relier une base là où une variable de projet du même nom existe répond `409 variable_exists`, sauf `replace: true` (la variable d'origine est alors supprimée définitivement).
- **Révocation d'un serveur** refusée tant qu'il héberge un environnement (`409 server_has_environments`) ou porte une base managée (`409 server_has_databases`), dans le panneau comme par `ciphera admin revoke-agent`, qui refuse aussi le serveur local (pour lui : `sudo ciphera admin renew-certs`).
- **Déplacer un environnement relié à une base** est refusé (`409 environment_has_database`) : une base ne change pas de serveur. Supprimer un environnement ou un projet délie sa base sans l'effacer, y compris avec « Supprimer aussi les volumes ».
- **Serveur en IPv6 seule** : un serveur qui n'a qu'une IPv6 publique (`CIPHERA_PUBLIC_IP6` sans `CIPHERA_PUBLIC_IP`) reçoit désormais un domaine généré, sous la forme à tirets `<projet>.<ipv6 avec des tirets>.sslip.io` (avant : aucun domaine généré, et `PATCH /api/domains` avec `generated_domain=true` répondait 422) ; `node_ip` de `GET /api/domains` vaut alors l'IPv6. Une IPv6 qui commence ou finit par `::` est écrite `0::…` / `…::0` (même adresse).
- **`command` de `POST /api/servers/join-tokens`** : la réponse garde sa forme (`command`, `join`), mais `command` est maintenant `… | sudo sh -s -- --join-prompt` et **ne contient plus la chaîne de jonction** ; l'installeur la demande sans écho. Un script qui exécutait `command` tel quel doit fournir la chaîne (champ `join`) à l'invite, ou passer à `--join-file`. `--join <chaîne>` reste accepté, avec un avertissement.
- **Deploy hooks** : la migration 0053 rattache chaque hook existant à l'environnement `production` de son projet (`deploy_hooks.environment_id`) ; rien ne change pour eux. Un nouveau hook vise l'environnement choisi à sa création, jamais un environnement passé dans l'URL. **Supprimer un environnement supprime ses deploy hooks** (leur URL répond 404).
- **`PATCH /api/domains?project=…` sans `environment`** ne vise plus que la **production** (avant : le domaine généré de tout le projet). Pour couper le domaine généré d'un autre environnement : `&environment=<nom>`.
- **Push** : seul l'environnement dont la branche correspond est déployé ; un push ignoré est enregistré comme déploiement `cancelled`, exclu des statistiques.
- **Refus explicites** : déploiement manuel, redéploiement ou retour arrière vers un serveur hors ligne → `409 server_offline` (un push ou un deploy hook restent mis en file) ; serveur révoqué → `409 server_revoked` ; environnement sans serveur → `409 no_server` ; retour arrière vers une image restée sur l'ancien serveur → `409 rollback_other_server`.
- **IP publiques d'un serveur : confirmation renforcée.** `PATCH /api/servers/{id}` avec `public_ipv4` ou `public_ipv6` demande `password` (+ `code` si le compte a un second facteur) : `422 password_required` sans mot de passe, `401 invalid_credentials` / `second_factor_required` / `invalid_code`, `429` après trop d'essais. Le nom et le drainage seuls n'en demandent pas.
- **Enrôlement sans clé des ordres** : `503 enroll_unavailable` avant toute lecture du jeton ; `ciphera admin create-join-token` refuse (`ops_signer_unavailable`), comme le panneau.
- **Proxy d'un nœud** : il ne redirige plus les hôtes IP vers `:8443` (fichier `ciphera-proxy.service.d/10-node.conf`, posé par `install.sh` et l'updater).
- **API** : `ProjectSummary.environments` est ajouté ; les routes de projet acceptent `?env=` (overview, services, restart, redeploy ; production par défaut) et `GET /api/deployments` accepte le filtre `?environment=` ; un nom d'environnement inconnu dans le projet donne `404 environment_not_found`.

### Migrations

`0048` à `0055` (v0.1.4 s'arrêtait à `0047`), additives seulement : confirmations des arguments de build (0048), version et origine des actions serveur (0049), clés SSH à resynchroniser (0050), placement des environnements, IP publiques des serveurs, retraits d'environnement et volumes restés (0051, 0052), deploy hooks et domaine généré par environnement (0053), bases managées (0054) et suivi des renvois de leurs opérations (0055). Rattrapage : chaque environnement existant est placé sur le serveur de son dernier déploiement fait sur un serveur non révoqué, sinon sur le serveur local.

### Risques résiduels pour l'exploitant

Détail et bornes dans le [modèle de menaces](docs/security/threat-model.md) (§ 3.6 à 3.8, § 7) et la [revue de la tranche 3](docs/security/revue-v0.2-tranche-3.md).

- **Clé des ordres** (R17, R22) : `/etc/ciphera/tls/ops-sign.key` vaut les actions root de tous les nœuds, dans les limites de leur politique ; sans fichier `/etc/ciphera-nodeop/policy`, **tout est permis**, clés SSH et mot de passe root compris. Pas de rotation : perdue ou compromise, chaque nœud est à réenrôler. Installer avec `--no-root-access-ops` ou écrire une politique si le panneau ne doit pas toucher à root.
- **Révocation sans CRL** (R14) : seul le plan de contrôle refuse un serveur révoqué ; révoquer ne retire ni ses clés SSH ni son mot de passe root (`uninstall.sh --purge` sur le nœud). Une clé SSH supprimée reste déposée jusqu'au prochain dépôt (R20).
- **Données restées sur un ancien serveur** (R23) après un déplacement sans purge, une annulation ou une révocation ; **variables globales** reçues par tout environnement créé sous un nom de leur portée (R24).
- **Bases** : jusqu'à la tranche 6, un rôle qui écrit les bases (développeur, ops, admin, propriétaire) peut révéler les identifiants de **toutes** les bases de l'instance (R62), et relier une base libre donne son URL sans second facteur (R63). **Aucune sauvegarde** avant la tranche 4 : supprimer une base efface ses données. **Pas de quota dur** : une base peut remplir le disque du serveur (R69). Un nœud compromis lit les bases qu'il héberge (R64, R73). MongoDB (SSPL) et Redis 8 ne sont pas sous licence OSI (R70) : à vérifier avant de les offrir comme service à des tiers.
