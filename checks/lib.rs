// The installer tests use the real mutex implementation. Its own unit tests
// require the version resource embedded by tauri-build, so only the app
// runs them, even when Cargo is invoked with --all-targets.
#[cfg(not(test))]
#[path = "../src-tauri/src/single.rs"]
pub mod single;
