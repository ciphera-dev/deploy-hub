//! Manifeste `cphb1` : premiere ligne JSON du clair compresse d'un objet.
//! Feature `backups-manifest` (agent et plan de controle) : elle tire
//! `serde_json`, que le protocole (et son fuzz) n'embarque pas.

use std::collections::HashSet;
use std::fmt;

use serde::{Deserialize, Serialize};

use super::{FORMAT, MAX_MANIFEST_LEN, MAX_MANIFEST_VOLUMES};
use crate::databases::Engine;
use crate::text;

/// Manifeste d'un objet, premiere ligne du clair compresse. Aucun secret.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub format: String,
    pub source: ManifestSource,
    /// Nom de la base ou de l'environnement sauvegarde (affichage).
    pub source_name: String,
    /// Secondes depuis l'epoque Unix.
    pub created_at: i64,
    pub ciphera_version: String,
}

/// Contenu d'un objet : dump logique d'une base, ou archive de volumes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ManifestSource {
    Database { engine: Engine, version: String },
    Volumes { names: Vec<String> },
}

/// Manifeste refuse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManifestError {
    /// Plus de [`MAX_MANIFEST_LEN`] octets.
    TooLong,
    /// JSON illisible, champ manquant ou inconnu.
    Syntax,
    /// `format` different de [`FORMAT`].
    Format,
    /// Valeur hors des regles (nom, version, volumes).
    Invalid,
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ManifestError::TooLong => "manifeste trop long",
            ManifestError::Syntax => "manifeste illisible",
            ManifestError::Format => "format de sauvegarde inconnu",
            ManifestError::Invalid => "manifeste invalide",
        })
    }
}

impl std::error::Error for ManifestError {}

impl Manifest {
    /// JSON suivi de `\n`, de [`MAX_MANIFEST_LEN`] octets au plus. Refuse un
    /// manifeste que [`Manifest::parse_line`] refuserait.
    pub fn to_line(&self) -> Result<Vec<u8>, ManifestError> {
        self.check()?;
        let mut line = serde_json::to_vec(self).map_err(|_| ManifestError::Syntax)?;
        line.push(b'\n');
        if line.len() > MAX_MANIFEST_LEN {
            return Err(ManifestError::TooLong);
        }
        Ok(line)
    }

    /// Lit une ligne de manifeste, avec ou sans son `\n` final.
    pub fn parse_line(line: &[u8]) -> Result<Manifest, ManifestError> {
        if line.len() > MAX_MANIFEST_LEN {
            return Err(ManifestError::TooLong);
        }
        let json = line.strip_suffix(b"\n").unwrap_or(line);
        // Une seule ligne : le saut de ligne ne vient qu'a la fin.
        if json.contains(&b'\n') {
            return Err(ManifestError::Syntax);
        }
        let manifest: Manifest = serde_json::from_slice(json).map_err(|_| ManifestError::Syntax)?;
        manifest.check()?;
        Ok(manifest)
    }

    fn check(&self) -> Result<(), ManifestError> {
        if self.format != FORMAT {
            return Err(ManifestError::Format);
        }
        let valid = valid_source_name(&self.source_name)
            && self.created_at >= 0
            && valid_ciphera_version(&self.ciphera_version)
            && match &self.source {
                ManifestSource::Database { version, .. } => valid_engine_version(version),
                ManifestSource::Volumes { names } => {
                    !names.is_empty()
                        && names.len() <= MAX_MANIFEST_VOLUMES
                        && names.iter().all(|n| valid_volume_name(n))
                        && names.iter().collect::<HashSet<_>>().len() == names.len()
                }
            };
        if valid {
            Ok(())
        } else {
            Err(ManifestError::Invalid)
        }
    }
}

/// Nom affiche de la source : 1 a 128 octets, sans caractere de controle ni
/// invisible.
fn valid_source_name(name: &str) -> bool {
    (1..=128).contains(&name.len()) && !name.chars().any(|c| c.is_control() || text::invisible(c))
}

