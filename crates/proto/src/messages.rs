//! Messages du protocole (version `PROTO_VERSION`).
//!
//! Compatibilite : `Hello` est la premiere variante des deux enums et
//! `version` son premier champ, pour qu'un pair d'une autre version puisse
//! toujours lire le `Hello` (postcard encode la variante par son rang). Ne
//! jamais reordonner les variantes ni les champs d'une version publiee.

use std::fmt;
use std::net::SocketAddr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use shared::ids::{DeploymentId, EnvironmentId, ProjectId, ServerId, ServiceId};
use uuid::Uuid;
use zeroize::Zeroizing;

/// Codes d'erreur des messages `Error`, repris comme codes de fermeture de
/// la connexion QUIC.
pub mod error_code {
    /// Fermeture normale.
    pub const NONE: u32 = 0;
    /// Version du protocole non prise en charge.
    pub const VERSION_MISMATCH: u32 = 1;
    /// Agent inconnu, revoque, ou identite incoherente avec son certificat.
    pub const UNAUTHORIZED: u32 = 2;
    /// Message illisible ou inattendu a ce moment de l'echange.
    pub const PROTOCOL: u32 = 3;
    /// Erreur interne du pair.
    pub const INTERNAL: u32 = 4;
}

/// Reference d'image OCI (`registre/depot:tag` ou `@sha256:...`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageRef(pub String);

/// Ce que l'agent doit faire tourner pour un deploiement.
///
/// L'agent demarre le nouveau conteneur sur `ciphera-p-<project_id>`,
/// verifie sa sante, bascule les routes du service puis arrete l'ancien
/// deploiement du service apres le drainage. Un rollback est un nouveau
/// deploiement dont `image` (ou `compose.bundle`) est celle d'un
/// deploiement conserve.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DeploySpec {
    pub deployment_id: DeploymentId,
    pub service_id: ServiceId,
    /// Image a lancer (projet Compose : image du service expose, a titre
    /// indicatif ; l'ensemble vient de `compose.bundle`).
    pub image: ImageRef,
    /// Port ecoute par le conteneur sur le reseau du projet, s'il est
    /// expose (healthcheck HTTP et upstream du proxy).
    pub internal_port: Option<u16>,
    /// Projet : reseau `ciphera-p-<project_id>`.
    pub project_id: ProjectId,
    pub healthcheck: Healthcheck,
    /// Projet Compose : service expose et ensemble d'images a lancer.
    pub compose: Option<ComposeDeploy>,
    /// Nom du service : le conteneur est joignable sous l'alias
    /// `<nom>.internal` sur le reseau du projet (valide par l'agent ; sans
    /// valeur, aucun alias). Ajoute apres la v1 : champ de fin (une trame
    /// plus ancienne, sans lui, se lit avec `None`).
    #[serde(default)]
    pub service_name: Option<String>,
    /// Variables d'environnement du conteneur (projet puis globales, deja
    /// resolues), secrets dechiffres par le plan de controle juste avant
    /// l'envoi. L'agent ne les ecrit jamais (etat local, journaux, issues).
    /// Ajoute apres `service_name` : champ de fin (une trame plus ancienne,
    /// sans lui, se lit avec un environnement vide).
    #[serde(default)]
    pub env: Vec<EnvVar>,
    /// Environnement du deploiement. Ajoute apres `env` (v6) : champ de fin
    /// (une trame plus ancienne, sans lui, se lit avec `None`).
    #[serde(default)]
    pub environment_id: Option<EnvironmentId>,
    /// Utilisateur du conteneur (v6), sans valeur : celui de l'image. Ajoute
    /// apres `environment_id`.
    #[serde(default)]
    pub run_as: Option<String>,
    /// Systeme de fichiers racine en lecture seule (v6). Ajoute apres
    /// `run_as`, en dernier.
    #[serde(default)]
    pub read_only_rootfs: bool,
}

/// `DeploySpec::run_as` valide : `^[0-9]{1,10}(:[0-9]{1,10})?$` (uid, ou
/// uid:gid, numeriques). Point unique du plan de controle et de l'agent.
pub fn valid_run_as(run_as: &str) -> bool {
    let id = |s: &str| (1..=10).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    match run_as.split_once(':') {
        Some((uid, gid)) => id(uid) && id(gid),
        None => id(run_as),
    }
}

/// Une variable d'environnement d'un deploiement.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvVar {
    /// `^[A-Z_][A-Z0-9_]{0,127}$` (verifiee par l'agent).
    pub key: String,
    pub value: EnvValue,
}

/// Valeur d'une variable d'environnement, secrete ou non : effacee de la
/// memoire a sa liberation, masquee par `Debug`. Elle n'est serialisee que
/// dans la trame `proto` (lien QUIC + mTLS).
#[derive(Clone, PartialEq, Eq)]
pub struct EnvValue(Zeroizing<String>);

impl EnvValue {
    pub fn new(value: String) -> Self {
        Self(Zeroizing::new(value))
    }

    /// Valeur en clair : a ne passer qu'a l'environnement du conteneur.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for EnvValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EnvValue(<masque>)")
    }
}

impl Serialize for EnvValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for EnvValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self::new)
    }
}

/// Lecture de `DeploySpec`, comme `BuildSpec` : `service_name` puis `env`
/// absents (fin de la charge, trame d'un pair plus ancien) se lisent `None`
/// et vide ; toute autre erreur, et une fin de charge sur un autre champ,
/// restent des erreurs.
impl<'de> Deserialize<'de> for DeploySpec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::{Error, SeqAccess, Visitor};

        const FIELDS: &[&str] = &[
            "deployment_id",
            "service_id",
            "image",
            "internal_port",
            "project_id",
            "healthcheck",
            "compose",
            "service_name",
            "env",
            "environment_id",
            "run_as",
            "read_only_rootfs",
        ];
        const EXPECTING: &str = "un ordre de deploiement";

        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = DeploySpec;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str(EXPECTING)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<DeploySpec, A::Error> {
                fn next<'de, A: SeqAccess<'de>, T: Deserialize<'de>>(
                    seq: &mut A,
                    i: usize,
                ) -> Result<T, A::Error> {
                    seq.next_element()?
                        .ok_or_else(|| A::Error::invalid_length(i, &EXPECTING))
                }
                let deployment_id = next(&mut seq, 0)?;
                let service_id = next(&mut seq, 1)?;
                let image = next(&mut seq, 2)?;
                let internal_port = next(&mut seq, 3)?;
                let project_id = next(&mut seq, 4)?;
                let healthcheck = next(&mut seq, 5)?;
                let compose = next(&mut seq, 6)?;
                // Champs de fin : une fin de charge exactement avant l'un
                // d'eux arrete la lecture (les suivants sont absents aussi).
                let service_name = tail_option::<_, String>(&mut seq)?;
                let env = if service_name.is_present() {
                    tail_vec::<_, EnvVar>(&mut seq)?
                } else {
                    Tail::Absent
                };
                let environment_id = if env.is_present() {
                    tail_option::<_, EnvironmentId>(&mut seq)?
                } else {
                    Tail::Absent
                };
                let run_as = if environment_id.is_present() {
                    tail_option::<_, String>(&mut seq)?
                } else {
                    Tail::Absent
                };
                let read_only_rootfs = if run_as.is_present() {
                    tail_field::<_, bool>(&mut seq)?
                } else {
                    Tail::Absent
                };
                let service_name = service_name.into_value();
                let env = env.into_value();
                let environment_id = environment_id.into_value();
                let run_as = run_as.into_value();
                let read_only_rootfs = read_only_rootfs.into_value();
                Ok(DeploySpec {
                    deployment_id,
                    service_id,
                    image,
                    internal_port,
                    project_id,
                    healthcheck,
                    compose,
                    service_name,
                    env,
                    environment_id,
                    run_as,
                    read_only_rootfs,
                })
            }
        }

        deserializer.deserialize_struct("DeploySpec", FIELDS, V)
    }
}

