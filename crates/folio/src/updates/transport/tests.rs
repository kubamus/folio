use super::*;

#[test]
fn plain_http_is_refused_before_any_connection_is_made() {
    let source = HttpsSource::new();
    let url: Url = "http://updates.folio-files.app/manifest.json"
        .parse()
        .unwrap();
    let error = source.fetch_small(&url, 1024).unwrap_err();
    assert!(matches!(error, UpdateError::Network(message) if message.contains("https")));
    assert!(source.open_artifact(&url).is_err());
}
