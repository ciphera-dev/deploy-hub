#!/usr/bin/env bash
# Test de bout en bout de `install.sh --join` (serveur distant) :
#   - plan de controle installe par install.sh dans un conteneur Podman avec
#     systemd (Debian ; PostgreSQL de la distribution comme fixture, comme
#     install/tests/run.sh), lien des agents ouvert (CIPHERA_AGENT_LINK_BIND)
#     et IP publique = celle du conteneur ;
#   - jeton cree par `ciphera admin create-join-token --name noeud-1` (root ;
#     refuse a un autre compte ; seule la chaine cj1_... sur la sortie
#     standard ; audit server.join_token.create.cli) ;
#   - serveur distant = la machine elle-meme (runner CI jetable avec systemd
#     et Docker : l'agent d'un noeud ne demarre qu'avec Docker), installe par
#     `install.sh --join <chaine>` : binaires et unites du noeud seulement (ni
#     ciphera.service, ni ciphera-certsign.*, ni compte ciphera ou
#     ciphera-postgres, ni /etc/ciphera), identite au compte ciphera-agent,
#     marqueur root du noeud, chaine absente de la sortie, des journaux et du
#     disque ; `ciphera admin list-servers` montre ensuite le noeud vu sur le
#     lien (informations du noeud recues) ;
#   - assistant root du noeud (vrai binaire, dans le bac a sable de
#     ciphera-nodeop.service) : SetSshKeys sans cle fait, AgentUpdate vers la
#     version installee transmis a ciphera-updater.service (demande deposee
#     dans /var/lib/ciphera-updater, lue puis refusee par l'updater) ;
#   - cas d'erreur : chaine malformee (refus avant tout telechargement, rien
#     d'installe), chaine bien formee mais illisible (refus de
#     `ciphera-agent join`, aucune unite ni version), --join sur le plan de
#     controle deja installe, jeton rejoue apres uninstall.sh --purge (refus du
#     panneau, rien d'installe) ; uninstall.sh --purge du noeud.
#
#   sudo CIPHERA_DESTRUCTIVE_HOST_TEST=1 install/tests/join.sh
#
# ATTENTION : installe puis purge Ciphera sur la machine (job CI
# install-docker, apres run-docker-host.sh). Exige : root, systemd, Docker,
# podman, minisign, openssl, python3, curl, tar, sha256sum.
# CIPHERA_TEST_BIN_DIR : binaires musl (defaut target/<cible musl>/release).

# Les commandes entre apostrophes sont evaluees dans le conteneur ou par sh -c.
# shellcheck disable=SC2016
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
installer="$root/install/install.sh"

die() {
	printf 'join.sh : %s\n' "$*" >&2
	exit 1
}

[ "${CIPHERA_DESTRUCTIVE_HOST_TEST:-}" = 1 ] ||
	die "modifie la machine : relancer avec CIPHERA_DESTRUCTIVE_HOST_TEST=1 (machine jetable seulement)"
[ "$(id -u)" -eq 0 ] || die "droits root requis"
for t in docker podman systemctl minisign openssl python3 curl tar sha256sum; do
	command -v "$t" >/dev/null || die "outil requis absent : $t"
done
docker info >/dev/null 2>&1 || die "Docker injoignable"
for p in /etc/ciphera /etc/ciphera-agent /usr/local/share/ciphera /etc/ciphera-updater; do
	[ ! -e "$p" ] || die "$p existe deja : machine non vierge"
done

case "$(uname -m)" in
x86_64 | amd64) target=x86_64-unknown-linux-musl ;;
aarch64 | arm64) target=aarch64-unknown-linux-musl ;;
*) die "architecture non geree : $(uname -m)" ;;
esac
bin_dir=${CIPHERA_TEST_BIN_DIR:-$root/target/$target/release}
for b in ciphera ciphera-agent ciphera-proxy ciphera-cli; do
	[ -f "$bin_dir/$b" ] || die "binaire absent : $bin_dir/$b"
