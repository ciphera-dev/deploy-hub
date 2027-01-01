//! Etat local de l'agent (SQLite, `/var/lib/ciphera-agent/state.db`) :
//! deploiements en cours (port expose, deploiement servi par service),
//! ensembles Compose des builds et images deja tirees par service. Il survit aux
//! redemarrages de l'agent ; c'est lui que la reconciliation renvoie au plan
//! de controle a chaque reconnexion.
//!
//! Acces synchrones et courts (base locale) sous un verrou ; fichier en 0600.

use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use proto::{AgentState, DeploymentOutcome, ImageRef, RunningDeployment, Stage, StageStatus};
use rusqlite::{Connection, params};
use shared::databases::Engine;
use shared::ids::{DatabaseId, DeploymentId, EnvironmentId, ProjectId, ServiceId};

use crate::docker::ContainerId;

const SCHEMA_VERSION: i64 = 10;

/// Tables de la version 1 (Task 19).
const SCHEMA_V1: &str = "
CREATE TABLE IF NOT EXISTS deployments (
    deployment_id TEXT PRIMARY KEY,
    service_id    TEXT NOT NULL,
    image         TEXT NOT NULL,
    container_id  TEXT NOT NULL,
    healthy       INTEGER NOT NULL DEFAULT 0 CHECK (healthy IN (0, 1)),
    updated_at    INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS images (
    service_id TEXT NOT NULL,
    image      TEXT NOT NULL,
    pulled_at  INTEGER NOT NULL,
    PRIMARY KEY (service_id, image)
);
";

/// Version 2 : port expose et deploiement servi par service (un seul,
/// index unique partiel), ensembles Compose par deploiement.
const MIGRATE_V2: &str = "
ALTER TABLE deployments ADD COLUMN port INTEGER CHECK (port BETWEEN 1 AND 65535);
ALTER TABLE deployments ADD COLUMN serving INTEGER NOT NULL DEFAULT 0 CHECK (serving IN (0, 1));
CREATE UNIQUE INDEX IF NOT EXISTS deployments_serving ON deployments (service_id) WHERE serving = 1;
CREATE TABLE IF NOT EXISTS compose_bundles (
    deployment_id TEXT PRIMARY KEY,
    bundle        TEXT NOT NULL,
    created_at    INTEGER NOT NULL
);
";

/// Version 3 : issues definitives des builds et deploiements (rejeu
/// idempotent, reconciliation), garde bornee.
const MIGRATE_V3: &str = "
CREATE TABLE IF NOT EXISTS outcomes (
    deployment_id TEXT PRIMARY KEY,
    outcome       TEXT NOT NULL,
    recorded_at   INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS outcomes_recent ON outcomes (recorded_at);
";

/// Version 4 : projet du deploiement (les actions du cycle de vie ne
/// s'etendent qu'a ce projet). Vide pour un deploiement plus ancien.
const MIGRATE_V4: &str = "
ALTER TABLE deployments ADD COLUMN project_id TEXT;
";

/// Version 5 : derniere valeur lue de l'utilisateur effectif (`runs_as_root`),
/// gardee quand `inspect` echoue.
const MIGRATE_V5: &str = "
ALTER TABLE deployments ADD COLUMN runs_as_root INTEGER NOT NULL DEFAULT 0 CHECK (runs_as_root IN (0, 1));
";

/// Version 6 : services Compose nouveaux lances par un deploiement pas encore
/// servi (retires au demarrage si l'agent s'est arrete avant son issue), et
/// services non exposes de l'ensemble de chaque deploiement Compose bascule
/// (jamais retires tant que ce deploiement est servi).
const MIGRATE_V6: &str = "
CREATE TABLE IF NOT EXISTS compose_created (
    deployment_id TEXT NOT NULL,
    project_id    TEXT NOT NULL,
    stable        TEXT NOT NULL,
    service       TEXT NOT NULL,
    PRIMARY KEY (deployment_id, service)
);
CREATE TABLE IF NOT EXISTS compose_serving (
    deployment_id TEXT NOT NULL,
    stable        TEXT NOT NULL,
    service       TEXT NOT NULL,
    PRIMARY KEY (deployment_id, stable, service)
);
";

/// Version 7 : services Compose deja en place mis a jour par un deploiement
/// pas encore servi. Noms seuls : leur configuration d'avant (restauree en
/// cas d'echec) reste en memoire, jamais ecrite ; si l'agent s'arrete avant
/// l'issue, le demarrage suivant met le deploiement en echec.
const MIGRATE_V7: &str = "
CREATE TABLE IF NOT EXISTS compose_updated (
    deployment_id TEXT NOT NULL,
    stable        TEXT NOT NULL,
    service       TEXT NOT NULL,
    PRIMARY KEY (deployment_id, service)
);
";

/// Version 8 : environnement du deploiement (retrait d'un environnement,
/// `RemoveEnvironment`). Vide pour un deploiement plus ancien.
const MIGRATE_V8: &str = "
ALTER TABLE deployments ADD COLUMN environment_id TEXT;
";

/// Version 9 : bases managees de ce noeud (moteur, image, empreinte de la
/// spec du conteneur). Jamais un mot de passe : ils ne vivent qu'en memoire
/// et reviennent a chaque `EnsureDatabase`.
const MIGRATE_V9: &str = "
CREATE TABLE IF NOT EXISTS databases (
    database_id TEXT PRIMARY KEY,
    engine      TEXT NOT NULL,
    image       TEXT NOT NULL,
    spec_hash   TEXT NOT NULL,
    updated_at  INTEGER NOT NULL
);
";

/// Version 10 : operations sur les bases (`DatabaseOp` : rotation,
/// redemarrage) pour le rejeu d'un meme `op_id` : tentee (`ok` NULL :
/// instruction partie, issue inconnue) ou issue definitive. Marques des
/// bases : secrets a redeposer (`secrets_stale`), exec peut-etre encore en
/// cours (`stale_exec`). Jamais un mot de passe : un resultat et un message
/// de la liste fixe.
const MIGRATE_V10: &str = "
CREATE TABLE IF NOT EXISTS database_ops_done (
    op_id   TEXT PRIMARY KEY,
    ok      INTEGER CHECK (ok IN (0, 1)),
    message TEXT,
    at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS database_ops_done_recent ON database_ops_done (at);
";

/// Colonnes des marques de la version 10, ajoutees a `databases` si elles
/// manquent (la table a pu etre creee par une version plus recente).
const MIGRATE_V10_COLUMNS: [(&str, &str); 2] = [
    (
        "secrets_stale",
        "ALTER TABLE databases ADD COLUMN secrets_stale INTEGER NOT NULL DEFAULT 0 \
         CHECK (secrets_stale IN (0, 1))",
    ),
    (
        "stale_exec",
        "ALTER TABLE databases ADD COLUMN stale_exec INTEGER NOT NULL DEFAULT 0 \
         CHECK (stale_exec IN (0, 1))",
    ),
];

/// Operations des bases gardees au plus (`database_ops_done`).
pub const MAX_DATABASE_OPS_DONE: i64 = 500;
/// Duree de garde d'une operation des bases (30 jours).
pub const DATABASE_OPS_DONE_RETENTION_SECS: i64 = 30 * 24 * 3600;

/// Operation enregistree sur une base.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatabaseOpDone {
    /// Issue definitive ; `None` : instruction deja partie une fois, issue
    /// inconnue (jamais accusee).
    pub ok: Option<bool>,
    /// Message de la liste fixe de l'agent (`database::messages`).
    pub message: Option<String>,
}

/// Marques persistantes d'une base (survivent a un redemarrage de l'agent).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DatabaseMarks {
    /// Fichiers secrets en retard sur le mot de passe applique : a
    /// redeposer au prochain `EnsureDatabase`, meme conteneur en marche.
    pub secrets_stale: bool,
    /// Un exec de rotation a peut-etre survecu a son delai : a tuer (par un
    /// redemarrage) avant toute instruction.
    pub stale_exec: bool,
}

/// Base managee enregistree (sans aucun secret).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatabaseRecord {
    pub database_id: DatabaseId,
    pub engine: Engine,
    pub image: String,
    /// Empreinte de la spec du conteneur (`ContainerSpec::fingerprint`).
    pub spec_hash: String,
}

