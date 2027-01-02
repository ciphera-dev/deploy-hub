# Problèmes rencontrés

Format : symptôme (date), Contexte, Cause, Solution, À ne pas refaire.

## Chemins dynamiques non réécrits par apply (2026-11-21 12:51)
- Contexte : organize.py apply sur un export Claude Design
- Cause : chemins d'assets construits à l'exécution ('../../assets/db/'+x) non réécrits ; chemins entre guillemets doubles du bundle réécrits relativement au bundle (../../../../) au lieu de la page
- Solution : réécriture manuelle vers ../../web/src/assets/images/<cat>/ dans ApiPage, Connectors, Databases, ServersPage et vendor/ds-bundle.js
- À ne pas refaire : après apply, grep '../../assets/' et chemins à 4 niveaux dans les bundles
- Écrit par : claude-code

## Un developer pouvait viser la base du plan de contrôle ou obtenir root sur le nœud via Compose (2026-11-21 13:15)
- Contexte : Revue security-audit de conception (étape 8)
- Cause : Le plan d'origine mettait les apps et les conteneurs d'infra sur le même réseau Docker et ne bornait pas le contenu des fichiers Compose
- Solution : Réseau ciphera-internal + réseaux par projet ; compose_policy::check ; entitlements BuildKit refusés (Tasks 19, 24, 25)
- À ne pas refaire : Toute nouvelle façon de lancer un conteneur passe par la même politique et par un test d'isolement
- Écrit par : claude-code

