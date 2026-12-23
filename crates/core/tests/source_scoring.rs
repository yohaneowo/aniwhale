//! The scoring table scores exactly like the prototype: the 320 sampled
//! release titles (`fixtures/parse/scores-prototype.json`, made by the
//! prototype's `select.py score` on its own parser output and its draft
//! `scoring.json`) get the same number from the ported Rust code.

use anime_core::parse::parse;
use anime_core::sources::score::ScoringTable;

#[derive(serde::Deserialize)]
struct Row {
    title: String,
    score: i32,
}

#[test]
fn the_ported_table_gives_the_prototype_scores() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/parse/scores-prototype.json");
    let rows: Vec<Row> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(rows.len(), 320);
    let table = ScoringTable::default();
    let mut wrong = vec![];
    for r in &rows {
        let got = table.score(&parse(&r.title)).0;
        if got != r.score {
            wrong.push(format!("{} → {got}, prototype {}", r.title, r.score));
        }
    }
    assert!(wrong.is_empty(), "{} of 320 differ:\n{}", wrong.len(), wrong.join("\n"));
}
