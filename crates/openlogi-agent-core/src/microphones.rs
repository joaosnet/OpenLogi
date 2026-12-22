//! Microphone mute from a key or button: which microphones a press mutes, what
//! OpenLogi remembers about the mutes it made, and the notice that says so.
//!
//! [`MicrophoneMute`] makes the decisions over a [`MicrophoneSystem`], so the
//! rules are testable without touching a real microphone.
//! [`SystemMicrophones`] is the operating-system side the agent installs on
//! Windows.

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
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

/// Remembers which microphones OpenLogi itself muted, across agent restarts.
pub trait MuteMemory: Send + Sync {
    /// The remembered endpoint ids. Empty when nothing is remembered.
    fn load(&self) -> BTreeSet<String>;
    /// Replace the remembered endpoint ids.
    fn save(&self, ids: &BTreeSet<String>);
}

/// Remembers in memory only: lost when the agent exits.
#[derive(Debug, Default)]
pub struct NoMuteMemory {
    ids: Mutex<BTreeSet<String>>,
}

impl MuteMemory for NoMuteMemory {
    fn load(&self) -> BTreeSet<String> {
        self.ids
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn save(&self, ids: &BTreeSet<String>) {
        self.ids
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone_from(ids);
    }
}

/// Remembers in a plain UTF-8 file, one endpoint id per line.
#[derive(Debug)]
pub struct FileMuteMemory {
    path: PathBuf,
}

impl FileMuteMemory {
    /// A memory kept in the file at `path`.
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl MuteMemory for FileMuteMemory {
    /// A missing or unreadable file is an empty memory.
    fn load(&self) -> BTreeSet<String> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => text
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect(),
            Err(error) => {
                if error.kind() != ErrorKind::NotFound {
                    warn!(path = %self.path.display(), %error, "could not read the muted microphones");
                }
                BTreeSet::new()
            }
        }
    }

    fn save(&self, ids: &BTreeSet<String>) {
        if let Err(error) = write_atomically(&self.path, ids) {
            warn!(path = %self.path.display(), %error, "could not save the muted microphones");
        }
    }
}

/// Writes the ids to a temporary file beside `path`, then renames it over `path`,
/// so a crash never leaves a half-written memory.
fn write_atomically(path: &Path, ids: &BTreeSet<String>) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut text = String::new();
    for id in ids {
        text.push_str(id);
        text.push('\n');
    }
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, text)?;
    std::fs::rename(&temporary, path)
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
    memory: Arc<dyn MuteMemory>,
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
        memory: Arc<dyn MuteMemory>,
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

    /// The action: mute the targets if they are live, otherwise make them live.
    /// Blocking: call from a blocking thread.
    pub fn toggle(&self) -> ToggleOutcome {
        let _gate = self.gate_guard();
        let snapshot = self.snapshot_copy();
        let all = self.system.list();
        let targets = targets(&snapshot.privacy, &all);
        if targets.is_empty() {
            info!("no connected microphone matches the mute settings");
            return ToggleOutcome::NoTargets;
        }
        let names: Vec<String> = targets.iter().map(|m| m.name.clone()).collect();
        let unmute = overall(&targets) == MuteState::Muted;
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
        self.announce(&snapshot, unmute, names);
        if unmute {
            ToggleOutcome::Live
        } else {
            ToggleOutcome::Muted
        }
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