## buildkitd tournait privilégié ; le relancer en rootless expose l'uid 1000 de l'hôte (2026-11-21)
- Contexte : relecture de la Task 19 (conteneurs d'infrastructure de l'agent)
- Cause : l'image buildkitd « rootful » exige `--privileged` ; l'image rootless qui la remplace tourne sous l'uid 1000 de l'hôte (fixé par l'image), parfois celui du premier utilisateur humain, et doit se passer de `no-new-privileges` (newuidmap setuid)
- Solution : image `v0.35.1-rootless` épinglée, non privilégiée, seule sur `ciphera-build`, bac à sable des processus de BuildKit conservé (`systempaths=unconfined`, jamais `--oci-worker-no-process-sandbox`) ; socket dans un dossier setgid du groupe de l'agent, buildkitd lancé avec `--group=-1` (l'ACL par défaut de la relecture 1 n'a pas tenu en CI) ; profil AppArmor limité à `userns` là où Ubuntu l'exige. Le parent 0750 ne protège PAS d'un compte local d'uid 1000 : voir l'entrée BLOQUANTE ci-dessous
- À ne pas refaire : ne jamais marquer un conteneur `privileged` ; pour tout conteneur qui exige une exception (no-new-privileges, seccomp, AppArmor), la documenter dans le code et la tester
- Écrit par : claude-code

## BLOQUANT avant la Task 24 : un compte local d'uid 1000 contrôle buildkitd (2026-11-22)
- Contexte : relecture 2 de la Task 19 (buildkitd rootless)
- Cause : l'image `moby/buildkit:rootless` fixe l'uid 1000 ; buildkitd et rootlesskit tournent sous l'uid 1000 de l'hôte dans l'espace de noms initial. Un compte local de même uid (souvent le premier utilisateur humain) atteint le socket par `/proc/<pid>/root` et peut entrer (`setns`) dans l'espace de noms de rootlesskit : lecture/modification des builds, du cache et des secrets. Le dossier parent 0750 n'y change rien.
- Solution : pour l'instant, avertissement d'`install.sh` nommant le compte (sans refus) et documentation (`infra.rs`, `ciphera.tmpfiles.conf`). **Avant que la Task 24 exécute des builds non fiables** : image dérivée avec un uid système dédié (plage de sous-uids réservée), ou refus/ajustement si le compte existe.
- **Résolu (Task 24a, 2026-11-22)** : buildkitd tourne sous le compte système `ciphera-build` (uid système propre, ni 0 ni 1000, refusé sinon par `install.sh`) avec sa propre plage de sous-uids/sous-gids, sans image dérivée : fichiers `passwd`/`group`/`subuid`/`subgid` minimaux générés par l'agent et montés en lecture seule, état dans `/var/lib/ciphera-buildkit` (0700), capacités réduites à SETUID/SETGID. Détails dans `decisions.md` › Task 24a. Seuls root et `ciphera-build` (sans shell ni mot de passe) partagent désormais l'uid de buildkitd.
- À ne pas refaire : ne pas présenter des permissions de chemin comme une frontière contre l'uid sous lequel tourne le processus lui-même
- Écrit par : claude-code

## CI réelle : tmpfiles « unsafe path transition » et busybox nslookup (2026-11-22)
- Contexte : premier run CI avec Docker réel (44960989689) de la Task 19
- Cause : (1) `systemd-tmpfiles` refuse de passer de `/run/ciphera-agent` (compte ciphera-agent) à `buildkit/` (uid 1000) → install.sh s'arrêtait ; (2) busybox `nslookup <nom>` essaie aussi les domaines de recherche du resolv.conf hôte, relayés en SERVFAIL depuis un réseau `internal` → code 1 alors que le nom se résout
- Solution : parent `/run/ciphera-agent` à `root:ciphera-agent` 0750 ; `nslookup -type=a ciphera-postgres.` (nom complet). Reproduit et vérifié localement (Debian + systemd-tmpfiles ; Docker-in-Podman ; e2e install-docker complet dans un conteneur systemd + Docker)
- À ne pas refaire : un dossier tmpfiles d'un compte non root ne contient jamais un dossier d'un autre compte ; sondes DNS toujours avec un nom complet
- Écrit par : claude-code

## CI réelle : socket de buildkitd inaccessible à l'agent malgré l'ACL par défaut (2026-11-22)
- Contexte : second run CI avec Docker réel (44964838736) de la Task 19, seul échec `(a) socket de buildkitd accessible a l'agent (ACL)`
- Cause : buildkitd fait `chmod 0660` puis `chown` du socket vers son propre uid:gid (1000:1000 sur l'hôte) ; l'accès de l'agent reposait uniquement sur l'héritage de l'ACL par défaut du dossier, qui n'a pas tenu sur l'hôte de la CI (passait en local ; le test n'affichait aucun diagnostic)
- Solution : dossier setgid `2770 1000:ciphera-agent` + `--group=-1`, sans ACL ; test e2e par vraie connexion avec diagnostics. Prouvé localement, avec un témoin sans le drapeau qui échoue
- À ne pas refaire : ne pas faire dépendre un droit d'accès des ACL par défaut quand un processus tiers chown/chmod le fichier ; tout test de droits affiche `stat`/`getfacl`/`id` en cas d'échec
- Écrit par : claude-code

## Proxy : lecture des en-têtes sans délai total, jusqu'à 1 Mio en mémoire (2026-11-22)
- Contexte : relecture de la Task 20 (slowloris sur le seul point d'entrée 80/443)
- Cause : Pingora 0.9.1 n'a pas de délai total de lecture des en-têtes (seulement 60 s entre deux lectures, fixe, `early_request_filter` n'intervient qu'une fois les en-têtes lus) et met en mémoire jusqu'à 1 Mio d'en-têtes (`MAX_HEADER_SIZE`) avant nos contrôles 431 (32 Kio, 100 en-têtes) ; la poignée de main TLS a un délai fixe de 60 s
- Solution partielle (relecture Task 20) : plafonds de connexions (16 384 au total, 256 par IP ou /64 IPv6) par `ConnectionFilter` avant TLS, compteur libéré à la fin de la connexion ; premier octet exigé sous 10 s ; `LimitNOFILE=65536`. Reste ouvert : un client qui envoie un octet toutes les 59 s garde sa connexion (dans la limite de 256 par IP) et chaque connexion peut retenir 1 Mio → **à fermer par le durcissement de la Task 34** (délai total d'en-têtes, voire lecteur d'en-têtes en amont de Pingora ou limitation de débit par IP)
- **Résolu (Task 34c-1, 2026-11-23)** : délai total d'en-têtes de 20 s par connexion (y compris l'attente entre deux requêtes d'une connexion persistante), armé par `Capped::process_new` et désarmé par `early_request_filter` ; poignée de main TLS bornée à 10 s (descripteur dupliqué fermé au-delà, rappel pré-TLS de Pingora) ; au plus 32 poignées en cours par IP (ou /64), comptées 11 s au plus. Le plafond de 1 Mio reste celui de Pingora, mais une connexion ne le retient plus que 20 s. Tests : `crates/proxy/tests/forward.rs` (Linux)
- À ne pas refaire : ne pas croire qu'un `set_read_timeout` posé dans un filtre de requête couvre la lecture des en-têtes
- Écrit par : claude-code (implémenteur Task 20, relecture 1)

## Webhook GitHub : risques résiduels connus (2026-11-22)
- Contexte : revue sécurité (secure-code-review, api-security) de la Task 23, `POST /v1/webhooks/github`
- Cause : la route est publique ; dans la première version, chaque requête lisait `github_app` et déchiffrait le secret de webhook (age) avant le contrôle HMAC, sans limitation de débit. GitHub ne signe aucun en-tête d'horodatage : l'anti-rejeu reposait donc sur une table purgée après 24 h, sans borne de fraîcheur signée (une livraison ancienne restait acceptable après la purge)
- Solution : corps plafonné à 5 Mio, HMAC à temps constant avant tout JSON, anti-rejeu 24 h, et (relecture 1) **fraîcheur signée** : la date du push lue dans le corps signé (`repository.pushed_at`, entier ou RFC 3339, sinon `head_commit.timestamp`) doit dater de moins de 24 h (même constante que la purge, `REPLAY_WINDOW_SECS`) et d'au plus 5 min dans le futur ; sinon, ou sans date, 200 ignoré et rien en file. Une livraison ne peut donc plus être rejouée après l'oubli de son identifiant (prix : une relivraison manuelle d'un push de plus de 24 h est ignorée). Sans App connectée : 401, comme une signature invalide. Reste ouvert → **limitation de débit par IP des routes publiques, à traiter par le durcissement de la Task 34**
- **Résolu (Task 34c-2, puis R20)** : limite en mémoire par IP des routes publiques avant tout accès à la base (`http/public_limit.rs`) ; push dédupliqués aussi sur l'empreinte du corps (R20, migration 0033).
- À ne pas refaire : ne pas parser le JSON d'un webhook avant d'avoir vérifié la signature sur le corps brut ; ne jamais fier l'anti-rejeu à une table purgée sans borne de fraîcheur signée au moins aussi courte
- Écrit par : claude-code (implémenteur Task 23)

## CI réelle : useradd attribue des sous-ids à un compte non système (2026-11-22)
- Contexte : release (test) install-e2e, cas (e) d'`install/tests/run.sh` (ciphera-build d'uid 1000 pré-créé), run 44992141193, 3 distributions
- Cause : `useradd` (shadow ≥ 4.x, `SUB_UID_*`/`SUB_GID_*` de login.defs) attribue lui-même une plage de 65536 sous-uids/sous-gids à tout compte d'uid ≥ UID_MIN ; la fixture avait donc déjà une plage avant qu'install.sh ne tourne. install.sh refuse bien avant d'écrire (check_build_account avant ensure_subids), vérifié sur debian:12, ubuntu:24.04, fedora:45
- Solution : le test compare /etc/subuid et /etc/subgid avant et après install.sh au lieu d'exiger l'absence de ligne ciphera-build
- À ne pas refaire : ne pas affirmer « aucune plage » après un `useradd` non système ; distinguer ce que l'outil testé a écrit de ce que le système avait déjà
- Écrit par : claude-code (implémenteur Task 24a, correctif CI 1)

## CI réelle : téléchargement des outils tiers impossible dans le conteneur Fedora d'install-e2e (2026-11-22)
- **Contexte** : release (test) install-e2e, run 45003029721 (commit b44cd1a). debian et ubuntu passent ; sur fedora, `telechargement impossible : https://github.com/railwayapp/railpack/...` fait échouer tous les cas (a), et le cas (e) échoue avec un autre motif.
- **Cause** : le mode test exporte `CURL_CA_BUNDLE=<certificat auto-signé du serveur de test>`.
  - Le curl de Debian/Ubuntu garde en plus son CApath `/etc/ssl/certs` : GitHub reste vérifié.
  - Celui de Fedora ne fait confiance qu'au fichier donné, donc échec TLS (curl 60).
  - Reproduit avec podman (debian:12 : code 0 ; fedora:45 : code 60 ; fedora sans la variable : code 0). Ni le réseau ni le nom de l'archive n'étaient en cause.
  - De plus, le refus du compte ciphera-build d'uid 1000 venait après les téléchargements.
- **Solution** :
  - install.sh fait ses vérifications locales (`preflight_checks` : compte ciphera-build existant, plages) avant tout téléchargement.
  - En mode test seulement, `CIPHERA_TOOLS_BASE_URL` remplace `https://github.com` comme origine de railpack, buildctl et mise. Mêmes contrôles que `CIPHERA_RELEASE_BASE_URL` (fonction commune `check_test_url`), SHA-256 épinglés toujours vérifiés.
  - run.sh télécharge une fois ces archives sur l'hôte (versions et empreintes lues dans install.sh, vérifiées) et les sert par le serveur de test.
  - Nouveaux cas : miroir refusé sans mode test, (f) archive railpack altérée sur le miroir refusée.
- **À ne pas refaire** :
  - ne pas supposer que `CURL_CA_BUNDLE` s'ajoute aux autorités du système : selon la distribution, il les remplace ;
  - dans un test hermétique, ne laisser aucun téléchargement externe aux conteneurs.
- Écrit par : claude-code (implémenteur Task 24b, correctif CI 1)

## 2026-11-23 — IP du nœud inconnue après une installation standard (golden-path CI)
- **Symptôme** : job CI `e2e-golden-path` (run 45177092112), étape Domaines : « Vérifier le DNS » renvoie « IP publique du nœud inconnue : définissez CIPHERA_PUBLIC_IP. ».
- **Cause** : la doc de `CIPHERA_PUBLIC_IP` (crates/shared/src/config.rs) annonçait un repli sur l'IP du certificat du panneau (`ciphera init --public-ip`), jamais implémenté ; install.sh n'écrit pas non plus `CIPHERA_PUBLIC_IP`. Sur toute installation standard, la vérification DNS des domaines échouait et le domaine généré n'était jamais créé.
- **Solution** : `pki::ip_from_cert_pem` (SAN IP unique) et `tls::with_panel_ip` appliqué au démarrage du serveur (`main.rs`) : sans `CIPHERA_PUBLIC_IP` ni IP dans `CIPHERA_PUBLIC_URL`, l'IP du nœud est celle de `tls/panel.crt`. Variable explicite toujours prioritaire. Tests : `crates/pki/tests/ca.rs`, `tls::tests`.
- **À ne pas refaire** : un repli documenté dans un tableau de configuration doit avoir son test ; le parcours golden-path (instance réelle) est le seul à couvrir la chaîne install.sh → configuration effective.
- Écrit par : claude-code (implémenteur Task 34b, correctif CI 1)

## 2026-11-23 — Durcissement Task 34c-1 : risques résiduels
- **Contexte** : filtrage de la sortie des builds (table nftables `inet ciphera_egress`) et durcissement du proxy (SNI/Host, contrôles des certificats, état privé, suppression pendant une émission).
- **Ordre des commandes de certificat** : l'agent traite les commandes du proxy en tâches parallèles et le protocole n'a pas d'identifiant de requête. Le proxy abandonne un certificat dont l'hôte a été retiré pendant l'émission (ticket par hôte), et le plan de contrôle n'envoie plus `RemoveCertificate` quand le domaine a été rajouté (N5). Reste : un `RemoveCertificate` doublé par un `IssueCertificate` d'un nouvel ajout peut encore supprimer le nouveau certificat ; « Vérifier » (CheckCertificate) relance alors l'émission → **identifiant de requête et file ordonnée par hôte, v0.2**.
- **mise et ses greffons asdf/vfox** : railpack construit lui-même l'environnement de mise (sans hériter du nôtre), donc `MISE_DISABLE_BACKENDS` ne peut pas lui être passé ; un greffon asdf (shell) ou vfox (Lua) choisi par un dépôt s'exécute pendant `railpack prepare`. Confiné par le bac à sable (non root, sans capacité, racine en lecture seule, tmpfs `noexec`, sortie filtrée). Voir decisions.md.
- **Filtre de sortie vidé** : un `nft flush ruleset` (administrateur, autre outil de pare-feu) retire la table jusqu'au prochain redémarrage de `ciphera-agent` ; rien ne la surveille en continu. **Résolu en partie (R28)** : `ciphera-egress-check.timer` recharge la table toutes les 5 min ; reste la fenêtre de 5 min au plus (voir « Résiduels acceptés v0.1.0 »).
- **Builds privés de réseau local** : un build ne joint ni l'hôte (ses propres sites publics compris, s'ils sont servis par ce nœud), ni un miroir de paquets ou un registre sur une plage privée ; seul le DNS (port 53) y reste ouvert, pour les résolveurs privés des clouds.
- **DNS ouvert partout** : l'exception DNS des ponts de build vaut pour le port 53 de toute adresse (l'hôte, les plages privées, 169.254.169.254:53), pas seulement pour les résolveurs configurés. Accepté : on ne joint qu'un serveur DNS. Piste : ne l'ouvrir que vers les résolveurs de `/etc/resolv.conf` ou de `/run/systemd/resolve/resolv.conf`, lus au chargement de la table. **Résolu (R28)** : le port 53 des ponts de build n'est ouvert que vers les résolveurs de l'hôte, lus au chargement de la table.
- **Refus tardif pris pour celui du rajout** : un domaine supprimé puis rajouté pendant sa première émission. Le refus de cette première émission (`install_ticket`) revient comme une réponse `Certificate` associée au seul hôte, et peut être pris pour le résultat de l'émission du domaine rajouté. Effet : un échec affiché à tort, puis une nouvelle tentative qui réussit. Même cause que l'ordre des commandes (pas d'identifiant de requête).
- **Plafond global des poignées de main TLS (relecture, corrigé)** : 32 sources (des /64 IPv6) à 32 poignées lentes remplissaient les 1 024 places et faisaient refuser tout nouveau HTTPS. Désormais, plafond plein, la plus ancienne poignée de main surveillée est coupée au profit du nouveau venu. Il reste qu'un attaquant ouvrant plus de 1 024 poignées de main pendant celle d'un client légitime peut encore couper ce client.
- **nftables requis** : install.sh l'installe. install.sh l'installe même sans Docker, car l'unité de l'agent est toujours activée et démarre dès que Docker apparaît. L'updater refuse, avant toute modification, une release dont une unité exige un outil absent de l'hôte (`/usr/sbin/nft`), et nomme le paquet à installer. Les images de test d'install-e2e incluent `nftables`.
- Écrit par : claude-code (implémenteur Task 34c-1)

## 2026-11-23 — CI acme-pebble : `tempfile::tempdir()` n'est pas privé
- **Symptôme** : job `acme-pebble` (run 45195649876, commit 5fdc3cd), `load_or_create_key` refuse le dossier d'état du test : « /tmp/.tmpXXXX : doit etre en mode 0700 ».
- **Cause** : `tempfile::tempdir()` (3.27) crée le dossier sans mode explicite, donc 0777 moins le umask, soit 0755 sur les runners. Le contrôle du proxy (0700 exigé, comme `StateDirectoryMode=0700`) est juste. Le test `#[ignore]` (Pebble) n'avait pas été lancé localement.
- **Solution** : le test utilise un sous-dossier `state` créé par le proxy lui-même (0700). Les vraies installations passaient déjà : systemd crée `/var/lib/ciphera-proxy` en 0700 au compte ciphera-proxy, et le proxy crée `certs/` et `acme/` en 0700 et ses fichiers en 0600 (déjà le cas avant la Task 34c-1).
- **À ne pas refaire** : un test qui alimente du code vérifiant les droits doit créer ses dossiers en 0700 (`create_private_dir`, ou `tempfile::Builder::permissions`). Lancer localement les tests `#[ignore]` touchés (Pebble en conteneur : `--network container:<conteneur de build>`).
- Écrit par : claude-code (implémenteur Task 34c-1, correctif CI 1)

## 2026-11-23 — Durcissement Task 34c-2 : risques résiduels
- **Contexte** : jobs et lien agent (reprise du LISTEN, garde `attempts < max_attempts`, renvoi sur outbox pleine, `RequestState` après `Lagged`), journaux et métriques liés au serveur émetteur, limites des routes publiques, secrets des variables liés à leur ligne, AppShell, updater, matrice d'autorisation, `public_ip`.
- **Origine des journaux suivis avant l'attribution** : un abonnement à un déploiement encore en file (sans `server_id`) retient le premier serveur qui envoie une ligne pour cette cible (confiance au premier émetteur). Un agent compromis qui devance le bon peut alors injecter des lignes dans ce flux en direct (pas dans `deployment_logs` : l'enregistrement exige le `server_id` du déploiement). **Résolu (R19, D-SEC-4)** : l'origine d'un build est fixée par le plan de contrôle avant l'envoi (`LogHub::assign_build`, relue en base après redémarrage) ; une cible sans origine connue ignore les lignes.
- **Compteurs des routes publiques en mémoire** (`http/public_limit.rs`) : remis à zéro au redémarrage du plan de contrôle ; une table par catégorie, bornée à 10 000 clés, la plus ancienne évincée quand elle est pleine (relecture : la première version faisait partager une seule fenêtre, fermée, à toutes les nouvelles sources, ce qui laissait une rafale depuis un /48 IPv6 faire refuser les livraisons GitHub et les hooks valides). Une rafale depuis de nombreuses sources peut donc remettre à zéro le compteur d'une autre source (échec ouvert, HMAC ou secret toujours vérifiés derrière).
- **Secrets encore non liés à leur ligne** : clé privée de la GitHub App, secret du webhook, secret TOTP, mot de passe SMTP restent chiffrés age sans étiquette (seules les variables le sont). Un retour arrière de l'updater qui ne restaurerait pas la base laisserait l'ancien binaire incapable de lire les variables secrètes rechiffrées : l'updater restaure toujours la sauvegarde `pg_dump` quand la nouvelle version a tourné. **Résolu (R16, H03-1)** : tous les secrets scellés (SMTP, clé et secret de webhook de la GitHub App, graines TOTP, variables) sont liés à leur ligne (`seal_bound`/`open_bound`) ; vérifié en R44 : plus aucun appel non lié hors de la reliaison de transition (`open_unbound_for_rebind`, à retirer en v0.2).
- **Garde de reprise des jobs** (`attempts < max_attempts` dans la branche « bail expiré » de `claim`) : défense en profondeur, sans test RED déterministe (le chemin normal marque déjà `failed` à la dernière tentative).
- **`RequestState` côté agent** : traité dans `crates/agent/src/main.rs` (binaire), sans test unitaire ; la demande côté plan de contrôle est testée (`lagged_agent_events_request_a_full_state`).
- **Retrait d'un membre, changement de rôle (R2 du brief)** : aucun endpoint n'existe encore (écran Équipe en maquette ; seul `POST /api/team/members/{id}/reset-link`). Tout futur endpoint qui retire un membre ou change un rôle doit appeler `state.access.notify()` (comme `me.rs`, `organization.rs`, `settings.rs`). **Résolu (R5, R6, H02-3)** : `PATCH`/`DELETE /api/team/members/{id}` et l'annulation des invitations existent, avec les règles de rang (`Role::can_manage`) ; vérifié en R44 : `http/team.rs` appelle `state.access.notify()` après la validation du changement de rôle et du retrait.
- **Faux positifs « secret en clair »** : valeurs factices des tests renommées (`sk_test_…`, `…-test-…`) ; les en-têtes PEM factices des tests sont construits par `concat!` pour ne pas imiter une vraie clé dans la source. Le scanner n'a pas été modifié.
- **Relecture 1** : lignes de journal d'un autre serveur reçues pendant une panne de base : retenues avec leur serveur et revérifiées au retour de la base (avant : enregistrées sans contrôle). `RequestState` : une demande au plus toutes les 10 s côté plan de contrôle, lectures d'état fusionnées côté agent.
- **Relecture 2** : l'anti-rebond de `RequestState` perdait la demande de fin d'intervalle (pertes survenues dans les 10 s jamais rattrapées avant le chien de garde) ; corrigé des deux côtés (demande différée unique, relecture unique après la lecture en cours). Reste : une ligne de journal retenue faute de base puis revérifiée est enregistrée après les lignes arrivées entre-temps (ordre d'enregistrement, pas d'horodatage, modifié).
- Écrit par : claude-code (implémenteur Task 34c-2)

