//! Secrets generes par Ciphera a la creation d'un projet (assistant
//! « Nouveau projet », mode « Projet neuf ») : classement des variables et
//! generation cote serveur.
//!
//! # Classement
//! Regles fixes sur le nom (et sur les services du fichier Compose), sans
//! modele d'IA : le contenu du depot est une donnee, jamais une consigne.
//! - **a fournir** (`Provide`) : cle d'un service externe (`STRIPE_*`,
//!   `AWS_*`, `RESEND_*`…, `*_API_KEY`, `*_CLIENT_ID`/`*_CLIENT_SECRET`,
//!   `*_ACCESS_KEY*`, `*_WEBHOOK_SECRET`, `*_DSN`), paire de cles
//!   (`PUBLIC`/`PRIVATE`), adresse d'une base, jeton ou cle inconnus, mot de
//!   passe qui n'est pas celui d'une base du fichier. Jamais genere, meme si
//!   le client le demande ([`third_party`]).
//! - **a generer** (`Generate`) : `*_SECRET`, `SALT`/`PEPPER`, `JWT_*`,
//!   `SESSION_*`, `COOKIE_*`, `CSRF_*`, cle de chiffrement ou de signature
//!   (`ENCRYPTION_KEY`, `SIGNING_KEY`, `APP_KEY`…), mot de passe d'une base
//!   definie dans le meme fichier.
//! - **ordinaire** : le reste, avec une valeur proposee pour quelques noms
//!   connus (`NODE_ENV`, `PORT`…).
//!
//! Les variables publiques d'un frontal (`NEXT_PUBLIC_*`, `VITE_*`…) ne sont
//! jamais generees : elles finissent dans le navigateur.
//!
//! # Generation
//! [`generate`] tire ses octets de `SysRng` (CSPRNG du systeme, comme les
//! sessions et les codes de secours) ; la valeur est en `Zeroizing` et n'est
//! jamais journalisee ni renvoyee. [`check`] borne le format demande par le
//! client.

use api_types::projects::{GenerateSpec, SecretFormat};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use rand::TryRng;
use rand::rngs::SysRng;
use zeroize::Zeroizing;

/// Longueur la plus courte acceptee (octets, ou caracteres pour `alnum`).
pub const MIN_LENGTH: u16 = 16;
/// Longueur la plus longue acceptee.
pub const MAX_LENGTH: u16 = 256;
/// Longueur par defaut (octets, ou caracteres pour `alnum`).
pub const DEFAULT_LENGTH: u16 = 32;
/// Octets d'un UUID v4.
pub const UUID_LENGTH: u16 = 16;

/// Classe d'une variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Generate,
    /// A quoi sert la cle, quand Ciphera le sait.
    Provide(Option<&'static str>),
    /// Valeur proposee, quand Ciphera en connait une.
    Ordinary(Option<&'static str>),
}

/// Ce que le fichier Compose dit d'une variable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Facts {
    /// Lue par un service d'infrastructure du fichier (base, cache, file de
    /// messages, stockage, recherche).
    pub used_by_infra: bool,
    /// Le fichier definit au moins un service d'infrastructure.
    pub infra_in_file: bool,
    /// Le fichier lit l'adresse d'une base ou d'un service de donnees
    /// (`DATABASE_URL`, `REDIS_URL`…) depuis une variable a saisir : elle
    /// doit contenir le mot de passe, qu'il faut donc connaitre.
    pub address_to_provide: bool,
    /// Une adresse de base ou de service de donnees fixee dans le fichier
    /// (valeur ou defaut non vide) ne reprend aucune variable de mot de
    /// passe (`postgres://postgres:postgres@db/app`) : elle garde son propre
    /// mot de passe, que celui du service doit egaler.
    pub literal_address: bool,
}

/// Prefixes des variables publiques d'un frontal (lues par le navigateur).
const FRONTEND_PREFIXES: &[&str] = &[
    "NEXT_PUBLIC_",
    "NUXT_PUBLIC_",
    "EXPO_PUBLIC_",
    "REACT_APP_",
    "VITE_",
    "GATSBY_",
    "PUBLIC_",
];

