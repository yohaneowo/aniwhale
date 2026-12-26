//! The show-rating origin (ADR §3 `anime_show_rating_origin`): the show
//! rating Trakt had right before the app first overwrote it, put back when
//! the last season rating is removed in the app. This module is the only
//! place that creates, confirms, withdraws or forgets it (review rounds 4–6).
//! The invariants it keeps are in docs/fix-round3.md §12.1; the model
//! checker `tests/origin_model.rs` checks them after every step.
//!
//! Per Trakt account and show the origin is one row of `show_origins`. A
//! waiting origin belongs to exactly one request: `pending` says what it
//! waits for, `request_id` which request (`write_log.request_id`, never
//! reused, review 5H2). Every transition names account, show and request
//! id, and changes nothing unless the origin waits on that very request: an
//! answer to another request, a read-back taken before the request (5H4) or
//! the release of another hold (5H3) cannot move it.
//!
//! ```text
//!   沒有原分 (no row)
//!     │ first overwrite journalled ──────── on_send(FirstOverwrite)
//!     ▼
//!   暫存 (pending = overwrite, request_id)
//!     │ applied ──→ 已確認            not applied ──→ 沒有原分 (撤回)
//!     │ no answer ──→ stays 暫存, the request's item is on hold
//!     ▼
//!   已確認 (pending NULL)
//!     │ restore journalled ──────────────── on_send(Restore)
//!     ▼
//!   還原中 (pending = restore, request_id)
//!       applied ──→ 沒有原分 (已還原)  not applied ──→ 已確認
//!       no answer ──→ stays 還原中, the request's item is on hold
//!
//!   無法核實 (state = unverified): only what an older version left
//!   (migration 6). Shown to the owner, never restored, never moved, never
//!   replaced: the app does not record a new origin over it (review 6,
//!   new High 1 and 2).
//! ```
//!
//! *applied*: Trakt answered 2xx with a reply that counts this one show as
//! taken and lists nothing under `not_found` ([`answer_of_2xx`],
//! [`on_answer`]); or a read-back taken after the request shows it
//! ([`on_read_back`] from `store::resolve_holds`). *not applied*: a 4xx, a
//! 2xx that counts no show and lists it under `not_found`, 中止送出
//! ([`on_answer`]); or the owner checked Trakt and released this request's
//! hold ([`on_release`] from `store::release_hold`). *no answer*: anything
//! else — no reply, a 5xx, a 2xx that cannot be read or whose count does not
//! say (5H5, 6H5), or the app died with the request out (`gate::recover`
//! holds it at the next start).
//!
//! Every transition is made in the transaction that journals the request,
//! ends its journal entry, or ends its hold. A waiting origin and its hold
//! go together: SQLite refuses to delete or change the hold of the request
//! an origin waits on (`rating_show_hold_settles_origin`,
//! `rating_show_hold_keeps_its_request`, migration 5). While it waits, no
//! other show-rating request is journalled ([`on_send`] refuses).
//!
//! Origins left by older versions: their databases cannot prove the
//! request that staged an origin was applied, nor that the value is not the
//! app's own earlier write (reviews 5 and 6 found both), so migration 6
//! makes every one of them 無法核實 — as migration 3 did for version 2's.

use crate::db::{now, Db};
use crate::model::{origin_after, Atom, ShowOrigin, TraktState, WriteOp};
use anyhow::{bail, ensure, Result};
use rusqlite::{params, OptionalExtension};
use serde_json::Value;

/// What a show-rating request does to the origin, decided from the
/// read-back taken right before it is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// the app's first overwrite: stage what Trakt has now
    FirstOverwrite(ShowOrigin),
    /// no season rating is left: put the origin back
    Restore,
    /// any other show-rating request: the origin stays as it is
    Other,
}

/// The step of `ops` (the show-rating request), given the origin and the
/// read-back `t` (for the mapping's `season`). Only "no origin" can become
/// a first overwrite: over 無法核實 Trakt may show the app's own earlier
/// write, which must never be taken for the origin (6, new High 1).
pub fn step(origin: ShowOrigin, t: &TraktState, season: u32, ops: &[WriteOp]) -> Step {
    if matches!(origin, ShowOrigin::Unverified(_)) {
        return Step::Other;
    }
    match origin_after(origin, t, season, ops) {
        after if after == origin => Step::Other,
        ShowOrigin::Unknown if origin.verified() => Step::Restore,
        after if after.verified() => Step::FirstOverwrite(after),
        _ => Step::Other,
    }
}