/// Healthcheck HTTP du nouveau conteneur : `GET <path>` sur son adresse du
/// reseau du projet, `tries` essais espaces de `interval_secs` secondes ;
/// reussi sur un statut 2xx ou 3xx. Sans port expose : le conteneur doit
/// etre en marche (sain pour Docker).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Healthcheck {
    /// Chemin absolu (`/` par defaut), ASCII visible sans espace.
    pub path: String,
    /// 1 a `Healthcheck::MAX_TRIES`.
    pub tries: u8,
    /// 1 a `Healthcheck::MAX_INTERVAL_SECS`.
    pub interval_secs: u16,
}

impl Healthcheck {
    pub const DEFAULT_TRIES: u8 = 5;
    pub const DEFAULT_INTERVAL_SECS: u16 = 5;
    pub const MAX_TRIES: u8 = 30;
    pub const MAX_INTERVAL_SECS: u16 = 60;
    pub const MAX_PATH_LEN: usize = 1024;
}

impl Default for Healthcheck {
    /// `/`, 5 essais toutes les 5 s.
    fn default() -> Self {
        Self {
            path: "/".to_string(),
            tries: Self::DEFAULT_TRIES,
            interval_secs: Self::DEFAULT_INTERVAL_SECS,
        }
    }
}

/// Deploiement d'un projet Compose.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposeDeploy {
    /// Service expose par le domaine (bascule sans interruption) ; les
    /// autres sont redemarres dans l'ordre de `depends_on`.
    pub service: String,
    /// Deploiement dont le build a produit l'ensemble Compose (le meme
    /// deploiement, ou un deploiement conserve pour un rollback).
    pub bundle: DeploymentId,
}

/// Jeton d'installation GitHub d'un build (Task 25 le cree, l'agent le passe
/// a `git` par `GIT_ASKPASS`). Efface de la memoire a sa liberation ;
/// `Debug` et `Display` le masquent. Il n'est serialise que dans la trame
/// `proto` (lien QUIC + mTLS), jamais dans un journal.
#[derive(Clone, PartialEq, Eq)]
pub struct GitToken(Zeroizing<String>);

impl GitToken {
    pub fn new(token: String) -> Self {
        Self(Zeroizing::new(token))
    }

    /// Valeur du jeton : a ne passer qu'a l'environnement du processus
    /// `git` (jamais en argument, dans une URL ou un journal).
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for GitToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("GitToken(<masque>)")
    }
}

impl fmt::Display for GitToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<masque>")
    }
}

impl Serialize for GitToken {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for GitToken {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self::new)
    }
}

/// Provenance du code a construire.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BuildSource {
    /// Depot Git (`https://github.com/<proprietaire>/<nom>` en v0.1), branche
    /// et commit exact a construire.
    Git {
        url: String,
        branch: String,
        commit_sha: String,
    },
    /// Image existante : telechargee puis etiquetee comme un build.
    Image { reference: ImageRef },
}

/// Methode de build d'une source Git (chemins relatifs au depot).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BuildMethod {
    Railpack,
    Dockerfile {
        path: String,
    },
    /// Fichier Compose et service expose par le domaine.
    Compose {
        path: String,
        service: String,
    },
}

/// Ordre de build : l'agent clone, construit avec BuildKit et etiquette
/// l'image `ciphera.invalid/<projet>-<environnement>:<deployment_id>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildSpec {
    pub deployment_id: DeploymentId,
    /// Nom du projet (`^[a-z0-9][a-z0-9-]{0,62}$`).
    pub project: String,
    /// Nom de l'environnement (meme regle).
    pub environment: String,
    pub source: BuildSource,
    pub build: BuildMethod,
    /// Jeton d'acces au depot (depot prive), s'il y en a un.
    pub git_token: Option<GitToken>,
    /// Dossier du depot ou se fait le build (monorepo), relatif ; `None` ou
    /// vide : racine du depot. Ajoute apres la v1 : champ de fin (une trame
    /// plus ancienne, sans lui, se lit avec `None`). Valide par l'agent.
    pub root_directory: Option<String>,
    /// Projet du build (v6). Ajoute apres `root_directory` : une trame plus
    /// ancienne, sans lui, se lit avec `None`.
    pub project_id: Option<ProjectId>,
    /// Environnement du build (v6). Ajoute apres `project_id`.
    pub environment_id: Option<EnvironmentId>,
    /// Projet Compose : de quoi resoudre `build.args` (variables du projet,
    /// arguments secrets confirmes) (v8). Ajoute apres `environment_id`, en
    /// dernier, et omis de la trame s'il vaut `None` : la trame reste alors
    /// celle d'avant (un agent v7 la lit), et une trame sans lui se lit avec
    /// `None` (valeurs du fichier seulement). Jamais envoye a un agent qui
    /// parle une version plus ancienne (`min_version`).
    pub build_args: Option<BuildArgs>,
}

/// De quoi resoudre les `build.args` d'un projet Compose. Jamais ecrit par
/// l'agent (ni etat local, ni journal) ; valeurs masquees par `Debug`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildArgs {
    /// Variables effectives de l'environnement (projet puis globales).
    pub vars: Vec<BuildVar>,
    /// Couples (argument, variable secrete) que l'utilisateur a accepte de
    /// figer dans l'image : seules les variables secretes qu'ils citent ont
    /// leur valeur dans `vars`.
    pub confirmed: Vec<ConfirmedArg>,
}

/// Argument de build confirme pour une variable secrete precise : la
/// confirmation ne vaut plus si le fichier fait pointer l'argument vers une
/// autre variable.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfirmedArg {
    pub arg: String,
    pub variable: String,
}

