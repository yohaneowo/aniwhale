//! Episode state machine and the Trakt write planner (rules R1–R7 plus the two
//! exceptions the owner approved on top of ADR-2026-10-19).
//!
//! Ported from the prototype (`proto/model/src/lib.rs` on branch
//! `yohaneowo/proto-validation`). The planner never performs I/O: it turns one
//! work's mapping + the Trakt state read back + (optional) Bangumi state + local
//! events into a list of [`WriteOp`]s. Sending them is the job of
//! [`crate::gate`], which only does so after the owner confirmed the exact list.
//!
//! Rules (numbering kept from the prototype report §7; R6 had no name there and
//! is used here for the write unit):
//! * R1 history = union(Bangumi, local), Trakt history is never deleted.
//! * R2 no downgrade: once anything is watched, "want" is ignored.
//! * R3 watchlist only when nothing is watched anywhere.
//! * R4 ratings: the owner's in-app rating wins; otherwise Trakt keeps its rating
//!   and Bangumi only fills an empty one.
//! * R5 ADR §3: while the owner rates a season in the app, the show rating is
//!   the mean of season ratings (excluding S0, half up); the original show
//!   rating is kept locally and restored when all season ratings are removed.
//!   Writing the show rating is an option, off by default (owner 2026-11-27):
//!   off, the value is only shown as something to set on the Trakt website.
//! * R6 write unit per ADR §2, with two exceptions (docs/adr-amendment.md):
//!   - E1: airing (Trakt shows an episode that is still to come or aired in
//!     the last 30 days) → write the episodes that Trakt's episode list
//!     already has (aired), one by one. Ratings stay blocked (ADR row 3). Air
//!     status unknown never uses E1 (review 2H9).
//!   - E2: Bangumi has 1–3 more episodes than the Trakt season can hold → the
//!     extra ones are treated as specials and dropped, the rest is written.
//!     More than 3 → ADR row 4, nothing is written.
//! * R7 only `auto` / `manual` mappings may produce writes.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Trakt `/scrobble/stop`: progress ≥ 80 counts as watched, 1–79 is a pause,
/// < 1 is rejected. Source: Trakt API blueprint (prototype report §1).
pub const WATCHED_THRESHOLD: f32 = 80.0;
pub const MIN_PROGRESS: f32 = 1.0;
/// Exception E2: at most this many Bangumi episodes beyond the Trakt season are
/// dropped as specials; more than this is "does not fit" (ADR §2 row 4).
pub const MAX_EXTRA_EPS: u32 = 3;

// ---------------------------------------------------------------- episode state machine

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EpisodeState {
    None,
    Want,
    Watching,
    Watched,
    Rated,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum EpisodeEvent {
    AddWant,
    /// playback stopped at this percentage
    Progress(f32),
    MarkWatched,
    Rate(u8),
    Unrate,
}

/// Watched never goes back (rewatch keeps Watched); a rating is only accepted
/// once watched; removing a rating returns to Watched.
pub fn next_state(s: EpisodeState, e: EpisodeEvent) -> EpisodeState {
    use EpisodeEvent as E;
    use EpisodeState as S;
    match (s, e) {
        (S::None, E::AddWant) => S::Want,
        (_, E::AddWant) => s,
        (S::None | S::Want | S::Watching, E::Progress(p)) if p >= WATCHED_THRESHOLD => S::Watched,
        (S::None | S::Want | S::Watching, E::Progress(p)) if p >= MIN_PROGRESS => S::Watching,
        (S::None | S::Want | S::Watching, E::Progress(_)) => s,
        (S::Watched | S::Rated, E::Progress(_)) => s,
        (S::Rated, E::MarkWatched) => S::Rated,
        (_, E::MarkWatched) => S::Watched,
        (S::Watched | S::Rated, E::Rate(n)) if (1..=10).contains(&n) => S::Rated,
        (_, E::Rate(_)) => s,
        (S::Rated, E::Unrate) => S::Watched,
        (_, E::Unrate) => s,
    }
}

// ---------------------------------------------------------------- work-level inputs

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MapStatus {
    Auto,
    Manual,
    /// the prototype / bangumi2trakt name for "needs a person"
    Uncertain,
    NotFound,
    Skip,
}

impl MapStatus {
    pub fn can_write(self) -> bool {
        matches!(self, MapStatus::Auto | MapStatus::Manual)
    }
    pub fn as_str(self) -> &'static str {
        match self {
            MapStatus::Auto => "auto",
            MapStatus::Manual => "manual",
            MapStatus::Uncertain => "uncertain",
            MapStatus::NotFound => "not_found",
            MapStatus::Skip => "skip",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "auto" => MapStatus::Auto,
            "manual" => MapStatus::Manual,
            "uncertain" => MapStatus::Uncertain,
            "not_found" => MapStatus::NotFound,
            "skip" => MapStatus::Skip,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Show,
    Movie,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Show => "show",
            Kind::Movie => "movie",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "show" => Some(Kind::Show),
            "movie" => Some(Kind::Movie),
            _ => None,
        }
    }
}

