//! The source feeds the user added in 設定. The app comes with none: which
//! site is searched, and whether the user may use what it lists, is the
//! user's choice.
//!
//! * `rss`: a search feed's address with `{query}` where the search words go.
//! * `torznab`: the address an indexer manager (Jackett, Prowlarr) shows for
//!   one indexer; the app adds `/api?t=search&q=…`.
//!
//! A key typed into its field is kept in Windows Credential Manager, never in SQLite: links
//! that carry it are stored with a stand-in ([`hide_key`]) and get it back
//! only in the request itself ([`Feeds::fetch_url`]).

use crate::db::Db;
use crate::secrets::SecretStore;
use anyhow::{bail, Context, Result};
use rand::RngCore;
use serde::{Deserialize, Serialize};

/// Cached searches ([`crate::db::Db::cache_put`]): dropped when the feeds change.
pub const CACHE_PREFIX: &str = "feed-search:";
/// Where versions with built-in sites kept theirs: never read, dropped.
pub const OLD_CACHE_PREFIX: &str = "sources:";
/// Setting: the feeds, as JSON (no keys in it).
pub const S_SOURCE_FEEDS: &str = "source_feeds";
/// Where the search words go in an `rss` address.
pub const QUERY: &str = "{query}";
/// Where the API key goes in an `rss` address, if the site wants one there.
pub const APIKEY: &str = "{apikey}";
pub const MAX_FEEDS: usize = 20;
const MAX_NAME: usize = 40;
const MAX_URL: usize = 1000;
/// A shorter key could be part of a link by chance and be hidden there.
const MIN_KEY: usize = 8;
const MAX_KEY: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Rss,
    Torznab,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Feed {
    /// 8 hex characters, given when it is added
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub url: String,
}

pub(crate) fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

/// `scheme://host:port`, for the two schemes a feed may have.
fn origin(u: &url::Url) -> Option<String> {
    if !matches!(u.scheme(), "http" | "https") {
        return None;
    }
    Some(format!("{}://{}:{}", u.scheme(), u.host_str()?.to_ascii_lowercase(), u.port_or_known_default()?))
}

/// What stands for the search words and the key while an address is checked.
const WORDS_HERE: &str = "WORDSHERE";
const KEY_HERE: &str = "KEYHERE";

/// The address with something harmless in its two places.
fn probe(url: &str) -> Option<url::Url> {
    url::Url::parse(&url.replace(QUERY, WORDS_HERE).replace(APIKEY, KEY_HERE)).ok()
}

/// The part of an address that looks like a key typed into it. The address
/// is stored and shown, so a key goes in its own field ([`APIKEY`] in its
/// place). A parameter by its name, any part by its look ([`random_look`]).
/// A help, not a promise: a short or an all-letter one is not recognised,
/// and the form says so.
fn key_in(u: &url::Url) -> Option<String> {
    const NAMES: &[&str] = &["auth", "hash", "pass", "passwd", "password", "pwd", "session", "sessionid", "sid", "sig", "sign", "signature", "torrent_pass"];
    const ENDS: &[&str] = &["key", "token", "secret", "passkey"];
    let looks = |s: &str| !s.contains(WORDS_HERE) && !s.contains(KEY_HERE) && random_look(s);
    for (name, value) in u.query_pairs() {
        let n = name.to_ascii_lowercase();
        let named = NAMES.contains(&n.as_str()) || ENDS.iter().any(|e| n.ends_with(e));
        if looks(&value) || looks(&name) || (named && !value.is_empty() && value != KEY_HERE && value != WORDS_HERE) {
            // the name itself may be the key: not repeated then
            return Some(if looks(&name) || name.chars().count() > 20 { "參數".into() } else { name.into_owned() });
        }
    }
    u.path_segments()?.any(looks).then(|| "路徑".to_string())
}