done
version=$(sed -n "s/^DEFAULT_VERSION='\(v[0-9.]*\)'\$/\1/p" "$installer")
[ -n "$version" ] || die "DEFAULT_VERSION introuvable dans install.sh"

work=$(mktemp -d)
server_pid=
cp=
cleanup() {
	if [ -n "$server_pid" ]; then
		kill "$server_pid" 2>/dev/null || true
	fi
	if [ -n "$cp" ]; then
		podman rm -f "$cp" >/dev/null 2>&1 || true
	fi
	rm -rf "$work"
}
trap cleanup EXIT

# --- release de test signee par une cle jetable --------------------------------
port=9443
archive="ciphera-$version-$target.tar.gz"
release="$work/srv/good/releases/$version"
mkdir -p "$work/keys" "$release"
minisign -G -W -p "$work/keys/test.pub" -s "$work/keys/test.key" >/dev/null
pubkey=$(sed -n 2p "$work/keys/test.pub")
sh "$root/install/package.sh" "$version" "$target" "$bin_dir" "$release"
(cd "$release" && sha256sum "$archive" >SHA256SUMS)
minisign -S -s "$work/keys/test.key" -m "$release/SHA256SUMS" >/dev/null
rm -f "$work/keys/test.key"

# Outils tiers pour le conteneur (qui ne joint pas GitHub) : telecharges ici,
# SHA-256 epingles d'install.sh verifies, servis sous srv/tools (meme
# arborescence que github.com), comme install/tests/run.sh.
pin() { sed -n "s/^$1='\(.*\)'\$/\1/p" "$installer"; }
case "$target" in
x86_64-*) rp_arch=x86_64 bk_arch=amd64 mise_arch=x64 sum_arch=AMD64 ;;
*) rp_arch=arm64 bk_arch=arm64 mise_arch=arm64 sum_arch=ARM64 ;;
esac
rp_version=$(pin RAILPACK_VERSION)
bk_version=$(pin BUILDKIT_VERSION)
mise_version=$(pin MISE_VERSION)
for entry in \
	"railwayapp/railpack/releases/download/$rp_version/railpack-$rp_version-$rp_arch-unknown-linux-musl.tar.gz $(pin "RAILPACK_SHA256_$sum_arch")" \
	"moby/buildkit/releases/download/$bk_version/buildkit-$bk_version.linux-$bk_arch.tar.gz $(pin "BUILDKIT_SHA256_$sum_arch")" \
	"jdx/mise/releases/download/v$mise_version/mise-v$mise_version-linux-$mise_arch-musl.tar.gz $(pin "MISE_SHA256_$sum_arch")"; do
	path=${entry% *}
	sum=${entry##* }
	dest="$work/srv/tools/$path"
	mkdir -p "$(dirname "$dest")"
	curl --proto '=https' --tlsv1.2 -fsSL --retry 5 --retry-delay 5 --retry-all-errors -o "$dest" "https://github.com/$path" ||
		die "telechargement impossible : https://github.com/$path"
	printf '%s  %s\n' "$sum" "$dest" | sha256sum -c --status - || die "SHA-256 de $path incorrect"
done
cp "$installer" "$root/install/uninstall.sh" "$here/serve-release.sh" "$work/"

# Serveur de la release pour la machine (le conteneur a le sien, sur sa
# propre boucle locale).
sh "$here/serve-release.sh" "$work/srv" "$port" "$work/tls" &
server_pid=$!
for _ in $(seq 1 30); do
	[ -e "$work/tls/ready" ] && break
	sleep 1
done
[ -e "$work/tls/ready" ] || die "serveur de release non demarre"

failures=0
check() { # description, commande...
	local what=$1
	shift
	if "$@"; then
		printf '  ok   %s\n' "$what"
	else
		printf '  FAIL %s\n' "$what"
		failures=$((failures + 1))
	fi
}

# wait_for <secondes> <commande sh>
wait_for() {
	local i
	for i in $(seq 1 "$1"); do
		if sh -c "$2" >/dev/null 2>&1; then
			return 0
		fi
		[ "$i" -lt "$1" ] && sleep 2
	done
	return 1
}

in_cp() { podman exec "$cp" sh -c "$1"; }

# install.sh sur la machine (serveur distant) : <journal> <options...>
host_install() {
	local out=$1
	shift
	env CIPHERA_INSTALL_TEST=1 \
		"CIPHERA_RELEASE_BASE_URL=https://localhost:$port/good" \
		"CIPHERA_TEST_MINISIGN_PUBKEY=$pubkey" \
		"CURL_CA_BUNDLE=$work/tls/server.crt" \
		sh "$installer" --non-interactive "$@" >"$out" 2>&1
}

# install.sh dans le conteneur, lu sur l'entree standard comme `curl | sh` :
# <journal> <options...>
cp_install() {
	local out=$1
	shift
	podman exec -e CIPHERA_INSTALL_TEST=1 \
		-e "CIPHERA_RELEASE_BASE_URL=https://localhost:$port/good" \
		-e "CIPHERA_TOOLS_BASE_URL=https://localhost:$port/tools" \
		-e "CIPHERA_TEST_MINISIGN_PUBKEY=$pubkey" \
		-e CURL_CA_BUNDLE=/run/ciphera-test-tls/server.crt \
		"$cp" sh -c 'exec sh -s -- --non-interactive "$@" </test/install.sh' sh "$@" >"$out" 2>&1
}

host_nothing_installed() {
	test ! -e /usr/local/bin/ciphera-agent && test ! -e /usr/local/share/ciphera &&
		test ! -e /etc/ciphera-agent && test ! -e /etc/ciphera-updater &&
		! id -u ciphera-agent >/dev/null 2>&1
}

# Aucune unite ni version installee, aucun marqueur de noeud, aucun dossier
# de chaine laisse (/run, ou dossier temporaire sans /run).
host_not_installed_after_join_failure() {
	test ! -e /usr/local/share/ciphera/VERSION && test ! -e /etc/systemd/system/ciphera-agent.service &&
		test ! -e /etc/ciphera-updater/role && test ! -e /etc/ciphera-agent/agent.crt &&
		[ -z "$(find /run -maxdepth 1 -name 'ciphera-join.*' 2>/dev/null)" ] &&
		[ -z "$(find /tmp /var/tmp -path '*/tmp.*/join' 2>/dev/null)" ]
}

# Echec venu de `ciphera-agent join` (join_node), avec la cause exacte
# donnee par l'agent : <journal> <message de l'agent>
join_failed_with() {
	grep -qF 'enrolement impossible (ciphera-agent join, code ' "$1" &&
		grep -qF "ciphera-agent join : $2" "$1"
}

# Aucune trace de <chaine> : sortie d'install.sh, journaux, disque (hors
# dossier de travail de ce test, qui la garde dans join.txt).
no_trace_of() { # <chaine> <journal d'install.sh>
	! grep -qF -e "$1" "$2" &&
		! grep -rqsF --exclude-dir="${work##*/}" -e "$1" /tmp /var/tmp /etc /var/log /var/lib/ciphera-agent /root &&
		! journalctl --no-pager -b | grep -qF -e "$1"
}

diagnose() {
	journalctl -u ciphera-agent -u ciphera-proxy --no-pager -n 60 || true
	in_cp 'journalctl -u ciphera -u ciphera-certsign --no-pager -n 60' || true
}

# --- plan de controle dans un conteneur ------------------------------------------
printf '== plan de controle (conteneur)\n'
image=ciphera-install-test-debian
podman build -q -t "$image" -f "$here/Containerfile.debian" "$here" >/dev/null
cp=$(podman run -d --systemd=always --name "ciphera-join-test-$$" -v "$work:/test:ro,Z" "$image")
for _ in $(seq 1 60); do
	case "$(in_cp 'systemctl is-system-running 2>/dev/null' || true)" in running | degraded) break ;; esac
	sleep 1
