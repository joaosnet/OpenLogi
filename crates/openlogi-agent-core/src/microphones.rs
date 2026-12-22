//! Microphone mute from a key or button: which microphones a press mutes, what
//! OpenLogi remembers about the mutes it made, and the notice that says so.
//!
//! [`MicrophoneMute`] makes the decisions over a [`MicrophoneSystem`], so the
//! rules are testable without touching a real microphone.
//! [`SystemMicrophones`] is the operating-system side the agent installs on
//! Windows.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use openlogi_core::config::{MicrophoneTargets, PrivacySettings};
use openlogi_hook::{
    Microphone, MicrophoneConnection, MicrophoneError, MuteState, SessionStart, set_microphone_mute,
};
use openlogi_ipc::NoticeKind;
use tracing::{info, warn};

use crate::notices::{NoticeLife, NoticeSlot};
use crate::observable::ObservableState;
use crate::privacy::Voice;
use crate::remembered::RememberedIds;

/// How often a held notice is checked against the operating system.
const HELD_CHECK_INTERVAL: Duration = Duration::from_secs(2);

/// The operating-system side of microphone mute. Injected so tests never touch
/// a real microphone.
pub trait MicrophoneSystem: Send + Sync {
    /// Every capture endpoint the operating system knows about.
    fn list(&self) -> Vec<Microphone>;
    /// Set one endpoint's system mute.
    fn set_mute(&self, id: &str, state: MuteState) -> Result<(), MicrophoneError>;
}

/// Knows no microphones; what an orchestrator has until the agent installs the
/// real one.
#[derive(Debug, Default)]
pub struct NoMicrophones;

impl MicrophoneSystem for NoMicrophones {
    fn list(&self) -> Vec<Microphone> {
        Vec::new()
    }

    fn set_mute(&self, _id: &str, _state: MuteState) -> Result<(), MicrophoneError> {
        Ok(())
    }
}

/// The real microphones, through `openlogi_hook`.
#[derive(Debug, Default)]
pub struct SystemMicrophones;

impl MicrophoneSystem for SystemMicrophones {
    fn list(&self) -> Vec<Microphone> {
        openlogi_hook::microphones()
    }

    fn set_mute(&self, id: &str, state: MuteState) -> Result<(), MicrophoneError> {
        set_microphone_mute(id, state)
    }
}

/// The connected microphones the settings select, in the order `all` lists them.
#[must_use]
pub fn targets<'a>(settings: &PrivacySettings, all: &'a [Microphone]) -> Vec<&'a Microphone> {
    all.iter()
        .filter(|microphone| mute_of(microphone).is_some())
        .filter(|microphone| match &settings.microphones {
            MicrophoneTargets::All => true,
            MicrophoneTargets::SystemDefault => microphone.system_default,
            MicrophoneTargets::Chosen => settings
                .chosen_microphones
                .iter()
                .any(|chosen| chosen.id == microphone.id),
        })
        .collect()
}

/// Muted only when there is at least one target and every target is muted.
#[must_use]
pub fn overall(targets: &[&Microphone]) -> MuteState {
    let all_muted = !targets.is_empty()
        && targets
            .iter()
            .all(|microphone| mute_of(microphone) == Some(MuteState::Muted));
    if all_muted {
        MuteState::Muted
    } else {
        MuteState::Live
    }
}

/// The mute state of a connected microphone; `None` when it is disconnected.
fn mute_of(microphone: &Microphone) -> Option<MuteState> {
    match microphone.connection {
        MicrophoneConnection::Connected { mute } => Some(mute),
        MicrophoneConnection::Disconnected => None,
    }
}

/// What one press did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToggleOutcome {
    /// The targets are now muted.
    Muted,
    /// The targets are now live.
    Live,
    /// No connected microphone matches the settings; nothing changed.
    NoTargets,
    /// Some microphone could not be changed; no notice was posted.
    Failed,
}

/// The settings and UI language a press reads, as last configured.
#[derive(Clone, Debug, Default)]
struct Snapshot {
    privacy: PrivacySettings,
    language: Option<String>,
}