/// Services externes connus : prefixe (ou mot du nom, pour les noms de 5
/// lettres et plus) et usage affiche.
const PROVIDERS: &[(&str, &str)] = &[
    ("STRIPE", "Paiements (Stripe)"),
    ("PAYPAL", "Paiements (PayPal)"),
    ("PADDLE", "Paiements (Paddle)"),
    ("LEMONSQUEEZY", "Paiements (Lemon Squeezy)"),
    ("AWS", "Compte AWS"),
    ("AZURE", "Microsoft Azure"),
    ("GCP", "Google Cloud"),
    ("OPENAI", "API OpenAI"),
    ("ANTHROPIC", "API Anthropic"),
    ("MISTRAL", "API Mistral"),
    ("GROQ", "API Groq"),
    ("GEMINI", "API Gemini"),
    ("COHERE", "API Cohere"),
    ("REPLICATE", "API Replicate"),
    ("HUGGINGFACE", "Hugging Face"),
    ("HF", "Hugging Face"),
    ("RESEND", "Envoi d'e-mails (Resend)"),
    ("SENDGRID", "Envoi d'e-mails (SendGrid)"),
    ("MAILGUN", "Envoi d'e-mails (Mailgun)"),
    ("POSTMARK", "Envoi d'e-mails (Postmark)"),
    ("BREVO", "Envoi d'e-mails (Brevo)"),
    ("SMTP", "Serveur d'envoi d'e-mails (SMTP)"),
    ("EMAIL_SERVER", "Serveur d'envoi d'e-mails (SMTP)"),
    ("MAIL", "Envoi d'e-mails"),
    ("SENTRY", "Suivi des erreurs (Sentry)"),
    ("POSTHOG", "Mesure d'audience (PostHog)"),
    ("TWILIO", "SMS et appels (Twilio)"),
    ("GITHUB", "GitHub"),
    ("GITLAB", "GitLab"),
    ("GOOGLE", "Google"),
    ("MICROSOFT", "Microsoft"),
    ("APPLE", "Apple"),
    ("FACEBOOK", "Facebook"),
    ("TWITTER", "X (Twitter)"),
    ("LINKEDIN", "LinkedIn"),
    ("DISCORD", "Discord"),
    ("SLACK", "Slack"),
    ("TELEGRAM", "Telegram"),
    ("AUTH0", "Auth0"),
    ("CLERK", "Clerk"),
    ("OKTA", "Okta"),
    ("SUPABASE", "Supabase"),
    ("FIREBASE", "Firebase"),
    ("CLOUDFLARE", "Cloudflare"),
    ("CF", "Cloudflare"),
    ("R2", "Stockage Cloudflare R2"),
    ("S3", "Stockage S3"),
    ("ALGOLIA", "Recherche (Algolia)"),
    ("MAPBOX", "Cartes (Mapbox)"),
    ("PUSHER", "Temps réel (Pusher)"),
    ("UPSTASH", "Upstash"),
    ("VERCEL", "Vercel"),
    ("RECAPTCHA", "reCAPTCHA"),
    ("HCAPTCHA", "hCaptcha"),
    ("TURNSTILE", "Cloudflare Turnstile"),
    ("RAZORPAY", "Paiements (Razorpay)"),
    ("PAYSTACK", "Paiements (Paystack)"),
    ("FLUTTERWAVE", "Paiements (Flutterwave)"),
    ("MOLLIE", "Paiements (Mollie)"),
    ("SQUARE", "Paiements (Square)"),
    ("BRAINTREE", "Paiements (Braintree)"),
    ("ADYEN", "Paiements (Adyen)"),
    ("PLAID", "Banque (Plaid)"),
    ("SHOPIFY", "Shopify"),
    ("TWITCH", "Twitch"),
    ("SPOTIFY", "Spotify"),
    ("DROPBOX", "Dropbox"),
    ("NOTION", "Notion"),
    ("CONTENTFUL", "Contentful"),
    ("SANITY", "Sanity"),
    ("CLOUDINARY", "Images (Cloudinary)"),
    ("MUX", "Vidéo (Mux)"),
    ("PINECONE", "Pinecone"),
    ("MAILCHIMP", "Mailchimp"),
    ("MAILJET", "Envoi d'e-mails (Mailjet)"),
    ("VONAGE", "SMS et appels (Vonage)"),
    ("DATADOG", "Supervision (Datadog)"),
    ("DD", "Supervision (Datadog)"),
    ("ROLLBAR", "Suivi des erreurs (Rollbar)"),
    ("INTERCOM", "Intercom"),
    ("HUBSPOT", "HubSpot"),
    ("AIRTABLE", "Airtable"),
    ("UPLOADTHING", "Envoi de fichiers (UploadThing)"),
];

/// Noms precis que Ciphera ne doit pas inventer : la valeur existe deja
/// ailleurs (fichier chiffre du depot…).
const NAMED_PROVIDED: &[(&str, &str)] = &[(
    "RAILS_MASTER_KEY",
    "Clé de config/credentials.yml.enc du dépôt : une nouvelle valeur le rendrait illisible",
)];

/// Dernier mot d'un reglage d'un service externe (adresse, port,
/// expediteur…) : valeur ordinaire, pas un identifiant (`SMTP_HOST`,
/// `MAIL_FROM_ADDRESS`).
const PROVIDER_SETTING_WORDS: &[&str] = &[
    "HOST",
    "PORT",
    "FROM",
    "ADDRESS",
    "NAME",
    "SECURE",
    "TLS",
    "SSL",
    "ENCRYPTION",
    "MAILER",
    "DRIVER",
    "SCHEME",
];

const OAUTH: &str = "Identifiants OAuth du fournisseur de connexion";
const API_KEY: &str = "Clé d'API d'un service externe";
const WEBHOOK: &str = "Secret de webhook donné par le service qui l'envoie";
const DSN: &str = "Adresse donnée par un service externe";
const KEY_PAIR: &str = "Clé d'une paire publique/privée : une valeur aléatoire ne convient pas";
const DATABASE_URL: &str = "Adresse de la base de données";
const EXISTING_PASSWORD: &str = "Mot de passe d'un service existant";
const SAME_AS_DATABASE: &str =
    "Doit être identique au mot de passe du service de données du fichier";
const PASSWORD_IN_ADDRESS: &str = "Mot de passe à reprendre dans l'adresse de la base, elle aussi à saisir : saisissez les deux (une valeur générée ne serait jamais réaffichée)";

