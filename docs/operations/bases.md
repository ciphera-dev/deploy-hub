# Bases de données managées

Ciphera peut créer sur un serveur une base **PostgreSQL** (17, 16), **MySQL** (8.4), **MariaDB** (11.4, 10.11), **MongoDB** (8.0, 7.0) ou **Redis** (8), la relier à un environnement de projet, qui reçoit son adresse dans une variable secrète, révéler ses identifiants après confirmation, tourner son mot de passe et ajouter des réplicas en lecture PostgreSQL. Décision et modèle de données : [ADR 0006](../adr/0006-bases-de-donnees-managees.md). Modèle de menaces : [threat-model.md](../security/threat-model.md) § 3.8.

Chaque base tourne dans un conteneur sans port publié, **seule sur son réseau interne** (aucune sortie vers Internet ni vers l'hôte). Seuls les conteneurs de l'environnement relié rejoignent ce réseau. Son image est épinglée par digest dans Ciphera : on ne choisit que la version.

Qui fait quoi (matrice des droits, `authz/matrix.rs`, ressource `Databases`) :

| Geste | Qui | Confirmation |
|---|---|---|
| Voir les bases, leur état, leurs mesures | tous les rôles | — |
| Créer, augmenter le stockage, redémarrer, mettre à jour l'image, réplicas, tourner le mot de passe | développeur, ops, admin, propriétaire | confirmation dans le panneau pour la rotation (audité) |
| Révéler les identifiants | développeur, ops, admin, propriétaire | mot de passe (+ second facteur) |
| Relier, délier (écrit une variable) | développeur, admin, propriétaire (ops n'écrit pas les variables : `403 link_forbidden`) | — |
| Supprimer | admin, propriétaire | nom exact + mot de passe (+ second facteur) |

Tant que le périmètre par projet n'existe pas (tranche 6), un rôle qui écrit les bases agit sur **toutes** les bases de l'instance, y compris la révélation des identifiants ([threat-model.md](../security/threat-model.md) R62).

## 1. Créer une base

Panneau › **Bases de données** › **Nouvelle base**, ou `POST /api/databases`.

- **Nom** : 2 à 31 caractères, minuscules, chiffres et `-`, commençant par une lettre, sans `-` final ni `--` ; unique dans l'instance (`409 name_taken`). Refusés (`422 invalid_name`) : les noms qui commencent par `ciphera` ou `pg-`, et les noms réservés des moteurs (`postgres`, `public`, `none`, `template0`, `template1`, `admin`, `local`, `config`, `mysql`, `sys`, `root`, `default`, `information-schema`, `performance-schema`), ainsi que ceux qui finissent par `-r` suivi de chiffres (`shop-r1`, `a-r12`) : c'est la forme de l'adresse des réplicas (`shop-r1.db.internal` est le premier réplica de `shop`). Le compte de l'application porte le nom de la base, `-` remplacé par `_` (`shop-db` → `shop_db`), comme la base elle-même (PostgreSQL, MySQL, MariaDB, MongoDB).
- **Moteur et version** : liste de `GET /api/databases/engines` (`422 unknown_engine`, `422 unknown_version`). La version se choisit à la création et ne change plus de version majeure.
- **Serveur** : ni révoqué (`409 server_revoked`) ni en drainage (`409 server_draining`), et dont l'agent a déjà annoncé le protocole 8 (`409 agent_outdated` sinon, y compris pour un serveur jamais connecté). Un serveur hors ligne peut être choisi : la base est créée à son retour.
- **Stockage** : 10, 20, 50, 100 ou 200 Go (`422 invalid_storage`) ; voir § 6.
- **Relier tout de suite** (facultatif, avec le droit de relier) : projet et environnement, sur le même serveur (§ 2).

La base passe par l'état « en création » (téléchargement de l'image, initialisation, 3 min au plus pour être prête), puis « en marche » ou « en échec » avec la raison (§ 10).

Adresse dans le réseau de la base : `<nom>.db.internal`, port du moteur (5432, 3306, 27017 ou 6379). Elle n'est joignable que depuis les conteneurs de l'environnement relié.

## 2. Relier, délier

**Relier** : menu **Actions** › **Relier**, ou `PUT /api/databases/{id}/link { project_id, environment, variable?, replace? }`.

- Une base est reliée à **un seul environnement**, sur **le même serveur** qu'elle (`409 database_other_server`). Une base déjà reliée ailleurs : `409 already_linked` (la délier d'abord). Un environnement reçoit au plus 8 bases (`409 too_many_databases`).
- L'environnement reçoit une **variable secrète gérée** : `DATABASE_URL` (PostgreSQL, MySQL, MariaDB, MongoDB), `REDIS_URL` (Redis), ou le nom choisi (`422 invalid_variable`). Elle contient l'URL complète du compte application, par exemple `postgres://shop_db:<mot de passe>@shop-db.db.internal:5432/shop_db` (MariaDB utilise aussi le schéma `mysql://` ; MongoDB ajoute `?authSource=<compte>` ; Redis vise la base `/0`).
- Une variable de projet du même nom existe déjà dans l'environnement (saisie à la main ou générée à la création du projet) : `409 variable_exists`, sauf avec `replace: true` (case « Remplacer » dans le panneau). Une variable globale de même nom ne masque jamais la variable gérée.
- La variable gérée ne se modifie ni ne se supprime dans l'onglet Variables (`409 variable_managed_by_database`), et ne peut pas devenir un argument de build secret d'un projet Compose (même code : l'URL, mot de passe compris, resterait dans l'image après une rotation ou un délien ; une confirmation faite avant le lien n'envoie plus sa valeur au build) ; l'import d'un `.env` la laisse intacte (avertissement `managed_by_database`). Elle n'est jamais copiée à la création d'un autre environnement ([environnements.md](environnements.md) § 1).
- Refusé pendant un déplacement de l'environnement (`409 move_in_progress`) et pendant une opération en attente sur la base (`409 op_pending`, § 4).
- **Effet** : la variable et le réseau de la base n'arrivent qu'**au prochain déploiement** de l'environnement (« variables non appliquées » d'ici là). Redéployer après avoir relié.

