//! Codec du protocole v1 : aller-retour de chaque message, trames trop
//! grandes refusees avant allocation, aucun panic sur des octets quelconques.

use std::net::SocketAddr;

use proptest::prelude::*;
use proto::codec::{self, MAX_FRAME_LEN};
use proto::*;
use shared::ids::{DeploymentId, EnvironmentId, ProjectId, ServerId, ServiceId};
use uuid::Uuid;
use zeroize::Zeroizing;

fn image() -> ImageRef {
    ImageRef("ghcr.io/acme/web@sha256:0123".into())
}

fn control_messages() -> Vec<ControlToAgent> {
    let deployment_id = DeploymentId::new();
    let service_id = ServiceId::new();
    vec![
        ControlToAgent::Hello {
            version: PROTO_VERSION,
        },
        ControlToAgent::Deploy(DeploySpec {
            deployment_id,
            service_id,
            image: image(),
            internal_port: Some(8080),
            project_id: ProjectId::new(),
            healthcheck: Healthcheck::default(),
            compose: None,
            service_name: Some("web".into()),
            env: vec![EnvVar {
                key: "DATABASE_URL".into(),
                value: EnvValue::new("postgres://u:p@db/app".into()),
            }],
            environment_id: None,
            run_as: None,
            read_only_rootfs: false,
        }),
        ControlToAgent::Deploy(DeploySpec {
            deployment_id,
            service_id,
            image: image(),
            internal_port: None,
            project_id: ProjectId::new(),
            healthcheck: Healthcheck {
                path: "/healthz".into(),
                tries: 3,
                interval_secs: 2,
            },
            compose: Some(ComposeDeploy {
                service: "web".into(),
                bundle: DeploymentId::new(),
            }),
            service_name: None,
            env: Vec::new(),
            environment_id: None,
            run_as: None,
            read_only_rootfs: false,
        }),
        ControlToAgent::Stop { deployment_id },
        ControlToAgent::Logs {
            target: LogTarget::Deployment(deployment_id),
            tail: 200,
            follow: true,
        },
        ControlToAgent::Logs {
            target: LogTarget::Service(service_id),
            tail: 0,
            follow: false,
        },
        ControlToAgent::Pull { image: image() },
        ControlToAgent::ApplyRoutes(vec![
            Route {
                host: "app.example.com".into(),
                path_prefix: "/".into(),
                upstreams: vec!["172.18.0.5:8080".parse::<SocketAddr>().unwrap()],
                redirect_to: None,
                tls: TlsMode::Acme,
                service: Some(service_id),
                panel_confirmed: false,
            },
            Route {
                host: "example.com".into(),
                path_prefix: "/".into(),
                upstreams: Vec::new(),
                redirect_to: Some("https://www.example.com".into()),
                tls: TlsMode::None,
                service: None,
                panel_confirmed: false,
            },
        ]),
        ControlToAgent::ApplyRoutes(Vec::new()),
        ControlToAgent::RequestMetrics,
        ControlToAgent::RemoveDeployment { deployment_id },
        ControlToAgent::Build(build_spec(deployment_id)),
        ControlToAgent::Build(BuildSpec {
            build_args: Some(build_args()),
            ..build_spec(deployment_id)
        }),
        ControlToAgent::Build(BuildSpec {
            source: BuildSource::Image { reference: image() },
            build: BuildMethod::Railpack,
            git_token: None,
            ..build_spec(deployment_id)
        }),
        ControlToAgent::StopLogs {
            target: LogTarget::Service(service_id),
        },
        ControlToAgent::Restart { deployment_id },
        ControlToAgent::StopContainers { deployment_id },
        ControlToAgent::RequestState,
        ControlToAgent::ServerOp {
            op_id: Uuid::new_v4(),
            op: ServerOp::Reboot,
        },
        ControlToAgent::ServerOp {
            op_id: Uuid::new_v4(),
            op: ServerOp::SystemUpdate,
        },
        ControlToAgent::ServerOp {
            op_id: Uuid::new_v4(),
            op: ServerOp::AgentUpdate {
                version: "0.2.0".into(),
            },
        },
        ControlToAgent::ServerOp {
            op_id: Uuid::new_v4(),
            op: ServerOp::SetSshKeys {
                keys: vec!["ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIA admin@poste".into()],
            },
        },
        ControlToAgent::ServerOp {
            op_id: Uuid::new_v4(),
            op: ServerOp::ResetRootPassword,
        },
        signed_order(&ServerOp::SetSshKeys {
            keys: vec!["ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIA admin@poste".into()],
        }),
        ControlToAgent::RemoveEnvironment {
            project_id: ProjectId::new(),
            environment_id: EnvironmentId::new(),
            purge_volumes: false,
            deployments: Vec::new(),
        },
        ControlToAgent::RemoveEnvironment {
            project_id: ProjectId::new(),
            environment_id: EnvironmentId::new(),
            purge_volumes: true,
            deployments: vec![DeploymentId::new(), DeploymentId::new()],
        },
    ]
}

/// Ordre signe (v8) par une cle jetable.
fn signed_order(op: &ServerOp) -> ControlToAgent {
    use shared::opsig::{SigningKey, sign};
    let (key, _) = SigningKey::generate().unwrap();
    ControlToAgent::SignedServerOp {
        signed: sign(
            &key,
            Uuid::new_v4(),
            Uuid::new_v4(),
            1_800_000_000,
            // Sans validation : un ordre hors limites peut etre signe ici.
            postcard::to_stdvec(op).unwrap(),
        )
        .unwrap(),
    }
}

fn node_info() -> NodeInfo {
    NodeInfo {
        agent_version: "0.2.0".into(),
        role: NodeRole::Node,
        hostname: "noeud-2".into(),
        os: "Debian GNU/Linux 13".into(),
        kernel: "6.12.0".into(),
        arch: "x86_64".into(),
    }
}

fn build_spec(deployment_id: DeploymentId) -> BuildSpec {
    BuildSpec {
        deployment_id,
        project: "web".into(),
        environment: "production".into(),
        source: BuildSource::Git {
            url: "https://github.com/acme/web".into(),
            branch: "main".into(),
            commit_sha: "a".repeat(40),
        },
        build: BuildMethod::Compose {
            path: "compose.yaml".into(),
            service: "web".into(),
        },
        git_token: Some(GitToken::new("ghs_secret-token".into())),
        root_directory: Some("apps/web".into()),
        project_id: Some(ProjectId::new()),
        environment_id: Some(EnvironmentId::new()),
        build_args: None,
    }
}

fn build_args() -> BuildArgs {
    BuildArgs {
        vars: vec![
            BuildVar {
                key: "NEXT_PUBLIC_SITE_URL".into(),
                value: Some(EnvValue::new("https://app_a.example.com".into())),
                secret: false,
            },
            BuildVar {
                key: "API_TOKEN".into(),
                value: None,
                secret: true,
            },
            BuildVar {
                key: "SENTRY_TOKEN".into(),
                value: Some(EnvValue::new("xxxxxxxx-sentry".into())),
                secret: true,
            },
        ],
        confirmed: vec![ConfirmedArg {
            arg: "SENTRY_AUTH".into(),
            variable: "SENTRY_TOKEN".into(),
        }],
    }
}

