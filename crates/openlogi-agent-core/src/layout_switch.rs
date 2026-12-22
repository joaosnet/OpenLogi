//! Keyboard-driven Windows input layout switching: which layout to switch to
//! when a keyboard connects or leaves, and the notice that says so.
//!
//! [`LayoutWatch`] makes the decisions over a [`LayoutSwitcher`], so the rules
//! are testable without touching the real layout. [`SystemLayoutSwitcher`] is
//! the operating-system side the agent installs on Windows.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use openlogi_core::config::{DisconnectLayout, InputLayoutId, LayoutSwitch};
use openlogi_hook::{InputLayout, InputLayoutSwitcher};
use openlogi_ipc::NoticeKind;
use tracing::warn;

use crate::observable::ObservableState;

/// How long a connect waits before switching: not at all.
pub(crate) const CONNECT_DELAY: Duration = Duration::ZERO;

/// How long a disconnect waits before switching back. A keyboard that drops and
/// returns within it causes no visible flip: its connect request replaces the
/// pending disconnect and finds the layout already right.
pub(crate) const DISCONNECT_GRACE: Duration = Duration::from_millis(1500);

/// How soon after leaving a keyboard may return and still count as the same
/// absence. Within it the disconnect switch may be still pending or just landing,
/// so the target being active says nothing about what was in use before.
pub const RETURN_WINDOW: Duration = Duration::from_secs(5);

/// Whether the user is told about a switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutNotice {
    /// No notice.
    Silent,
    /// Post a notice in the UI locale `language` (`None` follows the overlay host).
    Show {
        /// The UI locale the notice is written in.
        language: Option<String>,
    },
}

/// One switch the agent asks the operating system to make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutRequest {
    /// The layout to switch to.
    pub target: InputLayoutId,
    /// The name the notice shows for `target`.
    pub label: String,
    /// How long to wait before switching.
    pub delay: Duration,
    /// Whether the switch is announced once it is confirmed.
    pub notice: LayoutNotice,
}

/// The operating-system side of layout switching. Injected so tests never
/// touch the real layout.
pub trait LayoutSwitcher: Send + Sync {
    /// Every layout installed in the operating system.
    fn installed(&self) -> Vec<InputLayout>;
    /// The layout the operating system uses when no other applies.
    fn system_default(&self) -> Option<InputLayoutId>;
    /// The layout in use in the focused window.
    fn current(&self) -> Option<InputLayoutId>;
    /// Switch to the requested layout after its delay.
    fn request(&self, request: LayoutRequest);
}

/// Does nothing; what an orchestrator has until the agent installs the real one.
#[derive(Debug, Default)]
pub struct NoLayoutSwitcher;

impl LayoutSwitcher for NoLayoutSwitcher {
    fn installed(&self) -> Vec<InputLayout> {
        Vec::new()
    }

    fn system_default(&self) -> Option<InputLayoutId> {
        None
    }

    fn current(&self) -> Option<InputLayoutId> {
        None
    }

    fn request(&self, _request: LayoutRequest) {}
}

/// The real switcher: the `openlogi_hook` layout functions and worker. On a
/// confirmed switch with [`LayoutNotice::Show`] it posts
/// [`NoticeKind::LayoutSwitched`] through the notice board.
pub struct SystemLayoutSwitcher {
    observable: Arc<ObservableState>,
    switcher: InputLayoutSwitcher,
}

impl SystemLayoutSwitcher {
    /// Starts the switch thread. Notices go to `observable`.
    #[must_use]
    pub fn new(observable: Arc<ObservableState>) -> Self {
        Self {
            observable,
            switcher: InputLayoutSwitcher::start(),
        }
    }
}

impl LayoutSwitcher for SystemLayoutSwitcher {
    fn installed(&self) -> Vec<InputLayout> {
        openlogi_hook::installed_input_layouts()
    }

    fn system_default(&self) -> Option<InputLayoutId> {
        openlogi_hook::default_input_layout()
    }

    fn current(&self) -> Option<InputLayoutId> {
        openlogi_hook::current_input_layout()
    }

