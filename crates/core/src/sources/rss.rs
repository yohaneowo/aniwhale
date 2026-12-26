//! Reading the search feeds the user added ([`super::feeds`]). Read-only:
//! one GET of the search feed; only the title, the link to the torrent and a
//! few facts are kept. Nothing is downloaded here: the torrent link is used
//! only when the user presses play on that release (and BT is on).

use super::feeds::{Feed, Feeds, Kind};
use crate::http::{strip_query, Http, Method, Request, StatusError};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};

pub const USER_AGENT: &str = concat!("anime-desktop/", env!("CARGO_PKG_VERSION"), " (Windows; titles only)");

/// One release as a feed lists it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Release {
    /// the feed's name
    pub site: String,
    pub title: String,
    /// a magnet link, or a .torrent URL on the feed's own site (its API key,
    /// if the link had one, replaced by [`Feed::hide_key`]'s stand-in)
    pub torrent: String,
    /// 40 hex, lower case, when the feed or the link tells
    pub info_hash: Option<String>,
    pub size: Option<u64>,
    pub published: Option<String>,
    /// the release's page on the site
    pub page: Option<String>,
}

/// Of one answer: more than this is not read (review M2). A search for one
/// title has far fewer.
pub const MAX_ITEMS: usize = 300;
const MAX_NODES: u32 = 200_000;
const MAX_TITLE: usize = 500;
const MAX_LINK: usize = 4000;

/// What a search feed answered.
#[derive(Debug, Default)]
pub struct Found {
    pub releases: Vec<Release>,
    /// releases left out: no link the app may use (not a magnet, not on the
    /// feed's own site)
    pub skipped: usize,
}

/// A word that ends in `-` (a work named 「PSYREN -决战游戏-」) is a bad
/// search expression to some sites: those `-` dropped, and a word of only
/// `-` with them. `None`: no such word, or nothing would be left (an empty
/// search would list everything).
fn without_trailing_dashes(query: &str) -> Option<String> {
    if !query.split_whitespace().any(|w| w.ends_with('-')) {
        return None;
    }
    let kept = query.split_whitespace().map(|w| w.trim_end_matches('-')).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    (!kept.is_empty()).then_some(kept)
}

/// GET one search feed. A 400 to a query with a word ending in `-` is asked
/// once more without those `-`. No error names the feed's key.
pub fn search(http: &dyn Http, feed: &Feed, key: Option<&str>, query: &str) -> Result<Found> {
    // the transport's own message can hold the whole address
    let scrub = |e: anyhow::Error| anyhow!("{}", feed.hide_key(&format!("{e:#}"), key));
    let ask = |q: &str| -> Result<(String, crate::http::Response)> {
        let url = feed.search_url(q, key)?;
        let req = Request {
            method: Method::Get,
            url: url.clone(),
            headers: vec![("User-Agent".into(), USER_AGENT.into()), ("Accept".into(), "application/rss+xml, application/xml, text/xml".into())],
            body: None,
        };
        let resp = http.send(&req).map_err(scrub)?;
        Ok((url, resp))
    };
    let (mut url, mut resp) = ask(query)?;
    if resp.status == 400 {
        if let Some(q) = without_trailing_dashes(query) {
            (url, resp) = ask(&q)?;
        }
    }
    if !resp.ok() {
        return Err(scrub(StatusError::new(Method::Get, &url, resp.status).into()));
    }
    parse_feed(feed, key, &resp.body).map_err(|e| scrub(e.context(format!("回應看不懂（{}）", strip_query(&url)))))
}

