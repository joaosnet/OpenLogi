//! Camera power from a key or button: which cameras a press turns off or on,
//! what OpenLogi remembers about the cameras it turned off, and the notice that
//! says so.
//!
//! [`CameraSwitch`] makes the decisions over a [`CameraSystem`], so the rules
//! are testable without touching a real camera. [`SystemCameras`] is the
//! operating-system side the agent installs on Windows.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use openlogi_core::config::{CameraTargets, PrivacySettings};
use openlogi_hook::{
    CameraConnection, CameraError, CameraPower, SessionStart, SystemCamera, request_camera_power,
    system_cameras,
};
use openlogi_ipc::NoticeKind;
use tracing::{info, warn};

use crate::notices::{NoticeLife, NoticeSlot};
use crate::observable::ObservableState;
use crate::privacy::Voice;
use crate::remembered::RememberedIds;

/// How often a held notice is checked against the operating system.
const HELD_CHECK_INTERVAL: Duration = Duration::from_secs(2);

/// The operating-system side of camera power. Injected so tests never touch a
/// real camera.
pub trait CameraSystem: Send + Sync {
    /// Every physical camera the operating system knows about.
    fn list(&self) -> Vec<SystemCamera>;
    /// Set one camera's power.
    fn request(&self, instance_id: &str, power: CameraPower) -> Result<(), CameraError>;
}

/// Knows no cameras; what an orchestrator has until the agent installs the real
/// one.
#[derive(Debug, Default)]
pub struct NoCameras;

impl CameraSystem for NoCameras {
    fn list(&self) -> Vec<SystemCamera> {
        Vec::new()
    }

    fn request(&self, _instance_id: &str, _power: CameraPower) -> Result<(), CameraError> {
        Err(CameraError::Unsupported)
    }
}

/// The real cameras, through `openlogi_hook`.
#[derive(Debug, Default)]
pub struct SystemCameras;

impl CameraSystem for SystemCameras {
    fn list(&self) -> Vec<SystemCamera> {
        system_cameras()
    }

    fn request(&self, instance_id: &str, power: CameraPower) -> Result<(), CameraError> {
        request_camera_power(instance_id, power)
    }
}

/// How long a switch waits for the operating system to settle: `tries` checks,
/// `step` apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Patience {
    /// The pause between two checks.
    pub step: Duration,
    /// How many checks to make before giving up.
    pub tries: u32,
}

impl Default for Patience {
    fn default() -> Self {
        Self {
            step: Duration::from_millis(250),
            tries: 20,
        }
    }
}

/// The cameras a press acts on: the connected ones the settings select, in the
/// order `all` lists them. Disconnected cameras are never targets.
#[must_use]
pub fn camera_targets<'a>(
    settings: &PrivacySettings,
    all: &'a [SystemCamera],
) -> Vec<&'a SystemCamera> {
    all.iter()
        .filter(|camera| power_of(camera).is_some())
        .filter(|camera| match settings.cameras {
            CameraTargets::All => true,
            CameraTargets::Chosen => settings
                .chosen_cameras
                .iter()
                .any(|chosen| chosen.id == camera.id),
        })
        .collect()
}

/// Off only when there is at least one target and every target is off.
#[must_use]
pub fn cameras_overall(targets: &[&SystemCamera]) -> CameraPower {
    let all_off = !targets.is_empty()
        && targets
            .iter()
            .all(|camera| power_of(camera) == Some(CameraPower::Off));
    if all_off {
        CameraPower::Off
    } else {
        CameraPower::On
    }
}

/// The power of a connected camera; `None` when it is disconnected.
fn power_of(camera: &SystemCamera) -> Option<CameraPower> {
    match camera.connection {
        CameraConnection::Connected { power } => Some(power),
        CameraConnection::Disconnected => None,
    }
}

/// Whether a camera is at `goal`. A camera that is gone or disconnected counts
/// as off, and never as on.
fn at_goal(now: Option<&SystemCamera>, goal: CameraPower) -> bool {
    match now.map(|camera| camera.connection) {
        Some(CameraConnection::Connected { power }) => power == goal,
        _ => goal == CameraPower::Off,
    }
}

/// Whether every camera in `ids` is at `goal` in `list`.
fn all_at_goal(list: &[SystemCamera], ids: &[String], goal: CameraPower) -> bool {
    ids.iter()
        .all(|id| at_goal(list.iter().find(|camera| camera.id == *id), goal))
}

/// What one press did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchOutcome {
    /// The targets are now off.
    Off,
    /// The targets are now on.
    On,
    /// No connected camera matches the settings; nothing changed.
    NoTargets,
    /// Some camera did not reach its goal; a failure notice was posted when notices are on.
    Failed,
}

