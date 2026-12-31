//! mpv as a desktop app's player. AniWhale uses it, and so does Yohaneowo
//! Studio, through a git dependency on a fixed commit: a change here reaches
//! Studio only when its pin moves. Nothing here needs `anime-core`.
//!
//! - [`player`]: starts mpv, follows it over JSON IPC and ends it with the app;
//! - [`embed`]: the child window of the app's main window mpv draws into;
//! - [`proxy`]: a file behind a signed URL and a cookie, as a local stream;
//! - `config` (feature): the control bar, key bindings and shaders, to be
//!   written where mpv can read them.

#[cfg(any(test, feature = "config"))]
pub mod config;
pub mod embed;
pub mod player;
pub mod proxy;

/// `n` random bytes in hex.
fn random_hex(n: usize) -> String {
    use rand::RngCore;
    let mut b = vec![0u8; n];
    rand::rngs::OsRng.fill_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}