## 2026-11-23 — Revue de sécurité v0.1 (Task 34d) : second facteur deviné sur la durée, Argon2 sans plafond
- **Contexte** : revue `security-audit` (guidance), `sharp-edges` et `differential-review` de 8d3ee41..HEAD (auth, sessions, autorisation, routes publiques).
- **Second facteur sans verrouillage progressif (moyen, confirmé)** : `admit_mfa` ne limitait qu'à 5 échecs par 15 min. Qui détient le mot de passe pouvait essayer 480 codes TOTP par jour (2 fenêtres acceptées sur 10^6) : environ 3 % de réussite en un mois, près de 30 % en un an, contre l'exigence « verrouillage progressif » d'`exigences.md`. **Corrigé** : 20 échecs par compte sur 24 h au plus (test `mfa_failures_are_capped_per_day`).
- **Argon2 sans plafond de concurrence (élevé, confirmé par lecture du code)** : chaque connexion sans compte lançait un Argon2 de 19 Mio dans le pool bloquant de tokio (512 fils). La limite par IP (50 échecs) laisse 50 calculs en vol par IP ou /64 : une dizaine d'IPv4, ou un seul /56 IPv6, suffit à demander ~10 Gio et à faire tuer le plan de contrôle (unité sans `MemoryMax`). Non reproduit à l'échelle (pas de charge réseau lancée). **Corrigé** : `password::offload`, 4 calculs simultanés, 503 après 10 s d'attente (tests `offload_bounds_concurrent_work`, `offload_gives_up_when_saturated`). Reste : sous une telle rafale, les connexions légitimes attendent ou reçoivent 503.
- **Relecture** : le plafond journalier ne vise plus que le TOTP (codes de secours et passkeys restent utilisables), une réinitialisation du mot de passe efface les échecs de second facteur, et un refus 503 `busy` ne compte plus comme un échec (connexion ni second facteur).
- **À ne pas refaire** : tout calcul coûteux déclenchable sans session passe par un sémaphore global, pas seulement par une limite par IP ; une limite par fenêtre courte doit être doublée d'un plafond long quand l'espace à deviner est petit (codes à 6 chiffres).
- Écrit par : claude-code (implémenteur Task 34d)

## 2026-11-23 — Relecture finale v0.1 : risques residuels apres corrections
- **Certificats** : la CA (10 ans) n'est pas renouvelee ; la cle de l'agent ne tourne pas ; `agents/local.crt` n'est pas mis a jour par le renouvellement automatique (avertissement « deja enregistre autrement » au demarrage, sans effet) ; entre les deux renommages (cle puis certificat du lien ou du panneau), un arret brutal laisse une paire incoherente : `ciphera admin renew-certs` la refait. **Résolu en partie** : rotation de la CA par `ciphera admin rotate-ca` (R49, manuelle, rappel au propriétaire à moins d'un an) ; paire écrite atomiquement par manifeste, reprise au démarrage (R30). Reste : clé de l'agent sans rotation (même clé au renouvellement).
- **Routes gardees** : la table reprise au demarrage est la derniere recue ; un changement fait pendant l'absence du plan de controle n'y est pas.
- **Updater** : `post-install` ne fait rien en v0.1 ; une unite retiree qui echoue a l'arret n'empeche pas la mise a jour (avertissement).
- **install.sh** : une desinstallation sans purge retire `/usr/local/share/ciphera` ; une reinstallation ensuite n'est pas detectee comme relance.
- **Mineurs de la relecture** :
  - B-M3 : un déploiement est annoncé réussi avant l'accusé du proxy (toujours vrai, voir « Résiduels acceptés v0.1.0 ») ;
  - confirmation renforcée de la création d'un hook de déploiement et de la suppression de l'organisation : **Résolu (R37)**, step-up mot de passe + code du second facteur (`auth/step_up.rs`) ;
  - B-M1, étiquettes `dev.ciphera.*` : **Résolu (R9, H07-2)** ; vérifié en R44 : l'agent pose toujours les quatre étiquettes réservées, vides si sans objet (`docker::scope_labels`).