/// Variable du projet utilisable par `build.args`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildVar {
    /// `^[A-Z_][A-Z0-9_]{0,127}$`.
    pub key: String,
    /// `None` : secret dont la valeur n'est pas transmise (aucune
    /// confirmation ne le cite) ; l'agent sait seulement qu'il existe : il
    /// le traite comme absent (`${S:-d}` prend le defaut) et refuse
    /// l'argument qui prendrait sa valeur.
    pub value: Option<EnvValue>,
    pub secret: bool,
}

/// Ecriture de `BuildSpec` : `build_args` absent (`None`) n'est pas ecrit,
/// pour que la trame reste celle d'avant la v8.
impl Serialize for BuildSpec {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let len = if self.build_args.is_some() { 10 } else { 9 };
        let mut s = serializer.serialize_struct("BuildSpec", len)?;
        s.serialize_field("deployment_id", &self.deployment_id)?;
        s.serialize_field("project", &self.project)?;
        s.serialize_field("environment", &self.environment)?;
        s.serialize_field("source", &self.source)?;
        s.serialize_field("build", &self.build)?;
        s.serialize_field("git_token", &self.git_token)?;
        s.serialize_field("root_directory", &self.root_directory)?;
        s.serialize_field("project_id", &self.project_id)?;
        s.serialize_field("environment_id", &self.environment_id)?;
        if self.build_args.is_some() {
            s.serialize_field("build_args", &self.build_args)?;
        }
        s.end()
    }
}

/// Lecture de `BuildSpec` : postcard ignore `#[serde(default)]` (champs lus
/// dans l'ordre, sans noms), d'ou ce visiteur, qui lit `root_directory`,
/// `project_id`, `environment_id` et `build_args` absents (fin de la charge exactement a
/// la frontiere du champ, trame d'un pair plus ancien) comme `None`. Une
/// charge coupee au milieu d'un champ, ou toute autre erreur, reste une
/// erreur.
impl<'de> Deserialize<'de> for BuildSpec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::{Error, SeqAccess, Visitor};

        const FIELDS: &[&str] = &[
            "deployment_id",
            "project",
            "environment",
            "source",
            "build",
            "git_token",
            "root_directory",
            "project_id",
            "environment_id",
            "build_args",
        ];
        const EXPECTING: &str = "un ordre de build";

        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = BuildSpec;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str(EXPECTING)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<BuildSpec, A::Error> {
                fn next<'de, A: SeqAccess<'de>, T: Deserialize<'de>>(
                    seq: &mut A,
                    i: usize,
                ) -> Result<T, A::Error> {
                    seq.next_element()?
                        .ok_or_else(|| A::Error::invalid_length(i, &EXPECTING))
                }
                let deployment_id = next(&mut seq, 0)?;
                let project = next(&mut seq, 1)?;
                let environment = next(&mut seq, 2)?;
                let source = next(&mut seq, 3)?;
                let build = next(&mut seq, 4)?;
                let git_token = next(&mut seq, 5)?;
                let root_directory = tail_option::<_, String>(&mut seq)?;
                let project_id = if root_directory.is_present() {
                    tail_option::<_, ProjectId>(&mut seq)?
                } else {
                    Tail::Absent
                };
                let environment_id = if project_id.is_present() {
                    tail_option::<_, EnvironmentId>(&mut seq)?
                } else {
                    Tail::Absent
                };
                let build_args = if environment_id.is_present() {
                    tail_option::<_, BuildArgs>(&mut seq)?
                } else {
                    Tail::Absent
                };
                let root_directory = root_directory.into_value();
                let project_id = project_id.into_value();
                let environment_id = environment_id.into_value();
                // Absent s'ecrit en omettant le champ : un `None` ecrit (octet
                // 0 en fin de trame) n'est jamais produit, il est refuse.
                if matches!(build_args, Tail::Present(None)) {
                    return Err(A::Error::custom("build_args vide ecrit en fin de trame"));
                }
                let build_args = build_args.into_value();
                Ok(BuildSpec {
                    deployment_id,
                    project,
                    environment,
                    source,
                    build,
                    git_token,
                    root_directory,
                    project_id,
                    environment_id,
                    build_args,
                })
            }
        }

        deserializer.deserialize_struct("BuildSpec", FIELDS, V)
    }
}

/// Erreur postcard « fin de la charge » (et elle seule).
fn is_end_of_payload<E: fmt::Display>(e: &E) -> bool {
    e.to_string() == postcard::Error::DeserializeUnexpectedEnd.to_string()
}

/// Champ de fin d'une structure : absent (la charge s'arrete exactement a
/// sa frontiere) ou lu.
enum Tail<T> {
    Absent,
    Present(T),
}

impl<T: Default> Tail<T> {
    fn is_present(&self) -> bool {
        matches!(self, Self::Present(_))
    }

    /// Valeur lue, ou valeur par defaut (`None`, liste vide) si absent.
    fn into_value(self) -> T {
        match self {
            Self::Absent => T::default(),
            Self::Present(v) => v,
        }
    }
}

/// Lit un champ de fin `Option<T>`. Seule la fin de charge sur l'octet de
/// tete (`None`/`Some`) vaut « champ absent » : une charge coupee dans la
/// valeur d'un `Some` est une erreur.
fn tail_option<'de, A, T>(seq: &mut A) -> Result<Tail<Option<T>>, A::Error>
where
    A: serde::de::SeqAccess<'de>,
    T: Deserialize<'de>,
{
    tail_field::<A, TailOption<T>>(seq).map(|t| match t {
        Tail::Absent => Tail::Absent,
        Tail::Present(TailOption(v)) => Tail::Present(v),
    })
}

/// Comme `tail_option`, pour un champ de fin `Vec<T>` : seule la fin de
/// charge sur la longueur vaut « champ absent » ; une charge coupee dans un
/// element est une erreur.
fn tail_vec<'de, A, T>(seq: &mut A) -> Result<Tail<Vec<T>>, A::Error>
where
    A: serde::de::SeqAccess<'de>,
    T: Deserialize<'de>,
{
    tail_field::<A, TailVec<T>>(seq).map(|t| match t {
        Tail::Absent => Tail::Absent,
        Tail::Present(TailVec(v)) => Tail::Present(v),
    })
}

fn tail_field<'de, A, T>(seq: &mut A) -> Result<Tail<T>, A::Error>
where
    A: serde::de::SeqAccess<'de>,
    T: Deserialize<'de>,
{
    match seq.next_element::<T>() {
        Ok(Some(v)) => Ok(Tail::Present(v)),
        Ok(None) => Ok(Tail::Absent),
        Err(e) if is_end_of_payload(&e) => Ok(Tail::Absent),
        Err(e) => Err(e),
    }
}

/// Erreur d'une charge coupee dans un champ de fin (distincte de la fin de
/// charge a la frontiere, que `is_end_of_payload` reconnait).
const MID_FIELD: &str = "charge tronquee au milieu d'un champ";

