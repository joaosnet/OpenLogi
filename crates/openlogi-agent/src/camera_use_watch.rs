//! Watches who uses the cameras while the setting is on, and hands every report to
//! the [`CameraUseLog`].
//!
//! The decisions live in [`Watch`], which starts the monitor through a closure, so the
//! tests drive it with a fake.

use std::cell::Cell;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use openlogi_agent_core::camera_use::{CameraUseLog, CameraUser, Monitor, WatchSetting};
use openlogi_camera::{CameraUseError, watch_camera_use};
use tracing::warn;

use crate::camera_owner::{Plan, Presence, plan};

/// How often the monitor is checked. A change of the setting does not wait for it.
const CHECK_PERIOD: Duration = Duration::from_secs(5);

/// How long a monitor is trusted. A new one reports the current users at once, which
/// makes up for a change the old one missed, for example when the camera service
/// restarted.
const RENEW_AFTER: Duration = Duration::from_mins(5);

/// Keeps a monitor of type `H` for as long as the setting is on. `start` gets the revision
/// of the setting that the monitor is for.
struct Watch<H, S> {
    start: S,
    held: Option<(H, Instant)>,
    /// The revision of the setting that the monitor was started for.
    revision: Option<u64>,
    /// The last failure reported, so a failure that repeats is logged once.
    last_error: Option<CameraUseError>,
}

impl<H, S: Fn(u64) -> Result<H, CameraUseError>> Watch<H, S> {
    fn new(start: S) -> Self {
        Self {
            start,
            held: None,
            revision: None,
            last_error: None,
        }
    }

    /// Whether a monitor is running.
    fn watching(&self) -> bool {
        self.held.is_some()
    }

    /// Makes the monitor match `setting`. Returns an error to log when this tick fails
    /// in a way the previous one did not.
    ///
    /// A setting that was switched since the last tick always gets a new monitor. When
    /// it went off and on, the log lost track of the uses, and only a new monitor
    /// reports the ones going on.
    fn tick(&mut self, setting: WatchSetting, now: Instant) -> Option<CameraUseError> {
        if self.revision.replace(setting.revision) != Some(setting.revision) {
            self.held = None;
            self.last_error = None;
        }
        let wanted = if setting.enabled {
            Presence::Present
        } else {
            Presence::Absent
        };
        // An old monitor counts as absent, but stays until its replacement works.
        let held = match &self.held {
            Some((_, started)) if now.duration_since(*started) < RENEW_AFTER => Presence::Present,
            Some(_) if wanted == Presence::Absent => Presence::Present,
            Some(_) | None => Presence::Absent,
        };
        match plan(wanted, held) {
            Plan::Nothing => None,
            Plan::Drop => {
                self.held = None;
                self.last_error = None;
                None
            }
            Plan::Create => match (self.start)(setting.revision) {
                Ok(monitor) => {
                    self.held = Some((monitor, now));
                    self.last_error = None;
                    None
                }
                Err(error) if self.last_error.as_ref() == Some(&error) => None,
                Err(error) => {
                    self.last_error = Some(error.clone());
                    Some(error)
                }
            },
        }
    }
}

/// Starts the thread that watches camera use while `log`'s setting is on.
///
/// Returns at once; a thread that cannot start is logged and nothing is recorded.
pub(crate) fn spawn(log: Arc<CameraUseLog>) {
    let spawned = std::thread::Builder::new()
        .name("openlogi-camera-use-watch".to_owned())
        .spawn(move || run(&log));
    if let Err(error) = spawned {
        warn!(%error, "could not start the camera use thread");
    }
}

/// Ticks forever, at once when the setting is switched, logging each new failure.
fn run(log: &Arc<CameraUseLog>) {
    let started = Cell::new(0);
    let mut watch = Watch::new(|revision| {
        let log = Arc::clone(log);
        let number = started.get() + 1;
        started.set(number);
        let monitor = Monitor { revision, number };
        watch_camera_use(move |users| log.report(monitor, &others(users), unix_now()))
    });
    let mut setting = log.watch_setting();
    loop {
        if let Some(error) = watch.tick(setting, Instant::now()) {
            warn!(%error, "camera use is not watched");
        }
        log.set_watched(setting.revision, watch.watching());
        setting = log.wait_for_switch(setting.revision, CHECK_PERIOD);
    }
}

/// Everyone but this process. The agent reads the real camera only for programs that use
/// the OpenLogi Camera, and those are listed themselves.
fn others(users: Vec<openlogi_camera::CameraUser>) -> Vec<CameraUser> {
    users
        .into_iter()
        .filter(|user| user.process_id != std::process::id())
        .map(|user| CameraUser {
            process_id: user.process_id,
            program: user.program,
            camera_id: user.camera_id,
            camera: user.camera,
        })
        .collect()
}

/// Seconds since the Unix epoch.
fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::time::Instant;

    use openlogi_camera::CameraUseError;

    use super::{RENEW_AFTER, Watch, WatchSetting, others};

    fn setting(enabled: bool, revision: u64) -> WatchSetting {
        WatchSetting { enabled, revision }
    }

    #[test]
    fn the_monitor_follows_the_setting_and_is_renewed() {
        let starts = Cell::new(0);
        let mut watch = Watch::new(|_| {
            starts.set(starts.get() + 1);
            Ok(())
        });
        let now = Instant::now();
        assert_eq!(watch.tick(setting(false, 0), now), None);
        assert_eq!(starts.get(), 0);
        watch.tick(setting(true, 1), now);
        watch.tick(setting(true, 1), now);
        assert_eq!(starts.get(), 1);
        watch.tick(setting(true, 1), now + RENEW_AFTER);
        assert_eq!(starts.get(), 2);
        watch.tick(setting(false, 2), now + RENEW_AFTER * 3);
        assert!(!watch.watching());
        assert_eq!(starts.get(), 2);
    }

    #[test]
    fn off_and_on_between_two_ticks_starts_a_monitor_for_the_new_setting() {
        let started = RefCell::new(Vec::new());
        let mut watch = Watch::new(|revision| {
            started.borrow_mut().push(revision);
            Ok(())
        });
        let now = Instant::now();
        watch.tick(setting(true, 1), now);
        watch.tick(setting(true, 3), now);
        assert_eq!(*started.borrow(), [1, 3]);
    }

    #[test]
    fn a_failed_renewal_keeps_the_old_monitor_and_is_reported_once() {
        let fails = Cell::new(false);
        let error = CameraUseError::Os("refused".to_owned());
        let mut watch = Watch::new(|_| {
            if fails.get() {
                Err(error.clone())
            } else {
                Ok(())
            }
        });
        let now = Instant::now();
        watch.tick(setting(true, 1), now);
        fails.set(true);
        let later = now + RENEW_AFTER;
        assert_eq!(watch.tick(setting(true, 1), later), Some(error.clone()));
        assert_eq!(watch.tick(setting(true, 1), later), None);
        assert!(watch.watching());
    }

    #[test]
    fn the_agent_does_not_report_itself() {
        let user = |process_id| openlogi_camera::CameraUser {
            camera_id: "cam".to_owned(),
            camera: "Webcam".to_owned(),
            process_id,
            program: None,
        };
        let own = std::process::id();
        let reported = others(vec![user(own), user(own + 1)]);
        assert_eq!(reported.len(), 1);
        assert_eq!(reported[0].process_id, own + 1);
    }
}