/// Parse a search feed: plain RSS 2.0 (the torrent as `enclosure`, or as
/// `link`), and the facts the `torrent`, `nyaa` and `torznab` extensions add.
pub fn parse_feed(feed: &Feed, key: Option<&str>, xml: &str) -> Result<Found> {
    let doc = roxmltree::Document::parse_with_options(xml, roxmltree::ParsingOptions { allow_dtd: false, nodes_limit: MAX_NODES }).context("不是合法的 XML")?;
    let root = doc.root_element();
    if root.has_tag_name("error") {
        bail!("來源回報錯誤 {}：{}", root.attribute("code").unwrap_or("-"), root.attribute("description").unwrap_or("沒有說明"));
    }
    let Some(channel) = root.children().find(|n| n.has_tag_name("channel")) else {
        bail!("RSS 沒有 channel");
    };
    let mut out = Found::default();
    for item in channel.children().filter(|n| n.has_tag_name("item")).take(MAX_ITEMS) {
        // by local name: `infoHash` is `nyaa:infoHash`, `size` may be plain or `nyaa:size`
        let child = |parent: roxmltree::Node, name: &str| -> Option<String> {
            parent.children().find(|n| n.tag_name().name() == name).and_then(|n| n.text()).map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
        };
        let text = |name: &str| child(item, name);
        let attr = |name: &str| -> Option<String> {
            item.children()
                .filter(|n| n.tag_name().name() == "attr")
                .find(|n| n.attribute("name").is_some_and(|a| a.eq_ignore_ascii_case(name)))
                .and_then(|n| n.attribute("value"))
                .map(|v| v.trim().to_string())
        };
        let Some(title) = text("title").filter(|t| t.chars().count() <= MAX_TITLE) else { continue };
        let enclosure = item.children().find(|n| n.has_tag_name("enclosure"));
        let link = text("link");
        // plain RSS: `link` is the release's page unless it says it is the torrent
        let link_is_torrent = |l: &str| l.starts_with("magnet:?") || feed.kind == Kind::Torznab || url::Url::parse(l).is_ok_and(|u| u.path().ends_with(".torrent"));
        let offered = [attr("magneturl"), enclosure.and_then(|n| n.attribute("url")).map(String::from), link.clone().filter(|l| link_is_torrent(l))];
        let Some(torrent) = offered.iter().flatten().filter(|l| l.len() <= MAX_LINK).find_map(|l| accepted_link(feed, l)) else {
            out.skipped += 1;
            continue;
        };
        let info_hash = attr("infohash").or_else(|| text("infoHash")).and_then(|h| normalize_hash(&h)).or_else(|| info_hash_of(&torrent));
        let extension = item.children().find(|n| n.tag_name().name() == "torrent");
        let number = |s: Option<String>| s.and_then(|s| s.parse::<u64>().ok()).filter(|n| *n > 0);
        let size = number(extension.and_then(|t| child(t, "contentLength"))).or_else(|| number(attr("size"))).or_else(|| number(text("size")));
        // a feed that does not know the size writes 0 or 1 here
        let size = size.or_else(|| number(enclosure.and_then(|n| n.attribute("length")).map(String::from)).filter(|n| *n > 1024));
        let published = text("pubDate").or_else(|| extension.and_then(|t| child(t, "pubDate"))).filter(|p| p.len() <= 100);
        let page = text("comments").or(link.filter(|l| !link_is_torrent(l))).filter(|p| p.len() <= MAX_LINK && (p.starts_with("https://") || p.starts_with("http://")));
        out.releases.push(Release {
            site: feed.name.clone(),
            // stored and shown: no field with the key, wherever the site put it (review H2)
            title: feed.hide_key(&title, key),
            torrent: feed.hide_key(&torrent, key),
            info_hash,
            size,
            published: published.map(|p| feed.hide_key(&p, key)),
            page: page.map(|p| feed.hide_key(&p, key)),
        });
    }
    Ok(out)
}

/// A .torrent is never bigger than this.
pub const MAX_TORRENT_BYTES: u64 = 8 * 1024 * 1024;

/// What a .torrent link gave.
#[derive(Debug, PartialEq, Eq)]
pub enum Fetched {
    Torrent(Vec<u8>),
    /// the site sent the app on to a magnet link (indexer managers do)
    Magnet(String),
}

pub fn is_magnet(link: &str) -> bool {
    link.starts_with("magnet:?") && info_hash_of(link).is_some()
}

/// A release link the app may use: a magnet with an info hash, or a link on
/// the site of a feed that is saved now.
pub fn link_ok(feeds: &Feeds, link: &str) -> bool {
    is_magnet(link) || feeds.fetch_url(link).is_some()
}