struct TailOption<T>(Option<T>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for TailOption<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::{Error, Visitor};

        struct V<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
            type Value = TailOption<T>;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("un champ optionnel")
            }

            fn visit_none<E: Error>(self) -> Result<Self::Value, E> {
                Ok(TailOption(None))
            }

            fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
                T::deserialize(d).map(|v| TailOption(Some(v))).map_err(|e| {
                    if is_end_of_payload(&e) {
                        D::Error::custom(MID_FIELD)
                    } else {
                        e
                    }
                })
            }
        }
        deserializer.deserialize_option(V(std::marker::PhantomData))
    }
}

/// Champ de fin `Vec<T>`. La longueur (varint postcard) est lue octet par
/// octet : une fin de charge sur le premier octet est la frontiere du champ
/// (absent), sur un octet suivant ou dans un element c'est une charge coupee
/// (erreur). Format sur le fil inchange.
struct TailVec<T>(Vec<T>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for TailVec<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::{Error, SeqAccess, Visitor};

        struct V<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
            type Value = TailVec<T>;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("une liste")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                // Premier octet : son erreur de fin de charge est renvoyee
                // telle quelle (`tail_field` la lit « absent »).
                let mut b = seq
                    .next_element::<u8>()?
                    .ok_or_else(|| A::Error::custom(MID_FIELD))?;
                let mut len = u64::from(b & 0x7F);
                let mut shift = 7u32;
                while b & 0x80 != 0 {
                    b = match seq.next_element::<u8>() {
                        Ok(Some(b)) => b,
                        Ok(None) => return Err(A::Error::custom(MID_FIELD)),
                        Err(e) if is_end_of_payload(&e) => {
                            return Err(A::Error::custom(MID_FIELD));
                        }
                        Err(e) => return Err(e),
                    };
                    // 10 octets au plus, le dernier ne portant qu'un bit.
                    if shift >= 64 || (shift == 63 && b > 1) {
                        return Err(A::Error::custom("longueur invalide"));
                    }
                    len |= u64::from(b & 0x7F) << shift;
                    shift += 7;
                }
                let len =
                    usize::try_from(len).map_err(|_| A::Error::custom("longueur invalide"))?;
                // Reservation bornee : la longueur annoncee n'est pas fiable.
                let mut out = Vec::with_capacity(len.min(1024));
                for _ in 0..len {
                    match seq.next_element::<T>() {
                        Ok(Some(v)) => out.push(v),
                        Ok(None) => return Err(A::Error::custom(MID_FIELD)),
                        Err(e) if is_end_of_payload(&e) => {
                            return Err(A::Error::custom(MID_FIELD));
                        }
                        Err(e) => return Err(e),
                    }
                }
                Ok(TailVec(out))
            }
        }
        deserializer.deserialize_tuple(usize::MAX, V(std::marker::PhantomData))
    }
}

/// Source des journaux demandes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LogTarget {
    Deployment(DeploymentId),
    Service(ServiceId),
}

/// Certificat attendu pour une route.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TlsMode {
    /// Certificat obtenu par ACME (Task 30) ; en attendant, la route est
    /// servie sur le port 80 seulement.
    Acme,
    /// HTTP seulement.
    None,
}

/// Route du proxy du noeud : `host` + prefixe de chemin -> conteneurs sains
/// du service (adresses IP sur le reseau du projet), ou redirection 308.
/// La table complete est envoyee a chaque fois (`ApplyRoutes`) et remplace
/// la precedente d'un bloc.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Route {
    /// Nom d'hote en minuscules, sans port.
    pub host: String,
    /// Prefixe de chemin (`/` pour tout l'hote).
    pub path_prefix: String,
    /// Plan de controle -> agent : ignore. L'agent les remplit lui-meme
    /// (adresse du conteneur servant `service` sur le reseau de son projet)
    /// avant d'envoyer la table au proxy.
    pub upstreams: Vec<SocketAddr>,
    /// Origine `https://hote[:port]` (ou `http://`) vers laquelle rediriger
    /// (308), chemin et requete conserves ; ni chemin, ni requete, ni
    /// identifiants. Prioritaire sur `upstreams`.
    pub redirect_to: Option<String>,
    pub tls: TlsMode,
    /// Service servi par la route. Sans valeur : redirection seulement, ou,
    /// sans `redirect_to` non plus, route du domaine du panneau (amont :
    /// l'ecoute locale du panneau une fois son certificat actif, sinon
    /// aucun ; jamais servie en HTTP clair).
    pub service: Option<ServiceId>,
    /// Route du domaine du panneau seulement (v6) : domaine confirme, acces
    /// direct (8443) ferme. Le proxy repond alors 404 aux hotes IP sans
    /// route, sans nommer le domaine ; avant, il les renvoie vers
    /// `https://<IP>:<port du panneau>`. Toujours faux pour les autres
    /// routes. Absent d'une table gardee sur disque par un agent plus
    /// ancien (JSON) : faux.
    #[serde(default)]
    pub panel_confirmed: bool,
}

/// Reponse du proxy du noeud a `ControlToAgent::ApplyRoutes`,
/// `IssueCertificate`, `CheckCertificate` ou `RemoveCertificate`, recue sur
/// son socket de pilotage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProxyReply {
    /// Table appliquee (nombre de routes).
    Applied { routes: u32 },
    /// Table refusee : la precedente reste en place.
    Rejected { reason: String },
    /// Issue de `IssueCertificate`. Ajoute apres `Rejected`, en dernier.
    Certificate(CertificateOutcome),
}

/// Issue d'une demande de certificat ACME (HTTP-01) au proxy du noeud.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CertificateOutcome {
    /// Certificat emis, installe et stocke chiffre par le proxy (la cle
    /// privee ne quitte jamais le proxy). `not_after` : fin de validite
    /// (secondes Unix) ; `issuer` : nom commun de l'emetteur.
    Issued { not_after: i64, issuer: String },
    /// Echec (raison sans secret).
    Failed { reason: String },
    /// Reponse a `CheckCertificate` : le proxy n'a aucun certificat pour
    /// l'hote (autre serveur, fichier perdu). Ajoute apres `Failed`.
    Missing,
    /// Reponse a `RemoveCertificate` : certificat et cle supprimes (ou
    /// deja absents). Ajoute apres `Missing`, en dernier.
    Removed,
}

/// Etapes d'un deploiement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stage {
    Clone,
    Build,
    Image,
    Start,
    Healthcheck,
    Switch,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StageStatus {
    Started,
    Succeeded,
    Failed {
        message: String,
    },
    /// Annule par `Stop` : build et nouveau conteneur nettoyes, routes
    /// inchangees.
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LogStream {
    Stdout,
    Stderr,
}

/// Une ligne de journal d'un conteneur ou d'un build.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogLine {
    pub target: LogTarget,
    pub stream: LogStream,
    /// Millisecondes depuis l'epoque Unix.
    pub timestamp_ms: i64,
    pub line: String,
}

