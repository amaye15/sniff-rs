
use super::*;

// Deliberately doesn't cover the actual `-` branch here - reading
// real process stdin inside an in-process unit test is unreliable
// (whatever `cargo test` itself was given as stdin, shared across
// however many tests run in parallel) and unnecessary, since the
// real end-to-end behavior is already covered by subprocess-based
// integration tests in tests/integration.rs, which can control a
// child process's own stdin precisely. This test locks in the other
// half: every real path must be a pure passthrough, touching neither
// stdin nor the filesystem at all.
#[test]
fn a_real_path_passes_through_unchanged_with_no_temp_file() {
    let (path, tmp) = resolve_stdin_input(Path::new("data.csv")).unwrap();
    assert_eq!(path, PathBuf::from("data.csv"));
    assert!(tmp.is_none());
}