/// 16 or more letters and digits that are not words, years or dates: a UUID,
/// hex, base64 with its `=` (a `+` in a query reads as a space), one with capitals inside and digits, or several
/// pieces between `-`, `_` and the like that mix letters and digits.
fn random_look(s: &str) -> bool {
    let bare: String = s.chars().filter(|c| *c != '-').collect();
    let hex = |s: &str| s.chars().all(|c| c.is_ascii_hexdigit()) && s.chars().any(|c| c.is_ascii_digit());
    let uuid = bare.len() == 32 && hex(&bare);
    let inner_capitals = s.as_bytes().windows(2).filter(|w| w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase()).count();
    let one_piece = s.len() >= 16 && s.chars().all(|c| c.is_ascii_alphanumeric());
    if uuid || (one_piece && (hex(s) || (inner_capitals >= 2 && s.chars().any(|c| c.is_ascii_digit())))) {
        return true;
    }
    if s.len() >= 16 && s.ends_with('=') && s.trim_end_matches('=').chars().all(|c| c.is_ascii_alphanumeric() || "+/-_ ".contains(c)) {
        return true;
    }
    let piece = |p: &str| {
        let digits = p.chars().filter(char::is_ascii_digit).count();
        if (digits > 0 && digits < p.len()) || digits >= 16 {
            (p.len(), digits)
        } else {
            (0, 0)
        }
    };
    if !s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.~=+/".contains(c)) {
        return false;
    }
    let (len, digits) = s.split(|c: char| !c.is_ascii_alphanumeric()).map(piece).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    len >= 16 && digits >= 2
}

/// How many bytes of `text` spell `key` from its start: each character as it
/// is or percent-encoded, once or more, in either case.
fn spelled(text: &[u8], key: &[u8]) -> Option<usize> {
    if text.starts_with(key) {
        return Some(key.len());
    }
    let mut at = 0;
    for c in key {
        let rest = &text[at..];
        let encoded = || {
            let mut j = 1;
            loop {
                let hex = std::str::from_utf8(rest.get(j..j + 2)?).ok()?;
                if u8::from_str_radix(hex, 16).ok()? == *c {
                    return Some(j + 2);
                }
                if hex != "25" {
                    return None;
                }
                j += 2;
            }
        };
        at += match rest.first()? {
            b'%' => encoded().or((*c == b'%').then_some(1))?,
            b if b == c => 1,
            _ => return None,
        };
    }
    Some(at)
}

/// This machine or the home network, where plain http is usual (Jackett and
/// Prowlarr have no certificate there). Addresses only, and `localhost`: a
/// name could be anywhere.
fn is_home(u: &url::Url) -> bool {
    match u.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback() || ip.is_private(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback() || (ip.segments()[0] & 0xfe00) == 0xfc00,
        None => false,
    }
}