#[derive(Debug)]
pub enum StateError {
    Sqlite(rusqlite::Error),
    /// Valeur illisible en base (identifiant invalide).
    Corrupt(&'static str),
    /// Base creee par une version plus recente de l'agent.
    NewerSchema(i64),
    Io(std::io::Error),
    /// Deploiement absent de l'etat local.
    UnknownDeployment(DeploymentId),
}

impl fmt::Display for StateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sqlite(e) => write!(f, "etat local (SQLite) : {e}"),
            Self::Corrupt(what) => write!(f, "etat local : {what} illisible"),
            Self::NewerSchema(v) => write!(
                f,
                "etat local en version {v}, plus recente que celle de l'agent ({SCHEMA_VERSION})"
            ),
            Self::Io(e) => write!(f, "etat local : {e}"),
            Self::UnknownDeployment(id) => write!(f, "etat local : deploiement {id} inconnu"),
        }
    }
}

impl std::error::Error for StateError {}

impl From<rusqlite::Error> for StateError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
    }
}

/// Deploiement enregistre, son conteneur et son port expose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeploymentRecord {
    pub deployment: RunningDeployment,
    pub container: ContainerId,
    pub port: Option<u16>,
    /// Projet du deploiement, tel que le plan de controle l'a donne au
    /// `Deploy` (jamais lu d'une etiquette de conteneur). `None` : etat
    /// ecrit avant que l'agent ne le garde.
    pub project: Option<ProjectId>,
    /// Environnement du deploiement, tel que le plan de controle l'a donne
    /// au `Deploy`. `None` : `Deploy` sans environnement, ou etat ecrit
    /// avant que l'agent ne le garde.
    pub environment: Option<EnvironmentId>,
}

