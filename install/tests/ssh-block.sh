#!/usr/bin/env bash
# Tests de strip_ciphera_block (install/uninstall.sh) : retrait du bloc des
# cles SSH de secours de Ciphera de /root/.ssh/authorized_keys, exactement
# comme l'assistant root (`authorized_keys_with_block(_, &[])` de
# crates/agent/src/nodeop.rs ; memes cas dans crates/agent/tests/nodeop.rs) :
#   - bloc complet retire, le reste garde ;
#   - `# BEGIN CIPHERA` jamais ferme : seules ses lignes de marqueur partent,
#     rien de l'administrateur ;
#   - `# END CIPHERA` isole retire ; debut imbrique dans un bloc retire ;
#   - fins de ligne CRLF ramenees a LF, marqueurs compris.
#
#   bash install/tests/ssh-block.sh [uninstall.sh]   (exige sh, awk, sed)
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
script=${1:-"$here/../uninstall.sh"}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
fails=0

sed -n '/^strip_ciphera_block() {$/,/^}$/p' "$script" >"$work/fn.sh"
if ! grep -q '^strip_ciphera_block() {$' "$work/fn.sh"; then
	printf 'ECHEC strip_ciphera_block absente de %s\n' "$script"
	exit 1
fi

key='ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl'

case_() { # <libelle> <entree (printf)> <attendu (printf)>
	# shellcheck disable=SC2059
	printf "$2" >"$work/in"
	# shellcheck disable=SC2059
	printf "$3" >"$work/want"
	if sh -c ". \"$work/fn.sh\"; strip_ciphera_block" <"$work/in" >"$work/got" &&
		cmp -s "$work/got" "$work/want"; then
		printf 'ok   %s\n' "$1"
	else
		printf 'ECHEC %s\n--- attendu\n' "$1"
		od -c "$work/want"
		printf -- '--- obtenu\n'
		od -c "$work/got"
		fails=$((fails + 1))
	fi
}

case_ 'bloc complet retire' \
	"a\n# BEGIN CIPHERA\n$key\n# END CIPHERA\nb\n" 'a\nb\n'
case_ 'fin isolee puis debut jamais ferme : rien de l administrateur retire' \
	'# END CIPHERA\nadmin1\n# BEGIN CIPHERA\nadmin2\nadmin3\n' 'admin1\nadmin2\nadmin3\n'
case_ 'debut jamais ferme, second debut' \
	'x\n# BEGIN CIPHERA\ny\n# BEGIN CIPHERA\nz\n' 'x\ny\nz\n'
case_ 'CRLF' \
	"a\r\n# BEGIN CIPHERA\r\n$key\r\n# END CIPHERA\r\nb\r\n" 'a\nb\n'
case_ 'deux blocs, debut imbrique' \
	'# BEGIN CIPHERA\nk1\n# END CIPHERA\nx\n# BEGIN CIPHERA\n# BEGIN CIPHERA\nk2\n# END CIPHERA\ny\n' 'x\ny\n'
case_ 'marqueur avec espaces : garde' \
	' # BEGIN CIPHERA\nk\n# END CIPHERA \n' ' # BEGIN CIPHERA\nk\n# END CIPHERA \n'
case_ 'sans bloc' 'sans bloc\n' 'sans bloc\n'
case_ 'fichier vide' '' ''

if [ "$fails" -ne 0 ]; then
	printf '%s echec(s)\n' "$fails"
	exit 1
fi
printf 'tous les cas passent\n'
