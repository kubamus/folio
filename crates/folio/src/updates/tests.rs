use std::{
    cell::RefCell,
    fs,
    io::{Cursor, Read},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use ring::{rand::SystemRandom, signature::Ed25519KeyPair};

use super::*;

const VECTOR_MANIFEST: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../packaging/updates/test-vectors/manifest.json"
));
const VECTOR_SIGNATURE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../packaging/updates/test-vectors/manifest.json.sig"
));
const VECTOR_PUBLIC_KEY: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../packaging/updates/test-vectors/public-key.b64"
));
const VECTOR_ARTIFACT: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../packaging/updates/test-vectors/artifact.bin"
));

const ENDPOINT: &str = "https://updates.folio-files.app/v1";
const PUBLISHER: &str = "Folio Ltd";

fn valid_key() -> String {
    // Any 32 bytes are a well-formed key as far as configuration goes.
    STANDARD.encode([7u8; 32])
}

fn build_config(
    endpoint: Option<&str>,
    key: Option<&str>,
    publisher: Option<&str>,
    channel: Option<&str>,
) -> Result<UpdateConfig, &'static str> {
    UpdateConfig::new(
        endpoint,
        key,
        publisher,
        channel,
        Some(("windows-x86_64", "exe")),
    )
}

#[test]
fn a_complete_configuration_is_accepted() {
    let key = valid_key();
    let config = build_config(Some(ENDPOINT), Some(&key), Some(PUBLISHER), None).unwrap();
    assert_eq!(config.channel, "stable");
    assert_eq!(config.platform, "windows-x86_64");
}

#[test]
fn every_missing_or_unusable_setting_disables_updates() {
    let key = valid_key();
    let short_key = STANDARD.encode([7u8; 31]);
    let cases: [(&str, Result<UpdateConfig, &str>); 17] = [
        (
            "no endpoint",
            build_config(None, Some(&key), Some(PUBLISHER), None),
        ),
        (
            "no key",
            build_config(Some(ENDPOINT), None, Some(PUBLISHER), None),
        ),
        (
            "no publisher",
            build_config(Some(ENDPOINT), Some(&key), None, None),
        ),
        (
            "blank publisher",
            build_config(Some(ENDPOINT), Some(&key), Some("  "), None),
        ),
        (
            "empty endpoint",
            build_config(Some(""), Some(&key), Some(PUBLISHER), None),
        ),
        (
            "http endpoint",
            build_config(
                Some("http://updates.folio-files.app"),
                Some(&key),
                Some(PUBLISHER),
                None,
            ),
        ),
        (
            "placeholder .invalid",
            build_config(
                Some("https://updates.example.invalid"),
                Some(&key),
                Some(PUBLISHER),
                None,
            ),
        ),
        (
            "example.com",
            build_config(
                Some("https://downloads.example.com"),
                Some(&key),
                Some(PUBLISHER),
                None,
            ),
        ),
        (
            "localhost",
            build_config(
                Some("https://localhost:8443"),
                Some(&key),
                Some(PUBLISHER),
                None,
            ),
        ),
        (
            "IP address",
            build_config(
                Some("https://203.0.113.5"),
                Some(&key),
                Some(PUBLISHER),
                None,
            ),
        ),
        (
            "credentials",
            build_config(
                Some("https://user:pw@updates.folio-files.app"),
                Some(&key),
                Some(PUBLISHER),
                None,
            ),
        ),
        (
            "query",
            build_config(
                Some("https://updates.folio-files.app/?a=b"),
                Some(&key),
                Some(PUBLISHER),
                None,
            ),
        ),
        (
            "bad key text",
            build_config(Some(ENDPOINT), Some("not a key"), Some(PUBLISHER), None),
        ),
        (
            "short key",
            build_config(Some(ENDPOINT), Some(&short_key), Some(PUBLISHER), None),
        ),
        (
            "bad channel",
            build_config(Some(ENDPOINT), Some(&key), Some(PUBLISHER), Some("Beta!")),
        ),
        (
            "unsupported platform",
            UpdateConfig::new(Some(ENDPOINT), Some(&key), Some(PUBLISHER), None, None),
        ),
        ("everything missing", build_config(None, None, None, None)),
    ];
    for (name, result) in cases {
        assert!(result.is_err(), "{name} was accepted");
    }
}

