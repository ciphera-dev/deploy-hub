//! E-mails de l'instance (invitations, reinitialisation du mot de passe,
//! notifications de `domain::notifications`) par le serveur SMTP configure
//! dans Parametres › Notifications.
//!
//! - Transport lettre, TLS rustls (magasin de certificats du systeme) :
//!   STARTTLS obligatoire (`starttls`) ou TLS implicite (`tls`), jamais en
//!   clair, jamais de certificat invalide accepte.
//! - Le mot de passe SMTP est stocke chiffre par le coffre de l'instance
//!   (`SecretBox`) ; il n'est jamais renvoye par l'API ni journalise.
//! - Un e-mail ne part que si SMTP est active ET `CIPHERA_PUBLIC_URL` est
//!   defini (les liens sont absolus) : voir `ready`.
//! - L'envoi se fait hors du chemin de la requete (`Delivery::spawn`) : la
//!   duree de reponse ne depend ni du serveur SMTP ni de l'existence du compte.

use std::fmt;
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use lettre::message::Mailbox;
use lettre::message::header::ContentType;
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use sqlx::PgPool;
use zeroize::Zeroizing;

use crate::domain::domains::DnsResolver;
use crate::secrets::SecretBox;
use crate::state::AppState;

/// Delai maximal d'une operation SMTP (connexion, commande).
pub const SMTP_TIMEOUT: Duration = Duration::from_secs(20);

/// Chiffrement de la connexion SMTP. Pas de variante « aucun ».
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TlsMode {
    /// Connexion en clair aussitot chiffree par STARTTLS (refus si le serveur
    /// ne le propose pas) ; port 587 en general.
    StartTls,
    /// TLS des l'ouverture (SMTPS) ; port 465 en general.
    Tls,
}

impl TlsMode {
    /// `starttls` ou `tls`, exactement ; toute autre valeur est refusee.
    pub fn parse(value: &str) -> Option<TlsMode> {
        match value {
            "starttls" => Some(TlsMode::StartTls),
            "tls" => Some(TlsMode::Tls),
            _ => None,
        }
    }

    /// Valeur de la colonne `smtp_settings.tls` et de l'API.
    pub fn as_str(self) -> &'static str {
        match self {
            TlsMode::StartTls => "starttls",
            TlsMode::Tls => "tls",
        }
    }
}

/// Reglages SMTP, mot de passe dechiffre.
#[derive(Clone)]
pub struct SmtpSettings {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub tls: TlsMode,
    /// Vide : pas d'authentification.
    pub username: String,
    pub password: Option<Zeroizing<String>>,
    pub from_address: String,
    pub from_name: String,
}

impl fmt::Debug for SmtpSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SmtpSettings")
            .field("enabled", &self.enabled)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("tls", &self.tls)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "***"))
            .field("from_address", &self.from_address)
            .field("from_name", &self.from_name)
            .finish()
    }
}

/// Erreur d'envoi ou de lecture des reglages (sans secret ni contenu).
#[derive(Debug)]
pub struct MailError(String);

impl fmt::Display for MailError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "e-mail : {}", self.0)
    }
}

impl std::error::Error for MailError {}

impl MailError {
    /// Erreur portant ce seul texte (sans secret ni contenu).
    pub fn other(message: impl Into<String>) -> Self {
        MailError(message.into())
    }

    fn new(context: &str, error: impl fmt::Display) -> Self {
        MailError(format!("{context} ({error})"))
    }

    /// Serveur SMTP injoignable ou inutilisable (connexion, TLS, delai,
    /// reponse illisible), et non un refus du serveur.
    pub fn connection(detail: impl fmt::Display) -> Self {
        Self::new(UNREACHABLE, detail)
    }

    /// Vrai pour une erreur de [`MailError::connection`] : les envois
    /// suivants echoueraient de meme, inutile de les tenter.
    pub fn is_connection(&self) -> bool {
        self.0.starts_with(UNREACHABLE)
    }
}

