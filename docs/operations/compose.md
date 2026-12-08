# Fichiers Compose

Un projet peut être déployé à partir d'un fichier Compose de son dépôt. L'agent du nœud vérifie ce fichier avant tout `docker compose` (forme du dépôt), puis sa forme normalisée (`docker compose config`), puis de nouveau, au déploiement, l'ensemble enregistré par le build. Une application déployée n'a jamais de privilège sur l'hôte : ce qui en donnerait est refusé, ce qui ne peut pas s'appliquer sans affaiblir l'isolation est accepté mais neutralisé, avec un avertissement dans le journal du déploiement.

Code : `crates/agent/src/build/compose_policy.rs` (politique), `crates/agent/src/build/compose.rs` (build et ensemble enregistré), `crates/agent/src/build/repo_files.rs` (copies des fichiers du dépôt), `crates/agent/src/deploy/compose.rs` (réécriture au déploiement).

## Erreurs

Toutes les violations d'un fichier sont collectées et rapportées ensemble. Chacune donne son emplacement et l'action à faire, par exemple :

```
Fichier Compose refuse (2 points a corriger) : services.db-init.cap_add[0] : capacite DAC_READ_SEARCH refusee (sensible ou hors du profil par defaut de Docker) : retirez-la ; services.db-grants.cap_add[0] : …
```

Comme les autres messages de l'agent, ce texte est en ASCII, sans accents. Le panneau affiche ces points en liste (assistant « Nouveau projet », page et liste des déploiements).

La cause d'échec gardée est bornée à 512 octets. Chaque point y est donc borné et une longue liste est coupée (« et N autre(s) »). La liste complète est dans le journal du déploiement, une ligne par point, jusqu'à 200 lignes, puis le nombre des autres. Les avertissements sont bornés de la même façon.

Tout texte venu du fichier (clé, nom, valeur) et recopié dans un message est nettoyé :

- les caractères de contrôle, dont les retours à la ligne, et les caractères invisibles (bidi, largeur nulle) sont remplacés par `?` ;
- `;`, le séparateur des points, est remplacé par `,` ;
- chaque texte est borné à 128 octets.

## Accepté tel quel

Images, sections `build` (contexte, Dockerfile et `target`, dans le dépôt), `command`, `entrypoint`, `environment`, `env_file` (fichiers du dépôt), `depends_on`, `healthcheck`, `restart`, `deploy` (`resources`, `replicas`, `restart_policy`), `scale` (4 répliques au plus, une seule pour le service exposé), volumes nommés, volumes anonymes, `tmpfs`, `user`, `working_dir`, `read_only`, `init`, `stop_signal`, `stop_grace_period`, `labels` (hors `dev.ciphera.*`), `annotations`, `expose`, `mem_limit`, `memswap_limit`, `mem_reservation`, `cpus`, `cpu_shares`, `pids_limit`, `shm_size`, `platform`, `pull_policy`, `profiles`, `stdin_open`, `tty`, `attach`, `hostname`, `domainname`, `extra_hosts`, `dns`, `dns_search`, `links`, `extends` vers un service du même fichier, `cap_drop`, `security_opt: [no-new-privileges:true]`, `version`, clés `x-*` et ancres YAML.

Les limites de Ciphera s'appliquent par-dessus : processus, mémoire et CPU plafonnés, `tmpfs` et `shm_size` bornés, `no-new-privileges` partout, capacités `NET_RAW`, `MKNOD`, `AUDIT_WRITE` et `SETPCAP` toujours retirées.

## Accepté sous condition