/// Metriques de base du noeud.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct NodeMetrics {
    pub cpu_percent: f32,
    pub mem_used_bytes: u64,
    pub mem_total_bytes: u64,
    pub disk_used_bytes: u64,
    pub disk_total_bytes: u64,
    pub net_rx_bytes: u64,
    pub net_tx_bytes: u64,
    /// Conteneur servi de chaque service de l'agent. Ajoute apres la v1 :
    /// dernier champ (une trame plus ancienne, sans lui, se lit avec une
    /// liste vide).
    #[serde(default)]
    pub containers: Vec<ContainerMetrics>,
    /// Autres conteneurs des projets Compose servis (postgres, redis...),
    /// hors conteneur servi. Ajoute apres `containers`, en dernier (une
    /// trame plus ancienne, sans lui, se lit avec une liste vide).
    #[serde(default)]
    pub components: Vec<ComponentMetrics>,
}

/// Mesure d'un autre conteneur d'un projet Compose servi (service Compose
/// non expose : base de donnees, cache...).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ComponentMetrics {
    /// Deploiement servi du projet Compose.
    pub deployment_id: DeploymentId,
    /// Service Ciphera de ce deploiement.
    pub service_id: ServiceId,
    /// Nom du service dans le fichier Compose (etiquette
    /// `com.docker.compose.service`).
    pub name: String,
    /// CPU en pourcentage d'un coeur (100 = un coeur plein). Absent :
    /// consommation non lue a temps (mesure indisponible, jamais un faux 0) ;
    /// conteneur arrete : 0.
    pub cpu_percent: Option<f32>,
    /// Memoire utilisee (absente comme `cpu_percent`).
    pub mem_used_bytes: Option<u64>,
    /// En marche pour Docker (faux : arrete ou en echec).
    pub running: bool,
}

/// Mesure du conteneur servi d'un service.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContainerMetrics {
    pub deployment_id: DeploymentId,
    pub service_id: ServiceId,
    /// CPU en pourcentage d'un coeur (100 = un coeur plein).
    pub cpu_percent: f32,
    pub mem_used_bytes: u64,
    /// En marche et sain pour Docker (faux : arrete, en echec ou disparu).
    pub running: bool,
}

/// Lecture de `NodeMetrics`, comme `BuildSpec` : `containers` puis
/// `components` absents (fin de la charge, trame d'un agent plus ancien) se
/// lisent comme des listes vides ; toute autre erreur, et une fin de charge sur un autre champ, restent des
/// erreurs.
impl<'de> Deserialize<'de> for NodeMetrics {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::{Error, SeqAccess, Visitor};

        const FIELDS: &[&str] = &[
            "cpu_percent",
            "mem_used_bytes",
            "mem_total_bytes",
            "disk_used_bytes",
            "disk_total_bytes",
            "net_rx_bytes",
            "net_tx_bytes",
            "containers",
            "components",
        ];
        const EXPECTING: &str = "des metriques du noeud";

        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = NodeMetrics;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str(EXPECTING)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<NodeMetrics, A::Error> {
                fn next<'de, A: SeqAccess<'de>, T: Deserialize<'de>>(
                    seq: &mut A,
                    i: usize,
                ) -> Result<T, A::Error> {
                    seq.next_element()?
                        .ok_or_else(|| A::Error::invalid_length(i, &EXPECTING))
                }
                let cpu_percent = next(&mut seq, 0)?;
                let mem_used_bytes = next(&mut seq, 1)?;
                let mem_total_bytes = next(&mut seq, 2)?;
                let disk_used_bytes = next(&mut seq, 3)?;
                let disk_total_bytes = next(&mut seq, 4)?;
                let net_rx_bytes = next(&mut seq, 5)?;
                let net_tx_bytes = next(&mut seq, 6)?;
                let containers = tail_vec::<_, ContainerMetrics>(&mut seq)?;
                // `components` ne se lit qu'apres `containers` present.
                let components = if containers.is_present() {
                    tail_vec::<_, ComponentMetrics>(&mut seq)?.into_value()
                } else {
                    Vec::new()
                };
                let containers = containers.into_value();
                Ok(NodeMetrics {
                    cpu_percent,
                    mem_used_bytes,
                    mem_total_bytes,
                    disk_used_bytes,
                    disk_total_bytes,
                    net_rx_bytes,
                    net_tx_bytes,
                    containers,
                    components,
                })
            }
        }

        deserializer.deserialize_struct("NodeMetrics", FIELDS, V)
    }
}

/// Deploiement en cours d'execution sur l'agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RunningDeployment {
    pub deployment_id: DeploymentId,
    pub service_id: ServiceId,
    pub image: ImageRef,
    pub healthy: bool,
    /// Deploiement courant de son service (routes basculees sur lui).
    pub serving: bool,
    /// Le conteneur tourne en root (v6). Ajoute apres `serving`, en dernier
    /// (une trame plus ancienne, sans lui, se lit avec `false`).
    #[serde(default)]
    pub runs_as_root: bool,
}

/// Lecture de `RunningDeployment`, comme `BuildSpec` : `runs_as_root` absent
/// (fin de la charge exactement a sa frontiere) se lit `false`. Valable
/// seulement si l'element termine la charge : un ancien element au milieu
/// d'une liste ne se relit pas (le `Hello` refuse toute autre version).
impl<'de> Deserialize<'de> for RunningDeployment {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::{Error, SeqAccess, Visitor};

        const FIELDS: &[&str] = &[
            "deployment_id",
            "service_id",
            "image",
            "healthy",
            "serving",
            "runs_as_root",
        ];
        const EXPECTING: &str = "un deploiement en cours";

        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = RunningDeployment;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str(EXPECTING)
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<RunningDeployment, A::Error> {
                fn next<'de, A: SeqAccess<'de>, T: Deserialize<'de>>(
                    seq: &mut A,
                    i: usize,
                ) -> Result<T, A::Error> {
                    seq.next_element()?
                        .ok_or_else(|| A::Error::invalid_length(i, &EXPECTING))
                }
                Ok(RunningDeployment {
                    deployment_id: next(&mut seq, 0)?,
                    service_id: next(&mut seq, 1)?,
                    image: next(&mut seq, 2)?,
                    healthy: next(&mut seq, 3)?,
                    serving: next(&mut seq, 4)?,
                    runs_as_root: tail_field::<_, bool>(&mut seq)?.into_value(),
                })
            }
        }

        deserializer.deserialize_struct("RunningDeployment", FIELDS, V)
    }
}

