# ADR 0005 — Placement des environnements

- Statut : accepté (2026-12-09) ; implémenté (plan v0.2, tranche 2, tâches P01 à P13c)
- Date : 2026-12-11
- Plan : `docs/superpowers/plans/2026-12-09-ciphera-v0.2-tranche-2-placement.md`
- Exploitation : `docs/operations/environnements.md` ; modèle de menaces : `docs/security/threat-model.md` § 3.7

## Contexte

La tranche 1 de la v0.2 a ajouté des serveurs distants (nœuds enrôlés, ADR 0004), mais un seul choix de serveur existait : `pick_server` envoyait chaque déploiement au serveur du dernier déploiement, sinon au serveur local. Un projet n'avait en pratique qu'un environnement utile (production), et la table des routes envoyée à chaque agent contenait les domaines de tous les environnements jamais déployés (`last.server_id IS NULL`) : chaque nœud servait et tentait de certifier des domaines qu'il n'hébergeait pas.

La v0.2 demande (spec, § 2, objectifs 2 et 11) que chaque environnement d'un projet (production, `staging`, environnements libres) ait son serveur, sa branche, ses domaines et ses variables, que ses builds et déploiements partent à l'agent de ce serveur, et que le proxy de ce nœud serve ses domaines avec ses propres certificats ACME.

## Décisions de cadrage (D1 à D7)

L'utilisateur a donné carte blanche le 2026-12-08 (`.agents/memory/decisions.md`, « Carte blanche à l'orchestrateur ») : pour chacun des sept choix, **l'option recommandée par le plan est appliquée** (entrée « Tranche 2 (placement des environnements) : choix D1 à D7 » du 2026-12-09). L'utilisateur peut revenir sur l'un d'eux à tout moment.

| | Choix | Décision | Alternative écartée |
|---|---|---|---|
| D1 | Déplacer un environnement | Option recommandée appliquée : **permis, en deux temps**. Le nouveau serveur construit et sert, l'ancien continue de servir jusqu'à « Terminer le déplacement » ; on peut aussi annuler. | Interdit : supprimer puis recréer l'environnement. |
| D2 | Serveur en drainage | Option recommandée appliquée : il ne reçoit plus de **nouvel** environnement ; ceux qui y sont déjà placés continuent d'être déployés (bandeau « serveur en drainage »). | Tout déploiement refusé (`409 server_draining`). |
| D3 | Secrets à la création d'un environnement | Option recommandée appliquée : **non copiés par défaut** (clés « à fournir ») ; les copier demande `Variables:Admin` (admin, propriétaire) et l'opération est auditée. | Tout copier. |
| D4 | Branches | Option recommandée appliquée : **une branche par environnement, unique dans le projet** (production : `git_sources.branch` ; les autres : `environments.branch`). | Plusieurs environnements sur la même branche, tous déployés au push. |
| D5 | Droits | Option recommandée appliquée : créer un environnement, choisir son serveur ou changer sa branche = `Projects:Write` (développeur et plus) ; déplacer et supprimer = `Projects:Admin` + confirmation renforcée (mot de passe + second facteur). | Placement réservé à `Servers:Admin` (ops, admin). |
| D6 | Volumes à la fin d'un déplacement | Option recommandée appliquée : **gardés sur l'ancien serveur** par défaut (case « Supprimer aussi les volumes » décochée) ; le panneau et la documentation préviennent que les données ne suivent pas. | Purge obligatoire. |
| D7 | Déploiement vers un serveur hors ligne | Option recommandée appliquée : un déploiement manuel est refusé (`409 server_offline`) ; un push reste en file. Précisé en P03 (voir plus bas). | Tout mettre en file. |

Raison commune : chacun de ces choix est le plus sûr par défaut, ou le plus simple à défaire.

## Modèle de données

Migrations additives seulement (aucune colonne ni ligne retirée) :