/// The microphone mute service: one press toggles the selected microphones and
/// shows the notice, and a held notice follows the microphones.
pub struct MicrophoneMute {
    system: Arc<dyn MicrophoneSystem>,
    memory: Arc<dyn RememberedIds>,
    observable: Arc<ObservableState>,
    snapshot: Mutex<Snapshot>,
    /// Serialises the blocking operations, so two presses never interleave.
    gate: Mutex<()>,
    /// Whether a held notice is on the board, so the watcher need not look.
    held: AtomicBool,
}

impl MicrophoneMute {
    /// A service over `system`, remembering through `memory`, posting to `observable`.
    #[must_use]
    pub fn new(
        system: Arc<dyn MicrophoneSystem>,
        memory: Arc<dyn RememberedIds>,
        observable: Arc<ObservableState>,
    ) -> Self {
        Self {
            system,
            memory,
            observable,
            snapshot: Mutex::new(Snapshot::default()),
            gate: Mutex::new(()),
            held: AtomicBool::new(false),
        }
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

    /// The state the selected microphones are in, for the combined action:
    /// `None` when no connected microphone matches the settings. Blocking.
    #[must_use]
    pub fn condition(&self) -> Option<MuteState> {
        let snapshot = self.snapshot_copy();
        let all = self.system.list();
        let targets = targets(&snapshot.privacy, &all);
        (!targets.is_empty()).then(|| overall(&targets))
    }

    /// The names of the connected microphones the settings select. Blocking.
    #[must_use]
    pub fn target_names(&self) -> Vec<String> {
        let snapshot = self.snapshot_copy();
        let all = self.system.list();
        targets(&snapshot.privacy, &all)
            .iter()
            .map(|microphone| microphone.name.clone())
            .collect()
    }

    /// The settings and UI language last configured. Cheap.
    #[must_use]
    pub fn configured(&self) -> (PrivacySettings, Option<String>) {
        let snapshot = self.snapshot_copy();
        (snapshot.privacy, snapshot.language)
    }

    /// The action: mute the targets if they are live, otherwise make them live.
    /// Blocking: call from a blocking thread.
    pub fn toggle(&self) -> ToggleOutcome {
        self.switch(None, Voice::Own)
    }

    /// Makes the targets `wanted` (muted or live), or flips them when `None`.
    /// `voice` decides which notice a success posts. Blocking.
    pub fn switch(&self, wanted: Option<MuteState>, voice: Voice) -> ToggleOutcome {
        let _gate = self.gate_guard();
        let snapshot = self.snapshot_copy();
        let all = self.system.list();
        let targets = targets(&snapshot.privacy, &all);
        if targets.is_empty() {
            info!("no connected microphone matches the mute settings");
            return ToggleOutcome::NoTargets;
        }
        let names: Vec<String> = targets.iter().map(|m| m.name.clone()).collect();
        let goal = wanted.unwrap_or_else(|| {
            if overall(&targets) == MuteState::Muted {
                MuteState::Live
            } else {
                MuteState::Muted
            }
        });
        let unmute = goal == MuteState::Live;
        let mut memory = self.memory.load();
        let mut failed = false;
        for target in &targets {
            if unmute {
                match self.system.set_mute(&target.id, MuteState::Live) {
                    Ok(()) => {
                        memory.remove(&target.id);
                    }
                    Err(error) => {
                        warn!(microphone = %target.id, %error, "could not unmute a microphone");
                        failed = true;
                    }
                }
            } else if mute_of(target) == Some(MuteState::Live) {
                match self.system.set_mute(&target.id, MuteState::Muted) {
                    Ok(()) => {
                        memory.insert(target.id.clone());
                    }
                    Err(error) => {
                        warn!(microphone = %target.id, %error, "could not mute a microphone");
                        failed = true;
                    }
                }
            }
        }
        self.memory.save(&memory);
        if failed {
            return ToggleOutcome::Failed;
        }
        match voice {
            Voice::Own => self.announce(&snapshot, unmute, names),
            Voice::Quiet => self.announce_quietly(&snapshot, unmute, names),
        }
        if unmute {
            ToggleOutcome::Live
        } else {
            ToggleOutcome::Muted
        }
    }

    /// Posts the notice of the current state as a press would, for a combined
    /// action whose other half failed or had nothing to change. Blocking.
    pub fn announce_condition(&self) {
        let _gate = self.gate_guard();
        let snapshot = self.snapshot_copy();
        let all = self.system.list();
        let targets = targets(&snapshot.privacy, &all);
        if targets.is_empty() {
            return;
        }
        let names = targets.iter().map(|m| m.name.clone()).collect();
        let unmute = overall(&targets) == MuteState::Live;
        self.announce(&snapshot, unmute, names);
    }

    /// The agent started. Blocking.
    pub fn session_started(&self, session: SessionStart) {
        let _gate = self.gate_guard();
        let snapshot = self.snapshot_copy();
        if session == SessionStart::New && !snapshot.privacy.keep_after_restart {
            self.unmute_remembered();
        }
        let all = self.system.list();
        let targets = targets(&snapshot.privacy, &all);
        if snapshot.privacy.notices
            && snapshot.privacy.keep_notice
            && overall(&targets) == MuteState::Muted
        {
            let names = targets.iter().map(|m| m.name.clone()).collect();
            self.put_notice(
                NoticeLife::Held,
                NoticeKind::MicrophonesMuted { microphones: names },
                snapshot.language,
            );
        } else {
            self.clear_held_notice();
        }
    }

    /// One step of the held-notice watcher: clears the held notice once the
    /// microphones are no longer all muted. Blocking; a no-op when nothing is held.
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
        let targets = targets(&snapshot.privacy, &all);
        if overall(&targets) != MuteState::Muted {
            self.clear_held_notice();
        }
    }

