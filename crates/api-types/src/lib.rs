//! Contrat d'API : types de requete/reponse et document OpenAPI.
//! `openapi.json` et `web/src/lib/api/schema.d.ts` en sont generes (`just gen`).

pub mod auth;
pub mod databases;
pub mod deployments;
pub mod domains;
pub mod email_verification;
pub mod environments;
pub mod github;
pub mod health;
pub mod invitations;
pub mod logs;
pub mod me;
pub mod metrics;
pub mod mfa;
pub mod notifications;
pub mod overview;
pub mod panel_domain;
pub mod password;
pub mod project_git;
pub mod project_overview;
pub mod projects;
pub mod servers;
pub mod settings;
pub mod setup;
pub mod system;
pub mod team;
pub mod variables;
pub mod webauthn;
pub mod workspace;

use utoipa::OpenApi;

#[derive(OpenApi)]
#[openapi(
    info(title = "Ciphera API", license(name = "AGPL-3.0-only")),
    modifiers(&Security),
    paths(
        health::health,
        setup::status,
        setup::checks,
        setup::complete,
        auth::login,
        auth::logout,
        auth::me,
        mfa::totp_start,
        mfa::totp_confirm,
        mfa::totp_disable,
        mfa::mfa_verify,
        mfa::mfa_methods,
        mfa::recovery_code,
        webauthn::webauthn_status,
        webauthn::webauthn_register_options,
        webauthn::webauthn_register_verify,
        webauthn::webauthn_list,
        webauthn::webauthn_delete,
        webauthn::webauthn_assert_options,
        webauthn::webauthn_assert_verify,
        invitations::create_invitation,
        invitations::invitation_info,
        invitations::accept_invitation,
        invitations::signup_status,
        invitations::register,
        team::list_members,
        team::update_member,
        team::remove_member,
        team::list_invitations,
        team::cancel_invitation,
        password::password_reset_status,
        password::forgot_password,
        password::reset_token_info,
        password::reset_password,
        password::member_reset_link,
        email_verification::email_verification_info,
        email_verification::confirm_email_verification,
        password::member_reset_mfa,
        notifications::get_notifications,
        notifications::put_notifications,
        me::update_me,
        me::get_avatar,
        me::put_avatar,
        me::delete_avatar,
        me::change_password,
        me::list_sessions,
        me::revoke_session,
        me::get_notification_prefs,
        me::put_notification_prefs,
        projects::list_projects,
        projects::create_project,
        projects::get_project,
        projects::update_project,
        projects::delete_project,
        environments::list_environments,
        environments::create_environment,
        environments::update_environment,
        environments::move_environment,
        environments::environment_move_status,
        environments::finish_environment_move,
        environments::cancel_environment_move,
        environments::delete_environment,
        github::github_status,
        github::github_manifest,
        github::github_callback,
        github::github_disconnect,
        github::github_repos,
        github::github_branches,
        github::github_compose_files,
        github::github_compose_services,
        github::github_compose_analysis,
        github::github_env_analysis,
        github::github_webhook,
        deployments::create_deployment,
        deployments::list_deployments,
        deployments::get_deployment,
        deployments::cancel_deployment,
        deployments::rollback_deployment,
        logs::stream_logs,
        logs::download_deployment_logs,
        project_git::get_git_settings,
        project_git::update_git_settings,
        project_git::list_deploy_hooks,
        project_git::create_deploy_hook,
        project_git::update_deploy_hook,
        project_git::delete_deploy_hook,
        project_git::trigger_deploy_hook,
        project_git::restart_project,
        project_git::redeploy_project,
        project_overview::get_project_overview,
        project_overview::list_project_services,
        project_overview::update_service,
        project_overview::restart_service,
        project_overview::stop_service,
        variables::list_project_variables,
        variables::project_variables_status,
        variables::project_global_variables_reach,
        variables::put_project_variable,
        variables::bulk_project_variables,
        variables::delete_project_variable,
        variables::list_build_arg_confirmations,
        variables::confirm_build_arg,
        variables::revoke_build_arg,
        variables::list_global_variables,
        variables::create_global_variable,
        variables::update_global_variable,
        variables::delete_global_variable,
        variables::export_global_variables,
        domains::list_domains,
        domains::create_domain,
        domains::update_project_domains,
        domains::update_domain,
        domains::delete_domain,
        domains::verify_domain,
        domains::renew_domain,
        domains::primary_domain,
        domains::redirect_domain,
        overview::get_overview,
        metrics::get_metrics,
        metrics::stream_metrics,
        servers::list_servers,
        servers::get_server,
        servers::update_server,
        servers::revoke_server,
        servers::list_server_environments,
        servers::create_join_token,
        servers::get_join_token,
        servers::start_server_op,
        servers::list_server_ops,
        servers::get_server_op,
        servers::list_ssh_keys,
        servers::create_ssh_key,
        servers::delete_ssh_key,
        servers::assign_server_ssh_keys,
        servers::enroll_agent,
        databases::list_databases,
        databases::list_database_engines,
        databases::get_database,
        databases::create_database,
        databases::update_database,
        databases::restart_database,
        databases::retry_database_op,
        databases::update_database_image,
        databases::delete_database,
        databases::reveal_database_credentials,
        databases::rotate_database_password,
        databases::set_database_replicas,
        databases::link_database,
        databases::unlink_database,
        panel_domain::get_panel_domain,
        panel_domain::put_panel_domain,
        panel_domain::confirm_panel_domain,
        panel_domain::recheck_panel_domain,
        panel_domain::put_panel_domain_hsts,
        panel_domain::delete_panel_domain,
        settings::get_general_settings,
        settings::patch_general_settings,
        settings::get_deploy_settings,
        settings::patch_deploy_settings,
        settings::get_org_security,
        settings::patch_org_security,
        settings::get_danger_zone,
        settings::export_organization,
        settings::delete_organization,
        workspace::get_workspace,
        workspace::patch_workspace,
        workspace::get_workspace_avatar,
        workspace::put_workspace_avatar,
        workspace::delete_workspace_avatar,
        system::get_system_version,
        system::get_update_status,
        system::request_update
    ),
    components(schemas(
        health::HealthResponse,
        setup::SetupStatus,
        setup::SetupCheck,
        setup::SetupChecks,
        setup::SetupAdmin,
        setup::SetupOrganization,
        setup::SetupComplete,
        setup::SetupUser,
        setup::SetupCompleted,
        auth::LoginRequest,
        auth::LoginResponse,
        auth::Me,
        mfa::MfaCode,
        mfa::TotpStart,
        mfa::TotpConfirmed,
        mfa::MfaVerified,
        mfa::MfaMethods,
        mfa::DisableTotp,
        mfa::AddFactor,
        webauthn::WebauthnStatus,
        webauthn::WebauthnOptions,
        webauthn::WebauthnRegister,
        webauthn::WebauthnRegistered,
        webauthn::WebauthnCredential,
        webauthn::WebauthnCredentials,
        webauthn::DeleteWebauthn,
        webauthn::AssertMode,
        webauthn::AssertOptionsRequest,
        webauthn::AssertVerify,
        invitations::CreateInvitation,
        invitations::InvitationLink,
        invitations::InvitationInfo,
        invitations::AcceptInvitation,
        invitations::SignupStatus,
        invitations::RegisterRequest,
        team::TeamMember,
        team::UpdateMemberRole,
        team::StepUpConfirmation,
        team::RemovedMember,
        team::PendingInvitation,
        password::PasswordResetStatus,
        password::ForgotPassword,
        password::ResetTokenInfo,
        password::ResetPassword,
        password::ResetLink,
        email_verification::EmailVerificationInfo,
        email_verification::ConfirmEmailVerification,
        password::ResetMfa,
        notifications::NotificationSettings,
        notifications::UpdateNotificationSettings,
        me::UpdateMe,
        me::AvatarUpdated,
        me::ChangePassword,
        me::SessionInfo,
        me::Sessions,
        me::NotificationPrefs,
        me::NotificationPrefsView,
        projects::GitSource,
        projects::ImageSource,
        projects::Source,
        projects::Build,
        projects::ProjectStatus,
        projects::LastFailure,
        projects::NewProject,
        projects::UpdateProject,
        projects::ProjectSummary,
        projects::Environment,
        projects::Service,
        projects::Project,
        projects::ProjectCreated,
        projects::NewProjectDatabase,
        environments::EnvironmentServer,
        environments::MoveView,
        environments::EnvironmentView,
        environments::NewEnvironmentBody,
        environments::EnvironmentCreated,
        environments::UpdateEnvironmentBody,
        environments::MoveEnvironmentBody,
        environments::RemoveEnvironmentBody,
        environments::CancelMoveBody,
        environments::MoveDns,
        environments::MoveDomain,
        environments::MoveDeployment,
        environments::MoveStatus,
        github::GithubManifestRequest,
        github::GithubManifest,
        github::GithubAppInfo,
        github::GithubStatus,
        github::GithubInstallationsState,
        github::GithubAccountType,
        github::GithubRepositorySelection,
        github::GithubInstallation,
        github::GithubRepo,
        github::GithubBranches,
        github::ComposeFileKind,
        github::ComposeFileEntry,
        github::ComposeFiles,
        github::ComposeRole,
        github::ComposeServiceInfo,
        github::ComposeServices,
        github::ComposeAction,
        github::ComposePoint,
        github::ComposeVarForm,
        github::ComposeVarNeed,
        github::ComposeVarToday,
        github::ComposeBuildArg,
        github::ComposeBuildArgSource,
        github::ComposeVariable,
        github::ComposeVarClass,
        github::ComposeEnvFile,
        github::ComposeBuildTarget,
        github::ComposePortSource,
        github::ComposeCandidateKind,
        github::ComposeCandidate,
        github::ComposeNotice,
        github::ComposeAnalysis,
        github::ExpectedDatabaseView,
        github::EnvAnalysis,
        projects::NewProjectVariable,
        projects::VariableMode,
        projects::SecretFormat,
        projects::GenerateSpec,
        projects::NewBuildArgConfirmation,
        deployments::DeploymentStatus,
        deployments::DeploymentTrigger,
        deployments::DeploymentStage,
        deployments::StepStatus,
        deployments::DeploymentStep,
        deployments::Deployment,
        deployments::NewDeployment,
        project_git::GitSettings,
        project_git::UpdateGitSettings,
        project_git::DeployHook,
        project_git::NewDeployHook,
        project_git::UpdateDeployHook,
        project_git::CreatedDeployHook,
        project_git::HookTriggered,
        project_git::RestartRequested,
        project_overview::ServiceState,
        project_overview::Replicas,
        project_overview::ProjectService,
        project_overview::UpdateService,
        project_overview::Sparkline,
        project_overview::OverviewMetrics,
        project_overview::ProjectOverview,
        project_overview::ServiceActionAccepted,
        variables::ProjectVariable,
        variables::ManagedBy,
        variables::VariablesStatus,
        variables::GlobalVariablesReach,
        variables::PutProjectVariable,
        variables::BulkProjectVariables,
        variables::GlobalVariable,
        variables::NewGlobalVariable,
        variables::UpdateGlobalVariable,
        variables::BuildArgConfirmation,
        domains::DnsStatus,
        domains::CertStatus,
        domains::Domain,
        domains::ProjectDomains,
        domains::NewDomain,
        domains::UpdateDomain,
        domains::UpdateProjectDomains,
        domains::DomainRedirect,
        overview::OverviewPeriod,
        overview::IssueKind,
        overview::OverviewIssue,
        overview::ChartPoint,
        overview::KpiSeries,
        overview::OverviewChart,
        overview::ServerLoad,
        overview::Overview,
        metrics::MetricsRange,
        metrics::MetricsResolution,
        metrics::MetricsPoint,
        metrics::ContainerRole,
        metrics::ContainerUsage,
        metrics::MetricsServer,
        metrics::ServerMetrics,
        metrics::LiveMetrics,
        servers::Server,
        servers::ServerKind,
        servers::ServerRole,
        servers::ServerStatus,
        servers::UpdateServer,
        servers::RevokeServer,
        servers::ServerEnvironment,
        servers::NewJoinToken,
        servers::CreatedJoinToken,
        servers::JoinTokenState,
        servers::JoinTokenStatus,
        servers::ServerOpKind,
        servers::ServerOpStatus,
        servers::NewServerOp,
        servers::CreatedServerOp,
        servers::ServerOperation,
        servers::SshKey,
        servers::NewSshKey,
        servers::DeleteSshKey,
        servers::DeletedSshKey,
        servers::AssignSshKeys,
        servers::EnrollRequest,
        servers::EnrollAccepted,
        servers::EnrolledAgent,
        databases::DatabaseServer,
        databases::DatabaseLinkView,
        databases::ReplicaView,
        databases::DatabaseView,
        databases::EngineView,
        databases::NewDatabaseBody,
        databases::LinkBody,
        databases::UpdateDatabaseBody,
        databases::DeleteDatabaseBody,
        databases::RevealBody,
        databases::DatabaseCredentials,
        databases::ReplicaCredentials,
        databases::ReplicasBody,
        databases::RotationStarted,
        panel_domain::PanelDomainStatus,
        panel_domain::PanelDomain,
        panel_domain::SetPanelDomain,
        panel_domain::ConfirmPanelDomain,
        panel_domain::SetPanelDomainHsts,
        settings::GeneralSettings,
        settings::UpdateGeneralSettings,
        settings::DeploySettings,
        settings::UpdateDeploySettings,
        settings::OrgSecurity,
        settings::UpdateOrgSecurity,
        settings::DangerZone,
        settings::DeleteOrganization,
        settings::RemainingProject,
        settings::GithubAppNotice,
        settings::OrganizationDeleted,
        workspace::ThemePreset,
        workspace::WorkspaceTheme,
        workspace::Workspace,
        workspace::UpdateWorkspace,
        workspace::WorkspaceAvatarUpdated,
        system::SystemVersion,
        system::RequestUpdate,
        system::UpdateRequested,
        system::UpdateStep,
        system::UpdateProgress,
        system::SystemUpdateStatus
    ))
)]
struct ApiDoc;