- **0051** (`0051_environment_placement.sql`, P01) :
  - `environments.server_id` (nullable, rempli par la migration : serveur du dernier déploiement fait sur un serveur **non révoqué**, plus grand `number` en cas d'égalité, sinon serveur local, sinon `NULL`) ; une ligne restée `NULL` reçoit le serveur local sous verrou au premier besoin (`environments::placed_server`) ;
  - `environments.branch`, `moving_from`, `move_started_at`, `created_by` ;
  - `servers.public_ipv4` et `public_ipv6` (adresses d'hôte) : serveur local recopié de `CIPHERA_PUBLIC_IP` / `CIPHERA_PUBLIC_IP6` au démarrage ; nœud distant : adresse vue sur le lien à l'enrôlement si elle est publique, modifiable ensuite (`PATCH /api/servers/{id}`, `422 ip_not_public`) ;
  - `environment_removals` (retraits en attente d'accusé, par serveur) et `environment_leftovers` (« volumes restés sur `<serveur>` »).
- **0052** (P08) : liste figée des déploiements d'un retrait, nom de l'environnement, drapeau `merged` (une seule fusion possible avant l'accusé) ; `servers.public_ip_edited_at`.
- **0053** (P13a) : `deploy_hooks.environment_id` (production pour les hooks existants ; clé étrangère composite `(environment_id, project_id)` : jamais l'environnement d'un autre projet) et `environments.generated_domain` (domaine généré activé par environnement ; `projects.generated_domain` reste la recopie de la production).

Plafonds et règles : 10 environnements au plus par projet (production comprise) ; nom `^[a-z0-9][a-z0-9-]{0,62}$`, jamais renommé en v0.2 (repris dans les images `ciphera/<projet>-<env>`, les variables globales et les URL) ; `production` ne se supprime pas ; un serveur révoqué ou en drainage ne reçoit pas de nouvel environnement (`check_placeable`, verrou `FOR SHARE`) ; la révocation d'un serveur qui héberge ou quitte un environnement est refusée (`409 server_has_environments`, liste rendue), par l'API comme par la CLI.

## Règle des routes

Un hôte n'appartient qu'à un environnement de toute l'instance (`domains_host_key`) ; la table des routes est désormais **calculée par serveur** (`domains::route_table(server)`) :

1. Un domaine est servi par le seul serveur de son environnement, même si l'environnement n'a jamais été déployé (point de revue 1 du plan) ; aucun nœud ne reçoit la route d'un environnement qu'il n'héberge pas.
2. Pendant un déplacement, l'ancien serveur garde la route jusqu'à la fin ; le nouveau ne la prend qu'après un déploiement réussi **postérieur à `move_started_at`** (`SUCCEEDED_ON_TARGET`), et ce succès déclenche l'envoi d'`ApplyRoutes`.
3. Le DNS d'un domaine est vérifié contre les IP publiques **du serveur de son environnement** (celles du plan de contrôle ne valent que pour le domaine du panneau). Pendant un déplacement, un DNS qui vise encore l'ancien serveur, même en partie, reste « en attente » : aucun verdict négatif n'est compté, et le certificat du nouveau attend.
4. Les certificats sont émis par le serveur de placement (jamais par un serveur révoqué), après la livraison de la route (`wait_route`). Aucune clé ne quitte un nœud : chaque proxy garde son compte ACME et ses clés (`proxy/src/acme.rs`). L'ancien serveur garde son certificat jusqu'à la fin du déplacement, puis reçoit `RemoveCertificate`.
5. Domaine généré : `<projet>.<ip>.sslip.io` pour la production, `<env>.<projet>.<ip>.sslip.io` pour un autre environnement (deux libellés avant l'IP : jamais le domaine de production d'un autre projet), avec l'IP du serveur de l'environnement (IPv6 seule : forme à tirets).
6. Le proxy d'un nœud ne redirige plus les hôtes IP vers le panneau (`CIPHERA_PROXY_PANEL_REDIRECT=off`, posé par le fichier root `ciphera-proxy.service.d/10-node.conf`) : un nœud n'a jamais de panneau.

## Protocole v8

Pas de nouvelle version : `RemoveEnvironment` et `EnvironmentRemoved` sont ajoutés **à la v8**, encore non publiée (`v0.1.4` publie la v7), comme `SignedServerOp`. Le plan de contrôle accepte `[MIN_PROTO_VERSION, PROTO_VERSION]` = `[6, 8]` et n'envoie jamais un message plus récent que la version négociée (`min_version`).

- `ControlToAgent::RemoveEnvironment { project_id, environment_id, purge_volumes, deployments }` (rang 21, `min_version` 8, au plus 1024 déploiements) ; `AgentToControl::EnvironmentRemoved` (rang 11).
- L'agent ne retire que ce qui appartient à l'environnement (état local, étiquette du projet Compose stable, liste vérifiée identifiant par identifiant), et les volumes seulement sur purge (D6) ; un seul retrait à la fois, opérations de l'environnement refusées pendant le retrait ; état local v8 avec la colonne `environment_id`.
- Un retrait attend l'accusé ; il repart à la reconnexion. Une demande répétée (fin de déplacement puis suppression) fusionne avec la précédente ; un accusé reçu après une fusion ne ferme pas la ligne et fait renvoyer l'ordre fusionné.
- **Agent v6/v7** : `send` répond `Unsupported` ; repli sur `RemoveDeployment` par déploiement, volumes jamais purgés, environnement marqué « volumes restés sur `<serveur>` » (`volumes_left_on`).

## Décisions prises pendant la tranche

- **Refus selon l'état du serveur (P03, précision de D7)** : une action de l'utilisateur (déploiement manuel, redéploiement, retour arrière) vers un serveur hors ligne → `409 server_offline` ; l'automatisation (push, deploy hook) vers un serveur hors ligne est mise en file ; un serveur révoqué est refusé quelle que soit l'origine (`409 server_revoked`, un push n'y met rien en file) ; un environnement sans serveur → `409 no_server`. Un retour arrière vers une image restée sur l'ancien serveur après un déplacement → `409 rollback_other_server`.
- **Rattrapage du placement (P01)** : jamais un serveur révoqué ; contrepartie acceptée, un environnement dont le seul déploiement était sur un serveur révoqué peut répondre 502 sur le serveur local jusqu'à son prochain déploiement.
- **Push par environnement (P03, P06)** : une tâche par environnement dont la branche correspond (clé `{delivery}:{project}:{environment}`) ; la même livraison rejouée ne crée rien de plus ; le push est sérialisé avec le changement de branche (`FOR SHARE` sur le projet).
- **Déploiement servi, `served()` (P08)** : `environments::served(expr)` est la seule définition du déploiement qui sert un environnement — le dernier succès non nettoyé fait sur le serveur courant ou sur `moving_from`. Redémarrer, Arrêter, journaux, services, statuts, badge « actuel » et variables non appliquées passent tous par elle (correctif des ordres envoyés au serveur abandonné après une annulation).
- **Gestes pendant un déplacement (P08, m9)** : Redémarrer et Arrêter visent le succès le plus récent, donc l'ancien serveur jusqu'au premier succès sur le nouveau, puis le nouveau ; l'autre serveur continue de servir jusqu'à la fin du déplacement, et le panneau le signale. Codes `409 same_server`, `server_offline`, `not_moving` ; une annulation ne purge jamais de volumes.
- **`--join-prompt` (P10, P11)** : la réponse de création d'un jeton de jonction garde sa forme (`command`, `join`), mais `command` utilise `--join-prompt` et ne contient plus la chaîne (avec `--join <chaîne>`, elle restait visible dans `ps` et le journal de `sudo`). Le panneau affiche la chaîne à part. `install.sh` gagne aussi `--join-file` (fichier de root, 0600 au plus, dossiers à root seul, effacé une fois la chaîne reconnue, ouvert en lecture seule) ; `--join <chaîne>` reste accepté avec un avertissement.
- **Deploy hooks par environnement (P07, P13a)** : l'environnement d'un hook se fixe à sa création (`deploy_hooks.environment_id`) ; l'URL publique et le corps ne le choisissent jamais (sinon le secret d'un hook servirait à déployer n'importe quel environnement du projet). Supprimer un environnement supprime ses hooks, explicitement, et l'audit `environment.delete` les nomme (identifiant et nom, jamais le secret).
- **Certificat immédiat réservé à la fin d'un déplacement (P13a)** : le domaine généré recréé à la fin d'un déplacement (geste confirmé par step-up) demande son certificat tout de suite (`immediate = true`). Un changement d'IP publique (`PATCH /api/servers/{id}`, confirmé par step-up depuis P13c, R25) le recrée avec une première tentative reportée d'un jour, et ne recrée rien si l'hôte ne change pas, pour ne pas épuiser les limites ACME par répétition. Le panneau suit les droits de l'API (`matrix.rs`), jamais l'inverse.
- **État d'un déplacement (P12, P13a)** : `GET …/environments/{env}/move` (viewer et plus) résout le DNS des domaines personnalisés (20 noms et 6 s au plus par requête), avec un cache de 10 s (résultats complets seulement) et un plafond global de 64 résolutions ; le permis n'est rendu qu'au vrai retour de `getaddrinfo` (`spawn_blocking`).

## Conséquences

- Un nœud ne sert, ne certifie et ne reçoit les variables résolues que des environnements qu'il héberge : un nœud compromis n'expose que ceux-là (`docs/security/threat-model.md` § 3.7).
- Déplacer un environnement ne déplace pas les données de ses volumes : elles restent sur l'ancien serveur (D6), signalées dans le panneau. La copie des volumes reste hors plan.
- Hors de cette ADR : choix automatique du serveur, renommage d'un environnement, réglages de push par environnement (`auto_deploy`, `skip_ci` restent ceux du projet), previews de PR (v0.3), CRL et rotation de la clé des ordres, retrait des clés SSH et du mot de passe root à la révocation (R20).