/// Debut du message d'une erreur de connexion ([`MailError::connection`]).
const UNREACHABLE: &str = "serveur SMTP injoignable";

/// Message a envoyer, en texte brut.
#[derive(Clone)]
pub struct OutgoingMail {
    pub to: String,
    pub subject: String,
    pub text: String,
}

// Le corps porte un lien a usage unique : jamais affiche.
impl fmt::Debug for OutgoingMail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutgoingMail")
            .field("to", &"***")
            .field("subject", &self.subject)
            .field("text", &"***")
            .finish()
    }
}

/// Adresse locale, privee, lien-local, ULA ou reservee : jamais un serveur
/// SMTP valable (controle a l'enregistrement et a chaque connexion). Table
/// commune avec les destinations de sauvegarde (`shared::net`, D2 de la
/// tranche 4).
pub use shared::net::is_private_ip;

/// Transport SMTP pret a l'emploi. Le nom du serveur est resolu a chaque
/// envoi : toute adresse privee refuse l'envoi, et la connexion se fait sur
/// l'adresse verifiee (le nom ne peut pas changer entre le controle et la
/// connexion) ; le certificat reste verifie pour le nom d'origine.
#[derive(Clone)]
pub struct Mailer {
    host: String,
    port: u16,
    tls: Tls,
    credentials: Option<Credentials>,
    from: Mailbox,
    dns: Arc<dyn DnsResolver>,
    /// Tests seulement : laisse joindre une adresse locale.
    allow_private: bool,
}

impl fmt::Debug for Mailer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mailer").finish_non_exhaustive()
    }
}

impl Mailer {
    /// Transport pour ces reglages ; `None` si l'envoi est desactive ou si
    /// les reglages sont inutilisables (motif journalise, sans secret).
    pub fn from_settings(settings: &SmtpSettings, dns: Arc<dyn DnsResolver>) -> Option<Mailer> {
        if !settings.enabled {
            return None;
        }
        let parameters = match TlsParameters::new(settings.host.clone()) {
            Ok(parameters) => parameters,
            Err(e) => {
                tracing::warn!(error = %e, "transport SMTP inutilisable");
                return None;
            }
        };
        let tls = match settings.tls {
            TlsMode::StartTls => Tls::Required(parameters),
            TlsMode::Tls => Tls::Wrapper(parameters),
        };
        let credentials = (!settings.username.is_empty()).then(|| {
            let password = settings
                .password
                .as_ref()
                .map(|p| p.to_string())
                .unwrap_or_default();
            Credentials::new(settings.username.clone(), password)
        });
        let address = match settings.from_address.parse() {
            Ok(address) => address,
            Err(e) => {
                tracing::warn!(error = %e, "adresse d'expedition SMTP invalide");
                return None;
            }
        };
        let name = Some(settings.from_name.clone()).filter(|n| !n.is_empty());
        Some(Mailer {
            host: settings.host.clone(),
            port: settings.port,
            tls,
            credentials,
            from: Mailbox::new(name, address),
            dns,
            allow_private: false,
        })
    }

    /// Adresses auxquelles se connecter : le nom est resolu, aucune adresse
    /// ne doit etre privee (une seule suffit a refuser). Un refus vient des
    /// reglages du serveur (il toucherait tous les destinataires) : erreur de
    /// connexion, le lot s'arrete au premier.
    async fn checked_addresses(&self) -> Result<Vec<IpAddr>, MailError> {
        let found = self
            .dns
            .resolve(&self.host)
            .await
            .map_err(|e| MailError::connection(format!("resolution du serveur SMTP : {e}")))?;
        if found.is_empty() {
            return Err(MailError::connection("nom non resolu"));
        }
        if !self.allow_private && found.iter().any(|ip| is_private_ip(*ip)) {
            return Err(MailError::connection("adresse locale ou privee refusee"));
        }
        Ok(found)
    }

    /// Tests : autorise une adresse locale (serveur de test sur la boucle locale).
    #[cfg(test)]
    fn allowing_private(mut self) -> Self {
        self.allow_private = true;
        self
    }