/// Cookie de session (`__Host-`) et en-tete CSRF des routes protegees.
const SESSION_SCHEME: &str = "sessionCookie";
const CSRF_SCHEME: &str = "csrfHeader";

/// Nom du cookie de session (prefixe `__Host-` : `Secure`, `Path=/`, sans
/// `Domain`).
const SESSION_COOKIE: &str = "__Host-ciphera_session";

/// Exigence d'une route : aucune (`[]`), le cookie de session seul, le
/// cookie et l'en-tete CSRF, ou un cookie facultatif.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Need {
    Nothing,
    Cookie,
    CookieAndCsrf,
    OptionalCookie,
}

/// Exigence de securite de `path`.
///
/// Sans session par conception : assistant d'installation, connexion,
/// inscription, invitations, mot de passe et e-mail, sonde, deploy hook,
/// webhook et enrolement d'un agent (ces trois derniers portent leur propre
/// secret). La deconnexion lit
/// le cookie et exige le jeton CSRF. La verification du second facteur lit le
/// cookie de la session en attente de MFA (sans CSRF : exemptee), et les
/// assertions WebAuthn le lisent seulement pour le second facteur.
fn need(method: &str, path: &str) -> Need {
    match path {
        "/api/auth/logout" => Need::CookieAndCsrf,
        "/api/auth/mfa/verify" | "/api/auth/recovery-code" | "/api/auth/mfa/methods" => {
            Need::Cookie
        }
        "/api/auth/webauthn/assert/options" | "/api/auth/webauthn/assert/verify" => {
            Need::OptionalCookie
        }
        _ if path == "/api/health"
            || path.starts_with("/api/setup/")
            || path.starts_with("/api/auth/")
            || path.starts_with("/v1/hooks/deploy/")
            || path == "/v1/webhooks/github"
            || path == "/v1/agents/enroll" =>
        {
            Need::Nothing
        }
        _ if method == "GET" => Need::Cookie,
        _ => Need::CookieAndCsrf,
    }
}

