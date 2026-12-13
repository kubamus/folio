//! Native clipboard round trip for disposable CI desktops only.
//! Keeping this out of the regular test suite protects a contributor's clipboard.
use std::{env, fs, io};

fn main() -> io::Result<()> {
    if env::var("GITHUB_ACTIONS").as_deref() != Ok("true")
        || env::var("FOLIO_DISPOSABLE_CLIPBOARD").as_deref() != Ok("1")
    {
        return Err(io::Error::other(
            "This check requires an isolated CI clipboard",
        ));
    }
    let root = tempfile::tempdir()?;
    let paths = vec![
        root.path().join("Łódź 2026.txt"),
        root.path().join("Sample folder"),
    ];
    fs::write(&paths[0], b"fixture")?;
    fs::create_dir(&paths[1])?;
    for cut in [false, true] {
        folio_platform::write_files(&paths, cut)?;
        let (received, received_cut) = folio_platform::read_files()?;
        assert_eq!(received_cut, cut);
        assert_eq!(received.len(), paths.len());
        for (original, actual) in paths.iter().zip(received) {
            assert_eq!(fs::canonicalize(original)?, fs::canonicalize(actual)?);
        }
    }
    Ok(())
}
