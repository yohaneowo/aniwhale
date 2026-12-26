//! The rules around the engine (owner 2026-11-27), in one place, owned by
//! one controller (phase 2A fix 1):
//! * BT is off unless the owner switched it on: no session, no DHT, no port
//!   until then, and switching it off stops everything at once;
//! * a torrent runs only while its episode plays: when playback ends it is
//!   taken out of the session (no more seeding), whatever happened;
//! * closing the app stops everything, for good.
//!
//! Review H01: the switch, the permission to start BT work and the engine
//! are one state behind one lock. Starting work reads the stored switch
//! inside that lock ([`Bt::admit`]), so a reading taken before the owner
//! switched off can never start an engine; switching off ([`Bt::switch`])
//! saves the switch, revokes every permit and closes the engine in one step;
//! a step of work that changes the engine ([`Bt::step`]) runs only while its
//! permit still holds. Closing the app ([`Bt::exit`]) revokes for good.
//!
//! Generic over the engine so the rules are tested without a network.

use anyhow::{bail, Result};
use std::sync::{Arc, Mutex};

/// What the controller needs from an engine.
pub trait Backend: Send + Sync + 'static {
    /// take one torrent out (stop seeding); files stay
    fn stop_torrent(&self, id: usize) -> Result<()>;
    /// torrents in the engine now
    fn torrents(&self) -> Vec<usize>;
    /// stop everything (DHT, listener, server, torrents); refuses new work
    /// before anything else
    fn close(&self);
}

pub const DISABLED: &str = "BT 沒有開啟（設定 → BT）";
pub const REVOKED: &str = "BT 在這一步之前被關掉了，沒有繼續";
pub const EXITING: &str = "app 正在關閉，BT 不再開始任何工作";

struct State<B> {
    engine: Option<Arc<B>>,
    /// bumped whenever BT is switched off or the app closes: every permit
    /// given before is void
    epoch: u64,
    exiting: bool,
}

pub struct Bt<B: Backend> {
    make: Box<dyn Fn() -> Result<B> + Send + Sync>,
    state: Mutex<State<B>>,
}

/// Permission for one piece of BT work (one play starting), given while BT
/// was on. Void once BT is switched off or the app closes.
pub struct Permit<B: Backend> {
    engine: Arc<B>,
    epoch: u64,
}

impl<B: Backend> Permit<B> {
    /// The engine, for work that does not change it (reading a torrent's
    /// file list): that work is cut off when the engine closes.
    pub fn engine(&self) -> &Arc<B> {
        &self.engine
    }
}

