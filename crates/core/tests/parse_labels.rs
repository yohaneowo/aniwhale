//! The ported parser must reproduce the prototype's experiment 3 numbers on the
//! same hand-labelled titles (report §4): tune 100 %, holdout 99.4 % (159/160,
//! the "★07★" title), blind 60/60; near-duplicate pairs v2 with year: 0/30 false
//! merges, fresh set 2/14 (known miss, the reason auto source selection stays off).

use anime_core::parse::*;
use serde_json::Value;
use std::collections::HashMap;

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/fixtures/parse/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

struct Label {
    work: String,
    s: u32,
    e: Ep,
    r: Option<u32>,
    l: Vec<String>,
    k: Option<String>,
    g: Option<String>,
}

fn dash(s: &str) -> Option<String> {
    (s != "-").then(|| s.to_string())
}

fn labels(name: &str) -> HashMap<String, Label> {
    let mut m = HashMap::new();
    for line in fixture(name).lines().filter(|l| !l.starts_with('#') && !l.starts_with("id\t") && !l.trim().is_empty()) {
        let c: Vec<&str> = line.trim_end_matches('\r').split('\t').collect();
        let e = match c[3] {
            "-" => Ep::None,
            "SP" => Ep::Special,
            x if x.contains('-') => {
                let (a, b) = x.split_once('-').unwrap();
                Ep::Range(a.parse().unwrap(), b.parse().unwrap())
            }
            x => Ep::One(x.parse().unwrap()),
        };
        let mut l: Vec<String> = if c[5] == "-" { vec![] } else { c[5].split('+').map(String::from).collect() };
        l.sort();
        m.insert(c[0].to_string(), Label { work: c[1].into(), s: c[2].parse().unwrap(), e, r: c[4].parse().ok(), l, k: dash(c[6]), g: dash(c[7]) });
    }
    m
}

/// (n, episode ok, all fields ok excl. group, group ok)
fn score(sample: &str, labels_file: &str, keep: impl Fn(&str) -> bool) -> (usize, usize, usize, usize) {
    let sample: Vec<Value> = serde_json::from_str(&fixture(sample)).unwrap();
    let labels = labels(labels_file);
    let (mut n, mut ep, mut all, mut grp) = (0, 0, 0, 0);
    for x in &sample {
        let id = x["id"].as_str().unwrap();
        let lab = &labels[id];
        if !keep(&lab.work) {
            continue;
        }
        let p = parse(x["title"].as_str().unwrap());
        n += 1;
        let langs: Vec<String> = p.langs.iter().map(|s| s.to_string()).collect();
        let f_ep = p.ep == lab.e;
        ep += f_ep as usize;
        all += (f_ep && p.season == lab.s && p.resolution == lab.r && langs == lab.l && p.kind.map(String::from) == lab.k) as usize;
        grp += (p.group == lab.g) as usize;
    }
    (n, ep, all, grp)
}

fn tune_set() -> Vec<String> {
    let v: Value = serde_json::from_str(&fixture("split.json")).unwrap();
    v["tune"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect()
}

#[test]
fn tune_and_holdout_halves() {
    let tune = tune_set();
    assert_eq!(score("sample.json", "labels.tsv", |w| tune.iter().any(|t| t == w)), (160, 160, 160, 160));
    assert_eq!(score("sample.json", "labels.tsv", |w| !tune.iter().any(|t| t == w)), (160, 159, 159, 160));
}

#[test]
fn blind_set() {
    assert_eq!(score("blind-sample.json", "blind-labels.tsv", |_| true), (60, 60, 60, 60));
}

fn pairs(name: &str) -> ((usize, usize, usize, usize), Vec<String>) {
    let v: Value = serde_json::from_str(&fixture(name)).unwrap();
    let (mut neg, mut fm, mut pos, mut miss) = (0, 0, 0, 0);
    let mut errors = vec![];
    for c in v["pairs"].as_array().unwrap() {
        let subj: Subject = serde_json::from_value(c["subject"].clone()).unwrap();
        let got = matches_subject(&parse(c["candidate"].as_str().unwrap()), &subj);
        let expected = c["should_match"].as_bool().unwrap();
        if got != expected {
            errors.push(c["id"].as_str().unwrap().to_owned());
        }
        if expected {
            pos += 1;
            miss += (!got) as usize;
        } else {
            neg += 1;
            fm += got as usize;
        }
    }
    errors.sort_unstable();
    ((neg, fm, pos, miss), errors)
}

#[test]
fn near_duplicate_pairs() {
    // same numbers as proto/parse/out/pairs*-summary.json
    assert_eq!(pairs("pairs.json").0, (30, 1, 15, 2), "without Bangumi year");
    let (counts, misses) = pairs("pairs-with-year.json");
    assert_eq!(counts, (30, 0, 15, 2), "with Bangumi year");
    assert_eq!(misses, ["P03", "P10"]);
    let (counts, false_merges) = pairs("pairs-fresh.json");
    assert_eq!(counts, (14, 2, 6, 0), "fresh pairs");
    assert_eq!(false_merges, ["FN06", "FN14"], "known: 銀魂° and 頭文字D 第五部 still merge (prototype report §4)");
}