#[test]
fn this_build_has_no_update_configuration() {
    // Real builds set these variables; developer builds and tests never do,
    // so the updater cannot run by accident.
    assert!(UpdateConfig::from_build_environment().is_err());
}

#[test]
fn request_urls_carry_only_channel_platform_and_version() {
    let key = valid_key();
    let config = build_config(
        Some("https://updates.folio-files.app/v1/"),
        Some(&key),
        Some(PUBLISHER),
        Some("beta"),
    )
    .unwrap();
    let url = config.url_for("1.2.3".parse().unwrap(), "manifest.json");
    assert_eq!(
        url.as_str(),
        "https://updates.folio-files.app/v1/beta/windows-x86_64/1.2.3/manifest.json"
    );
}

/// A server whose answers the test controls and whose requests it records.
struct FakeSource {
    manifest: Vec<u8>,
    signature: String,
    artifact: Vec<u8>,
    requested: RefCell<Vec<String>>,
}

impl UpdateSource for FakeSource {
    fn fetch_small(&self, url: &Url, _limit: u64) -> Result<Vec<u8>, UpdateError> {
        self.requested.borrow_mut().push(url.to_string());
        if url.path().ends_with(".sig") {
            Ok(self.signature.clone().into_bytes())
        } else {
            Ok(self.manifest.clone())
        }
    }

    fn open_artifact(&self, url: &Url) -> Result<Box<dyn Read>, UpdateError> {
        self.requested.borrow_mut().push(url.to_string());
        Ok(Box::new(Cursor::new(self.artifact.clone())))
    }
}

fn vector_source() -> FakeSource {
    FakeSource {
        manifest: VECTOR_MANIFEST.to_vec(),
        signature: VECTOR_SIGNATURE.to_owned(),
        artifact: VECTOR_ARTIFACT.to_vec(),
        requested: RefCell::default(),
    }
}

fn vector_config() -> UpdateConfig {
    build_config(
        Some(ENDPOINT),
        Some(VECTOR_PUBLIC_KEY),
        Some(PUBLISHER),
        None,
    )
    .unwrap()
}

