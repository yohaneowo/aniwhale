//! The editable scoring table (prototype `proto/parse/scoring.json` and the
//! `score` function of `select.py`, ported as is). The weights are guesses
//! until the owner fills the blind-choice form; the owner edits them in
//! 設定 → 選源. The score only orders the list; it never starts anything.

use crate::parse::{Ep, Parsed};
use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Weights {
    pub lang_match: i32,
    pub lang_other_chinese: i32,
    pub lang_unknown: i32,
    pub bilingual_jpn: i32,
    pub soft_sub: i32,
    pub hard_sub: i32,
    /// "2160", "1080", "720", "unknown"
    pub resolution: BTreeMap<String, i32>,
    /// "1", "2", "3"
    pub tier: BTreeMap<String, i32>,
    pub batch: i32,
    pub no_subtitle: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScoringTable {
    /// subtitle languages the owner prefers: chs, cht, …
    pub prefer_langs: Vec<String>,
    pub weights: Weights,
    /// tier → fansub groups
    pub tiers: BTreeMap<String, Vec<String>>,
}

/// The prototype's draft (2026-11-27), unchanged.
pub const DEFAULT_JSON: &str = r#"{
  "prefer_langs": ["chs"],
  "weights": {
    "lang_match": 40,
    "lang_other_chinese": 15,
    "lang_unknown": 0,
    "bilingual_jpn": 5,
    "soft_sub": 5,
    "hard_sub": 0,
    "resolution": {"2160": 15, "1080": 20, "720": 5, "unknown": 0},
    "tier": {"1": 20, "2": 10, "3": 0},
    "batch": -100,
    "no_subtitle": -60
  },
  "tiers": {
    "1": ["LoliHouse", "喵萌奶茶屋", "桜都字幕组", "绿茶字幕组", "綠茶字幕組", "悠哈璃羽字幕社", "猎户压制部", "三明治摆烂组", "今晚月色真美", "沸班亚马制作组", "北宇治字幕组", "奶²&LoliHouse", "三明治摆烂组&LoliHouse", "SweetSub&LoliHouse", "悠哈璃羽字幕社&LoliHouse", "喵萌奶茶屋&LoliHouse", "UHA-WINGS&LoliHouse"],
    "2": ["ANi", "Skymoon-Raws", "Nix-Raws", "MingY", "NEST", "亿次研同好会&云光字幕组", "億次研同好會&雲光字幕組", "云光字幕组"],
    "3": ["黒ネズミたち", "Erai-raws", "Geoko", "Toonshub", "ToonsHub", "AnoZu"]
  }
}"#;

impl Default for ScoringTable {
    fn default() -> Self {
        serde_json::from_str(DEFAULT_JSON).expect("default scoring table")
    }
}

impl ScoringTable {
    /// Parse what the owner typed; refuse anything that would not score.
    pub fn from_json(s: &str) -> Result<ScoringTable> {
        let t: ScoringTable = serde_json::from_str(s).map_err(|e| anyhow::anyhow!("評分表格式不對：{e}"))?;
        if !t.weights.resolution.contains_key("unknown") {
            bail!("評分表的 resolution 要有 \"unknown\"");
        }
        for k in t.tiers.keys() {
            if !t.weights.tier.contains_key(k) {
                bail!("評分表的 tiers 有「{k}」，但 weights.tier 沒有它的分數");
            }
        }
        // One weight at most from each group can contribute to a score.
        // Bound both signs independently so partial sums also fit in i32.
        let w = &t.weights;
        let mut min = 0i64;
        let mut max = 0i64;
        let mut include = |weights: &[i32]| {
            min += i64::from(weights.iter().copied().min().unwrap_or(0).min(0));
            max += i64::from(weights.iter().copied().max().unwrap_or(0).max(0));
        };
        include(&[w.lang_match, w.lang_other_chinese, w.lang_unknown]);
        include(&[w.soft_sub, w.hard_sub]);
        include(&[w.bilingual_jpn]);
        include(&[w.no_subtitle]);
        include(&[w.batch]);
        include(&w.resolution.values().copied().collect::<Vec<_>>());
        include(&w.tier.values().copied().collect::<Vec<_>>());
        if min < i64::from(i32::MIN) || max > i64::from(i32::MAX) {
            bail!("評分表的權重加總可能超出整數範圍");
        }
        Ok(t)
    }

    /// The table saved in settings, or the default.
    pub fn load(saved: Option<&str>) -> ScoringTable {
        saved.and_then(|s| ScoringTable::from_json(s).ok()).unwrap_or_default()
    }

    pub fn tier_of(&self, group: &str) -> Option<&str> {
        self.tiers.iter().find(|(_, gs)| gs.iter().any(|g| g == group)).map(|(t, _)| t.as_str())
    }

