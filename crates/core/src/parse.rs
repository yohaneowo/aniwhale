//! Release-title / file-name parser, ported unchanged from the prototype
//! (`proto/parse/src/lib.rs`, frozen after tuning: holdout 99.4 %, blind 100 %).
//! Label-first: extract episode / season / resolution / subtitle labels; the
//! work name is only split into aliases and compared by exact equality after
//! normalisation (no edit distance). Written from scratch after reading the
//! idea in Animeko's LabelFirstRawTitleParser; no Animeko code is copied.

use regex::Regex;
use serde::Serialize;
use std::sync::OnceLock;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Ep {
    One(u32),
    Range(u32, u32),
    Special,
    None,
}

#[derive(Debug, Clone, Serialize)]
pub struct Parsed {
    pub group: Option<String>,
    /// 0 = not stated
    pub season: u32,
    pub ep: Ep,
    pub resolution: Option<u32>,
    /// sorted, e.g. ["chs","jpn"]; empty = not stated
    pub langs: Vec<&'static str>,
    pub kind: Option<&'static str>,
    pub is_movie: bool,
    /// v2 aliases: (normalised name, year if the title gives one)
    pub aliases: Vec<(String, Option<u32>)>,
    /// v1 aliases (frozen version, years stripped) kept for the reported v1 numbers
    pub aliases_v1: Vec<String>,
}

macro_rules! re {
    ($name:ident, $pat:expr) => {
        fn $name() -> &'static Regex {
            static R: OnceLock<Regex> = OnceLock::new();
            // ASCII digits only (review M01): `\d` also matches other
            // scripts' digits, which `u32::from_str` refuses
            R.get_or_init(|| Regex::new(&ascii_digits($pat)).unwrap())
        }
    };
}

/// `\d` in a pattern means 0-9 only (full-width digits are made ASCII by
/// [`normalize`] first; any other script's digits are not numbers here).
fn ascii_digits(pat: &str) -> String {
    pat.replace(r"\d", "[0-9]")
}

/// Full-width → half-width, CJK brackets → ASCII, drop zero-width chars.
pub fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(*c, '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}'))
        .map(|c| match c {
            '【' | '［' => '[',
            '】' | '］' => ']',
            '（' => '(',
            '）' => ')',
            '　' => ' ',
            '｜' | '❘' => '|',
            '／' => '/',
            c if ('\u{ff01}'..='\u{ff5e}').contains(&c) => char::from_u32(c as u32 - 0xfee0).unwrap(),
            c => c,
        })
        .collect()
}

fn cn_num(s: &str) -> Option<u32> {
    if let Ok(n) = s.parse() {
        return Some(n);
    }
    let d = |c| "零一二三四五六七八九".chars().position(|x| x == c).map(|p| p as u32);
    let cs: Vec<char> = s.chars().collect();
    match cs.as_slice() {
        [a] if *a == '十' => Some(10),
        [a] => d(*a),
        ['十', b] => d(*b).map(|x| 10 + x),
        [a, '十'] => d(*a).map(|x| x * 10),
        [a, '十', b] => Some(d(*a)? * 10 + d(*b)?),
        _ => None,
    }
}