    /// Envoie le message (resolution verifiee, connexion, chiffrement,
    /// authentification, envoi).
    pub async fn send(&self, mail: OutgoingMail) -> Result<(), MailError> {
        let to: Mailbox = mail
            .to
            .parse()
            .map_err(|e| MailError::new("destinataire invalide", e))?;
        let message = Message::builder()
            .from(self.from.clone())
            .to(to)
            .subject(mail.subject)
            .header(ContentType::TEXT_PLAIN)
            .body(mail.text)
            .map_err(|e| MailError::new("message invalide", e))?;
        // Les adresses verifiees sont essayees tour a tour (nom a plusieurs
        // adresses dont une seule repond) ; au plus 3, pour tenir dans le delai
        // de la tache. Un refus du serveur (4xx/5xx) arrete aussitot : il
        // repondrait de meme ailleurs.
        let mut last = MailError::connection("aucune adresse");
        for address in self.checked_addresses().await?.into_iter().take(3) {
            let mut builder =
                AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(address.to_string())
                    .port(self.port)
                    .timeout(Some(SMTP_TIMEOUT))
                    .tls(self.tls.clone());
            if let Some(credentials) = &self.credentials {
                builder = builder.credentials(credentials.clone());
            }
            match builder.build().send(message.clone()).await {
                Ok(_) => return Ok(()),
                Err(e) if e.is_transient() || e.is_permanent() => {
                    return Err(MailError::new("envoi SMTP refuse", e));
                }
                Err(e) => last = MailError::connection(e),
            }
        }
        Err(last)
    }
}

/// Futur d'un envoi.
pub type SendFuture = Pin<Box<dyn Future<Output = Result<(), MailError>> + Send>>;

/// Facon d'envoyer un message : SMTP, ou une fonction fournie par un test.
#[derive(Clone)]
pub struct Delivery(Arc<dyn Fn(Mailer, OutgoingMail) -> SendFuture + Send + Sync>);

impl Delivery {
    /// Envoi par le transport SMTP du `Mailer`.
    pub fn smtp() -> Self {
        Self(Arc::new(|mailer, mail| {
            Box::pin(async move { mailer.send(mail).await })
        }))
    }

    pub fn from_fn(
        send: impl Fn(Mailer, OutgoingMail) -> SendFuture + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(send))
    }

    /// Envoie et attend le resultat (a appeler hors du chemin d'une requete).
    pub async fn send(&self, mailer: Mailer, mail: OutgoingMail) -> Result<(), MailError> {
        (self.0)(mailer, mail).await
    }

    /// Envoie dans une tache separee : la requete n'attend pas le serveur
    /// SMTP. Un echec est journalise (sans destinataire ni contenu).
    pub fn spawn(&self, mailer: Mailer, mail: OutgoingMail, kind: &'static str) {
        let sending = (self.0)(mailer, mail);
        tokio::spawn(async move {
            if let Err(e) = sending.await {
                tracing::warn!(error = %e, kind, "e-mail non envoye");
            }
        });
    }
}

impl Default for Delivery {
    fn default() -> Self {
        Self::smtp()
    }
}

impl fmt::Debug for Delivery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Delivery")
    }
}

/// Reglages enregistres (`None` : aucun serveur SMTP), mot de passe dechiffre.
pub async fn load_settings(
    db: &PgPool,
    secrets: &SecretBox,
) -> Result<Option<SmtpSettings>, MailError> {
    type Row = (
        bool,
        String,
        i32,
        String,
        String,
        Option<Vec<u8>>,
        String,
        String,
    );
    let row: Option<Row> = sqlx::query_as(
        "SELECT enabled, host, port, tls, username, password_sealed, from_address, from_name \
         FROM smtp_settings",
    )
    .fetch_optional(db)
    .await
    .map_err(|e| MailError::new("lecture des reglages SMTP", e))?;
    let Some((enabled, host, port, tls, username, sealed, from_address, from_name)) = row else {
        return Ok(None);
    };
    let password = match sealed {
        Some(sealed) => {
            let plain = secrets
                .open_bound(crate::secrets::labels::SMTP_PASSWORD, &sealed)
                .map_err(|e| MailError::new("mot de passe SMTP", e))?;
            let text = std::str::from_utf8(&plain)
                .map_err(|_| MailError("mot de passe SMTP illisible".into()))?;
            Some(Zeroizing::new(text.to_string()))
        }
        None => None,
    };
    Ok(Some(SmtpSettings {
        enabled,
        host,
        port: u16::try_from(port).map_err(|_| MailError("port SMTP invalide".into()))?,
        tls: TlsMode::parse(&tls).ok_or_else(|| MailError("mode TLS invalide".into()))?,
        username,
        password,
        from_address,
        from_name,
    }))
}

