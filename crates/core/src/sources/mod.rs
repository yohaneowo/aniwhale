//! 選源: find releases of one episode on the search feeds the user added
//! ([`feeds`]; the app has none of its own), read their titles with the
//! prototype parser, order them with the editable scoring table. Rules (prototype report §4, owner 2026-11-27):
//!
//! * Only titles are read; nothing is downloaded until the owner presses
//!   play on one release (and BT is on).
//! * A release counts as this work only if one of its title's names equals
//!   one of the work's names after normalisation (no edit distance; years
//!   must agree when both sides give one). A similar name is never merged:
//!   it is listed apart and never chosen automatically.
//! * Automatic choice is off by default (the owner has not filled the
//!   blind-choice form). Even when on, it only picks a single-episode
//!   release of this work and episode with known subtitle languages, and
//!   only when one release scores clearly best.

pub mod feeds;
pub mod rss;
pub mod score;

use crate::http::Http;
use crate::parse::{self, Ep, Subject};
use crate::store::Work;
use feeds::Feeds;
use rss::Release;
use score::ScoringTable;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// The parser's view of a work: its names, season, kind and year.
pub fn work_subject(w: &Work) -> Subject {
    let mut names: Vec<String> = vec![];
    for n in [&w.name, &w.name_cn] {
        if !n.trim().is_empty() && !names.contains(n) {
            names.push(n.clone());
        }
    }
    let season = names.iter().map(|n| parse::parse(n).season).find(|s| *s > 0).unwrap_or(1);
    let movie = crate::mapping::MOVIE_PLATFORMS.contains(&w.platform.as_str());
    let year = w.air_date.as_deref().and_then(|d| d.get(0..4)).and_then(|y| y.parse().ok());
    Subject { names, season, movie, year }
}

