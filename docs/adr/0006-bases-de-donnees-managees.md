# ADR 0006 — Bases de données managées

- Statut : accepté (2026-12-15) ; implémenté (plan v0.2, tranche 3, tâches Q01 à Q18a ; revue de sécurité de la tranche à suivre)
- Date : 2027-01-01
- Plan : `docs/superpowers/plans/2026-12-15-ciphera-v0.2-tranche-3-bases.md`
- Exploitation : `docs/operations/bases.md` ; modèle de menaces : `docs/security/threat-model.md` § 3.8 ; revue : `docs/security/revue-v0.2-tranche-3.md`

## Contexte

La spec v0.2 (§ 2, objectif 3, et § 5, tranche 3) demande des bases de données managées : depuis le panneau, créer sur un serveur une base PostgreSQL, MySQL, MariaDB, MongoDB ou Redis, la relier à un environnement de projet qui reçoit son adresse de connexion, révéler ses identifiants après une nouvelle authentification, tourner son mot de passe et ajouter des réplicas en lecture PostgreSQL. Deux anti-objectifs s'y attachent : aucun identifiant de base affiché sans re-authentification ni écrit dans un journal, et aucune requête qui franchit le périmètre d'un projet.

L'utilisateur a aussi demandé (2026-12-07, `.agents/memory/decisions.md`, « Bases managées : création automatique à la détection ») que la base soit créée d'office quand l'analyse du dépôt montre que l'application en attend une sans la déclarer comme service Compose.

Avant cette tranche, un projet qui avait besoin d'une base devait la déclarer dans son fichier Compose (volume et mot de passe à sa charge) ou la fournir de l'extérieur.

## Décisions de cadrage (D1 à D18)

L'utilisateur a donné carte blanche le 2026-12-08 (« Carte blanche à l'orchestrateur ») : pour chacun des dix-huit choix, **l'option recommandée par le plan est appliquée** (entrée « Tranche 3 (bases managées) : plan et choix D1–D18 » du 2026-12-15). L'utilisateur peut revenir sur l'un d'eux à tout moment.