**Délier** : menu **Actions** › **Délier**, ou `DELETE /api/databases/{id}/link`. La variable gérée est supprimée et l'agent **détache aussitôt** les conteneurs de l'environnement du réseau de la base, sans attendre un redéploiement : l'application perd l'accès à cet instant. La base et ses données restent (« non liée »).

Supprimer un environnement ou un projet délie aussi sa base, sans la supprimer.

## 3. Révéler les identifiants

Détail de la base › carte **Connexion** › **Afficher**, puis mot de passe (+ second facteur). API : `POST /api/databases/{id}/credentials { password, code? }`, réponse `Cache-Control: no-store`.

- Seul le compte **application** est révélé (utilisateur, mot de passe, hôte, port, base, URL), avec l'URL de chaque réplica. Les comptes administration et réplication ne le sont jamais.
- Chaque révélation est auditée (`database.credentials.reveal` : base, moteur, serveur, adresse IP ; jamais la valeur) ; un échec de confirmation aussi (`database.credentials.failure`). L'audit d'un échec de confirmation nomme la base visée.
- Le panneau garde le mot de passe en mémoire 60 s au plus : il l'efface au repli du détail, quand une opération se met en attente, et après une rotation réussie. « Copier » copie l'URL complète une fois le mot de passe révélé, la forme masquée avant. L'onglet CLI ne contient jamais le mot de passe.
- Pendant une rotation en attente, « Afficher » est grisé : le mot de passe révélé serait périmé.

## 4. Tourner le mot de passe

Détail › **Régénérer le mot de passe**, confirmation, ou `POST /api/databases/{id}/rotate` (réponse `202 { op_id }`). Seul le compte application tourne.

1. Ciphera tire un nouveau mot de passe, le garde chiffré sur l'opération et l'envoie à l'agent du serveur.
2. L'agent l'applique dans la base.
3. À l'accusé de l'agent, Ciphera adopte le nouveau mot de passe, réécrit la variable gérée et **redéploie automatiquement** l'environnement relié (déclencheur « manuel », auteur de la rotation).

**Coupure** : entre l'étape 2 et la fin du redéploiement, les **nouvelles connexions** de l'application échouent, parce qu'elle a encore l'ancien mot de passe. Les connexions déjà ouvertes restent en général ouvertes. Prévoir la rotation à un moment calme ; une application dont le pool se reconnecte souvent verra des erreurs pendant le redéploiement.

**Pendant l'opération** (rotation ou redémarrage en attente), sont refusés avec `409 op_pending` : mise à jour d'image, relier, délier, réplicas, stockage, nouvelle rotation ou nouveau redémarrage, et suppression de l'environnement relié. La suppression de la base reste possible.