| Clé | Condition | Pourquoi |
|---|---|---|
| `cap_add` | Seulement `CHOWN`, `DAC_OVERRIDE`, `FOWNER`, `FSETID`, `KILL`, `SETGID`, `SETUID`, `NET_BIND_SERVICE`, `SYS_CHROOT`, `SETFCAP` (avec ou sans `CAP_`, casse indifférente). | Ce sont des capacités du profil par défaut de Docker. Docker applique `cap_add` après `cap_drop` : avec `cap_drop: [ALL]`, le conteneur n'a que celles-ci, jamais plus que le profil par défaut. `AUDIT_WRITE` et `SETPCAP` (du profil par défaut) sont refusées car Ciphera les retire de tout conteneur : les accepter les rendrait. `DAC_READ_SEARCH`, `SYS_ADMIN`, `NET_ADMIN`, `NET_RAW`, `MKNOD`, `SYS_PTRACE`, `ALL`… sont refusées. Ce refus de `AUDIT_WRITE` et `SETPCAP` est plus strict que le profil par défaut de Docker, et c'est voulu. Au déploiement, les capacités sont écrites sous leur nom normalisé (`CAP_CHOWN`…). Le profil seccomp par défaut de Docker reste appliqué (`seccomp:unconfined` est refusé). |
| `ulimits` | `nofile` jusqu'à 1 048 576, `nproc` jusqu'à 65 536, `memlock` jusqu'à 64 Mio (en octets), `core` à 0 seulement. Valeur entière ou `{soft, hard}` avec `soft` au plus `hard`, jamais `-1`. `rtprio`, `rttime`, `nice` et les autres limites sont refusées. | `rtprio`, `rttime` et `nice` donneraient au conteneur la main sur l'ordonnanceur de l'hôte ; les bornes empêchent de lever les plafonds de mémoire verrouillée ou de fichiers. Le plan de déploiement refiltre ces limites. |
| `logging` | Pilote absent, `json-file` ou `local` ; options `max-size` (100 Mio au plus), `max-file` (1 à 10) et `compress` seulement. | Un pilote réseau (`syslog`, `gelf`, `fluentd`, `awslogs`…) enverrait les journaux hors du nœud sans le filtrage de sortie des applications. Sans options, la rotation de Ciphera s'applique (10 Mio × 3). |
| Montage d'un fichier ou dossier du dépôt | Lecture seule (`./chemin:/cible:ro`, ou forme longue `type: bind` avec `read_only: true`), chemin à l'intérieur du dépôt, sans option (`z`, `Z`, propagation… refusés). | Voir ci-dessous. |
| `build.args` | Table `NOM: valeur` ou liste `NOM=valeur` ; 64 arguments au plus par service, noms `[A-Za-z_][A-Za-z0-9_]*` (128 caractères au plus), 4 Kio par valeur et 32 Kio en tout. Noms refusés : `BUILDKIT_*` (dont `BUILDKIT_SYNTAX`), `*_PROXY` / `*_proxy`, `CACHE_KEY` et les arguments de plateforme fixés par BuildKit (`TARGETPLATFORM`, `BUILDPLATFORM`…). Un argument qui vient d'une variable secrète demande une confirmation. | Voir ci-dessous. |
| Montages en forme longue | Types `volume`, `tmpfs` et `bind` seulement (`image`, `cluster`, `npipe`… refusés). Sous-clés acceptées : `volume.nocopy`, `tmpfs.size`, `tmpfs.mode`, `bind.create_host_path`, ainsi que `type`, `source`, `target` et `read_only`. Une source d'une seule lettre suivie de `:` (`C:/…`, lecteur Windows) est refusée. | Liste blanche : une option inconnue pourrait changer ce qui est monté (sous-chemin d'un volume, propagation, étiquette SELinux). |

### Fichiers du dépôt montés en lecture seule

Le dépôt cloné n'existe plus après le build. Le build copie donc chaque chemin monté (résolu dans le dépôt, liens symboliques compris : un lien qui sort du dépôt est refusé) dans `/var/lib/ciphera-agent/files/<déploiement du build>/<n>` :