- **Relecture des corrections, laisses en l'etat** : M1 (connexions h2 du panneau sans delai d'inactivite dans `http/listener.rs` ; plafond de 128 connexions par IP genant derriere un NAT partage) — **Résolu (R34)** pour le délai d'inactivité HTTP/2 (60 s par connexion, fermeture par GOAWAY), le plafond par IP reste ; M4 (l'agent arrete la reprise de `routes.json` au premier envoi refuse au lieu de continuer les essais) ; M5 (une route perimee est resservie apres un redemarrage jusqu'a la reconnexion du plan de controle).
- **Registre des unites (I1)** : une unite conservee par l'archive n'est jamais reactivee, donc une section `[Install]` modifiee par une release (autre cible `WantedBy=`) ne refait pas ses liens ; a traiter dans `post-install` de la release concernee. `install.sh` en reparation reactive toujours ses unites (`enable --now`), y compris `ciphera-updater.path` desactivee a la main.
- **install.sh (M2)** : relecture de la version et du journal sous le verrou, sans test automatise (course non reproductible dans `run.sh`).
- **Etat des certificats (M3)** : journalise seulement (`warning`/`error`), pas encore affiche dans le panneau.
- Ecrit par : claude-code (correcteur de la relecture finale v0.1)

## 2026-11-24 — Audit : ressources de buildkitd, builds concurrents, image et clone sans plafond, outils non tues (Task R3)
- Resolu (sous reserve du job agent-docker) : buildkitd sans limite de processus, memoire ni CPU ; cache sans seuil de ramasse-miettes ; deux builds simultanes (RUN concurrents) ; image chargee dans Docker et clone sans plafond ; delai d'un outil sans arret de ses descendants.
- Reste : profil AppArmor de buildkitd non applique (`flags=(unconfined)`), voir threat-model R13. **Résolu (R3b, D-BUILD-3)** : profil appliqué (variantes AppArmor 3 et 4) ; jobs `agent-docker` et `apparmor-syntax` verts sur `main`.

## 2026-11-24 — CI rouge après l'état BuildKit par projet : socket de test trop long
- Symptôme : job `agent-docker`, chaque build attend 120 s puis « buildkitd n'a pas créé …/buildkitd.sock ».
- Cause : chemin de socket des tests (119 octets) au-delà de la limite `sun_path` (107 + NUL) ; buildkitd créait le socket mais `connect()` échouait. Production non touchée (~79 octets).
- Solution : dossiers de test courts ; chemin > 107 octets refusé avant de lancer le conteneur ; diagnostic complet (état, dossier, journal) dans le journal de l'agent, message court dans le journal de build ; échec rapide si le conteneur s'arrête.
- À ne pas refaire : un test « le fichier existe » ne prouve pas qu'un socket Unix est joignable ; garder les chemins de socket courts.
- Écrit par : claude-code (orchestrateur)

## 2026-11-24 — CI : conteneur buildkitd « zombie » à la désinstallation, test de purge instable
- Symptôme : `install-docker` échouait sur « (b) conteneurs retires » (`docker rm -f` : « PID is zombie and can not be killed ») ; `agent-docker` échouait par moments sur `project_state_removed_on_remove_project`.
- Cause : un buildkitd encore en marche (rootlesskit en PID 1) était supprimé de force par SIGKILL ; Docker abandonnait parfois. Même défaut dans `BuildkitManager::remove_locked`, dont l'erreur n'était que journalisée.
- Correctif : arrêt propre avant suppression (agent et uninstall.sh), init Docker en PID 1 pour buildkitd, essais bornés de suppression ; uninstall.sh sort en 1 et `--purge` ne supprime rien si des conteneurs restent ; install.sh avertit si docker-init manque (les builds échoueraient).
- Reste : si le démon Docker est arrêté, uninstall.sh sort en 0 et `--purge` supprime quand même les répertoires (préexistant).

## 2026-11-25 — CI rouge (agent-docker) après R55 : test d'annulation Compose
- Symptôme : `cancel_restores_dependency_services` (deploy_it.rs, Docker réel) attendait un service exposé jamais créé.
- Cause : le test demandait 60 essais de sonde alors que l'agent en admet 30 (`Healthcheck::MAX_TRIES`) ; `Start` refusait l'ordre avant tout lancement.
- Correction : le test utilise `MAX_TRIES`, attend l'étape (Healthcheck, Started) signalée par l'agent et échoue aussitôt (étapes et journal affichés) si le déploiement se termine avant l'annulation ; `compose_spec` refuse un nombre d'essais hors bornes.
- Leçon : les fichiers de tests réservés à unix ne sont jamais compilés ni lancés sous Windows ; la CI agent-docker est leur premier passage réel.
- Statut : Résolu.

## 2026-11-25 — Journaux d'agent : ligne partielle envoyée, fin ou début de secret visible (garantie R18)
- Symptôme : CI agent-docker rouge sur `long_log_line_is_reassembled_with_the_secret_contiguous` (32768 au lieu de 36404) ; cause du test : lecture pendant que le conteneur écrivait encore (test corrigé : attente de la sortie du conteneur).
- Faille réelle trouvée par la relecture (présente depuis R18) : `LogAssembler::finish()` envoyait la ligne en cours sur toute fin de flux (erreur, délai de prepare, conteneur encore en marche) ; une lecture `tail` ou après rotation (json-file 10m×3) pouvait commencer sur une trame de suite ; sur un conteneur TTY, l'horodatage de Docker restait au milieu de la ligne. Dans ces cas, un secret à cheval sur une trame sortait en partie non masqué (`redact_line` ne masque que la valeur entière).
- Correction (fail-closed) : ligne en attente envoyée seulement sur une fin propre d'une lecture sans suivi d'un conteneur sorti (même exécution avant/après) ; sinon « [ligne incomplète ignorée] » ; toute lecture réelle (`Tail(n)` qui demande n+1, `Beginning`) remplace la première ligne de chaque flux par ce repère ; fin d'un suivi : ligne en attente toujours écartée ; conteneur TTY ou illisible : `timestamps: false` (heure de réception).
- Limites acceptées : première ligne d'une lecture perdue (repère) ; sur un TTY, une ligne qui commence par un horodatage RFC 3339 `Z` le perd (sans fuite, à corriger : sauter `strip_timestamp`/`split_log_chunk` quand les horodatages sont désactivés).
- Statut : Résolu (reste le défaut mineur ci-dessus).

## 2026-11-25 — CI rouge (install-docker) après R30 : témoin du panneau sondé trop tôt
- Symptôme : « (a) temoin (pont par defaut) : panneau de l'hote joignable » en échec deux fois sur 0f4d8a6 (connexion refusée sur <ip>:8443), le reste du test vert.
- Cause : les sondes de sortie passaient avant le premier `panel_up` du script ; le panneau était prêt à temps par hasard jusque-là. Un refus pendant le démarrage faussait aussi les cas « bloqué » (BuildKit, ciphera-prepare).
- Correction : `check "(a) panneau joignable avant les sondes de sortie" panel_up` avant les sondes (fix/ci-panel-witness).

## 2026-11-25 — CI rouge (e2e-golden-path) : polices en data: refusées par la CSP
- Symptôme : 15 violations « font-src data » relevées par l'écouteur CSP ajouté en R33 (polices woff/woff2 inlinées par Vite sous `assetsInlineLimit`) ; défaut antérieur à R33, rendu visible par lui.
- Correction (fix/csp-fonts) : les polices ne sont jamais inlinées (fichiers sous /assets/, servis par embed.rs avec cache immuable) ; `check-dist` échoue sur toute URI data: autre qu'image/* dans le CSS, le JS ou le HTML. La CSP n'est pas élargie.

## 2026-11-25 — CI rouge (test) après R36 : hooks de test à empreinte identique
- Symptôme : `team::removed_member_hooks_deleted` échoue sur la contrainte `deploy_hooks_token_hash_key` (migration 0037, R36) : le test insérait trois hooks avec la même empreinte.
- Correction (fix/ci-team-hooks) : empreintes distinctes par hook dans le test ; aucun changement de production.

## 2026-11-25 — CI rouge (e2e-golden-path) après R34 : création de l'App GitHub bloquée par la CSP
- Symptôme : après « Autoriser sur GitHub », la page reste sur /connectors au lieu d'aller sur github.com/settings/apps/new (golden-path.spec.ts:210). Masqué plusieurs commits car les CI suivantes étaient annulées par les nouveaux pushs.
- Cause : R34 a ajouté `form-action 'self'` ; le flux manifeste de l'App GitHub soumet un formulaire POST vers `https://github.com/settings/apps/new`.
- Résolu : `form-action 'self' https://github.com` (aucun joker, aucun autre hôte), épinglé par tests/headers.rs. Seul formulaire externe du panneau : web/src/features/connectors/api.ts.
- Leçon : vérifier le résultat CI de chaque commit de main, pas seulement le dernier (une exécution annulée ne prouve rien).

## 2026-11-25 — CI rouge (test) après R51 : poignée de main réinitialisée avant le ClientHello
- Symptôme : `conn_limit::tests::a_reset_connection_is_still_watched_and_evictable` panique (ReadError ECONNRESET, « debut de la poignee de main TLS ») : depuis R51, `HandshakeDeadline::process` lit le ClientHello avant rustls et renvoie une erreur sur une connexion réinitialisée.
- Défaut réel trouvé : sur erreur de `process`, Pingora se contente de lâcher le flux ; la place TLS restait comptée jusqu'à 11 s (et le descripteur dupliqué jusqu'à 10 s) pour toute poignée de main échouée avant rustls (client parti, ClientHello illisible, ClientHello sans nom refusé).
- Résolu : `ConnLimiter::handshake_failed(id, serial)` rend la place aussitôt (une seule fois, garde par numéro de surveillance) ; test renommé `a_reset_connection_gives_its_place_back` + test de double libération. Décision R31/R51 précisée : une poignée de main qui échoue avant rustls rend sa place tout de suite ; un échec à l'intérieur de rustls reste compté 11 s au plus (Pingora n'offre pas de crochet).
- Laissés : imprécision de file (une place d'une autre connexion en attente peut être rendue si plus d'1 s sépare `admit` et `process`, comme `enter`) ; pas de test « ClientHello valide ne rend rien » ni « sans SNI rend la place ».

## 2026-11-25 — CI rouge (install-docker) après R48 : service tué par seccomp à l'installation du certificat signé
- Symptôme : « renouvellement du lien : demande signee par ciphera-certsign » et « meme cle, CA de l'instance, 730 jours » en échec ; le signataire démarre et s'arrête en 1 s.
- Cause : le signataire signait bien. ciphera.service (`SystemCallFilter=~@privileged`, qui inclut `@chown`) appelait `fchown` en installant la réponse (`certs::stage`, recopie du propriétaire même déjà correct) et en créant `.pair.lock` ; seccomp le tuait (status=31/SYS), il redémarrait en boucle et la réponse n'était jamais installée.
- Résolu (af16080) : aucun appel quand le propriétaire est déjà le bon, seul root change un propriétaire, erreur claire sinon ; journaux warn pour une réponse ignorée, une demande abandonnée, un passage sans demande ; tests `only_root_changes_an_owner`, `service_paths_never_call_fchown_directly` ; install-docker vérifie l'absence de status=31/SYS et le message « certificat tls/link.crt renouvele ».
- Leçon : tout appel système d'un chemin du service doit être compatible avec son filtre seccomp ; un code cfg(unix) n'est vraiment vérifié qu'au premier passage de la CI Linux.
- Laissé : `SystemCallErrorNumber=EPERM` (erreur au lieu d'un arrêt) non adopté, choix de posture.

## 2026-11-26 — CI rouge (install-docker) : contrôles de masquage de la clé de la CA après rotate-ca
- Symptôme : « (a) rotate-ca : cle de la CA suivante masquee au service redemarre » et « cles de la CA masquees au service redemarre » en échec, 9 ms après `rotate-ca` / `--finish`.
- Cause : course dans le test, pas un défaut de masquage. ciphera.service est `Type=simple` : `systemctl restart` rend la main dès le fork, avant que systemd-executor monte l'espace de noms (`InaccessiblePaths`) et lance le binaire ; `/proc/<pid>/root` montrait encore la racine de l'hôte.
- Résolu : `ca_key_masked` attend un MainPID nouveau, actif, dont l'exécutable est déjà `/usr/local/bin/ciphera`, puis exige une clé non vide sur l'hôte et vide dans l'espace du service ; diagnostic complet (pid, stat, InaccessiblePaths, mountinfo, journal) en cas d'échec. Le contrôle échoue toujours si la clé est lisible par le service.

## 2026-11-26 — CI rouge (release-scripts) : ubuntu-latest passé à Ubuntu 26.04 (sha256sum uutils)
- Symptôme : « sha256sum: WARNING: 1 line is improperly formatted » puis « sign-release.sh : empreintes incorrectes » sur la release de test v9.9.5 (nom avec antislash, ajoutée par R42).
- Cause : `ubuntu-latest` est désormais Ubuntu 26.04, dont `sha256sum` est uutils 0.10.0 ; son `sha256sum -c` ne relit pas ses propres lignes échappées (`\hash  x\y`). GNU coreutils (Debian 12, Ubuntu 24.04) les relit.
- Résolu : `sign-release.sh` refuse les noms d'archive hors `[A-Za-z0-9._+-]` (les archives de production n'en ont jamais) ; le test écrit les lignes espace/échappée à la main et re-signe `SHA256SUMS` avec minisign, la couverture de `pages-site.sh` est gardée (sous uutils, la release est refusée en entier, plus strict) ; job `release-scripts` épinglé sur `ubuntu-24.04` comme `release.yml`.
- À surveiller : les autres jobs de ci.yml restent sur `ubuntu-latest` (26.04) ; tout écart coreutils/uutils dans un script shell peut y apparaître.

## 2026-11-26 — D-INST-1 (binaire) : Résolu par R52
- Le mode test de `ciphera-cli` n'existe que dans les builds `--features install-test` ; contrôle `strings` bloquant (échec fermé) sur les binaires des archives signées.

## 2026-11-26 — D-INST-3 : latest.json non signé et sans échéance — Résolu (R53)
- Signature minisign avec commentaire de confiance (version, issued, expires +120 j), vérifiée par le plan de contrôle et l'updater ; fichier expiré signalé sans blocage.