/// Declare les schemas de securite et les rattache a chaque operation :
/// session pour toutes les routes protegees, en-tete CSRF en plus pour les
/// ecritures ; aucune exigence (`security: []`) pour les routes publiques.
struct Security;

impl utoipa::Modify for Security {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        use utoipa::openapi::security::{ApiKey, ApiKeyValue, SecurityRequirement, SecurityScheme};

        let components = openapi.components.get_or_insert_with(Default::default);
        components.add_security_scheme(
            SESSION_SCHEME,
            SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::with_description(
                SESSION_COOKIE,
                "Cookie de session `__Host-`, pose a la connexion (HttpOnly, Secure, SameSite=Strict).",
            ))),
        );
        components.add_security_scheme(
            CSRF_SCHEME,
            SecurityScheme::ApiKey(ApiKey::Header(ApiKeyValue::with_description(
                "X-CSRF-Token",
                "Jeton CSRF de la session, obligatoire sur toute ecriture (POST, PUT, PATCH, DELETE).",
            ))),
        );
        let no_scopes = Vec::<String>::new;
        let cookie = || SecurityRequirement::new(SESSION_SCHEME, no_scopes());
        for (path, item) in openapi.paths.paths.iter_mut() {
            let ops = [
                (&mut item.get, "GET"),
                (&mut item.put, "PUT"),
                (&mut item.post, "POST"),
                (&mut item.delete, "DELETE"),
                (&mut item.patch, "PATCH"),
            ];
            for (op, method) in ops {
                let Some(op) = op else { continue };
                op.security = Some(match need(method, path) {
                    Need::Nothing => Vec::new(),
                    Need::Cookie => vec![cookie()],
                    Need::OptionalCookie => vec![SecurityRequirement::default(), cookie()],
                    Need::CookieAndCsrf => {
                        vec![cookie().add(CSRF_SCHEME, no_scopes())]
                    }
                });
            }
        }
    }
}

