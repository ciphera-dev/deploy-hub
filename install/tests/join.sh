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
#     `install.sh --join-file <fichier root 0600>` (fichier efface, chaine
#     jamais visible dans `ps` pendant l'installation) : binaires et unites
#     du noeud seulement (ni
#     ciphera.service, ni ciphera-certsign.*, ni compte ciphera ou
#     ciphera-postgres, ni /etc/ciphera), identite au compte ciphera-agent,
#     marqueur root du noeud, chaine absente de la sortie, des journaux et du
#     disque ; `ciphera admin list-servers` montre ensuite le noeud vu sur le
#     lien (informations du noeud recues) ;
#   - assistant root du noeud (vrai binaire, dans le bac a sable de
#     ciphera-nodeop.service) : ordre forge par le compte de l'agent refuse
#     (signature), cles SSH refusees par la politique de --no-root-access-ops,
#     puis, politique retiree, SetSshKeys signe (cle du panneau) fait,
#     AgentUpdate vers la version installee transmis a ciphera-updater.service
#     (demande deposee dans /var/lib/ciphera-updater, lue puis refusee par
#     l'updater) ;
#   - cas d'erreur : chaine malformee (refus avant tout telechargement, rien
#     d'installe), --join=..., --join-file refuse (0644, lien symbolique,
#     autre proprietaire, plus de 4 Kio, dossier modifiable par tous ou
#     d'un autre compte, y compris par un lien de dossier ou un chemin
#     relatif, dossier sticky avec un fichier d'un autre compte ;
#     fichier garde, rien d'installe),
#     deux sources, chaine bien formee mais illisible saisie par
#     --join-prompt dans un pseudo-terminal (script -qec : envoyee des que
#     l'invite s'affiche, saisie sans echo, absente de `ps` ; refus de
#     `ciphera-agent join`, aucune unite ni version), Ctrl-C pendant la
#     saisie (installeur arrete, echo du terminal retabli, rien
#     d'installe), --join sur le plan de controle deja installe, jeton rejoue
#     par --join CHAINE apres uninstall.sh --purge (avertissement : chaine
#     visible dans ps ; refus du panneau, rien d'installe) ; uninstall.sh
#     --purge du noeud.
#
#   sudo CIPHERA_DESTRUCTIVE_HOST_TEST=1 install/tests/join.sh
#
# ATTENTION : installe puis purge Ciphera sur la machine (job CI
# install-docker, apres run-docker-host.sh). Exige : root, systemd, Docker,
# podman, minisign, openssl, python3, curl, tar, sha256sum, script.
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
for t in docker podman systemctl minisign openssl python3 curl tar sha256sum script; do
	command -v "$t" >/dev/null || die "outil requis absent : $t"
done
docker info >/dev/null 2>&1 || die "Docker injoignable"
for p in /etc/ciphera /etc/ciphera-agent /usr/local/share/ciphera /etc/ciphera-updater /etc/ciphera-nodeop; do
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
		test ! -e /etc/systemd/system/ciphera-proxy.service.d/10-node.conf &&
		test ! -e /etc/ciphera-agent && test ! -e /etc/ciphera-updater &&
		test ! -e /etc/ciphera-nodeop && test ! -e /var/lib/ciphera-nodeop &&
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