/// Issue definitive d'un build ou d'un deploiement, gardee par l'agent :
/// `Failed` ou `Cancelled` (toute etape), `Succeeded` sur `Image` (build
/// conclu) ou `Switch` (deploiement servi). Un ordre rejoue pour ce
/// deploiement renvoie cette issue sans rien refaire.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeploymentOutcome {
    pub deployment_id: DeploymentId,
    pub stage: Stage,
    pub status: StageStatus,
}

/// Etat complet de l'agent, envoye a chaque connexion (instantane,
/// idempotent) : conteneurs de deploiement, operations en cours et issues
/// recentes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentState {
    pub deployments: Vec<RunningDeployment>,
    /// Builds et deploiements en cours sur l'agent (ni termines, ni
    /// annules).
    pub in_progress: Vec<DeploymentId>,
    /// Issues definitives recentes (`MAX_OUTCOMES` au plus, 30 jours), la
    /// plus recente d'abord.
    pub outcomes: Vec<DeploymentOutcome>,
}

impl AgentState {
    /// Issues gardees au plus par l'agent.
    pub const MAX_OUTCOMES: usize = 500;
    /// Duree de garde d'une issue (secondes).
    pub const OUTCOME_RETENTION_SECS: u64 = 30 * 24 * 3600;
    /// Longueur maximale (octets) d'un message d'echec garde.
    pub const MAX_OUTCOME_MESSAGE: usize = 512;
}

impl StageStatus {
    /// Etat definitif d'une operation (`Failed`, `Cancelled`, ou
    /// `Succeeded` sur la derniere etape d'un build ou d'un deploiement).
    pub fn is_terminal(&self, stage: Stage) -> bool {
        match self {
            Self::Failed { .. } | Self::Cancelled => true,
            Self::Succeeded => matches!(stage, Stage::Image | Stage::Switch),
            Self::Started => false,
        }
    }
}

/// Longueur maximale (octets) de chaque champ texte de `NodeInfo`, et de la
/// version demandee par `ServerOp::AgentUpdate`.
pub const MAX_NODE_INFO_FIELD: usize = 255;
/// Nombre maximal de cles de `ServerOp::SetSshKeys`.
pub const MAX_SSH_KEYS: usize = 64;
/// Deploiements au plus dans un `RemoveEnvironment` (`deployments`),
/// verifie a la reception : un retrait reste court (un appel a Docker par
/// deploiement), et la retention n'en garde qu'une poignee par environnement.
pub const MAX_REMOVE_DEPLOYMENTS: usize = 1024;
/// Longueur maximale (octets) d'une cle de `ServerOp::SetSshKeys`.
pub const MAX_SSH_KEY_LEN: usize = 1024;
/// Longueur maximale (octets) du texte d'un `ServerOpOutcome`.
pub const MAX_OUTCOME_TEXT: usize = 4096;

/// Role du noeud dans l'instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NodeRole {
    /// Serveur du plan de controle (agent local).
    Control,
    /// Serveur distant, agent seul.
    Node,
}

/// Informations du noeud, envoyees par l'agent (v7). Champs texte bornes a
/// `MAX_NODE_INFO_FIELD` octets (`AgentToControl::validate`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeInfo {
    pub agent_version: String,
    pub role: NodeRole,
    pub hostname: String,
    pub os: String,
    pub kernel: String,
    pub arch: String,
}

/// Action serveur demandee a l'agent (v7) : variante typee, executee avec
/// des arguments fixes, jamais une commande arbitraire.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServerOp {
    Reboot,
    SystemUpdate,
    AgentUpdate {
        version: String,
    },
    /// Cles publiques SSH de l'administrateur (au plus `MAX_SSH_KEYS`, de
    /// `MAX_SSH_KEY_LEN` octets chacune). Le nombre est borne des le
    /// decodage : une liste plus longue n'est jamais allouee.
    SetSshKeys {
        #[serde(deserialize_with = "bounded_keys")]
        keys: Vec<String>,
    },
    ResetRootPassword,
}
// Nouvelle sous-variante de `ServerOp` : decider de sa version dans
// `min_version` (match sans `_`) et l'ajouter a `every_server_op` des tests
// du codec. Un agent v7 ne sait pas lire une sous-variante plus recente.

impl ServerOp {
    /// Limites des champs (le decodage borne deja le nombre de cles).
    pub fn validate(&self) -> Result<(), Invalid> {
        match self {
            Self::AgentUpdate { version } => {
                bounded(version, MAX_NODE_INFO_FIELD, "version demandee trop longue")
            }
            Self::SetSshKeys { keys } => {
                if keys.len() > MAX_SSH_KEYS {
                    return Err(Invalid("trop de cles SSH"));
                }
                keys.iter()
                    .try_for_each(|k| bounded(k, MAX_SSH_KEY_LEN, "cle SSH trop longue"))
            }
            Self::Reboot | Self::SystemUpdate | Self::ResetRootPassword => Ok(()),
        }
    }
}

/// Liste de cles lue sans jamais depasser `MAX_SSH_KEYS` elements : la
/// longueur annoncee (postcard la donne avant les elements) est refusee
/// avant toute allocation, et le compte est verifie element par element.
fn bounded_keys<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    use serde::de::{Error, SeqAccess, Visitor};

    struct Keys;
    impl<'de> Visitor<'de> for Keys {
        type Value = Vec<String>;

        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            write!(f, "au plus {MAX_SSH_KEYS} cles SSH")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<String>, A::Error> {
            let hint = seq.size_hint().unwrap_or(0);
            if hint > MAX_SSH_KEYS {
                return Err(A::Error::invalid_length(hint, &self));
            }
            let mut keys = Vec::with_capacity(hint);
            while let Some(key) = seq.next_element::<String>()? {
                if keys.len() == MAX_SSH_KEYS {
                    return Err(A::Error::invalid_length(keys.len() + 1, &self));
                }
                keys.push(key);
            }
            Ok(keys)
        }
    }

    deserializer.deserialize_seq(Keys)
}

/// Issue d'une action serveur (textes bornes a `MAX_OUTCOME_TEXT` octets).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServerOpOutcome {
    Done,
    /// Nouveau mot de passe root, a afficher une seule fois : efface de la
    /// memoire a sa liberation, masque dans `Debug`.
    RootPassword(#[serde(with = "zeroizing_string")] Zeroizing<String>),
    Refused(String),
    Failed(String),
}

/// Serialisation d'un `Zeroizing<String>` comme une chaine (sans la
/// fonction `serde` de `zeroize`), comme `GitToken` et `EnvValue`.
mod zeroizing_string {
    use serde::{Deserialize, Deserializer, Serializer};
    use zeroize::Zeroizing;