/// How a request came out, as far as the origin is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Applied,
    NotApplied,
}

/// What a 2xx reply to the show-rating request `atom` says about its one
/// item. Trakt answers with a count object (`added` for a rating, `deleted`
/// for a removal) of integers by type, and a `not_found` object of lists.
/// Only a reply that says it outright counts (review 5H5, 6H5):
/// * applied: the count of shows is 1, every other count 0, and nothing is
///   listed under `not_found`;
/// * not applied: the count of shows is 0 and the show is listed under
///   `not_found.shows`.
///
/// Anything else (cut off, not JSON, a count that is not an integer, 0 with
/// nothing not found) says nothing: None, the request is held until a
/// read-back or the owner.
pub fn answer_of_2xx(response: &Value, atom: &Atom) -> Option<Answer> {
    let key = match atom {
        Atom::ShowRating { .. } => "added",
        Atom::RemoveShowRating => "deleted",
        _ => return None,
    };
    let counts = response.get(key)?.as_object()?;
    let mut shows = None;
    for (k, v) in counts {
        let n = v.as_u64()?;
        if k == "shows" {
            shows = Some(n);
        } else if n != 0 {
            return None;
        }
    }
    let not_found = response.get("not_found")?.as_object()?;
    let mut missing = 0;
    for v in not_found.values() {
        missing += v.as_array()?.len();
    }
    let missing_shows = not_found.get("shows")?.as_array()?;
    match (shows?, missing, missing_shows.as_slice()) {
        (1, 0, []) => Some(Answer::Applied),
        (0, 1, [show]) if show["ids"]["trakt"].as_u64().is_some_and(|id| id != 0) => Some(Answer::NotApplied),
        _ => None,
    }
}

