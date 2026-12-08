//! Regles Compose sur les valeurs (journaux, limites, `deploy`, repliques,
//! sous-cles des montages longs), appliquees par l'agent et annoncees par
//! l'apercu du plan de controle. Chaque controle renvoie des constats
//! `(suffixe d'emplacement, phrase d'action)` : le suffixe (`""`,
//! `.driver`, `.options.max-size`…) se colle a l'emplacement de la valeur.

use serde_json::{Map, Value};

use super::UNSUPPORTED;

/// Constat : suffixe d'emplacement et phrase d'action de l'agent.
pub type Finding = (String, String);

/// Taille au plus d'un fichier de journal (`logging.options.max-size`).
pub const MAX_LOG_SIZE: u64 = 100 << 20;
/// Fichiers de journal au plus (`logging.options.max-file`).
pub const MAX_LOG_FILES: u64 = 10;
/// Pilotes de journaux acceptes : locaux, lus par `docker logs`. Un pilote
/// reseau (syslog, gelf, fluentd, awslogs...) enverrait les journaux hors du
/// noeud, sans le filtrage de sortie des applications.
pub const LOG_DRIVERS: &[&str] = &["json-file", "local"];

/// Fichiers ouverts au plus (`ulimits.nofile`).
pub const MAX_NOFILE: u64 = 1 << 20;
/// Processus au plus par utilisateur (`ulimits.nproc` ; `pids_limit` borne
/// de toute facon le conteneur).
pub const MAX_NPROC: u64 = 65536;
/// Memoire verrouillee au plus (`ulimits.memlock`, octets).
pub const MAX_MEMLOCK: u64 = 64 << 20;

/// Repliques au plus par service (`scale`, `deploy.replicas`) ; le service
/// expose en a exactement une (verifie au plan de deploiement).
pub const MAX_REPLICAS: u64 = 4;

/// Sous-cles acceptees de `deploy`, puis de ses sous-tables.
pub const DEPLOY_KEYS: &[&str] = &["resources", "replicas", "restart_policy"];
pub const DEPLOY_RESOURCES_KEYS: &[&str] = &["limits", "reservations"];
pub const DEPLOY_LIMITS_KEYS: &[&str] = &["cpus", "memory", "pids"];
pub const DEPLOY_RESERVATIONS_KEYS: &[&str] = &["cpus", "memory"];
pub const DEPLOY_RESTART_KEYS: &[&str] = &["condition", "delay", "max_attempts", "window"];

/// Options acceptees d'un montage long `volume` et `tmpfs`.
pub const VOLUME_MOUNT_OPTIONS: &[&str] = &["nocopy"];
pub const TMPFS_MOUNT_OPTIONS: &[&str] = &["size", "mode"];

const TABLE: &str = "table attendue";

/// Valeur neutre : absente, `false`, liste ou objet vides (une cle refusee
/// avec une telle valeur est ignoree).
pub fn is_empty(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => true,
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        _ => false,
    }
}

/// Octets d'une taille Compose ou Docker : entier, ou texte
/// `<n>[b|k|m|g][b|ib]` (multiples de 1024).
pub fn parse_size(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => {
            let s = s.trim().to_ascii_lowercase();
            let digits = s.bytes().take_while(u8::is_ascii_digit).count();
            let n: u64 = s[..digits].parse().ok()?;
            let unit = s[digits..].trim_start();
            let unit = unit
                .strip_suffix("ib")
                .or_else(|| unit.strip_suffix('b'))
                .unwrap_or(unit);
            let shift = match unit {
                "" => 0,
                "k" => 10,
                "m" => 20,
                "g" => 30,
                _ => return None,
            };
            n.checked_mul(1 << shift)
        }
        _ => None,
    }
}

/// Entier positif (nombre ou texte).
pub fn parse_count(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// Nombre de repliques d'un service : entier ou texte entier.
pub fn replica_count(value: &Value) -> Option<u64> {
    parse_count(value)
}

/// Repliques (`scale`, `deploy.replicas`) : phrase du refus, s'il y en a un.
pub fn replicas(value: &Value) -> Option<&'static str> {
    if value.is_null() {
        return None;
    }
    match replica_count(value) {
        Some(n) if n <= MAX_REPLICAS => None,
        Some(_) => Some("trop de repliques : 4 au plus par service"),
        None => Some("nombre de repliques invalide"),
    }
}