/// `build_args` (C6, v8) : aller-retour ; sans lui, trame d'avant C6 octet
/// pour octet (un agent v7 la lit) ; trame coupee dans le champ : erreur ;
/// valeurs masquees par `Debug`.
#[test]
fn buildspec_build_args_round_trip_and_old_frames() {
    let msg = ControlToAgent::Build(BuildSpec {
        build_args: Some(build_args()),
        ..build_spec(DeploymentId::new())
    });
    assert_eq!(proto::min_version(&msg), 8);
    let full = codec::encode(&msg).unwrap();
    assert_eq!(codec::decode::<ControlToAgent>(&full).unwrap(), msg);
    // Sans arguments : la charge s'arrete apres `environment_id`, comme
    // avant C6 (aucune etiquette `None` en plus).
    let spec = build_spec(DeploymentId::new());
    let environment = spec.environment_id.unwrap();
    let old = ControlToAgent::Build(spec);
    assert_eq!(proto::min_version(&old), 6);
    let frame = codec::encode(&old).unwrap();
    assert!(frame.ends_with(environment.0.as_bytes()));
    assert_eq!(codec::decode::<ControlToAgent>(&frame).unwrap(), old);
    // Coupe n'importe ou dans `build_args` present : erreur.
    let field = full.len() - frame.len();
    assert!(field > 10);
    for n in 1..field {
        assert!(
            codec::decode::<ControlToAgent>(&framed(&full[4..full.len() - n])).is_err(),
            "coupe de {n} octets dans build_args"
        );
    }
    let shown = format!("{msg:?}");
    assert!(!shown.contains("app_a.example.com"), "{shown}");
    assert!(!shown.contains("xxxxxxxx-sentry"), "{shown}");
}

#[test]
fn git_token_is_masked_in_debug_and_display() {
    let spec = build_spec(DeploymentId::new());
    let token = spec.git_token.clone().unwrap();
    assert_eq!(token.expose(), "ghs_secret-token");
    for shown in [
        format!("{spec:?}"),
        format!("{token}"),
        format!("{token:?}"),
    ] {
        assert!(!shown.contains("ghs_secret-token"), "{shown}");
    }
    let msg = ControlToAgent::Build(spec);
    assert!(!format!("{msg:?}").contains("ghs_secret-token"));
}

fn agent_messages() -> Vec<AgentToControl> {
    let deployment_id = DeploymentId::new();
    let service_id = ServiceId::new();
    let mut messages = vec![
        AgentToControl::Hello {
            version: PROTO_VERSION,
            agent_id: ServerId::new(),
        },
        AgentToControl::LogLine(LogLine {
            target: LogTarget::Deployment(deployment_id),
            stream: LogStream::Stderr,
            timestamp_ms: 1_763_700_000_000,
            line: "listening on :8080, pret".into(),
        }),
        AgentToControl::Metrics(NodeMetrics {
            cpu_percent: 12.5,
            mem_used_bytes: 1 << 30,
            mem_total_bytes: 4 << 30,
            disk_used_bytes: 10 << 30,
            disk_total_bytes: 40 << 30,
            net_rx_bytes: 123,
            net_tx_bytes: 456,
            containers: vec![ContainerMetrics {
                deployment_id,
                service_id,
                cpu_percent: 3.5,
                mem_used_bytes: 64 << 20,
                running: true,
            }],
            components: vec![ComponentMetrics {
                deployment_id,
                service_id,
                name: "redis".into(),
                cpu_percent: None,
                mem_used_bytes: None,
                running: false,
            }],
        }),
        AgentToControl::State(AgentState {
            deployments: vec![RunningDeployment {
                deployment_id,
                service_id,
                image: image(),
                healthy: true,
                serving: true,
                runs_as_root: false,
            }],
            in_progress: vec![DeploymentId::new()],
            outcomes: vec![
                DeploymentOutcome {
                    deployment_id,
                    stage: Stage::Switch,
                    status: StageStatus::Succeeded,
                },
                DeploymentOutcome {
                    deployment_id: DeploymentId::new(),
                    stage: Stage::Healthcheck,
                    status: StageStatus::Failed {
                        message: "5 essai(s) : statut HTTP 503".into(),
                    },
                },
            ],
        }),
        AgentToControl::State(AgentState::default()),
        AgentToControl::Error {
            code: error_code::VERSION_MISMATCH,
            message: "version 2 non prise en charge".into(),
        },
        AgentToControl::NodeInfo(node_info()),
        AgentToControl::NodeInfo(NodeInfo {
            role: NodeRole::Control,
            ..node_info()
        }),
        AgentToControl::EnvironmentRemoved {
            environment_id: EnvironmentId::new(),
        },
    ];
    for outcome in [
        ServerOpOutcome::Done,
        ServerOpOutcome::RootPassword(Zeroizing::new("mot-de-passe-genere".into())),
        ServerOpOutcome::Refused("action non prise en charge".into()),
        ServerOpOutcome::Failed("apt : code 100".into()),
    ] {
        messages.push(AgentToControl::ServerOpResult {
            op_id: Uuid::new_v4(),
            outcome,
        });
    }
    for stage in [
        Stage::Clone,
        Stage::Build,
        Stage::Image,
        Stage::Start,
        Stage::Healthcheck,
        Stage::Switch,
    ] {
        for status in [
            StageStatus::Started,
            StageStatus::Succeeded,
            StageStatus::Failed {
                message: "healthcheck : 503".into(),
            },
            StageStatus::Cancelled,
        ] {
            messages.push(AgentToControl::DeployProgress {
                deployment_id,
                stage,
                status,
            });
        }
    }
    messages
}

#[test]
fn roundtrip_all_messages() {
    for msg in control_messages() {
        let frame = codec::encode(&msg).unwrap();
        assert_eq!(codec::decode::<ControlToAgent>(&frame).unwrap(), msg);
    }
    for msg in agent_messages() {
        let frame = codec::encode(&msg).unwrap();
        assert_eq!(codec::decode::<AgentToControl>(&frame).unwrap(), msg);
    }
    for msg in [
        ProxyReply::Applied { routes: 2 },
        ProxyReply::Rejected {
            reason: "hote invalide".into(),
        },
    ] {
        let frame = codec::encode(&msg).unwrap();
        assert_eq!(codec::decode::<ProxyReply>(&frame).unwrap(), msg);
    }
}

#[test]
fn frame_is_big_endian_length_then_payload() {
    let frame = codec::encode(&ControlToAgent::RequestMetrics).unwrap();
    let len = u32::from_be_bytes(frame[..4].try_into().unwrap()) as usize;
    assert_eq!(len, frame.len() - 4);
}

#[test]
fn hello_is_first_variant_and_version_first_field() {
    // Un pair d'une autre version doit pouvoir lire le Hello : variante 0,
    // version en premier champ, quel que soit le reste du protocole.
    let frame = codec::encode(&AgentToControl::Hello {
        version: 7,
        agent_id: ServerId::new(),
    })
    .unwrap();
    assert_eq!(&frame[4..6], &[0, 7]);
    let frame = codec::encode(&ControlToAgent::Hello { version: 7 }).unwrap();
    assert_eq!(&frame[4..], &[0, 7]);
}

#[test]
fn stop_logs_is_appended_after_build() {
    // Variante ajoutee apres la v1 initiale : rang postcard 9, apres `Build`
    // (8), sans changer le rang des ordres existants.
    let frame = codec::encode(&ControlToAgent::StopLogs {
        target: LogTarget::Deployment(DeploymentId::new()),
    })
    .unwrap();
    assert_eq!(frame[4], 9);
    let frame = codec::encode(&ControlToAgent::RequestMetrics).unwrap();
    assert_eq!(&frame[4..], &[6]);
}

#[test]
fn restart_is_appended_after_stop_logs() {
    // Rang postcard 10, apres `StopLogs` (9) : les rangs existants ne bougent pas.
    let frame = codec::encode(&ControlToAgent::Restart {
        deployment_id: DeploymentId::new(),
    })
    .unwrap();
    assert_eq!(frame[4], 10);
}

#[test]
fn stop_containers_is_appended_after_restart() {
    // Rang postcard 11, apres `Restart` (10) : les rangs existants ne bougent pas.
    let msg = ControlToAgent::StopContainers {
        deployment_id: DeploymentId::new(),
    };
    let frame = codec::encode(&msg).unwrap();
    assert_eq!(frame[4], 11);
    assert_eq!(codec::decode::<ControlToAgent>(&frame).unwrap(), msg);
}

