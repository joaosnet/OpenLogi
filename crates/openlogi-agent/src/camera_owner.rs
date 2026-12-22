//! Keeps the OpenLogi Camera registered with Windows while the virtual camera
//! setting is on, and removes it when the setting goes off.
//!
//! The decisions live in [`Owner`], which talks to Windows only through the
//! [`Backend`] trait, so the tests drive it with a fake.

use std::sync::Arc;
use std::time::Duration;

use openlogi_agent_core::virtual_camera::VirtualCameraFeed;
use openlogi_camera::{VirtualCamera, VirtualCameraError, create_virtual_camera};
use openlogi_hook::{CameraSourceState, camera_source_state};
use tracing::warn;

/// How often the owner checks the setting and the camera.
const CHECK_PERIOD: Duration = Duration::from_secs(5);

/// The translation key of the camera's name.
const NAME_KEY: &str = "privacy.virtual_camera";

/// The name used when the translation is missing.
const FALLBACK_NAME: &str = "OpenLogi Camera";

/// Whether something should exist or does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Presence {
    Present,
    Absent,
}

/// What the owner does on a tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Plan {
    /// Register the camera.
    Create,
    /// Remove the camera.
    Drop,
    /// Leave the camera as it is.
    Nothing,
}

/// The step that brings the camera from `held` to `wanted`.
#[must_use]
pub(crate) fn plan(wanted: Presence, held: Presence) -> Plan {
    match (wanted, held) {
        (Presence::Present, Presence::Absent) => Plan::Create,
        (Presence::Absent, Presence::Present) => Plan::Drop,
        (Presence::Present, Presence::Present) | (Presence::Absent, Presence::Absent) => {
            Plan::Nothing
        }
    }
}

/// The camera's name, from `translated` when that gives a real name. An empty
/// result, or the key itself (what a missing translation returns), gives the
/// fallback.
#[must_use]
pub(crate) fn camera_name(translated: impl FnOnce() -> String) -> String {
    let text = translated();
    if text.is_empty() || text == NAME_KEY {
        FALLBACK_NAME.to_owned()
    } else {
        text
    }
}

/// The translated camera name, from the app's locale files.
fn translated_name() -> String {
    rust_i18n::t!(NAME_KEY).into_owned()
}

/// The Windows calls the owner makes, behind a seam so tests can replace them.
pub(crate) trait Backend {
    /// The live camera this backend hands back. Dropping it removes the camera.
    type Held;

    /// Whether the virtual camera setting is on.
    fn wanted(&self) -> bool;
    /// Whether the camera source is installed on this Windows.
    fn source_state(&self) -> CameraSourceState;
    /// The name the camera is listed under.
    fn name(&self) -> String;
    /// Registers a camera named `name`.
    ///
    /// # Errors
    /// Whatever Windows refuses, as a [`VirtualCameraError`].
    fn create(&self, name: &str) -> Result<Self::Held, VirtualCameraError>;
}

/// Brings the camera in line with the setting, one step per tick.
pub(crate) struct Owner<B: Backend> {
    backend: B,
    held: Option<B::Held>,
    /// The last failure reported, so a failure that repeats is logged once.
    last_error: Option<String>,
}

impl<B: Backend> Owner<B> {
    /// An owner that holds no camera yet.
    pub(crate) fn new(backend: B) -> Self {
        Self {
            backend,
            held: None,
            last_error: None,
        }
    }

    /// Makes the camera match the setting. Returns a message to log when this tick
    /// fails in a way the previous tick did not.
    pub(crate) fn tick(&mut self) -> Option<String> {
        let state = self.backend.source_state();
        // A camera whose source was removed (or never finished installing) must
        // not outlive it, even while the setting is still on.
        if state != CameraSourceState::Installed && self.held.is_some() {
            self.held = None;
            self.last_error = None;
        }
        let wanted = if self.backend.wanted() {
            Presence::Present
        } else {
            Presence::Absent
        };
        let held = if self.held.is_some() {
            Presence::Present
        } else {
            Presence::Absent
        };
        match plan(wanted, held) {
            Plan::Drop => {
                self.held = None;
                self.last_error = None;
                None
            }
            Plan::Nothing => {
                if wanted == Presence::Absent {
                    self.last_error = None;
                }
                None
            }
            Plan::Create => match self.create(state) {
                Ok(camera) => {
                    self.held = Some(camera);
                    self.last_error = None;
                    None
                }
                Err(error) => self.report(&error),
            },
        }
    }