/// Dernier mot d'un reglage autour d'un secret (duree, nom, algorithme…),
/// pas du secret lui-meme.
const SETTING_WORDS: &[&str] = &[
    "TTL",
    "EXPIRES",
    "EXPIRY",
    "EXPIRE",
    "EXPIRATION",
    "IN",
    "AGE",
    "ALGORITHM",
    "ALG",
    "ISSUER",
    "AUDIENCE",
    "NAME",
    "DOMAIN",
    "PATH",
    "SECURE",
    "SAMESITE",
    "HTTPONLY",
    "DRIVER",
    "STORE",
    "LIFETIME",
    "DURATION",
    "TIMEOUT",
    "URL",
    "URI",
    "HOST",
    "PORT",
    "ENABLED",
    "ENABLE",
    "DISABLED",
    "VERSION",
    "ID",
    "USER",
    "USERNAME",
    "LENGTH",
    "FILE",
    "DIR",
    "PREFIX",
    "MODE",
    "TYPE",
    "SIZE",
    "LIMIT",
    "COUNT",
    "ROUNDS",
    "ITERATIONS",
    "DAYS",
    "HOURS",
    "MINUTES",
    "SECONDS",
    "S",
    "MS",
];

/// Mots qui font d'une `*_KEY` une cle interne de chiffrement ou de
/// signature.
const INTERNAL_KEY_WORDS: &[&str] = &[
    "ENCRYPTION",
    "ENCRYPT",
    "ENC",
    "CRYPT",
    "CRYPTO",
    "CIPHER",
    "AES",
    "SIGNING",
    "SIGN",
    "SIGNATURE",
    "HMAC",
    "MASTER",
    "SECRET",
    "APP",
    "SESSION",
    "COOKIE",
    "JWT",
    "CSRF",
    "XSRF",
    "AUTH",
    "NONCE",
    "LOGGED",
    "SECURE",
];

const PASSWORD_WORDS: &[&str] = &["PASSWORD", "PASSWD", "PASS", "PWD"];

/// Prefixes d'une base ou d'un service qui garde des donnees : son mot de
/// passe est interne quand le service est dans le fichier.
const DATA_PREFIXES: &[&str] = &[
    "REDIS_",
    "VALKEY_",
    "KEYDB_",
    "RABBITMQ_",
    "AMQP_",
    "MINIO_",
    "ELASTIC_",
    "ELASTICSEARCH_",
    "OPENSEARCH_",
    "MEILI_",
    "CLICKHOUSE_",
];

/// Valeurs proposees pour des variables ordinaires connues (texte de
/// Ciphera).
const PROPOSALS: &[(&str, &str)] = &[
    ("NODE_ENV", "production"),
    ("RAILS_ENV", "production"),
    ("RACK_ENV", "production"),
    ("APP_ENV", "production"),
    ("FLASK_ENV", "production"),
    ("GO_ENV", "production"),
    ("ENVIRONMENT", "production"),
    ("MIX_ENV", "prod"),
    ("ASPNETCORE_ENVIRONMENT", "Production"),
    ("DEBUG", "false"),
    ("APP_DEBUG", "false"),
    ("LOG_LEVEL", "info"),
    ("TZ", "UTC"),
    ("PYTHONUNBUFFERED", "1"),
    ("NEXT_TELEMETRY_DISABLED", "1"),
];

fn words(upper: &str) -> Vec<&str> {
    upper.split('_').filter(|w| !w.is_empty()).collect()
}

fn has(words: &[&str], set: &[&str]) -> bool {
    words.iter().any(|w| set.contains(w))
}

/// Service externe nomme par le prefixe, ou par un mot de 5 lettres et plus
/// (`AUTH_GITHUB_ID`, `APP_STRIPE_KEY`).
fn provider(upper: &str, words: &[&str]) -> Option<&'static str> {
    PROVIDERS.iter().find_map(|(p, usage)| {
        let prefixed = upper.strip_prefix(p).is_some_and(|r| r.starts_with('_'));
        let worded = p.len() >= 5 && !p.contains('_') && words.contains(p);
        (prefixed || worded).then_some(*usage)
    })
}

/// Le nom porte une cle, un jeton, un secret ou un mot de passe.
fn keyish(words: &[&str]) -> bool {
    has(
        words,
        &[
            "KEY",
            "KEYS",
            "APIKEY",
            "TOKEN",
            "TOKENS",
            "SECRET",
            "SECRETS",
            "PASSWORD",
            "PASSWD",
            "PASS",
            "PWD",
            "CREDENTIAL",
            "CREDENTIALS",
            "DSN",
            "SALT",
        ],
    )
}

/// Valeur qu'aucune regle « a generer » ne doit atteindre : service externe,
/// client OAuth, cle d'API, jeton d'acces, webhook, DSN, paire de cles,
/// adresse d'une base.
fn external(upper: &str, w: &[&str]) -> Option<Option<&'static str>> {
    if let Some((_, usage)) = NAMED_PROVIDED.iter().find(|(n, _)| *n == upper) {
        return Some(Some(usage));
    }
    let last = w.last().copied().unwrap_or("");
    if let Some(usage) = provider(upper, w) {
        // Reglage d'un service externe (`SMTP_HOST`) : valeur ordinaire.
        if PROVIDER_SETTING_WORDS.contains(&last) {
            return None;
        }
        return Some(Some(usage));
    }
    // OAuth 2 (`CLIENT_ID`, `CLIENT_SECRET`) et OAuth 1 (`CONSUMER_KEY`,
    // `CONSUMER_SECRET`) ; pas un groupe de consommateurs Kafka ou RabbitMQ
    // (`KAFKA_CONSUMER_GROUP_ID`, `CONSUMER_TAG_ID`).
    let oauth2 = w.contains(&"CLIENT") && matches!(last, "ID" | "KEY" | "SECRET");
    let oauth1 =
        w.contains(&"CONSUMER") && !has(w, &["GROUP", "TAG"]) && matches!(last, "KEY" | "SECRET");
    if oauth2 || oauth1 {
        return Some(Some(OAUTH));
    }
    if has(w, &["API", "APIKEY"]) && keyish(w) {
        return Some(Some(API_KEY));
    }
    // Jeton ou cle d'acces (`ACCESS_TOKEN`, `ACCESS_KEY_ID`) ; pas
    // `JWT_REFRESH_SECRET`, secret de signature interne.
    if has(w, &["ACCESS", "REFRESH", "BEARER"]) && has(w, &["KEY", "TOKEN"]) {
        return Some(None);
    }
    if w.contains(&"WEBHOOK") || w.contains(&"WEBHOOKS") {
        return Some(Some(WEBHOOK));
    }
    if last == "DSN" {
        return Some(Some(DSN));
    }
    if has(w, &["PUBLIC", "PRIVATE", "PUB", "PRIV"]) && has(w, &["KEY", "KEYS", "PEM", "CERT"]) {
        return Some(Some(KEY_PAIR));
    }
    if database_family(upper) && matches!(last, "URL" | "URI" | "DSN") {
        return Some(Some(DATABASE_URL));
    }
    None
}