- dossiers en 0755, fichiers en 0644 (le bit d'exécution est retiré : lancer un script par `sh /chemin/script.sh`) ;
- liens symboliques, sockets, tubes et périphériques ne sont jamais copiés (le journal du déploiement les compte) ;
- fichiers ouverts sans suivre de lien (`O_NOFOLLOW`), copie hors des fils asynchrones de l'agent ;
- 64 Mio et 4 096 entrées au plus par build (fichiers, dossiers et entrées ignorées), 32 niveaux de dossiers.

Coût disque : jusqu'à 64 Mio par build dont l'ensemble est conservé (rétention des déploiements).

SELinux : la copie n'est pas réétiquetée, et les options `z` et `Z` sont refusées. Sur un hôte où SELinux est en mode `enforcing` (Fedora par défaut), le conteneur peut ne pas avoir le droit de lire la copie. Debian et Ubuntu n'activent pas SELinux par défaut.

L'ensemble enregistré ne désigne que cette copie (`ciphera-files/<n>`), montée en lecture seule au déploiement, jamais le dépôt lui-même ni un autre chemin de l'hôte. La copie vit aussi longtemps que l'ensemble Compose du build : un rollback vers ce build la retrouve ; elle est supprimée avec le déploiement (rétention, suppression du déploiement ou du projet) et le balayage horaire retire celles dont l'ensemble n'existe plus. Un build en échec ou annulé ne garde aucune copie.

### Arguments de build (`build.args`)

L'agent résout chaque argument avant tout appel à Compose et le passe à BuildKit (`--opt build-arg:NOM=VALEUR`), avant les options que Ciphera fixe lui-même (cache) : un argument ne peut donc pas les remplacer.

- Valeur littérale : telle quelle (`$$` donne `$`). `NOM` seul : la variable du projet de même nom, sinon l'argument n'est pas passé (défaut du Dockerfile).
- `${VAR}`, `${VAR:-défaut}`, `${VAR-défaut}`, `${VAR:+x}` : la variable du projet (environnement du déploiement, variables globales comprises), sinon le défaut du fichier. Seules les variables du projet comptent : jamais l'environnement du nœud.
- `${VAR:?}` ou `${VAR?}` sans valeur : le build est refusé avant de commencer, et le message nomme `VAR`.
- `extends` vers un service du même fichier : les arguments du service de base, remplacés nom par nom. La limite de 64 arguments vaut pour l'ensemble obtenu, vérifiée par l'agent avant `docker compose config`.
- Une seule ligne par valeur : un retour à la ligne (`\n`, `\r`) ou un caractère NUL est refusé, dans le fichier comme dans la valeur résolue (variable du projet comprise), par l'aperçu de l'assistant comme par l'agent.
- Noms réservés : `BUILDKIT_SYNTAX` choisirait le frontal du Dockerfile (une image quelconque exécutée par BuildKit), les autres `BUILDKIT_*` changent le comportement du build ou le cache que Ciphera isole par projet, `*_PROXY` détournerait le trafic du build, `CACHE_KEY` et les arguments de plateforme sont fixés par Ciphera ou BuildKit.

**Variable secrète.** Une valeur d'argument de build reste lisible dans l'historique de l'image (`docker history`, métadonnées de l'image). Si un argument tire sa valeur d'une variable marquée secrète, le build est refusé tant que le couple (argument, variable) n'est pas confirmé pour l'environnement : case « Figer cette valeur secrète dans l'image », qui nomme la variable, dans l'assistant « Nouveau projet », ou dans Variables du projet › Arguments de build secrets (rôles qui écrivent les variables : developer, admin, owner ; ops lit seulement). La confirmation vaut pour un nom d'argument et une variable source, dans un environnement d'un projet Compose (`PUT /api/projects/{id}/build-args/{arg}/{variable}?env=`, 422 pour un autre projet) ; elle enregistre qui l'a donnée et quand (table `build_arg_confirmations`, journal d'audit `build_arg.confirm` / `build_arg.revoke`). Repointer un argument confirmé vers une autre variable secrète le fait refuser à nouveau.

Le plan de contrôle ne déchiffre et n'envoie à l'agent que les variables secrètes citées par une confirmation de l'environnement (un secret confirmé illisible fait échouer le déploiement : « Secret … illisible »). Les autres secrets sont annoncés sans valeur et comptent comme **renseignés** : jamais Ciphera ne choisit le défaut du fichier à la place d'un secret. Si la branche évaluée recopierait sa valeur (`${S}`, `${S:-défaut}`, `${S-défaut}`, `${S:?}`, `${S?}`, `S` seul), l'argument est refusé avec le message de confirmation ; `${S:+x}` et `${S+x}` donnent `x`. Seules les branches évaluées comptent : `${A:-${S}}` passe quand `A` est renseignée. Un secret vide non confirmé est traité de même (plus strict que Compose, qui prendrait le défaut) ; confirmer le couple lève le refus. Alternatives : passer la valeur en variable d'exécution du service (`environment`), ou plus tard la lire au build avec `RUN --mount=type=secret` (pas encore pris en charge).

**Ce qui reste visible.** Ciphera n'écrit jamais les valeurs sur le disque ni ne les affiche ; en revanche votre Dockerfile peut les imprimer (`RUN echo $TOKEN`) et elles apparaissent alors dans le journal du build. L'agent y masque celles des secrets (4 caractères et plus) dans chaque ligne, comme les secrets du projet, et, pour une valeur sur plusieurs lignes (clé PEM d'une variable de projet), chacune de ses lignes de 4 caractères et plus. Elles passent en revanche dans les arguments de la commande `buildctl` le temps du build : sur le nœud, un utilisateur local peut les lire dans `/proc/<pid>/cmdline`, comme avec `docker build --build-arg`. Pour l'éviter, montez `/proc` avec `hidepid=2` (Linux : `mount -o remount,hidepid=2 /proc`, ou `proc /proc proc defaults,hidepid=2 0 0` dans `/etc/fstab`) : seul root et l'utilisateur du processus voient alors ses arguments. Un nœud Ciphera ne devrait de toute façon pas avoir d'autre utilisateur.

**Agent et plan de contrôle d'âges différents.** Les valeurs voyagent dans un champ ajouté en fin de `BuildSpec` (protocole 8), omis quand il est vide. Un agent plus ancien ne reçoit jamais ce champ (le plan de contrôle ne l'envoie qu'à un agent qui annonce le protocole 8) : il refuse `build.args` comme avant. Un agent récent sous un plan de contrôle plus ancien ne reçoit aucune variable : les arguments prennent les défauts du fichier, et `${VAR:?}` est refusé.

**Virgules et guillemets.** `buildctl` coupe chaque `--opt` au premier `=`, sans lecture CSV (une option entre guillemets y perdait sa clé : l'argument n'arrivait pas). L'agent passe donc `build-arg:NOM=VALEUR` tel quel. Le nom, vérifié, ne contient ni `=` ni `,` : la clé est toujours `build-arg:NOM`, et virgules, guillemets ou `=` de la valeur arrivent tels quels dans le Dockerfile ; une valeur `1,build-arg:BUILDKIT_SYNTAX=…` reste une valeur. Les retours à la ligne et NUL sont refusés plus haut. Un test d'intégration Linux (`build_it.rs`, `--ignored`, job `agent-docker`) le vérifie avec le vrai `buildctl` de la version épinglée, et affiche les valeurs reçues : il protège aussi une future montée de version de BuildKit qui changerait cette lecture.

## Accepté mais neutralisé

Un avertissement dans le journal du déploiement liste ce qui est ignoré.

| Clé | Effet | Pourquoi |
|---|---|---|
| `networks` (racine et services, y compris `name`, `driver`, `external`, `internal`, `ipam`) | Aucun réseau déclaré n'est créé ni rejoint. Chaque service reste sur le seul réseau du projet (`ciphera-p-<projet>`), avec l'alias `<service>.internal` et les `aliases` du fichier (minuscules, chiffres, `-` et `.`, 63 caractères, 16 par service au plus, jamais en `.internal`, jamais en `ciphera-…`, jamais le nom d'un service du fichier). `ipv4_address`, `ipv6_address`, `mac_address`, `link_local_ips`, `priority`, `gw_priority`, `interface_name`, `driver_opts` d'un service sont ignorés. | Le réseau du projet porte le filtrage de sortie (pont `cphp…`) et l'isolement entre projets ; rejoindre un réseau externe ou celui d'un autre projet (par exemple `ciphera-internal`, où se trouve la base du plan de contrôle) le contournerait. |
| `name` d'un volume | Ignoré : le volume reste `<projet Compose>_<clé>`. | Un nom libre permettrait à deux projets de partager un volume ; le nom imposé sert aussi à supprimer les volumes avec le projet. `external`, `driver` et `driver_opts` restent refusés. |
| `name` à la racine | Ignoré : Ciphera garde son propre nom de projet Compose (tiré des UUID du projet et de l'environnement). | Un nom choisi pourrait viser les conteneurs ou volumes d'un autre projet. |

## Refusé

`privileged`, `network_mode`, `pid`, `ipc`, `uts`, `userns_mode`, `cgroup`, `cgroup_parent`, `devices`, `device_cgroup_rules`, `gpus`, `sysctls`, `runtime`, `isolation`, `ports` (le proxy publie le service exposé : utiliser `expose`), `volumes_from`, `external_links`, `container_name`, `configs`, `secrets`, `label_file`, `use_api_socket`, `provider`, `post_start`, `pre_stop`, `security_opt` autre que `no-new-privileges`, `ulimits` hors bornes ou `rtprio`, `rttime`, `nice`, montage d'un chemin de l'hôte (absolu, `~`, lecteur Windows, socket Docker), montage du dépôt en écriture ou hors du dépôt, volumes externes ou avec pilote, `include`, `extends` vers un autre fichier, `env_file`, contexte ou Dockerfile hors du dépôt, et dans `build` : `entitlements`, `network`, `privileged`, `additional_contexts`, `ssh`, `secrets`, `cache_from`, `cache_to`, `extra_hosts`. Toute clé inconnue est refusée.

## Détection dans l'assistant « Nouveau projet »

Avec la GitHub App connectée, l'étape Configuration lit le dépôt en direct (branche choisie) et propose trois listes : la branche (branche par défaut présélectionnée), le fichier Compose et le service exposé. « Autre… » permet toujours de saisir une valeur à la main, comme lorsque la lecture échoue ou ne trouve rien.

- **Fichiers** : `compose.yaml`, `compose.yml`, `docker-compose.yaml`, `docker-compose.yml`, leurs variantes (`compose.prod.yml`, `docker-compose.dokploy.yml`, `app.compose.yaml`…) et les `*.override.*`, quelle que soit la casse, jusqu'à 4 dossiers de profondeur, hors `node_modules`, `.git`, `vendor`, `dist`, `build`, `.next`, `target` et dossiers semblables ; 50 fichiers au plus. Ordre : racine, puis noms canoniques (ordre de recherche de Compose), variantes, compléments `override`. Le fichier proposé par défaut n'est jamais un `override`.
- **Lecture** : 256 Kio au plus, YAML lu sans exécution ni interpolation, alias et ancres développés dans une limite de 100 000 nœuds et 4 Mio de texte, clés de fusion `<<` appliquées (celles des blocs fusionnés d'abord, comme Compose). Seul un fichier dont le nom est celui d'un fichier Compose peut être lu ; un lien symbolique n'est ni proposé ni suivi. Au-delà de 200 services, le fichier est refusé (« Fichier Compose trop complexe ») : saisissez alors le service à la main.
- **Service recommandé** (score) : port HTTP plausible dans `expose`, `PORT` ou côté conteneur de `ports` (80, 3000, 3001, 4000, 5000, 5173, 8000, 8080, 8888…), healthcheck HTTP, `build` présent, nom usuel (`app`, `web`, `frontend`, `site`, `server`, `api`…), proxy (`nginx`, `caddy`, `traefik`…) placé devant un service construit, services dont il dépend ; pénalisés : images d'infrastructure connues (bases de données, caches, files de messages, stockage, recherche, e-mail de test, antivirus, supervision), tâches ponctuelles (`restart: "no"`, `migrate`, `init`, `seed`…) et de fond (`worker`, `cron`, `queue`…), services sans port, services dont d'autres dépendent, `profiles`. Le meilleur score positif porte le badge « Recommandé ». `ports` n'apporte aucun bonus : le déploiement le refuse (voir plus haut), et l'indication du service le rappelle (« ports refusés, utilisez expose »). Règles détaillées : `crates/control-plane/src/connectors/github/detect.rs`.
- Le navigateur ne reçoit que les noms des services et des indices (ports, image sans registre ni étiquette, build et healthcheck oui/non, rôle deviné) : jamais une valeur de variable d'environnement.
- Les trois routes (`/api/git/providers/github/branches`, `compose-files`, `compose-services`) sont réservées aux rôles qui créent des projets et limitées à 20 appels par minute et par compte, 120 pour toute l'instance. Les résultats sont gardés en mémoire quelques minutes (branches 1 min, tête de branche 30 s, fichiers et services d'un commit 5 min) : un commit poussé apparaît au plus 30 s plus tard. Une branche saisie à la main n'est cherchée qu'après une pause de frappe (500 ms) ou à la sortie du champ.

### Secrets générés

L'analyse du fichier (`compose-analysis`) classe chaque variable par des règles fixes sur son nom et les services du fichier, sans modèle d'IA (`crates/control-plane/src/domain/secret_gen.rs`) :

- **À générer** : `*_SECRET`, `SALT`, `PEPPER`, clé de chiffrement ou de signature (`ENCRYPTION_KEY`, `SIGNING_KEY`, `APP_KEY`…), `JWT_*` / `SESSION_*` / `COOKIE_*` / `CSRF_*` seulement quand le dernier mot est `SECRET`, `KEY`, `SALT`, `PEPPER`, `TOKEN` ou `PASSWORD` (`JWT_SECRET`, `SESSION_KEY`, `SESSION_PASSWORD` d'iron-session ; pas `SESSION_REDIS_PASSWORD` ni `SESSION_DB_PASSWORD`, qui nomment un service de données et suivent la règle de ses mots de passe), et le mot de passe d'une base, d'un cache ou d'une file **lu par ce service** dans le même fichier (`POSTGRES_PASSWORD` dans l'environnement du service `postgres`).
- **À fournir** : clés de services tiers, jamais inventées (`STRIPE_*`, `RESEND_*`, `PAYSTACK_*`, `RAZORPAY_*`, `AWS_*`, `SENTRY_DSN`, `OPENAI_API_KEY`, `*_API_KEY`, `*_CLIENT_ID` / `*_CLIENT_SECRET` OAuth, `CONSUMER_KEY` / `CONSUMER_SECRET` OAuth 1 (pas un groupe de consommateurs Kafka), webhooks, paires de clés `PUBLIC_KEY` / `PRIVATE_KEY`, URL de base de données), `RAILS_MASTER_KEY` (elle déchiffre `config/credentials.yml.enc` du dépôt), variables exposées au navigateur (`NEXT_PUBLIC_*`, `VITE_*`…) qui ressemblent à une clé, et mots de passe :
  - lu seulement par l'application (`DB_PASSWORD` alors que la base a un mot de passe écrit dans le fichier) : il doit être identique à celui du service ;
  - d'un service absent du fichier ;
  - d'une base dont l'adresse (`DATABASE_URL`, `REDIS_URL`, `MONGODB_URI`…) est elle aussi à saisir : lue sans défaut (`${DATABASE_URL}`, `${DATABASE_URL:?}`, `${DATABASE_URL:-}`), passée sans valeur (`- DATABASE_URL`, `DATABASE_URL:` vide) ou nommée par `.env.example` (`env_file`), tant qu'aucun service ne la fixe avec une valeur. L'adresse contient le mot de passe, et une valeur générée n'est jamais réaffichée ;
  - d'une base dont l'adresse est fixée dans le fichier, en valeur ou en défaut non vide, sans reprendre de variable de mot de passe (`DATABASE_URL: postgresql://postgres:postgres@db/app`, `${DATABASE_URL:-postgresql://postgres:postgres@db/app}`) : l'application se connecte avec le mot de passe écrit dans l'adresse, que celui du service doit égaler (usage « identique au mot de passe du service »).

  Seule une adresse qui reprend la variable du mot de passe (`postgres://app:${POSTGRES_PASSWORD}@db/app`, même dans un défaut) laisse générer celui-ci : le tirage arrive alors à la fois au service et à l'application.

  L'assistant dit à quoi sert la clé quand Ciphera la connaît.
- **Ordinaire** : le reste, réglages des secrets compris (`JWT_EXPIRATION_TIME`, `CSRF_TRUSTED_ORIGINS`, `SESSION_ENGINE`) et réglages d'un service externe (`SMTP_HOST`, `MAIL_PORT`, `MAIL_FROM_ADDRESS` ; ses identifiants et mots de passe restent à fournir). Une valeur est proposée pour quelques noms (`NODE_ENV=production`, `LOG_LEVEL=info`, `PORT` = port recommandé…).

Format d'une valeur générée, d'après le dépôt quand il le dit : `.env.example` / `.env.sample` / `.env.template` (commentaires `openssl rand -hex 32`, `-base64 N`, « 64 characters », « uuid »…) et schémas de configuration (`src/env.ts`, `env.mjs`, `config/*.ts` : zod `.min()` / `.length()` / `.max()`, `.uuid()`, `.hex()`… ; `settings.py`, `config.py` : `min_length`, `len(...) >= N`). Un indice contradictoire, au-delà de 512, ou qui donnerait un format hors des bornes de génération est ignoré. Sinon : 32 octets en base64url, ou 32 caractères alphanumériques pour un mot de passe et pour `APP_KEY` (Laravel lit 32 caractères bruts comme une clé de 32 octets). Bornes : 6 fichiers lus au plus, 64 Kio par fichier, 256 Kio en tout, analysés hors de la boucle asynchrone ; jamais `.env` ni un fichier réel de secrets. Le texte du dépôt n'est qu'une donnée : seuls des nombres et des formats connus en sont tirés.

Coût sur le quota GitHub : une analyse compte 17 appels (80 par minute et par compte), prélevés après la validation de la requête (une requête refusée, comme `path=.env`, ne coûte rien) mais avant la lecture du cache.

Dans l'assistant, « Projet neuf » (par défaut) fait générer les secrets internes, « Connecter à l'existant » ne génère rien ; le choix se change variable par variable. La création envoie pour chaque variable `mode` (`generate`, `provide` ou `default` ; `provide` si absent) ; `generate` porte seulement le format (`kind` : `hex`, `base64`, `base64url`, `uuid`, `alnum` ; `length` de 16 à 256, 16 pour `uuid`) : le serveur valide la demande, tire la valeur avec le générateur aléatoire du système et l'enregistre comme variable secrète. Elle n'est jamais renvoyée au navigateur, ni écrite dans les journaux ou l'audit (qui ne garde que les noms), et aucune route ne la réaffiche.

Ce que le serveur garantit, sans voir le fichier Compose : il refuse (422) de générer une clé reconnue d'un service externe, quelle que soit la demande. Il accepte en revanche `generate` pour toute autre variable, même classée ordinaire par l'analyse (choix variable par variable de l'utilisateur) ; seul l'assistant limite le bouton « Générer » aux variables à générer. Une variable `provide` laissée vide n'est jamais générée : elle est créée vide (refusée pour un secret), comme avant ; `default` laissée vide n'est pas créée. Un secret généré passé en argument de build demande la même confirmation qu'un secret saisi.
