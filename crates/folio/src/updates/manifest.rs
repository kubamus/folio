//! The signed update manifest: signature check, strict parsing, and the rules
//! that decide whether an offered update may be downloaded at all.
//!
//! The format and the order of the checks are specified in
//! `packaging/updates/README.md`; `packaging/updates/folio_update.py verify`
//! is the reference behaviour. Nothing in the manifest is looked at before its
//! signature has been verified.

use std::{collections::HashSet, fmt, str::FromStr};

use base64::{Engine, engine::general_purpose::STANDARD};
use ring::signature::{self, UnparsedPublicKey};
use serde::{
    Deserialize,
    de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor},
};
use time::{OffsetDateTime, PrimitiveDateTime, format_description};
use url::Url;

use super::UpdateError;

/// Prepended to the manifest bytes before signing, so a signature made for
/// anything else can never be accepted as a manifest.
const SIGNATURE_CONTEXT: &[u8] = b"folio-update-manifest-v1\n";
const SUPPORTED_SCHEMA: u64 = 1;
const KNOWN_PLATFORMS: [&str; 2] = ["windows-x86_64", "macos-universal"];
const CLOCK_SKEW: time::Duration = time::Duration::minutes(5);
const TIMESTAMP_FORMAT: &str = "[year]-[month]-[day]T[hour]:[minute]:[second]Z";
/// A signed manifest still must not be able to make Folio fill the disk.
const MAX_ARTIFACT_BYTES: u64 = 1024 * 1024 * 1024;

/// `MAJOR.MINOR.PATCH`, compared numerically.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Version {
    major: u64,
    minor: u64,
    patch: u64,
}

impl FromStr for Version {
    type Err = UpdateError;

    fn from_str(text: &str) -> Result<Self, UpdateError> {
        let parts: Vec<&str> = text.split('.').collect();
        let [major, minor, patch] = parts.as_slice() else {
            return Err(untrusted(format!("version {text:?} must look like 1.2.3")));
        };
        let number = |part: &str| {
            let is_canonical = !part.is_empty()
                && part.bytes().all(|byte| byte.is_ascii_digit())
                && (part == "0" || !part.starts_with('0'));
            if is_canonical {
                part.parse::<u64>().ok()
            } else {
                None
            }
        };
        match (number(major), number(minor), number(patch)) {
            (Some(major), Some(minor), Some(patch)) => Ok(Self {
                major,
                minor,
                patch,
            }),
            _ => Err(untrusted(format!("version {text:?} must look like 1.2.3"))),
        }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// The raw 32-byte Ed25519 key compiled into Folio.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct UpdatePublicKey([u8; 32]);

impl UpdatePublicKey {
    pub(super) fn from_base64(text: &str) -> Option<Self> {
        let bytes = STANDARD.decode(text.trim()).ok()?;
        Some(Self(bytes.try_into().ok()?))
    }
}

/// One downloadable file of a release, as the signed manifest describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Artifact {
    pub url: Url,
    /// Lowercase hexadecimal SHA-256.
    pub sha256: String,
    pub size: u64,
}

/// A genuine, fresh, newer release for this machine.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Offer {
    pub version: Version,
    pub artifact: Artifact,
}

/// What the client knows about itself; the manifest is judged against it.
pub(super) struct OfferContext<'a> {
    pub channel: &'a str,
    pub platform: &'a str,
    pub running_version: Version,
    /// The newest version this machine has already staged. An older manifest
    /// is a replay and must not downgrade Folio.
    pub newest_staged_version: Version,
    pub now: OffsetDateTime,
}