    fn request(&self, request: LayoutRequest) {
        let on_switched: Box<dyn FnOnce() + Send> = match request.notice {
            LayoutNotice::Silent => Box::new(|| {}),
            LayoutNotice::Show { language } => {
                let observable = Arc::clone(&self.observable);
                let layout = request.label;
                Box::new(move || {
                    observable
                        .notices()
                        .post(NoticeKind::LayoutSwitched { layout }, language);
                })
            }
        };
        self.switcher
            .request(request.target, request.delay, on_switched);
    }
}

/// Per device config key: the layout to return to for `Previous`, and when the
/// keyboard last left. Memory only; never saved.
///
/// The rule for the remembered layout, applied on each connect:
/// - a different layout is active: remember it;
/// - the target is active and the keyboard left less than [`RETURN_WINDOW`] ago:
///   keep what is remembered;
/// - the target is active otherwise: remember the target itself, since the user
///   was already on it;
/// - nothing is active: keep what is remembered.
///
/// A disconnect only reads the memory: its switch is still pending during the
/// grace delay, so a keyboard that returns then finds the layout not yet
/// restored. It records when the keyboard left.
#[derive(Debug, Default)]
pub struct LayoutWatch {
    previous: HashMap<String, InputLayoutId>,
    left_at: HashMap<String, Instant>,
}

impl LayoutWatch {
    /// A keyboard came online at `now`: remember the layout in use, then switch
    /// to its `on_connect` layout.
    pub fn connected(
        &mut self,
        key: &str,
        setting: &LayoutSwitch,
        switcher: &dyn LayoutSwitcher,
        notice: LayoutNotice,
        now: Instant,
    ) {
        if !setting.enabled {
            return;
        }
        let Some(target) = setting.on_connect else {
            return;
        };
        let Some(label) = installed_label(switcher, target) else {
            return;
        };
        let recently_left = self
            .left_at
            .get(key)
            .is_some_and(|left| now.saturating_duration_since(*left) < RETURN_WINDOW);
        match switcher.current() {
            Some(current) if current != target => {
                self.previous.insert(key.to_owned(), current);
            }
            Some(_) if !recently_left => {
                self.previous.insert(key.to_owned(), target);
            }
            Some(_) | None => {}
        }
        self.left_at.remove(key);
        switcher.request(LayoutRequest {
            target,
            label,
            delay: CONNECT_DELAY,
            notice,
        });
    }

    /// A keyboard went offline or left at `now`: switch to the layout its
    /// `on_disconnect` names, after the grace delay.
    pub fn disconnected(
        &mut self,
        key: &str,
        setting: &LayoutSwitch,
        switcher: &dyn LayoutSwitcher,
        notice: LayoutNotice,
        now: Instant,
    ) {
        if !setting.enabled || setting.on_connect.is_none() {
            return;
        }
        self.left_at.insert(key.to_owned(), now);
        let target = match setting.on_disconnect {
            DisconnectLayout::SystemDefault => switcher.system_default(),
            DisconnectLayout::Previous => self
                .previous
                .get(key)
                .copied()
                .or_else(|| switcher.system_default()),
            DisconnectLayout::Layout(id) => Some(id),
        };
        let Some(target) = target else {
            warn!(
                device = key,
                "no layout to return to when the keyboard leaves"
            );
            return;
        };
        let Some(label) = installed_label(switcher, target) else {
            return;
        };
        switcher.request(LayoutRequest {
            target,
            label,
            delay: DISCONNECT_GRACE,
            notice,
        });
    }
}