impl<B: Backend> Bt<B> {
    /// `make` starts an engine; only [`Bt::admit`] calls it, and only while
    /// the stored switch says on.
    pub fn new(make: impl Fn() -> Result<B> + Send + Sync + 'static) -> Self {
        Bt { make: Box::new(make), state: Mutex::new(State { engine: None, epoch: 0, exiting: false }) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State<B>> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn revoke(st: &mut State<B>) {
        st.epoch += 1;
        if let Some(e) = st.engine.take() {
            e.close();
        }
    }

    /// The owner's switch: `persist` saves it, then (off) `before_close`
    /// runs (the app takes each playing torrent out while its stats can be
    /// read), every permit is revoked and the engine closed, before this
    /// returns. Nothing can start BT work in between. If saving fails nothing
    /// changes.
    pub fn switch(&self, on: bool, persist: impl FnOnce() -> Result<()>, before_close: impl FnOnce()) -> Result<()> {
        let mut st = self.lock();
        if on && st.exiting {
            bail!(EXITING);
        }
        persist()?;
        if !on {
            before_close();
            Self::revoke(&mut st);
        }
        Ok(())
    }

    /// Start BT work. `read_switch` reads the stored switch now, inside the
    /// controller's lock: off means no engine (and a running one is
    /// stopped). On: the engine, started on first use, and a permit.
    pub fn admit(&self, read_switch: impl FnOnce() -> Result<bool>) -> Result<Permit<B>> {
        let mut st = self.lock();
        if st.exiting {
            bail!(EXITING);
        }
        if !read_switch()? {
            if st.engine.is_some() {
                Self::revoke(&mut st);
            }
            bail!(DISABLED);
        }
        let engine = match st.engine.as_ref() {
            Some(e) => e.clone(),
            None => {
                let e = Arc::new((self.make)()?);
                st.engine = Some(e.clone());
                e
            }
        };
        Ok(Permit { engine, epoch: st.epoch })
    }

    fn holds(st: &State<B>, p: &Permit<B>) -> bool {
        !st.exiting && st.epoch == p.epoch && st.engine.as_ref().is_some_and(|e| Arc::ptr_eq(e, &p.engine))
    }

    /// Does the permit still hold (BT not switched off, app not closing)?
    pub fn valid(&self, p: &Permit<B>) -> bool {
        Self::holds(&self.lock(), p)
    }

    /// One step that changes the engine (adding a torrent): only while the
    /// permit holds, and under the controller's lock, so a switch-off waits
    /// for the step and then stops what it did.
    pub fn step<T>(&self, p: &Permit<B>, f: impl FnOnce(&Arc<B>) -> Result<T>) -> Result<T> {
        let st = self.lock();
        if !Self::holds(&st, p) {
            bail!(if st.exiting { EXITING } else { REVOKED });
        }
        f(&p.engine)
    }

    /// The engine if it runs (never starts one).
    pub fn running(&self) -> Option<Arc<B>> {
        self.lock().engine.clone()
    }

    /// Stop the current engine before launching the installer. The caller
    /// holds media admission until launch fails or the process exits.
    pub fn stop_for_update(&self) {
        Self::revoke(&mut self.lock());
    }

    /// The app closes: everything stops now, and no BT work starts again.
    pub fn exit(&self) {
        let mut st = self.lock();
        st.exiting = true;
        Self::revoke(&mut st);
    }

    /// Hold this while an episode plays from torrent `id`; dropping it
    /// (playback ended, an error, a panic) stops that torrent.
    pub fn seeding_guard(&self, p: &Permit<B>, id: usize) -> SeedingGuard<B> {
        SeedingGuard { engine: p.engine.clone(), id, stopped: false }
    }
}

pub struct SeedingGuard<B: Backend> {
    engine: Arc<B>,
    id: usize,
    stopped: bool,
}

impl<B: Backend> SeedingGuard<B> {
    pub fn id(&self) -> usize {
        self.id
    }
    pub fn engine(&self) -> &Arc<B> {
        &self.engine
    }
    /// Stop now and say whether it worked (the guard is then spent).
    pub fn stop(mut self) -> Result<()> {
        self.stopped = true;
        self.engine.stop_torrent(self.id)
    }
}

impl<B: Backend> Drop for SeedingGuard<B> {
    fn drop(&mut self) {
        if !self.stopped {
            let _ = self.engine.stop_torrent(self.id);
        }
    }
}

impl Backend for crate::engine::Engine {
    fn stop_torrent(&self, id: usize) -> Result<()> {
        self.stop(id)
    }
    fn torrents(&self) -> Vec<usize> {
        self.running()
    }
    fn close(&self) {
        self.close_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    #[derive(Default)]
    struct Fake {
        torrents: Mutex<Vec<usize>>,
        closed: AtomicBool,
        closes: AtomicUsize,
    }
    impl Fake {
        fn add(&self, id: usize) -> Result<usize> {
            if self.closed.load(Ordering::SeqCst) {
                bail!("closed");
            }
            self.torrents.lock().unwrap().push(id);
            Ok(id)
        }
    }
    impl Backend for Fake {
        fn stop_torrent(&self, id: usize) -> Result<()> {
            self.torrents.lock().unwrap().retain(|x| *x != id);
            Ok(())
        }
        fn torrents(&self) -> Vec<usize> {
            self.torrents.lock().unwrap().clone()
        }
        fn close(&self) {
            self.closed.store(true, Ordering::SeqCst);
            self.torrents.lock().unwrap().clear();
            self.closes.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn counted() -> (Arc<Bt<Fake>>, Arc<AtomicUsize>) {
        let made = Arc::new(AtomicUsize::new(0));
        let m = made.clone();
        (
            Arc::new(Bt::new(move || {
                m.fetch_add(1, Ordering::SeqCst);
                Ok(Fake::default())
            })),
            made,
        )
    }

    #[test]
    fn preparing_an_update_revokes_permits_without_reopening_an_exiting_app() {
        let (bt, made) = counted();
        let old = bt.admit(|| Ok(true)).unwrap();
        bt.stop_for_update();
        assert!(!bt.valid(&old));
        assert!(old.engine().closed.load(Ordering::SeqCst));
        let new = bt.admit(|| Ok(true)).unwrap();
        assert!(bt.valid(&new));
        assert_eq!(made.load(Ordering::SeqCst), 2);
        bt.exit();
        bt.stop_for_update();
        assert_eq!(bt.admit(|| Ok(true)).err().unwrap().to_string(), EXITING);
    }

    #[test]
    fn off_means_no_engine_at_all() {
        let (bt, made) = counted();
        for _ in 0..3 {
            assert_eq!(bt.admit(|| Ok(false)).err().unwrap().to_string(), DISABLED);
        }
        assert!(bt.running().is_none());
        assert_eq!(made.load(Ordering::SeqCst), 0, "never started while off");
    }

    #[test]
    fn on_starts_one_engine_and_off_stops_it() {
        let (bt, made) = counted();
        let p = bt.admit(|| Ok(true)).unwrap();
        let again = bt.admit(|| Ok(true)).unwrap();
        assert!(Arc::ptr_eq(p.engine(), again.engine()));
        assert_eq!(made.load(Ordering::SeqCst), 1);
        bt.step(&p, |e| e.add(1)).unwrap();
        bt.step(&again, |e| e.add(2)).unwrap();
        // the owner switches BT off: everything stops at once
        let saved = AtomicBool::new(false);
        bt.switch(
            false,
            || {
                saved.store(true, Ordering::SeqCst);
                Ok(())
            },
            || {},
        )
        .unwrap();
        assert!(saved.load(Ordering::SeqCst));
        assert_eq!(p.engine().closes.load(Ordering::SeqCst), 1);
        assert!(p.engine().torrents().is_empty());
        assert!(bt.running().is_none());
        assert!(!bt.valid(&p) && !bt.valid(&again));
        assert_eq!(bt.step(&p, |e| e.add(3)).unwrap_err().to_string(), REVOKED);
    }

    /// H01: the play command read the switch, then waited (here: inside
    /// `read_switch`) while the owner switched BT off. The switch-off waits
    /// for it and then stops the engine it got; the play's next step is
    /// refused; nothing runs after the switch-off returned.
    #[test]
    fn h01_a_play_that_read_the_switch_before_it_was_turned_off_starts_nothing_after() {
        let (bt, made) = counted();
        let stored = Arc::new(AtomicBool::new(true));
        let (reading_tx, reading_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let (next_tx, next_rx) = mpsc::channel::<()>();
        let (b, s) = (bt.clone(), stored.clone());
        let play = std::thread::spawn(move || {
            let p = b.admit(|| {
                let v = s.load(Ordering::SeqCst); // reads "on"
                reading_tx.send(()).unwrap();
                go_rx.recv().unwrap(); // paused between reading and starting
                Ok(v)
            });
            let p = p.unwrap();
            next_rx.recv().unwrap();
            // the next step: add the torrent
            b.step(&p, |e| e.add(7))
        });
        reading_rx.recv().unwrap();
        let (b, s) = (bt.clone(), stored.clone());
        let off = std::thread::spawn(move || {
            b.switch(
                false,
                || {
                    s.store(false, Ordering::SeqCst);
                    Ok(())
                },
                || {},
            )
        });
        std::thread::sleep(Duration::from_millis(100));
        assert!(!off.is_finished(), "the switch-off waits for the start in progress");
        go_tx.send(()).unwrap();
        off.join().unwrap().unwrap();
        next_tx.send(()).unwrap();
        let r = play.join().unwrap();
        assert_eq!(r.unwrap_err().to_string(), REVOKED, "the torrent is never added");
        assert!(bt.running().is_none(), "no engine runs after the owner switched BT off");
        assert_eq!(made.load(Ordering::SeqCst), 1);
        // and a later play reads "off": nothing starts at all
        assert!(bt.admit(|| Ok(stored.load(Ordering::SeqCst))).is_err());
        assert_eq!(made.load(Ordering::SeqCst), 1);
    }

    /// H01: the switch-off came first; a play that read "on" earlier and
    /// only now asks for the engine reads the switch again and gets nothing.
    #[test]
    fn h01_an_old_reading_cannot_start_an_engine_after_the_switch_off() {
        let (bt, made) = counted();
        let stored = AtomicBool::new(true);
        let p = bt.admit(|| Ok(stored.load(Ordering::SeqCst))).unwrap();
        bt.switch(
            false,
            || {
                stored.store(false, Ordering::SeqCst);
                Ok(())
            },
            || {},
        )
        .unwrap();
        assert!(bt.admit(|| Ok(stored.load(Ordering::SeqCst))).is_err());
        assert!(bt.step(&p, |e| e.add(1)).is_err());
        assert!(bt.running().is_none());
        assert_eq!(made.load(Ordering::SeqCst), 1);
        // switching on again and playing again works
        bt.switch(
            true,
            || {
                stored.store(true, Ordering::SeqCst);
                Ok(())
            },
            || {},
        )
        .unwrap();
        let p = bt.admit(|| Ok(stored.load(Ordering::SeqCst))).unwrap();
        bt.step(&p, |e| e.add(2)).unwrap();
        assert_eq!(made.load(Ordering::SeqCst), 2);
    }

    /// H01: closing the app stops everything and is final.
    #[test]
    fn h01_closing_the_app_stops_everything_for_good() {
        let (bt, made) = counted();
        let p = bt.admit(|| Ok(true)).unwrap();
        bt.step(&p, |e| e.add(1)).unwrap();
        bt.exit();
        assert!(p.engine().torrents().is_empty());
        assert_eq!(p.engine().closes.load(Ordering::SeqCst), 1);
        assert_eq!(bt.admit(|| Ok(true)).err().unwrap().to_string(), EXITING);
        assert!(bt.switch(true, || Ok(()), || {}).is_err());
        assert!(bt.step(&p, |e| e.add(2)).is_err());
        bt.exit(); // twice is fine
        assert_eq!(made.load(Ordering::SeqCst), 1);
        assert!(bt.running().is_none());
    }

    #[test]
    fn a_switch_that_cannot_be_saved_changes_nothing() {
        let (bt, _) = counted();
        let p = bt.admit(|| Ok(true)).unwrap();
        assert!(bt.switch(false, || bail!("正在送出到 Trakt"), || {}).is_err());
        assert!(bt.valid(&p), "still on: the setting was not saved");
        assert!(bt.running().is_some());
    }

    #[test]
    fn the_end_of_playback_stops_seeding_whatever_happens() {
        let (bt, _) = counted();
        let p = bt.admit(|| Ok(true)).unwrap();
        let e = p.engine().clone();
        e.torrents.lock().unwrap().extend([7, 8]);
        // normal end
        bt.seeding_guard(&p, 7).stop().unwrap();
        assert_eq!(e.torrents(), vec![8]);
        // an error path: the guard is dropped
        {
            let _g = bt.seeding_guard(&p, 8);
        }
        assert!(e.torrents().is_empty());
        // a panic while playing
        e.torrents.lock().unwrap().push(9);
        let g = bt.seeding_guard(&p, 9);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _g = g;
            panic!("player thread died");
        }));
        assert!(r.is_err());
        assert!(e.torrents().is_empty());
    }

    #[test]
    fn a_failed_start_is_reported_and_retried_next_time() {
        let n = Arc::new(AtomicUsize::new(0));
        let m = n.clone();
        let bt = Bt::new(move || {
            if m.fetch_add(1, Ordering::SeqCst) == 0 {
                bail!("port in use")
            }
            Ok(Fake::default())
        });
        assert!(bt.admit(|| Ok(true)).is_err());
        assert!(bt.admit(|| Ok(true)).is_ok());
    }
}