    pub fn serialize<S: Serializer>(value: &Zeroizing<String>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(value)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Zeroizing<String>, D::Error> {
        String::deserialize(d).map(Zeroizing::new)
    }
}

impl fmt::Debug for ServerOpOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Done => f.write_str("Done"),
            Self::RootPassword(_) => f.write_str("RootPassword(***)"),
            Self::Refused(m) => f.debug_tuple("Refused").field(m).finish(),
            Self::Failed(m) => f.debug_tuple("Failed").field(m).finish(),
        }
    }
}

/// Message recu hors des limites du protocole (`validate`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Invalid(pub &'static str);

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Invalid {}

fn bounded(text: &str, max: usize, what: &'static str) -> Result<(), Invalid> {
    if text.len() > max {
        Err(Invalid(what))
    } else {
        Ok(())
    }
}

/// Plus petite version du protocole qui connait `msg` : un ordre n'est
/// jamais envoye a un agent dont la version negociee est plus basse.
///
/// Matchs exhaustifs, sans `_`, y compris sur la sous-variante de
/// `ServerOp` : une variante ou une sous-variante ajoutee (v8…) ne compile
/// pas tant que sa version n'est pas decidee ici.
pub fn min_version(msg: &ControlToAgent) -> u16 {
    match msg {
        ControlToAgent::ServerOp { op, .. } => match op {
            ServerOp::Reboot
            | ServerOp::SystemUpdate
            | ServerOp::AgentUpdate { .. }
            | ServerOp::SetSshKeys { .. }
            | ServerOp::ResetRootPassword => 7,
        },
        ControlToAgent::Build(spec) if spec.build_args.is_some() => 8,
        ControlToAgent::SignedServerOp { .. } | ControlToAgent::RemoveEnvironment { .. } => 8,
        ControlToAgent::Hello { .. }
        | ControlToAgent::Deploy(_)
        | ControlToAgent::Stop { .. }
        | ControlToAgent::Logs { .. }
        | ControlToAgent::Pull { .. }
        | ControlToAgent::ApplyRoutes(_)
        | ControlToAgent::RequestMetrics
        | ControlToAgent::RemoveDeployment { .. }
        | ControlToAgent::Build(_)
        | ControlToAgent::StopLogs { .. }
        | ControlToAgent::Restart { .. }
        | ControlToAgent::StopContainers { .. }
        | ControlToAgent::IssueCertificate { .. }
        | ControlToAgent::CheckCertificate { .. }
        | ControlToAgent::RemoveCertificate { .. }
        | ControlToAgent::RequestState
        | ControlToAgent::RenewedCertificate { .. }
        | ControlToAgent::RemoveProject { .. }
        | ControlToAgent::TrustedCas { .. } => 6,
    }
}

impl ControlToAgent {
    /// Limites des messages de la v7, verifiees a la reception (le decodage
    /// seul ne borne une chaine que par la taille de la trame).
    pub fn validate(&self) -> Result<(), Invalid> {
        match self {
            Self::ServerOp { op, .. } => op.validate(),
            Self::SignedServerOp { signed } => {
                if !signed.within_bounds() {
                    return Err(Invalid("ordre signe trop long"));
                }
                decode_server_op(&signed.op).map(|_| ())
            }
            Self::RemoveEnvironment { deployments, .. } => {
                if deployments.len() > MAX_REMOVE_DEPLOYMENTS {
                    Err(Invalid("trop de deploiements a retirer"))
                } else {
                    Ok(())
                }
            }
            _ => Ok(()),
        }
    }
}

/// Action encodee pour un ordre signe (`SignedServerOp`) : postcard de
/// `op`, octets signes tels quels.
pub fn encode_server_op(op: &ServerOp) -> Result<Vec<u8>, Invalid> {
    op.validate()?;
    postcard::to_stdvec(op).map_err(|_| Invalid("action non encodable"))
}

/// Action d'un ordre signe : postcard exact (aucun octet en trop), bornee
/// comme `ServerOp::validate`.
pub fn decode_server_op(bytes: &[u8]) -> Result<ServerOp, Invalid> {
    if bytes.len() > shared::opsig::MAX_OP_BYTES {
        return Err(Invalid("ordre signe trop long"));
    }
    let (op, rest) = postcard::take_from_bytes::<ServerOp>(bytes)
        .map_err(|_| Invalid("action signee illisible"))?;
    if !rest.is_empty() {
        return Err(Invalid("action signee suivie d'octets en trop"));
    }
    op.validate()?;
    Ok(op)
}

impl AgentToControl {
    /// Limites des messages de la v7, verifiees a la reception.
    pub fn validate(&self) -> Result<(), Invalid> {
        match self {
            Self::NodeInfo(info) => [
                &info.agent_version,
                &info.hostname,
                &info.os,
                &info.kernel,
                &info.arch,
            ]
            .into_iter()
            .try_for_each(|t| {
                bounded(t, MAX_NODE_INFO_FIELD, "informations du noeud trop longues")
            }),
            Self::ServerOpResult { outcome, .. } => match outcome {
                ServerOpOutcome::Done => Ok(()),
                ServerOpOutcome::RootPassword(t) => {
                    bounded(t, MAX_OUTCOME_TEXT, "issue d'action trop longue")
                }
                ServerOpOutcome::Refused(t) | ServerOpOutcome::Failed(t) => {
                    bounded(t, MAX_OUTCOME_TEXT, "issue d'action trop longue")
                }
            },
            _ => Ok(()),
        }
    }
}