re!(re_leading_bracket, r"^\s*\[([^\]]*)\]");
re!(re_star_group, r"^([^\[\]★]{2,20})★");
re!(re_res_xy, r"(?i)\b\d{3,4}\s*[x×]\s*(\d{3,4})\b");
re!(re_res_p, r"(?i)(?:^|[^\d])(\d{3,4})[pP](?:[^a-zA-Z]|$)");
re!(re_res_k, r"(?i)(?:^|[^\da-z])([48])K(?:[^a-z]|$)");
re!(re_sxe, r"(?i)\bS(\d{1,2})E(\d{1,4})(?:\s*[~\-]\s*(?:E)?(\d{1,4}))?");
re!(re_season_cn, r"第\s*([0-9一二三四五六七八九十]{1,3})\s*[季期]");
re!(re_season_en, r"(?i)(?:\bSeason\s*(\d{1,2})\b|\b(\d)(?:st|nd|rd|th)\s+Season\b|(?:^|[\s\[/(])S(\d{1,2})(?:\b|$))");
re!(re_season_trailing, r"[^\d\s.:]\s([2-9])\s+(?:/|-|\[)");
re!(re_ep_cn, r"第\s*(\d{1,4})\s*[集话話页頁]");
re!(re_ep_dash_range, r"\s-\s+(\d{1,3})\s*-\s*(\d{1,3})(?:\+|\s|\[|$)");
re!(re_ep_dash, r"\s-\s+(\d{1,4})(?:v\d)?(?:\s|\[|\(|$|\.)");
re!(re_ep_dash_sp, r"\s-\s+(特别篇|特別篇|SP)\b");
re!(re_ep_bracket, r"\[(\d{1,4})(?:v\d)?\]");
re!(re_ep_bracket_range, r"\[(\d{1,4})\s*-\s*(\d{1,4})\]");
re!(re_ep_bar_range, r"(?:\|\s*|\s)(\d{1,3})\s*-\s*(\d{1,3})(?:\+|\s|\[|$)");
re!(re_ep_word, r"(?i)\b(?:Episode\s*|EP)(\d{1,4})\b");
re!(re_ep_before_bar, r"\s(\d{1,4})\s*(?:\||\()");
re!(re_movie, r"(?i)剧场版|劇場版|\bMovie\b|\bthe movie\b");
re!(re_year_like, r"^(19|20)\d\d$");

fn group_of(t: &str) -> Option<String> {
    let mut rest = t.trim_start();
    for _ in 0..3 {
        if let Some(c) = re_leading_bracket().captures(rest) {
            let g = c[1].trim();
            rest = &rest[c.get(0).unwrap().end()..];
            let skip = g.is_empty() || g == "搬运" || g == "搬運" || g.eq_ignore_ascii_case("4K") || g.starts_with("V2") || g.contains("月新番");
            if skip {
                continue;
            }
            return Some(g.to_string());
        } else {
            break;
        }
    }
    if let Some(c) = re_star_group().captures(t) {
        return Some(c[1].trim().to_string());
    }
    None
}

fn resolution(t: &str) -> Option<u32> {
    if let Some(c) = re_res_xy().captures(t) {
        return c[1].parse().ok();
    }
    if let Some(c) = re_res_p().captures(t) {
        let v: u32 = c[1].parse().ok()?;
        if [360, 480, 540, 576, 720, 1080, 1440, 2160, 4320].contains(&v) {
            return Some(v);
        }
    }
    if let Some(c) = re_res_k().captures(t) {
        return Some(if &c[1] == "4" { 2160 } else { 4320 });
    }
    None
}

fn season(t: &str) -> u32 {
    if let Some(c) = re_season_cn().captures(t) {
        if let Some(n) = cn_num(&c[1]) {
            return n;
        }
    }
    if let Some(c) = re_sxe().captures(t) {
        return c[1].parse().unwrap_or(0);
    }
    if let Some(c) = re_season_en().captures(t) {
        for i in 1..=3 {
            if let Some(m) = c.get(i) {
                return m.as_str().parse().unwrap_or(0);
            }
        }
    }
    if let Some(c) = re_season_trailing().captures(t) {
        return c[1].parse().unwrap_or(0);
    }
    0
}

fn episode(t: &str, movie: bool) -> Ep {
    if let Some(c) = re_sxe().captures(t) {
        let a: u32 = c[2].parse().unwrap();
        return match c.get(3) {
            Some(b) => Ep::Range(a, b.as_str().parse().unwrap()),
            None => Ep::One(a),
        };
    }
    if let Some(c) = re_ep_cn().captures(t) {
        return Ep::One(c[1].parse().unwrap());
    }
    if re_ep_dash_sp().is_match(t) {
        return Ep::Special;
    }
    // Require the leading dash here. "Season 2 - 46" is a single episode.
    if let Some(c) = re_ep_dash_range().captures(t) {
        let (a, b): (u32, u32) = (c[1].parse().unwrap(), c[2].parse().unwrap());
        if a < b {
            return Ep::Range(a, b);
        }
    }
    if let Some(c) = re_ep_dash().captures(t) {
        return Ep::One(c[1].parse().unwrap());
    }
    if let Some(c) = re_ep_bracket_range().captures(t) {
        let (a, b): (u32, u32) = (c[1].parse().unwrap(), c[2].parse().unwrap());
        if a < b && !re_year_like().is_match(&c[1]) {
            return Ep::Range(a, b);
        }
    }
    for c in re_ep_bracket().captures_iter(t) {
        let s = &c[1];
        if re_year_like().is_match(s) {
            continue;
        }
        let v: u32 = s.parse().unwrap();
        if [720, 1080, 2160].contains(&v) {
            continue;
        }
        return Ep::One(v);
    }
    if let Some(c) = re_ep_word().captures(t) {
        return Ep::One(c[1].parse().unwrap());
    }
    if let Some(c) = re_ep_bar_range().captures(t) {
        let (a, b): (u32, u32) = (c[1].parse().unwrap(), c[2].parse().unwrap());
        if a < b {
            return Ep::Range(a, b);
        }
    }
    if !movie {
        if let Some(c) = re_ep_before_bar().captures(t) {
            if !re_year_like().is_match(&c[1]) {
                return Ep::One(c[1].parse().unwrap());
            }
        }
    }
    Ep::None
}