#[test]
fn request_state_is_appended_after_remove_certificate() {
    // Rang postcard 15, apres `RemoveCertificate` (14) : les rangs existants
    // ne bougent pas.
    let frame = codec::encode(&ControlToAgent::RemoveCertificate { host: "a.b".into() }).unwrap();
    assert_eq!(frame[4], 14);
    let frame = codec::encode(&ControlToAgent::RequestState).unwrap();
    assert_eq!(frame[4], 15);
    assert_eq!(
        codec::decode::<ControlToAgent>(&frame).unwrap(),
        ControlToAgent::RequestState
    );
}

#[test]
fn renewed_certificate_is_appended_after_request_state() {
    // Rang postcard 16, apres `RequestState` (15).
    let msg = ControlToAgent::RenewedCertificate {
        cert_pem: "-----BEGIN CERTIFICATE-----".into(),
    };
    let frame = codec::encode(&msg).unwrap();
    assert_eq!(frame[4], 16);
    assert_eq!(codec::decode::<ControlToAgent>(&frame).unwrap(), msg);
    // Variante de la v6, toujours parlee (version minimale acceptee).
    assert_eq!(proto::MIN_PROTO_VERSION, 6);
}

#[test]
fn trusted_cas_is_appended_after_remove_project() {
    // Rang postcard 18, apres `RemoveProject` (17) ; version inchangee (v6).
    let msg = ControlToAgent::TrustedCas {
        ca_pem: "-----BEGIN CERTIFICATE-----".into(),
    };
    let frame = codec::encode(&msg).unwrap();
    assert_eq!(frame[4], 18);
    assert_eq!(codec::decode::<ControlToAgent>(&frame).unwrap(), msg);
    // Variante de la v6, toujours parlee (version minimale acceptee).
    assert_eq!(proto::MIN_PROTO_VERSION, 6);
}

#[test]
fn deploy_without_service_name_from_an_older_peer_still_decodes() {
    // Champ ajoute en fin de `DeploySpec` (dernier champ de `Deploy`) : une
    // trame d'avant ce champ se lit avec `service_name: None`.
    let msg = ControlToAgent::Deploy(DeploySpec {
        deployment_id: DeploymentId::new(),
        service_id: ServiceId::new(),
        image: image(),
        internal_port: Some(8080),
        project_id: ProjectId::new(),
        healthcheck: Healthcheck::default(),
        compose: None,
        service_name: None,
        env: Vec::new(),
        environment_id: None,
        run_as: None,
        read_only_rootfs: false,
    });
    let frame = codec::encode(&msg).unwrap();
    // `service_name`, `env`, `environment_id`, `run_as` (vides = 0) et
    // `read_only_rootfs` (faux = 0) : une trame d'avant ces champs est la
    // meme charge sans ses cinq derniers octets.
    assert_eq!(&frame[frame.len() - 5..], &[0; 5]);
    let old = &frame[4..frame.len() - 5];
    let mut old_frame = (old.len() as u32).to_be_bytes().to_vec();
    old_frame.extend_from_slice(old);
    assert_eq!(codec::decode::<ControlToAgent>(&old_frame).unwrap(), msg);
    // Une charge tronquee ailleurs reste refusee.
    let cut = &frame[4..frame.len() - 6];
    let mut cut_frame = (cut.len() as u32).to_be_bytes().to_vec();
    cut_frame.extend_from_slice(cut);
    assert!(codec::decode::<ControlToAgent>(&cut_frame).is_err());
}

#[test]
fn deploy_without_env_from_an_older_peer_still_decodes() {
    // `env` ajoute apres `service_name`, en fin de `DeploySpec` : une trame
    // d'avant ce champ (charge sans son dernier octet, `env` vide = 0) se
    // lit avec un environnement vide.
    let msg = ControlToAgent::Deploy(DeploySpec {
        deployment_id: DeploymentId::new(),
        service_id: ServiceId::new(),
        image: image(),
        internal_port: Some(8080),
        project_id: ProjectId::new(),
        healthcheck: Healthcheck::default(),
        compose: None,
        service_name: Some("web".into()),
        env: Vec::new(),
        environment_id: None,
        run_as: None,
        read_only_rootfs: false,
    });
    let frame = codec::encode(&msg).unwrap();
    assert_eq!(&frame[frame.len() - 4..], &[0; 4]);
    let old = &frame[4..frame.len() - 4];
    let mut old_frame = (old.len() as u32).to_be_bytes().to_vec();
    old_frame.extend_from_slice(old);
    assert_eq!(codec::decode::<ControlToAgent>(&old_frame).unwrap(), msg);
}

#[test]
fn env_values_never_appear_in_debug() {
    let spec = DeploySpec {
        deployment_id: DeploymentId::new(),
        service_id: ServiceId::new(),
        image: image(),
        internal_port: None,
        project_id: ProjectId::new(),
        healthcheck: Healthcheck::default(),
        compose: None,
        service_name: None,
        env: vec![EnvVar {
            key: "API_KEY".into(),
            value: EnvValue::new("sk_test_TopSecretValue".into()),
        }],
        environment_id: None,
        run_as: None,
        read_only_rootfs: false,
    };
    let dbg = format!("{spec:?}");
    assert!(dbg.contains("API_KEY"), "{dbg}");
    assert!(!dbg.contains("TopSecretValue"), "{dbg}");
    assert_eq!(spec.env[0].value.expose(), "sk_test_TopSecretValue");
    // Aller-retour : la valeur passe bien dans la trame (lien mTLS).
    let msg = ControlToAgent::Deploy(spec);
    let frame = codec::encode(&msg).unwrap();
    assert_eq!(codec::decode::<ControlToAgent>(&frame).unwrap(), msg);
}

