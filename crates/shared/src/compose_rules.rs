//! Listes de la politique Compose partagees entre l'agent (qui l'applique,
//! `compose_policy`) et le plan de controle (qui l'annonce avant le premier
//! deploiement, `compose_analysis`) : une seule source, aucune derive.

/// Cles acceptees d'un service (chacune avec ses regles propres dans
/// l'agent).
pub const SERVICE_KEYS: &[&str] = &[
    "image",
    "build",
    "command",
    "entrypoint",
    "environment",
    "env_file",
    "depends_on",
    "healthcheck",
    "restart",
    "volumes",
    "working_dir",
    "user",
    "labels",
    "deploy",
    "expose",
    "init",
    "stop_signal",
    "stop_grace_period",
    "tmpfs",
    "ulimits",
    "read_only",
    "shm_size",
    "mem_limit",
    "memswap_limit",
    "mem_reservation",
    "cpus",
    "cpu_shares",
    "pids_limit",
    "platform",
    "pull_policy",
    "profiles",
    "scale",
    "stdin_open",
    "tty",
    "hostname",
    "domainname",
    "extra_hosts",
    "dns",
    "dns_search",
    "links",
    "cap_add",
    "cap_drop",
    "security_opt",
    "networks",
    "extends",
    "annotations",
    "attach",
    "logging",
];

/// Cles refusees d'un service (valeur non vide), avec la phrase d'action de
/// l'agent.
pub const SERVICE_DENIED: &[(&str, &str)] = &[
    ("privileged", "privilege de l'hote : retirez privileged"),
    (
        "network_mode",
        "reseau de l'hote ou d'un autre conteneur : retirez network_mode (chaque service est place sur le reseau du projet)",
    ),
    ("pid", "espace de noms PID de l'hote : retirez pid"),
    ("ipc", "espace de noms IPC de l'hote : retirez ipc"),
    ("devices", "peripherique de l'hote : retirez devices"),
    (
        "device_cgroup_rules",
        "peripherique de l'hote : retirez device_cgroup_rules",
    ),
    ("gpus", "peripherique de l'hote : retirez gpus"),
    (
        "ports",
        "port publie sur l'hote : remplacez ports par expose (le proxy publie le service expose)",
    ),
    ("userns_mode", "privilege de l'hote : retirez userns_mode"),
    ("uts", "privilege de l'hote : retirez uts"),
    ("cgroup", "privilege de l'hote : retirez cgroup"),
    (
        "cgroup_parent",
        "privilege de l'hote : retirez cgroup_parent",
    ),
    ("sysctls", "reglage du noyau : retirez sysctls"),
    (
        "runtime",
        "environnement d'execution de l'hote : retirez runtime",
    ),
    ("isolation", "privilege de l'hote : retirez isolation"),
    (
        "volumes_from",
        "volumes d'un autre conteneur : partagez plutot un volume nomme",
    ),
    (
        "external_links",
        "conteneur hors du projet : retirez external_links",
    ),
    (
        "container_name",
        "nom de conteneur fixe : retirez container_name (Ciphera nomme les conteneurs)",
    ),
    ("use_api_socket", "socket Docker : retirez use_api_socket"),
    ("provider", "programme de l'hote : retirez provider"),
    ("post_start", "commande privilegiee : retirez post_start"),
    ("pre_stop", "commande privilegiee : retirez pre_stop"),
    (
        "label_file",
        "fichier lu sur l'hote : retirez label_file et ecrivez les etiquettes dans labels",
    ),
    (
        "configs",
        "fichier lu sur l'hote : retirez configs et montez un fichier du depot en lecture seule (./fichier:/cible:ro)",
    ),
    (
        "secrets",
        "fichier lu sur l'hote : retirez secrets et passez la valeur par les variables du projet dans Ciphera",
    ),
];

/// Cles refusees d'une section `build`, avec la phrase d'action de l'agent.
pub const BUILD_DENIED: &[(&str, &str)] = &[
    (
        "entitlements",
        "entitlement BuildKit (security.insecure, network.host) : retirez entitlements",
    ),
    ("network", "reseau du build : retirez network"),
    ("privileged", "privilege de l'hote : retirez privileged"),
    (
        "additional_contexts",
        "contexte hors du depot : retirez additional_contexts",
    ),
    ("ssh", "agent SSH de l'hote : retirez ssh"),
    (
        "secrets",
        "fichier lu sur l'hote : retirez secrets du build",
    ),
    ("cache_from", "cache hors de BuildKit : retirez cache_from"),
    ("cache_to", "cache hors de BuildKit : retirez cache_to"),
    (
        "extra_hosts",
        "reseau du build : retirez extra_hosts du build",
    ),
];

/// Cles de premier niveau acceptees (`x-*` aussi) ; `include` est refuse,
/// toute autre cle aussi.
pub const ROOT_KEYS: &[&str] = &["name", "version", "services", "volumes", "networks"];

/// Options `security_opt` acceptees (toutes les autres sont refusees).
pub const SECURITY_OPTS: &[&str] = &[
    "no-new-privileges",
    "no-new-privileges:true",
    "no-new-privileges=true",
];