## 2026-11-26 — Changements d'équipe privilégiés sans second facteur (revue de clôture) — Résolu (R56)
- Invitation, changement de rôle, retrait de membre, réinitialisation du mot de passe ou du second facteur d'un membre et réglages SMTP exigent désormais le step-up ; les autres propriétaires sont toujours prévenus. L'agent n'accepte plus que 2 CA au plus.
## 2026-11-26 — Résiduels acceptés v0.1.0 (clôture de l'audit du 2026-11-24, R44)
Synthèse des limites connues et acceptées pour v0.1.0, formulées en état. Détail par identifiant : `docs/security/audit-2026-11-24-cloture.md`.
- **Plateforme** : le groupe `docker` équivaut à root sur l'hôte ; une seule identité age chiffre tous les secrets ; les conteneurs partagent le noyau de l'hôte ; dépendances signalées sans correctif amont (DEP-1, voir decisions.md R54) ; un conteneur peut tourner en root quand l'image l'exige (badge dans le panneau) ; tous les états BuildKit sont sous `ciphera-build` ; le disque utilisé par les étapes `RUN` n'est pas plafonné ; la variante AppArmor 3 du profil buildkitd n'est vérifiée que pour la syntaxe ; sans analyseur AppArmor, buildkitd tourne non confiné avec un avertissement.
- **Réseau** : les plages privées restent joignables par défaut depuis les builds ; 80/443 vers l'hôte restent ouverts ; après un `nft flush ruleset`, la table revient sous 5 min au plus et l'isolation Docker au redémarrage de Docker ; réseaux créés avant v0.1 non migrés ; les extensions mise de type asdf/vfox peuvent télécharger hors filtre.
- **Build** : les images tierces tirées par un compose ne sont pas bornées en taille ; le volume de préparation n'est pas plafonné ; un fichier compose peut étiqueter un volume.
- **Compose et déploiement** : la restauration est perdue si l'agent redémarre pendant l'opération ; pas d'attente de `service_healthy` ; fenêtre de course étroite entre deux déploiements ; ordre des commandes de certificat à revoir en v0.2 ; B-M3 (succès annoncé avant l'accusé du proxy).
- **Authentification** : le second facteur peut être bloqué 24 h par qui détient le mot de passe ; plafond par IP partagé derrière un NAT ; 503 sous rafale ; pas de plafond par compte ; RP ID WebAuthn tiré des variables explicites ; `X-Forwarded-Proto` lu seulement sur l'écoute locale du proxy ; jeton de première configuration ; `?token=` déprécié mais encore accepté ; un 429 sur WebSocket n'est pas visible dans le panneau ; limites des routes publiques en mémoire (remises à zéro au redémarrage) ; le jeton passé dans l'URL reste en mémoire du navigateur ; `/services` sans restriction de rôle ; `ciphera admin reset-mfa` (CLI) ne notifie pas ; l'empreinte du mot de passe n'est pas revérifiée dans la transaction de reset-mfa ; réglage du domaine du panneau sans step-up ; adresses des propriétaires destinataires des avis d'équipe gardées dans `jobs.payload` jusqu'à la purge (7 jours) ; un destinataire disparu peut recevoir jusqu'à 6 copies d'un avis ; deux propriétaires qui se retirent l'un l'autre en même temps : le second peut recevoir une erreur 500 (le résultat reste correct). Les changements d'équipe privilégiés exigent le step-up depuis R56.
- **PKI** : un agent révoqué peut encore recevoir des ordres pendant 5 s au plus ; la clé de l'agent n'est pas renouvelée ; l'ancienne CA reste de confiance pendant la rotation ; au plus 2 CA dans un jeu `TrustedCas` (R56), mais au début d'une rotation l'agent ne peut pas distinguer la CA suivante légitime d'une racine étrangère ajoutée par le plan de contrôle authentifié (elle ne remplace jamais la CA courante) ; courtes coupures du lien pendant la rotation ; `cert-rejected` n'est jamais purgé ; `::1` et `127.0.0.2` comptent comme boucle locale.
- **Proxy** : en-têtes jusqu'à 1 MiB tenus 20 s ; lecture amont de 60 s qui ferme un WebSocket inactif ; une rafale peut dépasser le débit moyen ; délais non configurables ; panneau exempté de limite sur tout port local ; lecture lente hors corps non bornée ; plafond par IP gênant derrière un NAT ; noms réservés dérivés de l'IP.
- **Domaines** : `sslip.io` partage la limite Let's Encrypt (repli HTTP) ; effets connus de recréation et de renommage ; noms publiés dans les journaux Certificate Transparency.
- **Livraison** : un `latest.json` valide peut être rejoué pendant 120 j au plus ; écart de vérification juste après une rotation de clé ; la re-signature mensuelle demande une approbation ; le premier passage réel du workflow de re-signature n'est pas encore observé ; affichage « Non vérifiée » ; 503 avant le premier passage de l'updater ; fichiers temporaires ; détection des 403/404 de `gh` ; publication de `dist/*` ; variables de test ignorées ; coût d'un dépassement non mesuré.
- **Variables** : formes encodées masquées jusqu'à 256 octets seulement ; cache du masqueur non borné ; `+` et `/` non encodés ; cas théorique d'égalité au départage ; pas de plafond global des déploiements conservés ; préfixe d'horodatage en mode TTY.
- **Actions de l'utilisateur** : H11-1, H11-2, D-REPO-3 (réglages GitHub et publication, voir le document de clôture).

## 2026-11-26 — Environnement `release` : un seul relecteur tant que le projet n'a qu'un mainteneur — Résiduel accepté (décision de l'utilisateur)
- Le projet n'a qu'un compte mainteneur : l'environnement `release` a un seul relecteur obligatoire, et *Prevent self-review* doit rester décoché (sinon personne ne peut approuver une release poussée par ce compte). La signature d'une release dépend donc de la seule approbation de ce compte. Releases immuables et ruleset des tags `v*` actifs.
- `new-signing-key.ps1 -CheckOnly` échoue volontairement sur ce point (il exige 2 relecteurs) ; la clé de signature est déjà dans l'environnement, le script n'est pas nécessaire pour v0.1.0.
- À faire dès l'arrivée d'un second mainteneur : 2 relecteurs, *Prevent self-review* coché, puis `-CheckOnly` vert (docs/operations/release.md, étape 7).

## 2026-11-26 — H11-2 : ancien historique (adresse e-mail personnelle) — nettoyé en local, purge GitHub demandée au support
- Constat vérifié le 2026-11-26 : 184 commits antérieurs à la réécriture du 24 novembre ne sont plus atteignables depuis aucune branche ni tag, mais GitHub les sert encore par leur identifiant ; 97 portent l'adresse e-mail personnelle de l'auteur. L'historique actuel n'utilise que l'adresse `noreply` de GitHub ; aucune pull request ne les garde en vie.
- Fait en local : `git reflog expire --expire=now --expire-unreachable=now --all` puis `git gc --prune=now` ; plus aucun de ces commits dans le dépôt local, `git fsck` sans erreur. Les deux sauvegardes `.bundle` du 24 novembre restent à côté du dépôt, dans un dossier non synchronisé.
- Reste (utilisateur) : demande de purge au support GitHub (suppression des commits non référencés et des vues en cache) avant de rendre le dépôt public. H11-2 reste résiduel jusqu'à la confirmation du support.