done
podman exec -d "$cp" sh /test/serve-release.sh /test/srv "$port" /run/ciphera-test-tls >/dev/null
for _ in $(seq 1 30); do
	in_cp 'test -s /run/ciphera-test-tls/ready' && break
	sleep 1
done
# Champ historique vide avec netavark sur un reseau nomme : repli sur
# l'adresse du premier reseau du conteneur.
cp_ip=$(podman inspect -f '{{.NetworkSettings.IPAddress}}' "$cp")
if [ -z "$cp_ip" ]; then
	cp_ip=$(podman inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}' "$cp" | awk '{ print $1 }')
fi
[ -n "$cp_ip" ] || die "adresse IP du conteneur introuvable"

out="$work/cp.log"
if cp_install "$out" --public-ip "$cp_ip"; then
	check "plan de controle installe" true
else
	check "plan de controle installe" false
	cat "$out"
fi
# Base de la fixture (mot de passe de `ciphera init`, socket de la
# distribution), lien des agents ouvert, IP annoncee aux noeuds.
in_cp 'pw=$(cat /etc/ciphera/db_password) && printf "%s\n" "CREATE ROLE ciphera LOGIN PASSWORD :'"'"'pw'"'"';" "CREATE DATABASE ciphera OWNER ciphera;" | runuser -u postgres -- psql -q -v ON_ERROR_STOP=1 -v pw="$pw" >/dev/null'
in_cp 'hba=$(runuser -u postgres -- psql -tAc "SHOW hba_file") && sed -i "1i local ciphera ciphera scram-sha-256" "$hba" && runuser -u postgres -- psql -qtAc "SELECT pg_reload_conf()" >/dev/null'
in_cp "umask 077 && printf '%s\n' CIPHERA_DB_SOCKET_DIR=/var/run/postgresql CIPHERA_AGENT_LINK_BIND=0.0.0.0 CIPHERA_PUBLIC_IP=$cp_ip >/etc/ciphera/ciphera.env && systemctl restart ciphera"
if wait_for 90 "podman exec $cp curl -fsk https://127.0.0.1:8443/api/health"; then
	check "panneau joignable" true
