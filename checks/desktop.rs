// Reuse the app's test modules so test filters and source paths stay identical.
use desktop_checks::single;

#[path = "../src-tauri/src/config_tests.rs"]
mod config_tests;
#[path = "../src-tauri/src/installer_tests.rs"]
mod installer_tests;