/// Plan de controle -> agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControlToAgent {
    Hello {
        version: u16,
    },
    Deploy(DeploySpec),
    Stop {
        deployment_id: DeploymentId,
    },
    /// Envoie les `tail` dernieres lignes de la cible puis, avec `follow`,
    /// la suit jusqu'a `StopLogs` ou l'arret du conteneur. L'agent garde un
    /// seul suivi par cible : une nouvelle demande sur une cible deja suivie
    /// est ignoree.
    Logs {
        target: LogTarget,
        tail: u32,
        follow: bool,
    },
    Pull {
        image: ImageRef,
    },
    ApplyRoutes(Vec<Route>),
    RequestMetrics,
    RemoveDeployment {
        deployment_id: DeploymentId,
    },
    /// Ajoute apres la v1 initiale : en dernier (rang postcard stable).
    Build(BuildSpec),
    /// Arrete le suivi de `target` (dernier lecteur parti). Sans suivi en
    /// cours : ignore. Ajoute apres `Build`, en dernier.
    StopLogs {
        target: LogTarget,
    },
    /// Redemarre les conteneurs du deploiement servi `deployment_id` (et les
    /// autres services de son ensemble Compose), sans rebuild. Deploiement
    /// non servi : ignore. Ajoute apres `StopLogs`, en dernier.
    Restart {
        deployment_id: DeploymentId,
    },
    /// Arrete les conteneurs du deploiement servi `deployment_id` (et les
    /// autres services de son ensemble Compose) sans le retirer : il reste
    /// le deploiement servi, `Restart` le relance et un nouveau deploiement
    /// le remplace. Deploiement non servi, ou operation en cours : ignore.
    /// Ajoute apres `Restart`, en dernier.
    StopContainers {
        deployment_id: DeploymentId,
    },
    /// Demande au proxy du noeud un certificat ACME (HTTP-01) pour `host`
    /// (route `TlsMode::Acme` deja poussee). L'issue revient par
    /// `AgentToControl::Certificate`. Ajoute apres `StopContainers`, en
    /// dernier.
    IssueCertificate {
        host: String,
    },
    /// Demande au proxy du noeud s'il detient un certificat pour `host`,
    /// sans rien emettre : `Issued` (fin de validite et emetteur du
    /// certificat detenu) ou `Missing`, par `AgentToControl::Certificate`.
    /// Ajoute apres `IssueCertificate`.
    CheckCertificate {
        host: String,
    },
    /// Supprime le certificat et la cle de `host` du proxy du noeud (domaine
    /// supprime) ; reponse `Removed` par `AgentToControl::Certificate`.
    /// Ajoute apres `CheckCertificate`, en dernier.
    RemoveCertificate {
        host: String,
    },
    /// Redemande l'etat complet de l'agent (`AgentToControl::State`, comme a
    /// la connexion) : le plan de controle a perdu des messages et se
    /// resynchronise. Ajoute apres `RemoveCertificate`, en dernier.
    RequestState,
    /// Certificat client renouvele de l'agent (PEM), emis par la CA de
    /// l'instance pour la meme cle et le meme identifiant, aux deux tiers de
    /// la validite du certificat presente. L'agent le verifie, le garde
    /// (remplacement atomique de `agent.crt`) puis se reconnecte avec lui ;
    /// l'ancien reste accepte tant que le nouveau n'a pas servi. Ajoute
    /// apres `RequestState`, en dernier.
    RenewedCertificate {
        cert_pem: String,
    },
    /// Retire le projet de l'agent : conteneurs, reseau `ciphera-p-<id>` et,
    /// avec `purge_volumes`, ses volumes ; reponse `AgentToControl::
    /// ProjectRemoved`. Ajoute apres `RenewedCertificate`, en dernier (v6).
    RemoveProject {
        project_id: ProjectId,
        purge_volumes: bool,
    },
    /// CA de l'instance auxquelles l'agent se fie (PEM, un ou deux
    /// certificats : courante, et suivante pendant une rotation de la CA),
    /// envoyees a chaque connexion. L'agent les adopte (`ca.crt`) si chaque
    /// certificat est une CA racine et si le certificat du lien de cette
    /// connexion est emis par l'une d'elles ; sinon il garde les siennes.
    /// Ajoute apres `RemoveProject`, en dernier (v6).
    TrustedCas {
        ca_pem: String,
    },
    /// Action serveur `op` (redemarrage, mises a jour, cles SSH, mot de
    /// passe root) ; reponse `AgentToControl::ServerOpResult` du meme
    /// `op_id`. Jamais envoyee a un agent en v6 (`min_version`). Ajoute apres
    /// `TrustedCas`, en dernier (v7).
    ServerOp {
        op_id: Uuid,
        op: ServerOp,
    },
    /// Action serveur signee par le plan de controle (revue T12, I2) :
    /// enveloppe [`shared::opsig::SignedOp`] (algorithme, `op_id`, serveur
    /// vise, echeance, action encodee par [`encode_server_op`], signature),
    /// passee telle quelle par l'agent a l'assistant root, qui la verifie
    /// avec la cle publique remise a la jonction. Reponse
    /// `AgentToControl::ServerOpResult` du meme `op_id`. Seule forme executee
    /// par un agent v8 : `ServerOp` (non signe) y est refuse. Ajoute apres
    /// `ServerOp`, en dernier (v8).
    SignedServerOp {
        signed: shared::opsig::SignedOp,
    },
    /// Retire l'environnement `environment_id` du projet `project_id` de ce
    /// noeud (fin d'un deplacement, environnement supprime) : operations en
    /// cours de l'environnement annulees, ses conteneurs, images, etat local
    /// et son ensemble Compose supprimes ; ses volumes seulement avec
    /// `purge_volumes`. `deployments` : deploiements que le plan de controle
    /// sait faits sur ce noeud pour cet environnement, retires aussi (ceux
    /// que l'agent a enregistres sans environnement) ; jamais un deploiement
    /// que l'etat local de l'agent range dans un autre projet ou un autre
    /// environnement. Rien d'un autre environnement du projet n'est touche,
    /// et le projet reste accepte sur le noeud (l'environnement peut y
    /// revenir). Reponse `AgentToControl::EnvironmentRemoved`, aussi quand
    /// il n'y avait rien. Jamais envoye a un agent v6 ou v7 (`min_version`) :
    /// repli sur `RemoveDeployment`. Ajoute apres `SignedServerOp`, en
    /// dernier (v8).
    RemoveEnvironment {
        project_id: ProjectId,
        environment_id: EnvironmentId,
        purge_volumes: bool,
        deployments: Vec<DeploymentId>,
    },
}

/// Agent -> plan de controle.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum AgentToControl {
    Hello {
        version: u16,
        agent_id: ServerId,
    },
    DeployProgress {
        deployment_id: DeploymentId,
        stage: Stage,
        status: StageStatus,
    },
    LogLine(LogLine),
    Metrics(NodeMetrics),
    State(AgentState),
    Error {
        code: u32,
        message: String,
    },
    /// Issue de `ControlToAgent::IssueCertificate`, `CheckCertificate` ou
    /// `RemoveCertificate`. Ajoute apres `Error`, en dernier.
    Certificate {
        host: String,
        outcome: CertificateOutcome,
    },
    /// Accuse de `ControlToAgent::RemoveDeployment` : conteneurs et image du
    /// deploiement supprimes (ou deja absents). Ajoute apres `Certificate`
    /// (v6).
    DeploymentRemoved {
        deployment_id: DeploymentId,
    },
    /// Accuse de `ControlToAgent::RemoveProject`. Ajoute apres
    /// `DeploymentRemoved`, en dernier (v6).
    ProjectRemoved {
        project_id: ProjectId,
    },
    /// Informations du noeud. Ajoute apres `ProjectRemoved` (v7).
    NodeInfo(NodeInfo),
    /// Issue de `ControlToAgent::ServerOp` du meme `op_id`. Ajoute apres
    /// `NodeInfo`, en dernier (v7).
    ServerOpResult {
        op_id: Uuid,
        outcome: ServerOpOutcome,
    },
    /// Accuse de `ControlToAgent::RemoveEnvironment` : plus rien de
    /// l'environnement sur ce noeud (ou rien a retirer). Ajoute apres
    /// `ServerOpResult`, en dernier (v8).
    EnvironmentRemoved {
        environment_id: EnvironmentId,
    },
}
