//! Run with cargo test --locked -p anime-desktop header_benchmark -- --ignored --nocapture --test-threads=1

use super::*;
use std::io::{BufWriter, Write};
use std::time::Instant;

fn cache(state: &AppState, n: usize) -> u64 {
    if n == 0 {
        return 0;
    }
    fs::create_dir_all(state.tables_dir()).unwrap();
    let (a, b) = tables::cache_paths(&state.tables_dir());
    let mut bd = BufWriter::new(File::create(&a).unwrap());
    let mut fr = BufWriter::new(File::create(&b).unwrap());
    write!(bd, "{{\"items\":[").unwrap();
    write!(fr, "[").unwrap();
    for i in 1..=n {
        let sep = if i == 1 { "" } else { "," };
        write!(bd, r#"{sep}{{"title":"Show {i}","begin":"2025-01-01T00:00:00Z","type":"tv","titleTranslate":{{"en":["Title {i}"],"zh-Hans":["Alias {i}"]}},"sites":[{{"site":"bangumi","id":"{i}"}},{{"site":"anidb","id":"{i}"}},{{"site":"tmdb","id":"tv/{i}/season/1"}},{{"site":"mal","id":"{i}"}},{{"site":"example","id":"{i}"}}]}}"#).unwrap();
        for k in (i - 1) * 3 + 1..=i * 3 {
            let sep = if k == 1 { "" } else { "," };
            write!(fr, r#"{sep}{{"anidb_id":{k},"themoviedb_id":{{"tv":{k}}},"season":{{"tmdb":1}},"mal_id":{k},"anilist_id":{k},"type":"TV","title":"Example {k}"}}"#).unwrap();
        }
    }
    write!(bd, "]}}").unwrap();
    write!(fr, "]").unwrap();
    bd.flush().unwrap();
    fr.flush().unwrap();
    a.metadata().unwrap().len() + b.metadata().unwrap().len()
}

fn holds(state: &AppState, n: usize) {
    state
        .db()
        .unwrap()
        .conn
        .execute_batch(&format!(
            "WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM c WHERE i<{n})
             INSERT INTO holds(account_id,kind,trakt_id,item,atom_json,state,created_at,request_id)
             SELECT 'test','show',i/12+1,'history:1:'||(i%12+1),
                    json_object('atom','history_episode','season',1,'episode',i%12+1,'watched_at','2026-12-01T00:00:00Z'),
                    'unknown','2026-12-01T00:00:00Z','batch-'||(i/12) FROM c;"
        ))
        .unwrap();
}

// Include opening and closing SQLite and serializing the response, excluding Tauri transport.
fn sample(f: impl FnOnce() -> String) -> (u128, usize) {
    let start = Instant::now();
    let response = std::hint::black_box(f());
    (start.elapsed().as_micros(), response.len())
}

#[test]
#[ignore = "manual paired benchmark"]
fn header_benchmark() {
    for (rows, count) in [(0, 0), (1000, 0), (10000, 0), (0, 12), (0, 10000), (10000, 30000)] {
        let (_dir, state) = fixture();
        let bytes = cache(&state, rows);
        let sending = count > 0;
        let _lock = sending.then(|| {
            holds(&state, count);
            start_send(&state)
        });
        println!("bd={rows} fribb={} bytes={bytes} holds={count} sending={sending}", rows * 3);
        let old = || {
            let info = read_app_info(&state).unwrap();
            assert_eq!((info.tables_loaded, info.holds, info.sending), (rows > 0, count, sending));
            serde_json::to_string(&info).unwrap()
        };
        let new = || {
            let status = read_app_status(&state).unwrap();
            assert_eq!((status.live_write, status.pending_plans, status.sending), (sending, usize::from(sending), sending));
            serde_json::to_string(&status).unwrap()
        };
        for (phase, runs) in [("first", 7), ("repeat", 17)] {
            if phase == "repeat" {
                old(); // Ensure a populated cache is warm regardless of the last pair's order.
            }
            let mut before = Vec::with_capacity(runs);
            let mut after = Vec::with_capacity(runs);
            for i in 0..runs {
                // Alternate order. A first call always starts with empty in-process tables.
                if phase == "first" {
                    state.reset_tables();
                }
                if i % 2 == 0 {
                    after.push(sample(new));
                    before.push(sample(old));
                } else {
                    before.push(sample(old));
                    if phase == "first" {
                        state.reset_tables();
                    }
                    after.push(sample(new));
                }
            }
            for (name, mut samples) in [("app_info", before), ("app_status", after)] {
                samples.sort_unstable();
                let (us, len) = samples[runs / 2];
                println!("{phase} {name} median={us} us json={len} B range={}..{} us", samples[0].0, samples[runs - 1].0);
            }
        }
    }
}
