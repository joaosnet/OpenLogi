//! Which programs used a camera, and when: a short list kept on this computer,
//! with a notice each time a use starts.
//!
//! `CameraUses` decides what a report changes and takes the time as an argument.
//! [`CameraUseLog`] adds the settings, the notice and the file.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use openlogi_core::config::PrivacySettings;
use openlogi_ipc::{CameraUse, CameraUseEnd, CameraUseReport, CameraWatch, NoticeKind};
use tracing::warn;

use crate::observable::ObservableState;

/// How many uses are kept. The oldest finished ones go first.
const KEPT: usize = 50;

/// A program that starts the same camera again within this many seconds continues one
/// use. A new monitor can start with an empty report and list the current uses right
/// after it, which must not end them. Kept short, so two photos in a row are two uses.
const SAME_USE_SECONDS: u64 = 1;

/// One process using one camera, as the operating system reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraUser {
    /// The process id, which tells unnamed programs apart.
    pub process_id: u32,
    /// The program's executable, or `None` when it closed before it could be read.
    pub program: Option<PathBuf>,
    /// The camera's stable id.
    pub camera_id: String,
    /// The camera's display name.
    pub camera: String,
}

/// Who a recorded use belongs to. Several processes of one program count as one, and
/// the whole path tells programs with the same file name apart. Never saved: the file
/// holds only the name.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Identity {
    program: Result<PathBuf, u32>,
    camera_id: String,
}

impl Identity {
    fn of(user: &CameraUser) -> Self {
        Self {
            program: user.program.clone().ok_or(user.process_id),
            camera_id: user.camera_id.clone(),
        }
    }
}

/// The executable's file name without its extension.
fn program_name(user: &CameraUser) -> Option<String> {
    let stem = user.program.as_deref()?.file_stem()?;
    Some(stem.to_string_lossy().into_owned())
}

/// A recorded use. A use loaded from the file has no identity, so it never continues.
#[derive(Debug)]
struct Entry {
    identity: Option<Identity>,
    recorded: CameraUse,
}

impl Entry {
    fn in_use(&self) -> bool {
        self.recorded.ended == CameraUseEnd::InUse
    }

    /// Whether a use by `identity` at `now` is this one going on.
    fn continues(&self, identity: &Identity, now: u64) -> bool {
        self.identity.as_ref() == Some(identity)
            && match self.recorded.ended {
                CameraUseEnd::InUse => true,
                CameraUseEnd::At(ended) => now.saturating_sub(ended) <= SAME_USE_SECONDS,
                CameraUseEnd::Unknown => false,
            }
    }
}

/// The recorded uses, newest first.
#[derive(Debug, Default)]
struct CameraUses {
    entries: Vec<Entry>,
}

impl CameraUses {
    /// The uses of an earlier run. One that was still going on has no known end.
    fn from_earlier_run(recorded: Vec<CameraUse>) -> Self {
        let mut uses = Self {
            entries: recorded
                .into_iter()
                .map(|recorded| Entry {
                    identity: None,
                    recorded,
                })
                .collect(),
        };
        uses.lose_track();
        uses.forget_oldest();
        uses
    }

    /// Brings the list in line with `users`, everyone using a camera at `now` (seconds
    /// since the Unix epoch). Returns the uses that started.
    fn report(&mut self, users: &[CameraUser], now: u64) -> Vec<CameraUse> {
        let current: Vec<Identity> = users.iter().map(Identity::of).collect();
        for entry in &mut self.entries {
            let gone = entry
                .identity
                .as_ref()
                .is_none_or(|identity| !current.contains(identity));
            if entry.in_use() && gone {
                entry.recorded.ended = CameraUseEnd::At(now);
            }
        }
        let mut started = Vec::new();
        for (user, identity) in users.iter().zip(current) {
            if let Some(entry) = self
                .entries
                .iter_mut()
                .find(|entry| entry.continues(&identity, now))
            {
                entry.recorded.ended = CameraUseEnd::InUse;
                continue;
            }
            let recorded = CameraUse {
                program: program_name(user),
                camera: user.camera.clone(),
                started: now,
                ended: CameraUseEnd::InUse,
            };
            started.push(recorded.clone());
            self.entries.insert(
                0,
                Entry {
                    identity: Some(identity),
                    recorded,
                },
            );
        }
        self.forget_oldest();
        started
    }