#[derive(Clone)]
pub struct StateDb {
    conn: Arc<Mutex<Connection>>,
}

impl fmt::Debug for StateDb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StateDb").finish_non_exhaustive()
    }
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

impl StateDb {
    /// Ouvre (ou cree) la base et son schema.
    pub fn open(path: &Path) -> Result<Self, StateError> {
        let conn = Connection::open(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .map_err(StateError::Io)?;
        }
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(StateError::NewerSchema(version));
        }
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(SCHEMA_V1)?;
        if version < 2 {
            tx.execute_batch(MIGRATE_V2)?;
        }
        if version < 3 {
            tx.execute_batch(MIGRATE_V3)?;
        }
        if version < 4 {
            tx.execute_batch(MIGRATE_V4)?;
        }
        if version < 5 {
            tx.execute_batch(MIGRATE_V5)?;
        }
        if version < 6 {
            tx.execute_batch(MIGRATE_V6)?;
        }
        if version < 7 {
            tx.execute_batch(MIGRATE_V7)?;
        }
        if version < 8 {
            tx.execute_batch(MIGRATE_V8)?;
        }
        if version < 9 {
            tx.execute_batch(MIGRATE_V9)?;
        }
        if version < 10 {
            tx.execute_batch(MIGRATE_V10)?;
            for (column, add) in MIGRATE_V10_COLUMNS {
                let present: bool = tx.query_row(
                    "SELECT count(*) > 0 FROM pragma_table_info('databases') WHERE name = ?1",
                    params![column],
                    |r| r.get(0),
                )?;
                if !present {
                    tx.execute_batch(add)?;
                }
            }
        }
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        // Une requete qui panique ne laisse pas la connexion incoherente
        // (chaque ecriture est une instruction).
        self.conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Enregistre (ou remplace) une base managee.
    pub fn put_database(&self, r: &DatabaseRecord) -> Result<(), StateError> {
        self.conn().execute(
            "INSERT INTO databases (database_id, engine, image, spec_hash, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (database_id) DO UPDATE SET
               engine = excluded.engine, image = excluded.image,
               spec_hash = excluded.spec_hash, updated_at = excluded.updated_at",
            params![
                r.database_id.to_string(),
                r.engine.as_str(),
                r.image,
                r.spec_hash,
                now_secs()
            ],
        )?;
        Ok(())
    }

    /// Oublie une base ; `true` si elle etait enregistree.
    pub fn remove_database(&self, id: DatabaseId) -> Result<bool, StateError> {
        let n = self.conn().execute(
            "DELETE FROM databases WHERE database_id = ?1",
            params![id.to_string()],
        )?;
        Ok(n > 0)
    }