else
	check "panneau joignable" false
	diagnose
fi

out="$work/cp-join.log"
if cp_install "$out" --join cj1_AAAAAAAAAAAAAAAAAAAAAAAA; then
	check "--join refuse sur le plan de controle installe" false
else
	check "--join refuse sur le plan de controle installe" grep -q 'deja installe sur cette machine' "$out"
fi
check "plan de controle intact apres le refus" in_cp 'test "$(systemctl is-active ciphera)" = active && test ! -e /etc/ciphera-updater/role'

# --- jeton par ciphera admin --------------------------------------------------------
printf '== jeton de jonction\n'
check "create-join-token refuse hors root" \
	in_cp 'out=$(runuser -u nobody -- /usr/local/bin/ciphera admin create-join-token --name noeud-x 2>&1); rc=$?; test "$rc" -ne 0 && printf "%s\n" "$out" | grep -q "se lance en root"'
join=$(in_cp '/usr/local/bin/ciphera admin create-join-token --name noeud-1 2>/dev/null') || join=
check "create-join-token : une seule ligne cj1_..." \
	sh -c '[ "$(printf "%s\n" "$1" | wc -l)" -eq 1 ] && printf "%s\n" "$1" | grep -qxE "cj1_[A-Za-z0-9_-]+"' sh "$join"
