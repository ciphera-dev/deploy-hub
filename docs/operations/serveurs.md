# Serveurs distants

Ce guide s'adresse à l'administrateur d'une instance Ciphera qui veut ajouter un second serveur, le gérer depuis le panneau, puis le retirer. Les détails de l'installeur (`install.sh --join`, comptes, unités, fichiers posés sur le nœud) sont dans [installation.md](installation.md#ajouter-un-serveur-distant---join) ; les certificats de l'instance dans [certificats.md](certificats.md) ; le modèle de menaces dans [../security/threat-model.md](../security/threat-model.md#36-serveurs-distants-v02-tranche-1).

Vocabulaire :

- **plan de contrôle** : le serveur où tourne le panneau (`ciphera.service`). Il apparaît dans la liste sous le nom réservé `local` ;
- **serveur distant** (ou nœud) : un serveur ajouté par `install.sh --join`. Il n'exécute que l'agent, le proxy, l'updater et l'assistant root (`ciphera-nodeop.*`) ;
- **lien des agents** : la connexion QUIC + mTLS (UDP, port 7443 par défaut) que chaque agent ouvre vers le plan de contrôle. Le plan de contrôle n'ouvre jamais de connexion vers un nœud.

En tranche 1 de la v0.2, un serveur distant est enrôlé, visible et géré, mais ne reçoit pas encore de déploiement : le serveur `local` reste la seule cible.

## 1. Ouvrir le lien des agents

Par défaut, le lien n'écoute que la boucle locale (`127.0.0.1`) : seul l'agent du plan de contrôle s'y connecte. Tant que c'est le cas, le panneau refuse de créer un jeton de jonction (`409 link_not_reachable`).

Sur le plan de contrôle, dans `/etc/ciphera/ciphera.env` (`root:ciphera`, 0640) :

```sh
CIPHERA_AGENT_LINK_BIND=0.0.0.0
CIPHERA_PUBLIC_IP=203.0.113.7      # IPv4 publique du plan de contrôle, si elle n'est pas déjà posée
```

puis `sudo systemctl restart ciphera`. Le journal du service le rappelle à chaque démarrage : « lien agent ouvert sur 0.0.0.0:7443 (CIPHERA_AGENT_LINK_BIND) ».

| Variable | Défaut | Rôle |
|---|---|---|
| `CIPHERA_AGENT_LINK_BIND` | `127.0.0.1` | Adresse d'écoute du lien : `0.0.0.0`, `::` ou une adresse précise de la machine. `127.0.0.1` reste toujours écouté en plus, pour l'agent local. Refusées au démarrage, avec la raison : nom d'hôte, port, IPv4 mappée (`::ffff:a.b.c.d`) ou compatible, lien-local IPv6, diffusion, multicast. |
| `CIPHERA_AGENT_LINK_PORT` | `7443` | Port UDP du lien. |
| `CIPHERA_PUBLIC_IP` | détectée par `install.sh` | IP que les nœuds viseront, pour l'enrôlement (port du panneau) puis pour le lien (port du lien). Doit être une IPv4 publiable. |
| `CIPHERA_PANEL_PORT` | `8443` | Port TCP de l'accès direct du panneau, où passe l'enrôlement. |

Refus possibles à la création d'un jeton, tous en `409` avec une explication affichée par le panneau :

| Code | Cause | Correction |
|---|---|---|
| `link_not_reachable` | `CIPHERA_AGENT_LINK_BIND` est une boucle locale. | Poser `0.0.0.0`, `::` ou l'IP de la machine, redémarrer. |
| `public_ip_unknown` | `CIPHERA_PUBLIC_IP` absente, ou inutilisable (boucle locale, non spécifiée, lien-local, diffusion, multicast). | Poser l'IPv4 publique, redémarrer. |
| `public_ip_not_ipv4` | IP publique en IPv6 : l'accès direct du panneau n'écoute qu'en IPv4. | Poser l'IPv4 publique. |
| `link_family_mismatch` | Le lien écoute une IPv6 précise : il ne recevrait pas l'IPv4 annoncée. | Poser `0.0.0.0`, l'IPv4 de la machine ou `::`. |
| `ops_signer_unavailable` | La clé de signature des ordres (`/etc/ciphera/tls/ops-sign.key`) n'a pas pu être lue ni créée : un serveur enrôlé maintenant ne pourrait recevoir aucune action. | Voir le journal du service (`journalctl -u ciphera`), corriger le fichier (§ 7), redémarrer. |

### Pare-feu

Sur le plan de contrôle, autoriser **depuis les nœuds** :

- **UDP 7443** (lien des agents), en permanence ;
- **TCP 8443** (enrôlement), au moins pendant l'ajout d'un serveur.

Rien n'est à ouvrir sur un nœud : son agent ne fait que des connexions sortantes. Limiter l'UDP 7443 aux adresses des nœuds est recommandé : le port est protégé par mTLS, mais quelques sources peuvent occuper le budget des poignées de main et retarder la reconnexion des agents distants (jamais celle de l'agent local).

### Plan de contrôle derrière un NAT

Cas d'un cloud qui donne une IP privée à la machine et une IP publique à l'extérieur :

- `CIPHERA_PUBLIC_IP` = l'IPv4 **publique** (celle que les nœuds joignent) ;
- `CIPHERA_AGENT_LINK_BIND` = `0.0.0.0` ou l'IP **privée** de la machine (une IP privée est acceptée : le panneau ne vérifie que la famille) ;
- sur le routeur ou le groupe de sécurité du cloud : rediriger **UDP 7443** et **TCP 8443** de l'IP publique vers l'IP privée, sans changer les ports (la chaîne de jonction et le lien utilisent les ports configurés).

Le certificat du lien porte le nom `localhost`, et c'est ce nom que l'agent vérifie : l'IP privée inscrite dans le certificat par `ciphera init` ne gêne pas. Derrière un NAT, l'adresse d'un nœud affichée par le panneau est celle que le plan de contrôle voit (souvent celle du routeur du nœud).

### Écoute sur `::`

Avec `CIPHERA_AGENT_LINK_BIND=::`, le panneau suppose la double pile : sous Linux, une socket sur `::` reçoit aussi l'IPv4 tant que `net.ipv6.bindv6only` vaut `0` (le défaut). Le panneau ne peut pas le vérifier. Si `sysctl net.ipv6.bindv6only` affiche `1` sur le plan de contrôle, les nœuds n'atteindront pas le lien en IPv4 : utiliser `0.0.0.0`, ou remettre ce réglage à `0`. Les adresses IPv4 des agents vues sur `::` (`::ffff:a.b.c.d`) sont ramenées à leur forme IPv4 avant d'être enregistrées.

### Écoute d'enrôlement quand l'accès direct est fermé

Quand un domaine du panneau est confirmé, l'accès direct `https://<IP>:8443` se ferme : le panneau n'est plus servi que par son domaine. La chaîne de jonction vise pourtant toujours `https://<IPv4 publique>:8443`, parce que l'agent épingle la clé du certificat auto-signé de l'accès direct (§ 2). Le plan de contrôle ouvre donc sur ce port, **tant qu'un jeton peut encore aboutir**, une écoute réduite qui ne répond qu'à `POST /v1/agents/enroll` (404 pour tout le reste, sans redirection), avec les mêmes plafonds de connexions que l'accès direct. Elle se referme d'elle-même quand plus aucun jeton n'est utilisable (journal : « ecoute d'enrolement … ouverte (ajout de serveur en cours) » puis « acces direct … ferme »). Le TCP 8443 doit donc rester ouvert aux nœuds pendant un ajout, même avec un domaine confirmé.

## 2. Ajouter un serveur

Seul le **propriétaire** crée un jeton, avec son mot de passe (et son second facteur s'il en a un).

1. Panneau › **Serveurs** › **Ajouter un serveur** : nom (1 à 64 caractères parmi lettres, chiffres, `-`, `_`, `.`, commençant par une lettre ou un chiffre ; `local` est réservé ; unique parmi les serveurs non révoqués et les jetons en attente), puis confirmation.
2. Le panneau affiche une seule fois, chacune avec son bouton de copie, la commande à lancer **en root** sur le nouveau serveur et la chaîne de jonction `cj1_…`, valable **1 heure**, à usage unique :

   ```sh
   curl --proto '=https' --tlsv1.2 -fsSL https://get.ciphera.ch/install.sh | sudo sh -s -- --join-prompt
   ```

   La commande ne contient pas la chaîne : l'installeur la demande sans écho (`--join-prompt`, voir plus bas « La chaîne de jonction pendant l'installation ») ; coller alors la chaîne affichée à part. Dans la réponse de `POST /api/servers/join-tokens`, `command` est cette commande et `join` la chaîne.

   Sans navigateur : `sudo ciphera admin create-join-token --name <nom>` sur le plan de contrôle imprime la chaîne `cj1_…` (même jeton, mêmes contrôles, audit `server.join_token.create.cli`). Comme le panneau, elle refuse si la clé de signature des ordres (`/etc/ciphera/tls/ops-sign.key`) est absente ou illisible (`ops_signer_unavailable`, § 7).
3. La fenêtre suit l'enrôlement (sondage toutes les 2 s) : « en attente », « le serveur se connecte… », puis « serveur ajouté ». Au bout d'une heure sans contact : « jeton expiré », en créer un autre.

Au plus 10 jetons en attente à la fois (`409 too_many_pending`) ; un nom déjà pris donne `409 name_taken`.

Ce que contient la chaîne `cj1_…` : l'URL directe du panneau (`https://<IPv4 publique>:<CIPHERA_PANEL_PORT>`), l'**épingle** (SHA-256 de la clé publique de `/etc/ciphera/tls/panel.crt`, stable au renouvellement du certificat) et le jeton. L'agent refuse tout serveur qui ne présente pas cette clé, avant d'envoyer quoi que ce soit.

### Ce que fait la commande

Résumé (détail dans [installation.md](installation.md#ajouter-un-serveur-distant---join)) : vérification des signatures de la release, installation de l'agent, du proxy et de l'updater, création du compte `ciphera-agent`, puis `ciphera-agent join` : l'agent génère sa clé (ECDSA P-256, qui ne quitte jamais le serveur), envoie une demande de certificat avec le jeton, attend la signature par le signataire root du plan de contrôle, puis écrit son identité dans `/etc/ciphera-agent` (donnée au compte `ciphera-agent`) et la confiance des ordres signés dans `/etc/ciphera-nodeop` (`ops.pub`, `server-id`, toujours remplacés par ceux de cette jonction). Docker doit être présent (`--install-docker` pour l'installer) ; sinon la chaîne est refusée **avant** d'être consommée.

La clé publique des ordres est obligatoire : un panneau qui ne la rend pas est refusé par l'agent, sans rien écrire. De son côté, un panneau dont la clé d'ordres est illisible répond `503 enroll_unavailable` à tout enrôlement, **avant** de lire le jeton : la chaîne reste utilisable une fois la clé réparée (§ 7). Si `ciphera-agent join` ne peut pas donner l'identité au compte `ciphera-agent`, l'installation échoue (rien n'est démarré).

Si la commande échoue en cours de route (panneau injoignable, attente trop longue), la relancer telle quelle tant que la chaîne est valable : la clé déjà liée au jeton est reprise et le panneau rend le même certificat, sans créer de second serveur.

### La chaîne de jonction pendant l'installation

La chaîne vaut l'ajout d'un serveur à l'instance tant qu'elle n'a pas servi (usage unique, liée à la clé du premier agent qui l'a présentée ; expiration au bout d'une heure). Trois façons de la donner à `install.sh`, de la plus sûre à la moins sûre :

- **`--join-prompt`** (recommandé) : l'installeur demande la chaîne sur le terminal, sans écho, même quand le script arrive par un tube :

  ```sh
  curl --proto '=https' --tlsv1.2 -fsSL https://get.ciphera.ch/install.sh | sudo sh -s -- --join-prompt
  ```

  Coller la chaîne `cj1_…` à l'invite « Chaine de jonction », puis Entrée. L'écho du terminal est rétabli dans tous les cas (saisie, Ctrl-C, erreur). La saisie est demandée même avec `--non-interactive` ; sans terminal (`/dev/tty`), l'option est refusée : utiliser `--join-file`.
- **`--join-file <chemin>`** (installation automatisée) : la chaîne est lue dans un fichier **ordinaire**, appartenant à **root**, en **0600 au plus**, de **4 Kio au plus**, qui n'est **pas un lien symbolique** ; sinon l'installation s'arrête avant tout téléchargement et le fichier est laissé en place. Le fichier est ouvert une seule fois et vérifié sur ce qui a été ouvert (pas de course entre vérification et lecture). Dès que la chaîne y est reconnue (`cj1_…`), le fichier est **effacé**, que l'installation réussisse ou non : en cas d'échec, le recréer avant de relancer. Un fichier dont le contenu n'est pas une chaîne n'est jamais effacé.

  ```sh
  sudo install -m 0600 -o root -g root /dev/null /root/ciphera-join
  sudo sh -c 'cat >/root/ciphera-join'   # coller la chaîne, Entrée, puis Ctrl-D
  curl --proto '=https' --tlsv1.2 -fsSL https://get.ciphera.ch/install.sh | sudo sh -s -- --join-file /root/ciphera-join
  ```
- **`--join <chaîne>`** (déconseillé, gardé pour les scripts existants) : la chaîne figure dans la ligne de commande de `sh` pendant l'installation, donc dans la liste des processus (`ps`) et le journal de `sudo`, et dans l'historique du shell. L'installeur le rappelle par un avertissement. Avec bash, précéder la commande d'une espace (et `HISTCONTROL=ignorespace`).

Une seule de ces trois options à la fois. La forme `--join=cj1_…` (option et valeur collées) est refusée, sans répéter la valeur. Quelle que soit l'option, la chaîne n'apparaît jamais dans une trace `sh -x` : l'installeur coupe la trace dès qu'une option commence par `--join`. Ensuite, elle passe à `ciphera-agent join` par un fichier 0600 d'un dossier root sous `/run`, effacé aussitôt.

Dans tous les cas : lancer la commande sur une machine neuve, sans autre utilisateur connecté, et ne jamais coller la chaîne dans un ticket, un chat ou une capture d'écran.

### Limiter les actions root dès l'installation

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://get.ciphera.ch/install.sh | sudo sh -s -- --join-prompt --no-root-access-ops
```

écrit `/etc/ciphera-nodeop/policy` sans `set_ssh_keys` ni `reset_root_password` : le panneau pourra redémarrer le serveur et le mettre à jour, jamais toucher aux clés SSH ni au mot de passe de root. Voir § 4.

## 3. Ordre des mises à jour

**Toujours le plan de contrôle d'abord, les nœuds ensuite.**

- Le plan de contrôle parle les versions 6 à 8 du protocole et choisit la plus basse des deux avec chaque agent : un nœud resté une version en arrière reste connecté et ne reçoit jamais un message qu'il ne sait pas lire.
- L'inverse ne marche pas : un agent plus récent qu'un plan de contrôle d'avant la négociation est refusé (`VERSION_MISMATCH`), s'arrête, et systemd le relance en boucle jusqu'à la mise à jour du plan de contrôle. Le panneau affiche alors sous le serveur : « Version du protocole incompatible : … Mettez à jour Ciphera sur ce serveur. »
- Les actions root ne partent qu'en ordres signés (protocole 8). Un agent en version 6 ou 7 reçoit `409 agent_outdated` pour **toute action root** (redémarrage, mises à jour du système et de l'agent, clés SSH, mot de passe root), y compris « Mettre à jour l'agent » ; seul le renouvellement du certificat, qui passe par le lien et non par l'assistant root, reste possible. Un tel nœud se met à jour à la main, sur le nœud :

  ```sh
  sudo ciphera-cli updater --version vX.Y.Z
  ```

- Un agent en protocole 8 se met à jour depuis la page du serveur, action « Mettre à jour l'agent » (version `vX.Y.Z`). Si l'agent rapporte déjà cette version : `409 already_on_version`. L'issue est confirmée quand l'agent revient avec la version demandée (rapprochement à la reconnexion, dans les 2 heures).

La liste des serveurs signale « agent à mettre à jour » dès que la version du protocole d'un agent est plus basse que celle du plan de contrôle.

- **Nœud installé avant la tranche 2 (P09)** : le fichier root `/etc/systemd/system/ciphera-proxy.service.d/10-node.conf` (`CIPHERA_PROXY_PANEL_REDIRECT=off` : le proxy d'un nœud ne redirige plus les hôtes IP vers le panneau, qu'un nœud n'a pas) est posé par `install.sh` et par l'updater. Sur un nœud installé avant, l'updater de la version installée calcule la mise à jour : le fichier n'arrive qu'à la **mise à jour suivante** (aucune version publiée n'a encore de mode nœud, donc aucune installation réelle n'est concernée à ce jour). Vérifier sur le nœud : `systemctl cat ciphera-proxy.service`.
- **Bases managées : protocole 8 exigé.** Une base ne se crée que sur un serveur dont l'agent a déjà annoncé le protocole 8 (`409 agent_outdated` sinon, y compris pour un serveur jamais connecté). Un agent redescendu sous 8 fait passer ses bases « en échec » (« Agent trop ancien : mettez à jour ce serveur. ») ; un déploiement d'un environnement relié à une base y est refusé. Voir [bases.md](bases.md).
- **Un nœud en protocole 6 ou 7 ne reçoit jamais `RemoveEnvironment`** : à la fin d'un déplacement ou à la suppression d'un environnement, le panneau retire ses conteneurs un par un, sans toucher aux volumes, et l'environnement affiche « volumes restés sur `<serveur>` » ([environnements.md](environnements.md)).
## 4. Gérer un serveur

Page Serveurs › un serveur. Les informations système (nom d'hôte, OS, noyau, architecture, version de l'agent) sont **déclarées par l'agent** : elles s'affichent comme telles et ne servent jamais à une décision. L'état « en ligne » vient de la connexion en cours sur le lien.

| Action | Qui | Confirmation |
|---|---|---|
| Renommer, mettre en drainage | owner, admin, ops | — |
| Modifier les IP publiques | owner, admin, ops | mot de passe (+ second facteur) ; changement audité `server.public_ip` |
| Redémarrer, mettre à jour le système, mettre à jour l'agent, renouveler le certificat | owner, admin, ops | mot de passe (+ second facteur) |
| Déposer les clés SSH, réinitialiser le mot de passe root, révoquer | propriétaire seulement | mot de passe (+ second facteur) |

La page du serveur affiche aussi le **nombre de bases managées** qu'il porte, avec un lien vers Bases de données ([bases.md](bases.md)). Un serveur en drainage ne reçoit pas de nouvelle base (`409 server_draining`) ; ses bases existantes continuent de tourner.

Le serveur `local` ne se révoque, ne se draine ni ne se renomme (`409 local_server`), et n'a pas d'assistant root : ni redémarrage, ni mises à jour, ni clés SSH, ni mot de passe root depuis le panneau. Seul le renouvellement de son certificat y est possible.

Une seule action à la fois par serveur (`409 op_in_progress`). États d'une action : « en cours », « terminé », « refusé par le serveur » (refus de l'assistant root : politique, système non pris en charge, clé SSH refusée ; le motif s'affiche dessous), « échoué », « sans réponse ». Une action sans issue au bout de **35 minutes** passe « sans réponse » (panneau redémarré pendant l'action, réponse perdue) : vérifier l'état du serveur avant de la relancer.

Les issues sont **rapportées par le serveur** : elles viennent de l'agent du nœud et ne sont pas prouvées par root. Pour un redémarrage, « terminé » veut dire que l'assistant root a lancé `systemctl reboot` ; le retour du serveur en ligne est la vraie confirmation. Pour le renouvellement du certificat, l'état affiché est « renouvellement demandé » ; le nouveau certificat arrive ensuite par le lien.

### IP publiques

Chaque serveur porte une IPv4 et une IPv6 publiques (facultatives) : ce sont les adresses que **le DNS des domaines de ses environnements** doit viser, et celle de son domaine généré (`<env>.<projet>.<ip>.sslip.io`, IPv4 de préférence, sinon IPv6 à tirets).

- **Serveur local** : recopiées de `CIPHERA_PUBLIC_IP` et `CIPHERA_PUBLIC_IP6` à chaque démarrage ; elles ne se modifient pas dans le panneau (`409 local_server`).
- **Nœud distant** : proposées à l'enrôlement d'après l'adresse vue sur le lien, si elle est publique. **Derrière un NAT**, l'adresse vue est souvent celle du routeur, ou une adresse privée (aucune IP retenue) : la corriger sur la page du serveur, section IP publiques (confirmation par mot de passe, plus le code du second facteur : `422 password_required` sans mot de passe ; un mot de passe faux est compté et audité `server.public_ip.failure`). Une adresse privée, de boucle locale, lien-local, CGNAT, multicast ou réservée est refusée (`422 ip_not_public`) ; les plages de documentation restent admises.
- **Effet d'un changement** : le domaine généré des environnements placés sur ce serveur est recréé avec la nouvelle IP (première demande de certificat reportée d'un jour, voir [environnements.md](environnements.md) § 7), les routes sont renvoyées et l'ancien certificat retiré. Si l'hôte du domaine généré ne change pas, rien n'est recréé. Un environnement en cours de déplacement garde son domaine jusqu'à la fin du déplacement. Les DNS des domaines personnalisés sont à modifier à la main.
- La page du serveur liste aussi les **environnements hébergés** (`GET /api/servers/{id}/environments`), y compris ceux qui le quittent pendant un déplacement.

### Comment une action arrive sur le nœud

1. Le panneau signe l'ordre au moment de l'envoi avec `/etc/ciphera/tls/ops-sign.key` (Ed25519) : identifiant de l'action, serveur visé, échéance de **10 minutes**, action.
2. L'agent le dépose tel quel dans `/var/lib/ciphera-agent/node-ops/<op_id>.json` ; `ciphera-nodeop.path` lance l'assistant root (`ciphera-agent node-op`, une demande toutes les 5 s au plus).
3. L'assistant vérifie, dans l'ordre : la clé `/etc/ciphera-nodeop/ops.pub`, la signature, le serveur visé (`/etc/ciphera-nodeop/server-id`), l'échéance (2 minutes de décalage d'horloge tolérées), puis note l'identifiant dans `/var/lib/ciphera-nodeop/seen` (un ordre n'est exécuté qu'une fois), et enfin applique la politique du serveur.
4. Il exécute l'action avec des arguments fixes, dans une unité transitoire `ciphera-nodeop-<op_id>-<étape>.service`, et dépose le résultat que l'agent remonte au panneau.

### Politique du serveur

`/etc/ciphera-nodeop/policy` (root 0644, facultatif) liste les actions permises, une par ligne : `reboot`, `system_update`, `agent_update`, `set_ssh_keys`, `reset_root_password` ; lignes vides et commentaires `#` admis.

- **Sans ce fichier, tout est permis.**
- Une action absente est refusée (« refusé par la politique de ce serveur ») et n'est jamais exécutée.
- Fichier vide : aucune action permise. Fichier illisible ou malformé (nom inconnu, blanc autour d'un nom, doublon, lien symbolique, propriétaire autre que root, modifiable par d'autres) : tout est refusé.
- La politique se modifie **sur le nœud**, en root ; le panneau ne peut pas la changer. Retirer le fichier pour tout permettre de nouveau.

C'est la limite de ce qu'un panneau compromis peut faire sur ce nœud : avec la clé d'ordres, il peut lancer toute action permise par la politique.

## 5. Clés SSH et resynchronisation

Ciphera ne se connecte jamais en SSH. Il dépose seulement les clés publiques choisies dans un bloc délimité de `/root/.ssh/authorized_keys` du nœud (`# BEGIN CIPHERA` … `# END CIPHERA`), pour l'accès de secours de l'administrateur. Les lignes hors du bloc ne sont jamais touchées.

- **Clés de l'instance** (Serveurs › Clés SSH) : 50 au plus. Types admis : `ssh-ed25519`, `ecdsa-sha2-nistp256/384/521`, `ssh-rsa` de 3072 bits au moins ; une seule ligne, sans option (`command=`, `from=`…), 1024 octets au plus. Une clé privée collée par erreur est refusée sans être recopiée (`private_key`).
- **Générer une clé dans le navigateur** : la paire est créée localement (Ed25519, ou ECDSA P-256 si le navigateur ne propose pas Ed25519) ; seule la clé publique est envoyée. La clé privée est proposée une fois en téléchargement (`ciphera-<nom>.pem`, PKCS#8), puis oubliée. Pour l'utiliser : `chmod 600 ciphera-<nom>.pem` puis `ssh -i ciphera-<nom>.pem root@<serveur>`. Une clé **Ed25519 en PKCS#8** demande un OpenSSH récent (vérifié avec OpenSSH 10.6) ; avec un client plus ancien qui la refuse, utiliser plutôt une clé générée par `ssh-keygen -t ed25519` et importer sa ligne publique.
- **Déposer** (propriétaire, bouton « Déposer les clés » du serveur) : la liste choisie remplace tout le bloc, 20 clés au plus par serveur. C'est une action serveur comme les autres (ordre signé, politique `set_ssh_keys`, une action à la fois).

**Supprimer une clé de l'instance ne la retire d'aucun serveur.** Chaque serveur qui la portait est marqué « à resynchroniser » ; tant que le propriétaire n'a pas refait le dépôt sur ce serveur, la clé supprimée **reste dans `authorized_keys` avec un accès root**. Le marqueur tombe quand un dépôt demandé après la suppression réussit. La page affiche aussi l'état du dernier dépôt : refusé, en échec ou sans réponse, le bloc du nœud peut différer de ce que montre le panneau (« désynchronisé »). En cas de doute, vérifier sur le nœud : `sudo sed -n '/^# BEGIN CIPHERA$/,/^# END CIPHERA$/p' /root/.ssh/authorized_keys`.

## 6. Mot de passe root

Propriétaire seulement, avec mot de passe et second facteur. L'assistant root génère un mot de passe aléatoire de 24 caractères, l'applique par `chpasswd`, et le remet à l'agent par un fichier 0600 sous `/run` effacé aussitôt lu ; il n'est jamais écrit sur disque.

Dans le panneau, il est gardé **en mémoire seulement**, jamais en base ni dans les journaux, et affiché **une seule fois**, à la personne qui l'a demandé (lecture auditée `server.op.root_password.read`, sans le secret). Il est perdu, et root a alors un mot de passe que personne ne connaît, si :

- il n'est pas lu dans les **10 minutes** ;
- le service du panneau redémarre avant la lecture ;
- l'assistant root ne peut pas le remettre à l'agent (l'action finit « échoué » : « Mot de passe root changé mais non transmis à temps (effacé) : relancer l'action »).

Dans tous ces cas : relancer la réinitialisation. Pour l'interdire sur un serveur, retirer `reset_root_password` de sa politique (§ 4) ou installer avec `--no-root-access-ops`.

## 7. Clé de signature des ordres

`/etc/ciphera/tls/ops-sign.key` (Ed25519, PKCS#8, 0600, compte `ciphera`) est créée au premier démarrage du service. Sa clé publique est remise à chaque nœud à l'enrôlement, qui l'écrit en root dans `/etc/ciphera-nodeop/ops.pub`.

- **Elle vaut les actions root de tous les nœuds**, dans les limites de leur politique : quiconque la lit (le compte `ciphera` compris, donc un panneau compromis) peut signer des ordres. Ne la copier nulle part sans chiffrement. Les sauvegardes de l'updater (`/var/backups/ciphera`) ne contiennent que la base, pas ce fichier ; une sauvegarde de `/etc/ciphera` faite à la main la contient, à chiffrer.
- **Pas de rotation.** Si elle est perdue (réinstallation du plan de contrôle) ou compromise, chaque nœud doit être **réenrôlé** : le révoquer, `sudo sh uninstall.sh --purge` sur le nœud, puis un nouveau jeton. En cas de compromission, en attendant : retirer `/etc/ciphera-nodeop/ops.pub` de chaque nœud (toute action y est alors refusée).
- Illisible au démarrage (droits ouverts au groupe ou aux autres, autre propriétaire, lien symbolique) : le service démarre quand même, mais n'envoie aucune action (`409 ops_signer_unavailable`), le panneau et `ciphera admin create-join-token` refusent de créer un jeton, et l'enrôlement répond `503 enroll_unavailable` sans consommer les jetons déjà créés. Corriger (`chown ciphera /etc/ciphera/tls/ops-sign.key && chmod 600 /etc/ciphera/tls/ops-sign.key`) puis redémarrer.

## 8. Révoquer un serveur

Propriétaire seulement : page du serveur › **Révoquer** (mot de passe et second facteur), ou sur le plan de contrôle `sudo ciphera admin revoke-agent <id>` (`ciphera admin list-servers` donne l'identifiant).

- **Refusée tant que le serveur héberge un environnement**, ou qu'un environnement le quitte (déplacement en cours) : `409 server_has_environments`, avec la liste `projet/environnement` (dix noms au plus, puis le nombre restant), dans le panneau comme dans la CLI. Les déplacer ([environnements.md](environnements.md) § 5) ou les supprimer d'abord. Le contrôle est refait sous le verrou du serveur : un déplacement vers ce serveur lancé au même moment attend ou est vu.
- **Refusée tant que le serveur porte une base managée** : `409 server_has_databases`, avec la liste des bases (dix noms au plus, puis le nombre restant), dans le panneau comme dans la CLI. Une base ne change pas de serveur : la supprimer d'abord, après avoir exporté ses données (aucune sauvegarde avant la tranche 4). Contrôlé sous le même verrou que les environnements.
- Les retraits d'environnement encore en attente sur ce serveur sont abandonnés : un serveur révoqué ne se reconnecte jamais. Les volumes qui y sont restés y restent (« volumes restés sur `<serveur>` ») jusqu'à `uninstall.sh --purge`.

- La connexion de l'agent est fermée tout de suite (en quelques secondes depuis la CLI), et le lien refuse ensuite cet agent, juste après la poignée de main TLS. **Le certificat n'est pas révoqué cryptographiquement** (pas de CRL) : le refus repose sur la ligne `servers` du plan de contrôle.
- La ligne est gardée (historique, métriques ; liste « révoqués ») et le nom redevient libre. Une révocation est définitive : pour réutiliser la machine, `sudo sh uninstall.sh --purge` puis un nouveau jeton.
- **Révoquer ne nettoie pas le nœud.** Les clés SSH déposées restent dans `/root/.ssh/authorized_keys` et le mot de passe root reste celui qui a été posé. Sur le nœud, `sudo sh uninstall.sh` retire le bloc `# BEGIN CIPHERA` ; `--purge` retire aussi l'identité de l'agent, `/etc/ciphera-nodeop` et `/var/lib/ciphera-nodeop`.

## 9. Dépannage

| Symptôme | Cause probable | Que faire |
|---|---|---|
| `ciphera-agent join : jeton de jonction refusé par le panneau (inconnu, expiré ou déjà utilisé par une autre clé)` | Jeton expiré (1 h), déjà utilisé par un autre serveur, ou chaîne d'un autre panneau. Le panneau rend volontairement la même réponse (`403 enroll_refused`) dans tous les cas. | Créer un nouveau jeton. |
| `le serveur joint ne présente pas la clé attendue du panneau : enrôlement interrompu avant tout envoi` | L'adresse de la chaîne ne mène pas à ce panneau (IP publique fausse, redirection NAT vers une autre machine), un équipement intercepte le TLS, ou `tls/panel.crt` a changé de clé depuis la création du jeton. Rien n'a été envoyé. | Vérifier `CIPHERA_PUBLIC_IP` et la redirection du TCP 8443 ; recréer un jeton. |
| `panneau injoignable : …` | TCP 8443 fermé (pare-feu, groupe de sécurité, NAT), mauvaise IP publique. | Ouvrir le TCP 8443 aux nœuds ; tester depuis le nœud `curl -k https://<IP>:8443/` (une réponse, même 404, suffit). |
| `aucun certificat après 70 min …` | Le signataire root du plan de contrôle n'a pas signé (`ciphera-certsign.path` arrêté, registre `ca/enrolled` en refus). | `systemctl status ciphera-certsign.path` et `journalctl -u ciphera-certsign` sur le plan de contrôle, puis nouveau jeton. |
| `ce serveur est déjà enrôlé (agent.crt existe)` | Une identité est déjà présente sur la machine. | Pour la réparer : relancer `install.sh` sans `--join`. Pour la rattacher de nouveau : révoquer, `uninstall.sh --purge`, nouveau jeton. |
| Création du jeton refusée : `link_not_reachable`, `public_ip_unknown`, `public_ip_not_ipv4`, `link_family_mismatch` | Voir § 1. | |
| Création du jeton refusée (panneau ou `ciphera admin create-join-token`) : `ops_signer_unavailable` | Clé d'ordres illisible. | § 7. |
| L'enrôlement attend, puis abandonne ; le panneau répond `503 enroll_unavailable` | Clé d'ordres illisible (journal du service : « cle de signature des ordres … indisponible »), ou lien des agents fermé. Le jeton n'est pas consommé. | § 7 ou § 1, puis relancer la même commande tant que la chaîne est valable. |
| `ciphera-agent join : le panneau n'a pas rendu de clé de signature des ordres` | Panneau antérieur aux ordres signés. Rien n'est écrit sur le nœud. | Mettre le panneau à jour, puis un nouveau jeton. |
| `ciphera-agent join : compte ciphera-agent introuvable` | `ciphera-agent join` lancé à la main avant l'installeur. La chaîne n'est pas utilisée. | Passer par `install.sh`, qui crée le compte. |
| `ciphera-agent join : identité écrite dans /etc/ciphera-agent, mais …` | Le propriétaire de l'identité n'a pas pu être changé (lien symbolique posé dans le dossier). | `sudo sh uninstall.sh --purge`, puis un nouveau jeton. |
| `--join-file : … refuse` | Fichier non ordinaire, lien, propriétaire autre que root, droits plus larges que 0600, plus de 4 Kio. Le fichier est laissé en place. | `chown root:root`, `chmod 600`, ou recréer le fichier comme ci-dessus (§ 2). |
| `--join-prompt demande un terminal` | Pas de `/dev/tty` (lancement par un outil d'automatisation). | `--join-file`. |
| Serveur ajouté mais jamais « en ligne » | UDP 7443 fermé entre le nœud et le plan de contrôle (l'enrôlement passe par le TCP 8443, le lien par l'UDP 7443) ; `::` avec `bindv6only = 1`. | Ouvrir l'UDP 7443 (et la redirection NAT) ; `journalctl -u ciphera-agent` sur le nœud. |
| « Version du protocole incompatible … Mettez à jour Ciphera sur ce serveur » sous le serveur | Agent plus ancien que la version minimale, ou plus récent qu'un plan de contrôle d'avant la négociation. | Mettre à jour le plus ancien des deux, plan de contrôle d'abord (§ 3). |
| `409 agent_outdated` | Agent en protocole 6 ou 7 : il ne lit pas les ordres signés (actions root seulement ; le renouvellement du certificat reste possible). | `sudo ciphera-cli updater --version vX.Y.Z` sur le nœud (§ 3). |
| Révocation refusée : `409 server_has_environments` | Le serveur héberge ou quitte des environnements (liste dans le message). | Les déplacer ou les supprimer, puis révoquer (§ 8). |
| Révocation refusée : `409 server_has_databases` | Le serveur porte des bases managées (liste dans le message). | Exporter leurs données, les supprimer, puis révoquer (§ 8, [bases.md](bases.md) § 8). |
| IP publique refusée : `422 ip_not_public` | Adresse privée, réservée ou de boucle locale : le DNS ne peut pas la viser depuis Internet. | Donner l'IP publique (celle du routeur ou de l'équipement NAT, avec redirection des ports 80 et 443 vers le nœud). |
| Un nœud redirige encore `http://<IP du nœud>/` vers `:8443` | Nœud installé avant la tranche 2 : `10-node.conf` manque jusqu'à la mise à jour suivante (§ 3). | Mettre à jour le nœud. |
| `409 already_on_version` | L'agent rapporte déjà la version demandée. | Rien à faire, ou choisir une autre version. |
| `409 agent_offline` | Agent non connecté. | Attendre le retour du serveur ; voir « jamais en ligne ». |
| `409 op_in_progress` | Une action est déjà en cours sur ce serveur. | Attendre son issue (35 min au plus). |
| `409 ops_signer_unavailable` | Clé d'ordres illisible. | § 7. |
| Action « échoué » : « Ordre refusé par l'assistant root : ordre expiré » ou « échéance de l'ordre trop lointaine (horloges décalées ?) » | Horloge du nœud décalée : un nœud **en retard de plus de 2 minutes** sur le plan de contrôle refuse les ordres (échéance trop lointaine), un nœud **en avance de plus de 10 minutes** les voit expirés. | Synchroniser l'heure (`timedatectl status`, `systemctl enable --now systemd-timesyncd` ou chrony) sur les deux machines. |
| Action « échoué » : « signature invalide » ou « ordre destiné à un autre serveur » | `ops.pub` ou `server-id` du nœud ne correspondent pas à ce panneau (nœud enrôlé auprès d'une autre instance, plan de contrôle réinstallé). | Réenrôler le nœud (§ 7). |
| Action « échoué » : « Nœud enrôlé sans clé de signature des ordres (/etc/ciphera-nodeop/ops.pub absent) » | Nœud enrôlé par une version antérieure, alors que le panneau n'avait pas de clé d'ordres (impossible depuis : l'agent refuse une telle jonction). | Réenrôler le nœud. |
| Action refusée : « … refusé par la politique de ce serveur » | Politique du nœud (§ 4). | Modifier `/etc/ciphera-nodeop/policy` en root sur le nœud, si c'est voulu. |
| Action refusée : « Action réservée à un serveur distant (marqueur root /etc/ciphera-updater/role absent ou invalide) » | Marqueur de rôle absent (installation incomplète). | Relancer `install.sh` sans `--join` sur le nœud. |
| Action « sans réponse » | Aucune issue en 35 min : panneau redémarré, nœud éteint, résultat perdu. | Vérifier l'état réel du nœud avant de relancer. |
| Mot de passe root jamais affiché | Pas lu dans les 10 min, panneau redémarré, ou demandé par un autre compte (affiché au seul demandeur). | Relancer la réinitialisation (§ 6). |

Journaux utiles : sur le plan de contrôle `journalctl -u ciphera` et `journalctl -u ciphera-certsign` ; sur le nœud `journalctl -u ciphera-agent`, `journalctl -u ciphera-nodeop` (une ligne par demande traitée, sans secret) et `journalctl -u 'ciphera-nodeop-*'` (sorties des commandes système).