/// Borne d'une limite `ulimits` acceptee (`core` : 0 seulement, pour
/// couper les vidages memoire) ; `None` : limite refusee (`rtprio`,
/// `rttime` et `nice` donneraient la main sur l'ordonnanceur de l'hote,
/// les autres ne sont pas prises en charge).
fn ulimit_max(name: &str) -> Option<u64> {
    match name {
        "nofile" => Some(MAX_NOFILE),
        "nproc" => Some(MAX_NPROC),
        "memlock" => Some(MAX_MEMLOCK),
        "core" => Some(0),
        _ => None,
    }
}

/// Valeurs `(soft, hard)` d'une limite : entier, ou table `{soft, hard}`
/// avec `soft <= hard`. Jamais -1 (illimite).
fn ulimit_values(v: &Value) -> Option<(u64, u64)> {
    match v {
        Value::Object(o) => {
            if o.keys().any(|k| k != "soft" && k != "hard") {
                return None;
            }
            let soft = parse_count(o.get("soft")?)?;
            let hard = parse_count(o.get("hard")?)?;
            (soft <= hard).then_some((soft, hard))
        }
        other => parse_count(other).map(|n| (n, n)),
    }
}

/// Limite `ulimits` acceptee (nom et valeurs dans les bornes).
pub fn allowed_ulimit(name: &str, v: &Value) -> bool {
    ulimit_max(name)
        .zip(ulimit_values(v))
        .is_some_and(|(max, (_, hard))| hard <= max)
}

fn found(out: &mut Vec<Finding>, suffix: impl Into<String>, reason: impl Into<String>) {
    out.push((suffix.into(), reason.into()));
}

/// Limites `ulimits` : `nofile`, `nproc`, `memlock` bornees, `core` a 0 ;
/// les autres refusees.
pub fn ulimits(value: &Value) -> Vec<Finding> {
    let mut out = Vec::new();
    if value.is_null() {
        return out;
    }
    let Some(limits) = value.as_object() else {
        found(&mut out, "", TABLE);
        return out;
    };
    for (name, v) in limits {
        if allowed_ulimit(name, v) {
            continue;
        }
        let reason = match name.as_str() {
            "rtprio" | "rttime" | "nice" => {
                format!("priorite d'ordonnancement de l'hote : retirez la limite {name}")
            }
            "nofile" => format!(
                "valeur hors bornes : nofile jusqu'a {MAX_NOFILE} (soft au plus hard, jamais -1)"
            ),
            "nproc" => format!(
                "valeur hors bornes : nproc jusqu'a {MAX_NPROC} (soft au plus hard, jamais -1)"
            ),
            "memlock" => format!(
                "valeur hors bornes : memlock jusqu'a {MAX_MEMLOCK} octets (64 Mio, soft au plus hard, jamais -1)"
            ),
            "core" => "valeur refusee : core seulement a 0 (vidages memoire coupes)".to_string(),
            _ => {
                "limite non prise en charge : gardez nofile, nproc, memlock ou core a 0".to_string()
            }
        };
        found(&mut out, format!(".{name}"), reason);
    }
    out
}

/// Cles de `value` (table) dans `keys` ; sinon constats. Faux si ce n'est
/// pas une table.
fn only_keys(out: &mut Vec<Finding>, value: &Value, at: &str, keys: &[&str]) -> bool {
    let Some(t) = value.as_object() else {
        found(out, at, TABLE);
        return false;
    };
    for k in t.keys() {
        if !keys.contains(&k.as_str()) {
            found(out, format!("{at}.{k}"), UNSUPPORTED);
        }
    }
    true
}

