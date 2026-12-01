# Monitoring : mesures, cadence et direct

La page **Monitoring** (`/monitoring`) affiche la charge de chaque serveur : CPU, mémoire, disque, débit réseau et consommation des conteneurs. Elle est accessible à tout compte connecté (rôle viewer et plus).

## Ce qui est mesuré

L'agent de chaque nœud envoie une mesure **toutes les 10 secondes** :
- la charge du nœud : CPU, mémoire, disque, compteurs réseau cumulés ;
- le conteneur servi de chaque déploiement en ligne (CPU, mémoire) ;
- pour un projet Compose, **tous les autres services** du projet (base de données, cache, worker…), avec leur état (arrêté : 0). Au plus 64 par mesure. Les anciennes versions du service exposé, gardées pour le retour arrière, n'y figurent pas.

Un agent plus ancien n'envoie pas les services Compose : seuls ses conteneurs servis apparaissent, rien ne casse (champ de protocole ajouté en fin, lu avec une valeur par défaut).

## Cadence et coût

- L'agent mesure toutes les 10 s, ce qui alimente le direct. À chaque mesure, il lit `/proc` pour le nœud, liste les conteneurs gérés, puis lit chaque conteneur mesuré (un `inspect` et un `stats` Docker, plus un appel de santé pour un conteneur servi). Pour `stats`, Docker attend un second échantillon afin de calculer le CPU (environ 1 à 2 s) : l'agent fait donc 8 lectures à la fois.
- Une mesure dure au plus 8 s. Avec une dizaine de conteneurs, elle prend environ 2 à 4 s. Une lecture qui n'a pas abouti à temps ne donne jamais un faux 0 : un conteneur servi est omis de cette mesure (aucune conclusion), un service Compose apparaît sans consommation (« — », « Mesure indisponible », classé en dernier). La mesure part quand même.
- Les lectures commencent à un rang différent à chaque mesure : sur un serveur très chargé en conteneurs, ce ne sont pas toujours les mêmes qui manquent.
- Le plan de contrôle **n'enregistre qu'une mesure sur trois** (une toutes les 30 s environ, jamais deux à moins de 25 s d'écart). Le volume en base est le même qu'avant le direct.
- Le direct envoie au plus une mesure toutes les 5 s par serveur, et seulement quand une page est ouverte : sans lecteur, aucun nom de projet n'est lu en base.
- Une mesure est dite **périmée** après 120 s sans nouvelle mesure : la page affiche « Plus de mesure depuis … ».

## Rétention et résolution

| Période affichée | Source | Pas |
|---|---|---|
| 15 min, 1 h | mesures brutes | 30 s |
| 6 h | mesures brutes, moyennées | 60 s |
| 24 h | mesures brutes, moyennées | 240 s (360 points) |
| 7 j | agrégats horaires | 1 h |
| 30 j | agrégats horaires | 2 h |

- Mesures brutes (nœud, conteneurs, services Compose) : gardées 24 h.
- Agrégats horaires (dont le débit réseau moyen) : gardés 30 jours.
- Le débit réseau se calcule à partir des compteurs cumulés. Si un compteur baisse (redémarrage du nœud) ou si deux mesures sont à plus de 5 min d'écart, aucun débit n'est calculé pour cet intervalle : le graphique s'interrompt au lieu d'afficher un pic faux.

## API

- `GET /api/metrics?server=&project=&range=` : séries, dernière mesure, conteneurs. `range` vaut `15m`, `1h` (par défaut), `6h`, `24h`, `7d` ou `30d`. Sans `server`, c'est le serveur local qui est affiché. Un serveur inconnu ou révoqué, ou un projet inconnu, donne 404 ; un paramètre inconnu, 422.
- `GET /api/ws/metrics?server=` (WebSocket) : mesures en direct, même modèle que les journaux en direct. Il faut la même origine et une session valide. Les droits sont revérifiés régulièrement (fermeture 1008 si l'accès est retiré). Au plus 8 flux par compte (429 au-delà) et 256 par instance (503).

La vue d'ensemble et la page Monitoring utilisent le même calcul du pourcentage de mémoire : elles affichent les mêmes valeurs.

## Hors périmètre (v0.1.2)

Les alertes et les seuils (`/api/alerts`) ne sont pas encore livrés : la page n'affiche que les mesures.