fn one() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mapping {
    pub status: MapStatus,
    pub kind: Kind,
    pub trakt_id: u64,
    #[serde(default)]
    pub season: u32,
    #[serde(default = "one")]
    pub episode_start: u32,
    /// Bangumi episode count of this unit; None = unknown.
    #[serde(default)]
    pub unit_eps: Option<u32>,
    /// Episode count of the Trakt season; None = unknown.
    #[serde(default)]
    pub trakt_season_eps: Option<u32>,
    /// Explicit number of the unit's episodes that land on Trakt (prototype /
    /// bangumi2trakt "resolved episodes"). None = derive from the counts.
    #[serde(default)]
    pub target_eps: Option<u32>,
    /// Trakt episode numbers of this season that Trakt lists and that have aired.
    /// None = not read (older fixtures); when known, every history write must be
    /// in this set.
    #[serde(default)]
    pub trakt_aired: Option<BTreeSet<u32>>,
    /// Trakt shows the unit airing now (ADR §2 row 3, exception E1).
    #[serde(default)]
    pub airing: bool,
    /// Trakt gives no evidence that the unit finished nor that it airs now
    /// (e.g. the last episode is listed without an air date): ratings wait,
    /// history only for episodes that aired, the count must fit and E1 is
    /// never used (reviews H11, 2H9).
    #[serde(default)]
    pub air_unknown: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Air {
    Airing,
    Finished,
    Unknown,
}

impl Mapping {
    pub fn air(&self) -> Air {
        if self.kind == Kind::Movie {
            Air::Finished
        } else if self.air_unknown {
            Air::Unknown
        } else if self.airing || self.unit_eps.is_none() {
            // a count still unknown on Bangumi is a new show (fixtures); the app
            // sets `air_unknown` itself when Trakt shows no sign of airing
            Air::Airing
        } else {
            Air::Finished
        }
    }

    /// Which Bangumi episodes of the unit the write rules can ever put on
    /// Trakt (ADR §2 row 4, exception E2, `target_eps`): the planner's own
    /// cut, shared with the statistics (phase 3b fix 1, H5) so that an
    /// episode the planner skips for good is never "待同步" and a work
    /// whose specials are cut still counts as 追完.
    pub fn unit_cut(&self) -> UnitCut {
        let mut cut = UnitCut::default();
        // a movie is one unit; an airing season is written episode by episode as Trakt lists them (E1): no cut by counts
        let air = self.air();
        if self.kind == Kind::Movie {
            return cut;
        }
        let unit = self.target_eps.or(self.unit_eps).unwrap_or(0);
        let Some(last) = self.episode_start.checked_add(unit.saturating_sub(1)).filter(|_| self.episode_start != 0) else {
            cut.refused = Some("Trakt 集數範圍無效，不寫入".into());
            return cut;
        };
        if air == Air::Airing {
            return cut;
        }
        if air == Air::Unknown && self.target_eps.or(self.unit_eps).is_none() {
            cut.refused = Some("播出狀態不明、Bangumi 也沒有集數：無法核對放不放得進 Trakt 這一季，不寫入".into());
            return cut;
        }
        let Some(ts) = self.trakt_season_eps else {
            cut.refused = Some("讀不到 Trakt 這一季的集數，無法確認放得進去，不寫入（ADR §2 第 4 列）".into());
            return cut;
        };
        if unit > 0 && last > ts {
            let extra = last - ts;
            if extra <= MAX_EXTRA_EPS && ts >= self.episode_start {
                // E2: the extras are specials, the rest is written
                let keep = ts - self.episode_start + 1;
                cut.e2 = Some(E2Cut { extra, keep, unit });
                cut.keep = Some(keep);
            } else {
                cut.refused = Some(format!("Bangumi 第 1–{unit} 集放不進 Trakt 第 {} 季（{ts} 集，從第 {} 集起），不寫入（ADR §2 第 4 列）", self.season, self.episode_start));
                return cut;
            }
        }
        if let (Some(t_eps), Some(u)) = (self.target_eps, self.unit_eps) {
            if t_eps < u {
                cut.target = Some((t_eps, u));
                cut.keep = Some(cut.keep.map_or(t_eps, |k| k.min(t_eps)));
            }
        }
        cut
    }
}

/// Exception E2 applied to a unit: Bangumi has `extra` more episodes than
/// Trakt's season; episodes `keep + 1 ..= unit` are specials and never written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct E2Cut {
    pub extra: u32,
    pub keep: u32,
    pub unit: u32,
}

/// What [`Mapping::unit_cut`] decided.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnitCut {
    /// only episodes `1..=keep` can ever be written (None: no cut)
    pub keep: Option<u32>,
    /// exception E2 was applied
    pub e2: Option<E2Cut>,
    /// `target_eps < unit_eps`: episodes `target + 1 ..= unit` are not on Trakt
    pub target: Option<(u32, u32)>,
    /// nothing of this unit can be written, and why (the planner's note)
    pub refused: Option<String>,
}