fn vector_check(
    directory: &UpdateDirectory,
    source: &FakeSource,
) -> Result<Option<StagedUpdate>, UpdateError> {
    check_for_update(
        &vector_config(),
        "1.9.9".parse().unwrap(),
        directory,
        source,
        OffsetDateTime::parse(
            "2027-02-01T00:00:00Z",
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap(),
    )
}

fn new_directory() -> (tempfile::TempDir, UpdateDirectory) {
    let root = tempfile::tempdir().unwrap();
    let directory = UpdateDirectory::open(root.path().join("updates")).unwrap();
    (root, directory)
}

#[test]
fn the_conformance_vector_is_downloaded_verified_and_staged() {
    let (_root, directory) = new_directory();
    let source = vector_source();
    let staged = vector_check(&directory, &source).unwrap().unwrap();

    assert_eq!(staged.version(), "2.0.0");
    assert_eq!(fs::read(&staged.path).unwrap(), VECTOR_ARTIFACT);
    assert_eq!(directory.newest_staged_version().to_string(), "2.0.0");
    assert_eq!(
        *source.requested.borrow(),
        [
            "https://updates.folio-files.app/v1/stable/windows-x86_64/1.9.9/manifest.json",
            "https://updates.folio-files.app/v1/stable/windows-x86_64/1.9.9/manifest.json.sig",
            "https://updates.example.invalid/Folio-2.0.0-windows-x86_64.zip",
        ]
    );
    // The file name comes from the version, never from the URL.
    assert_eq!(
        staged.path.file_name().unwrap(),
        "Folio-2.0.0-windows-x86_64.exe"
    );
}

#[test]
fn a_tampered_manifest_downloads_nothing() {
    let (_root, directory) = new_directory();
    let mut source = vector_source();
    source.manifest = String::from_utf8(source.manifest)
        .unwrap()
        .replace("2.0.0", "9.0.0")
        .into_bytes();
    assert!(matches!(
        vector_check(&directory, &source),
        Err(UpdateError::Untrusted(_))
    ));
    // Only the two small files were requested: the artifact URL in an
    // unverified manifest is never followed.
    assert_eq!(source.requested.borrow().len(), 2);
    assert_eq!(directory.newest_staged_version(), Version::default());
}

#[test]
fn a_tampered_artifact_is_never_staged_or_remembered() {
    let (root, directory) = new_directory();
    let mut source = vector_source();
    source.artifact[0] ^= 1;
    assert!(matches!(
        vector_check(&directory, &source),
        Err(UpdateError::Untrusted(_))
    ));
    assert_eq!(directory.newest_staged_version(), Version::default());
    assert!(
        fs::read_dir(root.path().join("updates"))
            .unwrap()
            .next()
            .is_none()
    );
}

#[test]
fn a_staged_file_is_reused_when_it_still_verifies_and_replaced_when_it_does_not() {
    let (_root, directory) = new_directory();
    let source = vector_source();
    let staged = vector_check(&directory, &source).unwrap().unwrap();
    assert_eq!(source.requested.borrow().len(), 3);

    // Same release again: the verified file is reused, so no second download.
    let again = vector_check(&directory, &source).unwrap().unwrap();
    assert_eq!(again.path, staged.path);
    assert_eq!(source.requested.borrow().len(), 5);

    // Someone modified the staged file: it is downloaded afresh.
    fs::write(&staged.path, b"not the installer").unwrap();
    vector_check(&directory, &source).unwrap();
    assert_eq!(source.requested.borrow().len(), 8);
    assert_eq!(fs::read(&staged.path).unwrap(), VECTOR_ARTIFACT);
}

#[test]
fn nothing_is_staged_when_already_up_to_date() {
    let (_root, directory) = new_directory();
    let source = vector_source();
    let outcome = check_for_update(
        &vector_config(),
        "2.0.0".parse().unwrap(),
        &directory,
        &source,
        OffsetDateTime::parse(
            "2027-02-01T00:00:00Z",
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap(),
    );
    assert!(outcome.unwrap().is_none());
    assert_eq!(source.requested.borrow().len(), 2);
}

#[test]
fn an_older_replayed_release_is_refused_after_a_newer_one_was_staged() {
    let (_root, directory) = new_directory();
    directory
        .record_staged_version("2.5.0".parse().unwrap())
        .unwrap();
    assert!(matches!(
        vector_check(&directory, &vector_source()),
        Err(UpdateError::Untrusted(_))
    ));
}

#[test]
fn a_manifest_signed_with_a_different_key_is_refused_end_to_end() {
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
    let attacker = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let mut message = b"folio-update-manifest-v1\n".to_vec();
    message.extend_from_slice(VECTOR_MANIFEST);

    let (_root, directory) = new_directory();
    let mut source = vector_source();
    source.signature = STANDARD.encode(attacker.sign(&message).as_ref());
    assert!(vector_check(&directory, &source).is_err());
    assert_eq!(source.requested.borrow().len(), 2);
}

#[test]
fn installing_without_a_staged_update_does_nothing() {
    // The shared state is empty in tests: nothing was ever staged.
    assert!(matches!(
        install_staged_update(),
        Err(UpdateError::Installer(_))
    ));
}

#[test]
fn start_is_inert_without_configuration() {
    start();
    assert!(staged_update().is_none());
    assert!(last_error().is_none());
}