impl Feed {
    /// A feed as the user typed it, checked.
    pub fn new(name: &str, kind: Kind, url: &str) -> Result<Feed> {
        let (name, url) = (name.trim(), url.trim());
        if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
            bail!("來源要有名稱（最多 {MAX_NAME} 個字）");
        }
        if url.len() > MAX_URL {
            bail!("網址太長");
        }
        let authority = url.split_once("://").map(|(_, r)| r.split(['/', '?', '#']).next().unwrap_or("")).unwrap_or("");
        if authority.contains('{') {
            bail!("{QUERY} 和 {APIKEY} 只能放在網址的路徑或參數裡，不能放在主機名稱裡");
        }
        match kind {
            Kind::Rss if url.matches(QUERY).count() != 1 => bail!("RSS 的網址要有一個 {QUERY}，放在搜尋文字的位置"),
            Kind::Torznab if url.contains('?') || url.contains('{') => {
                bail!("Torznab 的網址只要到 torznab（或索引器編號）為止，不要帶 ? 後面的參數；API key 填在另一格")
            }
            _ => {}
        }
        let u = probe(url).filter(|u| origin(u).is_some()).context("網址要是 https://…")?;
        if u.scheme() == "http" && !is_home(&u) {
            bail!("http 只能用在這台電腦或家裡的區域網路（例如 http://127.0.0.1:9117）；其他網站要用 https");
        }
        if !u.username().is_empty() || u.password().is_some() || u.fragment().is_some() {
            bail!("網址裡不能有帳號密碼或 #");
        }
        if let Some(part) = key_in(&u) {
            match kind {
                Kind::Rss => bail!("網址的「{part}」看起來是 API key。網址會存進資料庫並顯示出來，所以請把那一段換成 {APIKEY}，key 另外填在會出現的格子裡"),
                Kind::Torznab => bail!("網址的「{part}」看起來是 API key。Torznab 的 key 要填在另一格，不能放在網址裡"),
            }
        }
        let mut b = [0u8; 4];
        rand::thread_rng().fill_bytes(&mut b);
        Ok(Feed { id: b.iter().map(|b| format!("{b:02x}")).collect(), name: name.into(), kind, url: url.into() })
    }

    /// The Credential Manager entry of its API key.
    pub fn secret_name(&self) -> String {
        format!("source_feed_key@{}", self.id)
    }

    pub fn origin(&self) -> Option<String> {
        origin(&probe(&self.url)?)
    }

    /// The search request's address, with the key in it: for the request
    /// only, never shown or stored.
    pub fn search_url(&self, query: &str, key: Option<&str>) -> Result<String> {
        match self.kind {
            Kind::Rss => {
                let with_key = match (self.url.contains(APIKEY), key) {
                    (true, None) => bail!("這個來源的網址要用 API key，但沒有存"),
                    (true, Some(k)) => self.url.replace(APIKEY, &enc(k)),
                    (false, _) => self.url.clone(),
                };
                let mut words = enc(query);
                if with_key.split('?').next().is_some_and(|path| path.contains(QUERY)) {
                    words = words.replace('+', "%20");
                }
                Ok(with_key.replace(QUERY, &words))
            }
            Kind::Torznab => {
                let base = self.url.trim_end_matches('/');
                let api = if base.ends_with("/api") { "" } else { "/api" };
                let key = key.map(|k| format!("&apikey={}", enc(k))).unwrap_or_default();
                Ok(format!("{base}{api}?t=search&q={}{key}", enc(query)))
            }
        }
    }

    /// Is `link` on this feed's own site (scheme, host and port)?
    pub fn owns(&self, link: &str) -> bool {
        url::Url::parse(link).ok().and_then(|u| origin(&u)).is_some_and(|o| Some(o) == self.origin())
    }

    /// What stands for this feed's key in a stored link.
    fn stand_in(&self) -> String {
        format!("{{apikey:{}}}", self.id)
    }

    /// `text` without the key, however it is encoded there: a stored link
    /// gets it back from its feed.
    pub fn hide_key(&self, text: &str, key: Option<&str>) -> String {
        let Some(key) = key.filter(|k| !k.is_empty()) else { return text.to_string() };
        let (bytes, mut out, mut from, mut at) = (text.as_bytes(), String::new(), 0, 0);
        while at < bytes.len() {
            match spelled(&bytes[at..], key.as_bytes()) {
                // a key is ASCII ([`check_key`]): both ends are between characters
                Some(n) => {
                    out.push_str(&text[from..at]);
                    out.push_str(&self.stand_in());
                    at += n;
                    from = at;
                }
                None => at += 1,
            }
        }
        out.push_str(&text[from..]);
        out
    }
}

/// A key as it may be stored. `Ok(None)`: none given.
pub fn check_key(key: &str) -> Result<Option<String>> {
    let k = key.trim();
    if k.is_empty() {
        return Ok(None);
    }
    if !(MIN_KEY..=MAX_KEY).contains(&k.len()) || !k.chars().all(|c| c.is_ascii_graphic()) {
        bail!("API key 要是 {MIN_KEY} 到 {MAX_KEY} 個英數或符號，中間沒有空白");
    }
    Ok(Some(k.to_string()))
}

/// The feeds saved now, with their keys: one search or one download.
#[derive(Default)]
pub struct Feeds(Vec<(Feed, Option<String>)>);

impl Feeds {
    pub fn new(feeds: Vec<(Feed, Option<String>)>) -> Feeds {
        Feeds(feeds)
    }