check "create-join-token : audite server.join_token.create.cli" \
	in_cp 'test "$(runuser -u postgres -- psql -tAq ciphera -c "SELECT count(*) FROM audit_events WHERE action = '"'"'server.join_token.create.cli'"'"' AND actor_id IS NULL")" = 1'
# Jeton passe au conteneur par un fichier (/test, lecture seule), jamais en
# argument : la recherche de traces plus bas porterait aussi sur ces arguments.
printf '%s\n' "$join" "${join#cj1_}" >"$work/join.txt"
chmod 0644 "$work/join.txt"
check "create-join-token : chaine et jeton absents de l'audit" \
	in_cp '! runuser -u postgres -- psql -tAq ciphera -c "SELECT detail::text FROM audit_events" | grep -qF -f /test/join.txt'

# --- cas d'erreur sur la machine ------------------------------------------------------
printf '== chaines refusees\n'
for bad in 'cj1_%%%' 'cj2_AAAA' 'cj1_' "cj1_$(printf 'A%.0s' $(seq 1 600))"; do
	out="$work/bad.log"
	if host_install "$out" --join "$bad"; then
		check "chaine malformee refusee (${bad:0:12})" false
	else
		check "chaine malformee refusee (${bad:0:12})" grep -q 'chaine de jonction invalide' "$out"
	fi
	check "rien d'installe (${bad:0:12})" host_nothing_installed
done
out="$work/bad-content.log"
if host_install "$out" --join cj1_AAAAAAAAAAAAAAAAAAAAAAAA; then
	check "chaine illisible refusee par ciphera-agent join" false
else
	check "chaine illisible refusee par ciphera-agent join" \
		join_failed_with "$out" 'chaîne de jonction invalide (copier la commande complète'
fi
check "chaine illisible : ni unite, ni version, ni fichier de chaine" host_not_installed_after_join_failure
sh "$root/install/uninstall.sh" --purge >/dev/null 2>&1 || true

# --- serveur distant ---------------------------------------------------------------------
printf '== serveur distant (--join)\n'
out="$work/node.log"
if host_install "$out" --join "$join"; then
	check "install.sh --join : succes" true
else
	check "install.sh --join : succes" false
	cat "$out"
	diagnose
fi
check "binaires du noeud seulement" \
	sh -c 'test -x /usr/local/bin/ciphera-agent && test -x /usr/local/bin/ciphera-proxy && test -x /usr/local/bin/ciphera-cli && test ! -e /usr/local/bin/ciphera'
check "ni ciphera.service ni signataire" \
	sh -c 'test ! -e /etc/systemd/system/ciphera.service && test ! -e /etc/systemd/system/ciphera-certsign.service && test ! -e /etc/systemd/system/ciphera-certsign.path && ! grep -qx "ciphera.service" /usr/local/share/ciphera/units.list'
check "ni compte ciphera ni ciphera-postgres, ni /etc/ciphera" \
	sh -c '! id -u ciphera >/dev/null 2>&1 && ! id -u ciphera-postgres >/dev/null 2>&1 && test ! -e /etc/ciphera'
check "identite au compte ciphera-agent (cle 0600)" \
	sh -c 'for f in /etc/ciphera-agent /etc/ciphera-agent/agent.key /etc/ciphera-agent/agent.crt /etc/ciphera-agent/ca.crt /etc/ciphera-agent/agent.env; do test "$(stat -c %U "$f")" = ciphera-agent || exit 1; done; test "$(stat -c %a /etc/ciphera-agent/agent.key)" = 600 && test ! -e /etc/ciphera-agent/.join-token.sha256'
check "agent.env en role noeud" grep -qx CIPHERA_AGENT_ROLE=node /etc/ciphera-agent/agent.env
check "marqueur root du noeud" \
	sh -c 'test "$(stat -c %a:%U:%G /etc/ciphera-updater/role)" = 644:root:root && test "$(cat /etc/ciphera-updater/role)" = node'
