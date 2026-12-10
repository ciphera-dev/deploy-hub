# Installer et exposer une instance Ciphera

Ce document détaille l'installation résumée dans le [README](../../README.md#installation) : ce que fait l'installeur, la sortie réseau des conteneurs et l'accès au panneau (nom DNS, domaine confirmé, HSTS, passkeys). Les choix de conception sont dans [l'ADR 0003](../adr/0003-installation-et-verification-des-releases.md).

## Prérequis

- Linux avec systemd : Debian, Ubuntu ou Fedora ;
- processeur x86_64 ou aarch64 ;
- accès root (`sudo`).

## Ce que fait l'installeur

```sh
curl -fsSL https://get.ciphera.ch/install.sh | sudo sh
```

Le script :

1. télécharge l'archive de la release et `SHA256SUMS` ;
2. vérifie la signature minisign puis le SHA-256 ;
3. s'arrête sans rien installer si une vérification échoue ;
4. installe les binaires et les unités systemd ;
5. affiche l'URL de l'assistant d'installation avec un jeton à usage unique (`https://<IP>:8443/setup#token=…`), valable 24 heures. Passé ce délai, et tant qu'aucun compte n'existe, `sudo ciphera admin setup-token` en génère un nouveau et réimprime l'URL.

### Ajouter un serveur distant (`--join`)

Un serveur supplémentaire rejoint une instance existante avec la chaîne de jonction `cj1_…` (usage unique, valable 1 heure) affichée par le panneau (Serveurs, Ajouter) ou créée sur le plan de contrôle par `sudo ciphera admin create-join-token --name <nom>` :

```sh
curl --proto '=https' --tlsv1.2 -fsSL https://get.ciphera.ch/install.sh | sudo sh -s -- --join-prompt
```