    /// Nobody watches any more: the end of a use still going on stays unknown.
    fn lose_track(&mut self) {
        for entry in &mut self.entries {
            if entry.in_use() {
                entry.recorded.ended = CameraUseEnd::Unknown;
            }
        }
    }

    /// Forgets every use that ended.
    fn clear(&mut self) {
        self.entries.retain(Entry::in_use);
    }

    /// What [`Self::clear`] would leave.
    fn going_on(&self) -> Vec<CameraUse> {
        self.entries
            .iter()
            .filter(|entry| entry.in_use())
            .map(|entry| entry.recorded.clone())
            .collect()
    }

    /// Drops the oldest finished uses above [`KEPT`].
    fn forget_oldest(&mut self) {
        while self.entries.len() > KEPT {
            let Some(oldest) = self.entries.iter().rposition(|entry| !entry.in_use()) else {
                return;
            };
            self.entries.remove(oldest);
        }
    }

    fn recorded(&self) -> Vec<CameraUse> {
        self.entries
            .iter()
            .map(|entry| entry.recorded.clone())
            .collect()
    }
}

/// The setting as the watcher needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatchSetting {
    /// Whether camera use should be watched.
    pub enabled: bool,
    /// Grows each time the setting is turned on or off, so a watcher also notices that
    /// it went off and on again since it last looked.
    pub revision: u64,
}

/// Which monitor a report comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Monitor {
    /// The [`WatchSetting::revision`] it was started for.
    pub revision: u64,
    /// Its place in the order the monitors started, from 1.
    pub number: u64,
}

/// Everything behind the log's lock.
struct State {
    settings: PrivacySettings,
    language: Option<String>,
    uses: CameraUses,
    revision: u64,
    watch: CameraWatch,
    /// The number of the newest monitor that reported. Older ones are no longer listened
    /// to.
    monitor: u64,
}

impl State {
    fn watch_setting(&self) -> WatchSetting {
        WatchSetting {
            enabled: self.settings.camera_use,
            revision: self.revision,
        }
    }

    fn report(&self) -> CameraUseReport {
        CameraUseReport {
            watch: self.watch,
            uses: self.uses.recorded(),
        }
    }
}

/// Records camera use while the setting is on, and tells the user when one starts.
pub struct CameraUseLog {
    state: Mutex<State>,
    /// Signalled when the setting is turned on or off.
    switched: Condvar,
    /// Where the list is kept between runs. `None` keeps it for this run only.
    file: Option<PathBuf>,
    observable: Arc<ObservableState>,
}

impl CameraUseLog {
    /// A log that continues the list in `file`. It records nothing until
    /// [`Self::configure`] turns it on.
    #[must_use]
    pub fn new(file: Option<PathBuf>, observable: Arc<ObservableState>) -> Self {
        let earlier = file.as_deref().map_or_default(load);
        Self {
            state: Mutex::new(State {
                settings: PrivacySettings::default(),
                language: None,
                uses: CameraUses::from_earlier_run(earlier),
                revision: 0,
                watch: CameraWatch::Off,
                monitor: 0,
            }),
            switched: Condvar::new(),
            file,
            observable,
        }
    }

    /// Takes the current privacy settings and the language for notices.
    pub fn configure(&self, settings: PrivacySettings, language: Option<String>) {
        let mut state = self.state();
        let switched = state.settings.camera_use != settings.camera_use;
        state.settings = settings;
        state.language = language;
        if !switched {
            return;
        }
        state.revision += 1;
        if state.settings.camera_use {
            state.watch = CameraWatch::Starting;
        } else {
            state.watch = CameraWatch::Off;
            state.uses.lose_track();
            self.save(&state.uses);
        }
        self.switched.notify_all();
    }