/// Search words: the Chinese name first (Chinese release sites index it best), then the original.
pub fn queries(w: &Work) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for n in [&w.name_cn, &w.name] {
        let n = n.trim();
        if !n.is_empty() && !out.iter().any(|o| o == n) {
            out.push(n.to_string());
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchNote {
    /// the feed's name
    pub site: String,
    pub query: String,
    pub found: usize,
    /// releases left out: no link the app may use ([`rss::Found::skipped`])
    #[serde(default)]
    pub skipped: usize,
    pub error: Option<String>,
}

/// After this no further feed is asked (each has a minute of its own).
const SEARCH_TIME: Duration = Duration::from_secs(90);
const MAX_RELEASES: usize = 2000;

/// Every feed for every search word. A feed that fails is noted, the others
/// still count. Releases seen twice (same info hash) are listed once.
pub fn search_all(http: &dyn Http, feeds: &Feeds, w: &Work) -> (Vec<Release>, Vec<SearchNote>) {
    search_within(http, feeds, w, SEARCH_TIME)
}

fn search_within(http: &dyn Http, feeds: &Feeds, w: &Work, time: Duration) -> (Vec<Release>, Vec<SearchNote>) {
    let start = Instant::now();
    let mut out: Vec<Release> = vec![];
    // seen: by hash; by feed and title, of all and of those without a hash
    let (mut hashes, mut titles, mut unhashed) = (HashSet::new(), HashSet::new(), HashSet::new());
    let mut notes = vec![];
    for q in queries(w) {
        for (feed, key) in feeds.iter() {
            let note = |found, skipped, error| SearchNote { site: feed.name.clone(), query: q.clone(), found, skipped, error };
            if start.elapsed() >= time {
                notes.push(note(0, 0, Some("搜尋太久，沒有再問這個來源".into())));
                continue;
            }
            match rss::search(http, feed, key, &q) {
                Ok(found) => {
                    notes.push(note(found.releases.len(), found.skipped, None));
                    for r in found.releases {
                        let title = (r.site.clone(), r.title.clone());
                        let dup = match &r.info_hash {
                            Some(h) => hashes.contains(h) || unhashed.contains(&title),
                            None => titles.contains(&title),
                        };
                        if dup || out.len() >= MAX_RELEASES {
                            continue;
                        }
                        match &r.info_hash {
                            Some(h) => hashes.insert(h.clone()),
                            None => unhashed.insert(title.clone()),
                        };
                        titles.insert(title);
                        out.push(r);
                    }
                }
                Err(e) => notes.push(note(0, 0, Some(format!("{e:#}")))),
            }
        }
    }
    (out, notes)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceCandidate {
    pub release: Release,
    pub group: Option<String>,
    /// 0 = the title does not say
    pub season: u32,
    /// "05", "01-12", "SP", "" (as the parser read it)
    pub episode: String,
    pub episode_number: Option<u32>,
    pub resolution: Option<u32>,
    pub langs: Vec<String>,
    /// "soft" (內封) / "hard" (內嵌)
    pub sub_kind: Option<String>,
    pub is_movie: bool,
    pub is_batch: bool,
    /// one of the title's names equals one of the work's names
    pub same_work: bool,
    /// same work and exactly the wanted episode
    pub this_episode: bool,
    pub score: i32,
    pub score_parts: Vec<(String, i32)>,
    /// may be chosen automatically (when that is switched on)
    pub auto_ok: bool,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceList {
    pub episode: Option<u32>,
    /// this episode of this work first (best score first), then the rest
    /// of this work, then releases whose names differ (never merged)
    pub candidates: Vec<SourceCandidate>,
    /// index into `candidates` the app would play by itself: only when
    /// automatic choice is on and one release is clearly best
    pub auto_pick: Option<usize>,
    pub auto_enabled: bool,
    pub notes: Vec<SearchNote>,
}

fn ep_label(e: &Ep) -> String {
    match e {
        Ep::One(n) => format!("{n:02}"),
        Ep::Range(a, b) => format!("{a:02}-{b:02}"),
        Ep::Special => "SP".into(),
        Ep::None => String::new(),
    }
}

/// Read one release against the work and the wanted episode.
pub fn candidate(r: Release, subject: &Subject, episode: Option<u32>, table: &ScoringTable) -> SourceCandidate {
    let p = parse::parse(&r.title);
    let same_work = parse::matches_subject(&p, subject);
    let episode_number = match p.ep {
        Ep::One(n) => Some(n),
        _ => None,
    };
    let this_episode = same_work && episode.is_some() && episode_number == episode;
    let (score, score_parts) = table.score(&p);
    let langs: Vec<String> = p.langs.iter().map(|l| l.to_string()).collect();
    let is_batch = matches!(p.ep, Ep::Range(..));
    let mut notes = vec![];
    if !same_work {
        notes.push("片名和這部作品的名稱不完全相同：不合併，也不會自動選".into());
    } else if episode.is_some() && !this_episode {
        notes.push(match &p.ep {
            Ep::Range(..) => "合集，不是單集".to_string(),
            Ep::One(n) => format!("這是第 {n} 集"),
            _ => "看不出是第幾集".to_string(),
        });
    }
    let langs_known = !langs.is_empty() && !(langs.len() == 1 && langs[0] == "none");
    if this_episode && !langs_known {
        notes.push("看不出字幕語言：不會自動選".into());
    }
    let auto_ok = this_episode && langs_known && !is_batch;
    SourceCandidate {
        group: p.group.clone(),
        season: p.season,
        episode: ep_label(&p.ep),
        episode_number,
        resolution: p.resolution,
        langs,
        sub_kind: p.kind.map(String::from),
        is_movie: p.is_movie,
        is_batch,
        same_work,
        this_episode,
        score,
        score_parts,
        auto_ok,
        notes,
        release: r,
    }
}

/// How far ahead the best release must be to be chosen by itself.
pub const AUTO_MARGIN: i32 = 1;

pub fn build(w: &Work, episode: Option<u32>, releases: Vec<Release>, table: &ScoringTable, auto_enabled: bool, notes: Vec<SearchNote>) -> SourceList {
    let subject = work_subject(w);
    let mut candidates: Vec<SourceCandidate> = releases.into_iter().map(|r| candidate(r, &subject, episode, table)).collect();
    let rank = |c: &SourceCandidate| {
        if c.this_episode {
            0
        } else if c.same_work {
            1
        } else {
            2
        }
    };
    candidates.sort_by(|a, b| rank(a).cmp(&rank(b)).then(b.score.cmp(&a.score)).then(a.release.title.cmp(&b.release.title)));
    let auto_pick = if auto_enabled { auto_choice(&candidates) } else { None };
    SourceList { episode, candidates, auto_pick, auto_enabled, notes }
}

/// The release automatic choice would take: the best `auto_ok` one, only
/// when it scores at least [`AUTO_MARGIN`] above the next `auto_ok` one.
pub fn auto_choice(c: &[SourceCandidate]) -> Option<usize> {
    let mut ok: Vec<(usize, i32)> = c.iter().enumerate().filter(|(_, x)| x.auto_ok).map(|(i, x)| (i, x.score)).collect();
    ok.sort_by_key(|x| std::cmp::Reverse(x.1));
    match ok.as_slice() {
        [] => None,
        [(i, _)] => Some(*i),
        [(i, a), (_, b), ..] if i64::from(*a) - i64::from(*b) >= i64::from(AUTO_MARGIN) => Some(*i),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn work(name: &str, name_cn: &str, date: &str) -> Work {
        serde_json::from_value(serde_json::json!({
            "id": 1, "bgm_id": 1, "name": name, "name_cn": name_cn, "air_date": date, "platform": "TV",
            "eps": 12, "image_url": "", "shelf": null, "added_at": "", "updated_at": ""
        }))
        .unwrap()
    }

    fn rel(title: &str, n: u8) -> Release {
        Release {
            site: "A".into(),
            title: title.into(),
            torrent: format!("magnet:?xt=urn:btih:{}", format!("{n:02x}").repeat(20)),
            info_hash: Some(format!("{n:02x}").repeat(20)),
            size: None,
            published: None,
            page: None,
        }
    }

    fn frieren_s2() -> Work {
        work("葬送のフリーレン 第2期", "葬送的芙莉莲 第二季", "2026-01-16")
    }

    fn releases() -> Vec<Release> {
        vec![
            rel("[LoliHouse] 葬送的芙莉莲 第二季 / Sousou no Frieren S2 - 05 [WebRip 1080p HEVC-10bit AAC][简繁内封字幕]", 1),
            rel("[ANi] 葬送的芙莉蓮 第二季 - 05 [1080P][Baha][WEB-DL][AAC AVC][CHT][MP4]", 2),
            rel("[LoliHouse] 葬送的芙莉莲 第二季 / Sousou no Frieren S2 - 04 [WebRip 1080p HEVC-10bit AAC][简繁内封字幕]", 3),
            rel("[Zzz睡不醒][葬送的芙莉莲 第二季][Sousou no Frieren 2nd Season][01-10][BDRip][1080P][HEVC-10bit][简繁日内封][MKV]", 4),
            // a similar name is a different work: never merged
            rel("[LoliHouse] 葬送的芙莉莲 / Sousou no Frieren - 05 [WebRip 1080p HEVC-10bit AAC][简繁内封字幕]", 5),
            rel("[某字幕组] 葬送的芙莉莲外传 第二季 - 05 [1080p][简体]", 6),
        ]
    }

    /// M01: digits of other scripts (Arabic-Indic, Devanagari, ...) in a
    /// title are not numbers; one such title neither panics nor costs the
    /// other releases of the same search. Full-width digits still count.
    #[test]
    fn m01_a_title_with_other_digits_does_not_stop_the_search() {
        for t in [
            "[G] 葬送的芙莉莲 第二季 - \u{0660}\u{0665} [1080p]",
            "[G] 葬送的芙莉莲 第二季 - \u{0966}\u{096b} [\u{0967}\u{0966}\u{096e}\u{0966}p]",
            "第\u{0665}集",
            "S\u{0661}E\u{0662}",
            "[\u{0660}\u{0661}-\u{0661}\u{0662}]",
            "\u{0665}\u{0665}\u{0665}\u{0665}\u{0665}×Sub",
        ] {
            let _ = crate::parse::parse(t);
            let _ = crate::library::episode_of(&format!("{t}.mkv"));
        }
        assert_eq!(crate::parse::parse("[G] Show - \u{ff10}\u{ff15} [1080p]").ep, crate::parse::Ep::One(5), "full-width digits are numbers");
        let mut rs = releases();
        rs.insert(0, rel("[G] 葬送的芙莉莲 第二季 / Sousou no Frieren S2 - \u{0660}\u{0665} [WebRip \u{0967}\u{0966}\u{096e}\u{0966}p]", 9));
        let l = build(&frieren_s2(), Some(5), rs, &ScoringTable::default(), false, vec![]);
        assert!(l.candidates.iter().any(|c| c.this_episode && c.group.as_deref() == Some("LoliHouse")), "the good releases are still there");
        assert!(l.candidates.iter().any(|c| c.release.title.contains('\u{0660}')), "the odd one is listed, just not as episode 5");
        assert!(!l.candidates.iter().any(|c| c.release.title.contains('\u{0660}') && c.this_episode));
    }

    #[test]
    fn movie_platforms_match_movies_and_exclude_episodic_namesakes() {
        let mut w = work("Show", "", "2026-04-01");
        for platform in ["电影", "電影"] {
            w.platform = platform.into();
            let subject = work_subject(&w);
            assert!(parse::matches_subject(&parse::parse("[Group] Show - Movie"), &subject));
            assert!(!parse::matches_subject(&parse::parse("[Group] Show - 01 [CHS]"), &subject));
        }
    }

    #[test]
    fn a_spaced_batch_is_never_an_automatic_pick_for_episode_one() {
        let subject = work_subject(&work("Show", "", "2026-04-01"));
        let table = ScoringTable::default();
        let batch = candidate(rel("[Group] Show - 01 - 12 [CHS]", 1), &subject, Some(1), &table);
        assert!(batch.is_batch && !batch.auto_ok);
        assert_eq!(batch.episode, "01-12");
        let single = candidate(rel("[Group] Show - 01 [CHS]", 2), &subject, Some(1), &table);
        assert!(single.auto_ok);
        assert_eq!(parse::parse("[Group] Show Season 2 - 46 [CHS]").ep, Ep::One(46));
    }

    #[test]
    fn automatic_choice_handles_the_full_score_difference() {
        let subject = work_subject(&work("Show", "", "2026-04-01"));
        let mut best = candidate(rel("[Group] Show - 01 [CHS]", 1), &subject, Some(1), &ScoringTable::default());
        let mut other = best.clone();
        best.score = i32::MAX;
        other.score = i32::MIN;
        assert_eq!(auto_choice(&[other, best]), Some(1));
    }

    #[test]
    fn this_episode_first_similar_names_apart() {
        let l = build(&frieren_s2(), Some(5), releases(), &ScoringTable::default(), false, vec![]);
        let titles: Vec<&str> = l.candidates.iter().map(|c| c.release.title.as_str()).collect();
        let first = &l.candidates[0];
        assert!(first.this_episode && first.same_work, "{titles:#?}");
        assert_eq!(first.episode_number, Some(5));
        assert_eq!(first.group.as_deref(), Some("LoliHouse"));
        assert_eq!(first.resolution, Some(1080));
        // every this-episode one comes before the rest of the work, which comes before other names
        let ranks: Vec<u8> = l
            .candidates
            .iter()
            .map(|c| {
                if c.this_episode {
                    0
                } else if c.same_work {
                    1
                } else {
                    2
                }
            })
            .collect();
        assert!(ranks.windows(2).all(|w| w[0] <= w[1]), "{ranks:?} {titles:#?}");
        // the season-1 title and the spin-off are not this work
        for c in &l.candidates {
            if c.release.title.contains("外传") || !c.release.title.contains("第二季") && !c.release.title.contains("2nd") {
                assert!(!c.same_work, "never merged: {}", c.release.title);
                assert!(!c.auto_ok);
                assert!(c.notes.iter().any(|n| n.contains("不合併")));
            }
        }
        assert_eq!(l.auto_pick, None, "automatic choice is off");
    }

    #[test]
    fn automatic_choice_only_when_switched_on_and_clear() {
        let l = build(&frieren_s2(), Some(5), releases(), &ScoringTable::default(), true, vec![]);
        let i = l.auto_pick.expect("a clear best release");
        let c = &l.candidates[i];
        assert!(c.auto_ok && c.this_episode && !c.is_batch);
        assert!(c.release.title.contains("LoliHouse") && c.release.title.contains("- 05"));
        // two equally good releases: nobody is chosen
        let tie = vec![rel("[LoliHouse] 葬送的芙莉莲 第二季 - 05 [1080p][简繁内封字幕]", 1), rel("[喵萌奶茶屋] 葬送的芙莉莲 第二季 - 05 [1080p][简繁内封字幕]", 2)];
        let l = build(&frieren_s2(), Some(5), tie, &ScoringTable::default(), true, vec![]);
        assert_eq!(l.auto_pick, None, "{:#?}", l.candidates.iter().map(|c| (c.score, &c.release.title)).collect::<Vec<_>>());
        // only other names or other episodes: nothing
        let none = vec![rel("[LoliHouse] 葬送的芙莉莲 / Sousou no Frieren - 05 [1080p][简繁内封字幕]", 1)];
        assert_eq!(build(&frieren_s2(), Some(5), none, &ScoringTable::default(), true, vec![]).auto_pick, None);
    }

    #[test]
    fn unknown_subtitles_are_listed_but_never_automatic() {
        let r = vec![rel("[Raws] 葬送的芙莉莲 第二季 - 05 [1080p]", 1)];
        let l = build(&frieren_s2(), Some(5), r, &ScoringTable::default(), true, vec![]);
        assert!(l.candidates[0].this_episode);
        assert!(!l.candidates[0].auto_ok);
        assert_eq!(l.auto_pick, None);
    }

    #[test]
    fn feed_titles_parse_into_fields() {
        let xml = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sources/rss-torrent.xml")).unwrap();
        let r = rss::parse_feed(&feeds::Feed::new("A", feeds::Kind::Rss, "https://feed.example/?q={query}").unwrap(), None, &xml).unwrap().releases;
        let l = build(&frieren_s2(), Some(1), r, &ScoringTable::default(), true, vec![]);
        // these are all batches or other seasons: listed, none automatic
        assert!(!l.candidates.is_empty());
        assert!(l.candidates.iter().all(|c| !c.this_episode));
        assert_eq!(l.auto_pick, None);
        assert!(l.candidates.iter().any(|c| c.is_batch));
    }

    #[test]
    fn subject_and_queries() {
        let w = frieren_s2();
        let s = work_subject(&w);
        assert_eq!(s.season, 2);
        assert_eq!(s.year, Some(2026));
        assert!(!s.movie);
        assert_eq!(queries(&w), vec!["葬送的芙莉莲 第二季".to_string(), "葬送のフリーレン 第2期".to_string()]);
    }

    #[test]
    fn search_all_keeps_going_when_a_site_fails() {
        let http = crate::http::Recorder::new(|r| {
            if r.url.contains("b.example") {
                crate::http::Response { status: 503, headers: vec![], body: String::new() }
            } else {
                crate::http::Response {
                    status: 200,
                    headers: vec![],
                    body: r#"<rss><channel><item><title>[G] A - 01</title><enclosure url="magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"/></item></channel></rss>"#
                        .into(),
                }
            }
        });
        let feed = |n: &str| (feeds::Feed::new(n, feeds::Kind::Rss, &format!("https://{n}.example/?q={{query}}")).unwrap(), None);
        let feeds = Feeds::new(vec![feed("a"), feed("b")]);
        let (found, notes) = search_all(&http, &feeds, &work("A", "", "2026-01-01"));
        assert_eq!(found.len(), 1);
        assert_eq!(notes.len(), 2);
        assert!(notes.iter().any(|n| n.site == "b" && n.error.as_deref().is_some_and(|e| e.contains("503"))));
        assert!(http.requests().iter().all(|r| r.method == crate::http::Method::Get));
        // no feed added: nothing is asked
        let http = crate::http::Recorder::new(|_| panic!("asked"));
        assert_eq!(search_all(&http, &Feeds::default(), &work("A", "", "2026-01-01")), (vec![], vec![]));
    }
}