/// Service de donnees : base (`DATABASE_*`, `POSTGRES_*`…) ou cache, file,
/// stockage, recherche (`REDIS_*`…).
fn data_family(upper: &str) -> bool {
    database_family(upper) || DATA_PREFIXES.iter().any(|p| upper.starts_with(p))
}

/// Adresse d'une base ou d'un service de donnees (`DATABASE_URL`,
/// `REDIS_URL`, `MONGODB_URI`…) : elle contient le mot de passe.
pub fn data_address(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    let last = upper.rsplit('_').next().unwrap_or("");
    data_family(&upper) && matches!(last, "URL" | "URI" | "DSN")
}

/// Dernier mot d'un secret, pour les prefixes `JWT_`, `SESSION_`…
/// (`SESSION_PASSWORD` d'iron-session : secret interne, pas le mot de passe
/// d'un service).
const SECRET_LAST_WORDS: &[&str] = &[
    "SECRET", "SECRETS", "KEY", "KEYS", "SALT", "PEPPER", "TOKEN", "PASSWORD",
];

/// Mots qui nomment un service de donnees (`SESSION_REDIS_PASSWORD`,
/// `SESSION_DB_PASSWORD`) : son mot de passe suit la regle des services de
/// donnees, meme apres un prefixe `SESSION_` ou `COOKIE_`.
const DATA_WORDS: &[&str] = &[
    "DB",
    "DATABASE",
    "POSTGRES",
    "POSTGRESQL",
    "PG",
    "MYSQL",
    "MARIADB",
    "MONGO",
    "MONGODB",
    "REDIS",
    "VALKEY",
    "KEYDB",
    "RABBITMQ",
    "AMQP",
    "MINIO",
    "ELASTIC",
    "ELASTICSEARCH",
    "OPENSEARCH",
    "MEILI",
    "CLICKHOUSE",
];

/// Le nom designe un mot de passe (`POSTGRES_PASSWORD`, `DB_PASS`…).
pub fn password_name(name: &str) -> bool {
    has(&words(&name.to_ascii_uppercase()), PASSWORD_WORDS)
}

/// Classe la variable `name`.
pub fn classify(name: &str, facts: Facts) -> Class {
    let upper = name.to_ascii_uppercase();
    // Variable d'un frontal : finit dans le navigateur, jamais generee.
    if let Some(core) = FRONTEND_PREFIXES.iter().find_map(|p| upper.strip_prefix(p)) {
        let w = words(core);
        return match external(core, &w) {
            Some(usage) => Class::Provide(usage),
            None if keyish(&w) => Class::Provide(None),
            None => Class::Ordinary(None),
        };
    }
    let w = words(&upper);
    if let Some(usage) = external(&upper, &w) {
        return Class::Provide(usage);
    }
    let first = w.first().copied().unwrap_or("");
    let last = w.last().copied().unwrap_or("");
    // Reglage d'un secret (duree, nom, algorithme…), pas le secret.
    if SETTING_WORDS.contains(&last) {
        return Class::Ordinary(proposal(&upper));
    }
    // `JWT_*`, `SESSION_*`… : seulement le secret lui-meme (`JWT_SECRET`,
    // `SESSION_KEY`), jamais un reglage (`JWT_EXPIRATION_TIME`,
    // `CSRF_TRUSTED_ORIGINS`, `SESSION_ENGINE`). Le mot de passe d'un service
    // de donnees nomme (`SESSION_REDIS_PASSWORD`) n'en est pas : il doit
    // egaler celui du service.
    let names_data_service = has(&w, DATA_WORDS);
    let prefixed_secret = matches!(first, "JWT" | "SESSION" | "COOKIE" | "CSRF" | "XSRF")
        && SECRET_LAST_WORDS.contains(&last)
        && !(names_data_service && PASSWORD_WORDS.contains(&last));
    if has(&w, &["SECRET", "SECRETS", "SALT", "PEPPER"])
        || prefixed_secret
        || (matches!(last, "KEY" | "KEYS") && has(&w, INTERNAL_KEY_WORDS))
    {
        return Class::Generate;
    }
    if has(&w, PASSWORD_WORDS) {
        let data = data_family(&upper) || upper == "PASSWORD" || names_data_service;
        // Genere seulement quand un service de donnees du fichier le lit : il
        // fixe alors le mot de passe, et l'application lit la meme variable.
        // Lu par l'application seule, il doit egaler celui du service
        // (litteral du fichier ou autre variable) : jamais un tirage a part.
        if !facts.used_by_infra {
            return Class::Provide(Some(if facts.infra_in_file && data {
                SAME_AS_DATABASE
            } else {
                EXISTING_PASSWORD
            }));
        }
        // L'adresse de la base est a saisir : elle contient ce mot de passe,
        // que l'utilisateur doit donc connaitre.
        if facts.address_to_provide && data {
            return Class::Provide(Some(PASSWORD_IN_ADDRESS));
        }
        // Une adresse fixee dans le fichier garde son propre mot de passe :
        // un tirage a part la casserait.
        if facts.literal_address && data {
            return Class::Provide(Some(SAME_AS_DATABASE));
        }
        return Class::Generate;
    }
    // Cle, jeton ou identifiants inconnus : sans doute d'un service externe.
    if keyish(&w) {
        return Class::Provide(None);
    }
    Class::Ordinary(proposal(&upper))
}