/// Section `deploy` : ressources, repliques et politique de redemarrage.
pub fn deploy(value: &Value) -> Vec<Finding> {
    let mut out = Vec::new();
    if !only_keys(&mut out, value, "", DEPLOY_KEYS) {
        return out;
    }
    let Some(d) = value.as_object() else {
        return out;
    };
    if let Some(r) = d.get("resources")
        && only_keys(&mut out, r, ".resources", DEPLOY_RESOURCES_KEYS)
        && let Some(r) = r.as_object()
    {
        if let Some(l) = r.get("limits") {
            only_keys(&mut out, l, ".resources.limits", DEPLOY_LIMITS_KEYS);
        }
        if let Some(l) = r.get("reservations") {
            only_keys(
                &mut out,
                l,
                ".resources.reservations",
                DEPLOY_RESERVATIONS_KEYS,
            );
        }
    }
    if let Some(reason) = d.get("replicas").and_then(replicas) {
        found(&mut out, ".replicas", reason);
    }
    if let Some(p) = d.get("restart_policy") {
        only_keys(&mut out, p, ".restart_policy", DEPLOY_RESTART_KEYS);
    }
    out
}

/// Section `logging` : pilote local, options bornees.
pub fn logging(value: &Value) -> Vec<Finding> {
    let mut out = Vec::new();
    if value.is_null() {
        return out;
    }
    let Some(cfg) = value.as_object() else {
        found(&mut out, "", TABLE);
        return out;
    };
    for (key, v) in cfg {
        let at = format!(".{key}");
        match key.as_str() {
            "driver" => match v {
                Value::Null => {}
                Value::String(d) if LOG_DRIVERS.contains(&d.as_str()) => {}
                _ => found(
                    &mut out,
                    at,
                    "pilote de journaux refuse : utilisez json-file ou local (un pilote reseau enverrait les journaux hors du noeud)",
                ),
            },
            "options" => {
                if v.is_null() {
                    continue;
                }
                let Some(opts) = v.as_object() else {
                    found(&mut out, at, TABLE);
                    continue;
                };
                for (k, o) in opts {
                    let at = format!("{at}.{k}");
                    let ok = match k.as_str() {
                        "max-size" => parse_size(o).is_some_and(|b| b > 0 && b <= MAX_LOG_SIZE),
                        "max-file" => {
                            parse_count(o).is_some_and(|n| (1..=MAX_LOG_FILES).contains(&n))
                        }
                        "compress" => {
                            o.is_boolean() || matches!(o.as_str(), Some("true" | "false"))
                        }
                        _ => {
                            found(
                                &mut out,
                                at,
                                "option de journaux refusee : gardez max-size, max-file ou compress",
                            );
                            continue;
                        }
                    };
                    if !ok {
                        found(
                            &mut out,
                            at,
                            "valeur hors bornes : max-size jusqu'a 100m, max-file de 1 a 10, compress true ou false",
                        );
                    }
                }
            }
            _ => found(&mut out, at, UNSUPPORTED),
        }
    }
    out
}

/// Cles d'un montage long `volume` ou `tmpfs` : `type`, `source`
/// (`volume`), `target`, `read_only` et la sous-table `sub` limitee a
/// `allowed`.
fn long_keys(out: &mut Vec<Finding>, long: &Map<String, Value>, sub: &str, allowed: &[&str]) {
    for (key, v) in long {
        let k = key.as_str();
        if matches!(k, "type" | "target" | "read_only") || (k == "source" && sub == "volume") {
            continue;
        }
        if k != sub {
            found(out, format!(".{key}"), UNSUPPORTED);
            continue;
        }
        if v.is_null() {
            continue;
        }
        let Some(opts) = v.as_object() else {
            found(out, format!(".{key}"), TABLE);
            continue;
        };
        for o in opts.keys() {
            if !allowed.contains(&o.as_str()) {
                found(
                    out,
                    format!(".{key}.{o}"),
                    format!(
                        "option de montage refusee : gardez seulement {}",
                        allowed.join(", ")
                    ),
                );
            }
        }
    }
}