    /// The setting now.
    #[must_use]
    pub fn watch_setting(&self) -> WatchSetting {
        self.state().watch_setting()
    }

    /// Waits until the setting is no longer at `revision`, for at most `patience`, and
    /// returns it.
    #[must_use]
    pub fn wait_for_switch(&self, revision: u64, patience: Duration) -> WatchSetting {
        let (state, _) = self
            .switched
            .wait_timeout_while(self.state(), patience, |state| state.revision == revision)
            .unwrap_or_else(PoisonError::into_inner);
        state.watch_setting()
    }

    /// Takes whether a monitor works, for the setting at `revision`. Ignored when the
    /// setting changed since.
    pub fn set_watched(&self, revision: u64, watched: bool) {
        let mut state = self.state();
        if state.settings.camera_use && state.revision == revision {
            state.watch = if watched {
                CameraWatch::Watching
            } else {
                CameraWatch::Unavailable
            };
        }
    }

    /// Records a report from `monitor`: `users` is everyone using a camera at `now`, in
    /// seconds since the Unix epoch.
    ///
    /// Ignored while the setting is off, and from a monitor started before the setting
    /// was last turned on. One that reports after a newer one did is ignored too: it is
    /// being replaced, and its list can be out of date.
    pub fn report(&self, monitor: Monitor, users: &[CameraUser], now: u64) {
        let mut state = self.state();
        if !state.settings.camera_use
            || monitor.revision != state.revision
            || monitor.number < state.monitor
        {
            return;
        }
        state.monitor = monitor.number;
        let before = state.uses.recorded();
        let started = state.uses.report(users, now);
        if state.uses.recorded() != before {
            self.save(&state.uses);
        }
        if !state.settings.notices {
            return;
        }
        for CameraUse {
            program, camera, ..
        } in started
        {
            self.observable.notices().post(
                NoticeKind::CameraInUse { program, camera },
                state.language.clone(),
            );
        }
    }

    /// The recorded uses, newest first, and whether new ones are being seen.
    #[must_use]
    pub fn uses(&self) -> CameraUseReport {
        self.state().report()
    }

    /// Forgets every use that ended and returns the ones still going on.
    ///
    /// # Errors
    ///
    /// The file could not be replaced. Every use is kept then, because the old file
    /// would bring them back at the next start.
    pub fn clear(&self) -> std::io::Result<CameraUseReport> {
        let mut state = self.state();
        self.write(&state.uses.going_on())?;
        state.uses.clear();
        Ok(state.report())
    }

    fn save(&self, uses: &CameraUses) {
        if let Err(error) = self.write(&uses.recorded()) {
            warn!(%error, "could not save the camera uses");
        }
    }

    fn write(&self, uses: &[CameraUse]) -> std::io::Result<()> {
        self.file
            .as_deref()
            .map_or(Ok(()), |path| write_atomically(path, uses))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // A panic mid-update leaves at worst a use without its end.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The uses in the file at `path`. A missing or unreadable file is an empty list.
fn load(path: &Path) -> Vec<CameraUse> {
    let read = std::fs::read(path)
        .and_then(|bytes| serde_json::from_slice(&bytes).map_err(std::io::Error::from));
    match read {
        Ok(uses) => uses,
        Err(error) => {
            if error.kind() != ErrorKind::NotFound {
                warn!(path = %path.display(), %error, "could not read the camera uses");
            }
            Vec::new()
        }
    }
}

/// Writes the uses to a temporary file beside `path`, then renames it over `path`, so a
/// crash never leaves a half-written list. A failure leaves no temporary file.
fn write_atomically(path: &Path, uses: &[CameraUse]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("tmp");
    let bytes = serde_json::to_vec(uses)?;
    let replaced =
        std::fs::write(&temporary, bytes).and_then(|()| std::fs::rename(&temporary, path));
    if replaced.is_err()
        && let Err(error) = std::fs::remove_file(&temporary)
        && error.kind() != ErrorKind::NotFound
    {
        warn!(path = %temporary.display(), %error, "could not remove a temporary file");
    }
    replaced
}

#[cfg(test)]
mod tests;