fn proposal(upper: &str) -> Option<&'static str> {
    PROPOSALS.iter().find(|(n, _)| *n == upper).map(|(_, v)| *v)
}

/// La variable est une cle d'un service externe (ou une valeur que Ciphera
/// ne peut pas inventer), quel que soit le fichier : le serveur refuse de la
/// generer. `Some(usage)` (usage connu ou non). Un mot de passe de base
/// n'en est pas (le serveur ne voit pas le fichier).
pub fn third_party(name: &str) -> Option<Option<&'static str>> {
    let any_file = Facts {
        used_by_infra: true,
        infra_in_file: true,
        address_to_provide: false,
        literal_address: false,
    };
    match classify(name, any_file) {
        Class::Provide(usage) => Some(usage),
        _ => None,
    }
}

/// Famille d'une base de donnees (`DATABASE_URL`, `POSTGRES_*`…).
pub fn database_family(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    const PREFIXES: &[&str] = &[
        "DATABASE_",
        "DB_",
        "POSTGRES_",
        "POSTGRESQL_",
        "MYSQL_",
        "MARIADB_",
        "MONGO_",
        "MONGODB_",
    ];
    const PG: &[&str] = &[
        "PGHOST",
        "PGPORT",
        "PGUSER",
        "PGPASSWORD",
        "PGDATABASE",
        "PGSSLMODE",
    ];
    PREFIXES.iter().any(|p| upper.starts_with(p))
        || upper.ends_with("_DATABASE_URL")
        || PG.contains(&upper.as_str())
}

/// Format par defaut : 32 octets en base64url, ou 32 caracteres
/// alphanumeriques pour un mot de passe (souvent place dans une URL) et pour
/// `APP_KEY` (Laravel lit 32 caracteres bruts comme une cle de 32 octets et
/// refuse 43 caracteres base64url ; AdonisJS en veut 32 au moins).
pub fn default_spec(name: &str) -> GenerateSpec {
    let upper = name.to_ascii_uppercase();
    let kind = if has(&words(&upper), PASSWORD_WORDS) || upper == "APP_KEY" {
        SecretFormat::Alnum
    } else {
        SecretFormat::Base64url
    };
    GenerateSpec {
        kind,
        length: DEFAULT_LENGTH,
    }
}

/// Caracteres de la valeur generee pour `spec`.
pub fn chars(spec: GenerateSpec) -> u32 {
    let n = u32::from(spec.length);
    match spec.kind {
        SecretFormat::Hex => 2 * n,
        SecretFormat::Base64 => 4 * n.div_ceil(3),
        SecretFormat::Base64url => (4 * n).div_ceil(3),
        SecretFormat::Uuid => 36,
        SecretFormat::Alnum => n,
    }
}

/// Format demande par le client : genre connu, longueur dans les bornes.
pub fn check(spec: GenerateSpec) -> Result<(), String> {
    match spec.kind {
        SecretFormat::Uuid if spec.length != UUID_LENGTH => Err(format!(
            "Un UUID se génère à partir de {UUID_LENGTH} octets (length = {UUID_LENGTH})."
        )),
        SecretFormat::Uuid => Ok(()),
        _ if (MIN_LENGTH..=MAX_LENGTH).contains(&spec.length) => Ok(()),
        _ => Err(format!(
            "Longueur de la valeur générée entre {MIN_LENGTH} et {MAX_LENGTH}."
        )),
    }
}

/// Alphabet des valeurs `alnum`.
const ALNUM: &[u8; 62] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

/// Octets aleatoires du systeme.
fn random(n: usize) -> Result<Zeroizing<Vec<u8>>, rand::rngs::SysError> {
    let mut bytes = Zeroizing::new(vec![0u8; n]);
    SysRng.try_fill_bytes(bytes.as_mut_slice())?;
    Ok(bytes)
}