/// Transport utilisable si l'instance peut envoyer des liens : origine
/// publique definie, SMTP configure et active. Ne depend d'aucun compte.
pub async fn ready(state: &AppState) -> Result<Option<Mailer>, MailError> {
    if state.public_url().is_none() {
        return Ok(None);
    }
    Ok(load_settings(&state.db, &state.secrets)
        .await?
        .as_ref()
        .and_then(|settings| Mailer::from_settings(settings, state.dns.clone())))
}

/// Meme condition que `ready`, sans dechiffrer le mot de passe ni construire
/// le transport : pour les lectures ouvertes (ecran « mot de passe oublie »,
/// Parametres). Ne depend d'aucun compte.
pub async fn available(state: &AppState) -> Result<bool, MailError> {
    if state.public_url().is_none() {
        return Ok(false);
    }
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM smtp_settings WHERE enabled)")
        .fetch_one(&state.db)
        .await
        .map_err(|e| MailError::new("lecture des reglages SMTP", e))
}

/// E-mail du lien de reinitialisation (30 minutes).
pub fn reset_mail(to: &str, link: &str) -> OutgoingMail {
    OutgoingMail {
        to: to.to_string(),
        subject: "Réinitialisation de votre mot de passe Ciphera".to_string(),
        text: format!(
            "Bonjour,\n\n\
             Une réinitialisation du mot de passe de votre compte Ciphera a été demandée.\n\
             Ouvrez ce lien dans les 30 minutes pour choisir un nouveau mot de passe :\n\n\
             {link}\n\n\
             Le lien ne sert qu'une fois. Si vous n'êtes pas à l'origine de cette demande, \
             ignorez ce message : votre mot de passe reste inchangé.\n"
        ),
    }
}

/// Avis envoye a l'ancienne adresse apres un changement d'e-mail (la nouvelle
/// adresse n'y figure pas).
pub fn email_changed_mail(to: &str) -> OutgoingMail {
    OutgoingMail {
        to: to.to_string(),
        subject: "Adresse e-mail de votre compte Ciphera modifiée".to_string(),
        text: "Bonjour,\n\n\
               L'adresse e-mail de votre compte Ciphera vient d'être remplacée : \
               les prochains messages ne seront plus envoyés à cette adresse.\n\n\
               Si vous n'êtes pas à l'origine de ce changement, contactez sans attendre \
               un administrateur de votre instance.\n"
            .to_string(),
    }
}

/// Type de second facteur ajoute (pour l'avis du titulaire).
#[derive(Clone, Copy, Debug)]
pub enum Factor {
    Totp,
    Passkey,
}

/// Avis envoye au titulaire quand un second facteur vient d'etre ajoute.
pub fn factor_added_mail(to: &str, factor: Factor) -> OutgoingMail {
    let what = match factor {
        Factor::Totp => "une application d'authentification (code à usage unique)",
        Factor::Passkey => "une passkey ou une clé de sécurité",
    };
    OutgoingMail {
        to: to.to_string(),
        subject: "Nouveau facteur ajouté à votre compte Ciphera".to_string(),
        text: format!(
            "Bonjour,\n\n\
             Un nouveau facteur de connexion vient d'être ajouté à votre compte Ciphera : {what}.\n\n\
             Si vous n'êtes pas à l'origine de cet ajout, changez votre mot de passe, \
             retirez ce facteur depuis votre profil et contactez sans attendre \
             un administrateur de votre instance.\n"
        ),
    }
}