/// Something that holds the real camera open and must let go before it is
/// switched off.
pub trait CameraUser: Send + Sync {
    /// The real camera is about to be turned off: release it now.
    fn hold(&self);
    /// The real camera may be used again.
    fn resume(&self);
}

/// The settings and UI language a press reads, as last configured.
#[derive(Clone, Debug, Default)]
struct Snapshot {
    privacy: PrivacySettings,
    language: Option<String>,
}

/// The camera service: one press turns the selected cameras off or on and shows
/// the notice, and a held notice follows the cameras.
pub struct CameraSwitch {
    system: Arc<dyn CameraSystem>,
    memory: Arc<dyn RememberedIds>,
    observable: Arc<ObservableState>,
    patience: Patience,
    snapshot: Mutex<Snapshot>,
    /// Serialises the blocking operations, so two presses never interleave.
    gate: Mutex<()>,
    /// Whether a held notice is on the board, so the watcher need not look.
    held: AtomicBool,
    /// Holds the real camera open, when a virtual camera uses it.
    user: Mutex<Option<Arc<dyn CameraUser>>>,
}

impl CameraSwitch {
    /// A service over `system`, remembering through `memory`, posting to
    /// `observable`, waiting as `patience` says.
    #[must_use]
    pub fn new(
        system: Arc<dyn CameraSystem>,
        memory: Arc<dyn RememberedIds>,
        observable: Arc<ObservableState>,
        patience: Patience,
    ) -> Self {
        Self {
            system,
            memory,
            observable,
            patience,
            snapshot: Mutex::new(Snapshot::default()),
            gate: Mutex::new(()),
            held: AtomicBool::new(false),
            user: Mutex::new(None),
        }
    }

    /// Sets the user that holds the real camera. Until it is set, nothing is
    /// held or resumed.
    pub fn set_camera_user(&self, user: Arc<dyn CameraUser>) {
        *self.user.lock().unwrap_or_else(PoisonError::into_inner) = Some(user);
    }

    /// The new settings and UI language. Cheap (no system call): it may run under
    /// the orchestrator lock.
    pub fn configure(&self, settings: PrivacySettings, language: Option<String>) {
        let keep = settings.notices && settings.keep_notice;
        *self.snapshot_guard() = Snapshot {
            privacy: settings,
            language,
        };
        if !keep && self.holds_notice() {
            self.clear_held_notice();
        }
    }

    /// The power the selected cameras are in, for the combined action: `None`
    /// when no connected camera matches the settings. Blocking.
    #[must_use]
    pub fn condition(&self) -> Option<CameraPower> {
        let snapshot = self.snapshot_copy();
        let all = self.system.list();
        let targets = camera_targets(&snapshot.privacy, &all);
        (!targets.is_empty()).then(|| cameras_overall(&targets))
    }

    /// The names of the connected cameras the settings select. Blocking.
    #[must_use]
    pub fn target_names(&self) -> Vec<String> {
        let snapshot = self.snapshot_copy();
        let all = self.system.list();
        camera_targets(&snapshot.privacy, &all)
            .iter()
            .map(|camera| camera.name.clone())
            .collect()
    }

    /// The settings and UI language last configured. Cheap.
    #[must_use]
    pub fn configured(&self) -> (PrivacySettings, Option<String>) {
        let snapshot = self.snapshot_copy();
        (snapshot.privacy, snapshot.language)
    }

    /// The action: turn the targets off if they are on, otherwise turn them on.
    /// Blocking: call from a blocking thread.
    pub fn toggle(&self) -> SwitchOutcome {
        self.switch(None, Voice::Own)
    }