**Si l'agent ne répond pas** (serveur hors ligne, accusé perdu) : l'opération reste en attente, avec le même identifiant ; l'agent la rejoue sans effet de plus. Ciphera la renvoie seul, à délai croissant (1, 2, 5, 10, puis toutes les 30 min), et à la reconnexion de l'agent. Dans le panneau, le bouton **Relancer** apparaît trois minutes après la demande (droit d'écriture) et la renvoie tout de suite. L'API (`POST /api/databases/{id}/ops/retry`) n'attend pas ces trois minutes : elle accepte la relance 30 s après le dernier envoi, ou tout de suite si l'ordre n'est jamais parti. Réponses :

- `202` : l'ordre est parti vers l'agent ;
- `409 no_pending_op` : plus rien n'attend ;
- `409 agent_offline` : agent hors ligne ou file d'envoi pleine (l'opération repartira seule) ;
- `409 agent_outdated` : agent en protocole inférieur à 8, à mettre à jour ;
- `409 op_abandoned` : l'opération ne pouvait pas repartir (ordre hors limites ou mot de passe illisible) ; elle vient d'être close en échec ;
- `429 retry_too_soon` : moins de 30 s après le dernier envoi.

Seule une relance partie est auditée (`database.op.retry`). Au bout de **24 h** sans réponse, l'opération est close en échec (audit `ok: false`, `reason: "no_ack"`) avec « Aucune réponse de l'agent en 24 heures : opération abandonnée. » pour un redémarrage, et « Aucune réponse de l'agent en 24 heures. L'agent a peut-être appliqué le nouveau mot de passe : lancez une nouvelle rotation. » pour une rotation. L'état du mot de passe dans la base est alors **inconnu** : lancer une nouvelle rotation (permise dès la clôture) ; si les applications n'arrivent plus à se connecter, c'est la cause probable. Un accusé qui arrive après la clôture est ignoré.

## 5. Réplicas en lecture (PostgreSQL)

Détail › **Ajouter un réplica** / **Retirer un réplica**, ou `PUT /api/databases/{id}/replicas { count }` (0 à 3 ; `422 too_many_replicas` au-delà, `422 replicas_unsupported` hors PostgreSQL).

- Chaque réplica est une copie en flux asynchrone, **en lecture seule**, sur le même serveur, dans le réseau de la base (`<nom>-r<n>.db.internal`). Aucune variable n'est injectée : son URL se révèle avec celle du primaire (§ 3), à mettre à la main dans une variable de l'application.
- Un réplica neuf copie tout le primaire avant d'être prêt (« pas encore synchronisé » tant que le flux n'est pas établi). Chaque réplica a son slot de réplication ; le primaire garde au plus 1 Go de journal pour un réplica en retard. Au-delà, le réplica est reconstruit sur un volume neuf (nouvelle copie complète).
- Retirer un réplica supprime son conteneur, son volume et son slot.
- Pas de promotion d'un réplica en primaire dans cette version.

## 6. Stockage indicatif et mesure

- La taille choisie (10 à 200 Go) est **indicative** : **aucun quota dur** n'est appliqué (les volumes Docker locaux n'en ont pas sans XFS `pquota`). Une base peut dépasser sa taille et remplir le disque du serveur, ce qui touche toutes ses applications et ses autres bases ([threat-model.md](../security/threat-model.md) R69). Surveiller le disque du serveur (Monitoring).
- L'agent mesure les données toutes les **5 minutes** (`du -sb` du dossier des données, dans le conteneur) et les connexions actives chaque minute. À **85 %** de la taille choisie, la base affiche « stockage presque plein ». Le volume des réplicas n'est pas mesuré.
- Connexions : rapportées au plafond du moteur quand il est fixe (PostgreSQL 100, MySQL et MariaDB 151, Redis 10 000) ; nombre seul pour MongoDB.
- La taille ne peut qu'**augmenter** (menu **Actions** › **Augmenter le stockage**, `PATCH /api/databases/{id} { storage_gb }` ; `422 storage_shrink` pour une taille plus petite).

## 7. Mise à jour d'image

Quand une nouvelle version de Ciphera change l'image épinglée d'une version (correctifs de la même branche, par exemple PostgreSQL 17.x), la base affiche « Mise à jour disponible ». Menu **Actions** › **Mettre à jour**, ou `POST /api/databases/{id}/update`.

- C'est l'utilisateur qui la lance : rien n'est mis à jour automatiquement.
- Le conteneur est recréé sur le même volume : **redémarrage court**, pendant lequel l'application perd ses connexions. MariaDB démarre avec `MARIADB_AUTO_UPGRADE=1` (mise à niveau des tables système).
- Pendant la recréation, la base repasse « en création » ; un déploiement de l'environnement relié mis en file à ce moment attend qu'elle soit prête.
- Pas de changement de version majeure (PostgreSQL 16 → 17) dans cette version.
- **Opérations anciennes** : au premier balayage après la mise à jour de Ciphera (dans la minute qui suit le démarrage), toute rotation ou tout redémarrage demandé depuis plus de 24 h et jamais accusé est clos en échec (voir § 4). Une opération restée en attente avant la mise à jour peut donc passer en échec d'un coup ; pour une rotation, en lancer une nouvelle.