`--join-prompt` demande la chaîne sur le terminal, sans écho ; `--join-file <chemin>` la lit dans un fichier de root (0600 au plus, pas un lien, 4 Kio au plus), effacé dès sa lecture ; `--join <chaîne>` reste accepté avec un avertissement (chaîne visible dans `ps`). Détail et précautions : [serveurs.md](serveurs.md#la-chaîne-de-jonction-pendant-linstallation).

Le lien des agents doit être ouvert sur le plan de contrôle (`CIPHERA_AGENT_LINK_BIND`, port UDP 7443 autorisé) et son IP publique connue ; le serveur distant doit joindre le port 8443 (enrôlement) et le port UDP du lien.

En mode serveur distant, l'installeur :

- refuse `--join` si Ciphera est déjà installé sur la machine : plan de contrôle (même désinstallé sans `--purge`) ou autre installation, `sudo sh uninstall.sh --purge` d'abord ; serveur distant déjà enrôlé (marqueur ou certificat d'agent présent), relancer `install.sh` sans `--join`, qui garde son identité ;
- refuse `--join` sans Docker, avant l'enrôlement (la chaîne n'est pas consommée), sauf avec `--install-docker` ou si l'installeur peut proposer de l'installer : l'agent d'un serveur distant ne démarre qu'avec Docker ;
- vérifie la forme de la chaîne avant tout téléchargement (`cj1_`, base64 URL, 512 caractères au plus) ; son contenu est vérifié par l'agent ; avec `--join-file`, le fichier est lu et effacé à la fin des vérifications locales, avant tout téléchargement ;
- crée les comptes `ciphera-agent`, `ciphera-proxy` et `ciphera-build` (ni `ciphera`, ni `ciphera-postgres`), puis installe `ciphera-agent`, `ciphera-proxy` et `ciphera-cli` ;
- écrit la chaîne dans un fichier 0600 d'un dossier root 0700 sous `/run` (tmpfs ; dossier temporaire ordinaire seulement sans `/run`), lance `ciphera-agent join --join-file` puis efface ce fichier, que l'enrôlement réussisse ou non (et à l'interruption du script). La chaîne n'est jamais passée à l'agent en argument ni dans l'environnement, n'est écrite dans aucun journal, et la trace de `sh -x` est coupée dès le début du script quand une option `--join…` est donnée ;
- vérifie que l'identité écrite dans `/etc/ciphera-agent` (clé 0600, certificat, CA, `agent.env`) appartient au compte `ciphera-agent` : sinon l'installation échoue (`ciphera-agent join` échoue déjà de lui-même s'il n'a pas pu la donner à ce compte, et refuse avant tout appel au panneau si le compte manque) ;
- vérifie la confiance des ordres signés écrite par `ciphera-agent join` (root, jamais au compte de l'agent) : `/etc/ciphera-nodeop` (root, 0755), `ops.pub` (clé publique des ordres du panneau) et `server-id` (identifiant du serveur, celui de son certificat), root 0644, sans lien symbolique ; `ops.pub` est exigé (l'agent refuse un panneau qui ne rend pas sa clé). À la réparation d'un nœud enrôlé par une version antérieure sans `ops.pub`, un avertissement seulement : toute action serveur sera refusée sur ce nœud ;
- avec `--no-root-access-ops`, écrit la politique `/etc/ciphera-nodeop/policy` (voir plus bas) ;
- pose le marqueur root `/etc/ciphera-updater/role` (`node`), seule source du rôle pour les composants root (`agent.env` est modifiable par le compte de l'agent) ;
- installe les unités de l'agent, du proxy, de l'updater, du filtrage de sortie et de l'assistant root du nœud (`ciphera-nodeop.path` activé, `ciphera-nodeop.service`), crée `/root/.ssh` et `/var/lib/ciphera-updater` (0700, root) et les dossiers de sockets sans PostgreSQL (`ciphera-node.tmpfiles.conf`) ; ni `ciphera.service`, ni `ciphera-certsign.*`, ni `ciphera init`. `ciphera-updater.path` n'est pas activé sur un serveur distant.

L'assistant root (`ciphera-agent node-op`) exécute les seules actions serveur typées demandées par le panneau à l'agent : redémarrage, mise à jour du système (apt ou dnf selon `/etc/os-release`), mise à jour de l'agent (demande `/var/lib/ciphera-updater/node-request` puis `systemctl start ciphera-updater.service` : la mise à jour tourne dans le bac à sable de l'updater, rôle nœud), clés SSH de secours de root (bloc `# BEGIN CIPHERA` … `# END CIPHERA` de `/root/.ssh/authorized_keys`, retiré par `uninstall.sh` ; un `# BEGIN CIPHERA` jamais fermé ne retire que ses lignes de marqueur) et nouveau mot de passe root (`chpasswd`, lancé seulement une fois le fichier de remise prêt ; jamais écrit sur disque : il transite par un fichier 0600 sous `/run`, effacé dès que l'agent l'a lu). Les commandes système tournent dans des unités transitoires `ciphera-nodeop-<op_id>-<étape>.service`, arrêtées au-delà de leur délai.

#### Ordres signés

L'assistant root n'exécute que les actions signées par le plan de contrôle : le compte `ciphera-agent` (ou quiconque le prendrait) ne peut ni en forger ni en modifier une.

- Le plan de contrôle crée au premier démarrage sa clé de signature Ed25519 `/etc/ciphera/tls/ops-sign.key` (0600, compte `ciphera`, jamais lisible par un autre compte ; refusée si elle est ouverte au groupe ou aux autres, ou si c'est un lien symbolique). Il rend sa clé publique à l'enrôlement (champ `ops_public_key` de la réponse de `POST /v1/agents/enroll`, ajouté en v0.2 ; un agent antérieur l'ignore).
- `ciphera-agent join` (root) écrit cette clé dans `/etc/ciphera-nodeop/ops.pub` et l'identifiant du serveur dans `/etc/ciphera-nodeop/server-id` (root 0644, dossier root 0755, créés sans suivre de lien).
- Chaque action part dans une enveloppe signée (`SignedServerOp`, protocole v8 : un agent v7 ne la reçoit jamais) : algorithme, identifiant de l'action, serveur visé, échéance de 10 minutes, action. L'agent la dépose telle quelle ; une action non signée (`ServerOp` de la v7) est refusée par l'agent d'un serveur distant.
- Avant toute exécution, l'assistant vérifie la signature avec `ops.pub` (lu sans suivre de lien, à root, non modifiable par d'autres), le serveur visé (`server-id`, jamais `agent.env`), l'échéance (2 minutes d'avance d'horloge tolérées), puis note l'identifiant de l'action dans son journal `/var/lib/ciphera-nodeop/seen` (root 0700, `StateDirectory=`) : une action n'est exécutée qu'une fois, un rejeu est refusé. Tout échec donne un résultat `Failed` avec sa raison, sans rien lancer.
- Un nœud enrôlé avant les ordres signés (pas de `ops.pub`) refuse toute action : le réenrôler (révoquer, `uninstall.sh --purge`, nouveau jeton).

#### Politique du serveur

`/etc/ciphera-nodeop/policy` (facultatif, root 0644) liste les actions root permises sur ce serveur, une par ligne parmi `reboot`, `system_update`, `agent_update`, `set_ssh_keys`, `reset_root_password` ; lignes vides et commentaires `#` admis. Sans ce fichier, toutes sont permises. Une action absente donne `Refused` (« refusé par la politique de ce serveur », état « refusée » dans le panneau) et n'est jamais exécutée. Le fichier est lu sans suivre de lien et doit être à root, non modifiable par d'autres ; illisible ou malformé (nom inconnu, blanc autour d'un nom, doublon), il refuse tout (`Refused`). Vide, il n'en permet aucune.

`install.sh --join-prompt --no-root-access-ops` (ou `install.sh --no-root-access-ops` sur un serveur distant déjà installé) écrit une politique sans `set_ssh_keys` ni `reset_root_password` : le panneau peut redémarrer le serveur et le mettre à jour, mais ne touche ni aux clés SSH ni au mot de passe de root. Relancer `install.sh` sans l'option garde la politique en place ; retirer le fichier pour tout permettre à nouveau. L'option est refusée sur le plan de contrôle. `uninstall.sh --purge` retire `/etc/ciphera-nodeop` et `/var/lib/ciphera-nodeop`.

Si l'enrôlement échoue (panneau injoignable, attente trop longue), relancer la même commande tant que la chaîne est valable (avec `--join-file`, recréer d'abord le fichier, effacé à la lecture) : la clé gardée est reprise. Une chaîne refusée (expirée, déjà utilisée) exige un nouveau jeton. Avec `--join <chaîne>`, la chaîne figure dans la ligne de commande du script pendant l'installation (liste des processus, journal de `sudo`) : préférer `--join-prompt` ou `--join-file`.

Relancer `install.sh` sans `--join` sur un serveur distant le répare (mêmes fichiers du nœud, services relancés), y compris après `uninstall.sh` sans `--purge`, qui garde son identité. Mise à jour d'un serveur distant : `sudo ciphera-cli updater --version vX.Y.Z` (ou l'action « Mettre à jour l'agent » du panneau). Quand `/etc/ciphera-updater/role` (fichier de root) contient `node`, l'updater n'installe que les fichiers du nœud (jamais `ciphera`, `ciphera.service` ni `ciphera-certsign.*`), sans sauvegarde de base ni panneau, et revient à la version précédente si l'agent ou le proxy ne redémarrent pas proprement ; le retour à une version antérieure est refusé. `install.sh` d'une autre version refuse sur un serveur distant et renvoie vers l'updater. `uninstall.sh` rappelle de révoquer le serveur dans le panneau, ou par `sudo ciphera admin revoke-agent <id>` sur le plan de contrôle, s'il ne doit pas revenir.

### Affichage et journal d'installation

Dans un terminal, l'installeur affiche le logo Ciphera puis cinq étapes (vérification du système, téléchargement et vérification des signatures, configuration du système, installation de Ciphera, démarrage des services), chacune avec un indicateur animé puis une coche verte, ou une croix rouge en cas d'échec. Les avertissements restent affichés sous leur étape ; à la fin, l'adresse de l'assistant est mise en valeur avec sa durée de validité et l'empreinte du certificat.

Les sorties détaillées des commandes vont dans `/var/log/ciphera/install.log` (fichier 0600 recréé à chaque lancement, dans un dossier `root:root` 0700 créé au premier lancement). Si `/var/log/ciphera` existe sans être un vrai dossier de root en 0700 (lien symbolique, autre propriétaire, autres droits), l'installeur n'y écrit rien et passe en affichage simple. En cas d'échec, il affiche l'erreur et les dernières lignes du journal, sans caractères de contrôle. Le jeton de l'assistant n'y est jamais écrit. `uninstall.sh --purge` supprime ce dossier.

Hors terminal (CI, redirection vers un fichier, `| tee`), avec `TERM=dumb` ou avec la variable `NO_COLOR` (non vide), la sortie reste du texte simple, ligne par ligne, sans couleur ni animation, et aucun journal n'est écrit : tout reste dans la sortie. `sudo` ne transmet pas `NO_COLOR` par défaut ; il faut la passer après `sudo` :

```sh
curl -fsSL https://get.ciphera.ch/install.sh | sudo NO_COLOR=1 sh
```

Avec une locale qui n'est pas UTF-8, le logo est remplacé par « CIPHERA » en ASCII.

Mode prudent : télécharger `install.sh` et `install.sh.minisig`, vérifier la signature avec la clé publique (`install/ciphera.pub`), lire le script, puis le lancer. La vérification complète d'une release (minisign, cosign, attestation SLSA) est décrite dans [docs/security/release-signing.md](../security/release-signing.md).

`/etc/ciphera/ciphera.env` appartient à root (`root:ciphera`, mode 0640) : les commandes `sudo ciphera admin …` refusent un fichier qui n'appartient pas à root ou qui est modifiable par le groupe ou les autres (corriger avec `chown root:ciphera /etc/ciphera/ciphera.env && chmod 0640 /etc/ciphera/ciphera.env`).

Les certificats propres à l'instance (lien des agents, accès direct du panneau) sont décrits dans [certificats.md](certificats.md).

## Sortie réseau des conteneurs

Les applications ne joignent ni l'hôte lui-même (sauf les ports 80 et 443 du proxy du nœud, pour un domaine servi par ce même serveur) ni les adresses de métadonnées des clouds (169.254.169.254 et le reste de 169.254.0.0/16, `fd00:ec2::254`, `fd20:ce::254`, 100.100.100.200, 168.63.129.16) ; les builds ne joignent en plus aucune plage privée. Les plages privées (10/8, 172.16/12, 192.168/16, 100.64/10, `fc00::/7`) restent permises aux applications par défaut. Pour les interdire :

```sh
curl -fsSL https://get.ciphera.ch/install.sh | sudo CIPHERA_APP_EGRESS_DENY_PRIVATE=1 sh
```

Le réglage est gardé dans `/etc/ciphera-egress/egress.env` (root, `CIPHERA_APP_EGRESS_DENY_PRIVATE=0` ou `1`) : après une modification à la main, il s'applique en 5 minutes au plus (`ciphera-egress-check.timer`) ou tout de suite par `sudo systemctl start ciphera-egress-check.service`.

## Accès au panneau par un nom DNS

L'accès direct au panneau (`https://<IP>:8443`, certificat auto-signé) répond par son adresse IP et par `localhost`. Pour le joindre sur ce port par un nom DNS, déclarez ce nom dans `/etc/ciphera/ciphera.env`, puis redémarrez le service `ciphera` :

```sh
CIPHERA_PANEL_ALIASES=admin.exemple.com,ops.exemple.com
```

Les noms reconnus sur le port 8443 sont l'hôte de `CIPHERA_PUBLIC_URL`, `CIPHERA_WEBAUTHN_RP_ID`, ces alias et le domaine du panneau confirmé. Tout autre nom reçoit `421 Misdirected Request`. Un nom internationalisé se déclare sous sa forme ASCII (punycode `xn--…`). Un nom réservé au panneau ne peut pas devenir le domaine d'un projet, et un domaine de projet ne peut pas être créé ni vérifié sous le nom par lequel on joint le panneau.

## Domaine du panneau confirmé

Une fois le domaine du panneau confirmé (Paramètres › Domaine du panel), l'adresse IP du serveur ne mène plus au panneau : le port 8443 est fermé, et le proxy répond `404` à une requête HTTP ou HTTPS adressée à l'IP, sans révéler le domaine. Il en va de même pour le nom éventuellement déclaré dans `CIPHERA_PROXY_PANEL_HOST`, et l'écouteur facultatif `CIPHERA_HTTP_PORT` ne redirige plus que le domaine du panneau et les noms réservés au panneau (tout autre nom et toute adresse IP reçoivent `404`).

Un nom réservé qui se déduit de l'IP (un nom `sslip.io`, le nom inverse PTR du serveur, etc.) reste redirigé vers le domaine du panneau : déclarer un tel nom dans `CIPHERA_PUBLIC_URL`, `CIPHERA_WEBAUTHN_RP_ID` ou les alias est un choix de l'opérateur, qui révèle alors le domaine à qui connaît l'IP. Prenez l'habitude d'ouvrir le panneau par son domaine avant de confirmer.

Si le domaine ne répond plus, `sudo ciphera admin reset-panel-domain` rouvre l'accès direct au redémarrage du service. Une connexion TLS sans nom (SNI) ne reçoit jamais le certificat du panneau.

## HSTS

HSTS (un an, jamais `preload`) couvre les sous-domaines du domaine du panneau quand il n'est pas à la racine de son domaine (`panel.exemple.com`). Pour un domaine racine (`exemple.com`), l'option « Inclure les sous-domaines (HSTS) » est désactivée par défaut : activée, elle impose HTTPS pendant un an à tous les sous-domaines de la zone, y compris ceux servis ailleurs.

## Passkeys

Les passkeys sont liées à l'origine publique du panneau (domaine confirmé, sinon `CIPHERA_PUBLIC_URL`). Si ce domaine change, les passkeys enregistrées sous l'ancien ne fonctionnent plus : il faut les enregistrer à nouveau.

Elles ne servent qu'à cette adresse exacte (même hôte, même port) : par l'adresse IP, par `localhost`, par un alias, par un sous-domaine ou par un autre port, le panneau ne les propose pas et indique l'adresse publique ; on s'y connecte alors par mot de passe puis code TOTP ou code de secours. Pour un autre choix, fixez `CIPHERA_WEBAUTHN_RP_ID` et `CIPHERA_WEBAUTHN_RP_ORIGIN`.

## Commandes d'administration

Sur le serveur, avec la configuration du service (`sudo ciphera admin <commande>`) :

| Commande | Effet |
|---|---|
| `setup-token` | nouveau lien de l'assistant d'installation (24 heures), tant qu'aucun compte n'existe |
| `reset-password --email <e-mail>` | imprime un lien de réinitialisation du mot de passe (30 minutes, usage unique) |
| `reset-mfa <e-mail>` | supprime le second facteur d'un compte (TOTP, passkeys, codes de secours) et révoque ses sessions |
| `reset-panel-domain` | retire le domaine du panneau ; l'accès direct 8443 se rouvre au redémarrage du service |
| `clear-ip-allowlist` | vide la liste d'IP autorisées |
| `renew-certs` | renouvelle tout de suite les certificats de l'instance, même expirés |
| `create-join-token --name <nom>` | crée un jeton de jonction (1 heure, usage unique) et n'imprime que la chaîne `cj1_…` à donner à `install.sh --join-prompt` (ou `--join-file`) ; refusé sans clé des ordres lisible (`ops_signer_unavailable`) ; audité `server.join_token.create.cli` |
| `list-servers` | liste les serveurs (une ligne par serveur, colonnes séparées par des tabulations) : état `vu` (déjà connecté au lien), `en_attente` ou `revoque`, adresse, version de l'agent, dernier contact ; l'état en ligne se lit dans le panneau |
| `revoke-agent <id>` | révoque définitivement un serveur distant (le serveur local est refusé : pour lui, `renew-certs`) |
| `rotate-ca [--status \| --finish]` | rotation de l'autorité de certification de l'instance |

Mises à jour : `sudo ciphera-cli updater --latest` (dernière version publiée, signature vérifiée) ou `--version vX.Y.Z` ; le retour à une version antérieure exige `--allow-downgrade --restore-db <sauvegarde.sql.zst>`.

## Mettre à jour Ciphera

### Depuis le panneau

Quand une version plus récente est publiée, une pastille « Mise à jour » apparaît dans la barre latérale (sur mobile : sur l'onglet « Plus ») des administrateurs. Elle mène à Paramètres › Général, carte « Version de Ciphera ».

- Seul le **propriétaire** peut lancer la mise à jour : bouton « Mettre à jour vers vX.Y.Z », puis son mot de passe. Les autres administrateurs voient « Seul le propriétaire peut lancer la mise à jour ».
- Le panneau dépose une demande signée (`/var/lib/ciphera/update-request.json`). `ciphera-updater.service` (root) la vérifie, télécharge et vérifie la release (minisign, SHA-256), sauvegarde la base, installe, redémarre les services et contrôle leur stabilité.
- Pendant ce temps, un écran d'attente couvre le panneau et affiche l'étape en cours : Téléchargement, Vérification, Sauvegarde, Installation, Redémarrage, Vérification de stabilité. L'updater les écrit dans `/var/lib/ciphera/update-status.json` (`root:ciphera 0640`). Recharger la page ou ouvrir un second onglet reprend l'attente.
- Succès : la page se recharge sur la nouvelle version. Échec : l'updater revient à la version et à la base d'avant, et l'écran en donne la cause. Le détail est dans `sudo journalctl -u ciphera-updater.service`.
- Retour arrière lui-même en échec (restauration impossible) : l'écran le dit (« intervention nécessaire ») et montre la version qui répond, sans prétendre que la version précédente est revenue. Le journal de l'updater est gardé : lire `sudo journalctl -u ciphera-updater.service`, corriger la cause avant toute nouvelle mise à jour ; au prochain démarrage, `ciphera-updater-recover.service` retente le retour arrière.
- Sans réponse du serveur pendant 5 minutes, l'écran l'indique et propose de réessayer. État des services : `sudo systemctl status ciphera ciphera-updater`.

### En ligne de commande

`sudo ciphera-cli updater --latest` (dernière version publiée, signature vérifiée) ou `--version vX.Y.Z`. Le retour à une version antérieure exige `--allow-downgrade --restore-db <sauvegarde.sql.zst>`. Une mise à jour lancée ainsi n'écrit pas d'avancement pour le panneau.

### Vérification des nouvelles versions

Le panneau lit `latest.json` et sa signature sur le site des releases : deux requêtes GET, sans aucune donnée de l'instance, résultat gardé 6 heures. Pour la couper :

- dans le panneau : Paramètres › Général, interrupteur « Vérifier les nouvelles versions » (administrateur) ;
- sur le serveur : `CIPHERA_UPDATE_CHECK=0` dans `/etc/ciphera/ciphera.env`, puis `sudo systemctl restart ciphera`. Ce réglage l'emporte sur l'interrupteur.

Coupée, le panneau ne contacte rien et n'affiche ni pastille ni dernière version.

### Note de mise à niveau : vérification activée par défaut

À partir de la version qui suit v0.1.3, la vérification des nouvelles versions est **activée par défaut**, y compris sur une instance existante mise à jour. Avant, elle était désactivée tant que `CIPHERA_UPDATE_CHECK=1` n'était pas posé.

Pour garder une instance sans aucune requête sortante vers le site des releases, posez `CIPHERA_UPDATE_CHECK=0` avant la mise à jour, ou coupez l'interrupteur juste après.