/// E-mail du lien de verification d'adresse (24 heures), envoye a l'adresse a
/// confirmer : `signup` (inscription ouverte) ou changement d'adresse.
pub fn email_verification_mail(to: &str, link: &str, signup: bool) -> OutgoingMail {
    let (subject, intro) = if signup {
        (
            "Confirmez votre adresse e-mail Ciphera",
            "Une inscription à une instance Ciphera a été faite avec cette adresse.",
        )
    } else {
        (
            "Confirmez votre nouvelle adresse e-mail Ciphera",
            "Cette adresse a été indiquée comme nouvelle adresse d'un compte Ciphera.",
        )
    };
    OutgoingMail {
        to: to.to_string(),
        subject: subject.to_string(),
        text: format!(
            "Bonjour,\n\n\
             {intro}\n\
             Ouvrez ce lien dans les 24 heures pour la confirmer :\n\n\
             {link}\n\n\
             Le lien ne sert qu'une fois. Si vous n'êtes pas à l'origine de cette demande, \
             ignorez ce message : rien ne sera modifié.\n"
        ),
    }
}

/// Avis envoye au titulaire quand un administrateur remet a zero son second
/// facteur (TOTP, passkeys, codes de secours supprimes, sessions revoquees).
pub fn mfa_reset_mail(to: &str) -> OutgoingMail {
    OutgoingMail {
        to: to.to_string(),
        subject: "Second facteur de votre compte Ciphera réinitialisé".to_string(),
        text: "Bonjour,\n\n\
               Un administrateur vient de supprimer le second facteur de votre compte Ciphera \
               (application d'authentification, passkeys et codes de secours). \
               Vos sessions ont été fermées.\n\n\
               Reconnectez-vous avec votre mot de passe, puis ajoutez un nouveau facteur \
               depuis votre profil. Si vous n'êtes pas à l'origine de cette demande, \
               changez votre mot de passe et contactez sans attendre un administrateur \
               de votre instance.\n"
            .to_string(),
    }
}

/// Avis aux proprietaires apres un changement de serveur ou d'expediteur
/// SMTP, envoye par l'ancien transport (jamais de mot de passe).
pub fn smtp_changed_mail(
    to: &str,
    actor: &str,
    old: (&str, u16, &str),
    new: (&str, u16, &str),
) -> OutgoingMail {
    OutgoingMail {
        to: to.to_string(),
        subject: "Serveur d'envoi des e-mails Ciphera modifié".to_string(),
        text: format!(
            "Bonjour,\n\n\
             Les réglages d'envoi des e-mails de votre instance Ciphera ont été modifiés par {actor}.\n\n\
             Avant : serveur {}:{}, expéditeur {}\n\
             Après : serveur {}:{}, expéditeur {}\n\n\
             Si vous n'êtes pas à l'origine de ce changement, vérifiez Paramètres › Notifications \
             et les comptes de votre instance sans attendre.\n",
            old.0, old.1, old.2, new.0, new.1, new.2
        ),
    }
}