check "dossiers des sockets du noeud (sans PostgreSQL)" \
	sh -c 'test "$(stat -c %a:%U:%G /run/ciphera)" = 751:root:root && test ! -e /run/ciphera/postgres'
check "chaine absente de la sortie, des journaux et du disque" no_trace_of "$join" "$out"
check "jeton absent de la sortie, des journaux et du disque" no_trace_of "${join#cj1_}" "$out"
check "proxy actif" sh -c 'test "$(systemctl is-active ciphera-proxy)" = active'
check "agent actif" wait_for 60 'test "$(systemctl is-active ciphera-agent)" = active'
check "ciphera-updater.path non active sur un noeud" sh -c '! systemctl is-enabled ciphera-updater.path >/dev/null 2>&1'
check "assistant root du noeud surveille ses demandes" sh -c 'test "$(systemctl is-active ciphera-nodeop.path)" = active'
check "/root/.ssh en 0700 root" sh -c 'test "$(stat -c %a:%U /root/.ssh)" = 700:root'
check "dossier d'etat de l'updater en 0700 root" \
	sh -c 'test "$(stat -c %a:%U:%G /var/lib/ciphera-updater)" = 700:root:root'

# Vrai binaire de l'assistant root dans son bac a sable (ProtectSystem=strict,
# ReadWritePaths, CapabilityBoundingSet) : demandes deposees comme l'agent
# (compte ciphera-agent, renommage atomique, 0600), agent arrete pour qu'il
# ne consomme pas les resultats.
printf '== assistant root du noeud (vrai binaire, bac a sable de l unite)\n'
systemctl stop ciphera-agent.service
nodeop_requests=/var/lib/ciphera-agent/node-ops
nodeop_results=/var/lib/ciphera-agent/node-op-results
runuser -u ciphera-agent -- sh -c "umask 077 && mkdir -p $nodeop_requests"
# node_op <op en JSON> : depose la demande, attend son resultat, l'affiche.
node_op() {
	local id
	id=$(cat /proc/sys/kernel/random/uuid)
	runuser -u ciphera-agent -- sh -c 'umask 077 && printf "%s" "$2" >"$1/.$3.tmp" && mv "$1/.$3.tmp" "$1/$3.json"' \
		sh "$nodeop_requests" "{\"op_id\":\"$id\",\"op\":$1}" "$id"
	if wait_for 90 "test -s $nodeop_results/$id.json && test \"\$(systemctl show -p ActiveState --value ciphera-nodeop.service)\" != activating"; then
		cat "$nodeop_results/$id.json"
	else
		printf 'aucun resultat\n'
		journalctl -u ciphera-nodeop -u ciphera-updater --no-pager -n 60 >&2 || true
	fi
}
result=$(node_op '{"SetSshKeys":{"keys":[]}}')
check "assistant : SetSshKeys (aucune cle) fait dans le bac a sable ($result)" \
	sh -c 'printf "%s" "$1" | grep -qF "\"outcome\":\"Done\""' sh "$result"
check "assistant : unite terminee avec succes" \
	sh -c 'test "$(systemctl show -p Result --value ciphera-nodeop.service)" = success'
# Mise a jour vers la version installee : l'assistant depose la demande dans
# /var/lib/ciphera-updater (ReadWritePaths) et lance ciphera-updater.service
# depuis son bac a sable ; l'updater la lit, la consomme et la refuse (pas
# plus recente) : echec de l'updater, jamais d'erreur d'ecriture.
result=$(node_op "{\"AgentUpdate\":{\"version\":\"$version\"}}")
check "assistant : AgentUpdate transmis a l'updater, refuse par lui ($result)" \
	sh -c 'printf "%s" "$1" | grep -qF "Mise à jour de l'"'"'agent en échec" &&
		! printf "%s" "$1" | grep -qF "non écrite"' sh "$result"