/// Only settle a rejection when the one missing show is the submitted show.
pub(crate) fn answer_of_2xx_for_show(response: &Value, atom: &Atom, show_id: u64) -> Option<Answer> {
    let answer = answer_of_2xx(response, atom)?;
    if answer == Answer::NotApplied && response["not_found"]["shows"][0]["ids"]["trakt"].as_u64() != Some(show_id) {
        return None;
    }
    Some(answer)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pending {
    Overwrite,
    Restore,
}

impl Pending {
    /// `old_overwrite` / `old_restore` (version 5's bindings of older
    /// requests) are gone after migration 6: anything else waits on nothing
    /// this module would move.
    fn parse(s: &str) -> Option<Pending> {
        Some(match s {
            "overwrite" => Pending::Overwrite,
            "restore" => Pending::Restore,
            _ => return None,
        })
    }
}

/// The origin of one show's rating for one account; an unverified one left
/// by an older version when this account has none (shown, never restored).
/// A waiting origin reads as its value: the planner never uses it, because
/// its request's item is on hold.
pub fn show_origin(db: &Db, account: &str, show_id: u64) -> Result<ShowOrigin> {
    let row = |acc: &str| -> Result<Option<(String, Option<i64>)>> {
        Ok(db
            .conn
            .query_row("SELECT state, value FROM show_origins WHERE account_id = ?1 AND show_id = ?2", params![acc, show_id as i64], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?)
    };
    let mine = if account.is_empty() { None } else { row(account)? };
    Ok(match mine.or(row("")?) {
        Some((s, _)) if s == "none" => ShowOrigin::None,
        Some((s, Some(v))) if s == "value" => ShowOrigin::Value(v as u8),
        Some((_, v)) => ShowOrigin::Unverified(v.map(|v| v as u8)),
        None => ShowOrigin::Unknown,
    })
}

/// Does this account's origin of the show wait on any request?
fn waiting(db: &Db, account: &str, show_id: u64) -> Result<bool> {
    Ok(db
        .conn
        .query_row("SELECT 1 FROM show_origins WHERE account_id = ?1 AND show_id = ?2 AND pending IS NOT NULL", params![account, show_id as i64], |_| Ok(()))
        .optional()?
        .is_some())
}

/// What the origin waits for, if it waits on exactly this request.
fn waits_on(db: &Db, account: &str, show_id: u64, request_id: &str) -> Result<Option<Pending>> {
    let p: Option<String> = db
        .conn
        .query_row("SELECT pending FROM show_origins WHERE account_id = ?1 AND show_id = ?2 AND request_id = ?3", params![account, show_id as i64, request_id], |r| r.get(0))
        .optional()?;
    Ok(p.as_deref().and_then(Pending::parse))
}

/// 沒有原分 → 暫存, 已確認 → 還原中. In the transaction that journals the
/// show-rating request `request_id` (`gate::post`): if the journal entry is
/// not written, neither is this.
pub fn on_send(db: &Db, account: &str, show_id: u64, request_id: &str, s: Step) -> Result<()> {
    ensure!(!account.is_empty(), "沒有 Trakt 帳號，不記原分");
    if waiting(db, account, show_id)? {
        bail!("整部評分上一筆送出還沒有結果（待對帳），這次不送");
    }
    match s {
        Step::Other => {}
        Step::FirstOverwrite(o) => {
            let (state, value) = match o {
                ShowOrigin::None => ("none", None),
                ShowOrigin::Value(v) => ("value", Some(v as i64)),
                _ => bail!("只記得下 Trakt 讀回的原分"),
            };
            // only where this account has no origin at all: a 無法核實 one
            // (this account's, or one under no account) is never replaced
            ensure!(show_origin(db, account, show_id)? == ShowOrigin::Unknown, "這部劇已經有原分，不重記");
            db.conn.execute(
                "INSERT INTO show_origins(account_id, show_id, state, value, recorded_at, pending, request_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'overwrite', ?6)",
                params![account, show_id as i64, state, value, now(), request_id],
            )?;
        }
        Step::Restore => {
            let n = db.conn.execute(
                "UPDATE show_origins SET pending = 'restore', request_id = ?3
                 WHERE account_id = ?1 AND show_id = ?2 AND state IN ('none', 'value') AND pending IS NULL",
                params![account, show_id as i64, request_id],
            )?;
            ensure!(n == 1, "沒有記下的原分可以還原");
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum To {
    /// 已確認: kept, waits on nothing
    Confirmed,
    /// 沒有原分: withdrawn or restored
    Forgotten,
}

fn move_to(db: &Db, account: &str, show_id: u64, request_id: &str, to: To) -> Result<()> {
    let sql = match to {
        To::Confirmed => "UPDATE show_origins SET pending = NULL, request_id = NULL WHERE account_id = ?1 AND show_id = ?2 AND request_id = ?3",
        To::Forgotten => "DELETE FROM show_origins WHERE account_id = ?1 AND show_id = ?2 AND request_id = ?3",
    };
    let n = db.conn.execute(sql, params![account, show_id as i64, request_id])?;
    ensure!(n == 1, "整部評分的原分不在等這筆請求");
    Ok(())
}

/// In the transaction that ends the journal entry of the show-rating
/// request `request_id` (`gate::post`). `None`: no clear answer — the
/// origin keeps waiting, its item is on hold. Only the request the origin
/// waits on moves it.
pub fn on_answer(db: &Db, account: &str, show_id: u64, request_id: &str, a: Option<Answer>) -> Result<()> {
    let Some(a) = a else { return Ok(()) };
    let to = match (waits_on(db, account, show_id, request_id)?, a) {
        (Some(Pending::Overwrite), Answer::Applied) | (Some(Pending::Restore), Answer::NotApplied) => To::Confirmed,
        (Some(Pending::Overwrite), Answer::NotApplied) | (Some(Pending::Restore), Answer::Applied) => To::Forgotten,
        (None, _) => return Ok(()),
    };
    move_to(db, account, show_id, request_id, to)
}

/// In the transaction that ends the `rating:show` hold of `request_id`
/// because a read-back taken after the request shows it
/// (`store::resolve_holds`): the request was applied.
pub fn on_read_back(db: &Db, account: &str, show_id: u64, request_id: &str) -> Result<()> {
    let to = match waits_on(db, account, show_id, request_id)? {
        None => return Ok(()),
        Some(Pending::Overwrite) => To::Confirmed,
        // whatever season ratings the read-back shows (4H2)
        Some(Pending::Restore) => To::Forgotten,
    };
    move_to(db, account, show_id, request_id, to)
}

/// In the transaction that ends the `rating:show` hold of `request_id`
/// because the owner checked Trakt and found it is not there
/// (`store::release_hold`): the request was not applied.
pub fn on_release(db: &Db, account: &str, show_id: u64, request_id: &str) -> Result<()> {
    let to = match waits_on(db, account, show_id, request_id)? {
        None => return Ok(()),
        Some(Pending::Overwrite) => To::Forgotten,
        Some(Pending::Restore) => To::Confirmed,
    };
    move_to(db, account, show_id, request_id, to)
}

/// A waiting origin whose request is neither held nor still out cannot be
/// settled by anything: 無法核實, so it does not block the show rating
/// forever. Run when no request is out (`gate::recover`). Returns how many.
/// Nothing this version does leaves such an origin (the model checker
/// requires it never fires); it is the last guard, not a path.
pub fn repair(db: &Db) -> Result<usize> {
    Ok(db.conn.execute(
        "UPDATE show_origins SET state = 'unverified', pending = NULL, request_id = NULL
         WHERE pending IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM holds h WHERE h.request_id = show_origins.request_id AND h.item = 'rating:show'
                             AND h.account_id = show_origins.account_id AND h.trakt_id = show_origins.show_id)
           AND NOT EXISTS (SELECT 1 FROM write_log l WHERE l.request_id = show_origins.request_id AND l.outcome = 'sending')",
        [],
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Kind, Mapping};
    use crate::store;
    use crate::trakt::write::Target;
    use serde_json::json;

    fn t(show: Option<u8>, season: Option<u8>) -> TraktState {
        TraktState { show_rating: show, rating: season, ..Default::default() }
    }

    /// (pending, request id) of the origin of ("me", 5)
    fn pend(db: &Db) -> (Option<String>, Option<String>) {
        db.conn
            .query_row("SELECT pending, request_id FROM show_origins WHERE account_id = 'me' AND show_id = 5", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .unwrap()
            .unwrap_or((None, None))
    }

    fn origin(db: &Db) -> ShowOrigin {
        show_origin(db, "me", 5).unwrap()
    }

    #[test]
    fn the_step_of_a_request() {
        let set8 = [WriteOp::SetShowRating { value: 8 }];
        let restore5 = [WriteOp::RemoveSeasonRating { season: 1 }, WriteOp::SetShowRating { value: 5 }];
        assert_eq!(step(ShowOrigin::Unknown, &t(Some(5), Some(8)), 1, &set8), Step::FirstOverwrite(ShowOrigin::Value(5)));
        assert_eq!(step(ShowOrigin::Unknown, &t(None, Some(8)), 1, &set8), Step::FirstOverwrite(ShowOrigin::None));
        assert_eq!(step(ShowOrigin::Value(5), &t(Some(8), Some(9)), 1, &[WriteOp::SetShowRating { value: 9 }]), Step::Other);
        assert_eq!(step(ShowOrigin::Value(5), &t(Some(8), Some(8)), 1, &restore5), Step::Restore);
        assert_eq!(step(ShowOrigin::Unknown, &t(Some(8), Some(8)), 1, &[WriteOp::RemoveSeasonRating { season: 1 }]), Step::Other);
        // 6, new High 1: over 無法核實 Trakt may show the app's own earlier
        // write; it is never taken for the origin
        assert_eq!(step(ShowOrigin::Unverified(Some(4)), &t(Some(8), Some(9)), 1, &[WriteOp::SetShowRating { value: 9 }]), Step::Other);
        assert_eq!(step(ShowOrigin::Unverified(None), &t(Some(4), Some(8)), 1, &set8), Step::Other);
    }

    /// 5H5, 6H5: only a reply that counts this one show says anything.
    #[test]
    fn what_a_2xx_reply_says() {
        let set = Atom::ShowRating { value: 8 };
        let remove = Atom::RemoveShowRating;
        let nf = |shows: Value| json!({"movies": [], "shows": shows, "seasons": [], "episodes": []});
        let counts = |shows: Value| json!({"movies": 0, "shows": shows, "seasons": 0, "episodes": 0});
        assert_eq!(answer_of_2xx(&json!({"added": counts(json!(1)), "not_found": nf(json!([]))}), &set), Some(Answer::Applied));
        assert_eq!(answer_of_2xx(&json!({"added": {"shows": 1}, "not_found": {"shows": []}}), &set), Some(Answer::Applied));
        assert_eq!(answer_of_2xx(&json!({"deleted": counts(json!(1)), "not_found": nf(json!([]))}), &remove), Some(Answer::Applied));
        assert_eq!(answer_of_2xx(&json!({"added": counts(json!(0)), "not_found": nf(json!([{"ids": {"trakt": 5}}]))}), &set), Some(Answer::NotApplied));
        for (unreadable, atom) in [
            (Value::Null, &set),
            (json!({}), &set),
            (json!("ok"), &set),
            (json!({"not_found": nf(json!([]))}), &set),
            // a count of the other kind: a rating answered as a removal, and back
            (json!({"deleted": counts(json!(1)), "not_found": nf(json!([]))}), &set),
            (json!({"added": counts(json!(1)), "not_found": nf(json!([]))}), &remove),
            // 6H5: the count does not say this show was taken
            (json!({"added": {"shows": "?"}, "not_found": {"shows": []}}), &set),
            (json!({"added": counts(json!(0)), "not_found": nf(json!([]))}), &set),
            (json!({"added": {}, "not_found": nf(json!([]))}), &set),
            (json!({"added": counts(json!(2)), "not_found": nf(json!([]))}), &set),
            (json!({"added": {"shows": 1, "seasons": 1}, "not_found": nf(json!([]))}), &set),
            (json!({"added": {"shows": -1}, "not_found": nf(json!([]))}), &set),
            (json!({"added": {"shows": 1.0}, "not_found": nf(json!([]))}), &set),
            // taken and not found at once, or something else not found
            (json!({"added": counts(json!(1)), "not_found": nf(json!([{"ids": {"trakt": 5}}]))}), &set),
            (json!({"added": counts(json!(0)), "not_found": {"shows": [], "seasons": [{"number": 1}]}}), &set),
            (json!({"added": {"shows": 1}, "not_found": {"seasons": []}}), &set),
            (json!({"added": {"shows": 1}, "not_found": {"shows": "none"}}), &set),
            (json!({"added": {"shows": 1}, "not_found": {"shows": [], "seasons": 3}}), &set),
            (json!({"added": 1, "not_found": nf(json!([]))}), &set),
        ] {
            assert_eq!(answer_of_2xx(&unreadable, atom), None, "{unreadable}");
        }
        assert_eq!(answer_of_2xx(&json!({"added": counts(json!(1)), "not_found": nf(json!([]))}), &Atom::SeasonRating { season: 1, value: 8 }), None);
    }

    #[test]
    fn rejection_must_identify_only_the_submitted_show() {
        let set = Atom::ShowRating { value: 8 };
        let missing = |shows: Value| json!({"added":{"shows":0}, "not_found":{"shows":shows}});
        let one = missing(json!([{"ids":{"trakt":5}}]));
        assert_eq!(answer_of_2xx_for_show(&one, &set, 5), Some(Answer::NotApplied));
        assert_eq!(answer_of_2xx_for_show(&one, &set, 6), None);
        for shows in [json!([null]), json!([{}]), json!([{"ids":{"trakt":5}}, {"ids":{"trakt":6}}])] {
            assert_eq!(answer_of_2xx_for_show(&missing(shows), &set, 5), None);
        }
    }

    /// Every arrow of the diagram above, each by its own request.
    #[test]
    fn every_transition() {
        let db = Db::open_in_memory().unwrap();
        // 沒有原分 → 暫存 → 已確認 (applied)
        on_send(&db, "me", 5, "r10", Step::FirstOverwrite(ShowOrigin::Value(5))).unwrap();
        assert_eq!((origin(&db), pend(&db)), (ShowOrigin::Value(5), (Some("overwrite".into()), Some("r10".into()))));
        on_answer(&db, "me", 5, "r99", Some(Answer::NotApplied)).unwrap();
        on_answer(&db, "me", 6, "r10", Some(Answer::NotApplied)).unwrap();
        on_answer(&db, "other", 5, "r10", Some(Answer::NotApplied)).unwrap();
        assert_eq!(pend(&db).0.as_deref(), Some("overwrite"), "another request, show or account does not move it");
        on_answer(&db, "me", 5, "r10", None).unwrap();
        assert_eq!(pend(&db).0.as_deref(), Some("overwrite"), "no answer: it waits");
        assert!(on_send(&db, "me", 5, "r11", Step::Other).is_err(), "nothing else is sent while it waits");
        on_answer(&db, "me", 5, "r10", Some(Answer::Applied)).unwrap();
        assert_eq!((origin(&db), pend(&db)), (ShowOrigin::Value(5), (None, None)));
        assert!(on_send(&db, "me", 5, "r11", Step::FirstOverwrite(ShowOrigin::Value(8))).is_err(), "an origin is never recorded twice");
        // 已確認 → 還原中 → 已確認 (not applied)
        on_send(&db, "me", 5, "r12", Step::Restore).unwrap();
        assert_eq!(pend(&db).0.as_deref(), Some("restore"));
        on_release(&db, "me", 5, "r10").unwrap();
        assert_eq!(pend(&db).0.as_deref(), Some("restore"), "the release of an older request's hold does not move it");
        on_release(&db, "me", 5, "r12").unwrap();
        assert_eq!((origin(&db), pend(&db)), (ShowOrigin::Value(5), (None, None)));
        // 已確認 → 還原中 → 沒有原分 (已還原), whatever the read-back shows of seasons (4H2)
        on_send(&db, "me", 5, "r13", Step::Restore).unwrap();
        on_read_back(&db, "me", 5, "r12").unwrap();
        assert_eq!(pend(&db).0.as_deref(), Some("restore"), "a read-back for another request does not move it");
        on_read_back(&db, "me", 5, "r13").unwrap();
        assert_eq!(origin(&db), ShowOrigin::Unknown);
        assert!(on_send(&db, "me", 5, "r14", Step::Restore).is_err(), "nothing to restore");
        // 沒有原分 → 暫存 → 沒有原分 (撤回)
        on_send(&db, "me", 5, "r15", Step::FirstOverwrite(ShowOrigin::None)).unwrap();
        assert_eq!(origin(&db), ShowOrigin::None, "'there was no show rating' survives SQLite");
        on_release(&db, "me", 5, "r15").unwrap();
        assert_eq!(origin(&db), ShowOrigin::Unknown);
        // 已確認 (None) → 還原中 → 沒有原分, by the answer
        on_send(&db, "me", 5, "r16", Step::FirstOverwrite(ShowOrigin::None)).unwrap();
        on_read_back(&db, "me", 5, "r16").unwrap();
        on_send(&db, "me", 5, "r17", Step::Restore).unwrap();
        on_answer(&db, "me", 5, "r17", Some(Answer::Applied)).unwrap();
        assert_eq!(origin(&db), ShowOrigin::Unknown);
        // 暫存 → 沒有原分 by an answer (4xx, not_found, 中止)
        on_send(&db, "me", 5, "r18", Step::FirstOverwrite(ShowOrigin::Value(3))).unwrap();
        on_answer(&db, "me", 5, "r18", Some(Answer::NotApplied)).unwrap();
        assert_eq!(origin(&db), ShowOrigin::Unknown);
        // nothing waits: ending a hold changes nothing
        on_release(&db, "me", 5, "r18").unwrap();
        on_read_back(&db, "me", 5, "r18").unwrap();
        assert!(on_send(&db, "", 5, "r19", Step::Other).is_err(), "no account, no origin");
    }

    /// 6, new High 2: 無法核實 is never moved, never replaced, never lost —
    /// whatever the app's later requests and their outcomes.
    #[test]
    fn an_unverified_origin_is_never_moved_nor_replaced() {
        let db = Db::open_in_memory().unwrap();
        db.conn.execute("INSERT INTO show_origins(account_id, show_id, state, value, recorded_at) VALUES ('me', 5, 'unverified', 5, 'n')", []).unwrap();
        db.conn.execute("INSERT INTO show_origins(account_id, show_id, state, value, recorded_at) VALUES ('', 6, 'unverified', 4, 'n')", []).unwrap();
        for (show, want) in [(5, ShowOrigin::Unverified(Some(5))), (6, ShowOrigin::Unverified(Some(4)))] {
            assert!(on_send(&db, "me", show, "r1", Step::FirstOverwrite(ShowOrigin::Value(7))).is_err(), "show {show}: not replaced");
            assert!(on_send(&db, "me", show, "r1", Step::Restore).is_err(), "show {show}: never restored");
            on_send(&db, "me", show, "r2", Step::Other).unwrap();
            for a in [Some(Answer::Applied), Some(Answer::NotApplied), None] {
                on_answer(&db, "me", show, "r2", a).unwrap();
            }
            on_read_back(&db, "me", show, "r2").unwrap();
            on_release(&db, "me", show, "r2").unwrap();
            assert_eq!(show_origin(&db, "me", show).unwrap(), want, "show {show}");
        }
        assert_eq!(repair(&db).unwrap(), 0);
    }

    #[test]
    fn origins_are_per_account_and_old_ones_are_never_trusted() {
        let db = Db::open_in_memory().unwrap();
        on_send(&db, "me", 5, "r1", Step::FirstOverwrite(ShowOrigin::Value(6))).unwrap();
        on_answer(&db, "me", 5, "r1", Some(Answer::Applied)).unwrap();
        assert_eq!(show_origin(&db, "me", 5).unwrap(), ShowOrigin::Value(6));
        assert_eq!(show_origin(&db, "someone-else", 5).unwrap(), ShowOrigin::Unknown, "per Trakt account");
        // an origin migrated from version 2 has no account: shown as
        // unverified to whoever is logged in, never adopted (2H6), and no
        // account records its own over it (6)
        db.conn.execute("INSERT INTO show_origins(account_id, show_id, state, value, recorded_at) VALUES ('', 7, 'unverified', 4, 'n')", []).unwrap();
        assert_eq!(show_origin(&db, "me", 7).unwrap(), ShowOrigin::Unverified(Some(4)));
        assert!(on_send(&db, "me", 7, "r2", Step::FirstOverwrite(ShowOrigin::Value(9))).is_err());
        assert_eq!(show_origin(&db, "other", 7).unwrap(), ShowOrigin::Unverified(Some(4)), "not moved to anyone");
        on_release(&db, "", 7, "r2").unwrap();
        assert_eq!(show_origin(&db, "other", 7).unwrap(), ShowOrigin::Unverified(Some(4)), "never moved by a hold");
    }

    fn target() -> Target {
        Target { kind: Kind::Show, trakt_id: 5, title: "x".into() }
    }

    /// SQLite itself refuses to end or repoint the hold of the request a
    /// waiting origin belongs to; a hold of another request is free.
    #[test]
    fn a_waiting_origin_cannot_lose_its_hold() {
        let db = Db::open_in_memory().unwrap();
        on_send(&db, "me", 5, "r3", Step::FirstOverwrite(ShowOrigin::Value(5))).unwrap();
        store::add_hold(&db, "me", &target(), &Atom::ShowRating { value: 8 }, "unknown", 1, 1, "r3").unwrap();
        let delete = || db.conn.execute("DELETE FROM holds WHERE item = 'rating:show'", []);
        assert!(delete().is_err(), "the origin has to be settled first");
        assert!(db.conn.execute("UPDATE holds SET request_id = 'r4'", []).is_err(), "nor pointed at another request");
        assert!(store::add_hold(&db, "me", &target(), &Atom::ShowRating { value: 9 }, "unknown", 1, 1, "r4").is_err(), "nor replaced");
        let id = store::holds(&db).unwrap()[0].id;
        assert!(store::release_hold(&db, id).unwrap(), "the owner's release settles it in the same transaction");
        assert_eq!(origin(&db), ShowOrigin::Unknown, "released: withdrawn");
        assert!(store::holds(&db).unwrap().is_empty());
        // a hold the origin does not wait on can go
        on_send(&db, "me", 5, "r5", Step::FirstOverwrite(ShowOrigin::Value(5))).unwrap();
        store::add_hold(&db, "me", &target(), &Atom::ShowRating { value: 8 }, "unknown", 1, 1, "r6").unwrap();
        assert_eq!(delete().unwrap(), 1);
        assert_eq!(pend(&db).1.as_deref(), Some("r5"), "a hold of another request does not settle it");
        assert_eq!(repair(&db).unwrap(), 1, "neither held nor out: nothing can settle it");
        assert_eq!(origin(&db), ShowOrigin::Unverified(Some(5)));
    }

    /// Hold ids are never handed out again, and a newer request for the
    /// same item gets a new row: an id seen on a page means one request (5H3).
    #[test]
    fn a_hold_id_means_one_request() {
        let db = Db::open_in_memory().unwrap();
        store::add_hold(&db, "me", &target(), &Atom::ShowRating { value: 8 }, "unknown", 1, 1, "r1").unwrap();
        let first = store::holds(&db).unwrap()[0].id;
        assert!(store::release_hold(&db, first).unwrap());
        store::add_hold(&db, "me", &target(), &Atom::ShowRating { value: 9 }, "unknown", 2, 1, "r2").unwrap();
        let second = store::holds(&db).unwrap()[0].id;
        assert_ne!(first, second, "not reused after a delete");
        store::add_hold(&db, "me", &target(), &Atom::ShowRating { value: 7 }, "sent", 3, 1, "r3").unwrap();
        let third = store::holds(&db).unwrap()[0].id;
        assert_ne!(second, third, "a newer request is a new row");
        assert!(!store::release_hold(&db, first).unwrap() && !store::release_hold(&db, second).unwrap(), "stale ids release nothing");
        assert_eq!(store::holds(&db).unwrap().len(), 1);
    }

    /// 5H4, as the report ran it: a read-back compared with hold r1 (first
    /// overwrite 8) is handed in after r1 was settled and the restore r2 of
    /// the same show is held. It settles nothing.
    #[test]
    fn a_read_back_for_a_hold_that_is_gone_settles_nothing() {
        let db = Db::open_in_memory().unwrap();
        let m: Mapping = serde_json::from_value(json!({"status": "manual", "kind": "show", "trakt_id": 5, "season": 1})).unwrap();
        on_send(&db, "me", 5, "r1", Step::FirstOverwrite(ShowOrigin::Value(5))).unwrap();
        store::add_hold(&db, "me", &target(), &Atom::ShowRating { value: 8 }, "unknown", 1, 1, "r1").unwrap();
        let one = store::before_read(&db, "me", Kind::Show, 5).unwrap(); // window one, right before it reads Trakt (8)
                                                                         // window two: its read-back shows 8, then the restore of 5 gets a 503
        let two = store::before_read(&db, "me", Kind::Show, 5).unwrap();
        assert_eq!(store::resolve_holds(&db, "me", &m, &t(Some(8), None), &two).unwrap(), 1);
        on_send(&db, "me", 5, "r2", Step::Restore).unwrap();
        store::add_hold(&db, "me", &target(), &Atom::ShowRating { value: 5 }, "unknown", 2, 1, "r2").unwrap();
        // window one goes on with its own read: r1 is gone, r2 was sent after the read
        assert_eq!(store::resolve_holds(&db, "me", &m, &t(Some(8), None), &one).unwrap(), 0);
        assert_eq!(store::resolve_holds(&db, "me", &m, &t(Some(5), None), &one).unwrap(), 0, "nor one that happens to show the restore's value");
        assert_eq!((origin(&db), pend(&db).1.as_deref()), (ShowOrigin::Value(5), Some("r2")));
        assert_eq!(store::holds(&db).unwrap().len(), 1);
    }
}
