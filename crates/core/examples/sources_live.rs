//! Live check of 選源 against one search feed (titles only, nothing
//! downloaded): search one work, print what the app would list.
//! cargo run -p anime-core --example sources_live -- "<name>" "<name_cn>" <air_date> <episode> "<https://…{query}…>"
use anime_core::http::UreqHttp;
use anime_core::sources::{self, feeds, score::ScoringTable};
use anime_core::store::Work;

fn parse_args(args: &[String]) -> anyhow::Result<(Work, u32, feeds::Feeds)> {
    let [name, name_cn, air_date, episode, url] = args else {
        anyhow::bail!("usage: sources_live <name> <name_cn> <air_date> <episode> <RSS URL>");
    };
    let w: Work = serde_json::from_value(serde_json::json!({
        "id": 1, "bgm_id": null, "name": name, "name_cn": name_cn, "air_date": air_date, "platform": "TV",
        "eps": null, "image_url": "", "shelf": null
    }))?;
    let ep = episode.parse()?;
    let feed = feeds::Feed::new("feed", feeds::Kind::Rss, url)?;
    Ok((w, ep, feeds::Feeds::new(vec![(feed, None)])))
}

fn main() -> anyhow::Result<()> {
    let (w, ep, feeds) = parse_args(&std::env::args().skip(1).collect::<Vec<_>>())?;
    let t = std::time::Instant::now();
    let (rel, notes) = sources::search_all(&UreqHttp::default(), &feeds, &w);
    let secs = t.elapsed().as_secs_f64();
    for auto in [false, true] {
        let l = sources::build(&w, Some(ep), rel.clone(), &ScoringTable::default(), auto, notes.clone());
        let this = l.candidates.iter().filter(|c| c.this_episode).count();
        let same = l.candidates.iter().filter(|c| c.same_work && !c.this_episode).count();
        let other = l.candidates.iter().filter(|c| !c.same_work).count();
        println!(
            "{}",
            serde_json::json!({
                "auto": auto, "seconds": secs, "releases": l.candidates.len(), "this_episode": this, "same_work_other": same,
                "other_names": other, "auto_pick": l.auto_pick.map(|i| &l.candidates[i].release.title),
                "notes": l.notes.iter().map(|n| format!("{} {} → {} {}", n.site, n.query, n.found, n.error.clone().unwrap_or_default())).collect::<Vec<_>>(),
                "top3": l.candidates.iter().take(3).map(|c| serde_json::json!({"group": c.group, "ep": c.episode, "res": c.resolution, "langs": c.langs, "score": c.score, "this": c.this_episode})).collect::<Vec<_>>(),
            })
        );
    }
    Ok(())
}

#[test]
fn invalid_inputs_fail_before_search() {
    let mut args = ["name", "name_cn", "2026-01-01", "2", "https://example.com/?q={query}"].map(String::from);
    assert!(parse_args(&args[..4]).is_err());
    assert!(parse_args(&args).is_ok());
    args[3] = "two".into();
    assert!(parse_args(&args).is_err());
    args[3] = "2".into();
    args[4] = "invalid".into();
    assert!(parse_args(&args).is_err());
}