    /// The score and why (each part, for the list on the work page).
    pub fn score(&self, p: &Parsed) -> (i32, Vec<(String, i32)>) {
        let w = &self.weights;
        let mut parts: Vec<(String, i32)> = vec![];
        let langs: Vec<&str> = p.langs.to_vec();
        let pref = langs.iter().any(|l| self.prefer_langs.iter().any(|x| x == l));
        if pref {
            parts.push(("偏好的字幕語言".into(), w.lang_match));
        } else if langs.iter().any(|l| ["chs", "cht", "zh"].contains(l)) {
            parts.push(("其他中文字幕".into(), w.lang_other_chinese));
        } else if langs.is_empty() {
            parts.push(("字幕語言不明".into(), w.lang_unknown));
        }
        if langs.contains(&"none") {
            parts.push(("無字幕".into(), w.no_subtitle));
        }
        if langs.contains(&"jpn") {
            parts.push(("含日文".into(), w.bilingual_jpn));
        }
        match p.kind {
            Some("soft") => parts.push(("內封字幕".into(), w.soft_sub)),
            Some("hard") => parts.push(("內嵌字幕".into(), w.hard_sub)),
            _ => {}
        }
        let res_key = p.resolution.map(|r| r.to_string()).filter(|k| w.resolution.contains_key(k)).unwrap_or_else(|| "unknown".into());
        let res = w.resolution.get(&res_key).copied().unwrap_or(0);
        parts.push((if res_key == "unknown" { "解析度不明".into() } else { format!("{res_key}p") }, res));
        if let Some(t) = p.group.as_deref().and_then(|g| self.tier_of(g)) {
            parts.push((format!("字幕組第 {t} 級"), w.tier.get(t).copied().unwrap_or(0)));
        }
        if matches!(p.ep, Ep::Range(..)) {
            parts.push(("合集".into(), w.batch));
        }
        parts.retain(|(_, v)| *v != 0);
        // Public fields can also be edited directly without from_json.
        let total = parts.iter().map(|(_, v)| i64::from(*v)).sum::<i64>();
        (total.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32, parts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse;

    #[test]
    fn default_is_the_prototype_table() {
        let t = ScoringTable::default();
        assert_eq!(t.prefer_langs, vec!["chs"]);
        assert_eq!(t.weights.batch, -100);
        assert_eq!(t.tier_of("LoliHouse"), Some("1"));
        assert_eq!(t.tier_of("ANi"), Some("2"));
        assert_eq!(t.tier_of("nobody"), None);
    }

    /// Same numbers as select.py `score` on the prototype's draft table.
    #[test]
    fn scores_like_the_prototype() {
        let t = ScoringTable::default();
        let s = |title: &str| t.score(&parse(title)).0;
        // chs 40 + jpn 5 + soft 5 + 1080 20 + tier1 20
        assert_eq!(s("[LoliHouse] 葬送的芙莉莲 / Sousou no Frieren - 05 [WebRip 1080p HEVC-10bit AAC][简繁日内封字幕]"), 90);
        // cht only: other Chinese 15 + 1080 20 + tier2 10
        assert_eq!(s("[ANi] 葬送的芙莉蓮 - 05 [1080P][Baha][WEB-DL][AAC AVC][CHT][MP4]"), 45);
        // a batch loses 100
        assert!(s("[LoliHouse] Sousou no Frieren [01-12][1080p][简繁内封]") < 0);
    }

    #[test]
    fn scores_outside_the_integer_range_are_refused_on_save_and_load() {
        let mut t = ScoringTable::default();
        t.weights.lang_match = i32::MAX;
        let parsed = parse("[Group] Show - 01 [1080p][CHS]");
        assert_eq!(t.score(&parsed).0, i32::MAX);
        for extreme in [i32::MAX, i32::MIN] {
            t.weights.lang_match = extreme;
            let json = serde_json::to_string(&t).unwrap();
            assert!(ScoringTable::from_json(&json).is_err());
            assert_eq!(ScoringTable::load(Some(&json)), ScoringTable::default());
        }
    }

    #[test]
    fn the_owner_can_edit_it_and_bad_tables_are_refused() {
        let mut t = ScoringTable::default();
        t.prefer_langs = vec!["cht".into()];
        let json = serde_json::to_string(&t).unwrap();
        let back = ScoringTable::from_json(&json).unwrap();
        assert_eq!(back.prefer_langs, vec!["cht"]);
        assert!(ScoringTable::from_json("{}").is_err());
        assert!(ScoringTable::from_json("not json").is_err());
        let mut no_unknown = ScoringTable::default();
        no_unknown.weights.resolution.remove("unknown");
        assert!(ScoringTable::from_json(&serde_json::to_string(&no_unknown).unwrap()).is_err());
        let mut tier_without_weight = ScoringTable::default();
        tier_without_weight.tiers.insert("9".into(), vec!["X".into()]);
        assert!(ScoringTable::from_json(&serde_json::to_string(&tier_without_weight).unwrap()).is_err());
        // a broken saved table falls back to the default instead of failing the page
        assert_eq!(ScoringTable::load(Some("{")), ScoringTable::default());
    }
}