/// Verifies `manifest_bytes` and decides whether it offers an update.
///
/// `Ok(None)` means the manifest is genuine but offers nothing newer.
pub(super) fn verify_offer(
    key: &UpdatePublicKey,
    manifest_bytes: &[u8],
    signature_text: &str,
    context: &OfferContext,
) -> Result<Option<Offer>, UpdateError> {
    verify_signature(key, manifest_bytes, signature_text)?;
    let manifest = parse_manifest(manifest_bytes)?;

    if manifest.channel != context.channel {
        return Err(untrusted(format!(
            "the manifest is for channel {:?}, not {:?}",
            manifest.channel, context.channel
        )));
    }
    if context.now >= manifest.expires {
        return Err(untrusted(
            "the manifest has expired; refusing a possibly stale update",
        ));
    }
    if manifest.published > context.now + CLOCK_SKEW {
        return Err(untrusted(
            "the manifest claims to be published in the future; check the system clock",
        ));
    }
    let Some(artifact) = manifest
        .artifacts
        .into_iter()
        .find(|(platform, _)| platform == context.platform)
        .map(|(_, artifact)| artifact)
    else {
        return Err(untrusted(format!(
            "the manifest has no artifact for {}",
            context.platform
        )));
    };

    if manifest.version <= context.running_version {
        return Ok(None);
    }
    // Equal is allowed: that is the same release again (a retry, or a fresh
    // manifest for it), which cannot downgrade anything.
    if manifest.version < context.newest_staged_version {
        return Err(untrusted(format!(
            "version {} is older than {}, which was already accepted",
            manifest.version, context.newest_staged_version
        )));
    }
    Ok(Some(Offer {
        version: manifest.version,
        artifact,
    }))
}

fn verify_signature(
    key: &UpdatePublicKey,
    manifest_bytes: &[u8],
    signature_text: &str,
) -> Result<(), UpdateError> {
    let signature_bytes = STANDARD
        .decode(signature_text.trim())
        .map_err(|_| untrusted("the signature is not valid base64"))?;
    if signature_bytes.len() != 64 {
        return Err(untrusted("the signature must be exactly 64 bytes"));
    }
    let mut signed_message = Vec::with_capacity(SIGNATURE_CONTEXT.len() + manifest_bytes.len());
    signed_message.extend_from_slice(SIGNATURE_CONTEXT);
    signed_message.extend_from_slice(manifest_bytes);
    UnparsedPublicKey::new(&signature::ED25519, key.0)
        .verify(&signed_message, &signature_bytes)
        .map_err(|_| untrusted("the manifest signature is not valid for Folio's update key"))
}

#[derive(Deserialize)]
struct RawManifest {
    schema: u64,
    channel: String,
    version: String,
    published: String,
    expires: String,
    artifacts: Vec<RawArtifact>,
}

#[derive(Deserialize)]
struct RawArtifact {
    platform: String,
    url: String,
    sha256: String,
    size: u64,
}

struct Manifest {
    channel: String,
    version: Version,
    published: OffsetDateTime,
    expires: OffsetDateTime,
    artifacts: Vec<(String, Artifact)>,
}

/// Parses and validates manifest bytes. Call only after the signature has
/// been verified.
fn parse_manifest(manifest_bytes: &[u8]) -> Result<Manifest, UpdateError> {
    reject_duplicate_keys(manifest_bytes)?;
    let raw: RawManifest = serde_json::from_slice(manifest_bytes)
        .map_err(|error| untrusted(format!("the manifest is not valid: {error}")))?;

    if raw.schema != SUPPORTED_SCHEMA {
        return Err(untrusted(format!(
            "unsupported manifest schema {}",
            raw.schema
        )));
    }
    if !is_valid_channel(&raw.channel) {
        return Err(untrusted(
            "channel must be a short lowercase name such as \"stable\"",
        ));
    }
    if raw.artifacts.is_empty() {
        return Err(untrusted("the manifest lists no artifacts"));
    }
    let mut artifacts: Vec<(String, Artifact)> = Vec::new();
    for raw_artifact in raw.artifacts {
        if artifacts
            .iter()
            .any(|(platform, _)| *platform == raw_artifact.platform)
        {
            return Err(untrusted(format!(
                "platform {:?} appears twice",
                raw_artifact.platform
            )));
        }
        let platform = raw_artifact.platform.clone();
        artifacts.push((platform, validate_artifact(raw_artifact)?));
    }

    let published = parse_timestamp(&raw.published, "published")?;
    let expires = parse_timestamp(&raw.expires, "expires")?;
    if expires <= published {
        return Err(untrusted("expires must be later than published"));
    }
    Ok(Manifest {
        channel: raw.channel,
        version: raw.version.parse()?,
        published,
        expires,
        artifacts,
    })
}

