# Environnements d'un projet

Chaque projet a un environnement `production` et jusqu'à neuf autres (`staging`, `qa`, un environnement par client…), soit **10 au plus**. Chaque environnement a son **serveur**, sa **branche**, ses **domaines** et ses **variables** : ses builds et déploiements partent à l'agent de ce serveur, et le proxy de ce serveur sert ses domaines avec ses propres certificats. Décision et modèle de données : [ADR 0005](../adr/0005-placement-des-environnements.md). Serveurs distants (ajout, IP publiques, révocation) : [serveurs.md](serveurs.md).

Qui fait quoi (matrice des droits, `authz/matrix.rs`) :

| Geste | Qui | Confirmation |
|---|---|---|
| Voir les environnements, l'état d'un déplacement | tous les rôles | — |
| Créer un environnement, choisir son serveur, changer sa branche | développeur, admin, propriétaire (ops est en lecture seule sur les projets) | — |
| Copier aussi les secrets à la création | admin, propriétaire | — (audité) |
| Déplacer, terminer ou annuler un déplacement, supprimer | admin, propriétaire | mot de passe (+ second facteur) |

## 1. Créer un environnement

Panneau › un projet › sélecteur d'environnement (en haut de la page) › **Nouvel environnement**, ou `POST /api/projects/{id}/environments`.

