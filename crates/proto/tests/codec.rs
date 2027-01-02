//! Codec du protocole v1 : aller-retour de chaque message, trames trop
//! grandes refusees avant allocation, aucun panic sur des octets quelconques.

use std::net::SocketAddr;
use std::sync::LazyLock;

use proptest::prelude::*;
use proto::codec::{self, MAX_FRAME_LEN};
use proto::*;
use shared::databases::Engine;
use shared::ids::{DatabaseId, DeploymentId, EnvironmentId, ProjectId, ServerId, ServiceId};
use uuid::Uuid;
use zeroize::Zeroizing;

fn image() -> ImageRef {
    ImageRef("ghcr.io/acme/web@sha256:0123".into())
}

fn control_messages() -> Vec<ControlToAgent> {
    let deployment_id = DeploymentId::new();
    let service_id = ServiceId::new();
    let mut messages = vec![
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
            database_networks: Vec::new(),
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
            database_networks: Vec::new(),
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
    ];
    messages.push(ControlToAgent::Deploy(DeploySpec {
        database_networks: vec![DatabaseId::new(), DatabaseId::new()],
        ..deploy_spec()
    }));
    messages.extend(database_control_messages());
    messages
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
    messages.extend(database_agent_messages());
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
        database_networks: Vec::new(),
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
        database_networks: Vec::new(),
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
        database_networks: Vec::new(),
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
        database_networks: Vec::new(),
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
fn negotiate_accepts_6_to_9_only() {
    assert_eq!(PROTO_VERSION, 9);
    assert_eq!(MIN_PROTO_VERSION, 6);
    assert_eq!(negotiate(0), None);
    assert_eq!(negotiate(5), None);
    assert_eq!(negotiate(6), Some(6));
    assert_eq!(negotiate(7), Some(7));
    assert_eq!(negotiate(8), Some(8));
    assert_eq!(negotiate(9), Some(9));
    assert_eq!(negotiate(10), Some(9));
    assert_eq!(negotiate(u16::MAX), Some(9));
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
            ControlToAgent::Deploy(spec) if !spec.database_networks.is_empty() => {
                assert_eq!(min_version(&msg), 8, "{msg:?}")
            }
            ControlToAgent::EnsureDatabase(_)
            | ControlToAgent::RemoveDatabase { .. }
            | ControlToAgent::DatabaseOp { .. } => assert_eq!(min_version(&msg), 8, "{msg:?}"),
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
    // Toutes les variantes d'avant les bases (v8) gardent leur rang.
    let target = LogTarget::Deployment(d);
    let control = [
        (
            ControlToAgent::Logs {
                target,
                tail: 1,
                follow: false,
            },
            3,
        ),
        (ControlToAgent::Pull { image: image() }, 4),
        (ControlToAgent::ApplyRoutes(Vec::new()), 5),
        (ControlToAgent::StopLogs { target }, 9),
        (ControlToAgent::Restart { deployment_id: d }, 10),
        (ControlToAgent::StopContainers { deployment_id: d }, 11),
        (ControlToAgent::IssueCertificate { host: "a".into() }, 12),
        (ControlToAgent::CheckCertificate { host: "a".into() }, 13),
        (ControlToAgent::RemoveCertificate { host: "a".into() }, 14),
        (
            ControlToAgent::RenewedCertificate {
                cert_pem: String::new(),
            },
            16,
        ),
        (
            ControlToAgent::RemoveProject {
                project_id: ProjectId::new(),
                purge_volumes: false,
            },
            17,
        ),
        (
            ControlToAgent::TrustedCas {
                ca_pem: String::new(),
            },
            18,
        ),
        (
            ControlToAgent::ServerOp {
                op_id: Uuid::new_v4(),
                op: ServerOp::Reboot,
            },
            19,
        ),
        (signed_order(&ServerOp::Reboot), 20),
        (
            ControlToAgent::RemoveEnvironment {
                project_id: ProjectId::new(),
                environment_id: EnvironmentId::new(),
                purge_volumes: false,
                deployments: Vec::new(),
            },
            21,
        ),
    ];
    for (msg, expected) in control {
        assert_eq!(rank(msg), expected);
    }
    let rank = |m: AgentToControl| codec::encode(&m).unwrap()[4];
    let agent = [
        (
            AgentToControl::DeployProgress {
                deployment_id: d,
                stage: Stage::Build,
                status: StageStatus::Started,
            },
            1,
        ),
        (
            AgentToControl::LogLine(LogLine {
                target: LogTarget::Deployment(d),
                stream: LogStream::Stdout,
                timestamp_ms: 0,
                line: String::new(),
            }),
            2,
        ),
        (AgentToControl::Metrics(bare_metrics()), 3),
        (AgentToControl::State(AgentState::default()), 4),
        (AgentToControl::DeploymentRemoved { deployment_id: d }, 7),
        (
            AgentToControl::ProjectRemoved {
                project_id: ProjectId::new(),
            },
            8,
        ),
        (AgentToControl::NodeInfo(node_info()), 9),
        (
            AgentToControl::ServerOpResult {
                op_id: Uuid::new_v4(),
                outcome: ServerOpOutcome::Done,
            },
            10,
        ),
        (
            AgentToControl::EnvironmentRemoved {
                environment_id: EnvironmentId::new(),
            },
            11,
        ),
    ];
    for (msg, expected) in agent {
        assert_eq!(rank(msg), expected);
    }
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

/// Graines du fuzz pour les autres variantes v7, v8 et v9 (`ServerOp` non
/// signe, ordres signes de chaque action, `NodeInfo`, `ServerOpResult` de
/// chaque issue, `Build` avec `build_args`, `RemoveEnvironment` avec et sans
/// purge, `EnvironmentRemoved`, `Deploy` avec `database_networks`, ordres et
/// rapports des bases, ordres et rapports des sauvegardes) : trames
/// completes et valides, a identifiants fixes, pour que libFuzzer parte de
/// chaque nouvelle forme. Aucune valeur en forme de secret (identite age,
/// cle d'acces) dans les graines versionnees.
/// Regenerer : `CIPHERA_BLESS_FUZZ_SEEDS=1 cargo test -p proto --test codec`.
#[test]
fn fuzz_seeds_v7_v8_v9_are_current() {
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
    // Bases de donnees managees (v8) : reseaux d'un deploiement, ordres.
    control.push((
        "deploy-with-database-networks".into(),
        ControlToAgent::Deploy(DeploySpec {
            deployment_id: DeploymentId(Uuid::from_u128(1)),
            service_id: ServiceId(Uuid::from_u128(8)),
            project_id: ProjectId(Uuid::from_u128(2)),
            environment_id: Some(EnvironmentId(Uuid::from_u128(3))),
            env: Vec::new(),
            database_networks: vec![DatabaseId(Uuid::from_u128(6))],
            ..deploy_spec()
        }),
    ));
    let database_names = [
        "ensure-database",
        "ensure-database-unlinked",
        "remove-database",
        "database-op-rotate-password",
        "database-op-restart",
    ];
    let database_orders = database_control_messages();
    assert_eq!(database_orders.len(), database_names.len());
    for (name, msg) in database_names.iter().zip(database_orders) {
        control.push((name.to_string(), msg));
    }
    // Sauvegardes et restaurations (v9).
    let backup_names = [
        "start-backup-database",
        "start-backup-environment",
        "backup-part-urls",
        "start-restore-database",
        "start-restore-environment",
        "cancel-run",
        "restore-url",
    ];
    let backup_orders = backup_control_messages();
    assert_eq!(backup_orders.len(), backup_names.len());
    for (name, msg) in backup_names.iter().zip(backup_orders) {
        control.push((name.to_string(), msg));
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
    let database_reports = [
        "database-status-running",
        "database-status-failed",
        "database-removed",
        "database-op-result-ok",
        "database-op-result-failed",
    ];
    let reports = database_agent_messages();
    assert_eq!(reports.len(), database_reports.len());
    for (name, msg) in database_reports.iter().zip(reports) {
        agent.push((name.to_string(), msg));
    }
    let backup_reports = [
        "backup-parts-wanted",
        "run-progress",
        "backup-finished-uploaded",
        "backup-finished-failed",
        "restore-finished-done",
        "restore-finished-partial",
        "restore-url-wanted",
    ];
    let reports = backup_agent_messages();
    assert_eq!(reports.len(), backup_reports.len());
    for (name, msg) in backup_reports.iter().zip(reports) {
        agent.push((name.to_string(), msg));
    }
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
        // Relue (suivi m8) : la graine decode bien le rapport attendu.
        assert_eq!(codec::decode::<AgentToControl>(&frame).unwrap(), msg);
        check(&name, &frame);
    }
}

// --- Bases de donnees managees (v8) ---

/// Mots de passe d'essai assembles a l'execution (aucune valeur litterale de
/// mot de passe dans le code) ; chacun passe `valid_password`.
static APP_PASSWORD: LazyLock<String> =
    LazyLock::new(|| ["Appli", "Essai", "Proto"].concat().repeat(3));
static ADMIN_PASSWORD: LazyLock<String> =
    LazyLock::new(|| ["Admin", "Essai", "Proto"].concat().repeat(3));
static REPLICATION_PASSWORD: LazyLock<String> =
    LazyLock::new(|| ["Repli", "Essai", "Proto"].concat().repeat(3));
static ROTATED_PASSWORD: LazyLock<String> =
    LazyLock::new(|| ["Tourne", "Essai", "Proto"].concat().repeat(3));

/// Image fixe propre aux essais (hors catalogue : `proto` ne verifie pas
/// `in_catalog`), pour que les graines du fuzz ne changent pas avec les
/// digests du catalogue.
fn test_image(repository: &str) -> ImageRef {
    ImageRef(format!(
        "docker.io/library/{repository}:essai@sha256:{}",
        "ab".repeat(32)
    ))
}

fn database_spec(database_id: DatabaseId) -> DatabaseSpec {
    DatabaseSpec {
        database_id,
        engine: Engine::Postgresql,
        image: test_image("postgres"),
        name: "prod-main".into(),
        link: Some(DatabaseLink {
            project_id: ProjectId(Uuid::from_u128(2)),
            environment_id: EnvironmentId(Uuid::from_u128(3)),
        }),
        replicas: vec![1, 2],
        app_password: EnvValue::new(APP_PASSWORD.clone()),
        admin_password: EnvValue::new(ADMIN_PASSWORD.clone()),
        replication_password: Some(EnvValue::new(REPLICATION_PASSWORD.clone())),
    }
}

fn database_control_messages() -> Vec<ControlToAgent> {
    let database_id = DatabaseId(Uuid::from_u128(6));
    let op_id = Uuid::from_u128(7);
    vec![
        ControlToAgent::EnsureDatabase(database_spec(database_id)),
        ControlToAgent::EnsureDatabase(DatabaseSpec {
            engine: Engine::Redis,
            image: test_image("redis"),
            link: None,
            replicas: Vec::new(),
            replication_password: None,
            ..database_spec(database_id)
        }),
        ControlToAgent::RemoveDatabase { database_id },
        ControlToAgent::DatabaseOp {
            op_id,
            database_id,
            op: DatabaseOpKind::RotatePassword {
                password: EnvValue::new(ROTATED_PASSWORD.clone()),
            },
        },
        ControlToAgent::DatabaseOp {
            op_id,
            database_id,
            op: DatabaseOpKind::Restart,
        },
    ]
}

fn database_status(database_id: DatabaseId) -> DatabaseStatus {
    DatabaseStatus {
        database_id,
        state: DatabaseState::Running,
        replicas: vec![
            ReplicaStatus {
                index: 1,
                state: DatabaseState::Running,
            },
            ReplicaStatus {
                index: 2,
                state: DatabaseState::Creating,
            },
        ],
        used_bytes: Some(12 << 20),
        connections: Some(4),
    }
}

fn database_agent_messages() -> Vec<AgentToControl> {
    let database_id = DatabaseId(Uuid::from_u128(6));
    let op_id = Uuid::from_u128(7);
    vec![
        AgentToControl::DatabaseStatus(database_status(database_id)),
        AgentToControl::DatabaseStatus(DatabaseStatus {
            state: DatabaseState::Failed {
                message: "Base indisponible.".into(),
            },
            replicas: Vec::new(),
            used_bytes: None,
            connections: None,
            ..database_status(database_id)
        }),
        AgentToControl::DatabaseRemoved { database_id },
        AgentToControl::DatabaseOpResult {
            op_id,
            database_id,
            ok: true,
            message: None,
        },
        AgentToControl::DatabaseOpResult {
            op_id,
            database_id,
            ok: false,
            message: Some("Mot de passe refuse par l'agent.".into()),
        },
    ]
}

/// Ordres et rapports des bases : en fin d'enum, apres `RemoveEnvironment`
/// (21) et `EnvironmentRemoved` (11) ; aller-retour ; dans les limites.
#[test]
fn database_messages_are_appended_in_v8() {
    let expected = [22, 22, 23, 24, 24];
    for (msg, rank) in database_control_messages().into_iter().zip(expected) {
        let frame = codec::encode(&msg).unwrap();
        assert_eq!(frame[4], rank, "{msg:?}");
        assert_eq!(codec::decode::<ControlToAgent>(&frame).unwrap(), msg);
        assert_eq!(msg.validate(), Ok(()), "{msg:?}");
    }
    let expected = [12, 12, 13, 14, 14];
    for (msg, rank) in database_agent_messages().into_iter().zip(expected) {
        let frame = codec::encode(&msg).unwrap();
        assert_eq!(frame[4], rank, "{msg:?}");
        assert_eq!(codec::decode::<AgentToControl>(&frame).unwrap(), msg);
        assert_eq!(msg.validate(), Ok(()), "{msg:?}");
    }
    assert_eq!(MAX_DATABASE_MESSAGE, 512);
    assert_eq!(MAX_DATABASE_NETWORKS, 8);
}

/// Jamais envoyes a un agent v6 ou v7 : il ne les lirait pas.
#[test]
fn min_version_gates_database_orders() {
    for msg in database_control_messages() {
        assert_eq!(min_version(&msg), 8, "{msg:?}");
    }
}

/// Miroir de `DeploySpec` d'avant `database_networks` (12 champs, serde
/// derive) : la trame de reference d'un agent v7.
#[derive(serde::Serialize)]
struct DeploySpecV7<'a> {
    deployment_id: DeploymentId,
    service_id: ServiceId,
    image: &'a ImageRef,
    internal_port: Option<u16>,
    project_id: ProjectId,
    healthcheck: &'a Healthcheck,
    compose: &'a Option<ComposeDeploy>,
    service_name: &'a Option<String>,
    env: &'a [EnvVar],
    environment_id: Option<EnvironmentId>,
    run_as: &'a Option<String>,
    read_only_rootfs: bool,
}

/// Charge v7 d'un `Deploy` : rang 1 puis les 12 champs.
fn v7_deploy_payload(spec: &DeploySpec) -> Vec<u8> {
    let mirror = DeploySpecV7 {
        deployment_id: spec.deployment_id,
        service_id: spec.service_id,
        image: &spec.image,
        internal_port: spec.internal_port,
        project_id: spec.project_id,
        healthcheck: &spec.healthcheck,
        compose: &spec.compose,
        service_name: &spec.service_name,
        env: &spec.env,
        environment_id: spec.environment_id,
        run_as: &spec.run_as,
        read_only_rootfs: spec.read_only_rootfs,
    };
    let mut payload = vec![1u8];
    payload.extend(postcard::to_stdvec(&mirror).unwrap());
    payload
}

/// Sans reseau de base, la trame est celle de la v7 octet pour octet (un
/// agent v7 la lit) et l'ordre reste en v6 ; une trame v7 se lit avec une
/// liste vide.
#[test]
fn deploy_without_database_networks_keeps_the_v7_frame() {
    for spec in [deploy_spec(), {
        let mut s = deploy_spec();
        s.compose = Some(ComposeDeploy {
            service: "web".into(),
            bundle: DeploymentId::new(),
        });
        s
    }] {
        assert!(spec.database_networks.is_empty());
        let msg = ControlToAgent::Deploy(spec.clone());
        let frame = codec::encode(&msg).unwrap();
        let v7 = v7_deploy_payload(&spec);
        assert_eq!(&frame[4..], &v7[..], "trame v7 changee");
        assert_eq!(codec::decode::<ControlToAgent>(&framed(&v7)).unwrap(), msg);
        assert_eq!(min_version(&msg), 6);
    }
}

/// Avec des reseaux de base : v8 seulement, aller-retour, trame v7 suivie
/// de la liste ; liste vide ecrite refusee ; charge coupee dans la liste
/// refusee ; plus de `MAX_DATABASE_NETWORKS` ou un doublon refuses a la
/// reception.
#[test]
fn deploy_with_database_networks_needs_v8() {
    let networks: Vec<DatabaseId> = (1..=3)
        .map(|i| DatabaseId(Uuid::from_u128(0x100 + i)))
        .collect();
    let spec = DeploySpec {
        database_networks: networks.clone(),
        ..deploy_spec()
    };
    let msg = ControlToAgent::Deploy(spec.clone());
    assert_eq!(min_version(&msg), 8);
    assert_eq!(msg.validate(), Ok(()));
    let frame = codec::encode(&msg).unwrap();
    assert_eq!(codec::decode::<ControlToAgent>(&frame).unwrap(), msg);
    let v7 = v7_deploy_payload(&spec);
    assert!(frame[4..].starts_with(&v7));
    // Longueur (1) puis 3 identifiants (1 + 16 chacun).
    assert_eq!(frame.len() - 4, v7.len() + 1 + 3 * 17);

    // Liste vide ecrite en fin de trame : jamais produite, refusee.
    let mut empty = v7.clone();
    empty.push(0);
    assert!(codec::decode::<ControlToAgent>(&framed(&empty)).is_err());

    // Coupe n'importe ou dans la liste : erreur (seule la frontiere vaut
    // « absent »).
    let full = frame.len() - 4;
    for cut in v7.len() + 1..full {
        assert!(
            codec::decode::<ControlToAgent>(&framed(&frame[4..4 + cut])).is_err(),
            "coupe a l'octet {cut} sur {full}"
        );
    }

    // Bornes a la reception.
    let many = |n: u128| DeploySpec {
        database_networks: (0..n).map(|i| DatabaseId(Uuid::from_u128(i + 1))).collect(),
        ..deploy_spec()
    };
    let edge = ControlToAgent::Deploy(many(MAX_DATABASE_NETWORKS as u128));
    assert_eq!(edge.validate(), Ok(()));
    let over = ControlToAgent::Deploy(many(MAX_DATABASE_NETWORKS as u128 + 1));
    assert!(over.validate().is_err());
    let frame = codec::encode(&over).unwrap();
    assert!(
        codec::decode::<ControlToAgent>(&frame)
            .unwrap()
            .validate()
            .is_err()
    );
    let duplicate = ControlToAgent::Deploy(DeploySpec {
        database_networks: vec![networks[0], networks[1], networks[0]],
        ..deploy_spec()
    });
    assert!(duplicate.validate().is_err());
}

#[test]
fn database_spec_debug_hides_passwords() {
    let spec = database_spec(DatabaseId::new());
    let dbg = format!("{spec:?}");
    assert!(dbg.contains("prod-main"), "{dbg}");
    for secret in [&*APP_PASSWORD, &*ADMIN_PASSWORD, &*REPLICATION_PASSWORD] {
        assert!(!dbg.contains(secret.as_str()), "{dbg}");
        assert!(!dbg.contains(&secret[..8]), "{dbg}");
    }
    let msg = ControlToAgent::EnsureDatabase(spec);
    let dbg = format!("{msg:?}");
    for secret in [&*APP_PASSWORD, &*ADMIN_PASSWORD, &*REPLICATION_PASSWORD] {
        assert!(!dbg.contains(secret.as_str()), "{dbg}");
    }
}

#[test]
fn database_op_debug_hides_password() {
    let op = DatabaseOpKind::RotatePassword {
        password: EnvValue::new(ROTATED_PASSWORD.clone()),
    };
    let dbg = format!("{op:?}");
    assert!(dbg.contains("RotatePassword"), "{dbg}");
    assert!(!dbg.contains(ROTATED_PASSWORD.as_str()), "{dbg}");
    let msg = ControlToAgent::DatabaseOp {
        op_id: Uuid::new_v4(),
        database_id: DatabaseId::new(),
        op,
    };
    assert!(!format!("{msg:?}").contains(ROTATED_PASSWORD.as_str()));
}

/// Messages des rapports bornes a `MAX_DATABASE_MESSAGE` octets a la
/// reception (etat de la base, de chaque replica, issue d'une operation).
#[test]
fn oversized_database_message_is_rejected() {
    let id = DatabaseId::new();
    let failed = |n: usize| DatabaseState::Failed {
        message: "x".repeat(n),
    };
    for n in [MAX_DATABASE_MESSAGE, MAX_DATABASE_MESSAGE + 1] {
        let ok = n <= MAX_DATABASE_MESSAGE;
        let messages = [
            AgentToControl::DatabaseStatus(DatabaseStatus {
                state: failed(n),
                ..database_status(id)
            }),
            AgentToControl::DatabaseStatus(DatabaseStatus {
                replicas: vec![ReplicaStatus {
                    index: 1,
                    state: failed(n),
                }],
                ..database_status(id)
            }),
            AgentToControl::DatabaseOpResult {
                op_id: Uuid::new_v4(),
                database_id: id,
                ok: false,
                message: Some("x".repeat(n)),
            },
        ];
        for msg in messages {
            let frame = codec::encode(&msg).unwrap();
            let read = codec::decode::<AgentToControl>(&frame).unwrap();
            assert_eq!(read.validate().is_ok(), ok, "{n} octets");
        }
    }
    // Plus de replicas que `MAX_REPLICAS` : refuse.
    let too_many = AgentToControl::DatabaseStatus(DatabaseStatus {
        replicas: (1..=4)
            .map(|index| ReplicaStatus {
                index,
                state: DatabaseState::Running,
            })
            .collect(),
        ..database_status(id)
    });
    assert!(too_many.validate().is_err());
}

/// Ordres des bases hors limites refuses a la reception : nom invalide,
/// mot de passe hors `valid_password`, replicas trop nombreux, hors
/// `1..=MAX_REPLICAS` ou en double.
#[test]
fn database_orders_out_of_bounds_are_rejected() {
    let id = DatabaseId::new();
    let ensure = |f: &dyn Fn(&mut DatabaseSpec)| {
        let mut spec = database_spec(id);
        f(&mut spec);
        ControlToAgent::EnsureDatabase(spec)
    };
    assert_eq!(ensure(&|_| {}).validate(), Ok(()));
    let short = APP_PASSWORD[..31].to_string();
    let bad: [&dyn Fn(&mut DatabaseSpec); 13] = [
        &|s| s.name = "Prod".into(),
        &|s| s.name = "x".repeat(40),
        &|s| s.app_password = EnvValue::new(short.clone()),
        &|s| s.admin_password = EnvValue::new(format!("{}!", &ADMIN_PASSWORD[..40])),
        &|s| s.replication_password = Some(EnvValue::new(String::new())),
        &|s| s.replicas = vec![1, 2, 3, 3],
        &|s| s.replicas = vec![0],
        &|s| s.replicas = vec![2, 2],
        &|s| s.replicas = vec![4],
        &|s| s.replicas = vec![2, 1],
        &|s| s.name = "db-".into(),
        &|s| s.name = "a--b".into(),
        &|s| s.name = "1db".into(),
    ];
    for (i, f) in bad.iter().enumerate() {
        assert!(ensure(f).validate().is_err(), "cas {i}");
    }
    // Sur le fil, seule la forme du nom compte : un nom reserve (D17, regle
    // de creation de l'API, dont la liste evolue) passe.
    for reserved in ["postgres", "public", "admin", "ciphera-admin", "pg-x"] {
        assert_eq!(
            ensure(&|s| s.name = reserved.into()).validate(),
            Ok(()),
            "{reserved}"
        );
    }
    let rotate = |password: String| ControlToAgent::DatabaseOp {
        op_id: Uuid::new_v4(),
        database_id: id,
        op: DatabaseOpKind::RotatePassword {
            password: EnvValue::new(password),
        },
    };
    assert_eq!(rotate(ROTATED_PASSWORD.clone()).validate(), Ok(()));
    assert!(rotate(short.clone()).validate().is_err());
    assert!(
        rotate(format!("{}'", &ROTATED_PASSWORD[..40]))
            .validate()
            .is_err()
    );
}

// --- Sauvegardes et restaurations (v9) ---

/// Destinataire age de test (public) : forme `age1` + 58 caracteres bech32.
fn recipient(c: char) -> String {
    format!("age1{}", c.to_string().repeat(58))
}

/// Identite de test assemblee a l'execution, hors de la forme d'une vraie
/// identite age (aucune valeur ressemblant a un secret dans le depot ni dans
/// les graines) : `proto` n'en borne que la longueur, l'agent la lit avec
/// `age`.
static TEST_IDENTITY: LazyLock<String> = LazyLock::new(|| ["graine", "-du-", "fuzz"].concat());

/// URL presignee de test : la requete porte une fausse signature.
fn presigned(host: &str, key: &str) -> PresignedUrl {
    let query = ["sig", "=", "graine-", key].concat();
    PresignedUrl::new(format!("https://{host}/bucket/{key}?{query}")).unwrap()
}

fn run_id() -> Uuid {
    Uuid::from_u128(0x0a0b_0c0d_0e0f_4a1b_8c2d_3e4f_5a6b_7c8d)
}

fn backup_spec(source: BackupSource, source_name: &str) -> BackupSpec {
    BackupSpec {
        run_id: run_id(),
        source,
        source_name: source_name.into(),
        recipients: vec![recipient('q'), recipient('p')],
        allow_private: false,
    }
}

fn database_source() -> BackupSource {
    BackupSource::Database {
        database_id: DatabaseId(Uuid::from_u128(6)),
    }
}

fn environment_source() -> BackupSource {
    BackupSource::Environment {
        project_id: ProjectId(Uuid::from_u128(2)),
        environment_id: EnvironmentId(Uuid::from_u128(3)),
        quiesce: true,
    }
}

fn restore_spec() -> RestoreSpec {
    RestoreSpec {
        run_id: run_id(),
        target: database_source(),
        expected: Some((Engine::Postgresql, "17".into())),
        source_name: "shop".into(),
        url: presigned("s3.fr-par.scw.cloud", "objet"),
        etag: "\"9b2cf535f27731c974343645a3985328\"".into(),
        identity: EnvValue::new(TEST_IDENTITY.clone()),
        size: 3 * 1024,
        sha256: [0x42; 32],
        allow_private: false,
    }
}

fn parts(n: u16, etag_len: usize) -> Vec<PartEtag> {
    (1..=n)
        .map(|part| PartEtag {
            part,
            etag: "e".repeat(etag_len),
        })
        .collect()
}

/// Un ordre de chaque forme, dans l'ordre des rangs 25 a 29 (deux pour
/// `StartBackup` et `StartRestore`).
fn backup_control_messages() -> Vec<ControlToAgent> {
    vec![
        ControlToAgent::StartBackup(backup_spec(database_source(), "shop")),
        ControlToAgent::StartBackup(backup_spec(environment_source(), "boutique / production")),
        ControlToAgent::BackupPartUrls {
            run_id: run_id(),
            first_part: 1,
            urls: vec![
                presigned("s3.example.com", "p1"),
                presigned("s3.example.com", "p2"),
            ],
        },
        ControlToAgent::StartRestore(restore_spec()),
        ControlToAgent::StartRestore(RestoreSpec {
            target: environment_source(),
            expected: None,
            source_name: "boutique / production".into(),
            ..restore_spec()
        }),
        ControlToAgent::CancelRun { run_id: run_id() },
        ControlToAgent::RestoreUrl {
            run_id: run_id(),
            url: presigned("s3.example.com", "objet"),
        },
    ]
}

/// Un rapport de chaque forme, dans l'ordre des rangs 15 a 19.
fn backup_agent_messages() -> Vec<AgentToControl> {
    vec![
        AgentToControl::BackupPartsWanted {
            run_id: run_id(),
            first_part: 3,
            count: 2,
        },
        AgentToControl::RunProgress {
            run_id: run_id(),
            phase: RunPhase::Verify,
            bytes: 1 << 20,
        },
        AgentToControl::BackupFinished {
            run_id: run_id(),
            outcome: BackupOutcome::Uploaded {
                size: 1024,
                sha256: [0x24; 32],
                parts: parts(1, 34),
            },
        },
        AgentToControl::BackupFinished {
            run_id: run_id(),
            outcome: BackupOutcome::Failed {
                message: backup_messages::UPLOAD_FAILED.into(),
            },
        },
        AgentToControl::RestoreFinished {
            run_id: run_id(),
            applied: Applied::Done,
            message: None,
        },
        AgentToControl::RestoreFinished {
            run_id: run_id(),
            applied: Applied::Partial,
            message: Some(backup_messages::RESTORE_PARTIAL.into()),
        },
        AgentToControl::RestoreUrlWanted { run_id: run_id() },
    ]
}

/// En fin d'enum, apres `DatabaseOp` (24) et `DatabaseOpResult` (14) ;
/// aller-retour ; dans les limites.
#[test]
fn backup_messages_are_appended_in_v9() {
    let expected = [25, 25, 26, 27, 27, 28, 29];
    let control = backup_control_messages();
    assert_eq!(control.len(), expected.len());
    for (msg, rank) in control.into_iter().zip(expected) {
        let frame = codec::encode(&msg).unwrap();
        assert_eq!(frame[4], rank, "{msg:?}");
        assert_eq!(codec::decode::<ControlToAgent>(&frame).unwrap(), msg);
        assert_eq!(msg.validate(), Ok(()), "{msg:?}");
    }
    let expected = [15, 16, 17, 17, 18, 18, 19];
    let agent = backup_agent_messages();
    assert_eq!(agent.len(), expected.len());
    for (msg, rank) in agent.into_iter().zip(expected) {
        let frame = codec::encode(&msg).unwrap();
        assert_eq!(frame[4], rank, "{msg:?}");
        assert_eq!(codec::decode::<AgentToControl>(&frame).unwrap(), msg);
        assert_eq!(msg.validate(), Ok(()), "{msg:?}");
    }
    // Les variantes des bases (v8) gardent leur rang.
    let frame = codec::encode(&ControlToAgent::RemoveDatabase {
        database_id: DatabaseId::new(),
    })
    .unwrap();
    assert_eq!(frame[4], 23);
}

/// Le plus gros rapport de fin (`MAX_PARTS` parties, etags de 128 octets)
/// tient dans une trame, et reste valide.
#[test]
fn max_parts_outcome_fits_a_frame() {
    use shared::backups::{MAX_PARTS, PART_SIZE};
    let size = u64::from(MAX_PARTS) * PART_SIZE as u64;
    let msg = AgentToControl::BackupFinished {
        run_id: run_id(),
        outcome: BackupOutcome::Uploaded {
            size,
            sha256: [0xff; 32],
            parts: parts(MAX_PARTS, MAX_ETAG_LEN),
        },
    };
    assert_eq!(msg.validate(), Ok(()));
    let frame = codec::encode(&msg).unwrap();
    assert!(frame.len() - 4 <= MAX_FRAME_LEN, "{} octets", frame.len());
    assert_eq!(codec::decode::<AgentToControl>(&frame).unwrap(), msg);
}

/// Nom d'origine d'une restauration : forme d'un nom de base pour une base,
/// nom affiche borne sinon ; etag borne a 128 octets.
#[test]
fn restore_spec_source_name_is_bounded() {
    let restore = |f: &dyn Fn(&mut RestoreSpec)| {
        let mut spec = restore_spec();
        f(&mut spec);
        ControlToAgent::StartRestore(spec).validate()
    };
    assert_eq!(restore(&|_| {}), Ok(()));
    for version in ["10.11", "8.0.40", "7"] {
        assert_eq!(
            restore(&|s| s.expected = Some((Engine::Mariadb, version.into()))),
            Ok(()),
            "{version}"
        );
    }
    let bad: [&dyn Fn(&mut RestoreSpec); 15] = [
        &|s| s.source_name = "Shop".into(),
        &|s| s.source_name = "a--b".into(),
        &|s| s.source_name = String::new(),
        &|s| s.etag = "e".repeat(MAX_ETAG_LEN + 1),
        &|s| s.etag = String::new(),
        &|s| s.etag = "a b".into(),
        // Base sans moteur attendu, environnement avec un moteur.
        &|s| s.expected = None,
        &|s| s.expected = Some((Engine::Postgresql, "17; DROP".into())),
        &|s| s.expected = Some((Engine::Postgresql, ".".into())),
        &|s| s.expected = Some((Engine::Postgresql, "..".into())),
        &|s| s.expected = Some((Engine::Postgresql, "1..2".into())),
        &|s| s.expected = Some((Engine::Postgresql, "17.".into())),
        &|s| s.expected = Some((Engine::Postgresql, String::new())),
        &|s| s.expected = Some((Engine::Postgresql, "1".repeat(MAX_ENGINE_VERSION_LEN + 1))),
        &|s| {
            s.target = environment_source();
            s.source_name = "boutique".into();
        },
    ];
    for (i, f) in bad.iter().enumerate() {
        assert!(restore(f).is_err(), "cas {i}");
    }
    // Environnement : nom affiche de 1 a MAX_SOURCE_NAME octets, sans
    // caractere de controle ni invisible.
    let env = |name: String| {
        restore(&|s| {
            s.target = environment_source();
            s.expected = None;
            s.source_name = name.clone();
        })
    };
    assert_eq!(env("boutique / production".into()), Ok(()));
    assert_eq!(env("é".repeat(MAX_SOURCE_NAME / 2)), Ok(()));
    assert!(env("x".repeat(MAX_SOURCE_NAME + 1)).is_err());
    assert!(env("a\nb".into()).is_err());
    assert!(env("a\u{200b}b".into()).is_err());
    assert!(env(String::new()).is_err());
    // Taille nulle ou au-dela de MAX_PARTS parties, identite vide ou trop
    // longue : refusees.
    use shared::backups::{MAX_PARTS, PART_SIZE};
    let max = u64::from(MAX_PARTS) * PART_SIZE as u64;
    assert_eq!(restore(&|s| s.size = max), Ok(()));
    assert!(restore(&|s| s.size = max + 1).is_err());
    assert!(restore(&|s| s.size = 0).is_err());
    assert!(restore(&|s| s.identity = EnvValue::new(String::new())).is_err());
    assert!(restore(&|s| s.identity = EnvValue::new("x".repeat(MAX_IDENTITY_LEN + 1))).is_err());
}

/// Ordres de sauvegarde bornes : nom de la source, destinataires (1 ou 2,
/// forme `age1`, sans doublon).
#[test]
fn backup_spec_is_bounded() {
    let backup = |source: BackupSource, f: &dyn Fn(&mut BackupSpec)| {
        let name = match source {
            BackupSource::Database { .. } => "shop",
            BackupSource::Environment { .. } => "boutique / production",
        };
        let mut spec = backup_spec(source, name);
        f(&mut spec);
        ControlToAgent::StartBackup(spec).validate()
    };
    assert_eq!(backup(database_source(), &|_| {}), Ok(()));
    assert_eq!(
        backup(database_source(), &|s| s.recipients.truncate(1)),
        Ok(())
    );
    let bad: [&dyn Fn(&mut BackupSpec); 8] = [
        &|s| s.recipients.clear(),
        &|s| s.recipients.push(recipient('z')),
        &|s| s.recipients[1] = s.recipients[0].clone(),
        &|s| s.recipients[0] = format!("age1{}", "b".repeat(58)),
        &|s| s.recipients[0] = format!("age1{}", "q".repeat(57)),
        &|s| s.recipients[0] = format!("AGE1{}", "Q".repeat(58)),
        &|s| s.source_name = "Shop".into(),
        &|s| s.source_name = String::new(),
    ];
    for (i, f) in bad.iter().enumerate() {
        assert!(backup(database_source(), f).is_err(), "cas {i}");
    }
    assert!(
        backup(environment_source(), &|s| s.source_name =
            "x".repeat(MAX_SOURCE_NAME + 1))
        .is_err()
    );
    assert!(backup(environment_source(), &|s| s.source_name = "a\u{7}".into()).is_err());
}

#[test]
fn min_version_gates_backup_orders() {
    for msg in backup_control_messages() {
        assert_eq!(min_version(&msg), 9, "{msg:?}");
    }
    // Un agent v8 negocie 8 : aucun ordre de sauvegarde ne lui est envoye
    // (`min_version` > version negociee ; le registre du plan de controle
    // refuse l'envoi, test `backup_orders_are_not_sent_to_a_v8_agent`).
    assert_eq!(negotiate(8), Some(8));
    for msg in backup_control_messages() {
        assert!(min_version(&msg) > negotiate(8).unwrap());
    }
    // Les ordres des bases restent en v8.
    for msg in database_control_messages() {
        assert_eq!(min_version(&msg), 8, "{msg:?}");
    }
}

#[test]
fn proto_version_is_9_and_min_is_unchanged() {
    assert_eq!(PROTO_VERSION, 9);
    assert_eq!(MIN_PROTO_VERSION, 6);
    assert_eq!(negotiate(9), Some(9));
    assert_eq!(negotiate(10), Some(9));
}

/// Ni `Debug` ni `Display` ne montrent le chemin ni la requete (signature).
#[test]
fn presigned_url_debug_hides_the_query() {
    let url = presigned("s3.example.com:9000", "cle-secrete");
    for shown in [format!("{url:?}"), url.to_string()] {
        assert!(shown.contains("https://s3.example.com:9000/"), "{shown}");
        assert!(!shown.contains("sig="), "{shown}");
        assert!(!shown.contains("cle-secrete"), "{shown}");
        assert!(!shown.contains("bucket"), "{shown}");
    }
    // Seul acces a la chaine en clair : `checked`, au `Debug` reduit lui aussi.
    let checked = url.checked(false).unwrap();
    assert!(checked.as_str().contains("cle-secrete"));
    let shown = format!("{checked:?}");
    assert!(shown.contains("https://s3.example.com:9000/"), "{shown}");
    assert!(
        !shown.contains("sig=") && !shown.contains("cle-secrete"),
        "{shown}"
    );
    // Dans un ordre complet non plus.
    for msg in backup_control_messages() {
        let shown = format!("{msg:?}");
        assert!(!shown.contains("sig="), "{shown}");
    }
    // Forme refusee a la construction.
    for bad in [
        String::new(),
        "ftp://h/x".into(),
        "https://h".into(),
        "https:///x".into(),
        "https://u:p@h/x".into(),
        "https://h/a b".into(),
        "https://h/a\u{7f}".into(),
        "https://h/é".into(),
        "HTTPS://h/x".into(),
        format!("https://h/{}", "x".repeat(MAX_PRESIGNED_URL_LEN)),
        // Hotes que la crate `url` (reqwest) lirait comme 127.0.0.1 ou ::1
        // (revue B03, I1) : memes regles que `parse_endpoint`.
        "https://127.0.0.1\\.s3.example.com/x".into(),
        "https://%31%32%37.0.0.1/x".into(),
        "https://127.1/x".into(),
        "https://0x7f000001/x".into(),
        "https://0x7f.0.0.1/x".into(),
        "https://[::1]/x".into(),
        "https://[::ffff:127.0.0.1]/x".into(),
        "https://127.0.0.1/x".into(),
        "https://169.254.169.254/x".into(),
        "https://localhost/x".into(),
        "https://s3.example.com:0/x".into(),
        // Fragment ou barre oblique inverse dans le chemin.
        "https://s3.example.com/a#f".into(),
        "https://s3.example.com/a\\b".into(),
        // `http` vers une adresse publique, meme avec `allow_private`.
        "http://8.8.8.8/x".into(),
    ] {
        assert!(PresignedUrl::new(bad.clone()).is_err(), "{bad:?}");
    }
    assert!(PresignedUrl::new("http://10.0.0.5:8333/b/k?s=1".into()).is_ok());
    assert!(PresignedUrl::new("https://[2001:db8::1]:9000/b/k?s=1".into()).is_ok());
}

/// Trame de `msg` dont l'URL `valid` est remplacee par `forged`, de meme
/// longueur : une URL hors forme lue sans verification (pair forge).
fn forge_url<T: serde::Serialize>(msg: &T, valid: &str, forged: &str) -> Vec<u8> {
    assert_eq!(valid.len(), forged.len());
    let mut frame = codec::encode(msg).unwrap().to_vec();
    let at = frame
        .windows(valid.len())
        .position(|w| w == valid.as_bytes())
        .expect("URL dans la trame");
    frame[at..at + valid.len()].copy_from_slice(forged.as_bytes());
    frame
}

/// Une URL hors forme se lit (le lien n'est pas ferme), puis `validate` la
/// refuse, dans chaque ordre qui en porte ; son `Display` n'en montre rien.
#[test]
fn invalid_url_read_from_the_wire_is_refused() {
    let valid = "https://s3.example.com/bucket/objet?x=1";
    let forged = format!("https://127.1/{}", "b".repeat(valid.len() - 14));
    let forged = forged.as_str();
    let url = PresignedUrl::new(valid.into()).unwrap();
    let orders = [
        ControlToAgent::RestoreUrl {
            run_id: run_id(),
            url: url.clone(),
        },
        ControlToAgent::BackupPartUrls {
            run_id: run_id(),
            first_part: 1,
            urls: vec![presigned("s3.example.com", "p1"), url.clone()],
        },
        ControlToAgent::StartRestore(RestoreSpec {
            url: url.clone(),
            ..restore_spec()
        }),
    ];
    for msg in orders {
        assert_eq!(msg.validate(), Ok(()), "{msg:?}");
        let frame = forge_url(&msg, valid, forged);
        let read = codec::decode::<ControlToAgent>(&frame).unwrap();
        assert!(read.validate().is_err(), "{read:?}");
        let shown = format!("{read:?}");
        assert!(shown.contains("<URL invalide>"), "{shown}");
        assert!(!shown.contains("127.1"), "{shown}");
        // Et aucun acces en clair.
        let bad = match &read {
            ControlToAgent::RestoreUrl { url, .. } => url,
            ControlToAgent::BackupPartUrls { urls, .. } => &urls[1],
            ControlToAgent::StartRestore(spec) => &spec.url,
            _ => unreachable!(),
        };
        assert_eq!(bad.to_string(), "<URL invalide>");
        assert!(bad.checked(true).is_err());
        assert!(!bad.allowed(true));
    }
}

#[test]
fn restore_spec_debug_hides_identity() {
    let spec = restore_spec();
    let shown = format!("{:?}", ControlToAgent::StartRestore(spec));
    assert!(!shown.contains(TEST_IDENTITY.as_str()), "{shown}");
    assert!(!shown.contains("sig="), "{shown}");
}

/// Parties triees, de 1 a n sans trou ni doublon, etags bornes, taille
/// coherente avec le nombre de parties.
#[test]
fn oversized_or_unsorted_parts_are_rejected() {
    use shared::backups::{MAX_PARTS, PART_SIZE};
    let finished = |size: u64, parts: Vec<PartEtag>| AgentToControl::BackupFinished {
        run_id: run_id(),
        outcome: BackupOutcome::Uploaded {
            size,
            sha256: [1; 32],
            parts,
        },
    };
    let part = PART_SIZE as u64;
    assert_eq!(finished(2 * part + 1, parts(3, 10)).validate(), Ok(()));
    assert_eq!(finished(3 * part, parts(3, 10)).validate(), Ok(()));
    let mut swapped = parts(3, 10);
    swapped.swap(0, 1);
    let mut doubled = parts(3, 10);
    doubled[2].part = 2;
    let mut gap = parts(3, 10);
    gap[2].part = 4;
    let mut from_zero = parts(3, 10);
    from_zero.iter_mut().for_each(|p| p.part -= 1);
    let mut long_etag = parts(3, 10);
    long_etag[1].etag = "e".repeat(MAX_ETAG_LEN + 1);
    let mut empty_etag = parts(3, 10);
    empty_etag[1].etag.clear();
    let bad = [
        finished(3 * part, swapped),
        finished(3 * part, doubled),
        finished(3 * part, gap),
        finished(3 * part, from_zero),
        finished(3 * part, long_etag),
        finished(3 * part, empty_etag),
        finished(0, Vec::new()),
        // Taille incoherente avec le nombre de parties.
        finished(2 * part, parts(3, 10)),
        finished(3 * part + 1, parts(3, 10)),
        finished(0, parts(1, 10)),
        finished(u64::from(MAX_PARTS) * part + 1, parts(MAX_PARTS + 1, 1)),
    ];
    for (i, msg) in bad.iter().enumerate() {
        assert!(msg.validate().is_err(), "cas {i}");
    }
    // Message d'echec et de restauration bornes a MAX_DATABASE_MESSAGE.
    for n in [MAX_DATABASE_MESSAGE, MAX_DATABASE_MESSAGE + 1] {
        let ok = n <= MAX_DATABASE_MESSAGE;
        let failed = AgentToControl::BackupFinished {
            run_id: run_id(),
            outcome: BackupOutcome::Failed {
                message: "x".repeat(n),
            },
        };
        let restored = AgentToControl::RestoreFinished {
            run_id: run_id(),
            applied: Applied::NotStarted,
            message: Some("x".repeat(n)),
        };
        assert_eq!(failed.validate().is_ok(), ok, "{n}");
        assert_eq!(restored.validate().is_ok(), ok, "{n}");
    }
}

/// `MAX_PART_URLS` URL au plus par ordre, et autant de parties demandees au
/// plus ; jamais au-dela de la partie `MAX_PARTS`.
#[test]
fn too_many_part_urls_are_rejected() {
    use shared::backups::{MAX_PART_URLS, MAX_PARTS};
    let urls = |first_part: u16, n: usize| ControlToAgent::BackupPartUrls {
        run_id: run_id(),
        first_part,
        urls: (0..n)
            .map(|i| presigned("s3.example.com", &format!("p{i}")))
            .collect(),
    };
    assert_eq!(urls(1, MAX_PART_URLS).validate(), Ok(()));
    assert!(urls(1, MAX_PART_URLS + 1).validate().is_err());
    assert!(urls(1, 0).validate().is_err());
    assert!(urls(0, 1).validate().is_err());
    assert_eq!(urls(MAX_PARTS, 1).validate(), Ok(()));
    assert!(urls(MAX_PARTS, 2).validate().is_err());
    let wanted = |first_part: u16, count: u8| AgentToControl::BackupPartsWanted {
        run_id: run_id(),
        first_part,
        count,
    };
    assert_eq!(wanted(1, MAX_PART_URLS as u8).validate(), Ok(()));
    assert!(wanted(1, MAX_PART_URLS as u8 + 1).validate().is_err());
    assert!(wanted(1, 0).validate().is_err());
    assert!(wanted(0, 1).validate().is_err());
    assert_eq!(wanted(MAX_PARTS - 1, 2).validate(), Ok(()));
    assert!(wanted(MAX_PARTS, 2).validate().is_err());
    assert!(wanted(u16::MAX, 1).validate().is_err());
}

/// Une URL `http://` n'est admise qu'avec `allow_private` (stockage sur un
/// reseau prive) ; `allowed` sert aussi a l'agent pour les URL des parties.
#[test]
fn http_url_refused_without_allow_private() {
    let http = PresignedUrl::new("http://10.0.0.5:8333/bucket/objet?s=1".into()).unwrap();
    assert!(!http.allowed(false));
    assert!(http.allowed(true));
    assert!(http.checked(false).is_err());
    assert!(http.checked(true).is_ok());
    assert!(presigned("s3.example.com", "o").allowed(false));
    assert!(presigned("s3.example.com", "o").checked(false).is_ok());
    let spec = |allow_private: bool| {
        ControlToAgent::StartRestore(RestoreSpec {
            url: http.clone(),
            allow_private,
            ..restore_spec()
        })
    };
    assert!(spec(false).validate().is_err());
    assert_eq!(spec(true).validate(), Ok(()));
}

#[test]
fn backup_messages_are_short_and_unique() {
    assert_eq!(backup_messages::ALL.len(), 18);
    for (i, m) in backup_messages::ALL.iter().enumerate() {
        assert!(!m.is_empty() && m.len() <= MAX_DATABASE_MESSAGE, "{m}");
        assert!(!backup_messages::ALL[..i].contains(m), "{m} en double");
        // Distincts aussi des messages des bases : le panneau les lit a part.
        assert!(!database_messages::ALL.contains(m), "{m}");
    }
    assert_eq!(
        backup_messages::known(backup_messages::WRONG_KEY),
        Some(backup_messages::WRONG_KEY)
    );
    assert_eq!(
        backup_messages::known(backup_messages::INVALID_ORDER),
        Some(backup_messages::INVALID_ORDER)
    );
    assert_eq!(backup_messages::known("403 Forbidden"), None);
    assert!(!backup_messages::ALL.contains(&backup_messages::UNKNOWN));
    assert_eq!(
        backup_messages::known_or_unknown("<Error><Code>AccessDenied</Code></Error>"),
        backup_messages::UNKNOWN
    );
    assert_eq!(
        backup_messages::known_or_unknown(backup_messages::BUSY),
        backup_messages::BUSY
    );
}