re!(re_lang_run, r"([简簡繁中日英]{1,4})(?:体|體)?(?:中文)?(双语|雙語|三语|三語|多语|多語|内嵌|內嵌|内封|內封|字幕|外挂|外掛|中字)");
re!(re_lang_single, r"\[(简体|簡體|繁体|繁體|简中|繁中)\]|简中|繁體中文|繁体中文|繁體\]|简体\]|简体\+|繁体\+|簡體\+|繁體\+|\+简体|\+繁体");
re!(re_token_split, r"[^A-Za-z0-9]+");

re!(re_dual_audio, r"[日英粤粵国國]{2}雙語|[日英粤粵国國]{2}双语");
re!(re_multi_sub, r"[0-9]+×Sub");

fn langs(t: &str) -> Vec<&'static str> {
    let mut v: Vec<&'static str> = vec![];
    let tt = re_dual_audio().replace_all(t, "");
    let t: &str = &tt;
    let add = |x: &'static str, v: &mut Vec<&'static str>| {
        if !v.contains(&x) {
            v.push(x)
        }
    };
    for c in re_lang_run().captures_iter(t) {
        let run = &c[1];
        let suffix = &c[2];
        let mut chinese = 0;
        for ch in run.chars() {
            match ch {
                '简' | '簡' => {
                    add("chs", &mut v);
                    chinese += 1
                }
                '繁' => {
                    add("cht", &mut v);
                    chinese += 1
                }
                '中' if !run.contains('简') && !run.contains('繁') && !run.contains('簡') => {
                    add("zh", &mut v);
                    chinese += 1
                }
                '日' => add("jpn", &mut v),
                '英' => add("eng", &mut v),
                _ => {}
            }
        }
        if chinese == 0 && matches!(suffix, "双语" | "雙語") {
            continue; // e.g. 日英雙語 = dual audio, not subtitles
        }
        if matches!(suffix, "双语" | "雙語") && chinese == 1 && !run.contains('日') && !run.contains('英') {
            add("jpn", &mut v);
        }
    }
    for c in re_lang_single().captures_iter(t) {
        let s = c.get(1).map(|m| m.as_str()).unwrap_or(c.get(0).unwrap().as_str());
        if s.contains('简') || s.contains('簡') {
            add("chs", &mut v)
        } else {
            add("cht", &mut v)
        }
    }
    for tok in re_token_split().split(t) {
        match tok.to_ascii_uppercase().as_str() {
            "CHS" | "GB" => add("chs", &mut v),
            "CHT" | "BIG5" => add("cht", &mut v),
            "JP" | "JPN" => add("jpn", &mut v),
            _ => {}
        }
    }
    if t.contains("英文") {
        add("eng", &mut v);
    }
    if t.contains("多国") || t.contains("多國") || re_multi_sub().is_match(t) {
        add("multi", &mut v);
    }
    if v.is_empty() && (t.contains("无字幕") || t.contains("無字幕") || t.contains("生肉")) {
        add("none", &mut v);
    }
    v.sort();
    v
}

fn kind(t: &str) -> Option<&'static str> {
    let hard = t.contains("内嵌") || t.contains("內嵌");
    let soft = t.contains("内封") || t.contains("內封") || t.contains("外挂") || t.contains("外掛");
    match (hard, soft) {
        (true, false) => Some("hard"),
        (false, true) => Some("soft"),
        _ => None,
    }
}