- **Nom** : minuscules, chiffres et `-`, 63 caractères au plus, commençant par une lettre ou un chiffre ; unique dans le projet (`409 name_taken`) ; `production` est réservé. Un environnement **ne se renomme pas** : son nom est repris dans les images (`ciphera/<projet>-<env>`), la portée des variables globales et les URL.
- **Serveur** : n'importe quel serveur ni révoqué ni en drainage (`409 server_revoked`, `409 server_draining`) ; les serveurs indisponibles sont grisés avec la raison. Un serveur **hors ligne** peut être choisi (la création n'y envoie rien), mais un déploiement manuel y sera refusé tant qu'il n'est pas revenu (§ 7).
- **Branche** (projet Git) : obligatoire, différente de celle de la production et de tout autre environnement du projet (`409 branch_in_use`). Un projet image n'a pas de branche.
- **Copier depuis** : services et variables publiques sont copiés depuis un environnement du projet (production par défaut). Domaines, confirmations d'arguments de build et marques d'arrêt ne sont pas copiés.
- **Secrets** : **non copiés par défaut** (D3). Leurs clés sont rendues « à fournir » après la création (`secrets_to_provide`, jamais de valeur) : les saisir dans l'onglet Variables de l'environnement avant le premier déploiement. La case « Copier aussi les secrets » n'est proposée qu'à l'admin et au propriétaire (`403 copy_secrets_forbidden` pour un autre rôle) ; les secrets sont alors déchiffrés et rechiffrés côté serveur pour le nouvel environnement, jamais envoyés au navigateur, et l'audit `environment.create` compte les secrets copiés (nombre seulement).
- **Variables gérées par une base** (`DATABASE_URL`, `REDIS_URL`… d'une base reliée, [bases.md](bases.md) § 2) : **jamais copiées**, même avec « Copier aussi les secrets ». Une base n'est reliée qu'à un seul environnement : le nouvel environnement n'y a pas accès. Après la création, « Variables fournies par une base » les liste (`not_copied_managed`, noms seulement) ; créer une autre base pour ce nouvel environnement et la relier.

À la création, l'environnement reçoit son **domaine généré** `<env>.<projet>.<ip>.sslip.io` (IP publique de son serveur ; certificat demandé tout de suite) et les routes sont renvoyées aux serveurs.

> **Variables globales.** Une variable globale s'applique par **nom** d'environnement (Variables globales › portée). Un environnement nouvellement créé dont le nom figure dans la portée d'une globale reçoit cette globale, secrets compris, sans copie ni droit `Variables:Admin`. « Nouvel environnement » l'annonce pendant la saisie du nom (par exemple « 3 variables globales s'appliquent à l'environnement « staging », dont 2 secrets ») ; il ne montre que des nombres. Le détail (clés) se lit dans Variables globales (administrateur) ou, après la création, dans l'onglet Variables de l'environnement. API : `GET /api/projects/{id}/variables/globals?env=<nom>` (lecture des variables), compteurs seulement.

## 2. Branche et push

- Une branche par environnement, unique dans le projet (D4) : un push sur la branche de `staging` ne déploie que `staging`. La même livraison GitHub rejouée ne crée rien de plus.
- Production suit la branche des réglages Git du projet (onglet Git). Les autres environnements : onglet **Environnements** › branche, ou `PATCH /api/projects/{id}/environments/{env} { "branch": … }` (`409 production_branch_in_git_settings` pour la production).
- Les réglages de push (déploiement automatique, `[skip ci]`) restent ceux du projet.

## 3. Variables et secrets

Chaque environnement a ses propres variables (onglet Variables, sélecteur d'environnement en haut). Les secrets ne sont jamais relus par l'API. Les variables résolues ne partent qu'à l'agent du serveur de l'environnement, au moment du déploiement. Après une modification, l'environnement affiche « variables non appliquées » jusqu'au prochain déploiement réussi sur le serveur qui le sert.

Une variable **gérée par une base** (« Fournie par la base <nom> ») ne se modifie ni ne se supprime (`409 variable_managed_by_database`) ; l'import d'un `.env` la laisse intacte. Elle disparaît quand on délie la base, et elle est réécrite par Ciphera à chaque rotation du mot de passe ([bases.md](bases.md) § 2 et § 4).

## 4. Deploy hooks par environnement

Un deploy hook déploie **l'environnement choisi à sa création** (onglet Git › Deploy hooks, propriétaire ou admin, avec confirmation renforcée). L'URL du hook et le corps de l'appel ne choisissent jamais l'environnement : le secret d'un hook ne peut pas servir à déployer un autre environnement. Les hooks créés avant la v0.2 visent la production.

- Pour déployer `staging` par un hook, créer un hook pour `staging`.
- **Supprimer un environnement supprime ses deploy hooks** : la fenêtre de suppression annonce combien seront supprimés, l'audit `environment.delete` les nomme (identifiant et nom), et leur URL répond ensuite 404. Les systèmes qui les appelaient (CI, cron) sont à mettre à jour.
- Un hook vers un serveur hors ligne est mis en file, comme un push (§ 7).

## 5. Déplacer un environnement

Onglet **Environnements** › **Déplacer** (admin, propriétaire), choix du serveur de destination, confirmation renforcée. Un déplacement se fait en deux temps (D1) :

1. **Démarrer** : l'environnement est placé sur le nouveau serveur et un déploiement y est mis en file. **L'ancien serveur continue de servir** les domaines. Refusé si un déplacement est déjà en cours (`409 move_in_progress`), si c'est le même serveur (`409 same_server`), si un déploiement de l'environnement est en file ou en cours (`409 deployment_in_progress`), si la destination est hors ligne, en drainage ou révoquée, si ce serveur n'a pas encore confirmé un retrait précédent de cet environnement (`409 removal_pending`), ou si l'environnement est **relié à une base managée** (`409 environment_has_database` : une base reste sur son serveur ; le panneau remplace alors « Déplacer » par l'explication). Pour déplacer un tel environnement, délier d'abord la base (l'application perd l'accès) : elle reste sur l'ancien serveur, et ses données ne suivent pas.
2. **Bandeau de déplacement** (sur toutes les pages du projet) : état du déploiement sur le nouveau serveur et, pour chaque domaine personnalisé, où vise son DNS — « vise le nouveau serveur », « vise encore l'ancien serveur », « ne vise ni l'un ni l'autre », ou « inconnu » (résolution impossible pour le moment). Le domaine généré n'est pas résolu : il garde l'IP de l'ancien serveur jusqu'à la fin.
3. **Faire pointer les DNS** des domaines personnalisés vers les IP publiques du nouveau serveur (affichées dans la fenêtre de déplacement et sur la page du serveur). Tant qu'un DNS vise encore l'ancien serveur, même en partie, le domaine reste « en attente » : aucun verdict DNS négatif n'est compté, et le nouveau serveur ne demande pas son certificat.
4. **Terminer le déplacement** : actif seulement après un déploiement **réussi** sur le nouveau serveur depuis le début du déplacement (`409 move_not_ready` sinon). Le nouveau serveur prend alors toutes les routes, l'ancien reçoit l'ordre de retirer l'environnement (conteneurs, puis certificats), et le domaine généré est recréé avec l'IP du nouveau serveur, certificat demandé tout de suite.
5. **Annuler** à tout moment avant la fin : l'environnement revient sur l'ancien serveur, le nouveau reçoit l'ordre de retrait. Une annulation **ne purge jamais** de volumes.

**Ordre conseillé** : démarrer, attendre le déploiement réussi sur le nouveau serveur (le tester par son domaine généré ou une IP), changer les DNS, attendre que le bandeau montre « vise le nouveau serveur » pour chaque domaine, puis terminer. Terminer avant la propagation du DNS coupe le service pour les visiteurs dont le résolveur vise encore l'ancien serveur.

### Volumes et données

**Les données des volumes ne suivent pas le déplacement** (D6). À la fin, la case « Supprimer aussi les volumes sur l'ancien serveur » est **décochée** par défaut : les volumes restent sur l'ancien serveur, et l'environnement affiche « volumes restés sur `<serveur>` ». Avant de terminer, copier les données à la main (sauvegarde applicative, export de base, `docker volume` sur les deux serveurs) si l'application en a besoin. Ne cocher la case qu'une fois la copie vérifiée : la purge est définitive.

### Pendant un déplacement

- **Redémarrer et Arrêter** visent le déploiement réussi le plus récent : l'ancien serveur jusqu'au premier succès sur le nouveau, puis le nouveau. L'autre serveur **continue de servir** jusqu'à la fin du déplacement (le bandeau le rappelle) : après un Arrêter, il peut encore répondre aux visiteurs dont le DNS le vise.
- Journaux, services et statut suivent le même déploiement.
- Un retour arrière vers une image restée sur l'ancien serveur est refusé (`409 rollback_other_server`) : redéployer plutôt.
- L'ancien serveur garde son certificat jusqu'à la fin ; le nouveau émet le sien dès que le DNS vise sa nouvelle IP.

## 6. Supprimer un environnement

Onglet **Environnements** › **Supprimer** (admin, propriétaire) : saisir le nom exact de l'environnement, choisir pour les volumes (case **décochée** par défaut), confirmer par mot de passe (+ second facteur). Absent pour `production` (`409 production_environment` : supprimer le projet).

L'environnement est retiré de **tous les serveurs** où il a tourné (serveur courant, ancien serveur d'un déplacement, serveurs où des volumes sont restés), ses domaines et ses certificats sont retirés, ses variables et ses **deploy hooks** sont supprimés. Un serveur hors ligne reçoit l'ordre à sa reconnexion. Refusé pendant un déploiement (`409 deployment_in_progress`), et pendant une rotation ou un redémarrage en attente sur une base reliée (`409 op_pending`).

Une base managée reliée à l'environnement est **déliée, pas supprimée** : ses conteneurs sont détachés aussitôt, sa variable gérée disparaît avec l'environnement, la base et ses données restent (« non liée », [bases.md](bases.md) § 2). Supprimer le projet fait de même pour les bases de tous ses environnements.

## 7. Dépannage

| Symptôme | Cause probable | Que faire |
|---|---|---|
| `409 server_offline` au déploiement manuel, au redéploiement ou au retour arrière | L'agent du serveur de l'environnement n'est pas connecté (D7). Un push ou un deploy hook, eux, sont mis en file et échouent comme « présumé en échec » après 10 min si le serveur ne revient pas. | Attendre le retour du serveur ([serveurs.md](serveurs.md), « jamais en ligne »), ou déplacer l'environnement. |
| `409 server_revoked` | Serveur révoqué : plus rien n'y part, un push n'y met rien en file. | Une révocation est refusée tant qu'un environnement y est placé ; si c'est arrivé (base restaurée…), déplacer l'environnement. |
| `409 no_server` | Aucun serveur n'a pu être attribué (instance sans serveur local enregistré). | Créer ou réparer le serveur local (`ciphera init`), puis réessayer. |
| Bandeau « serveur en drainage » | Le serveur ne reçoit plus de nouvel environnement (D2) ; celui-ci continue d'être déployé. | Déplacer l'environnement avant de vider le serveur. |
| Pas de domaine généré, `409 no_node_ip` (domaine généré ou vérification d'un domaine) | **IP publique du serveur inconnue** : nœud derrière un NAT dont l'adresse vue n'est pas publique, ou IP effacée. | Page du serveur › IP publiques (propriétaire, admin, ops, avec le mot de passe) : saisir l'IP que le DNS doit viser (`422 ip_not_public` pour une adresse privée ou réservée). Serveur local : `CIPHERA_PUBLIC_IP` / `CIPHERA_PUBLIC_IP6`, puis redémarrer. |
| Certificat d'un domaine « en attente » pendant un déplacement | **Le DNS vise encore l'ancien serveur** (même une seule adresse) : le nouveau n'émet pas tant qu'il ne le voit pas viser sa nouvelle IP. | Corriger le DNS ; « Vérifier » dans l'onglet Domaines une fois propagé. |
| Domaine généré servi en HTTP (« HTTP, non chiffré ») pendant un jour après un changement d'IP | Changer l'IP publique d'un serveur recrée le domaine généré de ses environnements avec la nouvelle IP, mais **reporte sa première demande de certificat d'un jour** (un changement d'IP répété ne doit pas pouvoir épuiser les limites de l'autorité ACME par répétition). Si l'hôte ne change pas (IPv6 modifiée alors que le domaine utilise l'IPv4), rien n'est recréé. | Attendre ; le certificat arrive dans les 24 h. La fin d'un déplacement, elle, le demande tout de suite. |
| « Volumes restés sur `<serveur>` » | Déplacement terminé sans purge (D6), ou ancien serveur en protocole 6/7 (repli : conteneurs retirés un par un, volumes jamais purgés). | Copier les données si besoin. Pour les retirer : supprimer l'environnement avec la case volumes cochée (tous les serveurs où il a tourné), ou les retirer à la main sur l'ancien serveur (`docker volume ls`, puis `docker volume rm` après vérification ; le panneau continue alors d'afficher la mention). Un serveur révoqué ne reçoit plus d'ordre : ses volumes restent jusqu'à `uninstall.sh --purge`. |
| `409 removal_pending` en déplaçant vers un serveur | Ce serveur n'a pas encore confirmé le retrait précédent de cet environnement (hors ligne depuis). | Attendre qu'il revienne en ligne (l'ordre repart à la reconnexion), puis réessayer. |
| `409 move_not_ready` | Aucun déploiement n'a réussi sur le nouveau serveur depuis le début du déplacement. | Voir le déploiement dans le bandeau ; corriger l'échec et redéployer. |
| Révocation refusée : `409 server_has_environments` | Le serveur héberge ou quitte des environnements (liste dans le message). | Les déplacer ou les supprimer, puis révoquer ([serveurs.md](serveurs.md) § 8). |
| `409 environment_has_database` en déplaçant | L'environnement est relié à une base managée, qui ne change pas de serveur. | Délier la base ([bases.md](bases.md) § 2), ou garder l'environnement sur ce serveur. |
| `409 op_pending` en supprimant | Une rotation ou un redémarrage attend sur une base reliée. | Attendre la fin de l'opération ([bases.md](bases.md) § 4). |
| L'état DNS du bandeau reste « inconnu » | Résolveur en panne, délai dépassé (6 s par lecture), plus de 20 domaines (les suivants ne sont pas résolus), ou plafond de résolutions simultanées atteint sur le panneau. Le résultat d'une lecture complète est gardé 10 s. | Recharger dans quelques secondes ; vérifier le DNS avec `dig` depuis une autre machine. |