/// Trame `frame` sans ses `drop` derniers octets (charge raccourcie).
fn shortened(frame: &[u8], drop: usize) -> Vec<u8> {
    let payload = &frame[4..frame.len() - drop];
    let mut out = (payload.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(payload);
    out
}

fn bare_metrics() -> NodeMetrics {
    NodeMetrics {
        cpu_percent: 1.0,
        mem_used_bytes: 2,
        mem_total_bytes: 3,
        disk_used_bytes: 4,
        disk_total_bytes: 5,
        net_rx_bytes: 6,
        net_tx_bytes: 7,
        containers: Vec::new(),
        components: Vec::new(),
    }
}

#[test]
fn metrics_without_containers_from_an_older_agent_still_decode() {
    // `containers` puis `components` ajoutes en fin de `NodeMetrics` (dernier
    // champ de `Metrics`) : une trame d'avant ces champs est la meme charge
    // sans ses derniers octets (liste vide = 0), et se lit avec des listes
    // vides.
    let msg = AgentToControl::Metrics(bare_metrics());
    let frame = codec::encode(&msg).unwrap();
    assert_eq!(&frame[frame.len() - 2..], &[0, 0]);
    // Agent d'avant `components` (avec `containers`).
    assert_eq!(
        codec::decode::<AgentToControl>(&shortened(&frame, 1)).unwrap(),
        msg
    );
    // Agent d'avant `containers`.
    assert_eq!(
        codec::decode::<AgentToControl>(&shortened(&frame, 2)).unwrap(),
        msg
    );
    // Une charge tronquee ailleurs, ou suivie d'octets en trop, reste refusee.
    assert!(codec::decode::<AgentToControl>(&shortened(&frame, 3)).is_err());
    let mut longer = frame[4..].to_vec();
    longer.push(0);
    let mut longer_frame = (longer.len() as u32).to_be_bytes().to_vec();
    longer_frame.extend_from_slice(&longer);
    assert!(codec::decode::<AgentToControl>(&longer_frame).is_err());
}

/// Agent d'avant `components` qui mesure des conteneurs servis : sa trame se
/// lit avec ses conteneurs et une liste `components` vide ; une trame
/// actuelle garde ses autres conteneurs Compose.
#[test]
fn metrics_components_round_trip_and_older_frames_keep_containers() {
    let container = ContainerMetrics {
        deployment_id: DeploymentId::new(),
        service_id: ServiceId::new(),
        cpu_percent: 12.5,
        mem_used_bytes: 64 << 20,
        running: true,
    };
    let older = AgentToControl::Metrics(NodeMetrics {
        containers: vec![container.clone()],
        ..bare_metrics()
    });
    let frame = codec::encode(&older).unwrap();
    assert_eq!(frame.last(), Some(&0), "components vide en fin de charge");
    assert_eq!(
        codec::decode::<AgentToControl>(&shortened(&frame, 1)).unwrap(),
        older
    );

    let current = AgentToControl::Metrics(NodeMetrics {
        containers: vec![container.clone()],
        components: vec![ComponentMetrics {
            deployment_id: container.deployment_id,
            service_id: container.service_id,
            name: "postgres".into(),
            cpu_percent: Some(3.25),
            mem_used_bytes: Some(256 << 20),
            running: true,
        }],
        ..bare_metrics()
    });
    let frame = codec::encode(&current).unwrap();
    assert_eq!(codec::decode::<AgentToControl>(&frame).unwrap(), current);
    // Coupee au milieu de `components` : refusee.
    assert!(codec::decode::<AgentToControl>(&shortened(&frame, 3)).is_err());
}

#[test]
fn decode_rejects_oversize_frame() {
    assert_eq!(MAX_FRAME_LEN, 4 * 1024 * 1024);
    let mut frame = ((MAX_FRAME_LEN + 1) as u32).to_be_bytes().to_vec();
    frame.extend_from_slice(&[0; 16]);
    assert!(matches!(
        codec::decode::<AgentToControl>(&frame),
        Err(codec::Error::Oversize(n)) if n == MAX_FRAME_LEN + 1
    ));
    assert!(matches!(
        codec::payload_len(u32::MAX.to_be_bytes()),
        Err(codec::Error::Oversize(_))
    ));
}

#[test]
fn encode_rejects_oversize_message() {
    let msg = AgentToControl::Error {
        code: error_code::INTERNAL,
        message: "x".repeat(MAX_FRAME_LEN),
    };
    assert!(matches!(
        codec::encode(&msg),
        Err(codec::Error::Oversize(_))
    ));
}

#[test]
fn decode_rejects_truncated_and_trailing_bytes() {
    let frame = codec::encode(&ControlToAgent::RequestMetrics).unwrap();
    assert!(codec::decode::<ControlToAgent>(&frame[..3]).is_err());
    let mut longer = frame.to_vec();
    longer.push(0);
    assert!(codec::decode::<ControlToAgent>(&longer).is_err());
    let frame = codec::encode(&ControlToAgent::Pull { image: image() }).unwrap();
    assert!(codec::decode::<ControlToAgent>(&frame[..frame.len() - 1]).is_err());
}

#[tokio::test]
async fn read_frame_checks_length_before_reading_payload() {
    // Annonce 4 Gio sans les envoyer : refus immediat, sans allocation.
    let mut input: &[u8] = &u32::MAX.to_be_bytes();
    assert!(matches!(
        codec::read_frame::<_, AgentToControl>(&mut input).await,
        Err(codec::Error::Oversize(_))
    ));
}

#[tokio::test]
async fn write_then_read_frames_over_a_stream() {
    let (mut a, mut b) = tokio::io::duplex(1024);
    codec::write_frame(&mut a, &ControlToAgent::RequestMetrics)
        .await
        .unwrap();
    codec::write_frame(&mut a, &ControlToAgent::Hello { version: 1 })
        .await
        .unwrap();
    drop(a);
    assert_eq!(
        codec::read_frame::<_, ControlToAgent>(&mut b)
            .await
            .unwrap(),
        Some(ControlToAgent::RequestMetrics)
    );
    assert_eq!(
        codec::read_frame::<_, ControlToAgent>(&mut b)
            .await
            .unwrap(),
        Some(ControlToAgent::Hello { version: 1 })
    );
    // Fin propre entre deux trames.
    assert_eq!(
        codec::read_frame::<_, ControlToAgent>(&mut b)
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn read_frame_reports_eof_inside_a_frame() {
    let frame = codec::encode(&ControlToAgent::Pull { image: image() }).unwrap();
    let mut input: &[u8] = &frame[..frame.len() - 2];
    assert!(
        codec::read_frame::<_, ControlToAgent>(&mut input)
            .await
            .is_err()
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(10_000))]

    #[test]
    fn decode_rejects_garbage_without_panic(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
        let _ = codec::decode::<ControlToAgent>(&bytes);
        let _ = codec::decode::<AgentToControl>(&bytes);
        // Avec un prefixe de longueur coherent, la charge utile est decodee.
        let mut framed = (bytes.len() as u32).to_be_bytes().to_vec();
        framed.extend_from_slice(&bytes);
        let _ = codec::decode::<ControlToAgent>(&framed);
        let _ = codec::decode::<AgentToControl>(&framed);
    }
}

#[tokio::test]
async fn read_frame_announcing_max_without_payload_is_framing_error() {
    let mut input: &[u8] = &(MAX_FRAME_LEN as u32).to_be_bytes();
    assert!(matches!(
        codec::read_frame::<_, AgentToControl>(&mut input).await,
        Err(codec::Error::Framing)
    ));
}

#[tokio::test]
async fn read_frame_reads_a_frame_close_to_the_maximum() {
    let msg = AgentToControl::Error {
        code: error_code::INTERNAL,
        message: "x".repeat(MAX_FRAME_LEN - 16),
    };
    let frame = codec::encode(&msg).unwrap();
    let mut input: &[u8] = &frame;
    assert_eq!(
        codec::read_frame::<_, AgentToControl>(&mut input)
            .await
            .unwrap(),
        Some(msg)
    );
}

/// Trame de la charge `payload` (prefixe de longueur compris).
fn framed(payload: &[u8]) -> Vec<u8> {
    let mut frame = (payload.len() as u32).to_be_bytes().to_vec();
    frame.extend_from_slice(payload);
    frame
}

/// Trame d'un message sans ses `n` derniers octets de charge.
fn cut_tail<T: serde::Serialize>(msg: &T, n: usize) -> Vec<u8> {
    let frame = codec::encode(msg).unwrap();
    framed(&frame[4..frame.len() - n])
}

fn deploy_spec() -> DeploySpec {
    DeploySpec {
        deployment_id: DeploymentId::new(),
        service_id: ServiceId::new(),
        image: image(),
        internal_port: Some(8080),
        project_id: ProjectId::new(),
        healthcheck: Healthcheck::default(),
        compose: None,
        service_name: Some("web".into()),
        env: vec![EnvVar {
            key: "A".into(),
            value: EnvValue::new("b".into()),
        }],
        environment_id: Some(EnvironmentId::new()),
        run_as: Some("1000:1000".into()),
        read_only_rootfs: true,
    }
}

#[test]
fn v6_variants_are_appended_in_order() {
    let frame = codec::encode(&ControlToAgent::RemoveProject {
        project_id: ProjectId::new(),
        purge_volumes: true,
    })
    .unwrap();
    // Apres `RenewedCertificate` (16).
    assert_eq!(frame[4], 17);
    let frame = codec::encode(&AgentToControl::DeploymentRemoved {
        deployment_id: DeploymentId::new(),
    })
    .unwrap();
    // Apres `Certificate` (6).
    assert_eq!(frame[4], 7);
    let frame = codec::encode(&AgentToControl::ProjectRemoved {
        project_id: ProjectId::new(),
    })
    .unwrap();
    assert_eq!(frame[4], 8);
}

#[test]
fn v7_variants_are_appended_in_order() {
    let frame = codec::encode(&ControlToAgent::ServerOp {
        op_id: Uuid::new_v4(),
        op: ServerOp::Reboot,
    })
    .unwrap();
    // Apres `TrustedCas` (18).
    assert_eq!(frame[4], 19);
    let frame = codec::encode(&AgentToControl::NodeInfo(node_info())).unwrap();
    // Apres `ProjectRemoved` (8).
    assert_eq!(frame[4], 9);
    let frame = codec::encode(&AgentToControl::ServerOpResult {
        op_id: Uuid::new_v4(),
        outcome: ServerOpOutcome::Done,
    })
    .unwrap();
    assert_eq!(frame[4], 10);
}

/// Retrait d'un environnement (v8, non publiee) : en fin d'enum, apres
/// `SignedServerOp` (20) et `ServerOpResult` (10) ; aller-retour.
#[test]
fn remove_environment_is_appended_in_v8() {
    let project_id = ProjectId::new();
    let environment_id = EnvironmentId::new();
    for (purge_volumes, deployments) in [
        (false, Vec::new()),
        (true, vec![DeploymentId::new(), DeploymentId::new()]),
    ] {
        let msg = ControlToAgent::RemoveEnvironment {
            project_id,
            environment_id,
            purge_volumes,
            deployments,
        };
        let frame = codec::encode(&msg).unwrap();
        assert_eq!(frame[4], 21, "rang de RemoveEnvironment");
        assert_eq!(codec::decode::<ControlToAgent>(&frame).unwrap(), msg);
        assert_eq!(msg.validate(), Ok(()));
    }
    let msg = AgentToControl::EnvironmentRemoved { environment_id };
    let frame = codec::encode(&msg).unwrap();
    assert_eq!(frame[4], 11, "rang de EnvironmentRemoved");
    assert_eq!(codec::decode::<AgentToControl>(&frame).unwrap(), msg);
    assert_eq!(msg.validate(), Ok(()));
}

/// Liste des deploiements bornee a la reception : `MAX_REMOVE_DEPLOYMENTS`
/// accepte, un de plus refuse (decodable, mais jamais execute).
#[test]
fn remove_environment_deployments_are_bounded() {
    assert_eq!(MAX_REMOVE_DEPLOYMENTS, 1024);
    let msg = |n: usize| ControlToAgent::RemoveEnvironment {
        project_id: ProjectId::new(),
        environment_id: EnvironmentId::new(),
        purge_volumes: false,
        deployments: (0..n).map(|_| DeploymentId::new()).collect(),
    };
    let edge = msg(MAX_REMOVE_DEPLOYMENTS);
    assert_eq!(edge.validate(), Ok(()));
    let frame = codec::encode(&edge).unwrap();
    assert_eq!(codec::decode::<ControlToAgent>(&frame).unwrap(), edge);
    let over = msg(MAX_REMOVE_DEPLOYMENTS + 1);
    assert!(over.validate().is_err());
    let frame = codec::encode(&over).unwrap();
    assert!(
        codec::decode::<ControlToAgent>(&frame)
            .unwrap()
            .validate()
            .is_err()
    );
}

/// Jamais envoye a un agent v6 ou v7 : il ne le lirait pas.
#[test]
fn min_version_gates_remove_environment() {
    for purge_volumes in [false, true] {
        let msg = ControlToAgent::RemoveEnvironment {
            project_id: ProjectId::new(),
            environment_id: EnvironmentId::new(),
            purge_volumes,
            deployments: vec![DeploymentId::new()],
        };
        assert_eq!(min_version(&msg), 8);
    }
    // Les ordres de retrait plus anciens restent en v6 (repli).
    assert_eq!(
        min_version(&ControlToAgent::RemoveProject {
            project_id: ProjectId::new(),
            purge_volumes: false,
        }),
        6
    );
    assert_eq!(
        min_version(&ControlToAgent::RemoveDeployment {
            deployment_id: DeploymentId::new(),
        }),
        6
    );
}

#[test]
fn negotiate_accepts_6_to_8_only() {
    assert_eq!(PROTO_VERSION, 8);
    assert_eq!(MIN_PROTO_VERSION, 6);
    assert_eq!(negotiate(0), None);
    assert_eq!(negotiate(5), None);
    assert_eq!(negotiate(6), Some(6));
    assert_eq!(negotiate(7), Some(7));
    assert_eq!(negotiate(8), Some(8));
    assert_eq!(negotiate(9), Some(8));
    assert_eq!(negotiate(u16::MAX), Some(8));
}

#[test]
fn min_version_gates_server_op() {
    let op = ControlToAgent::ServerOp {
        op_id: Uuid::new_v4(),
        op: ServerOp::Reboot,
    };
    assert_eq!(min_version(&op), 7);
    for msg in control_messages() {
        match &msg {
            ControlToAgent::ServerOp { .. } => {}
            ControlToAgent::SignedServerOp { .. } | ControlToAgent::RemoveEnvironment { .. } => {
                assert_eq!(min_version(&msg), 8, "{msg:?}")
            }
            ControlToAgent::Build(spec) if spec.build_args.is_some() => {
                assert_eq!(min_version(&msg), 8, "{msg:?}")
            }
            _ => assert_eq!(min_version(&msg), 6, "{msg:?}"),
        }
    }
    assert_eq!(
        min_version(&ControlToAgent::TrustedCas {
            ca_pem: String::new()
        }),
        6
    );
}

#[test]
fn received_messages_within_limits_are_valid() {
    for msg in control_messages() {
        assert_eq!(msg.validate(), Ok(()), "{msg:?}");
    }
    for msg in agent_messages() {
        assert_eq!(msg.validate(), Ok(()), "{msg:?}");
    }
}

#[test]
fn node_info_fields_are_bounded() {
    let long = "a".repeat(MAX_NODE_INFO_FIELD + 1);
    let edge = "a".repeat(MAX_NODE_INFO_FIELD);
    let msg = |info| AgentToControl::NodeInfo(info);
    assert!(
        msg(NodeInfo {
            hostname: edge.clone(),
            agent_version: edge.clone(),
            os: edge.clone(),
            kernel: edge.clone(),
            arch: edge,
            ..node_info()
        })
        .validate()
        .is_ok()
    );
    for info in [
        NodeInfo {
            agent_version: long.clone(),
            ..node_info()
        },
        NodeInfo {
            hostname: long.clone(),
            ..node_info()
        },
        NodeInfo {
            os: long.clone(),
            ..node_info()
        },
        NodeInfo {
            kernel: long.clone(),
            ..node_info()
        },
        NodeInfo {
            arch: long.clone(),
            ..node_info()
        },
    ] {
        assert!(msg(info).validate().is_err());
    }
}

#[test]
fn server_op_keys_are_bounded() {
    let op = |keys: Vec<String>| ControlToAgent::ServerOp {
        op_id: Uuid::new_v4(),
        op: ServerOp::SetSshKeys { keys },
    };
    let key = "k".repeat(MAX_SSH_KEY_LEN);
    assert!(op(vec![key.clone(); MAX_SSH_KEYS]).validate().is_ok());
    assert!(op(vec![key.clone(); MAX_SSH_KEYS + 1]).validate().is_err());
    assert!(op(vec![format!("{key}k")]).validate().is_err());
    let update = |version: String| ControlToAgent::ServerOp {
        op_id: Uuid::new_v4(),
        op: ServerOp::AgentUpdate { version },
    };
    assert!(update("a".repeat(MAX_NODE_INFO_FIELD)).validate().is_ok());
    assert!(
        update("a".repeat(MAX_NODE_INFO_FIELD + 1))
            .validate()
            .is_err()
    );
}

#[test]
fn server_op_outcome_texts_are_bounded() {
    let result = |outcome| AgentToControl::ServerOpResult {
        op_id: Uuid::new_v4(),
        outcome,
    };
    let edge = "a".repeat(MAX_OUTCOME_TEXT);
    let long = "a".repeat(MAX_OUTCOME_TEXT + 1);
    for make in [
        (|t| ServerOpOutcome::RootPassword(Zeroizing::new(t))) as fn(String) -> ServerOpOutcome,
        ServerOpOutcome::Refused,
        ServerOpOutcome::Failed,
    ] {
        assert!(result(make(edge.clone())).validate().is_ok());
        assert!(result(make(long.clone())).validate().is_err());
    }
}

#[test]
fn root_password_is_masked_in_debug() {
    let msg = AgentToControl::ServerOpResult {
        op_id: Uuid::new_v4(),
        outcome: ServerOpOutcome::RootPassword(Zeroizing::new("s3cret-root".into())),
    };
    assert!(!format!("{msg:?}").contains("s3cret-root"));
    // Le mot de passe passe bien sur le fil (aller-retour) malgre le masque.
    let frame = codec::encode(&msg).unwrap();
    assert_eq!(codec::decode::<AgentToControl>(&frame).unwrap(), msg);
}

/// Charge postcard d'un `ServerOp::SetSshKeys` annoncant `count` cles
/// vides (1 octet chacune), dans une trame complete.
fn set_ssh_keys_frame(count: u32) -> Vec<u8> {
    let empty = codec::encode(&ControlToAgent::ServerOp {
        op_id: Uuid::nil(),
        op: ServerOp::SetSshKeys { keys: Vec::new() },
    })
    .unwrap();
    // Derniere octet de la charge : longueur 0 de `keys` (varint).
    let mut payload = empty[4..empty.len() - 1].to_vec();
    let mut n = count;
    loop {
        let byte = (n & 0x7f) as u8;
        n >>= 7;
        if n == 0 {
            payload.push(byte);
            break;
        }
        payload.push(byte | 0x80);
    }
    payload.resize(payload.len() + count as usize, 0);
    let mut frame = (payload.len() as u32).to_be_bytes().to_vec();
    frame.extend_from_slice(&payload);
    frame
}

#[test]
fn ssh_keys_count_is_bounded_at_decoding() {
    // A la limite : lu.
    let frame = set_ssh_keys_frame(MAX_SSH_KEYS as u32);
    let Ok(ControlToAgent::ServerOp {
        op: ServerOp::SetSshKeys { keys },
        ..
    }) = codec::decode::<ControlToAgent>(&frame)
    else {
        panic!("liste de {MAX_SSH_KEYS} cles refusee");
    };
    assert_eq!(keys.len(), MAX_SSH_KEYS);
    // Au-dela : refuse au decodage, avant toute allocation de la liste
    // (un million de chaines vides tient dans une trame de 4 Mio).
    for count in [MAX_SSH_KEYS as u32 + 1, 1_000_000] {
        assert!(matches!(
            codec::decode::<ControlToAgent>(&set_ssh_keys_frame(count)),
            Err(codec::Error::Malformed)
        ));
    }
    // Une liste trop longue construite en memoire ne se relit pas non plus.
    let frame = codec::encode(&ControlToAgent::ServerOp {
        op_id: Uuid::new_v4(),
        op: ServerOp::SetSshKeys {
            keys: vec!["k".into(); MAX_SSH_KEYS + 1],
        },
    })
    .unwrap();
    assert!(codec::decode::<ControlToAgent>(&frame).is_err());
}

/// Toutes les sous-variantes de `ServerOp`. Le `match` sans `_` ne compile
/// plus quand une sous-variante est ajoutee : l'ajouter ici, et decider de
/// sa version dans `proto::min_version`.
fn every_server_op() -> Vec<ServerOp> {
    let ops = vec![
        ServerOp::Reboot,
        ServerOp::SystemUpdate,
        ServerOp::AgentUpdate {
            version: "0.2.0".into(),
        },
        ServerOp::SetSshKeys { keys: Vec::new() },
        ServerOp::ResetRootPassword,
    ];
    for op in &ops {
        match op {
            ServerOp::Reboot
            | ServerOp::SystemUpdate
            | ServerOp::AgentUpdate { .. }
            | ServerOp::SetSshKeys { .. }
            | ServerOp::ResetRootPassword => {}
        }
    }
    ops
}

#[test]
fn every_server_op_needs_version_7() {
    let ops = every_server_op();
    assert_eq!(ops.len(), 5);
    for op in ops {
        let msg = ControlToAgent::ServerOp {
            op_id: Uuid::new_v4(),
            op,
        };
        assert_eq!(min_version(&msg), 7, "{msg:?}");
    }
}

#[test]
fn existing_variant_indices_are_unchanged() {
    let d = DeploymentId::new();
    let rank = |m: ControlToAgent| codec::encode(&m).unwrap()[4];
    assert_eq!(rank(ControlToAgent::Hello { version: 6 }), 0);
    assert_eq!(rank(ControlToAgent::Deploy(deploy_spec())), 1);
    assert_eq!(rank(ControlToAgent::Stop { deployment_id: d }), 2);
    assert_eq!(rank(ControlToAgent::RequestMetrics), 6);
    assert_eq!(
        rank(ControlToAgent::RemoveDeployment { deployment_id: d }),
        7
    );
    assert_eq!(rank(ControlToAgent::Build(build_spec(d))), 8);
    assert_eq!(rank(ControlToAgent::RequestState), 15);
    let rank = |m: AgentToControl| codec::encode(&m).unwrap()[4];
    assert_eq!(
        rank(AgentToControl::Hello {
            version: 6,
            agent_id: ServerId::new()
        }),
        0
    );
    assert_eq!(
        rank(AgentToControl::Error {
            code: 1,
            message: String::new()
        }),
        5
    );
    assert_eq!(
        rank(AgentToControl::Certificate {
            host: "a".into(),
            outcome: CertificateOutcome::Missing
        }),
        6
    );
}

#[test]
fn buildspec_v5_frame_reads_none_ids() {
    // Trame v5 : la charge s'arrete apres `root_directory`.
    let msg = ControlToAgent::Build(BuildSpec {
        project_id: None,
        environment_id: None,
        ..build_spec(DeploymentId::new())
    });
    assert_eq!(
        codec::decode::<ControlToAgent>(&cut_tail(&msg, 2)).unwrap(),
        msg
    );
    // Sans `root_directory` non plus (trame d'avant lui).
    let msg = ControlToAgent::Build(BuildSpec {
        root_directory: None,
        project_id: None,
        environment_id: None,
        ..build_spec(DeploymentId::new())
    });
    assert_eq!(
        codec::decode::<ControlToAgent>(&cut_tail(&msg, 3)).unwrap(),
        msg
    );
    // `project_id` present, `environment_id` absent.
    let msg = ControlToAgent::Build(BuildSpec {
        project_id: Some(ProjectId::new()),
        environment_id: None,
        ..build_spec(DeploymentId::new())
    });
    assert_eq!(
        codec::decode::<ControlToAgent>(&cut_tail(&msg, 1)).unwrap(),
        msg
    );
}

#[test]
fn truncated_field_is_an_error() {
    // Charge : [..., 1, 8, "apps/web", 0, 0]. On coupe un octet au milieu de
    // `root_directory` (et les deux etiquettes qui suivent) : erreur.
    let msg = BuildSpec {
        project_id: None,
        environment_id: None,
        ..build_spec(DeploymentId::new())
    };
    let msg = ControlToAgent::Build(msg);
    assert!(codec::decode::<ControlToAgent>(&cut_tail(&msg, 3)).is_err());
    // Coupe dans un identifiant de projet ou d'environnement.
    let msg = ControlToAgent::Build(BuildSpec {
        project_id: Some(ProjectId::new()),
        environment_id: Some(EnvironmentId::new()),
        ..build_spec(DeploymentId::new())
    });
    let full = codec::encode(&msg).unwrap();
    // Par identifiant : 1 etiquette + 17 octets (longueur comprise).
    for n in (1..=17).chain(19..=35) {
        assert!(
            codec::decode::<ControlToAgent>(&framed(&full[4..full.len() - n])).is_err(),
            "coupe de {n} octets"
        );
    }
    // Meme regle pour `DeploySpec` : coupe dans `run_as`.
    let msg = ControlToAgent::Deploy(deploy_spec());
    for n in 2..=("1000:1000".len() + 1) {
        assert!(
            codec::decode::<ControlToAgent>(&cut_tail(&msg, n)).is_err(),
            "coupe de {n} octets dans run_as"
        );
    }
}

#[test]
fn trailing_bytes_rejected() {
    for msg in [
        ControlToAgent::Build(build_spec(DeploymentId::new())),
        ControlToAgent::Deploy(deploy_spec()),
    ] {
        let mut frame = codec::encode(&msg).unwrap().to_vec();
        frame.push(0);
        let len = (frame.len() - 4) as u32;
        frame[..4].copy_from_slice(&len.to_be_bytes());
        assert!(codec::decode::<ControlToAgent>(&frame).is_err());
    }
}

#[test]
fn deploy_v5_frame_reads_defaults_for_new_fields() {
    let msg = ControlToAgent::Deploy(DeploySpec {
        environment_id: None,
        run_as: None,
        read_only_rootfs: false,
        ..deploy_spec()
    });
    // Trame v5 : sans `environment_id`, `run_as` ni `read_only_rootfs`.
    assert_eq!(
        codec::decode::<ControlToAgent>(&cut_tail(&msg, 3)).unwrap(),
        msg
    );
    // Trame sans `run_as` ni `read_only_rootfs`.
    let msg = ControlToAgent::Deploy(DeploySpec {
        run_as: None,
        read_only_rootfs: false,
        ..deploy_spec()
    });
    assert_eq!(
        codec::decode::<ControlToAgent>(&cut_tail(&msg, 2)).unwrap(),
        msg
    );
    // `run_as` present, `read_only_rootfs` absent.
    let msg = ControlToAgent::Deploy(DeploySpec {
        read_only_rootfs: false,
        ..deploy_spec()
    });
    assert_eq!(
        codec::decode::<ControlToAgent>(&cut_tail(&msg, 1)).unwrap(),
        msg
    );
}

#[test]
fn new_fields_and_messages_roundtrip() {
    let project_id = ProjectId::new();
    for msg in [
        ControlToAgent::RemoveProject {
            project_id,
            purge_volumes: false,
        },
        ControlToAgent::RemoveProject {
            project_id,
            purge_volumes: true,
        },
        ControlToAgent::Deploy(deploy_spec()),
        ControlToAgent::Build(build_spec(DeploymentId::new())),
    ] {
        let frame = codec::encode(&msg).unwrap();
        assert_eq!(codec::decode::<ControlToAgent>(&frame).unwrap(), msg);
    }
    for msg in [
        AgentToControl::DeploymentRemoved {
            deployment_id: DeploymentId::new(),
        },
        AgentToControl::ProjectRemoved { project_id },
    ] {
        let frame = codec::encode(&msg).unwrap();
        assert_eq!(codec::decode::<AgentToControl>(&frame).unwrap(), msg);
    }
}

#[test]
fn running_deployment_runs_as_root_roundtrips_and_defaults_to_false() {
    let d = RunningDeployment {
        deployment_id: DeploymentId::new(),
        service_id: ServiceId::new(),
        image: image(),
        healthy: true,
        serving: true,
        runs_as_root: true,
    };
    let frame = codec::encode(&d).unwrap();
    assert_eq!(codec::decode::<RunningDeployment>(&frame).unwrap(), d);
    // Trame plus ancienne : sans le dernier octet.
    let read = codec::decode::<RunningDeployment>(&cut_tail(&d, 1)).unwrap();
    assert!(!read.runs_as_root);
    assert_eq!(read.deployment_id, d.deployment_id);
}

#[test]
fn deploy_cut_is_read_only_at_a_field_boundary() {
    // 200 variables : la longueur de `env` tient sur deux octets (0xC8 0x01).
    let env: Vec<EnvVar> = (0..200)
        .map(|i| EnvVar {
            key: format!("K{i}"),
            value: EnvValue::new("v".into()),
        })
        .collect();
    let full_spec = DeploySpec {
        env,
        ..deploy_spec()
    };
    let payload_len = |spec: &DeploySpec| {
        codec::encode(&ControlToAgent::Deploy(spec.clone()))
            .unwrap()
            .len()
            - 4
    };
    let empty = DeploySpec {
        service_name: None,
        env: Vec::new(),
        environment_id: None,
        run_as: None,
        read_only_rootfs: false,
        ..full_spec.clone()
    };
    // Debut de `service_name` : les cinq champs de fin valent un octet chacun.
    let service_name = payload_len(&empty) - 5;
    let env_start = service_name + 1 + 1 + "web".len();
    let full = payload_len(&full_spec);
    // environment_id (1 + 17), run_as (1 + 1 + 9), read_only_rootfs (1).
    let env_id = full - 1 - 11 - 18;
    let run_as = full - 1 - 11;
    let rootfs = full - 1;
    assert!(env_id > env_start + 2);
    let boundaries = [service_name, env_start, env_id, run_as, rootfs];
    let msg = ControlToAgent::Deploy(full_spec);
    for n in 1..=full {
        let cut = full - n;
        let result = codec::decode::<ControlToAgent>(&cut_tail(&msg, n));
        let ok = result.is_ok();
        assert_eq!(
            ok,
            boundaries.contains(&cut),
            "coupe a l'octet {cut} sur {full}"
        );
    }
    // Defauts a la frontiere de `env` : variables absentes, champs suivants
    // par defaut ; a l'octet suivant (milieu de la longueur) : erreur.
    let Ok(ControlToAgent::Deploy(d)) =
        codec::decode::<ControlToAgent>(&cut_tail(&msg, full - env_start))
    else {
        panic!("trame d'un pair plus ancien refusee");
    };
    assert!(d.env.is_empty() && d.environment_id.is_none() && d.run_as.is_none());
    assert!(codec::decode::<ControlToAgent>(&cut_tail(&msg, full - env_start - 1)).is_err());
}

/// Encodage postcard d'une `Route` fige octet par octet : un changement
/// silencieux des champs (ordre, ajout, type) casse ce test au lieu de
/// decaler en production la lecture des routes suivantes d'une table.
#[test]
fn route_wire_encoding_is_pinned() {
    let route = Route {
        host: "p.example".into(),
        path_prefix: "/".into(),
        upstreams: Vec::new(),
        redirect_to: None,
        tls: TlsMode::Acme,
        service: None,
        panel_confirmed: true,
    };
    let mut want = vec![9];
    want.extend_from_slice(b"p.example");
    want.extend_from_slice(&[1, b'/']);
    // upstreams vide, redirect_to None, TlsMode::Acme, service None,
    // panel_confirmed vrai (dernier champ).
    want.extend_from_slice(&[0, 0, 0, 0, 1]);
    let bytes = postcard::to_stdvec(&route).unwrap();
    assert_eq!(bytes, want);
    assert_eq!(postcard::from_bytes::<Route>(&bytes).unwrap(), route);
    let unconfirmed = Route {
        panel_confirmed: false,
        ..route
    };
    let mut want_false = want.clone();
    *want_false.last_mut().unwrap() = 0;
    assert_eq!(postcard::to_stdvec(&unconfirmed).unwrap(), want_false);
    // Table entiere : chaque route porte son champ, rien n'est decale.
    let table = ControlToAgent::ApplyRoutes(vec![unconfirmed.clone(), unconfirmed]);
    let bytes = postcard::to_stdvec(&table).unwrap();
    assert_eq!(
        &bytes[bytes.len() - 2 * want.len()..][..want.len()],
        &want_false[..]
    );
    assert_eq!(
        postcard::from_bytes::<ControlToAgent>(&bytes).unwrap(),
        table
    );
}

/// Ordre signe (v8, revue T12 I2) : apres `ServerOp` (rang 20), version 8,
/// aller-retour, action relue strictement.
#[test]
fn signed_server_op_is_v8_and_decodes_strictly() {
    let op = ServerOp::AgentUpdate {
        version: "v0.2.0".into(),
    };
    let msg = signed_order(&op);
    assert_eq!(min_version(&msg), 8);
    let frame = codec::encode(&msg).unwrap();
    assert_eq!(frame[4], 20, "rang de SignedServerOp");
    assert_eq!(codec::decode::<ControlToAgent>(&frame).unwrap(), msg);
    let ControlToAgent::SignedServerOp { signed } = &msg else {
        unreachable!()
    };
    assert_eq!(decode_server_op(&signed.op), Ok(op));
    assert_eq!(msg.validate(), Ok(()));

    // Octets en trop, illisibles, ou action hors limites : refuses.
    let mut trailing = signed.clone();
    trailing.op.push(0);
    assert!(decode_server_op(&trailing.op).is_err());
    assert!(
        ControlToAgent::SignedServerOp { signed: trailing }
            .validate()
            .is_err()
    );
    assert!(decode_server_op(&[0xff, 0xff]).is_err());
    let long = signed_order(&ServerOp::SetSshKeys {
        keys: vec!["k".repeat(MAX_SSH_KEY_LEN + 1)],
    });
    assert!(long.validate().is_err());
    let mut huge = signed.clone();
    huge.op = vec![0; shared::opsig::MAX_OP_BYTES + 1];
    assert!(
        ControlToAgent::SignedServerOp { signed: huge }
            .validate()
            .is_err()
    );
    // Chaque action s'encode.
    for op in every_server_op() {
        assert_eq!(decode_server_op(&encode_server_op(&op).unwrap()), Ok(op));
    }
}

/// Graine du fuzz (`crates/proto/fuzz/seeds/decode`) : trame complete d'un
/// `SignedServerOp` valide (`validate`), pour que libFuzzer atteigne
/// l'enveloppe signee et l'action qu'elle porte des le depart. La signature
/// n'est pas verifiee par le decodeur : octets fixes, graine deterministe.
/// Regenerer : `CIPHERA_BLESS_FUZZ_SEEDS=1 cargo test -p proto --test codec`.
#[test]
fn fuzz_seed_signed_server_op_is_current() {
    use shared::opsig::{Alg, SignedOp};
    let op = ServerOp::SetSshKeys {
        keys: vec![
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGZ1enotc2VlZC1rZXktbm90LXJlYWwtMDAwMDA fuzz"
                .into(),
        ],
    };
    let msg = ControlToAgent::SignedServerOp {
        signed: SignedOp {
            alg: Alg::Ed25519,
            op_id: Uuid::from_u128(0x0123_4567_89ab_4cde_8f01_2345_6789_abcd),
            server_id: Uuid::from_u128(0xfedc_ba98_7654_4321_8fed_cba9_8765_4321),
            not_after: 1_800_000_000,
            op: encode_server_op(&op).unwrap(),
            signature: vec![0x5a; 64],
        },
    };
    assert_eq!(msg.validate(), Ok(()));
    let frame = codec::encode(&msg).unwrap();
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fuzz/seeds/decode/signed-server-op");
    if std::env::var_os("CIPHERA_BLESS_FUZZ_SEEDS").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &frame).unwrap();
    }
    let seed = std::fs::read(&path).expect("graine du fuzz absente");
    assert_eq!(seed, frame, "graine du fuzz perimee");
    assert_eq!(codec::decode::<ControlToAgent>(&seed).unwrap(), msg);
}