/// Options acceptees d'un montage court du depot (`./x:/y:<options>`).
pub const MOUNT_OPTIONS: &[&str] = &["ro", "readonly"];

/// Cles acceptees d'une section `build` (texte seulement) ; `BUILD_DENIED`
/// refusees si non vides, toute autre refusee.
pub const BUILD_KEYS: &[&str] = &["context", "dockerfile", "target"];

/// Cle `args` d'une section `build` : arguments de build, regles propres
/// (`build_args`).
pub const BUILD_ARGS_KEY: &str = "args";

/// Reglages d'un reseau d'un service ignores (le service est rattache au
/// reseau du projet par Ciphera ; Docker attribue les adresses).
pub const IGNORED_NETWORK_KEYS: &[&str] = &[
    "ipv4_address",
    "ipv6_address",
    "mac_address",
    "link_local_ips",
    "priority",
    "gw_priority",
    "driver_opts",
    "interface_name",
];

/// Phrase d'une cle inconnue de la liste blanche.
pub const UNSUPPORTED: &str = "cle non prise en charge par Ciphera : retirez-la";
/// Montage court du depot mal forme (plus de trois parties, cible relative).
pub const SHORT_MOUNT_INVALID: &str = "montage invalide : ecrivez ./chemin:/cible:ro";

/// Alias au plus d'un service sur le reseau du projet.
pub const MAX_ALIASES: usize = 16;
/// Suffixe des alias poses par Ciphera (`<service>.internal`).
pub const INTERNAL_SUFFIX: &str = ".internal";
/// Prefixe des alias reserve a Ciphera.
pub const RESERVED_ALIAS_PREFIX: &str = "ciphera-";

/// Alias DNS d'un service : `[a-z0-9]`, `-` et `.` a l'interieur, 63
/// caracteres au plus, jamais dans l'espace `.internal` ni le prefixe
/// `ciphera-` de Ciphera. (Un alias egal au nom d'un service est refuse par
/// la politique, qui connait les services.)
pub fn valid_alias(alias: &str) -> bool {
    let b = alias.as_bytes();
    (1..=63).contains(&b.len())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'.'))
        && b[0].is_ascii_alphanumeric()
        && b[b.len() - 1].is_ascii_alphanumeric()
        && !alias.ends_with(INTERNAL_SUFFIX)
        && !alias.starts_with(RESERVED_ALIAS_PREFIX)
}

/// Prefixe des reseaux des bases managees (`ciphera-db-<uuid>`) : reserve a
/// Ciphera. Un fichier Compose qui declare ou rejoint un reseau de ce nom
/// est refuse (seuls les services de l'environnement lie y sont rattaches,
/// par l'agent).
pub const DATABASE_NETWORK_PREFIX: &str = "ciphera-db-";

/// Nom (cle ou `name`) de reseau Compose reserve aux bases : il contient
/// `DATABASE_NETWORK_PREFIX` (la forme normalisee prefixe le nom du projet).
pub fn reserved_network_name(name: &str) -> bool {
    name.contains(DATABASE_NETWORK_PREFIX)
}

/// Nom de service Compose accepte par Ciphera : jamais de point (D18).
/// Compose donne a chaque service son nom comme alias sur chacun de ses
/// reseaux, reseau d'une base compris : un service `web.db.internal`
/// prendrait l'alias d'une base. Un alias de base contient forcement un
/// point ; `api-internal` ou `internal` restent permis.
pub fn valid_service_name(name: &str) -> bool {
    !name.contains('.')
}

#[cfg(feature = "compose")]
mod build_args;
#[cfg(feature = "compose")]
mod values;
#[cfg(feature = "compose")]
pub use build_args::*;
#[cfg(feature = "compose")]
pub use values::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_are_disjoint_and_aliases_checked() {
        for (k, _) in SERVICE_DENIED {
            assert!(!SERVICE_KEYS.contains(k), "{k} a la fois accepte et refuse");
        }
        assert!(valid_alias("db.local"));
        assert!(!valid_alias("ciphera-db"));
        assert!(!valid_alias("db.internal"));
        assert!(!valid_alias("-db"));
        assert!(!valid_alias(&"a".repeat(64)));
    }

    #[test]
    fn dotted_service_names_and_database_networks_are_reserved() {
        for bad in ["web-db.db.internal", "a.b", ".", "web."] {
            assert!(!valid_service_name(bad), "{bad}");
        }
        for ok in ["api-internal", "internal", "web", "web_1", "Web-2"] {
            assert!(valid_service_name(ok), "{ok}");
        }
        assert!(reserved_network_name("ciphera-db-0123"));
        assert!(reserved_network_name("shop_ciphera-db-0123"));
        assert!(!reserved_network_name("ciphera-internal"));
        assert!(!reserved_network_name("db"));
        // Un alias de base (`<nom>.db.internal`) est deja refuse comme alias.
        assert!(!valid_alias("shop.db.internal"));
        assert!(!valid_alias("ciphera-db-0123"));
    }
}
