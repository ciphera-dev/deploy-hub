# Journal des changements

Les versions publiées et leurs notes sont sur la page des releases du dépôt ; ce fichier note, pour les administrateurs et les clients de l'API, ce qui change d'une version à l'autre, à commencer par ce qui demande une action.

## Non publié — v0.2, tranche 2 : placement des environnements

Décision : [ADR 0005](docs/adr/0005-placement-des-environnements.md). Exploitation : [environnements.md](docs/operations/environnements.md), [serveurs.md](docs/operations/serveurs.md).

### Nouveau

- **Environnements multiples** : jusqu'à 10 par projet (production comprise), chacun avec son serveur, sa branche (unique dans le projet), ses domaines et ses variables. `GET/POST /api/projects/{id}/environments`, `PATCH/DELETE …/environments/{env}`.
- **Déplacement d'un environnement** en deux temps (démarrer, terminer, annuler), avec bandeau de déplacement et état DNS de chaque domaine (`…/environments/{env}/move`, `…/move/finish`). Les volumes restent sur l'ancien serveur sauf demande explicite.
- **IP publiques par serveur** (`servers.public_ipv4`, `public_ipv6`) : le DNS des domaines et le domaine généré d'un environnement utilisent les IP du serveur de cet environnement. Modifiables sur la page d'un serveur distant (`PATCH /api/servers/{id}`, `422 ip_not_public`).
- **Domaine généré par environnement** : `<env>.<projet>.<ip>.sslip.io` hors production ; activable par environnement.
- **`install.sh --join-file <chemin>`** et **`--join-prompt`** : la chaîne de jonction n'apparaît plus dans la ligne de commande.
- **`GET /api/projects/{id}/variables/globals?env=<nom>`** (lecture des variables) : nombre de variables globales, dont secrets, qui s'appliqueraient à ce nom d'environnement, existant ou non ; ni clé ni valeur. « Nouvel environnement » l'affiche.
- **Protocole v8** : `RemoveEnvironment` / `EnvironmentRemoved` (toujours accepté : versions 6 à 8).

### Changements de comportement (à lire avant la mise à jour)

- **Serveur en IPv6 seule** : un serveur qui n'a qu'une IPv6 publique (`CIPHERA_PUBLIC_IP6` sans `CIPHERA_PUBLIC_IP`) reçoit désormais un domaine généré, sous la forme à tirets `<projet>.<ipv6 avec des tirets>.sslip.io` (avant : aucun domaine généré, et `PATCH /api/domains` avec `generated_domain=true` répondait 422) ; `node_ip` de `GET /api/domains` vaut alors l'IPv6. Une IPv6 qui commence ou finit par `::` est écrite `0::…` / `…::0` (même adresse).
- **`command` de `POST /api/servers/join-tokens`** : la réponse garde sa forme (`command`, `join`), mais `command` est maintenant `… | sudo sh -s -- --join-prompt` et **ne contient plus la chaîne de jonction** ; l'installeur la demande sans écho. Un script qui exécutait `command` tel quel doit fournir la chaîne (champ `join`) à l'invite, ou passer à `--join-file`. `--join <chaîne>` reste accepté, avec un avertissement.
- **Deploy hooks** : la migration 0053 rattache chaque hook existant à l'environnement `production` de son projet (`deploy_hooks.environment_id`) ; rien ne change pour eux. Un nouveau hook vise l'environnement choisi à sa création, jamais un environnement passé dans l'URL. **Supprimer un environnement supprime ses deploy hooks** (leur URL répond 404).
- **`PATCH /api/domains?project=…` sans `environment`** ne vise plus que la **production** (avant : le domaine généré de tout le projet). Pour couper le domaine généré d'un autre environnement : `&environment=<nom>`.
- **Push** : seul l'environnement dont la branche correspond est déployé ; un push ignoré est enregistré comme déploiement `cancelled`, exclu des statistiques.
- **Refus explicites** : déploiement manuel, redéploiement ou retour arrière vers un serveur hors ligne → `409 server_offline` (un push ou un deploy hook restent mis en file) ; serveur révoqué → `409 server_revoked` ; environnement sans serveur → `409 no_server` ; retour arrière vers une image restée sur l'ancien serveur → `409 rollback_other_server`.
- **IP publiques d'un serveur : confirmation renforcée.** `PATCH /api/servers/{id}` avec `public_ipv4` ou `public_ipv6` demande `password` (+ `code` si le compte a un second facteur) : `422 password_required` sans mot de passe, `401 invalid_credentials` / `second_factor_required` / `invalid_code`, `429` après trop d'essais. Le nom et le drainage seuls n'en demandent pas.
- **Révocation d'un serveur** refusée tant qu'il héberge un environnement (`409 server_has_environments`), dans le panneau comme par `ciphera admin revoke-agent`.
- **Enrôlement sans clé des ordres** : `503 enroll_unavailable` avant toute lecture du jeton ; `ciphera admin create-join-token` refuse (`ops_signer_unavailable`), comme le panneau.
- **Proxy d'un nœud** : il ne redirige plus les hôtes IP vers `:8443` (fichier `ciphera-proxy.service.d/10-node.conf`, posé par `install.sh` et l'updater ; un nœud installé avant ne le reçoit qu'à la mise à jour suivante).
- **API** : `ProjectSummary.environments` est ajouté ; les routes de projet acceptent `?env=` (overview, services, restart, redeploy ; production par défaut) et `GET /api/deployments` accepte le filtre `?environment=` ; un nom d'environnement inconnu dans le projet donne `404 environment_not_found`.

### Migrations

`0051` à `0053`, additives seulement : placement des environnements, IP publiques des serveurs, retraits d'environnement et volumes restés, deploy hooks et domaine généré par environnement. Rattrapage : chaque environnement existant est placé sur le serveur de son dernier déploiement fait sur un serveur non révoqué, sinon sur le serveur local.