## 8. Supprimer une base

Menu **Actions** › **Supprimer** (admin, propriétaire) : saisir le nom exact (`422 confirm_name_mismatch`), puis mot de passe (+ second facteur). API : `DELETE /api/databases/{id} { confirm_name, password, code? }`.

- **Les données sont effacées définitivement** : conteneurs, réplicas, volumes et réseau sont supprimés. **Aucune sauvegarde n'existe encore** (tranche 4) : exporter les données avant (`pg_dump`, `mysqldump`, `mongodump`… depuis un conteneur de l'application reliée).
- L'environnement relié perd l'accès à cet instant (ses conteneurs sont détachés avant la suppression du réseau), et sa variable gérée est supprimée.
- Un serveur hors ligne reçoit l'ordre de retrait à sa reconnexion.
- Supprimer l'organisation supprime toutes les bases.

## 9. Création automatique et « J'utilise ma propre base »

Dans l'assistant **Nouveau projet**, Ciphera analyse le dépôt (fichier Compose, Dockerfile, modèles `.env.example`, `.env.sample`, `.env.template` ; jamais `.env`) et repère les bases que l'application attend sans les déclarer comme service : variables `DATABASE_URL`, `POSTGRES_*`, `MYSQL_*`, `MARIADB_*`, `MONGO_*`, `REDIS_*`, `DB_*`…, moteur d'après le schéma lu (`postgres://`, `mysql://`…). Un moteur déjà servi par un service du fichier Compose ne donne pas de base.

- Pour chaque base attendue, un bloc « Base de données » annonce : « Ciphera va créer une base <moteur> sur <serveur> et fournir <VARIABLE> ». La base est créée sur le serveur de `production`, 10 Go, sous un nom dérivé du projet (`<projet>-db`, puis `-2`…), et reliée à `production`. Si le moteur est deviné (pas de schéma lu), PostgreSQL est proposé et se change.
- Le **premier déploiement attend** que la base soit prête (10 min au plus), puis échoue avec la raison.
- **J'utilise ma propre base** : la case demande l'adresse (champ secret, obligatoire) ; aucune base n'est créée, l'adresse devient une variable secrète ordinaire. En mode « Connecter à l'existant » (fichier Compose), la case est cochée d'office.
- Les variables liées à la base (`DB_USER`, `DB_PASSWORD`…) restent facultatives quand Ciphera crée la base : leurs valeurs se lisent dans Bases de données après la création (§ 3).
- Il faut pouvoir écrire les bases **et** les variables (développeur, admin, propriétaire) ; sinon la case est cochée et grisée. API : `POST /api/projects { …, databases: [{ engine, version?, variable }] }`, 5 bases au plus ; une variable à la fois dans `variables[]` et `databases[]` : `422 database_variable_conflict`. Rien n'est créé (ni projet ni base) si un contrôle échoue : `409 agent_outdated`, `409 no_server`, `409 server_draining`, `422 unknown_engine`…

## 10. Dépannage

