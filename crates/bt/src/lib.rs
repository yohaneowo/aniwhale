//! BT for anime-desktop (phase 2A): librqbit as a library, a local HTTP
//! Range server for mpv, and the owner's rules — off until switched on,
//! upload capped at 100 KiB/s, a torrent leaves the session when its
//! episode stops playing, everything stops when the app closes.

pub mod control;
pub mod engine;
pub mod range;
pub mod server;

pub use control::{Backend, Bt, Permit, SeedingGuard, DISABLED, EXITING, REVOKED};
pub use engine::{check_torrent_bytes, paced_rate, upload_limits, Engine, EngineConfig, Meta, Source, Stats, TorrentFile, APP_UPLOAD_LIMIT, PACE_BURST};