/// Sous-cles d'un montage long selon son `type` (`volume`, `tmpfs`,
/// `bind`) ; un autre type ne donne aucun constat ici (refuse a part).
pub fn long_mount_keys(long: &Map<String, Value>) -> Vec<Finding> {
    let mut out = Vec::new();
    match long.get("type").and_then(Value::as_str) {
        Some("volume") => long_keys(&mut out, long, "volume", VOLUME_MOUNT_OPTIONS),
        Some("tmpfs") => long_keys(&mut out, long, "tmpfs", TMPFS_MOUNT_OPTIONS),
        Some("bind") => {
            for (key, v) in long {
                match key.as_str() {
                    "type" | "source" | "target" | "read_only" => {}
                    "bind" => {
                        let Some(opts) = v.as_object() else {
                            found(&mut out, ".bind", TABLE);
                            continue;
                        };
                        for (k, o) in opts {
                            match k.as_str() {
                                "create_host_path" if o.is_boolean() => {}
                                _ => found(
                                    &mut out,
                                    format!(".bind.{k}"),
                                    "option de montage refusee (propagation, SELinux...) : retirez-la",
                                ),
                            }
                        }
                    }
                    _ => found(&mut out, format!(".{key}"), UNSUPPORTED),
                }
            }
        }
        _ => {}
    }
    out
}

/// Montage court du depot (`parts` = `source:cible[:options]` coupe sur
/// `:`) : forme invalide (plus de trois parties, cible relative).
pub fn short_mount_invalid(parts: &[&str]) -> bool {
    parts.len() > 3 || !parts.get(1).is_some_and(|t| t.starts_with('/'))
}

/// Echantillon de controle de derive : chaque construction refusee par
/// l'agent au-dela des listes de cles. L'agent et l'apercu le testent tous
/// deux contre [`DRIFT_REFUSED`].
#[doc(hidden)]
pub const DRIFT_SAMPLE: &str = r#"services:
  web:
    image: nginx:1
    container_name: null
    logging:
      driver: syslog
      options:
        max-file: "50"
        tag: x
    ulimits:
      rtprio: 1
      nofile: 1024
    deploy:
      mode: global
      replicas: 9
      resources:
        limits:
          devices: []
    volumes:
      - ./a:/a:ro:z
      - ./b:b:ro
      - type: bind
        source: ./c
        target: /c
        read_only: true
        bind:
          propagation: shared
      - type: volume
        source: data
        target: /d
        volume:
          subpath: x
    networks:
      default:
        ipv4_address: 10.0.0.2
        link_local: [x]
    build:
      context: .
      cache_from: []
      network: null
      pull: true
      args:
        BUILDKIT_SYNTAX: docker.io/autre/frontend
        HTTP_PROXY: http://example.com:3128
        OK: ${OK:-z}
  img:
    image: 3
volumes:
  data: {}
"#;

/// Emplacements (sans `services.`) que l'agent refuse dans
/// [`DRIFT_SAMPLE`].
#[doc(hidden)]
pub const DRIFT_REFUSED: &[&str] = &[
    "web.logging.driver",
    "web.logging.options.max-file",
    "web.logging.options.tag",
    "web.ulimits.rtprio",
    "web.deploy.mode",
    "web.deploy.replicas",
    "web.deploy.resources.limits.devices",
    "web.volumes[0]",
    "web.volumes[1]",
    "web.volumes[2].bind.propagation",
    "web.volumes[3].volume.subpath",
    "web.networks.default.link_local",
    "web.build.pull",
    "web.build.args.BUILDKIT_SYNTAX",
    "web.build.args.HTTP_PROXY",
    "img.image",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn findings_carry_suffixes() {
        let v: Value = serde_json::json!({"driver": "gelf", "options": {"max-size": "1g"}});
        let f = logging(&v);
        assert_eq!(f[0].0, ".driver");
        assert_eq!(f[1].0, ".options.max-size");
        assert_eq!(ulimits(&serde_json::json!(3))[0].1, "table attendue");
        assert!(deploy(&serde_json::json!({"replicas": "2"})).is_empty());
        assert_eq!(
            replicas(&serde_json::json!(5)),
            Some("trop de repliques : 4 au plus par service")
        );
        assert!(short_mount_invalid(&["./a", "/a", "ro", "z"]));
        assert!(short_mount_invalid(&["./a", "a"]));
        assert!(!short_mount_invalid(&["./a", "/a", "ro"]));
    }
}