# Proxy du noeud joint par une adresse IP (aucune route) : 404 sobre, sans
# `Location` vers l'acces direct d'un panneau (absent d'un noeud). Quelques
# essais : le proxy vient de demarrer.
node_ip_host_bare_404() {
	local reply i
	for i in $(seq 1 10); do
		if reply=$(curl -si --max-time 5 http://127.0.0.1/); then
			printf '%s\n' "$reply" | head -n 1 | grep -q '^HTTP/1\.1 404' &&
				! printf '%s\n' "$reply" | grep -qi '^location:'
			return
		fi
		[ "$i" -lt 10 ] && sleep 2
	done
	return 1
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

# wait_for_text <secondes> <texte> <fichier> : attend que <fichier> contienne
# <texte> (sortie d'un pseudo-terminal, par exemple), sans delai fixe.
wait_for_text() {
	local i
	for i in $(seq 1 $(($1 * 5))); do
		grep -qF -e "$2" "$3" 2>/dev/null && return 0
		sleep 0.2
	done
	return 1
}

# Vrai si, tant que <pid> tourne, aucune ligne de commande de la machine ne
# contient une ligne du fichier <motifs> (lu par grep -f : les motifs ne
# sont jamais dans l'argv de grep, que ps verrait).
absent_from_ps_while() { # <pid> <motifs>
	local seen=0
	while kill -0 "$1" 2>/dev/null; do
		# pgrep -f mettrait le motif dans son argv, que ps verrait : grep -f lit
		# les motifs dans un fichier.
		# shellcheck disable=SC2009
		if ps -eo args= | grep -qF -f "$2"; then
			seen=1
		fi
		sleep 0.2
	done
	[ "$seen" -eq 0 ]
}

# install.sh --join-file <fichier> refuse avant tout telechargement :
# <journal> <message attendu> <fichier> <description>
join_file_refused() {
	local out=$1 expected=$2 file=$3 what=$4
	if host_install "$out" --join-file "$file"; then
		check "--join-file refuse ($what)" false
	else
		check "--join-file refuse ($what)" grep -qF -e "$expected" "$out"
	fi
	check "--join-file refuse ($what) : fichier garde" test -e "$file"
	check "--join-file refuse ($what) : chaine absente de la sortie" \
		sh -c '! grep -qF -f "$1" "$2"' sh "$work/bogus.txt" "$out"
	check "rien d'installe ($what)" host_nothing_installed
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
check "plan de controle : proxy sans surcharge du noeud (redirection gardee)" in_cp 'test ! -e /etc/systemd/system/ciphera-proxy.service.d/10-node.conf'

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
bogus=cj1_AAAAAAAAAAAAAAAAAAAAAAAA
printf '%s\n' "$bogus" >"$work/bogus.txt"
out="$work/bad-equals.log"
if host_install "$out" "--join=$bogus"; then
	check "--join=... refuse" false
else
	check "--join=... refuse" grep -qF -e '--join=... refuse : separer' "$out"
fi
check "--join=... : chaine absente du message" \
	sh -c '! grep -qF -f "$1" "$2"' sh "$work/bogus.txt" "$out"
check "rien d'installe (--join=...)" host_nothing_installed
out="$work/bad-two.log"
if host_install "$out" --join "$bogus" --join-prompt; then
	check "deux sources de chaine refusees" false
else
	check "deux sources de chaine refusees" grep -qF 'une seule source pour la chaine de jonction' "$out"
fi

# --join-file refuse : droits, lien, proprietaire, taille ; jamais efface.
jf="$work/jf-0644"
printf '%s\n' "$bogus" >"$jf"
chmod 0644 "$jf"
join_file_refused "$work/jf-0644.log" 'droits trop larges (644' "$jf" "0644"
jf="$work/jf-target"
(umask 077 && printf '%s\n' "$bogus" >"$jf")
ln -s "$jf" "$work/jf-link"
join_file_refused "$work/jf-link.log" 'est un lien symbolique' "$work/jf-link" "lien symbolique"
check "--join-file refuse (lien) : cible gardee" test -s "$jf"
jf="$work/jf-nobody"
(umask 077 && printf '%s\n' "$bogus" >"$jf")
chown nobody "$jf"
join_file_refused "$work/jf-nobody.log" 'doit appartenir a root' "$jf" "autre proprietaire"
jf="$work/jf-big"
(umask 077 && {
	printf '%s\n' "$bogus"
	head -c 5000 /dev/zero | tr '\0' '#'
} >"$jf")
join_file_refused "$work/jf-big.log" 'depasse 4096 octets' "$jf" "plus de 4 Kio"
# Dossiers que d'autres comptes que root peuvent modifier : un tiers pourrait
# y remplacer le fichier (lien, FIFO) entre les controles et l'ouverture.
# Fichiers nommes `chaine`, jamais `join` : refuses, ils restent sur le disque
# et ne doivent pas ressembler aux fichiers de chaine que l'installeur
# laisserait (host_not_installed_after_join_failure cherche */tmp.*/join).
mkdir -m 0777 "$work/jf-open"
chmod 0777 "$work/jf-open"
jf="$work/jf-open/chaine"
(umask 077 && printf '%s\n' "$bogus" >"$jf")
join_file_refused "$work/jf-open.log" "modifiable par d'autres comptes que root" "$jf" "dossier modifiable par tous"
# Chemin qui passe par un lien vers un dossier, puis chemin relatif : resolus
# par `cd -P`, ce sont les dossiers reels qui sont verifies (le refus nomme le
# dossier cible, jamais le lien ; revue P13a tour 2, n4).
jf_real=$(cd -P "$work/jf-open" && pwd -P)
ln -s "$work/jf-open" "$work/jf-open-link"
join_file_refused "$work/jf-dirlink.log" "le dossier $jf_real est modifiable par d'autres comptes que root" \
	"$work/jf-open-link/chaine" "chemin par un lien de dossier"
cd "$work/jf-open" || exit 1
join_file_refused "$work/jf-relative.log" "le dossier $jf_real est modifiable par d'autres comptes que root" \
	chaine "chemin relatif"
cd - >/dev/null || exit 1
mkdir -m 0755 "$work/jf-alien"
chown nobody "$work/jf-alien"
jf="$work/jf-alien/chaine"
(umask 077 && printf '%s\n' "$bogus" >"$jf")
join_file_refused "$work/jf-alien.log" "n'appartient pas a root" "$jf" "dossier d'un autre compte"
# Dossier a sticky bit (comme /tmp) : admis seulement pour un fichier de root.
mkdir -m 1777 "$work/jf-sticky"
chmod 1777 "$work/jf-sticky"
jf="$work/jf-sticky/chaine"
(umask 077 && printf '%s\n' "$bogus" >"$jf")
chown nobody "$jf"
join_file_refused "$work/jf-sticky.log" 'doit appartenir a root' "$jf" "dossier sticky, fichier d'un autre compte"

# Chaine bien formee mais illisible, saisie par --join-prompt dans un
# pseudo-terminal (script ; affichage simple : TERM=dumb) : envoyee des que
# l'invite s'affiche (echo deja coupe), jamais affichee, jamais dans ps ;
# refusee par ciphera-agent join.
out="$work/bad-content.log"
prompt_cmd="env TERM=dumb NO_COLOR=1 CIPHERA_INSTALL_TEST=1 CIPHERA_RELEASE_BASE_URL=https://localhost:$port/good CIPHERA_TEST_MINISIGN_PUBKEY=$pubkey CURL_CA_BUNDLE=$work/tls/server.crt sh $installer --non-interactive --join-prompt"
# Lecture et ecriture du meme fichier voulues : le test guette l'invite
# dans la sortie que script ecrit au meme moment.
# shellcheck disable=SC2094
{
	wait_for_text 60 'Chaine de jonction (cj1_...' "$out" || :
	printf '%s\n' "$bogus"
} | script -qec "$prompt_cmd" /dev/null >"$out" 2>&1 &
prompt_pid=$!
if absent_from_ps_while "$prompt_pid" "$work/bogus.txt"; then
	check "--join-prompt : chaine absente de ps pendant l'installation" true
else
	check "--join-prompt : chaine absente de ps pendant l'installation" false
fi
if wait "$prompt_pid"; then
	check "chaine illisible (--join-prompt) refusee par ciphera-agent join" false
else
	check "chaine illisible (--join-prompt) refusee par ciphera-agent join" \
		join_failed_with "$out" 'chaîne de jonction invalide (copier la commande complète'
fi
check "--join-prompt : invite affichee" grep -qF 'Chaine de jonction (cj1_...' "$out"
check "--join-prompt : saisie sans echo (chaine absente du terminal)" \
	sh -c '! grep -qF -f "$1" "$2"' sh "$work/bogus.txt" "$out"
check "chaine illisible : ni unite, ni version, ni fichier de chaine" host_not_installed_after_join_failure
sh "$root/install/uninstall.sh" --purge >/dev/null 2>&1 || true

# Ctrl-C pendant la saisie (--join-prompt) : l'installeur s'arrete et rend
# son echo au terminal (stty -a lu ensuite dans le meme pseudo-terminal ;
# le shell exterieur ignore le Ctrl-C pour pouvoir le lire).
out="$work/prompt-int.log"
int_cmd="sh -c 'trap : INT; $prompt_cmd; echo installeur-code=\$?; stty -a'"
# Lecture et ecriture du meme fichier voulues : le test guette l'invite
# dans la sortie que script ecrit au meme moment.
# shellcheck disable=SC2094
{
	wait_for_text 60 'Chaine de jonction (cj1_...' "$out" || :
	printf '\003'
	wait_for_text 30 'installeur-code=' "$out" || :
	sleep 1
} | script -qec "$int_cmd" /dev/null >"$out" 2>&1 || :
check "--join-prompt, Ctrl-C : invite affichee" grep -qF 'Chaine de jonction (cj1_...' "$out"
check "--join-prompt, Ctrl-C : installeur arrete en echec" \
	grep -qE 'installeur-code=[1-9]' "$out"
check "--join-prompt, Ctrl-C : echo du terminal retabli" \
	grep -qE '(^|[[:space:]])echo([[:space:]]|$)' "$out"
check "rien d'installe (--join-prompt, Ctrl-C)" host_nothing_installed

# --- serveur distant ---------------------------------------------------------------------
printf '== serveur distant (--join)\n'
out="$work/node.log"
node_join="$work/node-join"
(umask 077 && printf '%s\n' "$join" >"$node_join")
host_install "$out" --join-file "$node_join" --no-root-access-ops &
node_pid=$!
if absent_from_ps_while "$node_pid" "$work/join.txt"; then
	check "--join-file : chaine et jeton absents de ps pendant l'installation" true
else
	check "--join-file : chaine et jeton absents de ps pendant l'installation" false
fi
if wait "$node_pid"; then
	check "install.sh --join-file : succes" true
else
	check "install.sh --join-file : succes" false
	cat "$out"
	diagnose
fi
check "--join-file : fichier efface apres lecture" test ! -e "$node_join"
check "--join-file : aucun avertissement ps" \
	sh -c '! grep -qF "reste visible dans la liste des processus" "$1"' sh "$out"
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
check "surcharge du proxy du noeud en root 0644" \
	sh -c 'test "$(stat -c %a:%U:%G /etc/systemd/system/ciphera-proxy.service.d/10-node.conf)" = 644:root:root'
check "proxy du noeud sans redirection vers le panneau" \
	sh -c 'systemctl show -p Environment ciphera-proxy | grep -q CIPHERA_PROXY_PANEL_REDIRECT=off'
check "hote IP du noeud : 404 sans Location" node_ip_host_bare_404
check "agent actif" wait_for 60 'test "$(systemctl is-active ciphera-agent)" = active'
check "ciphera-updater.path non active sur un noeud" sh -c '! systemctl is-enabled ciphera-updater.path >/dev/null 2>&1'
check "assistant root du noeud surveille ses demandes" sh -c 'test "$(systemctl is-active ciphera-nodeop.path)" = active'
check "/root/.ssh en 0700 root" sh -c 'test "$(stat -c %a:%U /root/.ssh)" = 700:root'
check "dossier d'etat de l'updater en 0700 root" \
	sh -c 'test "$(stat -c %a:%U:%G /var/lib/ciphera-updater)" = 700:root:root'
# Ordres signes (revue T12, I2) : cle publique du panneau et identifiant du
# serveur ecrits en root par ciphera-agent join, jamais au compte de l'agent.
check "confiance des ordres signes en root (dossier 0755, fichiers 0644)" \
	sh -c 'test "$(stat -c %a:%U /etc/ciphera-nodeop)" = 755:root && for f in ops.pub server-id; do test "$(stat -c %a:%U "/etc/ciphera-nodeop/$f")" = 644:root || exit 1; done'
check "cle publique des ordres : celle du panneau" \
	sh -c 'grep -Eqx "ed25519 [A-Za-z0-9+/]{43}=" /etc/ciphera-nodeop/ops.pub'
check "identifiant du serveur : celui du certificat de l'agent" \
	sh -c 'grep -Eqx "[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}" /etc/ciphera-nodeop/server-id &&
		openssl x509 -in /etc/ciphera-agent/agent.crt -noout -text | grep -qF "$(cat /etc/ciphera-nodeop/server-id)"'
# Politique (--no-root-access-ops, I3) : ni cles SSH ni mot de passe root.
check "politique du noeud ecrite par --no-root-access-ops (root 0644)" \
	sh -c 'test "$(stat -c %a:%U /etc/ciphera-nodeop/policy)" = 644:root &&
		test "$(grep -v "^#" /etc/ciphera-nodeop/policy)" = "$(printf "reboot\nsystem_update\nagent_update")"'

# Vrai binaire de l'assistant root dans son bac a sable (ProtectSystem=strict,
# ReadWritePaths, StateDirectory, CapabilityBoundingSet) : demandes deposees
# comme l'agent (compte ciphera-agent, renommage atomique, 0600), agent
# arrete pour qu'il ne consomme pas les resultats. Les ordres valides sont
# signes ici avec la cle du panneau (conteneur), comme le plan de controle.
printf '== assistant root du noeud (vrai binaire, bac a sable de l unite)\n'
systemctl stop ciphera-agent.service
nodeop_requests=/var/lib/ciphera-agent/node-ops
nodeop_results=/var/lib/ciphera-agent/node-op-results
runuser -u ciphera-agent -- sh -c "umask 077 && mkdir -p $nodeop_requests"
(umask 077 && in_cp 'base64 -w0 /etc/ciphera/tls/ops-sign.key' | base64 -d >"$work/ops-sign.key")
check "cle de signature du panneau en 0600 au compte ciphera" \
	in_cp 'test "$(stat -c %a:%U /etc/ciphera/tls/ops-sign.key)" = 600:ciphera'
# request <op_id> <action> [version] [signer|forge] : demande JSON
# (nodeop::OpRequest) pour l'action (set_ssh_keys sans cle ou agent_update),
# signee avec la cle du panneau (Ed25519 de la RFC 8032, implementation de
# reference en Python : aucune dependance a la version d'openssl) ou forgee
# (signature au hasard, comme le compte de l'agent le pourrait). La cle
# publique derivee doit etre celle d'ops.pub.
request() {
	python3 - "$1" "$2" "${3:-}" "${4:-signer}" "$(cat /etc/ciphera-nodeop/server-id)" "$work/ops-sign.key" "$(cat /etc/ciphera-nodeop/ops.pub)" <<'PY'
import base64, hashlib, json, os, struct, sys, time, uuid
op_id, action, version, mode, server, key, ops_pub = sys.argv[1:8]
P = 2**255 - 19
Q = 2**252 + 27742317777372353535851937790883648493
D = -121665 * pow(121666, P - 2, P) % P
def add(a, b):
    e = (a[1] - a[0]) * (b[1] - b[0]) % P
    f = (a[1] + a[0]) * (b[1] + b[0]) % P
    c = 2 * a[3] * b[3] * D % P
    g = 2 * a[2] * b[2] % P
    w, x, y, z = f - e, g - c, g + c, f + e
    return (w * x % P, y * z % P, x * y % P, w * z % P)
def mul(s, pt):
    acc = (0, 1, 1, 0)
    while s:
        if s & 1:
            acc = add(acc, pt)
        pt = add(pt, pt)
        s >>= 1
    return acc
gy = 4 * pow(5, P - 2, P) % P
x2 = (gy * gy - 1) * pow(D * gy * gy + 1, P - 2, P)
gx = pow(x2, (P + 3) // 8, P)
if (gx * gx - x2) % P:
    gx = gx * pow(2, (P - 1) // 4, P) % P
if gx & 1:
    gx = P - gx
G = (gx, gy, 1, gx * gy % P)
def compress(pt):
    zi = pow(pt[2], P - 2, P)
    x, y = pt[0] * zi % P, pt[1] * zi % P
    return (y | ((x & 1) << 255)).to_bytes(32, "little")
def sign(seed, msg):
    h = hashlib.sha512(seed).digest()
    a = (int.from_bytes(h[:32], "little") & ((1 << 254) - 8)) | (1 << 254)
    pub = compress(mul(a, G))
    r = int.from_bytes(hashlib.sha512(h[32:] + msg).digest(), "little") % Q
    big_r = compress(mul(r, G))
    k = int.from_bytes(hashlib.sha512(big_r + pub + msg).digest(), "little") % Q
    return pub, big_r + ((r + k * a) % Q).to_bytes(32, "little")
# postcard de proto::ServerOp : indice de variante, puis champs.
if action == "set_ssh_keys":
    op = bytes([3, 0])
else:
    op = bytes([2, len(version)]) + version.encode()
not_after = int(time.time()) + 600
msg = (b"ciphera-opsig-v1\0" + bytes([1]) + uuid.UUID(op_id).bytes
       + uuid.UUID(server).bytes + struct.pack(">Q", not_after)
       + struct.pack(">I", len(op)) + op)
if mode == "signer":
    # PKCS#8 Ed25519 : graine dans l'OCTET STRING 04 22 04 20 <32 octets>.
    der = open(key, "rb").read()
    at = der.index(b"\x04\x22\x04\x20") + 4
    pub, sig = sign(der[at:at + 32], msg)
    if ops_pub != "ed25519 " + base64.b64encode(pub).decode():
        sys.exit("cle du panneau differente d'ops.pub")
else:
    sig = os.urandom(64)
b64 = lambda b: base64.b64encode(b).decode()
print(json.dumps({"op_id": op_id, "signed": {"alg": "Ed25519", "op_id": op_id,
      "server_id": server, "not_after": not_after, "op": b64(op), "signature": b64(sig)}}))
PY
}
# node_op <action> [version] [signer|forge] : depose la demande, attend son
# resultat, l'affiche.
node_op() {
	local id req
	id=$(cat /proc/sys/kernel/random/uuid)
	req=$(request "$id" "$@")
	runuser -u ciphera-agent -- sh -c 'umask 077 && printf "%s" "$2" >"$1/.$3.tmp" && mv "$1/.$3.tmp" "$1/$3.json"' \
		sh "$nodeop_requests" "$req" "$id"
	if wait_for 90 "test -s $nodeop_results/$id.json && test \"\$(systemctl show -p ActiveState --value ciphera-nodeop.service)\" != activating"; then
		cat "$nodeop_results/$id.json"
	else
		printf 'aucun resultat\n'
		journalctl -u ciphera-nodeop -u ciphera-updater --no-pager -n 60 >&2 || true
	fi
}
# Ordre forge par le compte de l'agent : refuse, rien d'execute.
result=$(node_op set_ssh_keys '' forge)
check "assistant : ordre non signe par le panneau refuse ($result)" \
	sh -c 'printf "%s" "$1" | grep -qF "signature invalide"' sh "$result"
# Ordre signe mais refuse par la politique (--no-root-access-ops).
result=$(node_op set_ssh_keys)
check "assistant : cles SSH refusees par la politique du serveur ($result)" \
	sh -c 'printf "%s" "$1" | grep -qF "refusé par la politique de ce serveur"' sh "$result"
rm -f /etc/ciphera-nodeop/policy
result=$(node_op set_ssh_keys)
check "assistant : SetSshKeys signe (aucune cle) fait dans le bac a sable ($result)" \
	sh -c 'printf "%s" "$1" | grep -qF "\"outcome\":\"Done\""' sh "$result"
check "assistant : unite terminee avec succes" \
	sh -c 'test "$(systemctl show -p Result --value ciphera-nodeop.service)" = success'
check "assistant : journal des ordres recus en root (dossier 0700)" \
	sh -c 'test "$(stat -c %a:%U /var/lib/ciphera-nodeop)" = 700:root && test "$(stat -c %U /var/lib/ciphera-nodeop/seen)" = root'
# Mise a jour vers la version installee : l'assistant depose la demande dans
# /var/lib/ciphera-updater (ReadWritePaths) et lance ciphera-updater.service
# depuis son bac a sable ; l'updater la lit, la consomme et la refuse (pas
# plus recente) : echec de l'updater, jamais d'erreur d'ecriture.
result=$(node_op agent_update "$version")
check "assistant : AgentUpdate transmis a l'updater, refuse par lui ($result)" \
	sh -c 'printf "%s" "$1" | grep -qF "Mise à jour de l'"'"'agent en échec" &&
		! printf "%s" "$1" | grep -qF "non écrite"' sh "$result"
check "assistant : demande de l'updater consommee" test ! -e /var/lib/ciphera-updater/node-request
check "updater : demande du noeud lue puis refusee (journal)" \
	sh -c "journalctl -u ciphera-updater --no-pager -n 40 | grep -qF \"n'est pas superieure a la version installee\""
rm -f "$nodeop_results"/*.json "$work/ops-sign.key"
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
check "--join CHAINE : avertissement (chaine visible dans ps)" \
	grep -qF 'la chaine reste visible dans la liste des processus' "$out"
check "jeton rejoue : ni unite, ni version, ni fichier de chaine" host_not_installed_after_join_failure
sh "$root/install/uninstall.sh" --purge >/dev/null 2>&1 || true

if [ "$failures" -ne 0 ]; then
	printf '%s verification(s) en echec\n' "$failures"
	exit 1
fi
printf 'tous les cas passent\n'