    /// Turns the targets `wanted` (off or on), or flips them when `None`. `voice`
    /// decides which notice a success posts. Blocking.
    pub fn switch(&self, wanted: Option<CameraPower>, voice: Voice) -> SwitchOutcome {
        let _gate = self.gate_guard();
        let snapshot = self.snapshot_copy();
        let all = self.system.list();
        let targets = camera_targets(&snapshot.privacy, &all);
        if targets.is_empty() {
            info!("no connected camera matches the camera settings");
            return SwitchOutcome::NoTargets;
        }
        let names: Vec<String> = targets.iter().map(|c| c.name.clone()).collect();
        let ids: Vec<String> = targets.iter().map(|c| c.id.clone()).collect();
        let goal = wanted.unwrap_or_else(|| {
            if cameras_overall(&targets) == CameraPower::Off {
                CameraPower::On
            } else {
                CameraPower::Off
            }
        });

        let pending: Vec<String> = targets
            .iter()
            .filter(|camera| power_of(camera) != Some(goal))
            .map(|camera| camera.id.clone())
            .collect();
        if goal == CameraPower::Off {
            self.user_hold();
        }
        let mut asked = Vec::new();
        let mut refused = Vec::new();
        for id in &pending {
            match self.system.request(id, goal) {
                Ok(()) => asked.push(id.clone()),
                Err(error) => {
                    warn!(camera = %id, %error, "could not switch a camera");
                    refused.push(id.clone());
                }
            }
        }
        // Always re-list after the requests: the listing taken before them is
        // stale for every camera that was just switched.
        let latest = if asked.is_empty() {
            self.system.list()
        } else {
            self.settle(all, &asked, goal)
        };
        let settled = refused.is_empty() && all_at_goal(&latest, &ids, goal);
        // The real camera may be used again when the targets came on, or when
        // turning them off failed and they are all still on.
        let resume = match goal {
            CameraPower::On => settled,
            CameraPower::Off => all_at_goal(&latest, &ids, CameraPower::On),
        };
        if resume {
            self.user_resume();
        }

        let mut memory = self.memory.load();
        match goal {
            CameraPower::Off => {
                for id in &pending {
                    if at_goal(latest.iter().find(|camera| camera.id == *id), goal) {
                        memory.insert(id.clone());
                    }
                }
            }
            CameraPower::On => {
                for id in &ids {
                    if at_goal(latest.iter().find(|camera| camera.id == *id), goal) {
                        memory.remove(id);
                    }
                }
            }
        }
        self.memory.save(&memory);

        if !settled {
            let mut unsettled = Vec::new();
            for (id, name) in ids.iter().zip(&names) {
                let reached = !refused.contains(id)
                    && at_goal(latest.iter().find(|camera| camera.id == *id), goal);
                if !reached {
                    unsettled.push(name.clone());
                }
            }
            self.post_failure(&snapshot, goal, unsettled);
            return SwitchOutcome::Failed;
        }
        match voice {
            Voice::Own => self.announce(&snapshot, goal, names),
            Voice::Quiet => self.announce_quietly(&snapshot, goal, names),
        }
        match goal {
            CameraPower::Off => SwitchOutcome::Off,
            CameraPower::On => SwitchOutcome::On,
        }
    }

    /// Posts the notice of the current state as a press would, for a combined
    /// action whose other half failed or had nothing to change. Blocking.
    pub fn announce_condition(&self) {
        let _gate = self.gate_guard();
        let snapshot = self.snapshot_copy();
        let all = self.system.list();
        let targets = camera_targets(&snapshot.privacy, &all);
        if targets.is_empty() {
            return;
        }
        let names = targets.iter().map(|c| c.name.clone()).collect();
        let goal = cameras_overall(&targets);
        self.announce(&snapshot, goal, names);
    }

    /// The agent started. Blocking.
    pub fn session_started(&self, session: SessionStart) {
        let _gate = self.gate_guard();
        let snapshot = self.snapshot_copy();
        if session == SessionStart::New && !snapshot.privacy.keep_after_restart {
            self.turn_on_remembered();
        }
        let all = self.system.list();
        let targets = camera_targets(&snapshot.privacy, &all);
        if snapshot.privacy.notices
            && snapshot.privacy.keep_notice
            && !targets.is_empty()
            && cameras_overall(&targets) == CameraPower::Off
        {
            let names = targets.iter().map(|c| c.name.clone()).collect();
            self.put_notice(
                NoticeLife::Held,
                NoticeKind::CamerasOff { cameras: names },
                snapshot.language,
            );
        } else {
            self.clear_held_notice();
        }
    }

    /// One step of the held-notice watcher: clears the held notice once the
    /// cameras are no longer all off. Blocking; a no-op when nothing is held.
    pub fn check_held(&self) {
        if !self.holds_notice() {
            return;
        }
        let _gate = self.gate_guard();
        if !self.holds_notice() {
            return;
        }
        let snapshot = self.snapshot_copy();
        let all = self.system.list();
        let targets = camera_targets(&snapshot.privacy, &all);
        if targets.is_empty() || cameras_overall(&targets) != CameraPower::Off {
            self.clear_held_notice();
        }
    }

    /// Whether a held notice is up. Cheap.
    #[must_use]
    pub fn holds_notice(&self) -> bool {
        self.held.load(Ordering::SeqCst)
    }

