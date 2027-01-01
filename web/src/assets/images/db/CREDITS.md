# Logos des moteurs de bases de données : sources et conditions

Ces logos désignent, dans la page « Bases de données » du panneau, le moteur que l'utilisateur choisit ou fait tourner. Ils sont stockés dans le dépôt : le panneau ne charge aucune image depuis un service tiers.

| Fichier | Marque | Source | Fichier d'origine (SHA-256) | Modification |
|---|---|---|---|---|
| `redis.svg` | Redis | [Simple Icons](https://simpleicons.org) 16.42.0, `icons/redis.svg` (paquet npm `simple-icons`, récupéré le 2027-01-01) | `428b86deb14c8bdacdcdf75987fe454f367bcd078a7e4ae3f84de29aa5bdf136` | attribut `fill="#FF4438"` (couleur de marque indiquée par Simple Icons) posé sur `<svg>` ; `role` et `<title>` retirés (le nom est porté par l'attribut `alt` de l'image). Tracé inchangé. |
| `postgresql.png`, `mysql.png`, `mariadb.png`, `mongodb.png`, `couchdb.png` | PostgreSQL, MySQL, MariaDB, MongoDB, CouchDB | fournis par l'utilisateur avec la maquette (`prototypes/dashboard/Databases.jsx`) | — | aucune |

`couchdb.png` n'est plus affiché : la spécification retient Redis à la place de CouchDB (choix D3 de la tranche 3).

## Licence et marques

- Les fichiers SVG de Simple Icons sont publiés sous [CC0 1.0](https://github.com/simple-icons/simple-icons/blob/develop/LICENSE.md).
- CC0 ne couvre pas le droit des marques. Redis est une marque de Redis Ltd. ; PostgreSQL, MySQL, MariaDB, MongoDB et CouchDB sont les marques de leurs titulaires respectifs. Leur présence ici indique seulement le moteur utilisé ; elle ne signifie ni partenariat, ni parrainage, ni approbation de Ciphera par ces titulaires.
- Redis : Simple Icons cite comme source et règles d'usage le guide de marque de Redis, <https://redis.io/brand-guidelines>.
