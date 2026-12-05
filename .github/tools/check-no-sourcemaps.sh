#!/bin/sh
# Echoue si le panneau construit contient une carte de sources : fichier
# *.map ou reference sourceMappingURL (D2, revue vue de l'attaquant). Le
# dossier est embarque tel quel dans le binaire et servi sous /assets/.
#   .github/tools/check-no-sourcemaps.sh <dossier dist>
# Echec par defaut : dossier absent, find ou grep en erreur.
set -eu

[ "$#" -eq 1 ] || { echo "usage : check-no-sourcemaps.sh <dossier dist>" >&2; exit 2; }
dist=$1
[ -d "$dist" ] || { echo "::error::$dist absent, controle impossible"; exit 1; }

maps=$(find "$dist" -type f -name '*.map')
if [ -n "$maps" ]; then
	printf '%s\n' "$maps"
	echo "::error::$dist contient des cartes de sources"
	exit 1
fi
rc=0
grep -rlF 'sourceMappingURL=' "$dist" || rc=$?
case "$rc" in
0)
	echo "::error::$dist reference des cartes de sources"
	exit 1
	;;
1) ;;
*)
	echo "::error::grep en erreur (code $rc), controle impossible"
	exit 1
	;;
esac
echo "$dist : aucune carte de sources"