/// E-mail d'invitation (72 heures).
pub fn invitation_mail(to: &str, link: &str) -> OutgoingMail {
    OutgoingMail {
        to: to.to_string(),
        subject: "Invitation à rejoindre Ciphera".to_string(),
        text: format!(
            "Bonjour,\n\n\
             Vous êtes invité à rejoindre une instance Ciphera.\n\
             Ouvrez ce lien dans les 72 heures pour créer votre compte :\n\n\
             {link}\n\n\
             Le lien ne sert qu'une fois. Si vous ne vous attendiez pas à cette invitation, \
             ignorez ce message.\n"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Resolveur de test : adresses fixes, ou panne.
    struct Fixed(Result<Vec<IpAddr>, ()>);

    impl DnsResolver for Fixed {
        fn resolve<'a>(
            &'a self,
            _host: &'a str,
        ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<IpAddr>>> + Send + 'a>> {
            let out = self
                .0
                .clone()
                .map_err(|()| std::io::Error::other("panne du resolveur"));
            Box::pin(async move { out })
        }
    }

    fn mail() -> OutgoingMail {
        OutgoingMail {
            to: "nora@example.com".into(),
            subject: "s".into(),
            text: "t".into(),
        }
    }

    #[tokio::test]
    async fn send_refuses_private_unresolved_or_failed_names_before_connecting() {
        let mixed: Vec<IpAddr> = vec![
            "93.184.216.34".parse().unwrap(),
            "10.0.0.5".parse().unwrap(),
        ];
        for (dns, why) in [
            (Fixed(Ok(mixed)), "une adresse privee parmi d'autres"),
            (Fixed(Ok(vec![])), "nom non resolu"),
            (Fixed(Err(())), "panne du resolveur"),
        ] {
            let mailer = Mailer::from_settings(&settings(), Arc::new(dns)).unwrap();
            let e = mailer.send(mail()).await.unwrap_err();
            assert!(!e.to_string().contains("envoi SMTP"), "{why} : {e}");
            assert!(
                e.is_connection(),
                "{why} : refus des reglages = connexion : {e}"
            );
        }
    }

    #[test]
    fn private_ranges_are_recognised() {
        for ip in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.5.4",
            "192.168.0.1",
            "169.254.1.1",
            "0.0.0.0",
            "100.64.0.1",
            "198.18.0.1",
            "198.19.255.255",
            "192.0.0.8",
            "240.0.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "::8.8.8.8",
            "::10.0.0.1",
            "fd12::1",
            "fe80::1",
            "fec0::1",
            "::ffff:10.0.0.1",
            "64:ff9b::a00:1",
            "64:ff9b::7f00:1",
        ] {
            assert!(is_private_ip(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "8.8.8.8",
            "93.184.216.34",
            "172.32.0.1",
            "198.20.0.1",
            "192.0.2.1",
            "239.1.1.1",
            "2606:4700::1111",
            "64:ff9b::808:808",
            "2001:db8::1",
        ] {
            assert!(!is_private_ip(ip.parse().unwrap()), "{ip}");
        }
    }

    /// D2 (tranche 4) : la table venue de `shared::net` garde, pour le
    /// SMTP, exactement les reponses qu'elle avait dans `mail.rs` (table
    /// figee), et une adresse refusee au SMTP l'est aussi pour une
    /// sauvegarde.
    #[test]
    fn smtp_table_is_frozen_after_the_move() {
        let frozen: [(&str, bool); 20] = [
            ("127.0.0.1", true),
            ("10.0.0.1", true),
            ("172.16.5.4", true),
            ("100.64.0.1", true),
            ("169.254.169.254", true),
            ("198.18.0.1", true),
            ("192.0.0.8", true),
            ("240.0.0.1", true),
            ("::8.8.8.8", true),
            ("fd12::1", true),
            ("fec0::1", true),
            ("::ffff:10.0.0.1", true),
            ("64:ff9b::7f00:1", true),
            ("8.8.8.8", false),
            ("239.1.1.1", false),
            ("172.32.0.1", false),
            ("64:ff9b::808:808", false),
            ("64:ff9b:1::a00:1", false),
            ("2002:a00:1::1", false),
            ("2606:4700::1111", false),
        ];
        for (ip, private) in frozen {
            let ip: IpAddr = ip.parse().unwrap();
            assert_eq!(is_private_ip(ip), private, "{ip}");
            if private {
                assert!(!shared::backups::ip_allowed(ip, false), "{ip}");
            }
        }
    }

    fn settings() -> SmtpSettings {
        SmtpSettings {
            enabled: true,
            host: "smtp.example.com".into(),
            port: 587,
            tls: TlsMode::StartTls,
            username: "user".into(),
            password: Some(Zeroizing::new("smtp-test-secret".into())),
            from_address: "ciphera@example.com".into(),
            from_name: "Ciphera".into(),
        }
    }

    #[test]
    fn debug_never_shows_secrets() {
        assert!(!format!("{:?}", settings()).contains("smtp-test-secret"));
        let mail = reset_mail("nora@example.com", "https://p.example.com/reset/TOKEN");
        let shown = format!("{mail:?}");
        assert!(!shown.contains("TOKEN") && !shown.contains("nora@"));
        assert!(mail.text.contains("https://p.example.com/reset/TOKEN"));
        assert!(
            !format!(
                "{:?}",
                Mailer::from_settings(&settings(), Arc::new(Fixed(Ok(vec![])))).unwrap()
            )
            .contains("smtp-test-secret")
        );
    }

    /// Serveur SMTP injoignable (port local ferme) : l'erreur du vrai
    /// transport est classee « connexion », ce qui arrete la tache de
    /// notification au premier echec (`domain::notifications`).
    #[tokio::test]
    async fn unreachable_server_is_a_connection_error() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        for tls in [TlsMode::StartTls, TlsMode::Tls] {
            let mut s = settings();
            s.host = "127.0.0.1".into();
            s.port = port;
            s.tls = tls;
            // Garde d'adresse levee (tests seulement) : c'est bien le transport
            // lettre qui echoue, pas le refus d'adresse locale.
            let mailer =
                Mailer::from_settings(&s, Arc::new(Fixed(Ok(vec!["127.0.0.1".parse().unwrap()]))))
                    .unwrap()
                    .allowing_private();
            let err = mailer.send(mail()).await.unwrap_err();
            assert!(err.is_connection(), "{tls:?} : {err}");
            assert!(
                !err.to_string().contains("adresse locale"),
                "{tls:?} : erreur du transport attendue : {err}"
            );
        }
        assert!(!MailError::other("envoi SMTP refuse").is_connection());
    }

    /// Sans la levee de test, 127.0.0.1 est refuse avant toute connexion,
    /// en erreur de connexion.
    #[tokio::test]
    async fn loopback_is_refused_as_a_connection_error() {
        let mut s = settings();
        s.host = "127.0.0.1".into();
        let mailer =
            Mailer::from_settings(&s, Arc::new(Fixed(Ok(vec!["127.0.0.1".parse().unwrap()]))))
                .unwrap();
        let err = mailer.send(mail()).await.unwrap_err();
        assert!(err.is_connection(), "{err}");
        assert!(err.to_string().contains("adresse locale"), "{err}");
    }

    /// Un nom a plusieurs adresses : la premiere injoignable n'empeche pas la suivante.
    #[tokio::test]
    async fn next_address_is_tried_when_the_first_is_unreachable() {
        let server = std::net::TcpListener::bind("127.0.0.2:0").unwrap();
        let port = server.local_addr().unwrap().port();
        // 127.0.0.1 ferme sur ce port : seul 127.0.0.2 ecoute (puis ferme).
        std::thread::spawn(move || {
            if let Ok((mut c, _)) = server.accept() {
                use std::io::Write;
                let _ = c.write_all(
                    b"554 refuse
",
                );
            }
        });
        let mut s = settings();
        s.port = port;
        let mailer = Mailer::from_settings(
            &s,
            Arc::new(Fixed(Ok(vec![
                "127.0.0.1".parse().unwrap(),
                "127.0.0.2".parse().unwrap(),
            ]))),
        )
        .unwrap()
        .allowing_private();
        let err = mailer.send(mail()).await.unwrap_err();
        // La seconde adresse a ete jointe (reponse SMTP tronquee), alors que la
        // premiere refusait la connexion.
        assert!(err.to_string().contains("response"), "{err}");
    }

    #[test]
    fn invalid_sender_gives_no_mailer() {
        let mut s = settings();
        s.from_address = "pas une adresse".into();
        assert!(Mailer::from_settings(&s, Arc::new(Fixed(Ok(vec![])))).is_none());
    }
}