impl UnitCut {
    /// Whether Bangumi episode `e` can ever be written (false: a special or
    /// beyond the target, or the whole unit is refused).
    pub fn writable(&self, e: u32) -> bool {
        self.refused.is_none() && self.keep.is_none_or(|k| e <= k)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TraktState {
    /// watched episode numbers in `mapping.season` (movie: {1} = watched)
    #[serde(default)]
    pub watched: BTreeSet<u32>,
    #[serde(default)]
    pub watchlist: bool,
    /// season rating (show) or movie rating (movie)
    #[serde(default)]
    pub rating: Option<u8>,
    #[serde(default)]
    pub show_rating: Option<u8>,
    /// ratings of the show's other seasons, keyed by season number
    #[serde(default)]
    pub other_season_ratings: BTreeMap<u32, u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BgmStatus {
    Want,
    Watching,
    Watched,
    OnHold,
    Dropped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BgmState {
    pub status: BgmStatus,
    #[serde(default)]
    pub ep_status: u32,
    #[serde(default)]
    pub rating: Option<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalEvent {
    /// 1-based episode number in Bangumi numbering (movie: 1); ignored for Want/Rate/Unrate
    #[serde(default = "one")]
    pub ep: u32,
    pub event: EpisodeEvent,
    /// when it happened (RFC 3339, UTC); becomes Trakt's `watched_at`
    #[serde(default)]
    pub at: Option<String>,
}

/// The show rating that existed before the app first overwrote it (ADR §3
/// `anime_show_rating_origin`), per Trakt account and show. Explicit states,
/// so "there was no show rating" can never be confused with "not recorded"
/// (review H8).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum ShowOrigin {
    /// the app has not overwritten the show rating (nothing to restore)
    #[default]
    Unknown,
    /// Trakt had no show rating before the app wrote one
    None,
    Value(u8),
    /// 無法核實: left by an older app version, which cannot prove the
    /// account or the show it belongs to (review 2H6), that the request that
    /// staged it took effect, or that it is not the app's own earlier write
    /// (reviews 5, 6; migration 6): shown, never restored automatically, and
    /// never replaced by a new record (`crate::origin::step`)
    Unverified(Option<u8>),
}

impl ShowOrigin {
    pub fn from_rating(r: Option<u8>) -> Self {
        r.map_or(ShowOrigin::None, ShowOrigin::Value)
    }
    /// recorded by this app version for this account
    pub fn verified(self) -> bool {
        matches!(self, ShowOrigin::None | ShowOrigin::Value(_))
    }
}

/// How the planner treats the show rating (R5).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Options {
    /// write the show rating to Trakt (setting, off by default); off, the
    /// value is listed in `Plan::manual` for the owner to set on the website
    pub write_show_rating: bool,
    pub origin: ShowOrigin,
    /// a season rating the app wrote is confirmed on Trakt and the show
    /// rating has not caught up: R5 runs even without a new in-app change
    pub show_rating_owed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WriteOp {
    AddHistory {
        season: u32,
        episodes: Vec<u32>,
        /// episode -> watched_at (RFC 3339); missing = Trakt uses "now".
        /// Stored as `[[ep, time], …]` (internally tagged enums cannot read integer map keys).
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty", with = "pairs")]
        watched_at: BTreeMap<u32, String>,
    },
    AddMovieHistory {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        watched_at: Option<String>,
    },
    AddWatchlist {
        season: u32,
    },
    AddMovieWatchlist,
    SetSeasonRating {
        season: u32,
        value: u8,
    },
    RemoveSeasonRating {
        season: u32,
    },
    SetMovieRating {
        value: u8,
    },
    RemoveMovieRating,
    SetShowRating {
        value: u8,
    },
    RemoveShowRating,
}

mod pairs {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::BTreeMap;

    pub fn serialize<S: Serializer>(m: &BTreeMap<u32, String>, s: S) -> Result<S::Ok, S::Error> {
        m.iter().collect::<Vec<_>>().serialize(s)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<u32, String>, D::Error> {
        Ok(Vec::<(u32, String)>::deserialize(d)?.into_iter().collect())
    }
}

/// The smallest unit of a write, used by the gate to compare "what the owner
/// confirmed" with "what is still needed now".
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "atom", rename_all = "snake_case")]
pub enum Atom {
    HistoryEpisode { season: u32, episode: u32, watched_at: Option<String> },
    MovieHistory { watched_at: Option<String> },
    Watchlist { season: u32 },
    MovieWatchlist,
    SeasonRating { season: u32, value: u8 },
    RemoveSeasonRating { season: u32 },
    MovieRating { value: u8 },
    RemoveMovieRating,
    ShowRating { value: u8 },
    RemoveShowRating,
}

impl Atom {
    /// The Trakt item an atom writes, without its value: the unit of a
    /// reconcile hold. Watchlist adds can be repeated safely and are not held.
    pub fn hold_key(&self) -> Option<String> {
        Some(match self {
            Atom::HistoryEpisode { season, episode, .. } => format!("history:{season}:{episode}"),
            Atom::MovieHistory { .. } => "history:movie".into(),
            Atom::SeasonRating { season, .. } | Atom::RemoveSeasonRating { season } => format!("rating:{season}"),
            Atom::MovieRating { .. } | Atom::RemoveMovieRating => "rating:movie".into(),
            Atom::ShowRating { .. } | Atom::RemoveShowRating => "rating:show".into(),
            Atom::Watchlist { .. } | Atom::MovieWatchlist => return None,
        })
    }

    pub fn is_show_rating(&self) -> bool {
        matches!(self, Atom::ShowRating { .. } | Atom::RemoveShowRating)
    }

    pub fn describe(&self) -> String {
        match self {
            Atom::HistoryEpisode { season, episode, .. } => format!("第 {season} 季第 {episode} 集的觀看紀錄"),
            Atom::MovieHistory { .. } => "電影的觀看紀錄".into(),
            Atom::Watchlist { season } => format!("第 {season} 季加入想看"),
            Atom::MovieWatchlist => "電影加入想看".into(),
            Atom::SeasonRating { season, value } => format!("第 {season} 季評分 {value} 分"),
            Atom::RemoveSeasonRating { season } => format!("刪除第 {season} 季評分"),
            Atom::MovieRating { value } => format!("電影評分 {value} 分"),
            Atom::RemoveMovieRating => "刪除電影評分".into(),
            Atom::ShowRating { value } => format!("整部評分 {value} 分"),
            Atom::RemoveShowRating => "刪除整部評分".into(),
        }
    }
}

/// Does Trakt, as read back (`t`, for the mapping's `season`), show that `a`
/// was written? None = this read cannot tell (another season's history, a
/// watchlist add).
pub fn confirmed(a: &Atom, season: u32, t: &TraktState) -> Option<bool> {
    let rating = |s: u32| if s == season { t.rating } else { t.other_season_ratings.get(&s).copied() };
    Some(match a {
        Atom::HistoryEpisode { season: s, episode, .. } if *s == season => t.watched.contains(episode),
        Atom::HistoryEpisode { .. } | Atom::Watchlist { .. } | Atom::MovieWatchlist => return None,
        Atom::MovieHistory { .. } => t.watched.contains(&1),
        Atom::SeasonRating { season: s, value } => rating(*s) == Some(*value),
        Atom::RemoveSeasonRating { season: s } => rating(*s).is_none(),
        Atom::MovieRating { value } => t.rating == Some(*value),
        Atom::RemoveMovieRating => t.rating.is_none(),
        Atom::ShowRating { value } => t.show_rating == Some(*value),
        Atom::RemoveShowRating => t.show_rating.is_none(),
    })
}

/// Owner decision 2 (2026-11-27): an item sent without a clear answer, or not
/// yet visible on Trakt after a send, is on hold — it is not written again
/// until a read-back confirms it or the owner releases it. While any rating
/// of the show is on hold, the show rating is not computed either (2H5).
pub fn hold_back(p: &mut Plan, held: &BTreeSet<String>) {
    if held.is_empty() {
        return;
    }
    let ratings_held = held.iter().any(|k| k.starts_with("rating:"));
    let atoms: Vec<Atom> = p.ops.iter().flat_map(|o| o.atoms()).collect();
    let (keep, out): (Vec<Atom>, Vec<Atom>) = atoms.into_iter().partition(|a| !(a.hold_key().is_some_and(|k| held.contains(&k)) || (ratings_held && a.is_show_rating())));
    for a in &out {
        p.notes.push(if a.is_show_rating() && !held.contains("rating:show") {
            format!("{}：有評分在待對帳，等對帳完成後再算", a.describe())
        } else {
            format!("{}：待對帳（上次送出後還沒在 Trakt 讀回確認），讀回確認或你在「待確認寫入」放行之前不會再寫", a.describe())
        });
    }
    if !out.is_empty() {
        p.ops = ops_from_atoms(&keep);
    }
    if ratings_held && !p.manual.is_empty() {
        p.manual.clear();
        p.notes.push("有評分在待對帳：整部評分的建議等對帳完成後再算".into());
    }
}

/// Season ratings of the show as `t` shows them (S0 excluded).
pub fn rated_seasons(t: &TraktState, season: u32) -> BTreeMap<u32, u8> {
    let mut m = t.other_season_ratings.clone();
    if let Some(r) = t.rating {
        m.insert(season, r);
    }
    m.remove(&0);
    m
}

/// The origin record once `ops` are written (ADR §3): the first overwrite of
/// the show rating records what Trakt had (`t`, read right before); a restore
/// (no season rating left) forgets it. The write session does not set it
/// directly: [`crate::origin::step`] turns it into one transition of the
/// origin's state machine.
pub fn origin_after(origin: ShowOrigin, t: &TraktState, season: u32, ops: &[WriteOp]) -> ShowOrigin {
    if !ops.iter().any(|o| matches!(o, WriteOp::SetShowRating { .. } | WriteOp::RemoveShowRating)) {
        return origin;
    }
    if rated_seasons(&apply(t, ops), season).is_empty() {
        ShowOrigin::Unknown
    } else if origin.verified() {
        origin
    } else {
        ShowOrigin::from_rating(t.show_rating)
    }
}

impl WriteOp {
    pub fn atoms(&self) -> Vec<Atom> {
        match self {
            WriteOp::AddHistory { season, episodes, watched_at } => {
                episodes.iter().map(|e| Atom::HistoryEpisode { season: *season, episode: *e, watched_at: watched_at.get(e).cloned() }).collect()
            }
            WriteOp::AddMovieHistory { watched_at } => vec![Atom::MovieHistory { watched_at: watched_at.clone() }],
            WriteOp::AddWatchlist { season } => vec![Atom::Watchlist { season: *season }],
            WriteOp::AddMovieWatchlist => vec![Atom::MovieWatchlist],
            WriteOp::SetSeasonRating { season, value } => vec![Atom::SeasonRating { season: *season, value: *value }],
            WriteOp::RemoveSeasonRating { season } => vec![Atom::RemoveSeasonRating { season: *season }],
            WriteOp::SetMovieRating { value } => vec![Atom::MovieRating { value: *value }],
            WriteOp::RemoveMovieRating => vec![Atom::RemoveMovieRating],
            WriteOp::SetShowRating { value } => vec![Atom::ShowRating { value: *value }],
            WriteOp::RemoveShowRating => vec![Atom::RemoveShowRating],
        }
    }
}

/// Rebuild ops from atoms (inverse of [`WriteOp::atoms`] up to grouping).
pub fn ops_from_atoms(atoms: &[Atom]) -> Vec<WriteOp> {
    let mut history: BTreeMap<u32, (Vec<u32>, BTreeMap<u32, String>)> = BTreeMap::new();
    let mut out = vec![];
    for a in atoms {
        match a {
            Atom::HistoryEpisode { season, episode, watched_at } => {
                let h = history.entry(*season).or_default();
                if !h.0.contains(episode) {
                    h.0.push(*episode);
                }
                if let Some(w) = watched_at {
                    h.1.insert(*episode, w.clone());
                }
            }
            Atom::MovieHistory { watched_at } => out.push(WriteOp::AddMovieHistory { watched_at: watched_at.clone() }),
            Atom::Watchlist { season } => out.push(WriteOp::AddWatchlist { season: *season }),
            Atom::MovieWatchlist => out.push(WriteOp::AddMovieWatchlist),
            Atom::SeasonRating { season, value } => out.push(WriteOp::SetSeasonRating { season: *season, value: *value }),
            Atom::RemoveSeasonRating { season } => out.push(WriteOp::RemoveSeasonRating { season: *season }),
            Atom::MovieRating { value } => out.push(WriteOp::SetMovieRating { value: *value }),
            Atom::RemoveMovieRating => out.push(WriteOp::RemoveMovieRating),
            Atom::ShowRating { value } => out.push(WriteOp::SetShowRating { value: *value }),
            Atom::RemoveShowRating => out.push(WriteOp::RemoveShowRating),
        }
    }
    for (season, (mut episodes, watched_at)) in history {
        episodes.sort_unstable();
        out.push(WriteOp::AddHistory { season, episodes, watched_at });
    }
    out.sort();
    out
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Plan {
    pub ops: Vec<WriteOp>,
    /// why something was skipped (shown on the review screen)
    pub notes: Vec<String>,
    /// what the owner has to set on the Trakt website (the show rating while
    /// writing it is switched off)
    #[serde(default)]
    pub manual: Vec<String>,
}

// ---------------------------------------------------------------- planner

/// Does the show rating on Trakt (`t`, read for the mapping's `season`)
/// already have what R5 wants — the mean of the season ratings, or with
/// none left the origin put back — or is there nothing R5 could do (no
/// season rating left and no origin the app may restore)? Worked out from
/// the read alone: the planner skips R5 for a unit it does not rate (still
/// airing, season facts unknown, …), which says nothing about a debt
/// another season's change left (review 6, found by the model checker).
pub fn r5_settled(t: &TraktState, season: u32, origin: ShowOrigin) -> bool {
    let seasons = rated_seasons(t, season);
    if seasons.is_empty() {
        return match origin {
            ShowOrigin::Value(v) => t.show_rating == Some(v),
            ShowOrigin::None => t.show_rating.is_none(),
            ShowOrigin::Unknown | ShowOrigin::Unverified(_) => true,
        };
    }
    let sum: u32 = seasons.values().map(|v| *v as u32).sum();
    t.show_rating == Some(round_half_up(sum, seasons.len() as u32))
}

fn round_half_up(sum: u32, n: u32) -> u8 {
    ((2 * sum + n) / (2 * n)) as u8
}

fn valid_rating(n: u8) -> bool {
    (1..=10).contains(&n)
}

pub fn plan(m: &Mapping, t: &TraktState, b: Option<&BgmState>, local: &[LocalEvent], o: &Options) -> Plan {
    let mut p = Plan::default();

    // R7
    if !m.status.can_write() {
        p.notes.push(format!("對照狀態是 {}，不寫入（R7）", m.status.as_str()));
        return p;
    }
    if m.trakt_id == 0 {
        p.notes.push("沒有 Trakt 條目，不寫入".into());
        return p;
    }

    // Local per-episode state from local events (in order).
    let mut ep_state: BTreeMap<u32, EpisodeState> = BTreeMap::new();
    let mut ep_time: BTreeMap<u32, String> = BTreeMap::new();
    let mut local_want = false;
    let mut local_rating: Option<Option<u8>> = None; // Some(Some(n)) rate, Some(None) unrate
    for ev in local {
        match ev.event {
            EpisodeEvent::AddWant => local_want = true,
            EpisodeEvent::Rate(n) if valid_rating(n) => local_rating = Some(Some(n)),
            EpisodeEvent::Rate(_) => p.notes.push("評分不在 1–10，忽略".into()),
            EpisodeEvent::Unrate => local_rating = Some(None),
            e => {
                if ev.ep == 0 {
                    continue;
                }
                let s = ep_state.get(&ev.ep).copied().unwrap_or(EpisodeState::None);
                let n = next_state(s, e);
                if !matches!(s, EpisodeState::Watched | EpisodeState::Rated) && matches!(n, EpisodeState::Watched | EpisodeState::Rated) {
                    if let Some(at) = &ev.at {
                        ep_time.insert(ev.ep, at.clone());
                    }
                }
                ep_state.insert(ev.ep, n);
            }
        }
    }

    // R1: watched set = union(Bangumi, local), Bangumi numbering 1..=N.
    let mut watched_bgm: BTreeSet<u32> = ep_state.iter().filter(|(_, s)| matches!(s, EpisodeState::Watched | EpisodeState::Rated)).map(|(e, _)| *e).collect();
    let mut bgm_want = false;
    if let Some(b) = b {
        match b.status {
            BgmStatus::Want => bgm_want = true,
            BgmStatus::Watched => match (m.kind, m.unit_eps) {
                (Kind::Movie, _) => {
                    watched_bgm.insert(1);
                }
                (Kind::Show, Some(n)) => watched_bgm.extend(1..=n),
                (Kind::Show, None) => watched_bgm.extend(1..=b.ep_status),
            },
            BgmStatus::Watching | BgmStatus::OnHold | BgmStatus::Dropped => watched_bgm.extend(1..=b.ep_status),
        }
    }
    // H5: only episodes of this unit can be written. A local "ep 11" of a
    // 10-episode split cour is an extra or the next part's file: it stays local.
    if m.kind == Kind::Show {
        if let Some(u) = m.unit_eps {
            let outside: Vec<u32> = watched_bgm.iter().copied().filter(|e| *e > u).collect();
            if !outside.is_empty() {
                watched_bgm.retain(|e| *e <= u);
                p.notes.push(format!("本機第 {outside:?} 集超出這部作品的集數（1–{u}），只記在本機，不寫到 Trakt"));
            }
        }
    }
    let has_progress = !watched_bgm.is_empty() || !t.watched.is_empty();

    // R6: write unit (ADR §2 + E1/E2). Only a finished unit gets ratings; an
    // airing one uses E1; one of unknown status must still fit (2H9).
    let air = m.air();
    let ratings_ok = air == Air::Finished;
    // the cut itself is [`Mapping::unit_cut`] (shared with the statistics, 3b fix 1 H5); here its notes
    let cut = m.unit_cut();
    if let Some(why) = cut.refused {
        p.notes.push(why);
        return p;
    }
    if let Some(E2Cut { extra, keep, unit }) = cut.e2 {
        // E2: drop the extras as specials, write the rest.
        let dropped: Vec<u32> = watched_bgm.iter().copied().filter(|e| *e > keep).collect();
        watched_bgm.retain(|e| *e <= keep);
        p.notes.push(format!(
            "Bangumi 比 Trakt 這一季多 {extra} 集：第 {}–{} 集當特典不寫（例外二）{}",
            keep + 1,
            unit,
            if dropped.is_empty() { String::new() } else { format!("，略過 {dropped:?}") }
        ));
    }
    if let Some((t_eps, u)) = cut.target {
        let before = watched_bgm.len();
        watched_bgm.retain(|e| *e <= t_eps);
        if watched_bgm.len() != before {
            p.notes.push(format!("第 {}–{} 集不在 Trakt 上（當特典），不寫", t_eps + 1, u));
        }
    }

    // History (R1 union, never delete).
    if m.kind == Kind::Movie {
        if watched_bgm.contains(&1) && !t.watched.contains(&1) {
            p.ops.push(WriteOp::AddMovieHistory { watched_at: ep_time.get(&1).cloned() });
        }
    } else {
        let mut missing = vec![];
        let mut watched_at = BTreeMap::new();
        let mut not_listed = vec![];
        for k in &watched_bgm {
            let Some(e) = m.episode_start.checked_add(k - 1) else {
                p.notes.push(format!("本機第 {k} 集超出 Trakt 集數範圍，不寫入"));
                continue;
            };
            if t.watched.contains(&e) {
                continue;
            }
            match &m.trakt_aired {
                Some(aired) if !aired.contains(&e) => not_listed.push(e),
                None if air != Air::Finished => not_listed.push(e),
                _ => {
                    missing.push(e);
                    if let Some(at) = ep_time.get(k) {
                        watched_at.insert(e, at.clone());
                    }
                }
            }
        }
        if !not_listed.is_empty() {
            p.notes.push(if m.trakt_aired.is_none() {
                format!("讀不到 Trakt 集數表，第 {not_listed:?} 集不寫（ADR §2 第 3 列）")
            } else {
                format!("Trakt 第 {} 季的集數表還沒有第 {not_listed:?} 集（或還沒播出），不寫", m.season)
            });
        }
        if !missing.is_empty() {
            match air {
                Air::Unknown => p.notes.push("播出狀態不明：只寫 Trakt 有播出日期、已經播出的集（不用例外一）".into()),
                Air::Airing => p.notes.push("還在播：Trakt 集數表已有的集逐集寫（例外一）".into()),
                Air::Finished => {}
            }
            p.ops.push(WriteOp::AddHistory { season: m.season, episodes: missing, watched_at });
        }
    }

    // Watchlist (R2/R3): only when nothing watched anywhere.
    if (local_want || bgm_want) && !has_progress && !t.watchlist {
        p.ops.push(match m.kind {
            Kind::Movie => WriteOp::AddMovieWatchlist,
            Kind::Show => WriteOp::AddWatchlist { season: m.season },
        });
    } else if (local_want || bgm_want) && has_progress {
        p.notes.push("已有觀看紀錄，不再加想看（不降級，R2）".into());
    }

    if !ratings_ok {
        if local_rating.is_some() || b.and_then(|b| b.rating).is_some() {
            p.notes.push(if air == Air::Unknown {
                "Trakt 沒有這部作品已經播完的證據（例如最後一集沒有播出日期）：評分先不寫".into()
            } else {
                "還在播：評分先不寫（ADR §2 第 3 列）".into()
            });
        }
        p.ops.sort();
        return p;
    }

    // Ratings (R4/R5).
    let mut new_rating = t.rating;
    let mut app_rated = false;
    match local_rating {
        Some(Some(n)) if t.rating != Some(n) => {
            new_rating = Some(n);
            app_rated = true;
            p.ops.push(match m.kind {
                Kind::Movie => WriteOp::SetMovieRating { value: n },
                Kind::Show => WriteOp::SetSeasonRating { season: m.season, value: n },
            });
        }
        Some(None) if t.rating.is_some() => {
            new_rating = None;
            app_rated = true;
            p.ops.push(match m.kind {
                Kind::Movie => WriteOp::RemoveMovieRating,
                Kind::Show => WriteOp::RemoveSeasonRating { season: m.season },
            });
        }
        Some(_) => {}
        None => {
            if let Some(br) = b.and_then(|b| b.rating).filter(|r| valid_rating(*r)) {
                match t.rating {
                    None => {
                        new_rating = Some(br);
                        p.ops.push(match m.kind {
                            Kind::Movie => WriteOp::SetMovieRating { value: br },
                            Kind::Show => WriteOp::SetSeasonRating { season: m.season, value: br },
                        });
                    }
                    Some(tr) if tr != br => p.notes.push(format!("評分不同：保留 Trakt {tr}，不用 Bangumi {br}（R4）")),
                    _ => {}
                }
            }
        }
    }

    // R5 (ADR §3): after an in-app season rating change the show rating is
    // the mean. Also while a confirmed change of the app is still owed one.
    if (app_rated || o.show_rating_owed) && m.kind == Kind::Show {
        let mut after = t.clone();
        after.rating = new_rating;
        let seasons = rated_seasons(&after, m.season);
        let step = if seasons.is_empty() {
            // every season rating is gone: restore what was there before the app
            match o.origin {
                ShowOrigin::Value(orig) if t.show_rating != Some(orig) => Some(WriteOp::SetShowRating { value: orig }),
                ShowOrigin::None if t.show_rating.is_some() => Some(WriteOp::RemoveShowRating),
                ShowOrigin::Unverified(v) if t.show_rating.is_some() => {
                    p.notes.push(format!(
                        "整部評分不自動還原：記下的原分{}無法核實（舊版 app 留下的紀錄，或那次送出有沒有寫進 Trakt 無法確認），請到 Trakt 網站自己核對、設定",
                        v.map(|v| format!(" {v} 分")).unwrap_or_default()
                    ));
                    None
                }
                ShowOrigin::Unknown if t.show_rating.is_some() => {
                    p.notes.push("整部評分不自動還原：app 沒有記下第一次覆寫前的原分".into());
                    None
                }
                _ => None,
            }
        } else {
            let sum: u32 = seasons.values().map(|v| *v as u32).sum();
            let avg = round_half_up(sum, seasons.len() as u32);
            (t.show_rating != Some(avg)).then_some(WriteOp::SetShowRating { value: avg })
        };
        if let Some(op) = step {
            if o.write_show_rating {
                p.ops.push(op);
            } else {
                let what = match op {
                    WriteOp::SetShowRating { value } if seasons.is_empty() => format!("還原成 {value} 分（app 第一次覆寫前的原分）"),
                    WriteOp::SetShowRating { value } => format!("{value} 分（各季平均）"),
                    _ => "刪除（app 第一次覆寫前沒有整部評分）".into(),
                };
                p.manual.push(format!("整部評分建議：{what}——需要你到 Trakt 網站自己設定（app 不寫整部評分，設定頁可以打開）"));
            }
        }
    }
    p.ops.sort();
    p
}

/// Simulate Trakt after applying `ops` (used for the second-run zero-diff check).
pub fn apply(t: &TraktState, ops: &[WriteOp]) -> TraktState {
    let mut t = t.clone();
    for op in ops {
        match op {
            WriteOp::AddHistory { episodes, .. } => t.watched.extend(episodes.iter().copied()),
            WriteOp::AddMovieHistory { .. } => {
                t.watched.insert(1);
            }
            WriteOp::AddWatchlist { .. } | WriteOp::AddMovieWatchlist => t.watchlist = true,
            WriteOp::SetSeasonRating { value, .. } | WriteOp::SetMovieRating { value } => t.rating = Some(*value),
            WriteOp::RemoveSeasonRating { .. } | WriteOp::RemoveMovieRating => t.rating = None,
            WriteOp::SetShowRating { value } => t.show_rating = Some(*value),
            WriteOp::RemoveShowRating => t.show_rating = None,
        }
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use EpisodeEvent as E;
    use EpisodeState as S;

    #[test]
    fn overflowing_episode_numbers_never_wrap_to_an_aired_episode() {
        let mut m = Mapping {
            status: MapStatus::Manual,
            kind: Kind::Show,
            trakt_id: 1,
            season: 1,
            episode_start: u32::MAX,
            unit_eps: Some(12),
            trakt_season_eps: Some(12),
            target_eps: None,
            trakt_aired: Some([1].into()),
            airing: false,
            air_unknown: false,
        };
        let event = LocalEvent { ep: 3, event: E::MarkWatched, at: None };
        assert!(m.unit_cut().refused.is_some());
        for count in [Some(12), None] {
            m.unit_eps = count;
            let p = plan(&m, &TraktState::default(), None, std::slice::from_ref(&event), &Options::default());
            assert!(p.ops.is_empty());
            assert!(!p.notes.is_empty());
        }
        m.unit_eps = Some(1);
        m.trakt_season_eps = Some(u32::MAX);
        assert!(m.unit_cut().refused.is_none());
    }

    #[test]
    fn happy_path() {
        let mut s = S::None;
        for e in [E::AddWant, E::Progress(30.0), E::Progress(85.0), E::Rate(8)] {
            s = next_state(s, e);
        }
        assert_eq!(s, S::Rated);
    }

    #[test]
    fn threshold_edges() {
        assert_eq!(next_state(S::None, E::Progress(0.5)), S::None);
        assert_eq!(next_state(S::None, E::Progress(1.0)), S::Watching);
        assert_eq!(next_state(S::Watching, E::Progress(79.9)), S::Watching);
        assert_eq!(next_state(S::Watching, E::Progress(80.0)), S::Watched);
    }

    #[test]
    fn no_downgrade() {
        assert_eq!(next_state(S::Watched, E::AddWant), S::Watched);
        assert_eq!(next_state(S::Watched, E::Progress(10.0)), S::Watched);
        assert_eq!(next_state(S::Rated, E::MarkWatched), S::Rated);
        assert_eq!(next_state(S::Want, E::Rate(7)), S::Want);
        assert_eq!(next_state(S::Rated, E::Unrate), S::Watched);
        assert_eq!(next_state(S::Watched, E::Rate(0)), S::Watched);
        assert_eq!(next_state(S::Watched, E::Rate(11)), S::Watched);
    }

    #[test]
    fn rounding() {
        assert_eq!(round_half_up(15, 2), 8);
        assert_eq!(round_half_up(22, 3), 7);
        assert_eq!(round_half_up(23, 3), 8);
    }

    #[test]
    fn write_op_json_round_trip() {
        let op = WriteOp::AddHistory { season: 1, episodes: vec![1, 2], watched_at: BTreeMap::from([(2, "t".into())]) };
        let j = serde_json::to_string(&op).unwrap();
        assert_eq!(j, r#"{"op":"add_history","season":1,"episodes":[1,2],"watched_at":[[2,"t"]]}"#);
        assert_eq!(serde_json::from_str::<WriteOp>(&j).unwrap(), op);
        let bare: WriteOp = serde_json::from_str(r#"{"op":"add_history","season":1,"episodes":[3]}"#).unwrap();
        assert_eq!(bare, WriteOp::AddHistory { season: 1, episodes: vec![3], watched_at: BTreeMap::new() });
    }

    #[test]
    fn atoms_round_trip() {
        let ops = vec![WriteOp::AddHistory { season: 1, episodes: vec![3, 1, 2], watched_at: BTreeMap::from([(2, "t".into())]) }, WriteOp::SetShowRating { value: 8 }];
        let atoms: Vec<Atom> = ops.iter().flat_map(|o| o.atoms()).collect();
        assert_eq!(atoms.len(), 4);
        let back = ops_from_atoms(&atoms);
        assert_eq!(back, vec![WriteOp::AddHistory { season: 1, episodes: vec![1, 2, 3], watched_at: BTreeMap::from([(2, "t".into())]) }, WriteOp::SetShowRating { value: 8 },]);
    }
}
