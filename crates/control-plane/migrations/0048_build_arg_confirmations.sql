-- Arguments de build (`build.args` d'un fichier Compose) que l'utilisateur a
-- accepte de figer dans l'image bien que leur valeur vienne d'une variable
-- secrete (Compose C6). Une ligne par environnement, nom d'argument et
-- variable secrete source : qui a confirme, et quand. Aucune valeur n'est
-- stockee ici.
--
-- Le plan de controle ne transmet a l'agent que la valeur des variables
-- secretes citees par une confirmation ; l'agent refuse le build d'un
-- argument qui resout une variable secrete sans confirmation du couple
-- (argument, variable). La confirmation suit l'environnement (supprimee avec
-- lui) ; elle survit a la suppression du compte qui l'a donnee
-- (`confirmed_by` vide).

CREATE TABLE build_arg_confirmations (
    environment_id  uuid        NOT NULL REFERENCES environments (id) ON DELETE CASCADE,
    arg             text        NOT NULL CHECK (arg ~ '^[A-Za-z_][A-Za-z0-9_]{0,127}$'),
    variable        text        NOT NULL CHECK (variable ~ '^[A-Z_][A-Z0-9_]{0,127}$'),
    confirmed_by    uuid        REFERENCES users (id) ON DELETE SET NULL,
    confirmed_at    timestamptz NOT NULL,
    PRIMARY KEY (environment_id, arg, variable)
);
