# Fichiers Compose

Un projet peut être déployé à partir d'un fichier Compose de son dépôt. L'agent du nœud vérifie ce fichier avant tout `docker compose` (forme du dépôt), puis sa forme normalisée (`docker compose config`), puis de nouveau, au déploiement, l'ensemble enregistré par le build. Une application déployée n'a jamais de privilège sur l'hôte : ce qui en donnerait est refusé, ce qui ne peut pas s'appliquer sans affaiblir l'isolation est accepté mais neutralisé, avec un avertissement dans le journal du déploiement.

Code : `crates/agent/src/build/compose_policy.rs` (politique), `crates/agent/src/build/compose.rs` (build et ensemble enregistré), `crates/agent/src/build/repo_files.rs` (copies des fichiers du dépôt), `crates/agent/src/deploy/compose.rs` (réécriture au déploiement).

## Erreurs

Toutes les violations d'un fichier sont collectées et rapportées ensemble. Chacune donne son emplacement et l'action à faire, par exemple :

```
Fichier Compose refusé (2 points à corriger) : services.db-init.cap_add[0] : capacité DAC_READ_SEARCH refusée (sensible ou hors du profil par défaut de Docker) : retirez-la ; services.db-grants.cap_add[0] : …
```

Le panneau affiche ces points en liste (assistant « Nouveau projet », page et liste des déploiements). La cause d'échec gardée étant bornée à 512 octets, une longue liste est coupée (« et N autre(s) ») ; la liste complète est toujours dans le journal du déploiement, une ligne par point.

## Accepté tel quel

Images, sections `build` (contexte et Dockerfile dans le dépôt), `command`, `entrypoint`, `environment`, `env_file` (fichiers du dépôt), `depends_on`, `healthcheck`, `restart`, volumes nommés, `tmpfs`, `user`, `read_only`, `labels` (hors `dev.ciphera.*`), `expose`, limites de ressources, `cap_drop`, `security_opt: [no-new-privileges:true]`, clés `x-*` et ancres YAML.

Les limites de Ciphera s'appliquent par-dessus : processus, mémoire et CPU plafonnés, `tmpfs` et `shm_size` bornés, `no-new-privileges` partout, capacités `NET_RAW`, `MKNOD`, `AUDIT_WRITE` et `SETPCAP` toujours retirées.

## Accepté sous condition

| Clé | Condition | Pourquoi |
|---|---|---|
| `cap_add` | Seulement `CHOWN`, `DAC_OVERRIDE`, `FOWNER`, `FSETID`, `KILL`, `SETGID`, `SETUID`, `NET_BIND_SERVICE`, `SYS_CHROOT`, `SETFCAP` (avec ou sans `CAP_`, casse indifférente). | Ce sont des capacités du profil par défaut de Docker. Docker applique `cap_add` après `cap_drop` : avec `cap_drop: [ALL]`, le conteneur n'a que celles-ci, jamais plus que le profil par défaut. `AUDIT_WRITE` et `SETPCAP` (du profil par défaut) sont refusées car Ciphera les retire de tout conteneur : les accepter les rendrait. `DAC_READ_SEARCH`, `SYS_ADMIN`, `NET_ADMIN`, `NET_RAW`, `MKNOD`, `SYS_PTRACE`, `ALL`… sont refusées. Le profil seccomp par défaut de Docker reste appliqué (`seccomp:unconfined` est refusé). |
| `logging` | Pilote absent, `json-file` ou `local` ; options `max-size` (100 Mio au plus), `max-file` (1 à 10) et `compress` seulement. | Un pilote réseau (`syslog`, `gelf`, `fluentd`, `awslogs`…) enverrait les journaux hors du nœud sans le filtrage de sortie des applications. Sans options, la rotation de Ciphera s'applique (10 Mio × 3). |
| Montage d'un fichier ou dossier du dépôt | Lecture seule (`./chemin:/cible:ro`, ou forme longue `type: bind` avec `read_only: true`), chemin à l'intérieur du dépôt, sans option (`z`, `Z`, propagation… refusés). | Voir ci-dessous. |

