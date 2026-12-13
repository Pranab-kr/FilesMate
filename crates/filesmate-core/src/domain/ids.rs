use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum InvalidUuidV7Error {
    #[error("invalid UUID syntax for {kind}: {detail}")]
    InvalidSyntax { kind: &'static str, detail: String },

    #[error("expected UUIDv7 for {kind}, got version {version} ({uuid})")]
    NotVersion7 {
        kind: &'static str,
        version: usize,
        uuid: Uuid,
    },
    #[error("expected RFC 4122/9562 variant for UUIDv7 {kind}, got {variant} ({uuid})")]
    InvalidVariant {
        kind: &'static str,
        variant: String,
        uuid: Uuid,
    },
}

fn validate_uuidv7(kind: &'static str, uuid: Uuid) -> Result<Uuid, InvalidUuidV7Error> {
    let version = uuid.get_version_num();
    if version != 7 {
        return Err(InvalidUuidV7Error::NotVersion7 {
            kind,
            version,
            uuid,
        });
    }
    let variant = uuid.get_variant();
    if variant != uuid::Variant::RFC4122 {
        return Err(InvalidUuidV7Error::InvalidVariant {
            kind,
            variant: format!("{variant:?}"),
            uuid,
        });
    }
    Ok(uuid)
}

macro_rules! define_uuidv7_id {
    ($name:ident, $doc:expr) => {
        #[doc = $doc]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
        #[serde(transparent)]
        pub struct $name(Uuid);

        impl $name {
            /// Generate a new time-sortable UUIDv7 identifier.
            pub fn new() -> Self {
                Self(Uuid::now_v7())
            }

            /// Construct an identifier from an existing UUID, rejecting any non-v7 UUID
            /// (including nil and UUIDv4 values).
            pub fn from_uuid(uuid: Uuid) -> Result<Self, InvalidUuidV7Error> {
                validate_uuidv7(stringify!($name), uuid).map(Self)
            }

            pub fn as_uuid(&self) -> Uuid {
                self.0
            }

            pub fn as_hyphenated_string(&self) -> String {
                self.0.hyphenated().to_string()
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.0.hyphenated())
            }
        }

        impl FromStr for $name {
            type Err = InvalidUuidV7Error;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                let uuid = Uuid::parse_str(s).map_err(|err| InvalidUuidV7Error::InvalidSyntax {
                    kind: stringify!($name),
                    detail: err.to_string(),
                })?;
                Self::from_uuid(uuid)
            }
        }

        impl TryFrom<Uuid> for $name {
            type Error = InvalidUuidV7Error;

            fn try_from(value: Uuid) -> Result<Self, Self::Error> {
                Self::from_uuid(value)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                let uuid = Uuid::deserialize(deserializer)?;
                Self::from_uuid(uuid).map_err(serde::de::Error::custom)
            }
        }

        impl AsRef<Uuid> for $name {
            fn as_ref(&self) -> &Uuid {
                &self.0
            }
        }
    };
}

define_uuidv7_id!(
    FileId,
    "Time-sortable UUIDv7 identifier for a tracked file item."
);
define_uuidv7_id!(
    BatchId,
    "Time-sortable UUIDv7 identifier for an organization batch."
);
define_uuidv7_id!(
    OperationId,
    "Time-sortable UUIDv7 identifier for a physical journal operation."
);
define_uuidv7_id!(
    EntryId,
    "Time-sortable UUIDv7 identifier for an evaluated batch entry."
);