/// Valeur aleatoire au format `spec` (deja verifie par [`check`]).
pub fn generate(spec: GenerateSpec) -> Result<Zeroizing<String>, rand::rngs::SysError> {
    let n = usize::from(spec.length);
    Ok(match spec.kind {
        SecretFormat::Hex => {
            let bytes = random(n)?;
            let mut out = Zeroizing::new(String::with_capacity(2 * n));
            for b in bytes.iter() {
                out.push(char::from(b"0123456789abcdef"[usize::from(b >> 4)]));
                out.push(char::from(b"0123456789abcdef"[usize::from(b & 0x0f)]));
            }
            out
        }
        SecretFormat::Base64 => Zeroizing::new(STANDARD.encode(random(n)?.as_slice())),
        SecretFormat::Base64url => Zeroizing::new(URL_SAFE_NO_PAD.encode(random(n)?.as_slice())),
        SecretFormat::Uuid => {
            let bytes = random(usize::from(UUID_LENGTH))?;
            let mut raw = Zeroizing::new([0u8; 16]);
            raw.copy_from_slice(bytes.as_slice());
            Zeroizing::new(
                uuid::Builder::from_random_bytes(*raw)
                    .into_uuid()
                    .to_string(),
            )
        }
        SecretFormat::Alnum => {
            // Tirage par rejet : 248 = 4 x 62, aucun biais de modulo.
            let mut out = Zeroizing::new(String::with_capacity(n));
            while out.len() < n {
                for b in random(64)?.iter() {
                    if *b < 248 && out.len() < n {
                        out.push(char::from(ALNUM[usize::from(*b % 62)]));
                    }
                }
            }
            out
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(kind: SecretFormat, length: u16) -> GenerateSpec {
        GenerateSpec { kind, length }
    }

    const NONE: Facts = Facts {
        used_by_infra: false,
        infra_in_file: false,
        address_to_provide: false,
        literal_address: false,
    };
    const DB: Facts = Facts {
        used_by_infra: true,
        infra_in_file: true,
        address_to_provide: false,
        literal_address: false,
    };

    #[test]
    fn internal_secrets_are_generated() {
        for name in [
            "JWT_SECRET",
            "AUTH_SECRET",
            "NEXTAUTH_SECRET",
            "BETTER_AUTH_SECRET",
            "SECRET_KEY",
            "SECRET_KEY_BASE",
            "APP_SECRET",
            "CRON_SECRET",
            "SESSION_SECRET",
            "SESSION_KEY",
            "JWT_SIGNING_KEY",
            "JWT_KEY",
            "ENCRYPTION_KEY",
            "SIGNING_KEY",
            "HMAC_KEY",
            "COOKIE_SECRET",
            "CSRF_SECRET",
            "SALT",
            "PASSWORD_SALT",
            "HASH_PEPPER",
            "APP_KEY",
            "MASTER_KEY",
            // iron-session et semblables : secret interne, pas le mot de
            // passe d'un service.
            "SESSION_PASSWORD",
            "COOKIE_PASSWORD",
        ] {
            assert_eq!(classify(name, NONE), Class::Generate, "{name}");
            assert_eq!(classify(name, DB), Class::Generate, "{name}");
        }
        assert_eq!(
            default_spec("SESSION_PASSWORD"),
            spec(SecretFormat::Alnum, 32)
        );
    }

    #[test]
    fn third_party_credentials_are_provided() {
        for name in [
            "RESEND_API_KEY",
            "STRIPE_SECRET_KEY",
            "STRIPE_WEBHOOK_SECRET",
            "STRIPE_PRICE_ID",
            "GOOGLE_CLIENT_ID",
            "GOOGLE_CLIENT_SECRET",
            "GITHUB_CLIENT_SECRET",
            "AUTH_GITHUB_ID",
            "SENTRY_DSN",
            "AWS_ACCESS_KEY_ID",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_REGION",
            "OPENAI_API_KEY",
            "SMTP_PASSWORD",
            "API_KEY",
            "WEBHOOK_SECRET",
            "MAPBOX_KEY",
            "LICENSE_KEY",
            "ACCESS_TOKEN",
            "GITHUB_TOKEN",
            "S3_SECRET_KEY",
            "DATABASE_URL",
            "PAYSTACK_SECRET_KEY",
            "FLUTTERWAVE_SECRET_KEY",
            "RAZORPAY_KEY_SECRET",
            "MOLLIE_SECRET",
            "SHOPIFY_API_SECRET",
            "CONSUMER_SECRET",
            "TWITTER_CONSUMER_KEY",
            "DD_API_KEY",
        ] {
            assert!(
                matches!(classify(name, NONE), Class::Provide(_)),
                "{name} : {:?}",
                classify(name, NONE)
            );
            assert!(third_party(name).is_some(), "{name}");
            // Jamais genere, meme quand le fichier a une base.
            assert!(matches!(classify(name, DB), Class::Provide(_)), "{name}");
        }
        assert_eq!(
            classify("RESEND_API_KEY", NONE),
            Class::Provide(Some("Envoi d'e-mails (Resend)"))
        );
    }

    #[test]
    fn tricky_names() {
        // Paire de cles : une valeur aleatoire ne convient pas.
        for name in [
            "PUBLIC_KEY",
            "PRIVATE_KEY",
            "JWT_PRIVATE_KEY",
            "VAPID_PUBLIC_KEY",
        ] {
            assert!(matches!(classify(name, NONE), Class::Provide(_)), "{name}");
        }
        // Variables publiques d'un frontal : jamais generees.
        assert_eq!(classify("NEXT_PUBLIC_API_URL", NONE), Class::Ordinary(None));
        assert_eq!(
            classify("NEXT_PUBLIC_APP_NAME", NONE),
            Class::Ordinary(None)
        );
        assert!(matches!(
            classify("NEXT_PUBLIC_STRIPE_PUBLISHABLE_KEY", NONE),
            Class::Provide(_)
        ));
        assert!(matches!(
            classify("VITE_SESSION_SECRET", NONE),
            Class::Provide(_)
        ));
        assert_eq!(classify("API_URL", NONE), Class::Ordinary(None));
        // Reglages d'un secret, pas le secret.
        for name in [
            "JWT_EXPIRES_IN",
            "JWT_ALGORITHM",
            "SESSION_MAX_AGE",
            "SESSION_COOKIE_NAME",
            "SESSION_DRIVER",
            "SECRET_KEY_FILE",
            "CSRF_TRUSTED_ORIGINS",
            "JWT_EXPIRATION_TIME",
            "JWT_EXP",
            "JWT_EXPIRATION_DELTA",
            "JWT_ACCESS_EXPIRATION",
            "JWT_REFRESH_EXPIRATION",
            "SESSION_ENGINE",
            "SESSION_BACKEND",
            "SESSION_ENCRYPT",
            "COOKIE_SAME_SITE",
            "CSRF_COOKIE_SECURE",
            // Groupe de consommateurs (Kafka, RabbitMQ) : pas OAuth 1.
            "KAFKA_CONSUMER_GROUP_ID",
            "CONSUMER_GROUP_ID",
            "RABBITMQ_CONSUMER_TAG_ID",
            "CONSUMER_ID",
        ] {
            assert!(matches!(classify(name, NONE), Class::Ordinary(_)), "{name}");
            assert!(matches!(classify(name, DB), Class::Ordinary(_)), "{name}");
        }
        // Reglages d'un service externe : ordinaires ; ses identifiants
        // restent a fournir.
        for name in [
            "SMTP_HOST",
            "SMTP_PORT",
            "MAIL_HOST",
            "MAIL_PORT",
            "MAIL_FROM_ADDRESS",
            "MAIL_MAILER",
            "EMAIL_SERVER_HOST",
        ] {
            assert!(matches!(classify(name, NONE), Class::Ordinary(_)), "{name}");
        }
        for name in [
            "SMTP_PASSWORD",
            "SMTP_USER",
            "MAIL_PASSWORD",
            "MAIL_USERNAME",
        ] {
            assert!(matches!(classify(name, NONE), Class::Provide(_)), "{name}");
        }
        // Rails : la cle dechiffre un fichier du depot.
        assert!(matches!(
            classify("RAILS_MASTER_KEY", DB),
            Class::Provide(Some(_))
        ));
        assert!(third_party("RAILS_MASTER_KEY").is_some());
    }

    #[test]
    fn database_passwords_depend_on_the_file() {
        for name in [
            "POSTGRES_PASSWORD",
            "PASSWORD",
            "DB_PASSWORD",
            "MYSQL_ROOT_PASSWORD",
        ] {
            assert_eq!(classify(name, DB), Class::Generate, "{name}");
            // Base externe : mot de passe a fournir.
            assert!(matches!(classify(name, NONE), Class::Provide(_)), "{name}");
        }
        // Mot de passe lu seulement par l'application : il doit egaler celui
        // du service (litteral ou autre variable), jamais un tirage a part.
        let app_side = Facts {
            used_by_infra: false,
            infra_in_file: true,
            ..NONE
        };
        for name in ["DB_PASSWORD", "DATABASE_PASSWORD", "REDIS_PASSWORD"] {
            assert_eq!(
                classify(name, app_side),
                Class::Provide(Some(SAME_AS_DATABASE)),
                "{name}"
            );
        }
        // Adresse de la base a saisir : elle contient le mot de passe, qui
        // n'est donc pas genere (il ne serait jamais reaffiche).
        let with_address = Facts {
            address_to_provide: true,
            ..DB
        };
        assert_eq!(
            classify("POSTGRES_PASSWORD", with_address),
            Class::Provide(Some(PASSWORD_IN_ADDRESS))
        );
        assert_eq!(classify("JWT_SECRET", with_address), Class::Generate);
        assert!(data_address("DATABASE_URL"));
        assert!(data_address("REDIS_URL"));
        assert!(data_address("MONGODB_URI"));
        assert!(!data_address("APP_URL"));
        assert!(!data_address("POSTGRES_PASSWORD"));
        // Mot de passe d'autre chose : a fournir.
        assert!(matches!(
            classify("ADMIN_PASSWORD", app_side),
            Class::Provide(_)
        ));
        // Le serveur ne refuse pas un mot de passe de base (il ne voit pas le
        // fichier).
        assert!(third_party("POSTGRES_PASSWORD").is_none());
        assert!(third_party("JWT_SECRET").is_none());
    }

    /// M-A : le mot de passe du magasin de sessions (Redis, base) est celui
    /// du service de donnees, pas un secret interne.
    #[test]
    fn session_store_passwords_follow_the_data_service() {
        let app_side = Facts {
            used_by_infra: false,
            infra_in_file: true,
            ..NONE
        };
        for name in [
            "SESSION_REDIS_PASSWORD",
            "SESSION_DB_PASSWORD",
            "SESSION_DATABASE_PASSWORD",
            "SESSION_POSTGRES_PASSWORD",
            "SESSION_MYSQL_PASSWORD",
            "SESSION_MONGO_PASSWORD",
            "COOKIE_REDIS_PASSWORD",
            "SESSION_VALKEY_PASSWORD",
        ] {
            assert_eq!(
                classify(name, app_side),
                Class::Provide(Some(SAME_AS_DATABASE)),
                "{name}"
            );
            // Lu par le service de donnees du fichier : genere.
            assert_eq!(classify(name, DB), Class::Generate, "{name}");
            assert!(matches!(classify(name, NONE), Class::Provide(_)), "{name}");
        }
        // Sans service de donnees nomme : secret interne.
        assert_eq!(classify("SESSION_PASSWORD", app_side), Class::Generate);
        assert_eq!(classify("SESSION_SECRET", app_side), Class::Generate);
        assert_eq!(classify("SESSION_REDIS_SECRET", app_side), Class::Generate);
    }

    /// I-A : une adresse de base fixee sans le mot de passe du service.
    #[test]
    fn literal_address_blocks_database_passwords() {
        let literal = Facts {
            literal_address: true,
            ..DB
        };
        for name in [
            "POSTGRES_PASSWORD",
            "DB_PASSWORD",
            "REDIS_PASSWORD",
            "PASSWORD",
        ] {
            assert_eq!(
                classify(name, literal),
                Class::Provide(Some(SAME_AS_DATABASE)),
                "{name}"
            );
        }
        // L'adresse a saisir garde son message.
        assert_eq!(
            classify(
                "POSTGRES_PASSWORD",
                Facts {
                    address_to_provide: true,
                    ..literal
                }
            ),
            Class::Provide(Some(PASSWORD_IN_ADDRESS))
        );
        // Les autres secrets ne changent pas.
        assert_eq!(classify("JWT_SECRET", literal), Class::Generate);
        assert!(password_name("POSTGRES_PASSWORD"));
        assert!(password_name("db_pass"));
        assert!(!password_name("POSTGRES_USER"));
    }

    #[test]
    fn ordinary_values_and_proposals() {
        assert_eq!(
            classify("NODE_ENV", NONE),
            Class::Ordinary(Some("production"))
        );
        assert_eq!(classify("LOG_LEVEL", NONE), Class::Ordinary(Some("info")));
        assert_eq!(classify("POSTGRES_USER", DB), Class::Ordinary(None));
        assert_eq!(classify("PORT", NONE), Class::Ordinary(None));
        assert_eq!(classify("APP_URL", NONE), Class::Ordinary(None));
    }

    #[test]
    fn database_family_is_flagged() {
        for name in [
            "DATABASE_URL",
            "POSTGRES_PASSWORD",
            "POSTGRES_DB",
            "PGHOST",
            "MYSQL_DATABASE",
            "DB_HOST",
            "MONGODB_URI",
        ] {
            assert!(database_family(name), "{name}");
        }
        for name in ["REDIS_URL", "JWT_SECRET", "NODE_ENV", "DEBUG"] {
            assert!(!database_family(name), "{name}");
        }
    }

    #[test]
    fn default_formats() {
        assert_eq!(
            default_spec("JWT_SECRET"),
            spec(SecretFormat::Base64url, 32)
        );
        assert_eq!(
            default_spec("POSTGRES_PASSWORD"),
            spec(SecretFormat::Alnum, 32)
        );
        // Laravel lit 32 caracteres bruts comme une cle de 32 octets.
        assert_eq!(default_spec("APP_KEY"), spec(SecretFormat::Alnum, 32));
        assert_eq!(chars(spec(SecretFormat::Hex, 32)), 64);
        assert_eq!(chars(spec(SecretFormat::Base64, 32)), 44);
        assert_eq!(chars(spec(SecretFormat::Base64url, 32)), 43);
        assert_eq!(chars(spec(SecretFormat::Uuid, 16)), 36);
        assert_eq!(chars(spec(SecretFormat::Alnum, 40)), 40);
    }

    #[test]
    fn specs_are_bounded() {
        for ok in [
            spec(SecretFormat::Hex, 16),
            spec(SecretFormat::Base64, 256),
            spec(SecretFormat::Base64url, 32),
            spec(SecretFormat::Alnum, 64),
            spec(SecretFormat::Uuid, 16),
        ] {
            assert_eq!(check(ok), Ok(()), "{ok:?}");
        }
        for bad in [
            spec(SecretFormat::Hex, 15),
            spec(SecretFormat::Hex, 0),
            spec(SecretFormat::Base64, 257),
            spec(SecretFormat::Alnum, u16::MAX),
            spec(SecretFormat::Uuid, 32),
        ] {
            assert!(check(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn generated_values_have_the_right_length_and_alphabet() {
        let hex = generate(spec(SecretFormat::Hex, 32)).unwrap();
        assert_eq!(hex.len(), 64);
        assert!(
            hex.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );

        let b64 = generate(spec(SecretFormat::Base64, 32)).unwrap();
        assert_eq!(b64.len(), 44);
        assert_eq!(STANDARD.decode(b64.as_bytes()).unwrap().len(), 32);

        let url = generate(spec(SecretFormat::Base64url, 32)).unwrap();
        assert_eq!(url.len(), 43);
        assert!(
            url.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        assert_eq!(URL_SAFE_NO_PAD.decode(url.as_bytes()).unwrap().len(), 32);

        let id = generate(spec(SecretFormat::Uuid, 16)).unwrap();
        let parsed = uuid::Uuid::parse_str(&id).unwrap();
        assert_eq!(id.len(), 36);
        assert_eq!(parsed.get_version_num(), 4);

        for n in [16u16, 33, 256] {
            let pw = generate(spec(SecretFormat::Alnum, n)).unwrap();
            assert_eq!(pw.len(), usize::from(n));
            assert!(pw.bytes().all(|b| b.is_ascii_alphanumeric()));
        }
        // Deux tirages differents.
        assert_ne!(
            *generate(spec(SecretFormat::Base64url, 32)).unwrap(),
            *generate(spec(SecretFormat::Base64url, 32)).unwrap()
        );
    }

    /// Tirage uniforme : sur un grand echantillon, chaque caractere de
    /// l'alphabet alphanumerique sort (aucun biais grossier par modulo).
    #[test]
    fn alnum_uses_the_whole_alphabet() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..40 {
            seen.extend(generate(spec(SecretFormat::Alnum, 256)).unwrap().bytes());
        }
        assert_eq!(seen.len(), 62);
    }
}