### Fichiers du dépôt montés en lecture seule

Le dépôt cloné n'existe plus après le build. Le build copie donc chaque chemin monté (résolu dans le dépôt, liens symboliques compris : un lien qui sort du dépôt est refusé) dans `/var/lib/ciphera-agent/files/<déploiement du build>/<n>` :

- dossiers en 0755, fichiers en 0644 (le bit d'exécution est retiré : lancer un script par `sh /chemin/script.sh`) ;
- liens symboliques, sockets, tubes et périphériques ne sont jamais copiés (le journal du déploiement les compte) ;
- 64 Mio et 4 096 fichiers et dossiers au plus par build, 32 niveaux de dossiers.

L'ensemble enregistré ne désigne que cette copie (`ciphera-files/<n>`), montée en lecture seule au déploiement, jamais le dépôt lui-même ni un autre chemin de l'hôte. La copie vit aussi longtemps que l'ensemble Compose du build : un rollback vers ce build la retrouve ; elle est supprimée avec le déploiement (rétention, suppression du déploiement ou du projet) et le balayage horaire retire celles dont l'ensemble n'existe plus. Un build en échec ou annulé ne garde aucune copie.

## Accepté mais neutralisé

Un avertissement dans le journal du déploiement liste ce qui est ignoré.

| Clé | Effet | Pourquoi |
|---|---|---|
| `networks` (racine et services, y compris `name`, `driver`, `external`, `internal`, `ipam`) | Aucun réseau déclaré n'est créé ni rejoint. Chaque service reste sur le seul réseau du projet (`ciphera-p-<projet>`), avec l'alias `<service>.internal` et les `aliases` du fichier (minuscules, chiffres, `-` et `.`, 63 caractères, 16 par service au plus, jamais en `.internal`). `ipv4_address`, `ipv6_address`, `mac_address`, `link_local_ips`, `priority`, `driver_opts` d'un service sont ignorés. | Le réseau du projet porte le filtrage de sortie (pont `cphp…`) et l'isolement entre projets ; rejoindre un réseau externe ou celui d'un autre projet (par exemple `ciphera-internal`, où se trouve la base du plan de contrôle) le contournerait. |
| `name` d'un volume | Ignoré : le volume reste `<projet Compose>_<clé>`. | Un nom libre permettrait à deux projets de partager un volume ; le nom imposé sert aussi à supprimer les volumes avec le projet. `external`, `driver` et `driver_opts` restent refusés. |
| `name` à la racine | Ignoré : Ciphera garde son propre nom de projet Compose (tiré des UUID du projet et de l'environnement). | Un nom choisi pourrait viser les conteneurs ou volumes d'un autre projet. |

## Refusé

`privileged`, `network_mode`, `pid`, `ipc`, `uts`, `userns_mode`, `cgroup`, `cgroup_parent`, `devices`, `device_cgroup_rules`, `gpus`, `sysctls`, `runtime`, `isolation`, `ports` (le proxy publie le service exposé : utiliser `expose`), `volumes_from`, `external_links`, `container_name`, `configs`, `secrets`, `label_file`, `use_api_socket`, `provider`, `post_start`, `pre_stop`, `security_opt` autre que `no-new-privileges`, montage d'un chemin de l'hôte (absolu, `~`, socket Docker), montage du dépôt en écriture ou hors du dépôt, volumes externes ou avec pilote, `include`, `extends` vers un autre fichier, `env_file`, contexte ou Dockerfile hors du dépôt, et dans `build` : `entitlements`, `network`, `privileged`, `additional_contexts`, `ssh`, `secrets`, `cache_from`, `cache_to`, `extra_hosts`, `args`. Toute clé inconnue est refusée.