| | Choix | Décision (option recommandée appliquée) | Alternative écartée |
|---|---|---|---|
| D1 | Droits | Nouvelle ressource `Databases` : propriétaire et admin 3, ops et développeur 2, lecteur 1. Lire = `Read` ; créer, stockage, redémarrer, mettre à jour l'image, réplicas, rotation, révéler = `Write` ; supprimer = `Admin` + step-up. Relier ou délier demande en plus `Variables:Write` (ops ne relie donc pas, mais sa rotation réécrit la variable d'un lien déjà posé). | Développeur au niveau 1 (maquette `Team.jsx`). |
| D2 | Lien | Une base est reliée à **un seul environnement**, sur **le même serveur** (`409 database_other_server`). La variable injectée est un secret géré, jamais modifiable ni supprimable à la main (`409 variable_managed_by_database`), jamais copiée vers un autre environnement. Nom : `DATABASE_URL`, `REDIS_URL` pour Redis, ou le nom détecté. Une variable de même nom est refusée (`409 variable_exists`) sauf `replace: true`. Pas de lien pendant un déplacement (`409 move_in_progress`). | Base partagée entre environnements. |
| D3 | Moteurs | Redis plutôt que CouchDB : la spec prime sur la maquette. Logo Redis de Simple Icons (CC0). | CouchDB. |
| D4 | Versions | PostgreSQL 17 et 16, MySQL 8.4, MariaDB 11.4 et 10.11, MongoDB 8.0 et 7.0, Redis 8, chacune épinglée par digest. « Mise à jour disponible » quand une version de Ciphera change le digest d'une même branche, lancée par l'utilisateur. Pas de changement de version majeure. | Tags flottants. |
| D5 | Stockage | Indicatif : 10, 20, 50, 100 ou 200 Go, mesuré toutes les 5 min, alerte à 85 %, augmentation seulement (`422 storage_shrink`). **Pas de quota dur** : un volume Docker local n'en a pas sans XFS `pquota`. | Quota dur. |
| D6 | Secrets dans le conteneur | Déposés par l'API d'archive de Docker (fichiers 0400 au compte du moteur) avant chaque démarrage ; jamais en variable d'environnement, argument, étiquette, ni dans un fichier de l'hôte hors du stockage de Docker. Comptes créés à partir de vérificateurs hachés quand le moteur le permet. Deux comptes (application, révélé ; administration, pour l'agent seul), plus réplication pour PostgreSQL. | Mots de passe en variables d'environnement (`POSTGRES_PASSWORD`…). |
| D7 | Rotation | Compte application seulement, en deux temps : nouveau mot de passe scellé sur l'opération, appliqué par l'agent, adopté à l'accusé `ok: true`, puis redéploiement automatique de l'environnement lié. Pas de step-up (rien n'est révélé), mais une confirmation et un audit. | Rotation immédiate côté plan de contrôle. |
| D8 | Réplicas | PostgreSQL seulement, même serveur, 3 au plus, réplication en flux asynchrone, lecture seule, aucune variable injectée. Promotion hors tranche. | Réplicas sur d'autres serveurs. |
| D9 | Réseau | La base et ses réplicas ne sont que sur `ciphera-db-<uuid>` (interne, pont `cphd<10 hex>` fermé vers l'hôte). Seuls les conteneurs de l'environnement lié le rejoignent ; l'agent détache tout autre conteneur à chaque `EnsureDatabase`. Alias `<nom>.db.internal` et `<nom>-r<n>.db.internal`. | Rattacher la base au réseau du projet (`ciphera-p-<projet>`) : `staging` aurait joint la base de `production`. |
| D10 | Cycle de vie | Supprimer un environnement ou un projet délie la base sans l'effacer ; déplacer un environnement lié est refusé (`409 environment_has_database`) ; révoquer un serveur qui porte une base aussi (`409 server_has_databases`) ; un serveur en drainage ne reçoit pas de nouvelle base ; supprimer une base efface son volume (aucune sauvegarde avant la tranche 4) ; supprimer l'organisation supprime toutes les bases. | Suppression en cascade avec le projet. |
| D11 | Création à la détection | L'assistant envoie `databases[]` d'après l'analyse du dépôt ; la base est créée sur le serveur de `production`, 10 Go, sous un nom dérivé du projet ; le premier déploiement l'attend 10 min au plus. | Relecture du dépôt par le serveur. |
| D12 | Protocole | Ajouts en fin d'enum de la v8, non publiée (dernière release v0.1.4 = v7). Création refusée si le serveur n'a jamais annoncé la v8 (`409 agent_outdated`) ; un agent redescendu sous 8 fait passer ses bases en échec. | Nouvelle version v9. |
| D13 | Révéler | `POST /api/databases/{id}/credentials` (corps `{ password, code? }`, réponse `Cache-Control: no-store`), et non un `GET` : un `GET` ne porte pas le step-up. Première route qui rend un secret en clair ; elle ne s'étend jamais aux variables de projet. | `GET …/credentials` (`screens.md` d'origine). |
| D14 | Écran | `Databases.jsx` repris sans être redessiné ; carte « Sauvegardes » inactive, bouton « Console » retiré, « Requêtes/s » à « — », connexions mesurées chaque minute. | — |
| D15 | Spec pendant une rotation | Mise à jour d'image, lien, délien, réplicas, stockage et suppression de l'environnement lié refusés (`409 op_pending`) tant qu'une opération attend : sinon l'agent redéposerait un mot de passe périmé. | Changements permis. |
| D16 | Base en échec | Seule une base `creating` fait attendre un déploiement ; une base `failed` après avoir tourné ne bloque rien (l'application voit l'erreur de connexion). | Tout déploiement bloqué par une base en échec. |
| D17 | Noms | Préfixes `ciphera` et `pg-` refusés, ainsi que les noms réservés des moteurs (`postgres`, `public`, `none`, `template0`, `template1`, `admin`, `local`, `config`, `mysql`, `sys`, `root`, `default`, `information-schema`, `performance-schema`), et depuis Q18c les noms en `-r<chiffres>`, forme de l'alias d'un réplica (`shop-r1` prendrait l'adresse du premier réplica de `shop`). Règle de création seulement : le contrôle sur le fil (`valid_name_shape`) ne change pas. Le nom automatique est dérivé, jamais refusé. | Changer la forme de l'alias des réplicas (`<nom>.r<n>.db.internal`) : alias déjà en place sur les nœuds. |
| D18 | Services Compose | Un nom de service qui contient un point est refusé : sinon un service pourrait prendre l'alias `<nom>.db.internal` d'une base. | Laisser les points. |

Raison commune : chacun de ces choix est le plus sûr par défaut, ou le plus simple à défaire.

## Modèle de données

Migration additive **0054** (`0054_databases.sql`, Q02) :

- `databases` : moteur, version, image épinglée (`…@sha256:<64 hex>`), serveur (`ON DELETE RESTRICT`), stockage (10 à 200 Go), trois mots de passe scellés (`SecretBox::seal_bound`, étiquettes `databases|<id>|app`, `|admin`, `|replication` ; réplication pour PostgreSQL seulement, par contrainte), état (`creating`, `running`, `failed`), message d'état borné à 512 octets, mesures, `auto_created`, auteur ;
- `database_links` : un lien au plus par base (clé primaire `database_id`), vers un environnement, avec le nom de la variable gérée (unique dans l'environnement) ;
- `database_replicas` : rangs 1 à 3 ;
- `database_ops` : rotation ou redémarrage ; une seule opération en attente par base (index `database_ops_one_pending`) ; nouveau mot de passe d'une rotation scellé sur la ligne (`database_ops|<op>|password`) ;
- `database_removals` : bases supprimées à retirer de leur serveur, jusqu'à l'accusé ;
- `project_variables.database_id` : variable gérée par une base, forcément secrète (`project_variables_managed_secret`), supprimée avec sa base.

Migration additive **0055** (`0055_database_ops_retry.sql`, durcissement Q18a) : `database_ops.attempts`, `last_sent_at`, `next_attempt_at` (renvoi à délai croissant) et `databases.creating_since` (échéance de l'attente d'un déploiement comptée depuis le dernier passage en `creating`, reprise avec l'horloge de l'application ; les bases existantes reçoivent `created_at`).

Plafonds : 8 bases au plus reliées à un même environnement (`409 too_many_databases`, `proto::MAX_DATABASE_NETWORKS`) ; 5 bases au plus par création de projet ; 3 réplicas par base.

## Catalogue, tags et licences

Le catalogue vit dans `crates/shared/src/databases.rs` (feature `databases`), lu par le plan de contrôle et par l'agent : moteurs, ports, schémas d'URL, versions, images, noms réservés, comptes et alias. Chaque image est lue d'un fichier `deploy/databases/<moteur>-<version>.digest` compilé dans le binaire (`docker.io/library/<dépôt>:<tag>@sha256:<64 hex>`, digest de l'index multi-architecture). L'agent refuse une image qui n'est pas dans ce catalogue à l'octet près (`in_catalog`, message « Image hors catalogue. »).

| Moteur | Version proposée | Tag épinglé (Q01) | Architectures Linux de l'index | Licence du moteur |
|---|---|---|---|---|
| PostgreSQL | 17, 16 | `postgres:17.12`, `postgres:16.16` | 386, amd64, arm, arm64, ppc64le, riscv64, s390x | PostgreSQL License (type BSD/MIT) |
| MySQL Community | 8.4 | `mysql:8.4.13` | amd64, arm64 | GPLv2, exception FOSS des connecteurs |
| MariaDB | 11.4, 10.11 | `mariadb:11.4.14`, `mariadb:10.11.20` | amd64, arm64, ppc64le, s390x | GPLv2 |
| MongoDB Community | 8.0, 7.0 | `mongo:8.0.40`, `mongo:7.0.50` | amd64, arm64 (AVX exigé sur amd64) | **SSPL v1**, non reconnue par l'OSI |
| Redis | 8 | `redis:8.12.2` | 386, amd64, arm, arm64, ppc64le, riscv64, s390x | **RSALv2, SSPLv1 ou AGPLv3** au choix ; les deux premières ne sont pas reconnues par l'OSI |

Chaque image contient aussi les paquets de sa distribution, chacun sous sa licence.

**Licences non OSI.** Ciphera n'embarque ni ne redistribue ces moteurs : l'agent tire l'image officielle chez l'opérateur, pour son usage. Les obligations de la SSPL (MongoDB, Redis sous SSPL) visent qui offre le moteur **comme service à des tiers** ; l'AGPLv3 (Redis) demande de fournir les sources d'un Redis **modifié** offert par le réseau. Un outil auto-hébergé qui fait tourner l'image inchangée pour ses propres applications n'est pas bloqué, mais l'opérateur qui revend l'accès à ces bases doit vérifier sa situation. Voir `threat-model.md` R70.

**Digests.** Un changement de digest dans un fichier `.digest` pour une même branche fait afficher « Mise à jour disponible » aux bases existantes (D4). Le test `every_version_is_pinned_by_digest` vérifie que le tag suit la branche. Les digests des huit images ont été rafraîchis par Q18a (mêmes tags, index multi-architecture republiés par Docker Hub ; aucun correctif plus récent au 2027-01-01) : les bases créées avant affichent « Mise à jour disponible ».

## Protocole v8

Pas de nouvelle version : les ordres et rapports des bases s'ajoutent **à la v8**, encore non publiée, en fin d'enum (ADR 0005, même règle). Le plan de contrôle accepte `[6, 8]` et n'envoie jamais un message plus récent que la version négociée (`min_version`).

- `ControlToAgent::EnsureDatabase` (rang 22) : état voulu complet (moteur, image, nom, mots de passe en `EnvValue`, lien, réplicas voulus). `RemoveDatabase` (23) : retrait, volumes toujours purgés. `DatabaseOp` (24) : rotation du compte application ou redémarrage, avec un `op_id`.
- `AgentToControl::DatabaseStatus` (12), `DatabaseRemoved` (13), `DatabaseOpResult` (14).
- `DeploySpec.database_networks` : réseaux de base à rejoindre, 8 au plus, sans doublon. Écrit seulement quand la liste n'est pas vide : un `Deploy` sans base garde la trame v7 octet pour octet ; non vide, il exige la v8.
- Limites à la réception (`validate`) : forme du nom (`valid_name_shape`), mots de passe `[A-Za-z0-9]{32,64}`, rangs de réplicas croissants dans 1 à 3, messages de 512 octets au plus. Un ordre hors limites reçoit un refus à message fixe (jamais un silence qui laisserait une opération en attente). Un rapport hors limites fait fermer le lien par le plan de contrôle : l'agent ne rapporte que les réplicas de la spec et des messages de sa liste fixe.
- `Debug` des mots de passe masqué ; valeurs effacées de la mémoire à leur libération.
- Envoi à chaque `State` (reconnexion) : état voulu de chaque base du serveur, puis opérations en attente (même `op_id`), puis retraits non accusés. Un agent en v6 ou v7 ne reçoit rien et ses bases passent en échec (« Agent trop ancien : mettez à jour ce serveur. »).

## Réseau au moindre privilège (D9)

- Réseau `ciphera-db-<uuid>` par base, `internal: true` (aucune passerelle, donc aucune sortie), pont `cphd<10 hex>` dont la chaîne `input` de la table nftables `ciphera_egress` rejette tout trafic vers l'hôte (ICMPv6 de découverte de voisins seul permis).
- La base et ses réplicas n'ont aucun port publié et ne sont sur aucun autre réseau.
- Les conteneurs de l'environnement lié rejoignent ce réseau **au déploiement** : application simple par `ContainerSpec.extra_networks` (branché entre la création et le démarrage ; un réseau absent fait échouer le déploiement et retire le conteneur) ; Compose par un réseau externe `db-<uuid>` ajouté à **chaque** service, le réseau du projet gardant la priorité (sortie et restauration par lui). Une application reliée sort donc toujours par le réseau de son projet.
- À chaque `EnsureDatabase`, l'agent détache du réseau tout conteneur qui n'est ni la base, ni un de ses réplicas, ni un conteneur de l'environnement lié. Délier, supprimer l'environnement ou le projet envoie aussitôt un `EnsureDatabase` sans lien : tout est détaché, sans attendre un redéploiement.
- La politique Compose refuse un nom de service à point (D18), un réseau déclaré ou rejoint nommé `ciphera-db-*` et un alias en `.db.internal` : un service ne peut ni prendre l'alias d'une base, ni rejoindre son réseau par le fichier.
- Écart à la maquette : alias `<nom>.db.internal` et non `<nom>.internal`, qui entrerait en collision avec l'alias `<service>.internal` des services.

## Secrets dans le conteneur et vérificateurs hachés (D6)

Les fichiers secrets sont déposés par `PUT /containers/{id}/archive` (tar construit dans un tampon effacé, fichiers 0400 au compte du moteur, uid et gid 999) après la création et avant chaque démarrage, et de nouveau à chaque recréation. Un conteneur arrêté reçoit ses fichiers avant d'être redémarré. Les execs de l'agent ont des argv fixes, sans shell ; les secrets passent par l'entrée standard ou par les fichiers déposés ; leur sortie n'est jamais journalisée ni remontée.

| Moteur | Création des comptes | Compte administration | Notes |
|---|---|---|---|
| PostgreSQL | Script d'initialisation déposé qui ne contient que des vérificateurs **SCRAM-SHA-256** (PBKDF2, 4096 itérations, sel aléatoire de 16 octets) : rôle application, sa base, rôle de réplication ; `POSTGRES_PASSWORD_FILE` pour le compte administration. | `ciphera_admin` refusé par le réseau (`pg_hba` : `host all ciphera_admin all reject`) ; execs par la socket locale du conteneur. | L'entrypoint officiel exporte le mot de passe administration dans l'environnement de son propre processus pendant l'initialisation (visible par root sur l'hôte, jamais dans `docker inspect`). |
| MySQL 8.4 | `MYSQL_ALLOW_EMPTY_PASSWORD` sur le serveur temporaire d'initialisation (`--skip-networking`) et script déposé qui lit les fichiers et pose d'abord `ALTER USER root`. | `root@localhost` seulement. | Écart au plan (Q05) : l'entrypoint de 8.4.13 laisse `MYSQL_*PASSWORD` en clair dans `/proc/1/environ`. `mysqld --mysqlx=OFF`. |
| MariaDB 11.4, 10.11 | `MARIADB_*_PASSWORD_HASH_FILE` : empreintes `mysql_native_password`, le clair de l'application n'entre jamais dans le conteneur. `MARIADB_AUTO_UPGRADE=1`. | `root@localhost` seulement ; mot de passe en clair dans `admin.cnf` (0400), nécessaire aux execs. | `parsec` n'existe qu'à partir de 11.6 et `ed25519` est mal géré par des clients courants (R72). |
| MongoDB 8.0, 7.0 | Script fixe déposé : compte application `readWrite` sur sa base ; restriction de `ciphera_admin` à `127.0.0.1` posée en premier. | `ciphera_admin` limité à `clientSource: 127.0.0.1`, vérifié par la garde « prête ». | `/etc/mongosh.conf` coupe télémétrie et journaux de `mongosh`. `/data/configdb` partage le volume des données. |
| Redis 8 | Fichier ACL déposé : `default` désactivé, mots de passe en `#<sha256>`, application `+@all -@admin -@dangerous`. | `ciphera_admin` **joignable par le réseau de la base** : Redis ne filtre pas par adresse (R65). | `redis-cli -e --askpass` (mot de passe sur stdin seulement). |

Capacités : `cap_drop: ALL`, puis par moteur PostgreSQL `CHOWN, DAC_OVERRIDE, FOWNER, SETGID, SETUID` ; MySQL et MariaDB `CHOWN, DAC_READ_SEARCH, SETGID, SETUID` ; MongoDB `CHOWN, DAC_READ_SEARCH, SETGID, SETUID` ; Redis `CHOWN, SETGID, SETPCAP, SETUID` ; réplicas PostgreSQL en `999:999` sans aucune capacité. `no-new-privileges` partout.

Garde « prête » : une connexion authentifiée qui écarte le serveur temporaire d'initialisation (MySQL et MariaDB : `@@skip_networking = 0` et un seul compte `%` ; MongoDB : authentification appliquée, restriction exacte et deux comptes, sinon « Initialisation de la base incomplète. ») ; 3 min au plus, sinon « La base n'a pas démarré à temps. ».

## Rotation en deux temps et sens de `ok` (D7)

1. `POST /api/databases/{id}/rotate` : le nouveau mot de passe (`secret_gen`, 32 alphanumériques) est scellé sur la ligne `database_ops`, l'audit `database.rotate` est écrit dans la même transaction, puis l'ordre part.
2. L'agent applique l'instruction du moteur, mot de passe ou vérificateur sur l'entrée standard :

   | Moteur | Instruction |
   |---|---|
   | PostgreSQL | `ALTER ROLE … PASSWORD '<vérificateur SCRAM neuf>'`, journal des instructions coupé pour la session, `lock_timeout` de 10 s |
   | MySQL | `ALTER USER … IDENTIFIED BY …`, `sql_log_bin=0`, `lock_wait_timeout=10` |
   | MariaDB | `ALTER USER … IDENTIFIED BY PASSWORD '*<empreinte>'` : le clair n'entre pas dans le conteneur |
   | MongoDB | `updateUser`, nom et mot de passe lus sur stdin |
   | Redis | `redis-cli --pipe` : `AUTH`, puis `ACL SETUSER … resetpass #<sha256>` ; le fichier ACL est redéposé ensuite |

   Puis il redépose les fichiers secrets et accuse.
3. Sens de l'accusé :
   - `ok: true` : appliqué. Le plan de contrôle adopte le nouveau mot de passe, réécrit la variable gérée et met en file un redéploiement de l'environnement lié (déclencheur `manual`, auteur de la rotation ; rien de plus si un déploiement manuel ou par hook attend déjà), puis renvoie l'état voulu avec le nouveau mot de passe ;
   - `ok: false` : **certainement pas appliqué** (mot de passe hors forme, base absente, conteneur arrêté, garde « prête » en échec avant l'instruction, refus certain du moteur) ; l'ancien mot de passe reste ;
   - issue inconnue (instruction au code non nul sans certitude, exec coupé ou expiré) : **aucun accusé**. L'agent inscrit la tentative avant l'instruction ; l'ordre est renvoyé avec le même `op_id` et l'agent le rejoue (instruction idempotente). Un exec expiré est tué par un redémarrage du conteneur, 3 au plus par heure et par base ; tant que ce redémarrage échoue, aucune instruction ne part.
4. Entre l'application et le redéploiement, les **nouvelles** connexions de l'application échouent (ancien mot de passe). C'est documenté et annoncé dans la fenêtre de confirmation.

Réplicas : le mot de passe de l'application suit par la réplication ; celui du compte de réplication ne tourne pas. La rotation du compte administration est hors tranche.

**Borne (Q18a).** Une opération sans accusé est renvoyée par le balayage de 60 s du plan de contrôle (chien de garde des déploiements), à délai croissant compté par envoi réellement parti (1, 2, 5, 10 puis 30 min), avec le même `op_id` et le même mot de passe scellé, si l'agent est connecté en protocole 8 ou plus. Chaque envoi se fait sous le verrou de la ligne de l'opération (`FOR UPDATE … finished_at IS NULL`) : une opération close n'est jamais renvoyée, et un accusé attend la fin de l'envoi. Au bout de 24 h depuis sa demande, elle est close en échec avec l'audit `database.{rotate,restart}.result` (`ok: false`, `reason: "no_ack"`) et le message fixe `OP_EXPIRED` (« Aucune réponse de l'agent en 24 heures : opération abandonnée. ») pour un redémarrage, `OP_EXPIRED_ROTATION` (« … L'agent a peut-être appliqué le nouveau mot de passe : lancez une nouvelle rotation. ») pour une rotation ; un accusé tardif est ignoré. « Relancer » (`POST /api/databases/{id}/ops/retry`, droit `Write`, visible 3 min après la demande) la renvoie tout de suite : `202` si l'ordre est parti, `409 no_pending_op`, `409 agent_offline` (hors ligne ou file pleine, rien d'audité), `409 agent_outdated` (protocole < 8), `409 op_abandoned` (ordre hors limites ou mot de passe illisible : l'opération est close en échec et son résultat audité), `429 retry_too_soon` moins de 30 s après un envoi (borne atomique par `UPDATE` conditionnel) ; seule une relance partie écrit l'audit `database.op.retry`. **Écart assumé à D7** (« jamais figée en échec ») : une rotation appliquée mais jamais accusée, puis close à 24 h, laisse la base avec le nouveau mot de passe alors que le plan de contrôle garde l'ancien ; le remède est une nouvelle rotation, permise dès la clôture. Sans cette borne, une opération sans fin bloquait tout changement de spec (D15).

## Réplicas PostgreSQL (D8)

- Un conteneur par réplica, en `999:999`, sans capacité, sur le seul réseau de la base (alias `<nom>-r<n>.db.internal`) ; script d'entrée fixe : `pg_basebackup` une seule fois dans `pgdata.tmp` renommé ensuite (une copie interrompue est refaite, jamais démarrée), puis `postgres` en attente.
- Un slot physique `ciphera_r<n>` par réplica ; `max_slot_wal_keep_size=1GB` sur le primaire : un réplica arrêté ne remplit jamais le volume du primaire. Invariant : un slot n'existe jamais sans le conteneur de son réplica. Un slot perdu (`wal_status = 'lost'`) entraîne la reconstruction du réplica sur un volume neuf.
- Mot de passe de réplication dans un `.pgpass` 0400 ; `pg_hba` : réplication limitée au réseau de la base (`samenet`), compte de réplication refusé sur toute base (R66).
- Garde « prêt » : serveur en attente et flux de WAL `streaming`. Aucune variable injectée ; l'URL des réplicas se révèle avec celle du primaire.

## Décisions prises pendant la tranche

- **`aws-lc-rs` dépendance directe de l'agent (Q04)** : même version et mêmes features que `shared` et `control-plane`, aucune crate nouvelle ; PBKDF2 et HMAC du vérificateur SCRAM, tirage du sel.
- **Moteurs (Q05)** : écarts constatés sur les images épinglées, décrits dans le tableau des secrets plus haut.
- **Rotation côté agent (Q07)** : `engines::rotate(spec, password) -> Option<ExecPlan>`, nouveau mot de passe sur stdin et instruction fixe en argv ; tentative persistée avant l'instruction (`database_ops_done.ok` nul = issue inconnue) ; marque `secrets_stale` quand le redépôt échoue, reprise au prochain `EnsureDatabase`.
- **Ordre des ordres d'une base (Q07)** : un rang par base pris à la réception, avant toute tâche : état voulu, retrait et opérations s'exécutent dans leur ordre d'arrivée. Une base retirée garde une marque sans donnée jusqu'au redémarrage de l'agent : un `EnsureDatabase` tardif ne la recrée pas (Q09).
- **Ordre des verrous (Q09, Q12, Q13)** : la base d'abord, puis l'environnement ; `start_next` et l'attente des bases lisent `databases` sans verrou ; l'envoi de l'état voulu se fait sous un `FOR SHARE` de la ligne, ce qui ordonne un `EnsureDatabase` et le `RemoveDatabase` d'une suppression.
- **Audits dans la transaction du geste (Q11)** : `database.restart`, `database.rotate`, `database.update_image`, `database.replicas` sont écrits avec le changement ; un geste sans effet (même taille, même image, même nombre de réplicas) n'écrit rien.
- **Révélation (Q11, Q12)** : descellement du seul mot de passe application avant l'audit et le commit ; un chiffre illisible annule tout (500, aucun audit « révélé »).
- **Masquage des journaux (Q13)** : les journaux d'un projet masquent l'URL gérée et le mot de passe application seul de chaque base reliée ; ces valeurs comptent dans les plafonds des variables.
- **Attente de la base (Q13)** : seule une base `creating` reliée fait attendre le plus ancien déploiement en file ; reprise toutes les 30 s et immédiate au passage `running` ; borne de 10 min ; au passage `creating` → `failed`, les déploiements en file de l'environnement échouent avec la raison.
- **Détection (Q14)** : familles de variables par préfixe (`POSTGRES_*`, `MYSQL_*`, `MARIADB_*`, `MONGO_*`, `REDIS_*`, générique `DATABASE_*`), moteur d'après le schéma lu (jamais la valeur), une base au plus par moteur, aucune base pour un moteur déjà servi par un service Compose ; `env-analysis` lit le Dockerfile et les modèles `.env.example` (6 fichiers au plus, jamais `.env`).
- **Création automatique (Q15)** : `POST /api/projects` accepte `databases[]` (5 au plus) et rend `201 ProjectCreated` ; tout se fait dans la transaction du projet ; « J'utilise ma propre base » met la variable dans `variables[]`, jamais dans les deux listes (`422 database_variable_conflict`).
- **Panneau (Q16, Q17)** : la révélation et la suppression passent par un appel direct, pas par `useMutation` (qui garderait le mot de passe du compte et celui de la base dans son cache) ; le mot de passe révélé vit 60 s au plus dans l'état d'un composant. Dans l'assistant, la variable de la base et ses variables liées sont retirées des variables envoyées.
- **Messages de l'agent (Q18a)** : liste fixe de 16 textes partagée par l'agent et le plan de contrôle (`proto::database_messages`, `known()`) ; un texte hors liste n'est jamais repris tel quel : « Cause inconnue. » pour l'état d'une base ou d'un réplica, « cause inconnue » dans un message de déploiement, `OP_FAILED` pour le résultat d'une opération.

## Conséquences

- Une application ne joint que les bases de son environnement ; un `staging` ne joint jamais la base de `production`, et une base n'a aucune sortie réseau.
- Un nœud compromis lit les bases qu'il héberge, comme les secrets des environnements qu'il héberge (ADR 0005) : les mots de passe sont dans le conteneur et les données dans le volume.
- Les identifiants d'une base ne s'affichent qu'après step-up, à un rôle qui écrit les bases ; tant que le périmètre par projet (tranche 6) n'existe pas, ce rôle les obtient pour **toutes** les bases de l'instance (`threat-model.md` R62). L'accroche du futur périmètre est `databases::store::project_of`.
- Supprimer une base efface ses données sans retour : aucune sauvegarde avant la tranche 4.
- Hors de cette ADR : sauvegardes et restauration (tranche 4), requêtes par seconde et alertes de stockage notifiées (tranche 5), périmètre par projet (tranche 6), console de base (tranche 7), montée de version majeure, promotion d'un réplica, rotation du compte administration, rotation sans coupure, base ou réplica sur un autre serveur que l'environnement, quota dur du stockage, TLS entre l'application et la base (trafic limité au réseau interne de la base), variables éclatées (`PGHOST`, `DB_PASSWORD`…).
