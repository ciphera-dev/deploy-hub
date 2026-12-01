-- Page Monitoring (v0.1.2).
--
-- 1. Autres conteneurs des projets Compose servis (postgres, redis...),
--    remontes par l'agent avec chaque mesure (`NodeMetrics.components`).
--    Gardes 24 h comme les autres mesures brutes, sans agregat horaire.
-- 2. Debit reseau moyen de chaque heure (octets par seconde), calcule par
--    l'agregation a partir des compteurs cumules des mesures brutes
--    (remise a zero au redemarrage du serveur ecartee). Sans valeur : heure
--    agregee avant cette migration, ou aucune paire de mesures exploitable.

CREATE TABLE component_metrics_raw (
    server_id        uuid        NOT NULL REFERENCES servers (id) ON DELETE CASCADE,
    deployment_id    uuid        NOT NULL,
    service_id       uuid        NOT NULL,
    -- Nom du service dans le fichier Compose.
    name             text        NOT NULL CHECK (char_length(name) BETWEEN 1 AND 128),
    at               timestamptz NOT NULL,
    -- Absents : consommation non lue a temps par l'agent (mesure
    -- indisponible, jamais un faux 0).
    cpu_percent      real,
    mem_used_bytes   bigint,
    running          boolean     NOT NULL
);
CREATE INDEX component_metrics_raw_server_at ON component_metrics_raw (server_id, at DESC);
CREATE INDEX component_metrics_raw_at ON component_metrics_raw (at);

-- Lecture des conteneurs d'une mesure (serveur, instant).
CREATE INDEX container_metrics_raw_server_at ON container_metrics_raw (server_id, at DESC);

ALTER TABLE node_metrics_hourly
    ADD COLUMN net_rx_bps double precision,
    ADD COLUMN net_tx_bps double precision;