| Symptôme | Cause probable | Que faire |
|---|---|---|
| Création refusée : `409 agent_outdated` | L'agent du serveur est en protocole 6 ou 7, ou ne s'est jamais connecté. | Mettre à jour l'agent ([serveurs.md](serveurs.md) § 3), attendre sa reconnexion, puis réessayer. |
| Base « en échec » : « Agent trop ancien : mettez à jour ce serveur. » | L'agent est redescendu sous le protocole 8 (réinstallation d'une version antérieure). Ses bases ne sont plus pilotées. | Remettre l'agent à jour ; l'état voulu repart à la reconnexion. |
| Base « en échec » : « La base n'a pas démarré à temps. » | Moteur pas prêt en 3 min : disque lent ou plein, mémoire insuffisante, processeur non pris en charge. **MongoDB 5 et plus exige AVX** sur amd64 : sur un processeur ou une machine virtuelle sans AVX, `mongod` s'arrête au démarrage et la base finit dans cet état (le message ne cite pas AVX). | Vérifier `grep -m1 -o avx /proc/cpuinfo` sur le serveur (aucune sortie : pas d'AVX ; activer le passage des instructions du processeur dans l'hyperviseur, ou choisir un autre moteur). Sinon, disque et mémoire du serveur (Monitoring), puis Redémarrer. |
| Base « en échec » : « Image introuvable. » | Le serveur n'a pas pu tirer l'image de Docker Hub (réseau, limite de débit anonyme de Docker Hub). | Vérifier l'accès de l'hôte à `registry-1.docker.io` ; Redémarrer la base ensuite. |
| Base « en échec » : « Image hors catalogue. » | Image refusée par l'agent (agent et plan de contrôle de versions différentes). | Mettre le plan de contrôle et l'agent à la même version. |
| Base « en échec » : « Initialisation de la base incomplète. » | Initialisation interrompue au premier démarrage (arrêt du serveur, disque plein) ; l'image ne la rejoue pas sur un volume déjà écrit. | Supprimer la base et la recréer (elle n'a encore aucune donnée utile). |
| Base « en échec » : « Réseau de la base indisponible. » ou « Démarrage de la base impossible. » | Erreur Docker sur le serveur. | `journalctl -u ciphera-agent` et `journalctl -u docker` sur le serveur ; Redémarrer la base. |
| Un déploiement reste « en file » | Sa base reliée est « en création » (création, mise à jour d'image, recréation) : le déploiement l'attend, 10 min au plus, puis échoue avec « La base <nom> n'est pas prête après 10 minutes. » ou « La base <nom> n'a pas démarré : <raison> ». Une base en échec **après** avoir tourné ne bloque pas les déploiements. | Attendre ; sinon voir l'état de la base (lignes ci-dessus) et redéployer une fois la base prête. |
| Déploiement en échec : agent trop ancien pour les bases | L'environnement est relié à une base et l'agent de son serveur est sous le protocole 8 (`409 agent_outdated` pour un déploiement manuel). | Mettre l'agent à jour. |
| `409 op_pending` sur un geste | Une rotation ou un redémarrage attend l'accusé de l'agent (§ 4). | Attendre la fin de l'opération (bannière du détail). **Relancer** trois minutes après la demande (sauf `429 retry_too_soon`) ; échec automatique après 24 h (§ 4). |
| L'application n'arrive plus à se connecter après une rotation | Le redéploiement automatique n'a pas encore fini, ou a échoué : l'application a l'ancien mot de passe. Ou rotation close après 24 h sans accusé : l'agent a peut-être appliqué le nouveau mot de passe, que Ciphera n'a pas adopté. | Voir le déploiement de l'environnement ; redéployer. Sinon, lancer une nouvelle rotation. |
| Serveur hors ligne | L'agent n'est pas connecté : rien ne part. Création, opérations et retraits restent en attente et repartent à la reconnexion. Les identifiants restent révélables (ils sont lus sur le plan de contrôle). | Voir [serveurs.md](serveurs.md) (« jamais en ligne ») ; l'état se rattrape seul au retour. |
| `409 database_other_server` en reliant | L'environnement est placé sur un autre serveur que la base. | Relier un environnement du même serveur. Une base ne change pas de serveur dans cette version. |
| `409 environment_has_database` en déplaçant un environnement | Une base reliée reste sur son serveur. | Délier la base (l'application perd l'accès), ou garder l'environnement sur ce serveur. |
| `409 server_has_databases` en révoquant un serveur | Le serveur porte des bases (liste dans le message). | Les supprimer d'abord (exporter les données avant). |
| `403 link_forbidden` | Le rôle ops écrit les bases mais pas les variables. | Demander à un développeur, un admin ou au propriétaire. |
| MySQL 8.4 : le client refuse la connexion (« caching_sha2_password requires secure connection », ou clé publique) | MySQL 8.4 authentifie le compte par `caching_sha2_password`, qui demande TLS ou la récupération de la clé publique du serveur. | Activer TLS dans le client (le serveur génère ses certificats) ou l'option de récupération de la clé publique (`allowPublicKeyRetrieval=true`, `get-server-public-key`). |
| Redis : `NOPERM` sur `INFO`, `KEYS`, `FLUSHDB`, `CONFIG`… | Le compte application n'a pas les commandes d'administration ni les commandes « dangereuses » de Redis (`-@admin -@dangerous`). Certains clients (par exemple BullMQ) appellent `INFO`. | Configurer le client pour s'en passer quand il le permet ; sinon utiliser une autre base ou une instance Redis déclarée dans le fichier Compose. |
| Un réplica reste « pas encore synchronisé » | Copie initiale en cours (grosse base), primaire injoignable, ou réplica reconstruit après un retard de plus de 1 Go de journal. | Attendre la fin de la copie ; voir l'état du primaire. |

Journaux utiles : sur le serveur, `journalctl -u ciphera-agent` (sans aucun mot de passe ni sortie des commandes de la base) ; journal d'audit du panneau (`database.*`).