re!(re_alias_strip, r"(?i)第\s*[0-9一二三四五六七八九十]{1,3}\s*[季期部]|\bSeason\s*\d+\b|\b\d(?:st|nd|rd|th)\s+Season\b|\bS\d{1,2}\b|\(\d{4}\)");
re!(re_alias_punct, r"[\s\p{P}\p{S}]+");

/// Normalise a work-name alias for exact comparison.
pub fn norm_alias(s: &str) -> String {
    let n = normalize(s);
    let s = re_alias_strip().replace_all(&n, "");
    re_alias_punct().replace_all(&s.to_lowercase(), "").to_string()
}

fn aliases_v1(t: &str) -> Vec<String> {
    // body = text after leading [group] tokens, up to the first episode/label marker
    let mut body = t.trim_start().to_string();
    while let Some(c) = re_leading_bracket().captures(&body.clone()) {
        let inner = c[1].to_string();
        let end = c.get(0).unwrap().end();
        // a bracket that contains '/' is the title block of 【group】[title / alias][ep] style
        if inner.contains('/') || (inner.chars().count() > 6 && !inner.contains("字幕") && !inner.contains("Raws") && !inner.contains("组") && !inner.contains("組")) {
            body = inner + " " + &body[end..];
            break;
        }
        body = body[end..].to_string();
    }
    let cut = [" - ", "[", "(", " S0", " S1", "|"].iter().filter_map(|m| body.find(m)).min().unwrap_or(body.len());
    let head = &body[..cut];
    head.split('/').map(norm_alias).filter(|a| a.chars().count() >= 2).collect()
}

// A local file stem only needs its episode. A movie can still be a
// range or a special, but a lone number is not an episode of a movie.
fn labeled_episode(t: &str, is_movie: bool) -> Ep {
    match episode(t, is_movie) {
        Ep::One(_) if is_movie => Ep::None,
        ep => ep,
    }
}

pub(crate) fn parse_episode(raw: &str) -> Ep {
    let t = normalize(raw);
    labeled_episode(&t, re_movie().is_match(&t))
}

pub fn parse(raw: &str) -> Parsed {
    let t = normalize(raw);
    let is_movie = re_movie().is_match(&t);
    let ep = labeled_episode(&t, is_movie);
    Parsed {
        group: group_of(&t),
        season: season(&t),
        ep,
        resolution: resolution(&t),
        langs: langs(&t),
        kind: kind(&t),
        is_movie,
        aliases: aliases_v2(&t),
        aliases_v1: aliases_v1(&t),
    }
}

re!(re_year_paren, r"\((19\d\d|20\d\d)\)|(19\d\d|20\d\d)年版");
re!(re_star_block, r"★[^★]*★");
re!(re_tag_bracket, r"粤语|粵語|新番|国漫|國漫|搬运|搬運|^\d+月|^HOY|^TVB|^ViuTV");

/// v2 alias normalisation: keep the year as a separate disambiguator.
pub fn norm_alias_v2(s: &str) -> (String, Option<u32>) {
    let n = normalize(s);
    let year = re_year_paren().captures(&n).and_then(|c| c.get(1).or(c.get(2)).map(|m| m.as_str().parse().unwrap()));
    let n = re_year_paren().replace_all(&n, "");
    (norm_alias(&n), year)
}

/// Split "中文名 Romaji Name" into script runs (CJK words vs Latin-only words).
fn script_runs(seg: &str) -> Vec<String> {
    let mut runs: Vec<(bool, String)> = vec![];
    for w in seg.split_whitespace() {
        let cjk = w.chars().any(|c| c as u32 >= 0x2E80);
        match runs.last_mut() {
            Some((k, s)) if *k == cjk => {
                s.push(' ');
                s.push_str(w)
            }
            _ => runs.push((cjk, w.to_string())),
        }
    }
    runs.into_iter().map(|(_, s)| s).collect()
}