## 2026-11-30 — CI de main rouge depuis 8368bf9 (R66) sans être vue
- e2e `shell.spec.ts:82` : deux boutons « Compte » (avatar de l'en-tête et barre latérale) depuis R66 ; nouveaux avis RustSec (cargo-audit, cargo-deny) parus après le 27/11 ; install-docker en erreur réseau (HTTP 618 sur le téléchargement de railpack).
- Cause du retard : la CI de 8368bf9 n'a pas été surveillée après l'intégration de R66 (session coupée par manque de mémoire). Correction en cours : R69. Règle : surveiller la CI de chaque intégration avant d'en enchaîner une autre.

## 2026-12-01 — Suivis de R65 (Monitoring), non bloquants
- Rotation de l'ordre de lecture des conteneurs : un rang par mesure ; au-delà d'environ 70 conteneurs, un même conteneur peut rester non lu plus de 120 s (mesure périmée). Décaler du nombre de lectures abouties.
- Un conteneur servi non lu dans le budget disparaît du tableau au lieu d'afficher « Mesure indisponible » (protocole sans valeur absente pour ce cas).
- Ordre de mise à jour : le décodeur refuse les octets en trop, donc un agent v0.1.2 face à un plan de contrôle plus ancien voit ses mesures refusées. Mettre à jour le plan de contrôle avant les agents (à dire dans les notes de version).
- Test Docker réel des services Compose (`deploy_it.rs`, Unix) jamais lancé en local : à confirmer par le job CI `agent-docker`.

## 2026-12-01 — Avatar : image très allongée = centaines de Mo en mémoire (profil compris) — Résolu (R67)
- Constat (revue de R67) : `resize_to_fill` agrandissait d'abord l'image pour couvrir 256 × 256 en gardant les proportions, puis recadrait. Un PNG de 4096 × 1 pixel (quelques centaines d'octets) envoyé comme avatar de profil créait une image intermédiaire de 1 048 576 × 256 (environ 800 Mo), deux décodages pouvant tourner en même temps. Défaut présent dans la v0.1.1 et ouvert à tout membre connecté ; le plafond de dimensions à l'en-tête ne protégeait pas cette étape.
- Correction : carré central recadré d'abord (`crop_imm`), puis `resize_exact(256, 256)` ; image refusée dès l'en-tête si un côté fait moins de 16 px ou si le rapport dépasse 4:1 (422). Tests : 1024 × 1, 1 × 1024, 4096 × 1, 1 × 4096, 15 × 15 refusés sur les deux routes.
- À dire dans les notes de la v0.1.2 : correctif de sécurité (déni de service par un membre authentifié).

## 2026-12-01 — Suivis de R68 (responsive), non bloquants
- `viewport-fit=cover` absent de `web/index.html` : zones sûres iOS sans effet (voir decisions.md, R68).
- Cibles tactiles de 44 px non mesurées bouton par bouton (M9 de la revue) ; WebKit réel et zoom 200 % non testés.
- Un écran du test responsive journalise « <div> cannot be a descendant of <p> » (source non trouvée, sans lien avec le responsive).
- Projet › aperçu à 820 px : cartes de services empilées, peu denses (choix de design à revoir).

## 2026-12-05 — Test instable du proxy : content_length_with_transfer_encoding_is_not_smuggled
- Échec isolé sur main (run 47523575051, après T05 qui ne touche pas le proxy), vert à la relance : statut 200 mais corps de l'écho amont vide (assertion forward.rs:489). Course probable dans le serveur d'écho du test avec Connection: close. À corriger dans le test (lire le corps jusqu'à la fin), pas dans le proxy. Statut : ouvert.

## 2026-12-05 — Suivis de Compose C2 (aperçu de l'assistant), non bloquants
- Le test de dérive (`DRIFT_SAMPLE`) ne couvre pas les branches que l'aperçu code lui-même : type de montage refusé ou absent, `build.context` non textuel, définition de réseau non table, `scale`, options `tmpfs`.
- L'aperçu ne signale pas un montage long `type: volume` dont la source est un chemin (l'agent le refuse) ; sur un montage court invalide, la raison affichée peut différer de celle de l'agent.
- Le quota GitHub est débité même quand l'analyse vient du cache ; `${X:?}` dans un `x-` de premier niveau qu'aucun service ne reprend n'est pas détecté.
- Le comportement de l'agent n'est pas concerné (relecture C2 tour 3 : règles identiques).

## 2026-12-07 — Disque C plein par les compilations des worktrees — Résolu
- 25 dossiers `target` (un par worktree, plus des `target-R*`) occupaient environ 145 Go dans `Documents\Projets\ciphera-wt` : disque C à 0 Go libre, fichier d'échange bloqué, mémoire virtuelle libre sous 2,5 Go, compilations impossibles.
- Correction : caches des tâches terminées supprimés (135 Go libres) ; désormais un seul `CARGO_TARGET_DIR` partagé (`ciphera-wt\_target`) et suppression des worktrees intégrés. Restent : `ciphera-deploy\target` (36 Go) et le disque de la machine Podman (78 Go, images de test).

## 2026-12-08 — Suivis de Compose C6, non bloquants
- Ajouter au test buildctl réel une valeur qui commence par `=` et une valeur vide.
- Message de refus d'un secret vide non confirmé : il invite à « figer » une valeur vide (formulation à revoir).
- Masquage ligne par ligne : une ligne courte et banale d'un secret multi-ligne (ex. `true`) est masquée partout.
- `security-kit verify` : ❌ préexistant, `.agents/hooks.lock.json` absent alors que le hook mémoire est déclaré (à régénérer avec design-to-dev, accord utilisateur demandé).

## 2026-12-08 — Suivis de PQ1, non bloquants (avant v0.2)
- Aucun test ne prouve la négociation de X25519MLKEM768 par le vrai Pingora ni sur le lien QUIC (vérifier `negotiated_key_exchange_group`) — à faire en PQ2/PQ3.
- Aucun test ne relit une clé réellement générée par ring (CA, compte ACME) : ajouter des fixtures figées.
- Garde-fou de la CLI (`cli/tests/tls_provider.rs`) par sous-chaînes du manifeste : faux positifs possibles, pile TLS transitive non vue ; passer par `cargo metadata`/`Cargo.lock`.
- `tls_foreign_default.rs` casserait si rustls activait `prefer-post-quantum` (comparaison par noms de groupes) : installer un fournisseur X25519 seul dans ce test.
- `check_main_source` vérifie la présence de l'appel, pas l'arrêt en cas d'échec : helper `install_or_exit`. aws-lc-rs accepte des exposants RSA faibles que ring refusait (`app.rs:202`).
- Notices de licence d'AWS-LC et des crates tierces absentes des archives (`install/package.sh`), manque préexistant : avant v0.2.
- Lien des agents : ClientHello PQ sur deux datagrammes dès PQ1 (double Retry vu en PQ0) ; effet bénin, test de comptage des Retry en tête de PQ2.

## 2026-12-08 — Suivis de Compose C9, non bloquants
- Quota GitHub : une analyse coûte 17 appels (au lieu de 11) et le quota est prélevé avant la lecture du cache (une analyse en cache coûte aussi 17). Les requêtes invalides ne coûtent plus rien.
- `literal_address` et `address_to_provide` valent pour tout le fichier, pas par famille de service : un `REDIS_URL: redis://redis:6379` littéral rend « à fournir » un `POSTGRES_PASSWORD` cohérent (usage trompeur) ; limiter à la famille (Redis/Valkey vs bases) ou à l'hôte.
- Pas de génération pour les projets Dockerfile/Railpack (pas d'analyse des variables) ; `expects_database` exposé sans effet (sera utilisé par la création auto des bases managées).

## 2026-12-08 — Suivis de v0.2 T09, non bloquants
- `keep_key` écrit la clé remplacée avant son empreinte : un arrêt brutal entre les deux rend le nouveau jeton inutilisable ; supprimer l'empreinte d'abord, puis clé, puis nouvelle empreinte.
- Ctrl-C pendant le premier appel : le panneau a lié la clé avant que l'agent l'ait gardée, il faut un nouveau jeton (le message le dit).
- Tests faibles : le test du proxy hérite de `NO_PROXY` ; la limite de taille du corps n'est pas prouvée par un JSON valide de plus de 64 Kio.
- T10 : créer le compte `ciphera-agent` avant `join` ; un chown sauté ne donne qu'un avertissement (code 0) : l'installeur doit le traiter comme un échec et effacer le `--join-file`.
- T17 : documenter dans le modèle de menaces la lecture de `agent.env` par l'agent, la vérification du nom du lien, et que l'empreinte du jeton n'est pas un secret utilisable.

## 2026-12-08 — Suivis de v0.2 T10, non bloquants
- La chaîne de jonction reste dans l'argv d'install.sh et le journal de sudo pendant l'installation (interface du plan `curl … | sh -s -- --join <chaîne>`) : ajouter `--join-prompt` (lecture sur /dev/tty sans écho) et `--join-file` (T13 ou T17). **Résolu par v0.2 T2 P10 (2026-12-10).**
- Garde `set +x` : `--join=cj1_…` (syntaxe invalide) n'est pas reconnu, la ligne `+ main --join=…` s'affiche sous `sh -x` ; motif `*" --join"*`.
- `updater::Paths::under` est public : le réserver aux tests.
- T12 : rôle nœud réel dans l'updater (REQUIRED_UNITS, tmpfiles du nœud, `ReadWritePaths=/etc/ciphera` facultatif, reprise `Recover`), unités `ciphera-nodeop.*` dans `NODE_UNITS`.
- Proxy d'un nœud : redirige encore les hôtes IP vers 8443 où il n'y a pas de panneau (T17 ou tâche du proxy de nœud).

## 2026-12-08 — Suivis de v0.2 T11, non bloquants
- T15/T16 : champs déclarés par l'agent dans `<bdi>` avec « déclaré par l'agent », « local » pour une adresse de boucle locale, révocation et drainage masqués pour le serveur local.
- Révocation par la CLI : déconnexion par `watch_revocations` (5 s au plus), la CLI n'a pas le registre.

## 2026-12-08 — Suivis de Compose C8, non bloquants
- Ligne de plus de 64 Kio coupée au milieu d'un secret puis `\r` : un début de secret peut rester dans la cause (préexistant, très improbable).
- Secret à espaces connu seulement du plan de contrôle : avec les bornes courtes (200/90 octets), ses premiers mots peuvent rester (risque accepté).
- `ProgressSink::scrub` masque le journal valeur par valeur : deux secrets qui se chevauchent peuvent laisser une partie lisible (réutiliser `local::scrub` en une passe).
- Préfixe `#N` lu avant le retrait ANSI : s'il était coloré, repli sur l'ancien message (sans fuite).

## 2026-12-08 — Suivis de v0.2 T12, non bloquants
- **Confiance périmée après une nouvelle jonction sans `ops_public_key`.** L'ancien `ops.pub` et l'ancien `server-id` restent en place. Il faut les retirer ou refuser la jonction.
- **Pas de rotation de la clé d'ordres.** Si elle est perdue ou compromise, chaque nœud doit être rejoint de nouveau (à documenter en T17).
- **Résultats `Done`, `Failed` et `RootPassword` non authentifiés par root.** L'interface (T13/T16) les présente comme « rapportés par le serveur ».
- **`AgentUpdate` au-delà de 30 min.** L'assistant répond `Failed` alors que l'updater peut finir. T13 doit réconcilier ce résultat avec `agent_version` à la reconnexion.
- **Consignes de signature pour T13** (détail dans les consignes de l'orchestrateur) :
  - signer au moment de l'envoi ;
  - répondre 409 si le signataire manque ;
  - dédupliquer par `op_id`.
- **Points à documenter en T17 :**
  - `tls/ops-sign.key` est lisible par le compte du service : un panneau compromis donne les actions root, dans les limites de la politique ;
  - la clé ne doit pas entrer dans une sauvegarde exportée sans chiffrement ;
  - sans politique, tout est permis ;
  - un nœud en retard de plus de 2 min refuse les ordres.

## 2026-12-09 — Suivis de v0.2 T13, non bloquants
- **M2** : le mot de passe root est lié au compte du demandeur, pas à sa session. Le rôle n'est pas revérifié à la lecture.
- **M8** : un redémarrage n'est pas confirmé par `boot_id`, que `NodeInfo` ne transporte pas. Il faut faire évoluer le protocole.
- **N1** : un nœud compromis peut saturer le canal des résultats (256) avec des `op_id` inventés. Les résultats des autres serveurs sont alors perdus, y compris un mot de passe root déjà changé.
  - Il faut n'accepter un résultat que d'un serveur qui a une action en cours, ou limiter le débit par serveur.
- **N2** : si l'audit de lecture échoue, le mot de passe est remis en garde pour 10 min de plus. Il faut garder l'heure d'origine.
- **N3** : l'audit `server.op.forbidden` n'a pas de limite de débit.
- **M5** : si les 3 tentatives d'écriture d'un échec d'envoi échouent, la ligne reste `sent` jusqu'au balayage de 35 min.
- **`renew_cert`** : `done` signifie « renouvellement demandé », pas « certificat installé ». L'interface (T16) doit le dire.
- **Mot de passe root** : il passe par des copies impossibles à effacer (tampons QUIC, trame postcard, corps JSON). Il est perdu si le panneau redémarre avant la lecture, alors que le nœud l'a déjà changé.
- **Test instable** : `auth_login::per_account_argon2_single_flight` dépend du timing. Il a échoué une fois en CI (6 refus au lieu de 8), puis est passé à la relance.

## 2026-12-09 — Suivis de v0.2 T14, non bloquants
- **I1 (à faire en T16)** : `server_ssh_keys` enregistre les clés *demandées*, pas celles réellement déposées. Si le retrait d'une clé échoue sur le nœud, elle reste dans `authorized_keys` avec un accès root. Il faut afficher le statut du dernier dépôt et un indicateur « désynchronisé ».
- **I2 (à faire en T16)** : les serveurs à resynchroniser après une suppression de clé ne sont gardés que dans la réponse HTTP et dans l'audit. Il faut un marqueur persistant pour chaque serveur.
- **M4** : le step-up est consommé avant le second contrôle, comme dans T13.
- **M6** : `restore` duplique `ops::finish`.
- **gitleaks** : il scanne tout l'historique d'une PR. Une chaîne factice qui ressemble à un secret doit être construite à l'exécution dès le premier commit, sinon il faut réécrire la branche.

## 2026-12-09 — Suivis de v0.2 T15, non bloquants
- **T16, lien vers le serveur :** remplacer le `RoutePath` forcé de « Voir le serveur » par `to="/servers/$serverId"` avec `params`.
- **N1, focus :** à l'échéance, le focus n'est pas replacé. Ajouter `late` à `focusKey` et `data-autofocus` sur « Fermer la fenêtre ».
- **N2, libellé périmé :** pendant au plus 5 s après l'échéance, « En attente du serveur » reste affiché au-dessus d'un corps vide.
- **Tâche transverse :** borner la longueur du code du second facteur dans `useStepUp` (partagé avec Paramètres).
- **Design system :** créer un jeton de thème `--warning` pour remplacer `--srv-warn`, défini localement sur `.r-modal`.
- **Docs et vue d'ensemble :** `docs/operations/serveurs.md` n'existe pas encore (prévu en T17). `OverviewPage.tsx:261` affiche encore « Serveurs » comme « Disponible en v0.2 ».

## 2026-12-09 — Suivis de v0.2 T16, non bloquants
- **N1 :** en développement seulement, le double montage de React StrictMode peut consommer le mot de passe root à une réouverture depuis l'historique. Il suffit de différer le premier GET d'un tick.
- **N2 :** un 404 sur la lecture du mot de passe affiche à tort « seul le demandeur… ». L'action devrait aussi être marquée comme vue dans l'état « gone ».
- **N3 :** la variante `danger` du Button n'a pas de retour au survol.
- **Rôle dupliqué :** `useRole` de `ServersPage` et `useAccount` de `ServerManage` sont à factoriser.
- **Envoi impossible :** il compte comme « désynchronisé ». C'est prudent, mais pas toujours exact.
- **T17 :** documenter qu'une clé privée Ed25519 en PKCS#8 demande un OpenSSH récent (10.6 vérifié).
- **Revue T16 :** les mineurs M6, M7, M8 et M10 sont détaillés dans `.superpowers/sdd/v0.2/task-T16-report.md`.
- **CI :** un échec de `apparmor-syntax` sur « Mirror sync in progress » vient du miroir Ubuntu : relancer le job.

## 2026-12-09 — Suivis de v0.2 T17 et de la revue de sécurité de la tranche 1, non bloquants

**Exigences encore ouvertes**
- `install.sh` n'a ni `--join-prompt` ni `--join-file` : la chaîne de jonction reste visible dans argv pendant l'installation. **Résolu par v0.2 T2 P10 (2026-12-10).**
- Pas de CRL.
- Pas de rotation de la clé des ordres.
- Les résultats des actions ne sont pas signés.

**Enrôlement et jonction**
- **m1** : la CLI `ciphera admin create-join-token` ne vérifie pas la présence de la clé des ordres. Correctif : refuser l'enrôlement côté service si la clé manque (`enroll.rs:895`), ce qui couvre aussi le panneau. Un nœud qui rejoint sans cette clé garde son ancienne `ops.pub` (suivi T12).
- **m5** : le message `ops_signer_unavailable` affiché à la création d'un jeton est inadapté, et `AddServerModal` ne le traite pas.

**Ordres et politique**
- **R19** : un rejeu reste possible si l'horloge du nœud recule après l'expiration de l'entrée du journal.
- **m6** : ajouter au modèle de menaces un risque R22 « politique ouverte par défaut », ainsi que le chemin CLI de m1.
- **m3** : une politique en CRLF est jugée malformée, donc tout est refusé. À documenter, ou à tolérer.

**Révocation et proxy**
- Révoquer un serveur ne retire du nœud ni les clés SSH ni le mot de passe root.
- **m7** : le suivi T10 n'est pas repris. Le proxy d'un nœud redirige toujours les hôtes IP vers 8443.

**Documentation**
- **m2** : `serveurs.md` l.118 dit `agent_outdated` « pour toute action », alors que `renew_cert` n'est pas concerné.

**Fuzz**
- **m4** : ajouter `crates/proto/fuzz/seeds/** binary` à `.gitattributes`.
- **m8** : les graines ne sont pas relues côté `AgentToControl`.

**Non vérifié**
- `serveurs.md` n'a pas été rejoué sur un vrai nœud Linux (pare-feu, NAT, `bindv6only`).
- `cargo fuzz` n'a pas été lancé.

**Outillage kosmos 3.1.0**
- `foundations` donne 322 ❌, contre 0 avec design-to-dev 2.7.0 : nouvelles règles, avec beaucoup de faux positifs sur des chaînes de test. Il faut trier et refaire la référence.
- `security-kit verify` : `.agents/hooks.lock.json` manque. Sa régénération attend l'accord de l'utilisateur.
- Ces deux commandes réécrivent des fichiers suivis (`etat.md`, `fondations.md`). Les lancer dans un worktree jetable, ou restaurer ces fichiers après.

**Tests instables**
- `ws_logs::ninth_ws_stream_refused_for_same_account` a échoué une fois en local sur WSAENOBUFS (Windows, connexions à la base).

## 2026-12-09 — Contrainte `healthcheck_path` de la migration 0013 invalide (bug antérieur à la v0.2)
- **Constat** (implémenteur et relecteur de P02, vérifié sur PostgreSQL 17.11) : l'expression régulière de la contrainte contient `{0,1023}`. PostgreSQL limite les répétitions à 255 et renvoie l'erreur « invalid repetition count(s) » (2201B). **Toute valeur non nulle est donc refusée**, et le PATCH du chemin de healthcheck (`domains/mod.rs:401`) échoue en 500.
- **Correction prévue :** une migration additive qui remplace la contrainte par `char_length(healthcheck_path) <= 1024 AND healthcheck_path ~ '^/[!-~]*$'`, avec un test d'écriture réussie. À traiter avec la tâche 7 de la tranche 2, ou dans une petite tâche à part.
- **Suivi mineur de P02 :** `updated_at` des variables copiées vient de `now()` côté base et non de l'horloge de l'application.

## 2026-12-10 — Suivis de v0.2 T2 P12, non bloquants
- `GET /api/projects/{id}/environments/{env}/move` : aucune limite de débit, alors qu'un viewer peut l'appeler et qu'elle lance jusqu'à 20 résolutions DNS (6 s au plus) ; les résolutions abandonnées continuent dans `getaddrinfo`. Prévu en tâche 13 : cache par environnement ou plafond global. **Résolu par P13a (2026-12-11) : cache de 10 s et plafond de 64 résolutions, permis rendu au retour réel.**

## 2026-12-11 — Suivis de v0.2 T2 P13c et de la revue de sécurité de la tranche 2, non bloquants
- Constats de `docs/security/revue-v0.2-tranche-2.md` restés ouverts : F3 (accusé de retrait d'environnement non prouvé, R29), F4 (données restées sur un ancien serveur, R23, signalé dans le panneau), F5 (résolutions DNS de `GET …/move`, R26), F6 (`--join <chaîne>` encore accepté, à retirer dans une version majeure, R15). F1 réduit par un avertissement (R24), F2 corrigé (R25).
- M4 : un `password` ou un `code` envoyé dans `PATCH /api/servers/{id}` sans changement d'IP est accepté et ignoré sans signal. Piste : le refuser, ou le dire dans la doc utoipa.
- M7 (information) : le compteur de « Nouvel environnement » peut être trop haut quand une variable copiée par « copier depuis » a la même clé qu'une globale ; l'avertissement penche vers la prudence.
- Report accepté : 8 fichiers de tests du panneau gardent des délais fixes (assertions d'absence) ; à passer sur des horloges simulées.
- `hooks.lock.json` : `security-kit verify` reste ❌ tant qu'il n'est pas régénéré, ce qui demande l'accord de l'utilisateur (déjà connu). **Résolu le 2026-12-11 : hook de Kosmos 3.2.2 et verrou régénéré, 0 ❌ (voir decisions.md).**

## 2027-01-01 — Suivis de v0.2 T3 Q01, non bloquants
- M1 : les 8 tags exacts de `deploy/databases/*.digest` ont été reconstruits par Docker Hub depuis le 2026-12-15 (digests épinglés toujours valides). Rafraîchir les digests juste avant la release (tâche 18).
- M2 : le test `url_encodes_user_and_password` ne vérifie que le mot de passe.
- M3 : le préfixe `ciphera` refuse aussi `cipherapp` (cohérent avec `validate::project_name`).

## 2027-01-01 — Revue de v0.2 T3 Q03 : points à traiter par les tâches suivantes
- I2 (T4/T7) : l'agent ignore sans réponse un ordre de base hors limites (`agent/src/transport.rs`) ; à faire passer comme `ServerOp` avec un refus à message fixe, sinon `op_pending` ou `creating` sans fin.
- I3 (T9/T12) : au plus 8 liens par environnement (409 au neuvième), `database_networks` sans doublon, `validate()` avant envoi.
- I4 (T4/T7/T9) : le plan de contrôle ferme le lien sur un rapport hors limites ; l'agent doit borner ses rapports, avec un test que tout rapport émis passe `validate()`.
- M3 (T9) : rang des réplicas non borné dans les rapports.

## 2027-01-01 — Suivis de v0.2 T3 Q02, et test e2e intermittent
- M1 : `tests/migration_0054.rs` (rotation sans mot de passe) échoue sur l'index d'unicité et non sur la contrainte visée ; la contrainte « réplication seulement pour PostgreSQL » n'est testée qu'indirectement.
- M2 : `unique_name` : le cas de coupe sur un `-` et le suffixe aléatoire après 99 ne sont pas testés.
- M4 : `MIN_AGENT_PROTO` (domaine des bases) n'est relié à aucune valeur de `proto` : un test d'égalité à la tâche 9.
- À la charge des tâches 9, 10 et 15 : `create`, `lock` et `set_storage` dans une transaction ; réessayer `unique_name` sur `NameTaken` ; traduire `DbError::Db`/`Server` en erreurs d'API fixes.
- e2e-golden-path intermittent : `golden-path/setup.sh:186` échoue parfois sur « une autre écoute occupe le port 443 » (127.0.0.2:443 déjà en écoute avant le GitHub simulé) ; vu 2 fois (PR #38, PR #40), passe au relancement. Contourné le 2027-01-01 (PR #44) : le GitHub simulé prend la première adresse 127.0.0.N:443 libre et affiche les écoutes avec leur processus ; seule une écoute sur toutes les adresses reste refusée. Cause exacte sur la machine de CI inconnue.

## 2027-01-01 — Suivis de v0.2 T3 Q04, non bloquants
- M2 (T9) : `remove` efface l'entrée locale de la base pendant qu'il tient son verrou ; un `ensure` tardif pourrait recréer la base.
- M4 (T5) : commentaire trompeur sur `copy_uidgid` (le propriétaire vient des en-têtes du tar).
- M5 (T7) : un exec dont le délai expire continue de tourner dans le conteneur.
- M6 : le faux Docker n'imite pas le refus de supprimer un réseau encore utilisé. M7 : bruit dans les journaux PostgreSQL à chaque sonde de disponibilité.

## 2027-01-01 — Suivis de v0.2 T3 Q09
- N1 : la vérification de la marque « retirée » faite après l'attente du verrou (`agent/src/database/runner.rs`) n'est pas prouvée par un test (il faudrait un `ensure` réellement bloqué sur le verrou).
- N2 (T7) : un `DatabaseOp` rejoué doit passer par le même verrou par base que `ensure`, dans l'ordre d'arrivée.
- Ordre des verrous à garder (T12, T13) : base d'abord, puis environnement.
- Supprimer l'organisation supprime aussi les bases d'un projet resté faute d'agent joignable ; une réécriture de variable en erreur permanente ferait boucler la rotation.

## 2027-01-01 — Suivis de v0.2 T3 Q05, non bloquants
- M6 : MariaDB en `mysql_native_password` (empreinte sans sel, rejouable avec un échange capturé) ; à réévaluer avec `parsec` quand la 11.8 LTS sera épinglée.
- M4 : `/data/configdb` de MongoDB partage le volume des données.
- M8 (T18) : aucun test IT des droits limités du compte application ; `-@dangerous` retire aussi `INFO` chez Redis (gênant pour certains clients, BullMQ par exemple), à documenter.
- T18 : PostgreSQL (Q04) garde `DAC_OVERRIDE` et `FOWNER`, et sa garde « prête » n'exige pas une initialisation complète (même limite que M3 de Q05).

## 2027-01-01 — Suivis de v0.2 T3 Q06, non bloquants
- M6 (T18) : `links` et `extra_hosts` restent permis dans Compose (effet local au conteneur) : à écrire dans `docs/operations/compose.md`, avec le refus du point dans un nom de service (au build, et au déploiement seulement avec une base).
- Le détachement par `reenforce` après une restauration est asynchrone (fenêtre très courte) ; le câblage de `main.rs` n'a pas de test ; le 404 ignoré dans `recreate` n'est prouvé que par le faux Docker.

## 2027-01-01 — Suivis de v0.2 T3 Q10
- I1 (à corriger en Q11) : l'audit de `restart` et `update_image` est écrit après la transaction du geste (`http/databases.rs`) ; un échec d'audit donne un 500 alors que le geste est fait, et deux `update_image` simultanés écrivent deux audits. Écrire l'audit dans la transaction du domaine, comme `ops::delete`.
- M1 : 500 si l'envoi à l'agent échoue après le commit (`ops.rs`). M3 : `422 unknown_version` non documenté sur `POST /api/databases/{id}/update`. M4 : aucun test qu'un champ inconnu est refusé (Q12 en dépend pour `link`), et la réponse 401 d'une suppression refusée n'est pas couverte par `views_never_contain_a_password`.

## 2027-01-01 — Suivis de v0.2 T3 Q11, non bloquants
- M1 (à corriger en Q12) : l'audit `database.credentials.reveal` est commité et le code step-up consommé avant le descellement (`http/databases.rs`) ; si le descellement échoue, 500 mais audit « révélé ». Desceller avant le commit.
- M2 : l'audit `database.credentials.failure` (comme `database.delete.failure`) ne nomme pas la base visée (`auth/step_up.rs`) ; à voir en T18.
- M3 (pour Q16) : pendant une rotation en attente, la révélation rend l'ancien mot de passe sans le dire ; griser « Afficher » ou ajouter `rotation_pending`.
- M4 : une opération close par `send_op` pour `INVALID_OP` n'a pas d'audit `database.rotate.result` (`ops.rs`, venu de Q09).
- M5 : OpenAPI sans `maximum = 3` sur `ReplicasBody.count` ni bornes sur `ReplicaCredentials.index` ; `RevealBody.password` optionnel côté TS (voulu).
- Connu : le JSON de la réponse des identifiants n'est pas effacé de la mémoire (Bytes d'axum) ; le chemin « envoi en échec après commit » n'a pas de test.

## 2027-01-01 — Suivis de v0.2 T3 Q07
- À FAIRE avant la fin de la tranche (T18) : côté plan de contrôle, renvoi à délai croissant 1/2/5/10/30 min, clôture en échec après 24 h et bouton « Relancer » ; sans cela une rotation sans accusé bloque D15 jusqu'à une reconnexion de l'agent.
- N1 (`agent/runner.rs`) : si la lecture de `database_op_done` échoue, l'opération est traitée comme jamais tentée ; rendre une issue inconnue.
- N2 + M1 (Redis) : courte fenêtre avant `ACL LOAD` ; un `EnsureDatabase` portant encore l'ancien mot de passe redépose l'ancien fichier et lève `secrets_stale`.
- M6 : pas de test que le journal du moteur ne contient pas le mot de passe après une rotation en échec (protection `log_min_error_statement` en place).
- N3 : un état local v10 issu du premier tour de la branche ne serait pas réparé (jamais publié).

## 2027-01-01 — Suivis de v0.2 T3 Q14, et tests en parallèle
- `DATABASE_URL=mariadb://…` qui rejoint un groupe `MYSQL_*` reste MySQL (`database_detect.rs`) ; le schéma certain devrait le faire passer à MariaDB.
- Une image d'outil classée Database (`mongo-express`, `postgres-exporter`) supprime la base attendue (comme sur main).
- Tests de base en parallèle complet sur le PostgreSQL local : échecs de connexion au pool ou d'INSERT quand `max_connections` (100) sature, surtout si plusieurs agents testent en même temps ; lancer avec `--test-threads=4` (ou 2). Pas d'effet en CI.

## 2027-01-01 — Suivis de v0.2 T3 Q12
- M1 (à corriger en Q13) : `delete_project` (`http/projects.rs`) ne verrouille que le projet ; un lien concurrent peut être effacé par la cascade sans `push_unlinked`. Verrouiller `environments … FOR UPDATE` avant `linked_to`.
- M2 (à corriger en Q13) : le masquage des journaux ne couvre que l'URL entière (`variables.rs` `project_secret_values`) ; ajouter le mot de passe application seul de chaque base liée.
- M3 (à corriger en Q13) : `rewrite_variable` (`link.rs`) ne signale pas un upsert sans effet ; vérifier `rows_affected() == 1`, sinon `tracing::error!` sans valeur.
- Observation (T18) : un développeur peut lier une base non liée à son environnement et obtenir l'URL sans step-up (contournement de D13, cohérent avec les rôles globaux) ; à documenter.

## 2027-01-01 — Suivis de v0.2 T3 Q08 (pour T18)
- M4 : la règle `samenet` laisse les applications liées tenter une connexion de réplication (seul le mot de passe les arrête) ; restreindre aux réplicas ou réseau de réplication dédié.
- M8 : `pg_hba.conf` réécrit en place par `COPY` (pas de renommage possible en PG17 sans adminpack) ; écrire via un exec shell (temporaire puis `mv`).
- Reconstruction d'un réplica : l'ensemble `synced` vit en mémoire ; après un redémarrage de l'agent, un réplica cassé s'affiche `Creating`. Le volume d'un réplica n'est pas mesuré.

## 2027-01-01 — Suivis de v0.2 T3 Q16
- Pour Q17 : `managed_by` dans la liste des variables, avertissement `managed_by_database` à l'import `.env`, `not_copied_managed` à la création d'un environnement, lecteur en 403 sur les variables ; pas encore d'ancre par base (`/databases?open=<id>` à ajouter si besoin).
- Contraste : ponctuation et drapeaux CLI (`#6b6b73` sur `#08080a`, ~3,8:1) et `db-reasons` en `--text-faint` sous AA pour 11–12,5 px (repris de la maquette).

## 2027-01-01 — Suivis de v0.2 T3 Q13 (pour T18)
- M1 : la borne de 10 min part de la création de la base, pas du retour en `creating` (recréation par l'agent) ; ajouter `creating_since`.
- M2 : la borne peut être dépassée d'environ 30 s ; planifier la reprise à `min(now + 30, since + 600)`.
- M3 : `databases.created_at` vient de `now()` PostgreSQL, les déploiements de l'horloge de l'app (fragile en test).
- M4 : le message de l'agent passe tel quel (masqué, borné) dans l'erreur du déploiement ; le comparer aux constantes connues.
- M5 : `fail_outdated` ne prévient pas les déploiements en attente (ils échouent 30 s plus tard avec `AGENT_OUTDATED_FOR_DATABASES`).
- Pas de test de M3 de Q12 (journal `tracing`).

## 2027-01-01 — Suivis de v0.2 T3 Q15
- M2 : un nom pris au 3e essai rend `409 name_taken` (« Ce nom de base… ») sur `POST /api/projects`, confondu avec le nom du projet ; code distinct à prévoir.
- M4 : doc de `Project` (`api-types/src/projects.rs`) encore « Reponse de GET|POST|PATCH ».
- M5 : pas de test d'annulation après une première base créée (plafond dépassé au lien de la 2e base) ; `first_deploy_…` ne vérifie pas l'envoi d'`EnsureDatabase`.
- M1 : `databases_forbidden` inatteignable et non testé (le test ops ne vérifie que 403).

## 2027-01-01 — Suivis de v0.2 T3 Q18a
- Q08 M8 : réécriture de `pg_hba.conf` non atomique (toujours ouvert).
- Q13 M3 : comparaisons d'horloges entre nœud et plan de contrôle (toujours ouvert).
- M5 : à la mise à jour, tout ordre de plus de 24 h est clos dès le premier balayage (à documenter).
- Texte `op_abandoned` du panneau « Relancez-la » trompeur (corrigé dans Q18b) ; `retry_op` tient le verrou de la base pendant l'envoi local (sans attente).

## 2027-01-01 — Revue de sécurité finale de v0.2 T3 (Q18c), suivis
- S3 : supprimer un projet avec « supprimer les volumes » laisse vivre sa base créée automatiquement (fenêtre muette, `DeleteProjectModal.tsx`).
- S4 : `replace: true` supprime définitivement la variable d'origine, non restaurée au délien (`link.rs`) ; le panneau ne le dit pas.
- S5 : aucune limite de nombre de bases ni de rythme de création (`POST /api/databases`).
- S6 : le compte application PostgreSQL peut se connecter à `postgres` et `template1` (piste : `host sameuser all all scram-sha-256` dans `pg_hba`).
- S7 : l'URL copiée reste dans le presse-papiers sans limite.
- S8 : une session volée peut délier ou enchaîner les rotations sans step-up (disponibilité, choix D7).

## 2027-01-02 — Suivis de la relecture de Q18c
- M1 : `POST /api/projects` accepte encore `build_arg_confirmations` sur la variable d'une base créée automatiquement (`http/projects.rs` `write_confirmations`) : aucune fuite (`resolve_build_vars` retient la valeur), mais audit d'une confirmation sans effet ; refuser comme `auto_plan`.
- M2 : une confirmation antérieure au lien reste listée ; au build l'agent demande de « cocher Figer… », ce qui donne ensuite 409 (boucle). Supprimer ou marquer la confirmation au lien.
- N2 : des bases déjà nommées `x-rN` (avant la règle S2) ne sont ni détectées ni signalées.

## 2027-01-02 — Suivis de v0.2 T4 B03 (protocole v9)
- M2 : B08, B11 et B12 bornent `source_name` à 128 octets (`proto::MAX_SOURCE_NAME`) côté plan de contrôle.
- N3 : aucune release entre B03 et B05 (un agent v9 sans flux de sauvegarde serait publié).
- N2 : en B16, documenter que les agents v8 gardent tout sauf les sauvegardes, et corriger `docs/security/threat-model.md:65`.
- N6 : les copies de transit de l'URL présignée ne sont pas effacées de la mémoire : à noter au modèle de menaces (B16).
- N7 : ne jamais formater une erreur `age` avec son entrée.
- N8 : B08 applique `backup_messages::known_or_unknown` à tout texte reçu et ignore les rapports v9 d'un mauvais serveur, d'un `run_id` inconnu ou d'un agent ayant négocié moins que 9.
- B05 : un ordre hors limites doit avoir son message dans `proto::backup_messages` (sinon « Cause inconnue. »).

## 2027-01-02 — Suivis de v0.2 T4 B05 (flux chiffré de l'agent)
- I1 (B08, ferme) : à la reconnexion d'un agent, le plan de contrôle envoie `CancelRun` pour le travail ouvert de ce serveur, et ne lève ni le gel ni la file avant d'avoir reçu son `BackupFinished`/`RestoreFinished`, ou d'avoir vu l'agent redémarrer (nouveau `Hello` après un arrêt). Côté agent (B05), la fin de session annule déjà le travail (`Backups::cancel_current`) ; le rapport `CANCELLED` part à la session suivante.
- N1 (B16) : `PART_TIMEOUT` de 120 s par partie de 32 Mio impose environ 270 Kio/s au minimum vers le stockage ; à documenter.
- N3 (B16, modèle de menaces) : un fournisseur qui ignore `If-Match` peut servir un objet remplacé en passe 2 ; l'empreinte le détecte, mais seulement en cours d'application : résultat `Partial`.
- N4 (B06/B07) : la taille décompressée n'est pas bornée ; une restauration peut remplir le disque cible. B06/B07 vérifient la place libre ou bornent ce qu'ils écrivent.

## 2027-01-02 — Suivis de v0.2 T4 B04 (client S3 du plan de contrôle)
- B08/B11 : `CIPHERA_BACKUP_ALLOW_PRIVATE_ENDPOINTS` n'est pas encore lu par la configuration ; `S3::new(allow_private, dns)` attend ce réglage.
- `NoSuchBucket` n'est testé que par le faux S3 : un essai réel demande une identité SeaweedFS sans `Admin` (l'`Admin` crée le bucket à la volée sur un `PUT`).
- B08 (quota) : les URL de partie sont signées en `UNSIGNED-PAYLOAD` ; un nœud peut envoyer jusqu'à 5 Gio par partie. La taille réelle (`head` après `complete_multipart`) doit être comptée dans le quota.
- B13 : la suppression d'une organisation itère sur ses serveurs (`delete_server` pour chacun, par lots bornés) ; il n'y a plus de suppression par préfixe libre.