/// Document OpenAPI complet de l'API du control-plane.
pub fn openapi() -> utoipa::openapi::OpenApi {
    ApiDoc::openapi()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openapi_has_health() {
        assert!(openapi().paths.paths.contains_key("/api/health"));
    }

    #[test]
    fn openapi_has_setup_endpoints() {
        let doc = openapi();
        for path in [
            "/api/setup/status",
            "/api/setup/checks",
            "/api/setup/complete",
        ] {
            assert!(doc.paths.paths.contains_key(path), "{path}");
        }
    }

    #[test]
    fn openapi_has_auth_endpoints() {
        let doc = openapi();
        for path in ["/api/auth/login", "/api/auth/logout", "/api/me"] {
            assert!(doc.paths.paths.contains_key(path), "{path}");
        }
    }

    #[test]
    fn openapi_has_mfa_endpoints() {
        let doc = openapi();
        for path in [
            "/api/me/mfa/totp/start",
            "/api/me/mfa/totp/confirm",
            "/api/me/mfa/totp",
            "/api/auth/mfa/verify",
            "/api/auth/recovery-code",
        ] {
            assert!(doc.paths.paths.contains_key(path), "{path}");
        }
    }

    #[test]
    fn operation_ids_are_unique() {
        let doc = openapi();
        let mut ids: Vec<String> = doc
            .paths
            .paths
            .values()
            .flat_map(|item| {
                [&item.get, &item.put, &item.post, &item.delete, &item.patch]
                    .into_iter()
                    .flatten()
                    .filter_map(|op| op.operation_id.clone())
                    .collect::<Vec<_>>()
            })
            .collect();
        let total = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), total, "operationId en double");
    }

    #[test]
    fn openapi_has_webauthn_endpoints() {
        let doc = openapi();
        for path in [
            "/api/auth/mfa/methods",
            "/api/auth/webauthn/status",
            "/api/me/webauthn",
            "/api/me/webauthn/{id}",
            "/api/me/webauthn/register/options",
            "/api/me/webauthn/register/verify",
            "/api/auth/webauthn/assert/options",
            "/api/auth/webauthn/assert/verify",
        ] {
            assert!(doc.paths.paths.contains_key(path), "{path}");
        }
        let pw: webauthn::DeleteWebauthn =
            serde_json::from_str(r#"{"password":"test-password-value"}"#).unwrap();
        assert!(!format!("{pw:?}").contains("test-password-value"));
    }

    #[test]
    fn openapi_has_invitation_endpoints() {
        let doc = openapi();
        for path in [
            "/api/team/invitations",
            "/api/auth/invitations/{token}",
            "/api/auth/invitations/{token}/accept",
            "/api/auth/register",
        ] {
            assert!(doc.paths.paths.contains_key(path), "{path}");
        }
        let accept: invitations::AcceptInvitation =
            serde_json::from_str(r#"{"name":"N","password":"test-password-value"}"#).unwrap();
        assert!(!format!("{accept:?}").contains("test-password-value"));
        let reg: invitations::RegisterRequest =
            serde_json::from_str(r#"{"name":"N","email":"a@example.com"}"#).unwrap();
        let dbg = format!("{reg:?}");
        assert!(!dbg.contains("a@example.com"));
        let link = invitations::InvitationLink {
            link: "/invite/SECRETTESTTOKEN".into(),
        };
        assert!(!format!("{link:?}").contains("SECRETTESTTOKEN"));
    }

    #[test]
    fn openapi_has_team_endpoints() {
        let doc = openapi();
        for path in [
            "/api/team/members",
            "/api/team/members/{id}",
            "/api/team/invitations",
            "/api/team/invitations/{id}",
        ] {
            assert!(doc.paths.paths.contains_key(path), "{path}");
        }
        let item = &doc.paths.paths["/api/team/invitations"];
        assert!(item.get.is_some() && item.post.is_some());
        let item = &doc.paths.paths["/api/team/members/{id}"];
        assert!(item.patch.is_some() && item.delete.is_some());
    }

    #[test]
    fn openapi_has_password_reset_and_notification_endpoints() {
        let doc = openapi();
        for path in [
            "/api/auth/password/forgot",
            "/api/auth/password/reset/{token}",
            "/api/auth/password/reset",
            "/api/team/members/{id}/reset-link",
            "/api/settings/notifications",
        ] {
            assert!(doc.paths.paths.contains_key(path), "{path}");
        }
        let reset: password::ResetPassword =
            serde_json::from_str(r#"{"token":"SECRETTESTTOKEN","password":"test-password-value"}"#)
                .unwrap();
        let dbg = format!("{reset:?}");
        assert!(!dbg.contains("SECRETTESTTOKEN") && !dbg.contains("test-password-value"));
        let forgot: password::ForgotPassword =
            serde_json::from_str(r#"{"email":"a@example.com"}"#).unwrap();
        assert!(!format!("{forgot:?}").contains("a@example.com"));
        let link = password::ResetLink {
            link: "/reset/SECRETTESTTOKEN".into(),
        };
        assert!(!format!("{link:?}").contains("SECRETTESTTOKEN"));
        let smtp: notifications::UpdateNotificationSettings = serde_json::from_str(
            r#"{"enabled":true,"host":"h","port":587,"tls":"starttls","password":"smtp-test-secret","from_address":"a@b.c","from_name":"C","current_password":"owner-test-secret","code":"123456"}"#,
        )
        .unwrap();
        let dbg = format!("{smtp:?}");
        assert!(!dbg.contains("smtp-test-secret") && !dbg.contains("owner-test-secret"));
        assert!(!dbg.contains("123456"));
        let keep: notifications::UpdateNotificationSettings = serde_json::from_str(
            r#"{"enabled":true,"host":"h","port":587,"tls":"tls","from_address":"a@b.c","from_name":"C","current_password":"p"}"#,
        )
        .unwrap();
        assert!(keep.password.is_none() && keep.username.is_empty());
        // Corps de step-up : champ inconnu refuse.
        assert!(serde_json::from_str::<notifications::UpdateNotificationSettings>(
            r#"{"enabled":true,"host":"h","port":587,"tls":"tls","from_address":"a@b.c","from_name":"C","current_password":"p","otp":"1"}"#,
        )
        .is_err());
    }

    #[test]
    fn openapi_has_project_endpoints() {
        let doc = openapi();
        let list = &doc.paths.paths["/api/projects"];
        assert!(list.get.is_some() && list.post.is_some());
        let one = &doc.paths.paths["/api/projects/{id}"];
        assert!(one.get.is_some() && one.patch.is_some() && one.delete.is_some());
        let body: projects::NewProject = serde_json::from_str(
            r#"{"name":"a","source":{"type":"git","repository":"o/r","branch":"main"},"build":{"kind":"compose","path":"c.yaml","service":"web"}}"#,
        )
        .unwrap();
        assert!(matches!(body.build, Some(projects::Build::Compose { .. })));
        assert!(
            serde_json::from_str::<projects::NewProject>(
                r#"{"name":"a","x":1,"source":{"type":"image","image":"n"}}"#
            )
            .is_err()
        );
    }

    #[test]
    fn openapi_has_deployment_endpoints() {
        let doc = openapi();
        assert!(
            doc.paths.paths["/api/projects/{id}/deployments"]
                .post
                .is_some()
        );
        assert!(doc.paths.paths["/api/deployments"].get.is_some());
        assert!(doc.paths.paths["/api/deployments/{id}"].get.is_some());
        assert!(
            doc.paths.paths["/api/deployments/{id}/cancel"]
                .post
                .is_some()
        );
        assert!(
            doc.paths.paths["/api/deployments/{id}/rollback"]
                .post
                .is_some()
        );
        let empty: deployments::NewDeployment = serde_json::from_str("{}").unwrap();
        assert!(empty.environment.is_none());
        assert!(
            serde_json::from_str::<deployments::NewDeployment>(
                r#"{"environment":"production","x":1}"#
            )
            .is_err()
        );
        for s in deployments::DeploymentStatus::ALL {
            assert_eq!(deployments::DeploymentStatus::parse(s.as_str()), Some(s));
        }
    }

    #[test]
    fn openapi_has_profile_endpoints() {
        let doc = openapi();
        for path in [
            "/api/me",
            "/api/me/avatar",
            "/api/me/password",
            "/api/me/sessions",
            "/api/me/sessions/{id}",
            "/api/me/notification-prefs",
        ] {
            assert!(doc.paths.paths.contains_key(path), "{path}");
        }
        let me = &doc.paths.paths["/api/me"];
        assert!(me.get.is_some() && me.patch.is_some());
        let avatar = &doc.paths.paths["/api/me/avatar"];
        assert!(avatar.get.is_some() && avatar.put.is_some() && avatar.delete.is_some());
        let update: me::UpdateMe = serde_json::from_str(
            r#"{"email":"a@example.com","current_password":"test-password-value"}"#,
        )
        .unwrap();
        let dbg = format!("{update:?}");
        assert!(!dbg.contains("a@example.com"));
        let change: me::ChangePassword = serde_json::from_str(
            r#"{"current_password":"old-test-password","new_password":"new-test-password"}"#,
        )
        .unwrap();
        let dbg = format!("{change:?}");
        assert!(!dbg.contains("old-test-password") && !dbg.contains("new-test-password"));
        assert!(serde_json::from_str::<me::UpdateMe>(r#"{"role":"owner"}"#).is_err());
    }

    #[test]
    fn openapi_has_variable_endpoints() {
        let doc = openapi();
        let project = &doc.paths.paths["/api/projects/{id}/variables"];
        assert!(project.get.is_some() && project.put.is_some());
        assert!(
            doc.paths.paths["/api/projects/{id}/variables/bulk"]
                .put
                .is_some()
        );
        assert!(
            doc.paths.paths["/api/projects/{id}/variables/{key}"]
                .delete
                .is_some()
        );
        assert!(
            doc.paths.paths["/api/projects/{id}/variables/status"]
                .get
                .is_some()
        );
        let globals = &doc.paths.paths["/api/variables"];
        assert!(globals.get.is_some() && globals.post.is_some());
        let one = &doc.paths.paths["/api/variables/{id}"];
        assert!(one.patch.is_some() && one.delete.is_some());
        assert!(doc.paths.paths["/api/variables/export"].get.is_some());
        let put: variables::PutProjectVariable =
            serde_json::from_str(r#"{"key":"K","value":"secret-value-x","secret":true}"#).unwrap();
        assert!(!format!("{put:?}").contains("secret-value-x"));
        let bulk: variables::BulkProjectVariables =
            serde_json::from_str(r#"{"content":"K=secret-value-x"}"#).unwrap();
        assert!(!format!("{bulk:?}").contains("secret-value-x"));
        let new: variables::NewGlobalVariable = serde_json::from_str(
            r#"{"key":"K","value":"secret-value-x","secret":true,"environments":["production"],"all_projects":true}"#,
        )
        .unwrap();
        assert!(!format!("{new:?}").contains("secret-value-x"));
        let patch: variables::UpdateGlobalVariable =
            serde_json::from_str(r#"{"value":"secret-value-x"}"#).unwrap();
        assert!(!format!("{patch:?}").contains("secret-value-x"));
    }

    #[test]
    fn openapi_has_settings_endpoints() {
        let doc = openapi();
        for path in [
            "/api/settings/general",
            "/api/settings/deployments",
            "/api/settings/security",
        ] {
            let item = &doc.paths.paths[path];
            assert!(item.get.is_some() && item.patch.is_some(), "{path}");
        }
        assert!(doc.paths.paths["/api/settings/danger"].get.is_some());
        assert!(doc.paths.paths["/api/organization/export"].post.is_some());
        assert!(doc.paths.paths["/api/organization"].delete.is_some());
        let del: settings::DeleteOrganization =
            serde_json::from_str(r#"{"password":"test-password-value","confirm":"SUPPRIMER"}"#)
                .unwrap();
        assert!(!format!("{del:?}").contains("test-password-value"));
        assert!(serde_json::from_str::<settings::UpdateOrgSecurity>(r#"{"x":1}"#).is_err());
    }

    #[test]
    fn openapi_has_workspace_endpoints() {
        let doc = openapi();
        let ws = &doc.paths.paths["/api/workspace"];
        assert!(ws.get.is_some() && ws.patch.is_some());
        let avatar = &doc.paths.paths["/api/workspace/avatar"];
        assert!(avatar.get.is_some() && avatar.put.is_some() && avatar.delete.is_some());
    }

    #[test]
    fn team_step_up_bodies_debug_hide_secrets() {
        let secret = r#""password":"test-password-value","code":"123456""#;
        let invite: invitations::CreateInvitation = serde_json::from_str(&format!(
            r#"{{"email":"a@example.com","role":"viewer",{secret}}}"#
        ))
        .unwrap();
        let role: team::UpdateMemberRole =
            serde_json::from_str(&format!(r#"{{"role":"viewer",{secret}}}"#)).unwrap();
        let confirm: team::StepUpConfirmation =
            serde_json::from_str(&format!("{{{secret}}}")).unwrap();
        let mfa: password::ResetMfa = serde_json::from_str(&format!("{{{secret}}}")).unwrap();
        for debug in [
            format!("{invite:?}"),
            format!("{role:?}"),
            format!("{confirm:?}"),
            format!("{mfa:?}"),
        ] {
            assert!(
                !debug.contains("test-password-value") && !debug.contains("123456"),
                "{debug}"
            );
        }
        // Le mot de passe est obligatoire.
        assert!(serde_json::from_str::<team::StepUpConfirmation>("{}").is_err());
        assert!(serde_json::from_str::<team::UpdateMemberRole>(r#"{"role":"viewer"}"#).is_err());
    }

    #[test]
    fn mfa_bodies_debug_hide_secrets() {
        let code: mfa::MfaCode = serde_json::from_str(r#"{"code":"123456"}"#).unwrap();
        assert!(!format!("{code:?}").contains("123456"));
        let pw: mfa::DisableTotp =
            serde_json::from_str(r#"{"password":"test-password-value"}"#).unwrap();
        assert!(!format!("{pw:?}").contains("test-password-value"));
        let start = mfa::TotpStart {
            otpauth_uri: "otpauth://totp/x?secret=ABCDEF".into(),
            qr_svg: "<svg/>".into(),
        };
        assert!(!format!("{start:?}").contains("ABCDEF"));
        let confirmed = mfa::TotpConfirmed {
            recovery_codes: vec!["AAAAA-BBBBB".into()],
            csrf_token: "t".into(),
        };
        assert!(!format!("{confirmed:?}").contains("AAAAA"));
    }

    #[test]
    fn login_request_debug_hides_password_and_email() {
        let req: auth::LoginRequest =
            serde_json::from_str(r#"{"email":"a@example.com","password":"test-password-value"}"#)
                .unwrap();
        assert!(!req.remember, "remember vaut false par defaut");
        let dbg = format!("{req:?}");
        assert!(!dbg.contains("test-password-value"));
        assert!(!dbg.contains("a@example.com"));
    }

    #[test]
    fn setup_admin_debug_hides_password() {
        let admin = setup::SetupAdmin {
            name: "A".into(),
            email: "a@example.com".into(),
            password: zeroize::Zeroizing::new("test-password-value".to_string()),
        };
        assert!(!format!("{admin:?}").contains("test-password-value"));
    }
}