    /// Registers the camera, unless the source is missing or the build is too old.
    fn create(&self, state: CameraSourceState) -> Result<B::Held, VirtualCameraError> {
        match state {
            CameraSourceState::Unsupported => Err(VirtualCameraError::Unsupported),
            CameraSourceState::NotInstalled => Err(VirtualCameraError::NotInstalled),
            CameraSourceState::Installed => self.backend.create(&self.backend.name()),
        }
    }

    /// Returns the message for `error` unless it is the one already reported.
    fn report(&mut self, error: &VirtualCameraError) -> Option<String> {
        let message = error.to_string();
        if self.last_error.as_deref() == Some(message.as_str()) {
            return None;
        }
        self.last_error = Some(message.clone());
        Some(message)
    }
}

/// The real Windows backend: the feed's setting, the installed-source check, the
/// translated name and the Media Foundation camera.
struct System {
    feed: Arc<VirtualCameraFeed>,
}

impl Backend for System {
    type Held = VirtualCamera;

    fn wanted(&self) -> bool {
        self.feed.enabled()
    }

    fn source_state(&self) -> CameraSourceState {
        camera_source_state(openlogi_camera_feed::SOURCE_CLSID)
    }

    fn name(&self) -> String {
        camera_name(translated_name)
    }

    fn create(&self, name: &str) -> Result<VirtualCamera, VirtualCameraError> {
        create_virtual_camera(name, openlogi_camera_feed::SOURCE_CLSID)
    }
}

/// Starts the thread that keeps the camera in line with `feed`'s setting.
///
/// Returns at once; a thread that cannot start is logged and no camera is offered.
pub(crate) fn spawn(feed: Arc<VirtualCameraFeed>) {
    let spawned = std::thread::Builder::new()
        .name("openlogi-camera-owner".to_owned())
        .spawn(move || run(&mut Owner::new(System { feed })));
    if let Err(error) = spawned {
        warn!(%error, "could not start the virtual camera owner thread");
    }
}

