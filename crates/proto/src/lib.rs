//! Protocole entre le plan de controle et les agents, transporte par QUIC +
//! mTLS. L'agent local passe aussi par ce protocole, comme s'il etait distant.

pub mod backup_messages;
pub mod codec;
pub mod database_messages;
pub mod messages;

pub use messages::*;

/// Version du protocole, echangee dans les `Hello`. 2 : deploiements
/// (`DeploySpec` etendu, `Route::service`, `StageStatus::Cancelled`,
/// `AgentState`). 3 : ajouts des taches 26 a 31 (`StopLogs`,
/// `root_directory`, `StopContainers`, `service_name`,
/// `RemoveCertificate`/`CheckCertificate`, `env`, metriques). 4 :
/// `RequestState` (resynchronisation apres des messages perdus). 5 :
/// `RenewedCertificate` (renouvellement du certificat de l'agent). 6 :
/// `RemoveProject`, `DeploymentRemoved`, `ProjectRemoved`, identifiants de
/// projet et d'environnement dans `BuildSpec` et `DeploySpec`, `run_as` et
/// `read_only_rootfs` dans `DeploySpec`, `runs_as_root` dans
/// `RunningDeployment`, `panel_confirmed` dans `Route`, `TrustedCas`
/// (rotation de la CA de l'instance). 7 : version negociee (`negotiate`),
/// `AgentToControl::NodeInfo` (informations du noeud),
/// `ControlToAgent::ServerOp` et `AgentToControl::ServerOpResult` (actions
/// serveur typees). 8 : `BuildSpec::build_args` (arguments de build d'un
/// projet Compose ; omis de la trame quand il est absent) et
/// `ControlToAgent::SignedServerOp` (action serveur signee par le plan de
/// controle), `ControlToAgent::RemoveEnvironment` et
/// `AgentToControl::EnvironmentRemoved` (retrait d'un environnement d'un
/// noeud), bases de donnees managees (`ControlToAgent::EnsureDatabase`,
/// `RemoveDatabase`, `DatabaseOp` ; `AgentToControl::DatabaseStatus`,
/// `DatabaseRemoved`, `DatabaseOpResult`) et `DeploySpec::database_networks`
/// (reseaux des bases liees ; omis de la trame quand il est vide). La v8 est
/// publiee avec Ciphera v0.1.5. 9 : sauvegardes et restaurations
/// (`ControlToAgent::StartBackup`, `BackupPartUrls`, `StartRestore`,
/// `CancelRun`, `RestoreUrl` ; `AgentToControl::BackupPartsWanted`,
/// `RunProgress`, `BackupFinished`, `RestoreFinished`, `RestoreUrlWanted`),
/// URL presignees (`PresignedUrl`) et messages fixes (`backup_messages`).
///
/// Regle : la version change avec chaque version publiee de Ciphera dont les
/// messages different ; les nouveautes sont ajoutees en fin d'enum. Depuis
/// la v7, la version est negociee : l'agent annonce la sienne dans son
/// `Hello`, le plan de controle repond avec la plus basse des deux si elle
/// est dans `[MIN_PROTO_VERSION, PROTO_VERSION]`, et refuse sinon avec
/// `error_code::VERSION_MISMATCH`. Un agent de serveur distant peut donc
/// rester une version en retard : le plan de controle est mis a jour
/// d'abord, et ne lui envoie jamais une variante plus recente que la version
/// negociee (`min_version`). L'encodage postcard d'une `Route` est fige par
/// les tests du codec (`route_wire_encoding_is_pinned`).
///
/// Ordre de mise a jour : **plan de controle d'abord, agents ensuite**. Un
/// plan de controle v7 accepte les agents v6 et v7. L'inverse ne marche pas :
/// un plan de controle v6 (anterieur a la negociation) exige l'egalite et
/// ferme le lien d'un agent v7 avec `VERSION_MISMATCH`, erreur fatale pour
/// l'agent, qui s'arrete (relance par systemd, refusee de nouveau tant que
/// le plan de controle n'est pas mis a jour).
pub const PROTO_VERSION: u16 = 9;

/// Plus ancienne version du protocole encore parlee.
pub const MIN_PROTO_VERSION: u16 = 6;

/// Version parlee avec un pair qui annonce `peer`, ou `None` s'il est trop
/// ancien (sous `MIN_PROTO_VERSION`). Un pair plus recent parle
/// `PROTO_VERSION` : c'est a lui d'accepter (ou non) la version plus basse.
pub fn negotiate(peer: u16) -> Option<u16> {
    (peer >= MIN_PROTO_VERSION).then(|| peer.min(PROTO_VERSION))
}

/// Identifiant ALPN du lien plan de controle <-> agent.
pub const ALPN: &[u8] = b"ciphera/1";