    /// Checks the cameras every `step` until all of `ids` are at `goal`, or the
    /// patience runs out. Returns the last listing taken.
    fn settle(
        &self,
        mut latest: Vec<SystemCamera>,
        ids: &[String],
        goal: CameraPower,
    ) -> Vec<SystemCamera> {
        for _ in 0..self.patience.tries {
            if all_at_goal(&latest, ids, goal) {
                break;
            }
            thread::sleep(self.patience.step);
            latest = self.system.list();
        }
        latest
    }

    /// Turns on the remembered cameras that are still off, then forgets them all.
    fn turn_on_remembered(&self) {
        let remembered = self.memory.load();
        let all = self.system.list();
        let mut asked = Vec::new();
        for id in &remembered {
            let off_now = all.iter().any(|camera| {
                camera.id == *id
                    && camera.connection
                        == CameraConnection::Connected {
                            power: CameraPower::Off,
                        }
            });
            if !off_now {
                continue;
            }
            match self.system.request(id, CameraPower::On) {
                Ok(()) => asked.push(id.clone()),
                Err(error) => {
                    warn!(camera = %id, %error, "could not turn on a camera left off");
                }
            }
        }
        if !asked.is_empty() {
            self.settle(all, &asked, CameraPower::On);
        }
        self.memory.save(&BTreeSet::new());
    }

    /// The notice of a press made as one half of a combined action: no timed
    /// notice, only the held one that an off keeps while it is wanted.
    fn announce_quietly(&self, snapshot: &Snapshot, goal: CameraPower, cameras: Vec<String>) {
        if goal == CameraPower::Off && snapshot.privacy.notices && snapshot.privacy.keep_notice {
            self.put_notice(
                NoticeLife::Held,
                NoticeKind::CamerasOff { cameras },
                snapshot.language.clone(),
            );
        } else {
            self.clear_held_notice();
        }
    }

    /// Posts the notice for a press, or clears the held one when notices are off.
    fn announce(&self, snapshot: &Snapshot, goal: CameraPower, cameras: Vec<String>) {
        if !snapshot.privacy.notices {
            self.clear_held_notice();
        } else if goal == CameraPower::On {
            self.put_notice(
                NoticeLife::Timed,
                NoticeKind::CamerasOn { cameras },
                snapshot.language.clone(),
            );
        } else {
            let life = if snapshot.privacy.keep_notice {
                NoticeLife::Held
            } else {
                NoticeLife::Timed
            };
            self.put_notice(
                life,
                NoticeKind::CamerasOff { cameras },
                snapshot.language.clone(),
            );
        }
    }

    /// Posts the timed failure notice for a switch that did not settle, naming the
    /// `cameras` that did not reach `goal`, when notices are on.
    fn post_failure(&self, snapshot: &Snapshot, goal: CameraPower, cameras: Vec<String>) {
        if !snapshot.privacy.notices {
            return;
        }
        let kind = match goal {
            CameraPower::Off => NoticeKind::CameraNotOff { cameras },
            CameraPower::On => NoticeKind::CameraNotOn { cameras },
        };
        self.put_notice(NoticeLife::Timed, kind, snapshot.language.clone());
    }

    fn put_notice(&self, life: NoticeLife, kind: NoticeKind, language: Option<String>) {
        self.observable
            .notices()
            .put(NoticeSlot::Cameras, life, kind, language);
        self.held.store(life == NoticeLife::Held, Ordering::SeqCst);
    }

    fn clear_held_notice(&self) {
        self.observable.notices().clear_held(NoticeSlot::Cameras);
        self.held.store(false, Ordering::SeqCst);
    }

    /// Tells the camera user to release the real camera, if one is set.
    fn user_hold(&self) {
        let user = self
            .user
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(user) = user {
            user.hold();
        }
    }

    /// Tells the camera user the real camera may be used again, if one is set.
    fn user_resume(&self) {
        let user = self
            .user
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(user) = user {
            user.resume();
        }
    }

    fn snapshot_guard(&self) -> MutexGuard<'_, Snapshot> {
        self.snapshot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn snapshot_copy(&self) -> Snapshot {
        self.snapshot_guard().clone()
    }

    fn gate_guard(&self) -> MutexGuard<'_, ()> {
        self.gate.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs [`Self::check_held`] every `HELD_CHECK_INTERVAL` while a held notice is up.
    /// Ends when the agent's runtime does.
    pub async fn watch_held(self: Arc<Self>) {
        let mut ticker = tokio::time::interval(HELD_CHECK_INTERVAL);
        loop {
            ticker.tick().await;
            if !self.holds_notice() {
                continue;
            }
            let service = Arc::clone(&self);
            if let Err(error) = tokio::task::spawn_blocking(move || service.check_held()).await {
                warn!(%error, "the held camera check failed");
            }
        }
    }
}

#[cfg(test)]
mod tests;