/// Ticks the owner forever, logging each new failure.
fn run(owner: &mut Owner<System>) {
    loop {
        if let Some(message) = owner.tick() {
            warn!(%message, "the virtual camera is not available");
        }
        std::thread::sleep(CHECK_PERIOD);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use openlogi_camera::VirtualCameraError;
    use openlogi_hook::CameraSourceState;

    use super::{Backend, FALLBACK_NAME, NAME_KEY, Owner, Plan, Presence, camera_name, plan};

    /// The fake's state, shared so a test can change it and read what it recorded.
    struct Inner {
        wanted: Cell<bool>,
        state: Cell<CameraSourceState>,
        fail: RefCell<Option<VirtualCameraError>>,
        creates: RefCell<Vec<String>>,
    }

    /// A backend that records its creates and can be told to fail.
    #[derive(Clone)]
    struct Fake(Rc<Inner>);

    impl Fake {
        fn new(state: CameraSourceState) -> Self {
            Self(Rc::new(Inner {
                wanted: Cell::new(true),
                state: Cell::new(state),
                fail: RefCell::new(None),
                creates: RefCell::new(Vec::new()),
            }))
        }

        fn creates(&self) -> Vec<String> {
            self.0.creates.borrow().clone()
        }
    }

    impl Backend for Fake {
        type Held = ();

        fn wanted(&self) -> bool {
            self.0.wanted.get()
        }

        fn source_state(&self) -> CameraSourceState {
            self.0.state.get()
        }

        fn name(&self) -> String {
            "Test Camera".to_owned()
        }

        fn create(&self, name: &str) -> Result<(), VirtualCameraError> {
            self.0.creates.borrow_mut().push(name.to_owned());
            match self.0.fail.borrow().clone() {
                Some(error) => Err(error),
                None => Ok(()),
            }
        }
    }

    #[test]
    fn a_camera_whose_source_is_removed_is_dropped_and_comes_back_with_it() {
        let fake = Fake::new(CameraSourceState::Installed);
        let mut owner = Owner::new(fake.clone());
        assert_eq!(owner.tick(), None);
        assert_eq!(fake.creates().len(), 1);
        // Remove the source while the setting stays on: the held camera goes.
        fake.0.state.set(CameraSourceState::NotInstalled);
        assert_eq!(
            owner.tick().as_deref(),
            Some("the OpenLogi camera source is not installed")
        );
        assert_eq!(fake.creates().len(), 1);
        // Reinstall: the next tick creates the camera again.
        fake.0.state.set(CameraSourceState::Installed);
        assert_eq!(owner.tick(), None);
        assert_eq!(fake.creates().len(), 2);
    }

    #[test]
    fn plan_creates_only_when_wanted_and_absent() {
        assert_eq!(plan(Presence::Present, Presence::Absent), Plan::Create);
        assert_eq!(plan(Presence::Absent, Presence::Present), Plan::Drop);
        assert_eq!(plan(Presence::Present, Presence::Present), Plan::Nothing);
        assert_eq!(plan(Presence::Absent, Presence::Absent), Plan::Nothing);
    }

    #[test]
    fn a_wanted_camera_is_created_once() {
        let fake = Fake::new(CameraSourceState::Installed);
        let mut owner = Owner::new(fake.clone());
        assert_eq!(owner.tick(), None);
        assert_eq!(owner.tick(), None);
        assert_eq!(fake.creates(), ["Test Camera"]);
    }

    #[test]
    fn a_missing_source_is_reported_without_trying_to_create() {
        let fake = Fake::new(CameraSourceState::NotInstalled);
        let mut owner = Owner::new(fake.clone());
        assert_eq!(
            owner.tick().as_deref(),
            Some("the OpenLogi camera source is not installed")
        );
        assert!(fake.creates().is_empty());
    }

    #[test]
    fn an_old_build_is_reported_as_unsupported() {
        let fake = Fake::new(CameraSourceState::Unsupported);
        let mut owner = Owner::new(fake.clone());
        assert_eq!(
            owner.tick().as_deref(),
            Some("virtual cameras are not supported on this platform")
        );
        assert!(fake.creates().is_empty());
    }

    #[test]
    fn a_repeated_failure_is_reported_once() {
        let fake = Fake::new(CameraSourceState::Installed);
        *fake.0.fail.borrow_mut() = Some(VirtualCameraError::Os("boom".to_owned()));
        let mut owner = Owner::new(fake.clone());
        assert_eq!(
            owner.tick().as_deref(),
            Some("Windows refused the virtual camera: boom")
        );
        assert_eq!(owner.tick(), None);
    }

    #[test]
    fn a_failure_that_clears_then_returns_is_reported_again() {
        let fake = Fake::new(CameraSourceState::Installed);
        *fake.0.fail.borrow_mut() = Some(VirtualCameraError::Os("boom".to_owned()));
        let mut owner = Owner::new(fake.clone());
        assert!(owner.tick().is_some());
        *fake.0.fail.borrow_mut() = None;
        assert_eq!(owner.tick(), None);
        // Turning the setting off clears the remembered failure.
        fake.0.wanted.set(false);
        assert_eq!(owner.tick(), None);
        *fake.0.fail.borrow_mut() = Some(VirtualCameraError::Os("boom".to_owned()));
        fake.0.wanted.set(true);
        assert!(owner.tick().is_some());
    }

    #[test]
    fn turning_the_setting_off_removes_the_camera_once() {
        let fake = Fake::new(CameraSourceState::Installed);
        let mut owner = Owner::new(fake.clone());
        assert_eq!(owner.tick(), None);
        fake.0.wanted.set(false);
        assert_eq!(owner.tick(), None);
        assert_eq!(owner.tick(), None);
        // Off means no create either, so the create count stays at one.
        assert_eq!(fake.creates().len(), 1);
    }

    #[test]
    fn a_missing_translation_gives_the_fallback_name() {
        assert_eq!(camera_name(String::new), FALLBACK_NAME);
        assert_eq!(camera_name(|| NAME_KEY.to_owned()), FALLBACK_NAME);
        assert_eq!(
            camera_name(|| "Câmera OpenLogi".to_owned()),
            "Câmera OpenLogi"
        );
    }
}
