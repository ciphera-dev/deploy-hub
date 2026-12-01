-- Apparence de l'espace (fenetre « Modifier l'espace », v0.1.2).
--
-- 1. Couleur de l'avatar (une des quatre pastilles, sans image) et theme du
--    dashboard : un prereglage de la liste fermee, ou « custom » avec deux
--    couleurs hexadecimales en minuscules (gauche, droite). Les memes regles
--    sont verifiees par l'API (http::workspace) ; ces contraintes en sont la
--    seconde barriere.
-- 2. Image de l'avatar : toujours le PNG 256 x 256 re-encode par le serveur
--    (crate::avatar), jamais le fichier envoye. Une ligne au plus, liee a
--    l'instance (une organisation par instance).

--
-- Contraintes nommees (retour arriere a la main possible). Celle des couleurs
-- refuse aussi les elements NULL, les tableaux a plusieurs dimensions et ceux
-- dont l'indice ne commence pas a 1 (`'[0:1]={...}'`) : un
-- CHECK dont le resultat est NULL passe, d'ou `array_ndims` et
-- `array_position(..., NULL)` en plus des expressions regulieres.

ALTER TABLE instance
    ADD COLUMN avatar_color smallint NOT NULL DEFAULT 0
        CONSTRAINT instance_avatar_color_range
        CHECK (avatar_color BETWEEN 0 AND 3),
    ADD COLUMN theme_preset text NOT NULL DEFAULT 'default'
        CONSTRAINT instance_theme_preset_known
        CHECK (theme_preset IN ('default', 'ocean', 'aurore', 'braise', 'foret', 'mono', 'custom')),
    ADD COLUMN theme_colors text[]
        CONSTRAINT instance_theme_colors_format
        CHECK (theme_colors IS NULL OR (
            array_ndims(theme_colors) = 1
            AND array_lower(theme_colors, 1) = 1
            AND cardinality(theme_colors) = 2
            AND array_position(theme_colors, NULL) IS NULL
            AND theme_colors[1] ~ '^#[0-9a-f]{6}$'
            AND theme_colors[2] ~ '^#[0-9a-f]{6}$'
        )),
    ADD CONSTRAINT instance_theme_colors_custom
        CHECK ((theme_preset = 'custom') = (theme_colors IS NOT NULL));

CREATE TABLE instance_avatar (
    instance_id  uuid        PRIMARY KEY REFERENCES instance (id) ON DELETE CASCADE,
    png          bytea       NOT NULL
        CONSTRAINT instance_avatar_png_size CHECK (octet_length(png) <= 524288),
    updated_at   timestamptz NOT NULL DEFAULT now()
);