check "assistant : demande de l'updater consommee" test ! -e /var/lib/ciphera-updater/node-request
check "updater : demande du noeud lue puis refusee (journal)" \
	sh -c "journalctl -u ciphera-updater --no-pager -n 40 | grep -qF \"n'est pas superieure a la version installee\""
rm -f "$nodeop_results"/*.json
systemctl start ciphera-agent.service
# Autre version d'install.sh sur un noeud : montee de version renvoyee vers
# l'updater (role noeud), retour arriere refuse.
printf '%s\n' v0.0.1 >/usr/local/share/ciphera/VERSION
out="$work/node-other.log"
if host_install "$out"; then
	check "noeud en v0.0.1 : install.sh $version refuse" false
else
	check "noeud en v0.0.1 : install.sh $version renvoie vers l'updater du noeud" \
		grep -qF "pour passer a $version, lancer sudo ciphera-cli updater --version $version" "$out"
fi
printf '%s\n' v99.0.0 >/usr/local/share/ciphera/VERSION
if host_install "$out"; then
	check "noeud en v99.0.0 : install.sh $version refuse" false
else
	check "noeud en v99.0.0 : retour arriere refuse" \
		grep -qF "retour a $version refuse (non pris en charge sur un serveur distant)" "$out"
fi
printf '%s\n' "$version" >/usr/local/share/ciphera/VERSION
out="$work/node-updater.log"
if /usr/local/bin/ciphera-cli updater --version v0.0.1 --allow-downgrade --restore-db /dev/null >"$out" 2>&1; then
	check "updater : retour arriere refuse sur un noeud" false
else
	check "updater : retour arriere refuse sur un noeud" \
		grep -qF 'serveur distant : retour a une version anterieure non pris en charge' "$out"
fi
check "noeud intact apres les refus" \
	sh -c 'test ! -e /usr/local/bin/ciphera && test ! -e /etc/systemd/system/ciphera.service && test "$(systemctl is-active ciphera-proxy)" = active'
servers="$work/servers.txt"
if wait_for 90 "podman exec $cp /usr/local/bin/ciphera admin list-servers 2>/dev/null | awk -F '\t' '\$2 == \"noeud-1\" && \$4 == \"node\" && \$5 == \"vu\" && \$7 != \"-\" { ok = 1 } END { exit !ok }'"; then
	check "list-servers : noeud-1 vu sur le lien" true
else
	check "list-servers : noeud-1 vu sur le lien" false
	in_cp '/usr/local/bin/ciphera admin list-servers' || true
	diagnose
fi
in_cp '/usr/local/bin/ciphera admin list-servers' >"$servers" 2>&1 || true
check "list-servers : en-tete et serveur local" \
	awk -F '\t' 'NR == 1 && $1 == "ID" && $2 == "NOM" { head = 1 } $2 == "local" && $3 == "local" && $4 == "control" { local = 1 } END { exit !(head && local) }' "$servers"

# --- jeton rejoue -----------------------------------------------------------------------
printf '== jeton rejoue\n'
out="$work/uninstall.log"
check "uninstall.sh --purge du noeud" sh -c "sh '$root/install/uninstall.sh' --purge >'$out' 2>&1"
check "uninstall.sh rappelle la revocation" grep -q 'revoke-agent' "$out"
check "rien ne subsiste du noeud" host_nothing_installed
out="$work/replay.log"
if host_install "$out" --join "$join"; then
	check "jeton rejoue refuse par le panneau" false
else
	check "jeton rejoue refuse par le panneau" \
		join_failed_with "$out" 'jeton de jonction refusé par le panneau'
fi
check "jeton rejoue : ni unite, ni version, ni fichier de chaine" host_not_installed_after_join_failure
sh "$root/install/uninstall.sh" --purge >/dev/null 2>&1 || true

if [ "$failures" -ne 0 ]; then
	printf '%s verification(s) en echec\n' "$failures"
	exit 1
fi
printf 'tous les cas passent\n'