fn aliases_v2(t: &str) -> Vec<(String, Option<u32>)> {
    let t = re_star_block().replace_all(t, " ");
    let mut body = t.trim_start().to_string();
    // first bracket = group (unless a pure tag); following bracket that is not a tag = title block
    let mut seen_group = false;
    while let Some(c) = re_leading_bracket().captures(&body.clone()) {
        let inner = c[1].trim().to_string();
        let end = c.get(0).unwrap().end();
        let is_tag = re_tag_bracket().is_match(&inner) || inner.eq_ignore_ascii_case("4K") || inner.chars().count() <= 2;
        if !seen_group && !is_tag {
            seen_group = true;
            body = body[end..].to_string();
            continue;
        }
        if is_tag {
            body = body[end..].to_string();
            continue;
        }
        body = inner + " [" + &body[end..];
        break;
    }
    let cut = [" - ", "[", " S0", " S1", "|", " (", "("].iter().filter_map(|m| body.find(m).filter(|i| *i > 0 || !m.starts_with('('))).min().unwrap_or(body.len());
    // keep "(YYYY)" right after the name: extend cut over a year in parentheses
    let mut head = body[..cut].to_string();
    if let Some(m) = re_year_paren().find(&body[cut..]) {
        if m.start() <= 1 {
            head.push_str(m.as_str());
        }
    }
    let mut segs: Vec<String> = head.split(" / ").map(String::from).collect();
    segs.extend(head.split('/').map(String::from));
    let mut extra = vec![];
    for s in &segs {
        let runs = script_runs(s);
        if runs.len() > 1 {
            extra.extend(runs);
        }
    }
    segs.extend(extra);
    // a year anywhere in the name block applies to every alias of this title
    let title_year = re_year_paren().captures(&head).and_then(|c| c.get(1).or(c.get(2)).map(|m| m.as_str().parse::<u32>().unwrap()));
    let mut out: Vec<(String, Option<u32>)> = vec![];
    for s in segs {
        let mut a = norm_alias_v2(&s);
        a.1 = a.1.or(title_year);
        if a.0.chars().count() >= 2 && !out.contains(&a) {
            out.push(a);
        }
    }
    out
}

/// Subject filter used before auto-selection: exact alias equality after
/// normalisation, season must agree when the title states one.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct Subject {
    pub names: Vec<String>,
    pub season: u32,
    #[serde(default)]
    pub movie: bool,
    /// first air year from Bangumi (v2 only)
    #[serde(default)]
    pub year: Option<u32>,
}

pub fn matches_subject_v1(p: &Parsed, s: &Subject) -> bool {
    let names: Vec<String> = s.names.iter().map(|n| norm_alias(n)).collect();
    let name_ok = p.aliases_v1.iter().any(|a| names.contains(a));
    let season_ok = if p.season == 0 { s.season <= 1 } else { p.season == s.season };
    name_ok && season_ok && p.is_movie == s.movie
}

/// v2: names compared without year; if both the title alias and the subject
/// (name year or air year) carry a year, they must be equal.
pub fn matches_subject(p: &Parsed, s: &Subject) -> bool {
    let names: Vec<(String, Option<u32>)> = s.names.iter().map(|n| norm_alias_v2(n)).collect();
    let name_ok = p.aliases.iter().any(|(a, ay)| {
        names.iter().any(|(n, ny)| {
            let sy = ny.or(s.year);
            a == n
                && match (ay, sy) {
                    (Some(x), Some(y)) => *x == y,
                    _ => true,
                }
        })
    });
    let season_ok = if p.season == 0 { s.season <= 1 } else { p.season == s.season };
    name_ok && season_ok && p.is_movie == s.movie
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn episode_only_agrees_with_full_labels() {
        for title in ["Movie - 01", "Movie [01-12]", "Movie - SP", "BDRip [07]", "第３話", "Title S02E04", "Title"] {
            assert_eq!(parse_episode(title), parse(title).ep, "{title}");
        }
        assert_eq!(parse_episode("Movie - 01"), Ep::None);
        assert_eq!(parse_episode("Movie [01-12]"), Ep::Range(1, 12));
        assert_eq!(parse_episode("BDRip [07]"), Ep::One(7));
    }

    #[test]
    fn audio_labels_are_separate_from_subtitles() {
        assert!(langs("日英雙語").is_empty());
        assert_eq!(langs("国粤双语 12×Sub"), ["multi"]);
        assert_eq!(langs("日英雙語 [CHT]"), ["cht"]);
    }
}
