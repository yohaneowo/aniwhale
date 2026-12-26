//! Danmaku: identify a video by dandanplay's file hash, fetch its comments,
//! turn them into an ASS file that mpv draws with libass over the video
//! (prototype report §2, option (c)).
//!
//! The source is an interface ([`DanmakuSource`]). The app asks the
//! website's danmaku proxy with the member's device token ([`site`], phase
//! 2A fix 2); it holds no danmaku credentials itself.
//!
//! What leaves the machine for one video: its file name (without folder and
//! extension), the MD5 of its first 16 MiB and its size. Never the video.

pub mod ass;
pub mod site;

use anyhow::Result;
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::Path;

/// dandanplay hashes the first 16 MiB (16 × 1024 × 1024 bytes).
pub const HASH_BYTES: u64 = 16 * 1024 * 1024;

/// MD5 of the first 16 MiB of a stream (or all of it if shorter), lower-case hex.
pub fn hash_reader(r: impl Read) -> std::io::Result<String> {
    let mut r = r.take(HASH_BYTES);
    let mut h = Md5::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

pub fn hash_bytes(b: &[u8]) -> String {
    hash_reader(&b[..b.len().min(HASH_BYTES as usize)]).expect("in memory")
}

/// (hash, size) of a file on disk. Reads 16 MiB at most.
pub fn hash_file(path: &Path) -> std::io::Result<(String, u64)> {
    let size = std::fs::metadata(path)?.len();
    Ok((hash_reader(std::fs::File::open(path)?)?, size))
}

/// The file name dandanplay wants: no folder, no extension.
pub fn match_name(file_name: &str) -> String {
    Path::new(file_name).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatchQuery {
    /// without folder and extension
    pub file_name: String,
    pub file_hash: String,
    pub file_size: u64,
    /// seconds, 0 = unknown
    pub duration: u32,
    /// the Bangumi subject id of the episode's work and the episode number,
    /// only when both are known (never guessed); sent to the site's proxy
    /// only, which tries the work's name and the episode when the file name
    /// is not matched
    #[serde(default)]
    pub bangumi_episode: Option<(u64, u32)>,
}

/// An episode id: text from the proxy; a number an older version stored is
/// read as its text.
fn id_text<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    match serde_json::Value::deserialize(d)? {
        serde_json::Value::String(s) => Ok(s),
        serde_json::Value::Number(n) => Ok(n.to_string()),
        _ => Err(serde::de::Error::custom("episode id")),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatchCandidate {
    #[serde(deserialize_with = "id_text")]
    pub episode_id: String,
    pub anime_title: String,
    pub episode_title: String,
    /// seconds the comments should be delayed (negative = earlier)
    pub shift: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatchAnswer {
    /// the hash is linked to one episode by a person (dandanplay: take it)
    pub is_matched: bool,
    pub candidates: Vec<MatchCandidate>,
    /// which source behind the proxy answered (its episode ids mean nothing to another)
    #[serde(default)]
    pub provider: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Scroll,
    Top,
    Bottom,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Comment {
    /// seconds into the episode
    pub time: f64,
    pub mode: Mode,
    /// 0xRRGGBB
    pub color: u32,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SourceStatus {
    Ready {
        name: String,
    },
    /// e.g. a build without credentials: the UI says 「未設定」
    NotConfigured {
        reason: String,
    },
}

/// Where danmaku come from. Implementations must never send more than the
/// three facts of [`MatchQuery`] about a video.
pub trait DanmakuSource: Send + Sync {
    /// short id stored with each match ("site"; the proxy's own source is
    /// added after a colon, "site:dandanplay")
    fn id(&self) -> &'static str;
    fn status(&self) -> SourceStatus;
    fn match_file(&self, q: &MatchQuery) -> Result<MatchAnswer>;
    fn comments(&self, episode_id: &str) -> Result<Vec<Comment>>;
    /// A proxy may serve several providers whose episode IDs overlap.
    fn comments_for(&self, episode_id: &str, _provider: Option<&str>) -> Result<Vec<Comment>> {
        self.comments(episode_id)
    }
}

#[derive(Debug)]
struct ProviderChanged;

impl std::fmt::Display for ProviderChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("彈幕來源已更換，請重新比對")
    }
}

impl std::error::Error for ProviderChanged {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Decision {
    /// load at once
    Load { index: usize },
    /// candidates for the owner to pick from
    Confirm,
    /// nothing found
    Nothing,
}

/// Per video (prototype rule): one exact match is loaded unless the file
/// name's episode number disagrees with the episode's title; anything else
/// waits for the owner.
pub fn decide(file_name: &str, a: &MatchAnswer) -> Decision {
    if a.candidates.is_empty() {
        return Decision::Nothing;
    }
    if a.is_matched && a.candidates.len() == 1 {
        let file_ep = match crate::parse::parse(file_name).ep {
            crate::parse::Ep::One(n) => Some(n),
            _ => crate::library::episode_of(file_name),
        };
        let title_ep = first_number(&a.candidates[0].episode_title);
        return if file_ep.is_none() || title_ep.is_none() || file_ep == title_ep { Decision::Load { index: 0 } } else { Decision::Confirm };
    }
    Decision::Confirm
}

fn first_number(s: &str) -> Option<u32> {
    let mut num = String::new();
    for c in s.chars() {
        if c.is_ascii_digit() {
            num.push(c);
        } else if !num.is_empty() {
            break;
        }
    }
    num.parse().ok()
}

/// Comments cached in the `cache` table this long (dandanplay asks clients
/// to cache; 2–6 h is their suggestion for most shows).
pub const COMMENTS_TTL_HOURS: i64 = 6;

pub fn comments_cache_key(source: &str, episode_id: &str) -> String {
    format!("danmaku:{source}:{episode_id}")
}

/// Comments of an episode (`source` as stored with its match), from the cache when fresh enough.
pub fn comments_cached(db: &crate::db::Db, src: &dyn DanmakuSource, source: &str, episode_id: &str) -> Result<Vec<Comment>> {
    let key = comments_cache_key(source, episode_id);
    if let Some((v, at)) = db.cache_get(&key)? {
        let fresh = chrono::DateTime::parse_from_rfc3339(&at).is_ok_and(|t| chrono::Utc::now().signed_duration_since(t).num_hours() < COMMENTS_TTL_HOURS);
        if fresh {
            if let Ok(c) = serde_json::from_str(&v) {
                return Ok(c);
            }
        }
    }
    let provider = source.split_once(':').map(|(_, provider)| provider);
    let c = src.comments_for(episode_id, provider)?;
    db.cache_put(&key, &serde_json::to_string(&c)?)?;
    Ok(c)
}

/// What [`prepare`] found for one video.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Prepared {
    pub media_key: String,
    pub state: crate::media::DanmakuState,
    /// the ASS file to load (only when matched), written by [`write_ass`]
    pub ass: Option<std::path::PathBuf>,
    /// its content
    #[serde(skip)]
    pub ass_text: Option<String>,
    /// secondary-sub-delay for mpv: the source's shift plus the owner's offset
    pub delay: f64,
    /// Keep the two inputs even when a write session prevents saving the match.
    #[serde(skip)]
    pub shift: f64,
    #[serde(skip)]
    pub offset: f64,
    pub enabled: bool,
    pub shown: usize,
    pub dropped: usize,
    pub note: Option<String>,
}

/// 「沒有」(the source found nothing) is asked again after this long
/// (owner 2026-11-29: about an hour; was 24 h). The proxy or dandanplay may
/// learn the file in the meantime; once an hour is still far from a needless
/// call per play.
pub const NONE_RECHECK_MINUTES: i64 = 60;

/// 「待確認」(candidates wait for the owner) is asked again after this long:
/// unchanged at 24 h. Unlike 「沒有」, the owner already has something to do
/// (pick one, which is never asked again), and asking again would change
/// the list under them; a candidate turning into an exact match on
/// dandanplay takes days, not hours. A request that asks more (below) or
/// 「重新比對」 asks at once anyway.
pub const CONFIRM_RECHECK_HOURS: i64 = 24;

/// The shape of the match request the app sends (`POST /api/danmaku/match`):
/// 1 = the file (name, hash, size, duration) and, when both are known, the
/// work's Bangumi id and the episode. Raised whenever the app starts to
/// send something new, so every 「沒有」/「待確認」 an older request got is
/// asked again at once. A row with no record (from before this was kept)
/// counts as version 0.
pub const QUERY_VERSION: u32 = 1;

/// What one match request carried beyond the file's key (its hash and
/// size, which are the row's key). Kept per video next to its danmaku row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sent {
    pub v: u32,
    pub file_name: String,
    /// seconds, 0 = not sent
    pub duration: u32,
    pub bangumi_id: Option<u64>,
    pub episode: Option<u32>,
}

impl MatchQuery {
    /// The Bangumi id and the episode as they go to the proxy: both, and a
    /// real id (> 0), or neither.
    pub fn bangumi_sent(&self) -> Option<(u64, u32)> {
        self.bangumi_episode.filter(|(b, _)| *b > 0)
    }

    /// What this request sends ([`Sent`]).
    pub fn sent(&self) -> Sent {
        let b = self.bangumi_sent();
        Sent { v: QUERY_VERSION, file_name: self.file_name.clone(), duration: self.duration.min(86_400), bangumi_id: b.map(|b| b.0), episode: b.map(|b| b.1) }
    }
}

/// Does `now` ask something `before` did not? A newer (or other) request
/// shape, something `before` did not carry (e.g. the Bangumi id), or a
/// value that differs. Sending less than before (the same file played
/// without its work) does not: the answer kept came from the fuller request.
pub fn asks_more(before: Option<&Sent>, now: &Sent) -> bool {
    let Some(b) = before else { return true };
    let more = |n: Option<u64>, b: Option<u64>| n.is_some() && n != b;
    b.v != now.v
        || b.file_name != now.file_name
        || (now.duration > 0 && now.duration != b.duration)
        || more(now.bangumi_id, b.bangumi_id)
        || more(now.episode.map(u64::from), b.episode.map(u64::from))
}

fn sent_key(media_key: &str) -> String {
    format!("danmaku-sent:{media_key}")
}

/// What the last match request for a video carried (`None`: never kept,
/// e.g. a row an older version wrote).
pub fn last_sent(db: &crate::db::Db, media_key: &str) -> Result<Option<Sent>> {
    Ok(db.cache_get(&sent_key(media_key))?.and_then(|(v, _)| serde_json::from_str(&v).ok()))
}

/// How [`prepare_with`] treats a kept 「沒有」/「待確認」.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// a play: ask only when the kept answer is too old or the request asks more
    IfNeeded,
    /// 「重新比對」: ask now, whatever is kept
    Now,
}

/// One video's danmaku: reuse a stored match (or ask the source once),
/// fetch the comments (cached), render the ASS file for `out_dir` ([`write_ass`] writes it).
/// Background work: a store write refused during a Trakt write session is
/// skipped, the danmaku still load.
pub fn prepare(db: &crate::db::Db, src: &dyn DanmakuSource, q: &MatchQuery, style: &ass::Style, out_dir: &Path) -> Result<Prepared> {
    prepare_with(db, src, q, style, out_dir, Ask::IfNeeded)
}

/// Is a kept row still the answer (no need to ask the source)? A match is
/// kept (its comments have their own cache); 「沒有」 for
/// [`NONE_RECHECK_MINUTES`], 「待確認」 for [`CONFIRM_RECHECK_HOURS`], and
/// only while this request asks nothing the last one did not ([`asks_more`]);
/// an error never.
pub fn still_known(r: &crate::media::DanmakuRow, last: Option<&Sent>, q: &MatchQuery, now: chrono::DateTime<chrono::Utc>) -> bool {
    use crate::media::DanmakuState;
    let age = |r: &crate::media::DanmakuRow| chrono::DateTime::parse_from_rfc3339(&r.updated_at).ok().map(|t| now.signed_duration_since(t).num_minutes());
    match r.state {
        DanmakuState::Matched => true,
        DanmakuState::Error => false,
        DanmakuState::None => !asks_more(last, &q.sent()) && age(r).is_some_and(|m| m < NONE_RECHECK_MINUTES),
        DanmakuState::Confirm => !asks_more(last, &q.sent()) && age(r).is_some_and(|m| m < CONFIRM_RECHECK_HOURS * 60),
    }
}

/// [`prepare`], or with [`Ask::Now`] 「重新比對」: the source is asked
/// whatever is kept. A forced ask that fails leaves the kept row as it was.
pub fn prepare_with(db: &crate::db::Db, src: &dyn DanmakuSource, q: &MatchQuery, style: &ass::Style, out_dir: &Path, ask: Ask) -> Result<Prepared> {
    use crate::media::{self, DanmakuState};
    let key = media::media_key(&q.file_hash, q.file_size);
    let mut row = media::danmaku(db, &key)?;
    // a match from another source (an older version's) is asked again
    let ours = |r: &media::DanmakuRow| r.source == src.id() || r.source.starts_with(&format!("{}:", src.id()));
    let last = last_sent(db, &key)?;
    let known = ask == Ask::IfNeeded && row.as_ref().is_some_and(|r| ours(r) && still_known(r, last.as_ref(), q, chrono::Utc::now()));
    let mut fetched = None;
    let mut persisted = true;
    if !known {
        let answer = src.match_file(q);
        if let Err(e) = &answer {
            if site::is_disabled(e) || ask == Ask::Now {
                // the proxy is off or there is no token: nothing about this
                // video to keep; a 「重新比對」 that failed keeps what was there
                return Err(answer.unwrap_err());
            }
        }
        let source = match answer.as_ref().ok().and_then(|a| a.provider.clone()) {
            Some(p) => format!("{}:{p}", src.id()),
            None => src.id().to_string(),
        };
        let (state, episode, candidates, error) = match &answer {
            Ok(a) => match decide(&q.file_name, a) {
                Decision::Load { index } => {
                    let c = &a.candidates[index];
                    (DanmakuState::Matched, Some((c.episode_id.as_str(), c.anime_title.as_str(), c.episode_title.as_str(), c.shift)), serde_json::to_value(&a.candidates)?, None)
                }
                Decision::Confirm => (DanmakuState::Confirm, None, serde_json::to_value(&a.candidates)?, None),
                Decision::Nothing => (DanmakuState::None, None, serde_json::json!([]), None),
            },
            Err(e) => (DanmakuState::Error, None, serde_json::json!([]), Some(format!("{e:#}"))),
        };
        // A forced recheck replaces a selection only after its comments
        // are available. Never hold the write transaction across the GET.
        if let (Ask::Now, Some((ep, ..))) = (ask, episode) {
            fetched = Some(comments_cached(db, src, &source, ep)?);
        }
        let saved = db.immediate(|| {
            media::save_danmaku_match(db, &key, &q.file_name, &source, state, episode, &candidates, error.as_deref())?;
            db.cache_put(&sent_key(&key), &serde_json::to_string(&q.sent())?)?;
            media::danmaku(db, &key)
        });
        row = match saved {
            Ok(r) => r,
            Err(e) if ask == Ask::IfNeeded && crate::db::is_busy(&e) => {
                persisted = false;
                Some(media::DanmakuRow {
                    media_key: key.clone(),
                    file_name: q.file_name.clone(),
                    source,
                    state,
                    episode_id: episode.map(|e| e.0.to_string()),
                    anime_title: episode.map(|e| e.1.to_string()).unwrap_or_default(),
                    episode_title: episode.map(|e| e.2.to_string()).unwrap_or_default(),
                    candidates,
                    shift_sec: episode.map(|e| e.3).unwrap_or(0.0),
                    offset_sec: row.as_ref().map_or(0.0, |r| r.offset_sec),
                    enabled: row.as_ref().is_none_or(|r| r.enabled),
                    comment_count: None,
                    error,
                    updated_at: crate::db::now(),
                })
            }
            Err(e) => return Err(e),
        };
        answer?;
    }
    let r = row.expect("set above");
    let mut p = Prepared {
        media_key: key.clone(),
        state: r.state,
        ass: None,
        ass_text: None,
        delay: crate::player::danmaku_delay(r.shift_sec, r.offset_sec),
        shift: r.shift_sec,
        offset: r.offset_sec,
        enabled: r.enabled,
        shown: 0,
        dropped: 0,
        note: None,
    };
    let (DanmakuState::Matched, Some(ep)) = (r.state, r.episode_id.as_deref()) else { return Ok(p) };
    let comments = match fetched {
        Some(c) => c,
        None => match comments_cached(db, src, &r.source, ep) {
            Err(e) if known && e.is::<ProviderChanged>() => return prepare_with(db, src, q, style, out_dir, Ask::Now),
            result => result?,
        },
    };
    if persisted {
        let _ = media::set_matched_count(db, &key, &r.source, ep, comments.len() as u32);
    }
    let rendered = ass::render(&comments, style);
    let file = out_dir.join(format!("{}.ass", key.replace(':', "-")));
    p.ass_text = Some(rendered.ass);
    p.shown = rendered.shown;
    p.dropped = rendered.dropped;
    if comments.is_empty() {
        p.note = Some("這一集還沒有彈幕".into());
    }
    p.ass = Some(file);
    Ok(p)
}

/// 「重新比對」 is counted once per video in this long: a second press
/// within it asks nothing.
pub const RECHECK_GAP_SECS: u64 = 10;

/// Which videos were re-matched when ([`RECHECK_GAP_SECS`]).
#[derive(Default)]
pub struct RecheckGate(std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>);

impl RecheckGate {
    /// May video `key` be re-matched at `now`? Yes once per [`RECHECK_GAP_SECS`]
    /// (the press is counted then); otherwise how many seconds to wait.
    pub fn take(&self, key: &str, now: std::time::Instant) -> std::result::Result<(), u64> {
        let gap = std::time::Duration::from_secs(RECHECK_GAP_SECS);
        let mut m = self.0.lock().unwrap();
        m.retain(|_, t| now.saturating_duration_since(*t) < gap);
        if let Some(t) = m.get(key) {
            // seconds left, rounded up
            let left = gap - now.saturating_duration_since(*t);
            return Err(left.as_secs() + u64::from(left.subsec_nanos() > 0));
        }
        m.insert(key.to_string(), now);
        Ok(())
    }
}

/// Write the ASS file [`prepare`] made (the app does this under the media
/// admission: no file is written while a Trakt write session runs, H08).
pub fn write_ass(p: &Prepared) -> Result<()> {
    if let (Some(file), Some(text)) = (&p.ass, &p.ass_text) {
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(file, text)?;
    }
    Ok(())
}

/// The owner picked one of the candidates for a video.
pub fn pick(db: &crate::db::Db, media_key: &str, episode_id: &str) -> Result<()> {
    use crate::media::{self, DanmakuState};
    let r = media::danmaku(db, media_key)?.ok_or_else(|| anyhow::anyhow!("這個影片還沒有彈幕資料"))?;
    let cands: Vec<MatchCandidate> = serde_json::from_value(r.candidates.clone()).unwrap_or_default();
    let c = cands.iter().find(|c| c.episode_id == episode_id).ok_or_else(|| anyhow::anyhow!("不是候選之一"))?;
    media::save_danmaku_match(
        db,
        media_key,
        &r.file_name,
        &r.source,
        DanmakuState::Matched,
        Some((c.episode_id.as_str(), &c.anime_title, &c.episode_title, c.shift)),
        &r.candidates,
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_is_md5_of_the_first_16_mib() {
        assert_eq!(hash_bytes(b""), "d41d8cd98f00b204e9800998ecf8427e");
        let small: Vec<u8> = (0..256u32).map(|b| b as u8).cycle().take(256_000).collect();
        assert_eq!(hash_bytes(&small), "1da708a75e25110b1341d16814feb52d");
        // more than 16 MiB: only the first 16 MiB count
        let mut big = vec![7u8; HASH_BYTES as usize];
        let head = hash_bytes(&big);
        big.extend_from_slice(b"tail that must not matter");
        assert_eq!(hash_reader(&big[..]).unwrap(), head);
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("[G] A - 01 [1080p].mkv");
        std::fs::write(&f, &big).unwrap();
        assert_eq!(hash_file(&f).unwrap(), (head, big.len() as u64));
        assert_eq!(match_name(&f.file_name().unwrap().to_string_lossy()), "[G] A - 01 [1080p]");
    }

    fn cand(id: i64, title: &str) -> MatchCandidate {
        MatchCandidate { episode_id: id.to_string(), anime_title: "A".into(), episode_title: title.into(), shift: 0.0 }
    }

    fn answer(is_matched: bool, candidates: Vec<MatchCandidate>) -> MatchAnswer {
        MatchAnswer { is_matched, candidates, provider: None }
    }

    #[test]
    fn an_older_numeric_episode_id_is_read_as_text() {
        let c: MatchCandidate = serde_json::from_value(serde_json::json!({"episode_id": 123, "anime_title": "A", "episode_title": "e", "shift": 0.0})).unwrap();
        assert_eq!(c.episode_id, "123");
    }

    #[test]
    fn decide_like_the_prototype() {
        let one = |t: &str| answer(true, vec![cand(1, t)]);
        assert_eq!(decide("[LoliHouse] Foo - 08 [1080p]", &one("第8话 xxx")), Decision::Load { index: 0 });
        assert_eq!(decide("[LoliHouse] Foo - 08 [1080p]", &one("第9话")), Decision::Confirm, "episode numbers disagree");
        assert_eq!(decide("Foo", &one("第9话")), Decision::Load { index: 0 }, "no number in the file name");
        assert_eq!(decide("08", &one("第8话")), Decision::Load { index: 0 }, "a plain file name's number counts");
        let several = answer(false, vec![cand(1, "第1话"), cand(2, "第1话")]);
        assert_eq!(decide("x - 01", &several), Decision::Confirm);
        let fuzzy = answer(false, vec![cand(1, "第1话")]);
        assert_eq!(decide("x - 01", &fuzzy), Decision::Confirm, "not an exact match: the owner decides");
        assert_eq!(decide("x", &answer(false, vec![])), Decision::Nothing);
    }

    struct Counting(std::sync::atomic::AtomicUsize);
    impl DanmakuSource for Counting {
        fn id(&self) -> &'static str {
            "count"
        }
        fn status(&self) -> SourceStatus {
            SourceStatus::Ready { name: "c".into() }
        }
        fn match_file(&self, _: &MatchQuery) -> Result<MatchAnswer> {
            unreachable!()
        }
        fn comments(&self, _: &str) -> Result<Vec<Comment>> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(vec![Comment { time: 1.0, mode: Mode::Scroll, color: 0xffffff, text: "hi".into() }])
        }
    }

    /// A scripted source: answers and counts calls.
    struct Scripted {
        answer: MatchAnswer,
        matches: std::sync::atomic::AtomicUsize,
        fetches: std::sync::atomic::AtomicUsize,
    }
    impl DanmakuSource for Scripted {
        fn id(&self) -> &'static str {
            "scripted"
        }
        fn status(&self) -> SourceStatus {
            SourceStatus::Ready { name: "s".into() }
        }
        fn match_file(&self, _: &MatchQuery) -> Result<MatchAnswer> {
            self.matches.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(self.answer.clone())
        }
        fn comments(&self, _: &str) -> Result<Vec<Comment>> {
            self.fetches.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok((0..30).map(|i| Comment { time: i as f64, mode: Mode::Scroll, color: 0xffffff, text: format!("c{i}") }).collect())
        }
    }

    fn scripted(answer: MatchAnswer) -> Scripted {
        Scripted { answer, matches: Default::default(), fetches: Default::default() }
    }

    fn q(name: &str) -> MatchQuery {
        MatchQuery { file_name: name.into(), file_hash: "ABCDEF".into(), file_size: 99, duration: 0, bangumi_episode: None }
    }

    #[test]
    fn prepare_matches_once_then_reuses_the_match() {
        use std::sync::atomic::Ordering::SeqCst;
        let db = crate::db::Db::open_in_memory().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let mut c = cand(77, "第1话");
        c.shift = -2.0;
        let src = scripted(answer(true, vec![c]));
        let p = prepare(&db, &src, &q("[G] A - 01 [1080p]"), &ass::Style::default(), tmp.path()).unwrap();
        assert_eq!(p.state, crate::media::DanmakuState::Matched);
        assert_eq!(p.media_key, "abcdef:99");
        assert_eq!(p.delay, -2.0);
        let ass_file = p.ass.clone().unwrap();
        assert!(ass_file.starts_with(tmp.path()));
        assert!(!ass_file.exists(), "nothing written until the app says so");
        write_ass(&p).unwrap();
        assert!(std::fs::read_to_string(&ass_file).unwrap().contains("Dialogue:"));
        assert_eq!(p.shown, 30);
        // the owner moves the danmaku 1.5 s later; the next play reuses the match
        crate::media::set_danmaku_offset(&db, "abcdef:99", 1.5).unwrap();
        let p2 = prepare(&db, &src, &q("[G] A - 01 [1080p]"), &ass::Style::default(), tmp.path()).unwrap();
        assert_eq!(p2.delay, -0.5);
        assert_eq!(src.matches.load(SeqCst), 1, "matched once");
        assert_eq!(src.fetches.load(SeqCst), 1, "comments from the cache the second time");
        assert_eq!(crate::media::danmaku(&db, "abcdef:99").unwrap().unwrap().comment_count, Some(30));
    }

    #[test]
    fn candidates_wait_for_the_owner_and_nothing_is_not_asked_again() {
        use std::sync::atomic::Ordering::SeqCst;
        let db = crate::db::Db::open_in_memory().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let src = scripted(answer(false, vec![cand(1, "第1话"), cand(2, "第1话")]));
        let p = prepare(&db, &src, &q("A - 01"), &ass::Style::default(), tmp.path()).unwrap();
        assert_eq!(p.state, crate::media::DanmakuState::Confirm);
        assert!(p.ass.is_none(), "nothing loaded until the owner picks");
        prepare(&db, &src, &q("A - 01"), &ass::Style::default(), tmp.path()).unwrap();
        assert_eq!(src.matches.load(SeqCst), 1, "not asked again right away");
        assert!(pick(&db, "abcdef:99", "3").is_err(), "only a candidate can be picked");
        pick(&db, "abcdef:99", "2").unwrap();
        let p = prepare(&db, &src, &q("A - 01"), &ass::Style::default(), tmp.path()).unwrap();
        assert_eq!(p.state, crate::media::DanmakuState::Matched);
        assert!(p.ass.is_some());
        let none = scripted(answer(false, vec![]));
        let db2 = crate::db::Db::open_in_memory().unwrap();
        let p = prepare(&db2, &none, &q("x"), &ass::Style::default(), tmp.path()).unwrap();
        assert_eq!(p.state, crate::media::DanmakuState::None);
    }

    /// A source whose answer can change, and fail.
    struct Changing {
        answer: std::sync::Mutex<std::result::Result<MatchAnswer, String>>,
        asked: std::sync::Mutex<Vec<MatchQuery>>,
    }
    impl Changing {
        fn new(a: MatchAnswer) -> Changing {
            Changing { answer: std::sync::Mutex::new(Ok(a)), asked: Default::default() }
        }
        fn asked(&self) -> usize {
            self.asked.lock().unwrap().len()
        }
        fn answers(&self, a: MatchAnswer) {
            *self.answer.lock().unwrap() = Ok(a);
        }
    }
    impl DanmakuSource for Changing {
        fn id(&self) -> &'static str {
            "site"
        }
        fn status(&self) -> SourceStatus {
            SourceStatus::Ready { name: "s".into() }
        }
        fn match_file(&self, q: &MatchQuery) -> Result<MatchAnswer> {
            self.asked.lock().unwrap().push(q.clone());
            self.answer.lock().unwrap().clone().map_err(|e| anyhow::anyhow!(e))
        }
        fn comments(&self, _: &str) -> Result<Vec<Comment>> {
            Ok(vec![Comment { time: 1.0, mode: Mode::Scroll, color: 0xffffff, text: "hi".into() }])
        }
    }

    fn with_bgm(name: &str, bgm: u64, ep: u32) -> MatchQuery {
        MatchQuery { bangumi_episode: Some((bgm, ep)), ..q(name) }
    }

    /// Moves the video's row back in time: last written `minutes` ago.
    fn age(db: &crate::db::Db, minutes: i64) {
        let t = (chrono::Utc::now() - chrono::Duration::minutes(minutes)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        db.conn.execute("UPDATE danmaku SET updated_at = ?1 WHERE media_key = 'abcdef:99'", [t]).unwrap();
    }

    fn go(db: &crate::db::Db, src: &dyn DanmakuSource, q: &MatchQuery) -> Prepared {
        let tmp = tempfile::tempdir().unwrap();
        prepare(db, src, q, &ass::Style::default(), tmp.path()).unwrap()
    }

    /// Owner 2026-11-29 (1): a 「沒有」 an older version got without the
    /// Bangumi id blocked the new request for 24 h. A request that sends
    /// more than the last one, or something else, is asked at once.
    #[test]
    fn a_request_that_asks_more_is_asked_at_once() {
        use crate::media::DanmakuState;
        let db = crate::db::Db::open_in_memory().unwrap();
        // 「沒有」 just now, from a version that kept no record of what it sent
        crate::media::save_danmaku_match(&db, "abcdef:99", "A - 05", "site:dandanplay", DanmakuState::None, None, &serde_json::json!([]), None).unwrap();
        let src = Changing::new(answer(true, vec![cand(5, "第5话")]));
        let p = go(&db, &src, &with_bgm("A - 05", 400602, 5));
        assert_eq!(src.asked(), 1, "the old 「沒有」 did not carry the Bangumi id: asked at once");
        assert_eq!(p.state, DanmakuState::Matched);
        assert_eq!(src.asked.lock().unwrap()[0].bangumi_episode, Some((400602, 5)));

        // a 「沒有」 from a request without the work, then the work is known
        let db = crate::db::Db::open_in_memory().unwrap();
        let src = Changing::new(answer(false, vec![]));
        assert_eq!(go(&db, &src, &q("A - 05")).state, DanmakuState::None);
        go(&db, &src, &q("A - 05"));
        assert_eq!(src.asked(), 1, "the same request: not asked again");
        go(&db, &src, &with_bgm("A - 05", 400602, 5));
        assert_eq!(src.asked(), 2, "now with the Bangumi id: asked at once");
        go(&db, &src, &with_bgm("A - 05", 400602, 5));
        go(&db, &src, &q("A - 05"));
        assert_eq!(src.asked(), 2, "the same again, or less than the last one: not asked");
        go(&db, &src, &with_bgm("A - 05", 400602, 6));
        assert_eq!(src.asked(), 3, "another episode");
        go(&db, &src, &with_bgm("A - 05", 7, 6));
        assert_eq!(src.asked(), 4, "another work");
        go(&db, &src, &with_bgm("A - 05 v2", 7, 6));
        assert_eq!(src.asked(), 5, "another file name");
        // 待確認 too
        src.answers(answer(false, vec![cand(1, "第6话"), cand(2, "第6话")]));
        assert_eq!(go(&db, &src, &with_bgm("A - 05 v2", 7, 7)).state, DanmakuState::Confirm);
        assert_eq!(src.asked(), 6);
        go(&db, &src, &with_bgm("A - 05 v2", 7, 7));
        assert_eq!(src.asked(), 6, "待確認, the same request: not asked");
        go(&db, &src, &with_bgm("A - 05 v2", 8, 7));
        assert_eq!(src.asked(), 7, "待確認, another work: asked at once");
    }

    /// (1) What a request sent is kept with the row it answered and compared
    /// with the next one; a newer request shape asks again.
    #[test]
    fn what_was_sent_is_kept_and_compared() {
        let db = crate::db::Db::open_in_memory().unwrap();
        let src = Changing::new(answer(false, vec![]));
        go(&db, &src, &with_bgm("A - 05 v2", 8, 7));
        let mut s = last_sent(&db, "abcdef:99").unwrap().unwrap();
        assert_eq!(s, Sent { v: QUERY_VERSION, file_name: "A - 05 v2".into(), duration: 0, bangumi_id: Some(8), episode: Some(7) });
        s.v = QUERY_VERSION - 1;
        assert!(asks_more(Some(&s), &with_bgm("A - 05 v2", 8, 7).sent()));
        assert!(!asks_more(Some(&with_bgm("A - 05 v2", 8, 7).sent()), &with_bgm("A - 05 v2", 8, 7).sent()));
        assert!(asks_more(None, &q("x").sent()), "nothing kept: asked");
        assert!(!asks_more(Some(&with_bgm("x", 0, 3).sent()), &q("x").sent()), "an id of 0 is never sent");
    }

    /// Owner 2026-11-29 (2): 「沒有」 is asked again after about an hour
    /// (was 24 h); 「待確認」 stays 24 h; a match is never asked again.
    #[test]
    fn nothing_is_asked_again_after_an_hour() {
        use crate::media::DanmakuState;
        let db = crate::db::Db::open_in_memory().unwrap();
        let src = Changing::new(answer(false, vec![]));
        assert_eq!(go(&db, &src, &q("A - 05")).state, DanmakuState::None);
        age(&db, 59);
        go(&db, &src, &q("A - 05"));
        assert_eq!(src.asked(), 1, "59 minutes: not yet");
        age(&db, 61);
        crate::media::set_danmaku_enabled(&db, "abcdef:99", false).unwrap();
        crate::media::set_danmaku_offset(&db, "abcdef:99", 1.0).unwrap();
        go(&db, &src, &q("A - 05"));
        assert_eq!(src.asked(), 2, "61 minutes: asked again");
        // 待確認: 24 h
        src.answers(answer(false, vec![cand(1, "第5话"), cand(2, "第5话")]));
        age(&db, 61);
        assert_eq!(go(&db, &src, &q("A - 05")).state, DanmakuState::Confirm);
        assert_eq!(src.asked(), 3);
        age(&db, 23 * 60);
        go(&db, &src, &q("A - 05"));
        assert_eq!(src.asked(), 3, "待確認, 23 h: not yet");
        age(&db, 25 * 60);
        crate::media::set_danmaku_enabled(&db, "abcdef:99", true).unwrap();
        go(&db, &src, &q("A - 05"));
        assert_eq!(src.asked(), 4, "待確認, 25 h: asked again");
        // a match: kept however old, whatever is sent
        src.answers(answer(true, vec![cand(5, "第5话")]));
        age(&db, 25 * 60);
        assert_eq!(go(&db, &src, &q("A - 05")).state, DanmakuState::Matched);
        age(&db, 1000 * 60);
        go(&db, &src, &with_bgm("A - 05", 9, 5));
        assert_eq!(src.asked(), 5, "matched once, never asked again");
    }

    /// Owner 2026-11-29 (3): 「重新比對」 asks at once whatever is kept; a
    /// failed one leaves the kept row as it was.
    #[test]
    fn recheck_asks_at_once_and_a_failed_one_keeps_the_row() {
        use crate::media::DanmakuState;
        let db = crate::db::Db::open_in_memory().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let src = Changing::new(answer(false, vec![]));
        let now = |q: &MatchQuery| prepare_with(&db, &src, q, &ass::Style::default(), tmp.path(), Ask::Now);
        assert_eq!(go(&db, &src, &q("A - 05")).state, DanmakuState::None);
        assert_eq!(now(&q("A - 05")).unwrap().state, DanmakuState::None);
        assert_eq!(src.asked(), 2, "the 「沒有」 a moment ago does not stop it");
        src.answers(answer(false, vec![cand(1, "第5话"), cand(2, "第5话")]));
        assert_eq!(now(&q("A - 05")).unwrap().state, DanmakuState::Confirm);
        src.answers(answer(true, vec![cand(5, "第5话")]));
        let p = now(&q("A - 05")).unwrap();
        assert_eq!(src.asked(), 4, "nor the 待確認");
        assert_eq!(p.state, DanmakuState::Matched);
        assert!(p.ass.is_some());
        *src.answer.lock().unwrap() = Err("network down".into());
        assert!(now(&q("A - 05")).is_err());
        let r = crate::media::danmaku(&db, "abcdef:99").unwrap().unwrap();
        assert_eq!((r.state, r.episode_id.as_deref()), (DanmakuState::Matched, Some("5")), "the match is kept");
    }

    #[test]
    fn a_guarded_refresh_uses_the_new_match_and_keeps_preferences() {
        use crate::media;
        let db = crate::db::Db::open_in_memory().unwrap();
        let src = Changing::new(answer(false, vec![]));
        let key = go(&db, &src, &q("A")).media_key;
        media::set_danmaku_offset(&db, &key, 2.0).unwrap();
        media::set_danmaku_enabled(&db, &key, false).unwrap();
        let before = media::danmaku(&db, &key).unwrap();
        let sent = last_sent(&db, &key).unwrap();
        let mut c = cand(7, "7");
        c.shift = -0.5;
        src.answers(answer(true, vec![c]));
        db.conn.execute("INSERT INTO write_session(id, plan_id, account_id, started_at) VALUES (1, 1, 'a', 'n')", []).unwrap();
        let p = go(&db, &src, &with_bgm("A", 8, 7));
        assert_eq!(p.state, media::DanmakuState::Matched);
        assert_eq!((p.enabled, p.delay, p.shown), (false, 1.5, 1));
        assert_eq!(media::danmaku(&db, &key).unwrap(), before);
        assert_eq!(last_sent(&db, &key).unwrap(), sent);
    }

    #[test]
    fn a_failed_request_record_rolls_back_the_match_and_reports_the_error() {
        let db = crate::db::Db::open_in_memory().unwrap();
        db.conn
            .execute_batch("CREATE TEMP TRIGGER reject_sent BEFORE INSERT ON cache WHEN NEW.key LIKE 'danmaku-sent:%' BEGIN SELECT RAISE(ABORT, 'cannot save request'); END;")
            .unwrap();
        let src = Changing::new(answer(false, vec![]));
        let e = prepare(&db, &src, &q("A"), &Default::default(), Path::new(".")).unwrap_err();
        assert!(format!("{e:#}").contains("cannot save request"));
        assert!(crate::media::danmaku(&db, "abcdef:99").unwrap().is_none());
    }

    #[test]
    fn a_failed_comment_fetch_keeps_the_previous_match_and_request() {
        use crate::http::{json_response, Recorder};
        use std::sync::Arc;
        let db = crate::db::Db::open_in_memory().unwrap();
        let key = go(&db, &Changing::new(answer(true, vec![cand(5, "5")])), &q("A")).media_key;
        let before = crate::media::danmaku(&db, &key).unwrap();
        let sent = last_sent(&db, &key).unwrap();
        let http = Arc::new(Recorder::new(|req| {
            if req.url.ends_with("/match") {
                json_response(200, serde_json::json!({"matches":[{"episodeId":"6"}],"isMatched":true}))
            } else {
                json_response(502, serde_json::json!({}))
            }
        }));
        let secrets = Arc::new(crate::secrets::MemoryStore::default());
        site::store_token(secrets.as_ref(), site::DEFAULT_BASE, "ydt_0123456789abcdefghijklmnopqrstuvwxyzABCDEFG").unwrap();
        let proxy = site::SiteProxy::new(http.clone(), secrets, site::DEFAULT_BASE);
        assert!(prepare_with(&db, &proxy, &with_bgm("A", 7, 6), &Default::default(), Path::new("."), Ask::Now).is_err());
        assert_eq!(http.requests().len(), 2);
        assert_eq!(crate::media::danmaku(&db, &key).unwrap(), before);
        assert_eq!(last_sent(&db, &key).unwrap(), sent);
    }

    /// Owner 2026-11-29 (3): pressing 「重新比對」 again within 10 s counts once.
    #[test]
    fn recheck_counts_once_in_ten_seconds() {
        use std::time::{Duration, Instant};
        let g = RecheckGate::default();
        let t = Instant::now();
        assert_eq!(g.take("a", t), Ok(()));
        assert_eq!(g.take("a", t + Duration::from_millis(300)), Err(10));
        assert_eq!(g.take("a", t + Duration::from_secs(9)), Err(1));
        assert_eq!(g.take("b", t + Duration::from_secs(1)), Ok(()), "another video");
        assert_eq!(g.take("a", t + Duration::from_secs(10)), Ok(()), "10 s later: counted again");
        assert_eq!(g.take("a", t + Duration::from_secs(15)), Err(5));
    }

    /// Without a device token, or while the proxy is off: 「彈幕未啟用」,
    /// and nothing is stored for the video (it is asked again later).
    #[test]
    fn danmaku_off_is_not_an_error_of_the_video() {
        let db = crate::db::Db::open_in_memory().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let http = std::sync::Arc::new(crate::http::Recorder::new(|_| crate::http::json_response(503, serde_json::json!({"error": "disabled"}))));
        let secrets = std::sync::Arc::new(crate::secrets::MemoryStore::default());
        let proxy = site::SiteProxy::new(http.clone(), secrets.clone(), "https://x.test");
        let e = prepare(&db, &proxy, &q("x"), &ass::Style::default(), tmp.path()).unwrap_err();
        assert!(site::is_disabled(&e) && e.to_string().contains(site::OFF), "{e:#}");
        assert!(http.requests().is_empty(), "no token: nothing sent");
        site::store_token(secrets.as_ref(), "https://x.test", "ydt_0123456789abcdefghijklmnopqrstuvwxyzABCDEFG").unwrap();
        let e = prepare(&db, &proxy, &q("x"), &ass::Style::default(), tmp.path()).unwrap_err();
        assert!(site::is_disabled(&e), "503 disabled: {e:#}");
        assert_eq!(http.requests().len(), 1);
        assert!(crate::media::danmaku(&db, "abcdef:99").unwrap().is_none(), "nothing kept for the video");
    }

    #[test]
    fn comments_are_cached() {
        let db = crate::db::Db::open_in_memory().unwrap();
        let src = Counting(Default::default());
        assert_eq!(comments_cached(&db, &src, "count", "5").unwrap().len(), 1);
        assert_eq!(comments_cached(&db, &src, "count", "5").unwrap().len(), 1);
        assert_eq!(src.0.load(std::sync::atomic::Ordering::SeqCst), 1, "the second time from the cache");
        comments_cached(&db, &src, "count", "6").unwrap();
        assert_eq!(src.0.load(std::sync::atomic::Ordering::SeqCst), 2);
    }
}