    pub fn load(db: &Db, secrets: &dyn SecretStore) -> Result<Feeds> {
        list(db)?.into_iter().map(|f| secrets.get(&f.secret_name()).map(|k| (f, k))).collect::<Result<Vec<_>>>().map(Feeds)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Feed, Option<&str>)> {
        self.0.iter().map(|(f, k)| (f, k.as_deref()))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Cache what a search of these feeds found, unless the list was changed
    /// while it ran: the change emptied the cache, and a removed feed's
    /// results must not come back (review 2, M1).
    pub fn keep_found(&self, db: &Db, key: &str, found: &str) -> Result<bool> {
        let _one = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
        if !list(db)?.iter().eq(self.0.iter().map(|(f, _)| f)) {
            return Ok(false);
        }
        db.cache_put(key, found).map(|_| true)
    }

    /// The address to fetch a stored .torrent link from: only a link on a
    /// saved feed's own site, with that feed's key put back.
    pub fn fetch_url(&self, link: &str) -> Option<String> {
        self.0.iter().find_map(|(f, key)| {
            let s = f.stand_in();
            let whole = match (link.contains("{apikey:"), key) {
                (false, _) => link.to_string(),
                (true, Some(k)) if link.contains(&s) => link.replace(&s, &enc(k)),
                _ => return None,
            };
            (!whole.contains("{apikey:") && f.owns(&whole)).then_some(whole)
        })
    }
}

/// The feeds, in the order they were added.
pub fn list(db: &Db) -> Result<Vec<Feed>> {
    match db.setting(S_SOURCE_FEEDS)? {
        Some(s) => serde_json::from_str(&s).context("來源的設定讀不懂"),
        None => Ok(vec![]),
    }
}

/// One change of the list at a time: it is read, changed and written whole.
static CHANGING: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn add(db: &Db, secrets: &dyn SecretStore, name: &str, kind: Kind, url: &str, key: &str) -> Result<Feed> {
    let feed = Feed::new(name, kind, url)?;
    let key = check_key(key)?;
    if feed.url.contains(APIKEY) && key.is_none() {
        bail!("網址裡有 {APIKEY}，要填 API key");
    }
    if kind == Kind::Rss && key.is_some() && !feed.url.contains(APIKEY) {
        bail!("RSS 的網址裡沒有 {APIKEY}，這個 key 用不到：把 {APIKEY} 放在網址要 key 的位置，或不要填 key");
    }
    let _one = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
    let mut all = list(db)?;
    if all.len() >= MAX_FEEDS {
        bail!("最多 {MAX_FEEDS} 個來源");
    }
    if all.iter().any(|f| f.name == feed.name) {
        bail!("已經有叫「{}」的來源", feed.name);
    }
    if let Some(k) = &key {
        secrets.set(&feed.secret_name(), k)?;
    }
    all.push(feed.clone());
    let saved = save(db, &all);
    if saved.is_err() && key.is_some() {
        let _ = secrets.delete(&feed.secret_name());
    }
    saved.map(|()| feed)
}

pub fn remove(db: &Db, secrets: &dyn SecretStore, id: &str) -> Result<()> {
    let _one = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
    let mut all = list(db)?;
    let Some(at) = all.iter().position(|f| f.id == id) else { bail!("沒有這個來源") };
    let feed = all.remove(at);
    // the key first: a failure leaves the feed listed, to be removed again
    let key = secrets.get(&feed.secret_name())?;
    if key.is_some() {
        secrets.delete(&feed.secret_name())?;
    }
    let saved = save(db, &all);
    if let (Err(_), Some(k)) = (&saved, key) {
        // still listed: with its key, as before
        let _ = secrets.set(&feed.secret_name(), &k);
    }
    saved
}

fn save(db: &Db, all: &[Feed]) -> Result<()> {
    let all = serde_json::to_string(all)?;
    db.immediate(|| {
        db.set_setting(S_SOURCE_FEEDS, &all)?;
        db.cache_delete_prefix(OLD_CACHE_PREFIX)?;
        db.cache_delete_prefix(CACHE_PREFIX).map(|_| ())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::MemoryStore;

    const KEY: &str = "k3y/with+odd=chars";

    fn rss(url: &str) -> Result<Feed> {
        Feed::new("A", Kind::Rss, url)
    }
    fn torznab(url: &str) -> Result<Feed> {
        Feed::new("A", Kind::Torznab, url)
    }

    #[test]
    fn addresses_a_feed_may_have() {
        for ok in ["https://feed.example/rss?q={query}", "https://feed.example/s/{query}/rss", "http://127.0.0.1:8080/rss?q={query}", "http://192.168.1.5/rss?q={query}&k={apikey}"]
        {
            rss(ok).unwrap_or_else(|e| panic!("{ok}: {e}"));
        }
        for bad in [
            "https://feed.example/rss",                     // nowhere to put the words
            "https://feed.example/rss?q={query}&r={query}", // twice
            "http://feed.example/rss?q={query}",            // plain http to the internet
            "http://nas.local/rss?q={query}",               // a name could be anywhere
            "https://{query}.example/rss",                  // the words would choose the host
            "https://{apikey}.example/rss?q={query}",
            "https://me:pw@feed.example/rss?q={query}",
            "https://feed.example/rss?q={query}#x",
            "file:///C:/x?q={query}",
            "ftp://127.0.0.1/{query}",
            "feed.example/{query}",
        ] {
            assert!(rss(bad).is_err(), "{bad}");
        }
        torznab("http://127.0.0.1:9117/api/v2.0/indexers/x/results/torznab/").unwrap();
        assert!(torznab("http://127.0.0.1:9696/1/api?apikey=secret").is_err(), "a key pasted in the address would be stored");
        assert!(Feed::new("  ", Kind::Torznab, "https://feed.example/1").is_err());
    }

    /// Review H1: the address is stored and shown, so none with a key in it.
    #[test]
    fn a_key_typed_into_the_address_is_refused() {
        for bad in [
            "https://feed.example/rss?q={query}&apikey=abc",
            "https://feed.example/rss?q={query}&Token=1234",
            "https://feed.example/rss?q={query}&rsskey=x",
            "https://feed.example/rss?q={query}&torrent_pass=short",
            "https://feed.example/rss?q={query}&r=0123456789abcdef0123",
            "https://feed.example/rss?0123456789abcdef0123&q={query}",
            "https://feed.example/rss/0123456789abcdef0123/{query}",
            "https://feed.example/rss?q={query}&u=a1b2c3d4-0000-4000-8000-1234567890ab",
            "https://feed.example/rss?q={query}&r=65970386-2153-4636-8632-8151e7c385be",
            "https://feed.example/rss?q={query}&r=abcdefabcdefabc1",
            "https://feed.example/rss?q={query}&r=oZgSWmKmARCOryBuKlu7jQ==",
            "https://feed.example/rss?q={query}&r=oZgSWm+ARCOryBu/luxjQ==",
            "https://feed.example/oZgSWmKmARCOryBuKlujQ7/rss?q={query}",
        ] {
            let e = rss(bad).unwrap_err().to_string();
            assert!(e.contains("看起來是 API key") && !e.contains("0123456789") && !e.contains("a1b2"), "{bad}: {e}");
        }
        assert!(torznab("https://feed.example/0123456789abcdef0123/torznab").is_err());
        for ok in [
            "https://feed.example/rss?q={query}&apikey={apikey}",
            "https://feed.example/{apikey}/rss?q={query}",
            "https://feed.example/topics/rss/rss.xml?keyword={query}&sort_id=2",
            "https://feed.example/RSS/Search?searchstr={query}",
            "https://feed.example/?page=rss&q={query}&c=1_2&f=0",
            "https://feed.example/anime-releases-2024-winter/rss?q={query}&from=2024-01-01&to=2024-12-31",
            "https://feed.example/rss?q={query}&filter=1080p-hevc-10bit",
        ] {
            rss(ok).unwrap_or_else(|e| panic!("{ok}: {e}"));
        }
        for ok in ["http://127.0.0.1:9117/api/v2.0/indexers/some-long-tracker-name-2024/results/torznab", "http://192.168.1.5:9696/12/api"] {
            torznab(ok).unwrap_or_else(|e| panic!("{ok}: {e}"));
        }
        let (db, secrets) = (Db::open_in_memory().unwrap(), MemoryStore::default());
        assert!(add(&db, &secrets, "A", Kind::Rss, "https://feed.example/rss?q={query}&token=0123456789abcdef", "").is_err());
        assert_eq!(db.setting(S_SOURCE_FEEDS).unwrap(), None);
    }

    /// Review H2: however the feed's answer spells it.
    #[test]
    fn the_key_is_hidden_in_every_spelling() {
        let f = torznab("http://127.0.0.1:9117/a").unwrap();
        let s = f.stand_in();
        for (text, want) in [
            (format!("[G] 葬送 {KEY} - 01"), format!("[G] 葬送 {s} - 01")),
            (format!("?k={}&x", enc(KEY)), format!("?k={s}&x")),
            (format!("?k={}&x", enc(KEY).to_lowercase()), format!("?k={s}&x")),
            (format!("?k={}&x", enc(&enc(KEY))), format!("?k={s}&x")),
            ("k3y%2Fwith+odd%3dchars".into(), s.clone()),
            (format!("{KEY}{KEY}"), format!("{s}{s}")),
            ("k3y/with+odd=char 葬 100%".into(), "k3y/with+odd=char 葬 100%".into()),
        ] {
            assert_eq!(f.hide_key(&text, Some(KEY)), want);
        }
        let percent = "a%25b%c9";
        assert_eq!(f.hide_key(&format!("{percent} {}", enc(percent)), Some(percent)), format!("{s} {s}"));
    }

    /// Review 2, M1: a search still running when its feed is removed.
    #[test]
    fn a_search_that_ends_after_a_change_is_not_kept() {
        let (db, secrets) = (Db::open_in_memory().unwrap(), MemoryStore::default());
        let a = add(&db, &secrets, "A", Kind::Rss, "https://feed.example/1?q={query}", "").unwrap();
        let searched = Feeds::load(&db, &secrets).unwrap();
        assert!(searched.keep_found(&db, "feed-search:1", "x").unwrap());
        assert!(db.cache_get("feed-search:1").unwrap().is_some());
        remove(&db, &secrets, &a.id).unwrap();
        assert!(!searched.keep_found(&db, "feed-search:1", "x").unwrap());
        assert!(db.cache_get("feed-search:1").unwrap().is_none());
    }

    /// Review M3: a change that can't be saved leaves the feed and its key.
    #[test]
    fn a_change_not_saved_changes_nothing() {
        let (db, secrets) = (Db::open_in_memory().unwrap(), MemoryStore::default());
        let a = add(&db, &secrets, "A", Kind::Torznab, "https://feed.example/1", KEY).unwrap();
        db.cache_put("sources:1", "old").unwrap();
        db.conn.execute_batch("CREATE TRIGGER no BEFORE DELETE ON cache BEGIN SELECT RAISE(ABORT, 'no'); END").unwrap();
        assert!(remove(&db, &secrets, &a.id).is_err());
        assert!(add(&db, &secrets, "B", Kind::Torznab, "https://feed.example/2", KEY).is_err());
        assert_eq!(list(&db).unwrap(), vec![a.clone()]);
        assert_eq!(secrets.keys().unwrap(), vec![a.secret_name()]);
        db.conn.execute_batch("DROP TRIGGER no").unwrap();
        remove(&db, &secrets, &a.id).unwrap();
        assert!(db.cache_get("sources:1").unwrap().is_none(), "what the built-in sites found is gone too");
    }

    #[test]
    fn search_addresses() {
        let path = rss("https://feed.example/s/{query}/rss?c=2").unwrap();
        assert_eq!(path.search_url("A B+C/D", None).unwrap(), "https://feed.example/s/A%20B%2BC%2FD/rss?c=2");
        let f = rss("https://feed.example/rss?q={query}&k={apikey}&c=2").unwrap();
        assert_eq!(f.search_url("葬送 A&B", Some(KEY)).unwrap(), "https://feed.example/rss?q=%E8%91%AC%E9%80%81+A%26B&k=k3y%2Fwith%2Bodd%3Dchars&c=2");
        assert!(f.search_url("A", None).is_err());
        // words that look like a stand-in stay words
        assert!(rss("https://feed.example/rss?q={query}&k={apikey}").unwrap().search_url("{apikey}", Some(KEY)).unwrap().contains("q=%7Bapikey%7D"));
        for (base, want) in [
            ("http://127.0.0.1:9117/x/torznab/", "http://127.0.0.1:9117/x/torznab/api?t=search&q=A+B&apikey=k3y%2Fwith%2Bodd%3Dchars"),
            ("http://127.0.0.1:9696/1/api", "http://127.0.0.1:9696/1/api?t=search&q=A+B&apikey=k3y%2Fwith%2Bodd%3Dchars"),
        ] {
            assert_eq!(torznab(base).unwrap().search_url("A B", Some(KEY)).unwrap(), want);
        }
        assert_eq!(torznab("https://feed.example/1").unwrap().search_url("A", None).unwrap(), "https://feed.example/1/api?t=search&q=A");
    }

    /// The key never reaches the database, and a stored link gets it back
    /// only from its own feed and only for that feed's site.
    #[test]
    fn a_key_lives_in_the_secret_store_only() {
        let (db, secrets) = (Db::open_in_memory().unwrap(), MemoryStore::default());
        let a = add(&db, &secrets, "A", Kind::Torznab, "http://127.0.0.1:9117/a", KEY).unwrap();
        let b = add(&db, &secrets, "B", Kind::Rss, "https://feed.example/rss?q={query}", "").unwrap();
        let saved = db.setting(S_SOURCE_FEEDS).unwrap().unwrap();
        assert!(!saved.contains("k3y") && secrets.get(&a.secret_name()).unwrap().as_deref() == Some(KEY));

        let link = format!("http://127.0.0.1:9117/dl/a/?key={}&path=x", enc(KEY));
        let stored = a.hide_key(&link, Some(KEY));
        assert!(!stored.contains("k3y"), "{stored}");
        let feeds = Feeds::load(&db, &secrets).unwrap();
        assert_eq!(feeds.fetch_url(&stored).as_deref(), Some(link.as_str()));
        // the same stand-in in a link to another site: the key is not sent there
        assert_eq!(feeds.fetch_url(&stored.replace("127.0.0.1:9117", "evil.example")), None);
        assert_eq!(feeds.fetch_url(&stored.replace("127.0.0.1:9117", "127.0.0.1:9118")), None, "another port is another site");
        assert_eq!(feeds.fetch_url(&format!("https://feed.example/x?k={}", a.stand_in())), None, "nor to another feed's site");
        // no key in the link: any saved feed's own site, nothing else
        assert!(feeds.fetch_url("https://feed.example/1.torrent").is_some());
        for no in [
            "http://feed.example/1.torrent",
            "https://other.example/1.torrent",
            "file:///C:/x.torrent",
            "https://feed.example.evil.example/1.torrent",
            "https://feed.example@evil.example/1.torrent",
        ] {
            assert_eq!(feeds.fetch_url(no), None, "{no}");
        }

        remove(&db, &secrets, &a.id).unwrap();
        assert!(secrets.get(&a.secret_name()).unwrap().is_none(), "the key goes with its feed");
        assert_eq!(list(&db).unwrap(), vec![b]);
        assert_eq!(Feeds::load(&db, &secrets).unwrap().fetch_url(&stored), None);
        assert!(remove(&db, &secrets, &a.id).is_err());
    }

    #[test]
    fn what_is_refused_saves_nothing() {
        let (db, secrets) = (Db::open_in_memory().unwrap(), MemoryStore::default());
        assert!(list(&db).unwrap().is_empty(), "the app comes with no source");
        assert!(add(&db, &secrets, "A", Kind::Torznab, "https://feed.example/1", "short").is_err());
        assert!(add(&db, &secrets, "A", Kind::Torznab, "https://feed.example/1", "with a space in it").is_err());
        assert!(add(&db, &secrets, "A", Kind::Rss, "https://feed.example/?q={query}&k={apikey}", "").is_err());
        assert!(add(&db, &secrets, "A", Kind::Rss, "https://feed.example/?q={query}", KEY).is_err(), "a key that would never be used");
        assert!(secrets.keys().unwrap().is_empty() && list(&db).unwrap().is_empty());
        add(&db, &secrets, "A", Kind::Rss, "https://feed.example/?q={query}", "").unwrap();
        assert!(add(&db, &secrets, " A ", Kind::Rss, "https://other.example/?q={query}", "").is_err(), "one name, one feed");
    }
}