/// Graines du fuzz pour les autres variantes v7/v8 (`ServerOp` non signe,
/// ordres signes de chaque action, `NodeInfo`, `ServerOpResult` de chaque
/// issue, `Build` avec `build_args`, `RemoveEnvironment` avec et sans purge,
/// `EnvironmentRemoved`) : trames completes et valides, a
/// identifiants fixes, pour que libFuzzer parte de chaque nouvelle forme.
/// Regenerer : `CIPHERA_BLESS_FUZZ_SEEDS=1 cargo test -p proto --test codec`.
#[test]
fn fuzz_seeds_v7_v8_are_current() {
    use shared::opsig::{Alg, SignedOp};
    let op_id = Uuid::from_u128(0x0123_4567_89ab_4cde_8f01_2345_6789_abcd);
    let server_id = Uuid::from_u128(0xfedc_ba98_7654_4321_8fed_cba9_8765_4321);
    let signed = |op: &ServerOp| ControlToAgent::SignedServerOp {
        signed: SignedOp {
            alg: Alg::Ed25519,
            op_id,
            server_id,
            not_after: 1_800_000_000,
            op: encode_server_op(op).unwrap(),
            signature: vec![0x5a; 64],
        },
    };
    let names = [
        "reboot",
        "system-update",
        "agent-update",
        "set-ssh-keys",
        "reset-root-password",
    ];
    let ops = every_server_op();
    assert_eq!(ops.len(), names.len(), "une graine par action");
    let mut control: Vec<(String, ControlToAgent)> = Vec::new();
    for (name, op) in names.iter().zip(&ops) {
        control.push((
            format!("server-op-{name}"),
            ControlToAgent::ServerOp {
                op_id,
                op: op.clone(),
            },
        ));
        // `signed-server-op` (SetSshKeys) a deja sa graine.
        if *name != "set-ssh-keys" {
            control.push((format!("signed-server-op-{name}"), signed(op)));
        }
    }
    let mut spec = build_spec(DeploymentId(Uuid::from_u128(1)));
    spec.project_id = Some(ProjectId(Uuid::from_u128(2)));
    spec.environment_id = Some(EnvironmentId(Uuid::from_u128(3)));
    spec.build_args = Some(build_args());
    // Aucun jeton, meme factice, dans un fichier versionne.
    spec.git_token = None;
    control.push(("build-with-build-args".into(), ControlToAgent::Build(spec)));
    // Sans puis avec des deploiements connus du plan de controle.
    for (name, purge_volumes, deployments) in [
        ("keep-volumes", false, Vec::new()),
        (
            "purge-volumes",
            true,
            vec![
                DeploymentId(Uuid::from_u128(4)),
                DeploymentId(Uuid::from_u128(5)),
            ],
        ),
    ] {
        control.push((
            format!("remove-environment-{name}"),
            ControlToAgent::RemoveEnvironment {
                project_id: ProjectId(Uuid::from_u128(2)),
                environment_id: EnvironmentId(Uuid::from_u128(3)),
                purge_volumes,
                deployments,
            },
        ));
    }

    let outcomes = [
        ("done", ServerOpOutcome::Done),
        (
            "root-password",
            ServerOpOutcome::RootPassword(Zeroizing::new("graine-du-fuzz".into())),
        ),
        ("refused", ServerOpOutcome::Refused("politique".into())),
        ("failed", ServerOpOutcome::Failed("apt : code 100".into())),
    ];
    let mut agent: Vec<(String, AgentToControl)> = vec![
        ("node-info".into(), AgentToControl::NodeInfo(node_info())),
        (
            "environment-removed".into(),
            AgentToControl::EnvironmentRemoved {
                environment_id: EnvironmentId(Uuid::from_u128(3)),
            },
        ),
    ];
    for (name, outcome) in outcomes {
        agent.push((
            format!("server-op-result-{name}"),
            AgentToControl::ServerOpResult { op_id, outcome },
        ));
    }

    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fuzz/seeds/decode");
    let bless = std::env::var_os("CIPHERA_BLESS_FUZZ_SEEDS").is_some();
    let check = |name: &str, frame: &[u8]| {
        let path = dir.join(name);
        if bless {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(&path, frame).unwrap();
        }
        let seed = std::fs::read(&path).unwrap_or_else(|_| panic!("graine {name} absente"));
        assert_eq!(seed, frame, "graine {name} perimee");
    };
    for (name, msg) in control {
        assert_eq!(msg.validate(), Ok(()), "{name}");
        let frame = codec::encode(&msg).unwrap();
        assert_eq!(codec::decode::<ControlToAgent>(&frame).unwrap(), msg);
        check(&name, &frame);
    }
    for (name, msg) in agent {
        assert_eq!(msg.validate(), Ok(()), "{name}");
        let frame = codec::encode(&msg).unwrap();
        check(&name, &frame);
    }
}