fn validate_artifact(raw: RawArtifact) -> Result<Artifact, UpdateError> {
    if !KNOWN_PLATFORMS.contains(&raw.platform.as_str()) {
        return Err(untrusted(format!("unknown platform {:?}", raw.platform)));
    }
    let url = Url::parse(&raw.url)
        .ok()
        .filter(|url| {
            raw.url.starts_with("https://") && url.host_str().is_some() && url.username().is_empty()
        })
        .ok_or_else(|| {
            untrusted(format!(
                "the URL for {} must be a plain https:// URL",
                raw.platform
            ))
        })?;
    let is_lowercase_sha256 = raw.sha256.len() == 64
        && raw
            .sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
    if !is_lowercase_sha256 {
        return Err(untrusted(format!(
            "the sha256 for {} must be 64 lowercase hexadecimal characters",
            raw.platform
        )));
    }
    if raw.size == 0 || raw.size > MAX_ARTIFACT_BYTES {
        return Err(untrusted(format!(
            "the size for {} must be between 1 and {MAX_ARTIFACT_BYTES} bytes",
            raw.platform
        )));
    }
    Ok(Artifact {
        url,
        sha256: raw.sha256,
        size: raw.size,
    })
}

/// `[a-z][a-z0-9-]{0,31}`
pub(super) fn is_valid_channel(channel: &str) -> bool {
    let mut characters = channel.bytes();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_lowercase())
        && channel.len() <= 32
        && characters.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Exactly `YYYY-MM-DDTHH:MM:SSZ`, UTC.
fn parse_timestamp(text: &str, field: &str) -> Result<OffsetDateTime, UpdateError> {
    let invalid = || {
        untrusted(format!(
            "{field} must be a UTC timestamp like 2027-01-31T12:00:00Z"
        ))
    };
    if text.len() != 20 {
        return Err(invalid());
    }
    let format =
        format_description::parse_borrowed::<2>(TIMESTAMP_FORMAT).map_err(|_| invalid())?;
    PrimitiveDateTime::parse(text, &format)
        .map(PrimitiveDateTime::assume_utc)
        .map_err(|_| invalid())
}

/// serde ignores repeated keys in objects it skips and keeps the last value
/// elsewhere. Two readers disagreeing about which duplicate wins is a classic
/// way to smuggle a value past a reviewer, so any repeated key is an error.
fn reject_duplicate_keys(manifest_bytes: &[u8]) -> Result<(), UpdateError> {
    let mut deserializer = serde_json::Deserializer::from_slice(manifest_bytes);
    NoDuplicateKeys
        .deserialize(&mut deserializer)
        .and_then(|()| deserializer.end())
        .map_err(|error| untrusted(format!("the manifest is not valid JSON: {error}")))
}

struct NoDuplicateKeys;

impl<'de> DeserializeSeed<'de> for NoDuplicateKeys {
    type Value = ();

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for NoDuplicateKeys {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("JSON")
    }

    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }

    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> Result<(), A::Error> {
        while sequence.next_element_seed(NoDuplicateKeys)?.is_some() {}
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let mut seen = HashSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !seen.insert(key.clone()) {
                return Err(de::Error::custom(format!("repeated key {key:?}")));
            }
            map.next_value_seed(NoDuplicateKeys)?;
        }
        Ok(())
    }
}

fn untrusted(message: impl Into<String>) -> UpdateError {
    UpdateError::Untrusted(message.into())
}

#[cfg(test)]
mod tests;