/// Version d'un moteur : `^\d+(\.\d+)*$`, 16 octets au plus.
fn valid_engine_version(version: &str) -> bool {
    version.len() <= 16
        && version
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

/// Version de Ciphera : 1 a 32 octets `[0-9A-Za-z.+-]`.
fn valid_ciphera_version(version: &str) -> bool {
    (1..=32).contains(&version.len())
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-'))
}

/// Nom de volume Docker : `[A-Za-z0-9][A-Za-z0-9_.-]*`, 255 octets au plus.
fn valid_volume_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=255).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> Manifest {
        Manifest {
            format: FORMAT.to_owned(),
            source: ManifestSource::Database {
                engine: Engine::Postgresql,
                version: "17".to_owned(),
            },
            source_name: "prod-main".to_owned(),
            created_at: 1_798_761_600,
            ciphera_version: "0.2.0".to_owned(),
        }
    }

    #[test]
    fn manifest_round_trip_and_bound() {
        let m = manifest();
        let line = m.to_line().unwrap();
        assert_eq!(line.last(), Some(&b'\n'));
        assert_eq!(line.iter().filter(|b| **b == b'\n').count(), 1);
        assert_eq!(Manifest::parse_line(&line).unwrap(), m);
        assert_eq!(Manifest::parse_line(&line[..line.len() - 1]).unwrap(), m);

        let volumes = Manifest {
            source: ManifestSource::Volumes {
                names: vec!["web_data".to_owned(), "cache.v2".to_owned()],
            },
            source_name: "production".to_owned(),
            ..manifest()
        };
        let line = volumes.to_line().unwrap();
        assert_eq!(Manifest::parse_line(&line).unwrap(), volumes);

        // Borne : 4096 octets admis, 4097 refuses (avant toute lecture JSON).
        let mut at_bound = line.clone();
        at_bound.pop();
        let pad = MAX_MANIFEST_LEN - at_bound.len();
        let mut padded = at_bound[..at_bound.len() - 1].to_vec();
        padded.extend(std::iter::repeat_n(b' ', pad - 1));
        padded.extend_from_slice(b"}\n");
        assert_eq!(padded.len(), MAX_MANIFEST_LEN);
        assert_eq!(Manifest::parse_line(&padded).unwrap(), volumes);
        let mut over = padded.clone();
        over.insert(over.len() - 2, b' ');
        assert_eq!(over.len(), MAX_MANIFEST_LEN + 1);
        assert_eq!(Manifest::parse_line(&over), Err(ManifestError::TooLong));
        assert_eq!(
            Manifest::parse_line(&vec![b' '; MAX_MANIFEST_LEN + 1]),
            Err(ManifestError::TooLong)
        );

        // Un manifeste trop long n'est jamais ecrit.
        let huge = Manifest {
            source: ManifestSource::Volumes {
                names: (0..MAX_MANIFEST_VOLUMES)
                    .map(|i| format!("{i}{}", "v".repeat(100)))
                    .collect(),
            },
            ..manifest()
        };
        assert_eq!(huge.to_line(), Err(ManifestError::TooLong));

        // Format inconnu.
        let other = Manifest {
            format: "cphb2".to_owned(),
            ..manifest()
        };
        let json = serde_json::to_vec(&other).unwrap();
        assert_eq!(Manifest::parse_line(&json), Err(ManifestError::Format));
        assert_eq!(other.to_line(), Err(ManifestError::Format));

        // Champ inconnu, a la racine ou dans la source.
        let mut value = serde_json::to_value(manifest()).unwrap();
        value["extra"] = serde_json::json!(1);
        let json = serde_json::to_vec(&value).unwrap();
        assert_eq!(Manifest::parse_line(&json), Err(ManifestError::Syntax));
        let mut value = serde_json::to_value(manifest()).unwrap();
        value["source"]["extra"] = serde_json::json!("x");
        let json = serde_json::to_vec(&value).unwrap();
        assert_eq!(Manifest::parse_line(&json), Err(ManifestError::Syntax));

        // Deux lignes, JSON casse, vide.
        let mut two = manifest().to_line().unwrap();
        two.extend_from_slice(b"{}\n");
        assert_eq!(Manifest::parse_line(&two), Err(ManifestError::Syntax));
        assert_eq!(Manifest::parse_line(b"{"), Err(ManifestError::Syntax));
        assert_eq!(Manifest::parse_line(b""), Err(ManifestError::Syntax));

        // Valeurs hors regles.
        for bad in [
            Manifest {
                source_name: String::new(),
                ..manifest()
            },
            Manifest {
                source_name: "a\nb".to_owned(),
                ..manifest()
            },
            Manifest {
                source_name: "app\u{202E}x".to_owned(),
                ..manifest()
            },
            Manifest {
                source: ManifestSource::Database {
                    engine: Engine::Postgresql,
                    version: "17; DROP".to_owned(),
                },
                ..manifest()
            },
            Manifest {
                source: ManifestSource::Volumes { names: Vec::new() },
                ..manifest()
            },
            Manifest {
                source: ManifestSource::Volumes {
                    names: vec!["../etc".to_owned()],
                },
                ..manifest()
            },
            Manifest {
                source: ManifestSource::Volumes {
                    names: vec!["web_data".to_owned(), "web_data".to_owned()],
                },
                ..manifest()
            },
            Manifest {
                source: ManifestSource::Database {
                    engine: Engine::Postgresql,
                    version: "17.".to_owned(),
                },
                ..manifest()
            },
            Manifest {
                source: ManifestSource::Database {
                    engine: Engine::Postgresql,
                    version: ".17".to_owned(),
                },
                ..manifest()
            },
            Manifest {
                source: ManifestSource::Database {
                    engine: Engine::Mariadb,
                    version: "10..11".to_owned(),
                },
                ..manifest()
            },
            Manifest {
                source: ManifestSource::Database {
                    engine: Engine::Postgresql,
                    version: String::new(),
                },
                ..manifest()
            },
            Manifest {
                created_at: -1,
                ..manifest()
            },
            Manifest {
                ciphera_version: String::new(),
                ..manifest()
            },
        ] {
            assert_eq!(bad.to_line(), Err(ManifestError::Invalid), "{bad:?}");
            let json = serde_json::to_vec(&bad).unwrap();
            assert_eq!(
                Manifest::parse_line(&json),
                Err(ManifestError::Invalid),
                "{bad:?}"
            );
        }
    }
}