    /// Bases managees enregistrees.
    pub fn databases(&self) -> Result<Vec<DatabaseRecord>, StateError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT database_id, engine, image, spec_hash FROM databases ORDER BY database_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, engine, image, spec_hash) = row?;
            out.push(DatabaseRecord {
                database_id: id.parse().map_err(|_| StateError::Corrupt("base"))?,
                engine: Engine::parse(&engine).ok_or(StateError::Corrupt("moteur de base"))?,
                image,
                spec_hash,
            });
        }
        Ok(out)
    }

    /// Enregistre l'issue definitive de l'operation `op_id` (la premiere
    /// fait foi ; remplace seulement une tentative), puis applique la garde :
    /// 30 jours, `MAX_DATABASE_OPS_DONE` lignes au plus.
    pub fn put_database_op_done(
        &self,
        op_id: uuid::Uuid,
        ok: bool,
        message: Option<&str>,
    ) -> Result<(), StateError> {
        self.put_database_op_at(op_id, Some(ok), message, now_secs())
    }

    /// Note que l'instruction de l'operation `op_id` part (issue encore
    /// inconnue) ; sans effet si l'operation est deja enregistree.
    pub fn mark_database_op_attempted(&self, op_id: uuid::Uuid) -> Result<(), StateError> {
        self.put_database_op_at(op_id, None, None, now_secs())
    }

    /// Comme `put_database_op_done`, a l'instant `at` (tests de la garde).
    pub fn put_database_op_done_at(
        &self,
        op_id: uuid::Uuid,
        ok: bool,
        message: Option<&str>,
        at: i64,
    ) -> Result<(), StateError> {
        self.put_database_op_at(op_id, Some(ok), message, at)
    }

    fn put_database_op_at(
        &self,
        op_id: uuid::Uuid,
        ok: Option<bool>,
        message: Option<&str>,
        at: i64,
    ) -> Result<(), StateError> {
        let conn = self.conn();
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO database_ops_done (op_id, ok, message, at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (op_id) DO UPDATE SET
               ok = excluded.ok, message = excluded.message, at = excluded.at
             WHERE database_ops_done.ok IS NULL AND excluded.ok IS NOT NULL",
            params![op_id.to_string(), ok, message, at],
        )?;
        tx.execute(
            "DELETE FROM database_ops_done WHERE at < ?1",
            params![
                now_secs()
                    .max(at)
                    .saturating_sub(DATABASE_OPS_DONE_RETENTION_SECS)
            ],
        )?;
        tx.execute(
            "DELETE FROM database_ops_done WHERE rowid NOT IN (
                 SELECT rowid FROM database_ops_done ORDER BY at DESC, rowid DESC LIMIT ?1)",
            params![MAX_DATABASE_OPS_DONE],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Marques de la base `id` (toutes levees si elle n'est pas
    /// enregistree).
    pub fn database_marks(&self, id: DatabaseId) -> Result<DatabaseMarks, StateError> {
        self.conn()
            .query_row(
                "SELECT secrets_stale, stale_exec FROM databases WHERE database_id = ?1",
                params![id.to_string()],
                |r| {
                    Ok(DatabaseMarks {
                        secrets_stale: r.get(0)?,
                        stale_exec: r.get(1)?,
                    })
                },
            )
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(DatabaseMarks::default()),
                e => Err(e.into()),
            })
    }

    /// Pose ou leve la marque `secrets_stale` ; `false` si la base n'est pas
    /// enregistree.
    pub fn set_secrets_stale(&self, id: DatabaseId, stale: bool) -> Result<bool, StateError> {
        let n = self.conn().execute(
            "UPDATE databases SET secrets_stale = ?2 WHERE database_id = ?1",
            params![id.to_string(), stale],
        )?;
        Ok(n > 0)
    }

    /// Pose ou leve la marque `stale_exec` ; `false` si la base n'est pas
    /// enregistree.
    pub fn set_stale_exec(&self, id: DatabaseId, stale: bool) -> Result<bool, StateError> {
        let n = self.conn().execute(
            "UPDATE databases SET stale_exec = ?2 WHERE database_id = ?1",
            params![id.to_string(), stale],
        )?;
        Ok(n > 0)
    }

    /// Issue enregistree de l'operation `op_id`.
    pub fn database_op_done(
        &self,
        op_id: uuid::Uuid,
    ) -> Result<Option<DatabaseOpDone>, StateError> {
        self.conn()
            .query_row(
                "SELECT ok, message FROM database_ops_done WHERE op_id = ?1",
                params![op_id.to_string()],
                |r| {
                    Ok(DatabaseOpDone {
                        ok: r.get(0)?,
                        message: r.get(1)?,
                    })
                },
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                e => Err(e.into()),
            })
    }

    /// Enregistre (ou remplace) un deploiement en cours, sans port.
    pub fn put_deployment(
        &self,
        d: &RunningDeployment,
        container: &ContainerId,
    ) -> Result<(), StateError> {
        self.put_record(&DeploymentRecord {
            deployment: d.clone(),
            container: container.clone(),
            port: None,
            project: None,
            environment: None,
        })
    }

    /// Enregistre (ou remplace) un deploiement en cours.
    pub fn put_record(&self, r: &DeploymentRecord) -> Result<(), StateError> {
        let d = &r.deployment;
        self.conn().execute(
            "INSERT INTO deployments
               (deployment_id, service_id, image, container_id, healthy, port, serving, updated_at,
                project_id, runs_as_root, environment_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT (deployment_id) DO UPDATE SET
               service_id = excluded.service_id, image = excluded.image,
               container_id = excluded.container_id, healthy = excluded.healthy,
               port = excluded.port, serving = excluded.serving,
               updated_at = excluded.updated_at, project_id = excluded.project_id,
               runs_as_root = excluded.runs_as_root,
               environment_id = excluded.environment_id",
            params![
                d.deployment_id.to_string(),
                d.service_id.to_string(),
                d.image.0,
                r.container.0,
                d.healthy,
                r.port,
                d.serving,
                now_secs(),
                r.project.map(|p| p.to_string()),
                d.runs_as_root,
                r.environment.map(|e| e.to_string())
            ],
        )?;
        Ok(())
    }

    pub fn set_healthy(&self, id: DeploymentId, healthy: bool) -> Result<(), StateError> {
        self.conn().execute(
            "UPDATE deployments SET healthy = ?2, updated_at = ?3 WHERE deployment_id = ?1",
            params![id.to_string(), healthy, now_secs()],
        )?;
        Ok(())
    }

    pub fn set_runs_as_root(&self, id: DeploymentId, root: bool) -> Result<(), StateError> {
        self.conn().execute(
            "UPDATE deployments SET runs_as_root = ?2 WHERE deployment_id = ?1",
            params![id.to_string(), root],
        )?;
        Ok(())
    }

    /// `true` si le deploiement etait enregistre.
    pub fn remove_deployment(&self, id: DeploymentId) -> Result<bool, StateError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let n = tx.execute(
            "DELETE FROM deployments WHERE deployment_id = ?1",
            params![id.to_string()],
        )?;
        tx.execute(
            "DELETE FROM compose_serving WHERE deployment_id = ?1",
            params![id.to_string()],
        )?;
        tx.commit()?;
        Ok(n > 0)
    }

    /// Le service non expose `service` du projet Compose stable `stable`
    /// fait partie de l'ensemble d'un deploiement servi.
    pub fn compose_service_served(&self, stable: &str, service: &str) -> Result<bool, StateError> {
        let n: i64 = self.conn().query_row(
            "SELECT count(*) FROM compose_serving c
             JOIN deployments d ON d.deployment_id = c.deployment_id
             WHERE d.serving = 1 AND c.stable = ?1 AND c.service = ?2",
            params![stable, service],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    pub fn deployments(&self) -> Result<Vec<DeploymentRecord>, StateError> {
        self.select("", &[])
    }

    /// Un deploiement enregistre.
    pub fn record(&self, id: DeploymentId) -> Result<Option<DeploymentRecord>, StateError> {
        Ok(self
            .select("WHERE deployment_id = ?1", &[&id.to_string()])?
            .pop())
    }

    /// Deploiements servis (un au plus par service).
    pub fn serving(&self) -> Result<Vec<DeploymentRecord>, StateError> {
        self.select("WHERE serving = 1", &[])
    }

    fn select(
        &self,
        filter: &str,
        args: &[&dyn rusqlite::ToSql],
    ) -> Result<Vec<DeploymentRecord>, StateError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT deployment_id, service_id, image, container_id, healthy, port, serving,
                    project_id, runs_as_root, environment_id
             FROM deployments {filter} ORDER BY deployment_id"
        ))?;
        let rows = stmt.query_map(args, |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, bool>(4)?,
                r.get::<_, Option<u16>>(5)?,
                r.get::<_, bool>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, bool>(8)?,
                r.get::<_, Option<String>>(9)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (
                deployment_id,
                service_id,
                image,
                container,
                healthy,
                port,
                serving,
                project,
                runs_as_root,
                environment,
            ) = row?;
            out.push(DeploymentRecord {
                deployment: RunningDeployment {
                    deployment_id: deployment_id
                        .parse()
                        .map_err(|_| StateError::Corrupt("deployment_id"))?,
                    service_id: service_id
                        .parse()
                        .map_err(|_| StateError::Corrupt("service_id"))?,
                    image: ImageRef(image),
                    healthy,
                    serving,
                    runs_as_root,
                },
                container: ContainerId(container),
                port,
                project: project
                    .map(|p| p.parse().map_err(|_| StateError::Corrupt("project_id")))
                    .transpose()?,
                environment: environment
                    .map(|e| e.parse().map_err(|_| StateError::Corrupt("environment_id")))
                    .transpose()?,
            });
        }
        Ok(out)
    }

    /// Fait de `id` le deploiement servi de son service ; renvoie celui qui
    /// l'etait avant (`None` s'il n'y en avait pas ou si c'etait deja `id`).
    pub fn set_serving(&self, id: DeploymentId) -> Result<Option<DeploymentId>, StateError> {
        self.set_serving_compose(id, None)
    }

    /// Comme [`StateDb::set_serving`] ; pour un deploiement Compose,
    /// `compose` donne son projet Compose stable et ses services non
    /// exposes : dans la meme transaction, ils sont notes comme ensemble de
    /// `id`, et toute note « service nouveau » qui les vise (de n'importe
    /// quel deploiement) est oubliee.
    pub fn set_serving_compose(
        &self,
        id: DeploymentId,
        compose: Option<(&str, &[String])>,
    ) -> Result<Option<DeploymentId>, StateError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let key = id.to_string();
        let service: String = tx
            .query_row(
                "SELECT service_id FROM deployments WHERE deployment_id = ?1",
                params![key],
                |r| r.get(0),
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => StateError::UnknownDeployment(id),
                e => StateError::Sqlite(e),
            })?;
        let previous: Option<String> = tx
            .query_row(
                "SELECT deployment_id FROM deployments WHERE service_id = ?1 AND serving = 1",
                params![service],
                |r| r.get(0),
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                e => Err(e),
            })?;
        tx.execute(
            "UPDATE deployments SET serving = 0, updated_at = ?2
             WHERE service_id = ?1 AND serving = 1",
            params![service, now_secs()],
        )?;
        tx.execute(
            "UPDATE deployments SET serving = 1, updated_at = ?2 WHERE deployment_id = ?1",
            params![key, now_secs()],
        )?;
        if let Some((stable, services)) = compose {
            tx.execute(
                "DELETE FROM compose_created WHERE deployment_id = ?1",
                params![key],
            )?;
            tx.execute(
                "DELETE FROM compose_updated WHERE deployment_id = ?1",
                params![key],
            )?;
            for service in services {
                tx.execute(
                    "DELETE FROM compose_created WHERE stable = ?1 AND service = ?2",
                    params![stable, service],
                )?;
                tx.execute(
                    "DELETE FROM compose_updated WHERE stable = ?1 AND service = ?2",
                    params![stable, service],
                )?;
                tx.execute(
                    "INSERT OR IGNORE INTO compose_serving (deployment_id, stable, service)
                     VALUES (?1, ?2, ?3)",
                    params![key, stable, service],
                )?;
            }
        }
        tx.commit()?;
        previous
            .filter(|p| *p != key)
            .map(|p| p.parse().map_err(|_| StateError::Corrupt("deployment_id")))
            .transpose()
    }

    /// `id` n'est plus servi (retire ou arrete).
    pub fn clear_serving(&self, id: DeploymentId) -> Result<(), StateError> {
        self.conn().execute(
            "UPDATE deployments SET serving = 0, updated_at = ?2 WHERE deployment_id = ?1",
            params![id.to_string(), now_secs()],
        )?;
        Ok(())
    }

    /// Ensemble Compose (JSON) produit par le build d'un deploiement.
    pub fn put_bundle(&self, id: DeploymentId, bundle: &str) -> Result<(), StateError> {
        self.conn().execute(
            "INSERT OR REPLACE INTO compose_bundles (deployment_id, bundle, created_at)
             VALUES (?1, ?2, ?3)",
            params![id.to_string(), bundle, now_secs()],
        )?;
        Ok(())
    }

    pub fn bundle(&self, id: DeploymentId) -> Result<Option<String>, StateError> {
        self.conn()
            .query_row(
                "SELECT bundle FROM compose_bundles WHERE deployment_id = ?1",
                params![id.to_string()],
                |r| r.get(0),
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                e => Err(StateError::Sqlite(e)),
            })
    }

    /// Deploiements dont un ensemble Compose est enregistre.
    pub fn bundle_ids(&self) -> Result<Vec<DeploymentId>, StateError> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT deployment_id FROM compose_bundles")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(
                row?.parse::<DeploymentId>()
                    .map_err(|_| StateError::Corrupt("identifiant de deploiement"))?,
            );
        }
        Ok(out)
    }

    /// Service Compose nouveau `service` (projet Compose stable `stable`)
    /// lance par le deploiement `id`, pas encore servi.
    pub fn put_compose_created(
        &self,
        id: DeploymentId,
        project: ProjectId,
        stable: &str,
        service: &str,
    ) -> Result<(), StateError> {
        self.conn().execute(
            "INSERT OR REPLACE INTO compose_created (deployment_id, project_id, stable, service)
             VALUES (?1, ?2, ?3, ?4)",
            params![id.to_string(), project.to_string(), stable, service],
        )?;
        Ok(())
    }

    /// Services Compose nouveaux gardes : deploiement, projet, projet
    /// Compose stable, service.
    pub fn compose_created(
        &self,
    ) -> Result<Vec<(DeploymentId, ProjectId, String, String)>, StateError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT deployment_id, project_id, stable, service FROM compose_created
             ORDER BY deployment_id, service",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, project, stable, service) = row?;
            let id = id
                .parse::<DeploymentId>()
                .map_err(|_| StateError::Corrupt("identifiant de deploiement"))?;
            let project = project
                .parse::<ProjectId>()
                .map_err(|_| StateError::Corrupt("identifiant de projet"))?;
            out.push((id, project, stable, service));
        }
        Ok(out)
    }

    /// Oublie le service Compose nouveau `service` du deploiement `id`, ou
    /// tous ceux du deploiement si `service` est `None`.
    pub fn remove_compose_created(
        &self,
        id: DeploymentId,
        service: Option<&str>,
    ) -> Result<(), StateError> {
        match service {
            Some(s) => self.conn().execute(
                "DELETE FROM compose_created WHERE deployment_id = ?1 AND service = ?2",
                params![id.to_string(), s],
            )?,
            None => self.conn().execute(
                "DELETE FROM compose_created WHERE deployment_id = ?1",
                params![id.to_string()],
            )?,
        };
        Ok(())
    }

    /// Deploiements servis dont l'ensemble comprend un service du projet
    /// Compose stable `stable`, tries.
    pub fn compose_serving_deployments(
        &self,
        stable: &str,
    ) -> Result<Vec<DeploymentId>, StateError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT DISTINCT c.deployment_id FROM compose_serving c
             JOIN deployments d ON d.deployment_id = c.deployment_id
             WHERE d.serving = 1 AND c.stable = ?1
             ORDER BY c.deployment_id",
        )?;
        let rows = stmt.query_map(params![stable], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(
                row?.parse::<DeploymentId>()
                    .map_err(|_| StateError::Corrupt("identifiant de deploiement"))?,
            );
        }
        Ok(out)
    }

    /// Service Compose deja en place `service` (projet Compose stable
    /// `stable`) mis a jour par le deploiement `id`, pas encore servi.
    pub fn put_compose_updated(
        &self,
        id: DeploymentId,
        stable: &str,
        service: &str,
    ) -> Result<(), StateError> {
        self.conn().execute(
            "INSERT OR REPLACE INTO compose_updated (deployment_id, stable, service)
             VALUES (?1, ?2, ?3)",
            params![id.to_string(), stable, service],
        )?;
        Ok(())
    }

    /// Services Compose mis a jour gardes : deploiement, projet Compose
    /// stable, service.
    pub fn compose_updated(&self) -> Result<Vec<(DeploymentId, String, String)>, StateError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT deployment_id, stable, service FROM compose_updated
             ORDER BY deployment_id, service",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, stable, service) = row?;
            let id = id
                .parse::<DeploymentId>()
                .map_err(|_| StateError::Corrupt("identifiant de deploiement"))?;
            out.push((id, stable, service));
        }
        Ok(out)
    }

    /// Oublie le service Compose mis a jour `service` du deploiement `id`,
    /// ou tous ceux du deploiement si `service` est `None`.
    pub fn remove_compose_updated(
        &self,
        id: DeploymentId,
        service: Option<&str>,
    ) -> Result<(), StateError> {
        match service {
            Some(s) => self.conn().execute(
                "DELETE FROM compose_updated WHERE deployment_id = ?1 AND service = ?2",
                params![id.to_string(), s],
            )?,
            None => self.conn().execute(
                "DELETE FROM compose_updated WHERE deployment_id = ?1",
                params![id.to_string()],
            )?,
        };
        Ok(())
    }

    /// `true` si un ensemble etait enregistre.
    pub fn remove_bundle(&self, id: DeploymentId) -> Result<bool, StateError> {
        let n = self.conn().execute(
            "DELETE FROM compose_bundles WHERE deployment_id = ?1",
            params![id.to_string()],
        )?;
        Ok(n > 0)
    }

    /// Deploiements en cours, tels qu'envoyes dans `State`.
    pub fn running(&self) -> Result<Vec<RunningDeployment>, StateError> {
        Ok(self
            .deployments()?
            .into_iter()
            .map(|r| r.deployment)
            .collect())
    }

    /// Note qu'une image a ete tiree pour un service (retour arriere).
    pub fn record_image(&self, service: ServiceId, image: &ImageRef) -> Result<(), StateError> {
        // REPLACE donne un nouveau rowid : departage deux images de la meme seconde.
        self.conn().execute(
            "INSERT OR REPLACE INTO images (service_id, image, pulled_at) VALUES (?1, ?2, ?3)",
            params![service.to_string(), image.0, now_secs()],
        )?;
        Ok(())
    }

    /// Images tirees pour un service, la plus recente d'abord.
    pub fn images(&self, service: ServiceId) -> Result<Vec<ImageRef>, StateError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT image FROM images WHERE service_id = ?1 ORDER BY pulled_at DESC, rowid DESC",
        )?;
        let rows = stmt.query_map(params![service.to_string()], |r| r.get::<_, String>(0))?;
        rows.map(|r| r.map(ImageRef).map_err(StateError::from))
            .collect()
    }
    /// Enregistre l'issue definitive de `id`, le message d'echec coupe a
    /// `AgentState::MAX_OUTCOME_MESSAGE` octets ; puis applique la garde
    /// (30 jours, `AgentState::MAX_OUTCOMES`). Remplace une reussite
    /// precedente (build conclu, puis deploiement), jamais un echec ni une
    /// annulation (la premiere issue definitive fait foi).
    pub fn put_outcome(
        &self,
        id: DeploymentId,
        stage: Stage,
        status: &StageStatus,
    ) -> Result<(), StateError> {
        self.put_outcome_at(id, stage, status, now_secs())
    }

    /// Comme `put_outcome`, mais remplace aussi une issue `Failed` ou
    /// `Cancelled` deja gardee. Reserve aux restaurations de services
    /// Compose qui n'ont pas pu se faire : ce message ne doit jamais etre
    /// masque par une issue anterieure.
    pub fn put_outcome_forced(
        &self,
        id: DeploymentId,
        stage: Stage,
        status: &StageStatus,
    ) -> Result<(), StateError> {
        self.write_outcome(id, stage, status, now_secs(), true)
    }

    /// `put_outcome` a l'instant `at` (secondes Unix ; tests de la garde).
    pub fn put_outcome_at(
        &self,
        id: DeploymentId,
        stage: Stage,
        status: &StageStatus,
        at: i64,
    ) -> Result<(), StateError> {
        self.write_outcome(id, stage, status, at, false)
    }

    fn write_outcome(
        &self,
        id: DeploymentId,
        stage: Stage,
        status: &StageStatus,
        at: i64,
        force: bool,
    ) -> Result<(), StateError> {
        let status = match status {
            StageStatus::Failed { message } => StageStatus::Failed {
                message: truncate_utf8(message, AgentState::MAX_OUTCOME_MESSAGE).to_string(),
            },
            other => other.clone(),
        };
        let text =
            serde_json::to_string(&(stage, status)).map_err(|_| StateError::Corrupt("issue"))?;
        let retention = i64::try_from(AgentState::OUTCOME_RETENTION_SECS).unwrap_or(i64::MAX);
        let keep = i64::try_from(AgentState::MAX_OUTCOMES).unwrap_or(i64::MAX);
        let conn = self.conn();
        let tx = conn.unchecked_transaction()?;
        let previous: Option<String> = tx
            .query_row(
                "SELECT outcome FROM outcomes WHERE deployment_id = ?1",
                params![id.to_string()],
                |r| r.get(0),
            )
            .map(Some)
            .or_else(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => Ok(None),
                e => Err(e),
            })?;
        if !force
            && let Some(text) = previous
            && let Ok(old) = parse_outcome(id, &text)
            && matches!(
                old.status,
                StageStatus::Failed { .. } | StageStatus::Cancelled
            )
        {
            return Ok(());
        }
        tx.execute(
            "INSERT OR REPLACE INTO outcomes (deployment_id, outcome, recorded_at)
             VALUES (?1, ?2, ?3)",
            params![id.to_string(), text, at],
        )?;
        tx.execute(
            "DELETE FROM outcomes WHERE recorded_at < ?1",
            params![now_secs().max(at).saturating_sub(retention)],
        )?;
        tx.execute(
            "DELETE FROM outcomes WHERE rowid NOT IN (
                 SELECT rowid FROM outcomes ORDER BY recorded_at DESC, rowid DESC LIMIT ?1)",
            params![keep],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Issue definitive enregistree pour `id`.
    pub fn outcome(&self, id: DeploymentId) -> Result<Option<DeploymentOutcome>, StateError> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT outcome FROM outcomes WHERE deployment_id = ?1")?;
        let mut rows = stmt.query(params![id.to_string()])?;
        match rows.next()? {
            Some(row) => Ok(Some(parse_outcome(id, &row.get::<_, String>(0)?)?)),
            None => Ok(None),
        }
    }

    /// Issues gardees, la plus recente d'abord.
    pub fn outcomes(&self) -> Result<Vec<DeploymentOutcome>, StateError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT deployment_id, outcome FROM outcomes ORDER BY recorded_at DESC, rowid DESC",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            let (id, text) = row?;
            let id = id
                .parse::<DeploymentId>()
                .map_err(|_| StateError::Corrupt("identifiant de deploiement"))?;
            out.push(parse_outcome(id, &text)?);
        }
        Ok(out)
    }

    /// Oublie l'issue de `id` (deploiement retire).
    pub fn remove_outcome(&self, id: DeploymentId) -> Result<(), StateError> {
        self.conn().execute(
            "DELETE FROM outcomes WHERE deployment_id = ?1",
            params![id.to_string()],
        )?;
        Ok(())
    }
}

fn parse_outcome(id: DeploymentId, text: &str) -> Result<DeploymentOutcome, StateError> {
    let (stage, status): (Stage, StageStatus) =
        serde_json::from_str(text).map_err(|_| StateError::Corrupt("issue"))?;
    Ok(DeploymentOutcome {
        deployment_id: id,
        stage,
        status,
    })
}

/// `s` coupe a `max` octets au plus, sur une limite de caractere.
fn truncate_utf8(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}
