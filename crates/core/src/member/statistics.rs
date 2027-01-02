//! The member's 觀影統計 (anime only), added up by admin from what the website keeps:
//! `GET /statistics`. The website's own formulas; the app only shows the sums.

use super::MemberError;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Statistics {
    /// RFC 3339; None: the website has not added anything up yet
    #[serde(alias = "syncedAt")]
    pub synced_at: Option<String>,
    /// the website is reading Trakt now, or soon
    pub syncing: bool,
    /// None: no anime on the account
    pub anime: Option<Anime>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Anime {
    /// series watched
    pub watched: u32,
    pub episodes: u32,
    pub rated: u32,
    /// of every rated series
    pub mean: Option<f64>,
    /// ratings 1 to 10
    pub distribution: [u32; 10],
    pub compared: Option<Compared>,
    /// biggest first, adding up to 1; the one without a name is 其他
    pub genres: Vec<Genre>,
    pub style: Style,
    /// the best-rated studio, director, …: one of each at most
    pub favourites: Vec<Favourite>,
}

/// The series with both a rating of the member's and a score on Bangumi.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Compared {
    pub count: u32,
    pub mine: f64,
    pub bangumi: f64,
    /// rated above Bangumi's score
    pub above: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Genre {
    /// AniList's English name
    pub name: Option<String>,
    pub share: f64,
}

/// 風格雷達: 0 to 100 each, None when there is nothing to measure it with.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Style {
    pub bite: Option<u8>,
    pub fresh: Option<u8>,
    pub volume: Option<u8>,
    pub depth: Option<u8>,
    pub diversity: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Favourite {
    /// studio, director, original, music or chiefAnimationDirector
    pub role: String,
    pub name: String,
    pub average: f64,
    pub count: u32,
}

/// Lists and names no longer than what admin sends, whoever answers.
pub fn parse(d: &Value) -> Result<Statistics, MemberError> {
    let mut s: Statistics = serde_json::from_value(d.clone()).map_err(|_| MemberError::BadAnswer)?;
    if let Some(a) = &mut s.anime {
        a.genres.truncate(40);
        a.favourites.truncate(5);
        let cut = |name: &mut String| *name = name.chars().take(100).collect();
        a.genres.iter_mut().filter_map(|g| g.name.as_mut()).for_each(cut);
        a.favourites.iter_mut().for_each(|f| cut(&mut f.name));
    }
    Ok(s)
}