/// The name of an installed layout, or `None` (with a warning) when it is not
/// installed, so nothing is switched to a layout Windows does not have.
fn installed_label(switcher: &dyn LayoutSwitcher, target: InputLayoutId) -> Option<String> {
    let label = switcher
        .installed()
        .into_iter()
        .find(|layout| layout.id == target)
        .map(|layout| layout.label);
    if label.is_none() {
        warn!(layout = %target, "the keyboard's input layout is not installed");
    }
    label
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, MutexGuard, PoisonError};
    use std::time::{Duration, Instant};

    use openlogi_core::config::{DisconnectLayout, InputLayoutId, LayoutSwitch};
    use openlogi_hook::InputLayout;

    use super::{
        DISCONNECT_GRACE, LayoutNotice, LayoutRequest, LayoutSwitcher, LayoutWatch, RETURN_WINDOW,
    };

    const KEY: &str = "serial:abc123";
    const US: u32 = 0x0409_0409;
    const DE: u32 = 0x0407_0407;
    const PT: u32 = 0x0416_0416;

    fn id(raw: u32) -> InputLayoutId {
        InputLayoutId::from_raw(raw)
    }

    /// A switcher whose current layout the test sets, which records requests.
    #[derive(Default)]
    struct Fake {
        current: Mutex<Option<InputLayoutId>>,
        requests: Mutex<Vec<LayoutRequest>>,
    }

    impl Fake {
        fn set_current(&self, layout: Option<u32>) {
            *self.current.lock().unwrap_or_else(PoisonError::into_inner) = layout.map(id);
        }

        fn last(&self) -> Option<LayoutRequest> {
            self.requests
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .last()
                .cloned()
        }
    }

    impl LayoutSwitcher for Fake {
        fn installed(&self) -> Vec<InputLayout> {
            [US, DE, PT]
                .into_iter()
                .map(|raw| InputLayout {
                    id: id(raw),
                    label: format!("layout {raw:08x}"),
                })
                .collect()
        }

        fn system_default(&self) -> Option<InputLayoutId> {
            Some(id(PT))
        }

        fn current(&self) -> Option<InputLayoutId> {
            *self.current.lock().unwrap_or_else(PoisonError::into_inner)
        }

        fn request(&self, request: LayoutRequest) {
            let mut requests: MutexGuard<'_, Vec<LayoutRequest>> =
                self.requests.lock().unwrap_or_else(PoisonError::into_inner);
            requests.push(request);
        }
    }

    fn enabled(on_disconnect: DisconnectLayout) -> LayoutSwitch {
        LayoutSwitch {
            enabled: true,
            on_connect: Some(id(US)),
            on_disconnect,
        }
    }

    #[test]
    fn a_return_inside_the_window_keeps_the_remembered_layout() {
        let fake = Fake::default();
        let mut watch = LayoutWatch::default();
        let setting = enabled(DisconnectLayout::Previous);
        let start = Instant::now();
        fake.set_current(Some(DE));
        watch.connected(KEY, &setting, &fake, LayoutNotice::Silent, start);

        let left = start + Duration::from_secs(1);
        watch.disconnected(KEY, &setting, &fake, LayoutNotice::Silent, left);

        // Back within the window, with the target already active.
        fake.set_current(Some(US));
        let back = left + Duration::from_secs(1);
        watch.connected(KEY, &setting, &fake, LayoutNotice::Silent, back);

        let leave_again = back + Duration::from_secs(1);
        watch.disconnected(KEY, &setting, &fake, LayoutNotice::Silent, leave_again);
        let last = fake.last().expect("a disconnect request");
        assert_eq!(last.target, id(DE));
        assert_eq!(last.delay, DISCONNECT_GRACE);
    }

    #[test]
    fn a_connect_long_after_leaving_remembers_the_target() {
        let fake = Fake::default();
        let mut watch = LayoutWatch::default();
        let setting = enabled(DisconnectLayout::Previous);
        let start = Instant::now();
        fake.set_current(Some(DE));
        watch.connected(KEY, &setting, &fake, LayoutNotice::Silent, start);

        let left = start + Duration::from_secs(1);
        watch.disconnected(KEY, &setting, &fake, LayoutNotice::Silent, left);

        // Well past the window, and the user is already on the target.
        fake.set_current(Some(US));
        let back = left + RETURN_WINDOW * 2;
        watch.connected(KEY, &setting, &fake, LayoutNotice::Silent, back);

        let leave_again = back + Duration::from_secs(1);
        watch.disconnected(KEY, &setting, &fake, LayoutNotice::Silent, leave_again);
        assert_eq!(fake.last().map(|request| request.target), Some(id(US)));
    }

    #[test]
    fn no_current_layout_at_connect_falls_back_to_the_system_default() {
        let fake = Fake::default();
        let mut watch = LayoutWatch::default();
        let setting = enabled(DisconnectLayout::Previous);
        let start = Instant::now();
        fake.set_current(None);
        watch.connected(KEY, &setting, &fake, LayoutNotice::Silent, start);

        watch.disconnected(KEY, &setting, &fake, LayoutNotice::Silent, start);
        assert_eq!(fake.last().map(|request| request.target), Some(id(PT)));
    }
}