/// Fetch a release's .torrent (only when the user pressed play and BT is
/// on). Only from the site of a feed that is saved now, no redirect followed
/// (one to a magnet link is taken as that link), at most 8 MiB, and it must
/// look like a torrent (a bencoded dictionary).
pub fn download_torrent(feeds: &Feeds, link: &str) -> Result<Fetched> {
    use std::io::Read;
    let Some(url) = feeds.fetch_url(link) else {
        bail!("這個種子檔的網站不在你加的來源裡，不下載（到「設定 → BT 與選源」加回那個來源再試）");
    };
    let agent = ureq::AgentBuilder::new().timeout_connect(std::time::Duration::from_secs(15)).timeout(std::time::Duration::from_secs(60)).redirects(0).build();
    let resp = match agent.get(&url).set("User-Agent", USER_AGENT).call() {
        Ok(r) => r,
        // the stored link, not the address asked: that one holds the key
        Err(ureq::Error::Status(s, _)) => return Err(StatusError::new(Method::Get, link, s).into()),
        Err(e) => bail!("下載種子檔失敗：{}", e.kind()),
    };
    if (300..400).contains(&resp.status()) {
        return match resp.header("Location").filter(|l| is_magnet(l)) {
            Some(l) => Ok(Fetched::Magnet(l.to_string())),
            None => bail!("來源把種子檔轉到別的網址，不下載"),
        };
    }
    let mut buf = vec![];
    resp.into_reader().take(MAX_TORRENT_BYTES + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > MAX_TORRENT_BYTES {
        bail!("種子檔太大");
    }
    if !looks_like_torrent(&buf) {
        bail!("下載到的不是種子檔");
    }
    Ok(Fetched::Torrent(buf))
}

pub fn looks_like_torrent(b: &[u8]) -> bool {
    b.first() == Some(&b'd') && b.windows(6).any(|w| w == b"4:info")
}

/// Only a magnet link, or a link on the feed's own site.
fn accepted_link(feed: &Feed, raw: &str) -> Option<String> {
    let raw = raw.trim();
    if is_magnet(raw) {
        return Some(raw.to_string());
    }
    // a feed cannot name a stand-in itself (it would be given a key)
    (feed.owns(raw) && !raw.contains("{apikey")).then(|| raw.to_string())
}

/// The info hash a magnet link, or a .torrent URL named by it, carries (40 hex).
pub fn info_hash_of(link: &str) -> Option<String> {
    if let Some(q) = link.strip_prefix("magnet:?") {
        for (k, v) in url::form_urlencoded::parse(q.as_bytes()) {
            if k == "xt" && !v.starts_with("urn:btmh:") {
                let h = v.strip_prefix("urn:btih:")?;
                return normalize_hash(h);
            }
        }
        return None;
    }
    let u = url::Url::parse(link).ok()?;
    let last = u.path_segments()?.next_back()?;
    normalize_hash(last.strip_suffix(".torrent")?)
}

fn normalize_hash(h: &str) -> Option<String> {
    if h.len() == 40 && h.chars().all(|c| c.is_ascii_hexdigit()) {
        return Some(h.to_ascii_lowercase());
    }
    if h.len() == 32 {
        let bytes = base32_decode(h)?;
        if bytes.len() == 20 {
            return Some(bytes.iter().map(|b| format!("{b:02x}")).collect());
        }
    }
    None
}

/// RFC 4648 base32 without padding (BitTorrent's 32-character info hash).
fn base32_decode(s: &str) -> Option<Vec<u8>> {
    let mut bits: u64 = 0;
    let mut n = 0;
    let mut out = vec![];
    for c in s.chars() {
        let v = match c.to_ascii_uppercase() {
            c @ 'A'..='Z' => c as u64 - 'A' as u64,
            c @ '2'..='7' => c as u64 - '2' as u64 + 26,
            _ => return None,
        };
        bits = (bits << 5) | v;
        n += 5;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
            bits &= (1 << n) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{Recorder, Response};

    const HASH: &str = "0123456789abcdef0123456789abcdef01234567";
    const KEY: &str = "indexer/key+0123";

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sources").join(name)).unwrap()
    }
    fn rss() -> Feed {
        Feed::new("站A", Kind::Rss, "https://feed.example/rss?q={query}").unwrap()
    }
    fn torznab() -> Feed {
        Feed::new("管理器", Kind::Torznab, "http://127.0.0.1:9117/idx/torznab").unwrap()
    }
    fn answer(status: u16, body: &str) -> Response {
        Response { status, headers: vec![], body: body.into() }
    }

    #[test]
    fn a_feed_with_torrent_files() {
        let f = parse_feed(&rss(), None, &fixture("rss-torrent.xml")).unwrap();
        assert_eq!((f.releases.len(), f.skipped), (4, 0));
        let a = &f.releases[0];
        assert_eq!(a.site, "站A");
        assert!(a.title.contains("第二季"));
        assert_eq!(a.torrent, "https://feed.example/Download/20260101/1111111111111111111111111111111111111111.torrent");
        assert_eq!(a.info_hash.as_deref(), Some("1111111111111111111111111111111111111111"));
        assert_eq!((a.size, a.published.as_deref()), (Some(734003200), Some("2026-01-20T12:00:00")));
        assert_eq!(a.page.as_deref(), Some("https://feed.example/Episode/1111"));
    }

    #[test]
    fn a_feed_with_magnets_and_one_with_its_own_tags() {
        let f = parse_feed(&rss(), None, &fixture("rss-magnet.xml")).unwrap();
        assert_eq!((f.releases.len(), f.skipped), (3, 0));
        assert!(f.releases[..2].iter().all(|r| r.torrent.starts_with("magnet:?xt=urn:btih:") && r.info_hash.as_deref().map(str::len) == Some(40)));
        assert_eq!(f.releases[0].size, None, "length=\"1\" is not a size");
        // the torrent as `link`, the hash in the feed's own tag
        let own = &f.releases[2];
        assert_eq!((own.torrent.as_str(), own.info_hash.as_deref()), ("https://feed.example/download/3.torrent", Some("3333333333333333333333333333333333333333")));
        assert_eq!(own.page, None);
    }

    /// The key in an indexer manager's links is not kept, and comes back
    /// for the request.
    #[test]
    fn a_torznab_feed() {
        let feed = torznab();
        let f = parse_feed(&feed, Some(KEY), &fixture("torznab.xml")).unwrap();
        assert_eq!((f.releases.len(), f.skipped), (2, 1), "the third is on another site");
        let a = &f.releases[0];
        assert!(!format!("{:?}", f.releases).contains("0123\""), "{:?}", f.releases);
        assert!(!a.torrent.contains("indexer") && a.torrent.starts_with("http://127.0.0.1:9117/dl/idx/?"), "{}", a.torrent);
        assert_eq!((a.size, a.info_hash.as_deref()), (Some(1468006400), Some("4444444444444444444444444444444444444444")));
        assert_eq!(a.page.as_deref(), Some("https://tracker.example/view/4"));
        let feeds = Feeds::new(vec![(feed, Some(KEY.into()))]);
        assert_eq!(feeds.fetch_url(&a.torrent).as_deref(), Some("http://127.0.0.1:9117/dl/idx/?jackett_apikey=indexer%2Fkey%2B0123&path=abc&file=x"));
        assert!(is_magnet(&f.releases[1].torrent), "magneturl comes before the link");
    }

    #[test]
    fn only_magnets_and_the_feeds_own_links_are_kept() {
        let xml = |url: &str| format!(r#"<rss><channel><item><title>[G] A - 01</title><enclosure url="{url}"/></item></channel></rss>"#);
        let keep = |url: &str| parse_feed(&rss(), None, &xml(url)).unwrap().releases.len() == 1;
        assert!(keep("https://feed.example/x.torrent") && keep(&format!("magnet:?xt=urn:btih:{HASH}")));
        for no in [
            "http://feed.example/x.torrent",
            "https://feed.example:8443/x.torrent",
            "https://evil.example/x.torrent",
            "file:///C:/x.torrent",
            "magnet:?dn=no-hash",
            "https://feed.example/x?k={apikey:0a0b0c0d}",
        ] {
            assert!(!keep(no), "{no}");
        }
        assert_eq!(parse_feed(&rss(), None, &xml("https://evil.example/x.torrent")).unwrap().skipped, 1);
        // a release's page is not taken for its torrent
        let page = parse_feed(&rss(), None, "<rss><channel><item><title>A</title><link>https://feed.example/view/1</link></item></channel></rss>").unwrap();
        assert_eq!((page.releases.len(), page.skipped), (0, 1));
        // a DTD is refused (no entity tricks)
        assert!(parse_feed(&rss(), None, r#"<!DOCTYPE x [<!ENTITY a "b">]><rss><channel/></rss>"#).is_err());
        let e = parse_feed(&torznab(), None, r#"<error code="100" description="Invalid API Key"/>"#).unwrap_err();
        assert!(e.to_string().contains("Invalid API Key"), "{e}");
    }

    #[test]
    fn a_feed_that_repeats_the_key_or_never_ends() {
        let item = |title: &str| {
            format!(r#"<item><title>{title}</title><pubDate>{KEY}</pubDate><comments>https://t.example/{KEY}</comments><enclosure url="http://127.0.0.1:9117/dl?k={KEY}"/></item>"#)
        };
        let xml = |items: String| format!("<rss><channel>{items}</channel></rss>");
        let f = parse_feed(&torznab(), Some(KEY), &xml(item(&format!("[{KEY}] A - 01")))).unwrap();
        let stored = serde_json::to_string(&f.releases).unwrap();
        assert!(f.releases.len() == 1 && !stored.contains("indexer") && stored.matches("{apikey:").count() == 4, "{stored}");
        assert_eq!(parse_feed(&torznab(), None, &xml(item("A").repeat(MAX_ITEMS + 50))).unwrap().releases.len(), MAX_ITEMS);
        assert!(parse_feed(&torznab(), None, &xml(item(&"長".repeat(MAX_TITLE + 1)))).unwrap().releases.is_empty());
        assert!(parse_feed(&torznab(), None, &xml("<x/>".repeat(MAX_NODES as usize + 1))).is_err());
    }

    #[test]
    fn hybrid_magnets_use_the_v1_hash_in_either_order() {
        let v1 = format!("xt=urn:btih:{HASH}");
        let v2 = format!("xt=urn:btmh:1220{}", "ab".repeat(32));
        for link in [format!("magnet:?{v1}&{v2}"), format!("magnet:?{v2}&{v1}")] {
            assert!(is_magnet(&link));
            assert_eq!(info_hash_of(&link).as_deref(), Some(HASH));
        }
        assert!(!is_magnet(&format!("magnet:?{v2}")));
    }

    #[test]
    fn hashes_from_links() {
        assert_eq!(info_hash_of(&format!("https://feed.example/Download/20261017/{}.torrent", HASH.to_uppercase())).as_deref(), Some(HASH));
        // base32 → hex (the Tears of Steel hash, encoded)
        let hex = "02767050e0be2fd4db9a2ad6c12416ac806ed6ed";
        let b32 = "AJ3HAUHAXYX5JW42FLLMCJAWVSAG5VXN";
        assert_eq!(info_hash_of(&format!("magnet:?xt=urn:btih:{b32}&dn=x")).as_deref(), Some(hex));
        assert_eq!(info_hash_of(&format!("magnet:?dn=x&xt=urn:btih:{hex}")).as_deref(), Some(hex));
        assert_eq!(info_hash_of("magnet:?xt=urn:btih:nothex"), None);
    }

    #[test]
    fn a_search_is_one_get_of_that_feed() {
        let http = Recorder::new(|_| answer(200, "<rss><channel/></rss>"));
        search(&http, &rss(), None, "葬送的芙莉莲 第二季").unwrap();
        search(&http, &rss(), None, "PSYREN -决战游戏-").unwrap();
        let reqs = http.requests();
        assert_eq!(reqs.len(), 2, "the words as given are taken");
        assert!(reqs.iter().all(|r| r.method == Method::Get && r.body.is_none()));
        assert_eq!(reqs[0].url, "https://feed.example/rss?q=%E8%91%AC%E9%80%81%E7%9A%84%E8%8A%99%E8%8E%89%E8%8E%B2+%E7%AC%AC%E4%BA%8C%E5%AD%A3");
    }

    #[test]
    fn a_400_to_a_trailing_dash_is_asked_once_more_without_it() {
        let http = Recorder::new(|r| if r.url.ends_with('-') { answer(400, "Invalid search expression") } else { answer(200, "<rss><channel/></rss>") });
        search(&http, &rss(), None, "PSYREN -决战游戏-").unwrap();
        assert!(http.requests()[1].url.ends_with("q=PSYREN+-%E5%86%B3%E6%88%98%E6%B8%B8%E6%88%8F"));
        // no such word, or nothing would be left: not asked again
        let http = Recorder::new(|_| answer(400, ""));
        assert!(search(&http, &rss(), None, "Fate-stay night").is_err());
        assert!(search(&http, &rss(), None, "- --").is_err());
        assert_eq!(http.requests().len(), 2);
        assert_eq!(without_trailing_dashes("Re:Zero - 第三季").as_deref(), Some("Re:Zero 第三季"));
        assert_eq!(without_trailing_dashes("A-- B").as_deref(), Some("A B"));
    }

    #[test]
    fn no_error_names_the_key() {
        let in_path = Feed::new("P", Kind::Rss, "https://feed.example/{apikey}/rss?q={query}").unwrap();
        for feed in [torznab(), in_path] {
            for (status, body) in [(403, "no"), (200, "<html"), (200, "<error code=\"100\" description=\"bad indexer/key+0123\"/>")] {
                let http = Recorder::new(move |_| answer(status, body));
                let e = format!("{:#}", search(&http, &feed, Some(KEY), "A").unwrap_err());
                assert!(!e.contains("indexer/key") && !e.contains("indexer%2F"), "{e}");
            }
            // nobody listens there: the transport's own message
            let gone = Feed { url: feed.url.replace("https://feed.example", "http://127.0.0.1:1").replace(":9117", ":1"), ..feed };
            let e = format!("{:#}", search(&crate::http::UreqHttp::default(), &gone, Some(KEY), "A").unwrap_err());
            assert!(!e.contains("indexer/key") && !e.contains("indexer%2F"), "{e}");
        }
    }

    /// One request answered by a server on this machine.
    fn serve(reply: Vec<u8>) -> (String, std::thread::JoinHandle<String>) {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap();
            let _ = s.write_all(&reply);
            String::from_utf8_lossy(&buf[..n]).lines().next().unwrap_or_default().to_string()
        });
        (base, t)
    }

    #[test]
    fn a_torrent_comes_from_a_saved_feed_only() {
        // refused before any connection is made
        assert!(download_torrent(&Feeds::default(), "https://feed.example/x.torrent").unwrap_err().to_string().contains("不在你加的來源裡"));
        assert!(!link_ok(&Feeds::default(), "https://feed.example/x.torrent") && link_ok(&Feeds::default(), &format!("magnet:?xt=urn:btih:{HASH}")));

        let official = std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../bt/tests/fixtures/tears_of_steel_1080p.webm.torrent")).unwrap();
        assert!(looks_like_torrent(&official) && !looks_like_torrent(b"<html>not found</html>"));
        let http = |head: &str, body: &[u8]| [format!("HTTP/1.1 {head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes(), body].concat();
        let magnet = format!("magnet:?xt=urn:btih:{HASH}&dn=x");
        for (reply, want) in [
            (http("200 OK", &official), Ok(Fetched::Torrent(official.clone()))),
            (http(&format!("302 Found\r\nLocation: {magnet}"), b""), Ok(Fetched::Magnet(magnet.clone()))),
            (http("302 Found\r\nLocation: https://evil.example/x.torrent", b""), Err("轉到別的網址")),
            (http("200 OK", b"<html>login</html>"), Err("不是種子檔")),
            (http("404 Not Found", b""), Err("404")),
        ] {
            let (base, server) = serve(reply);
            let feed = Feed::new("L", Kind::Torznab, &base).unwrap();
            let link = feed.hide_key(&format!("{base}/dl?apikey=indexer%2Fkey%2B0123"), Some(KEY));
            let got = download_torrent(&Feeds::new(vec![(feed, Some(KEY.into()))]), &link);
            assert_eq!(server.join().unwrap(), "GET /dl?apikey=indexer%2Fkey%2B0123 HTTP/1.1", "the key is back in the request");
            match (got, want) {
                (Ok(a), Ok(b)) => assert_eq!(a, b),
                (Err(e), Err(part)) => assert!(e.to_string().contains(part) && !e.to_string().contains("indexer"), "{e}"),
                (g, w) => panic!("{g:?} / {w:?}"),
            }
        }
    }
}
