use super::*;

fn expected(publisher: &str) -> ExpectedSigner<'_> {
    ExpectedSigner {
        publisher,
        version: "1.2.0".parse().unwrap(),
    }
}

#[test]
fn a_valid_signature_from_the_expected_publisher_and_version_passes() {
    for file_version in ["1.2.0", "1.2.0.0"] {
        let report = format!("status=Valid\npublisher=Folio Ltd\nversion={file_version}\n");
        assert!(check_windows_report(&report, &expected("Folio Ltd")).is_ok());
    }
}

#[test]
fn windows_reports_that_are_not_clearly_valid_fail() {
    let cases = [
        "status=NotSigned\nversion=1.2.0",
        "status=HashMismatch\npublisher=Folio Ltd\nversion=1.2.0",
        "status=UnknownError\npublisher=Folio Ltd\nversion=1.2.0",
        "status=valid\npublisher=Folio Ltd\nversion=1.2.0",
        "status=Valid\nversion=1.2.0",
        "status=Valid\npublisher=Someone Else\nversion=1.2.0",
        "status=Valid\npublisher=Folio Ltd (fake)\nversion=1.2.0",
        "status=Valid\npublisher=Folio Ltd\nversion=1.1.9",
        "status=Valid\npublisher=Folio Ltd\nversion=1.2.0.1",
        "status=Valid\npublisher=Folio Ltd",
        "",
    ];
    for report in cases {
        assert!(
            check_windows_report(report, &expected("Folio Ltd")).is_err(),
            "{report:?}"
        );
    }
}

#[test]
fn a_report_cannot_be_spoofed_by_a_later_line() {
    // Only a tool we run produces this text, but the first match must win.
    let report = "status=NotSigned\nstatus=Valid\npublisher=Folio Ltd\nversion=1.2.0";
    assert!(check_windows_report(report, &expected("Folio Ltd")).is_err());
}

#[test]
fn the_macos_team_must_match_exactly() {
    let output = "Identifier=dev.folio.Folio\nTeamIdentifier=ABCDE12345\nSealed Resources=none\n";
    assert!(check_macos_signing_details(output, &expected("ABCDE12345")).is_ok());
    for wrong in ["ABCDE1234", "ABCDE123456", "abcde12345"] {
        assert!(check_macos_signing_details(output, &expected(wrong)).is_err());
    }
    assert!(
        check_macos_signing_details("TeamIdentifier=not set\n", &expected("ABCDE12345")).is_err()
    );
    assert!(check_macos_signing_details("", &expected("ABCDE12345")).is_err());
}

#[test]
fn the_path_never_becomes_script_text() {
    assert!(!WINDOWS_REPORT_SCRIPT.contains("{}"));
    assert!(WINDOWS_REPORT_SCRIPT.contains("$env:FOLIO_STAGED_FILE"));
    assert!(WINDOWS_REPORT_SCRIPT.contains("-LiteralPath"));
}

#[test]
fn a_missing_file_is_not_verified_or_started() {
    let missing = tempfile::tempdir().unwrap().path().join("missing.exe");
    // Whichever platform this runs on, an unsigned or absent file never passes.
    assert!(verify_os_signature(&missing, &expected("Folio Ltd")).is_err());
}

#[cfg(unix)]
#[test]
fn a_tool_that_hangs_is_not_waited_for_forever() {
    // The real timeout is a minute; this only checks that a finished tool is reported.
    let output =
        run_tool(Command::new("/bin/sh").args(["-c", "echo done; echo oops >&2; exit 3"])).unwrap();
    assert!(!output.success);
    assert_eq!(output.stdout.trim(), "done");
    assert_eq!(output.stderr.trim(), "oops");
}
