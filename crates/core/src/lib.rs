//! anime-desktop core: everything except the window.
//!
//! The one property that matters most: nothing reaches Trakt unless the owner
//! confirmed that exact diff in the app and turned live writing on
//! ([`gate`]). Everything else here only reads, plans or stores locally.

pub mod art;
pub mod bangumi;
pub mod danmaku;
pub mod db;
pub mod fs_safe;
pub mod gate;
pub mod http;
pub mod journal;
pub mod library;
pub mod mapping;
pub mod media;
pub mod member;
pub mod model;
pub mod origin;
pub mod parse;
pub mod secrets;
pub mod sources;
pub mod stats;
pub mod store;
pub mod sync;
pub mod tables;
pub mod trakt;
pub mod watch;

pub use aniwhale_mpv::player;