    /// Whether a held notice is up. Cheap.
    #[must_use]
    pub fn holds_notice(&self) -> bool {
        self.held.load(Ordering::SeqCst)
    }

    /// Unmutes the remembered microphones that are still muted, then forgets them all.
    fn unmute_remembered(&self) {
        let remembered = self.memory.load();
        let all = self.system.list();
        for id in &remembered {
            let muted_now = all.iter().any(|microphone| {
                microphone.id == *id && mute_of(microphone) == Some(MuteState::Muted)
            });
            if !muted_now {
                continue;
            }
            if let Err(error) = self.system.set_mute(id, MuteState::Live) {
                warn!(microphone = %id, %error, "could not unmute a microphone left muted");
            }
        }
        self.memory.save(&BTreeSet::new());
    }

    /// The notice of a press made as one half of a combined action: no timed
    /// notice, only the held one that an off keeps while it is wanted.
    fn announce_quietly(&self, snapshot: &Snapshot, unmute: bool, microphones: Vec<String>) {
        if !unmute && snapshot.privacy.notices && snapshot.privacy.keep_notice {
            self.put_notice(
                NoticeLife::Held,
                NoticeKind::MicrophonesMuted { microphones },
                snapshot.language.clone(),
            );
        } else {
            self.clear_held_notice();
        }
    }

    /// Posts the notice for a press, or clears the held one when notices are off.
    fn announce(&self, snapshot: &Snapshot, unmute: bool, microphones: Vec<String>) {
        if !snapshot.privacy.notices {
            self.clear_held_notice();
        } else if unmute {
            self.put_notice(
                NoticeLife::Timed,
                NoticeKind::MicrophonesLive { microphones },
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
                NoticeKind::MicrophonesMuted { microphones },
                snapshot.language.clone(),
            );
        }
    }

    fn put_notice(&self, life: NoticeLife, kind: NoticeKind, language: Option<String>) {
        self.observable
            .notices()
            .put(NoticeSlot::Microphones, life, kind, language);
        self.held.store(life == NoticeLife::Held, Ordering::SeqCst);
    }

    fn clear_held_notice(&self) {
        self.observable
            .notices()
            .clear_held(NoticeSlot::Microphones);
        self.held.store(false, Ordering::SeqCst);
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

    /// Runs [`Self::check_held`] every [`HELD_CHECK_INTERVAL`] while a held notice is up.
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
                warn!(%error, "the held microphone check failed");
            }
        }
    }
}

#[cfg(test)]
mod tests;
