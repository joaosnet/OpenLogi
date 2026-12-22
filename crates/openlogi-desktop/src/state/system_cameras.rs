//! The cameras Windows reports, the camera permission, and the permission
//! changes the elevated agent makes, for the Privacy page's camera choices.
//! The reads and the elevated run block, so they run on the background executor
//! and only their results are stored here. The reader and the runner are
//! injectable, so tests never touch the system.

use std::path::Path;
use std::sync::Arc;

use gpui::App;
use openlogi_core::config::ChosenCamera;
use openlogi_hook::{
    CameraConnection, CameraPermission, CameraSourceState, ElevateError, ElevatedRun, SystemCamera,
    camera_account, camera_permission, camera_source_state, read_camera_report, run_elevated,
    system_cameras,
};
use tracing::{debug, warn};

use super::events::StateEvents;
use super::{AppState, StateEvent};
use crate::services::ipc::agent_binary_path;

/// The first argument of every camera permission change: the subcommand the
/// elevated agent answers to.
const CAMERA_PERMISSION_COMMAND: &str = "camera-permission";

/// Reads the cameras (every one Windows lists, connected or not, in listing
/// order) and the camera permission. The default reads the system; tests replace
/// it with a function that returns fixed data.
pub type CameraReader = fn() -> (Vec<SystemCamera>, CameraPermission);

/// The real reader: asks Windows for the cameras and the permission.
fn read_system() -> (Vec<SystemCamera>, CameraPermission) {
    let permission = camera_permission().unwrap_or_else(|error| {
        warn!(%error, "the camera permission could not be read");
        CameraPermission::default()
    });
    (system_cameras(), permission)
}

/// Reads whether the OpenLogi camera source is installed. The default reads the
/// registry; tests replace it with a fixed state.
pub type CameraSourceReader = fn() -> CameraSourceState;

/// The real source reader: the registry entry of the OpenLogi camera class.
fn read_camera_source() -> CameraSourceState {
    camera_source_state(openlogi_camera_feed::SOURCE_CLSID)
}

/// Whether the placeholder image file is on disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFile {
    /// The file exists.
    Present,
    /// The chosen file does not exist.
    Missing,
}

/// Check the chosen placeholder image on disk. `None` when no image is chosen.
/// Touches the file system, so it runs off the UI thread or once per choice.
#[must_use]
pub fn image_file_check(image: Option<&Path>) -> Option<ImageFile> {
    image.map(|path| {
        if path.is_file() {
            ImageFile::Present
        } else {
            ImageFile::Missing
        }
    })
}

/// Whether a listed camera is attached right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraStatus {
    /// Windows reports the camera as present.
    Connected,
    /// The camera was chosen earlier but is not attached now.
    Disconnected,
}

/// One line of the Privacy page's camera list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraRow {
    /// Device instance id, the key the choice and the permission are stored under.
    pub id: String,
    /// The name shown to the user.
    pub name: String,
    /// Whether the camera is attached.
    pub status: CameraStatus,
    /// Whether the user chose this camera to be turned off.
    pub chosen: bool,
    /// Whether the camera permission covers this camera.
    pub allowed: bool,
}

/// Build the Privacy page's camera rows: each connected camera in `catalog` in
/// its order, then each chosen camera that is not connected as disconnected,
/// under the name it was stored with.
#[must_use]
pub fn camera_rows(
    catalog: &[SystemCamera],
    chosen: &[ChosenCamera],
    permission: &CameraPermission,
) -> Vec<CameraRow> {
    let mut rows: Vec<CameraRow> = catalog
        .iter()
        .filter(|camera| is_connected(camera))
        .map(|camera| CameraRow {
            id: camera.id.clone(),
            name: camera.name.clone(),
            status: CameraStatus::Connected,
            chosen: chosen.iter().any(|choice| choice.id == camera.id),
            allowed: permission.covers(&camera.id),
        })
        .collect();
    let missing: Vec<CameraRow> = chosen
        .iter()
        .filter(|choice| {
            !catalog
                .iter()
                .any(|camera| is_connected(camera) && camera.id == choice.id)
        })
        .map(|choice| CameraRow {
            id: choice.id.clone(),
            name: choice.name.clone(),
            status: CameraStatus::Disconnected,
            chosen: true,
            allowed: permission.covers(&choice.id),
        })
        .collect();
    rows.extend(missing);
    rows
}

/// Whether Windows lists the camera as attached.
fn is_connected(camera: &SystemCamera) -> bool {
    matches!(camera.connection, CameraConnection::Connected { .. })
}

/// One camera permission change for the elevated agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CameraPermissionRequest {
    /// Register every physical camera listed now.
    AllCameras,
    /// Register the camera with this device instance id.
    OneCamera(String),
    /// Remove the permission to turn cameras off.
    Remove,
    /// Install the OpenLogi camera, and nothing else.
    AllowVirtualCamera,
    /// Remove the OpenLogi camera, and nothing else.
    RemoveVirtualCamera,
}

impl CameraPermissionRequest {
    /// The arguments the elevated agent is started with for this change. `account`
    /// reads the SID of the user who may turn cameras off; it is asked only for the
    /// changes that give that permission. `None` when they need it and it is unknown.
    #[must_use]
    pub fn arguments(&self, account: impl FnOnce() -> Option<String>) -> Option<Vec<String>> {
        let mut arguments = vec![CAMERA_PERMISSION_COMMAND.to_owned()];
        match self {
            Self::AllCameras => arguments.extend(["allow".to_owned(), account()?]),
            Self::OneCamera(id) => {
                arguments.extend(["allow-camera".to_owned(), account()?, id.clone()]);
            }
            Self::Remove => arguments.push("remove".to_owned()),
            Self::AllowVirtualCamera => arguments.push("allow-virtual-camera".to_owned()),
            Self::RemoveVirtualCamera => arguments.push("remove-virtual-camera".to_owned()),
        }
        Some(arguments)
    }
}

/// Runs the agent elevated with the given arguments. The default starts the
/// real agent; tests replace it with a fake that records the arguments.
pub trait ElevatedRunner: Send + Sync {
    /// Run the agent with `arguments`, elevated. A declined prompt is
    /// [`ElevatedRun::Declined`], not an error.
    fn run(&self, arguments: &[String]) -> Result<ElevatedRun, ElevateError>;

    /// The SID of the user this program runs as, read before the elevation prompt,
    /// because another administrator may answer it.
    fn account(&self) -> Option<String>;
}

/// The real runner: starts the agent beside this program, elevated.
#[derive(Debug, Default)]
pub struct AgentElevation;

impl ElevatedRunner for AgentElevation {
    fn run(&self, arguments: &[String]) -> Result<ElevatedRun, ElevateError> {
        let program = agent_binary_path()
            .ok_or_else(|| ElevateError::Os("the agent program was not found".to_owned()))?;
        run_elevated(&program, arguments)
    }

    fn account(&self) -> Option<String> {
        camera_account()
    }
}

/// How one camera permission change ended. Only [`CameraRequestOutcome::Applied`]
/// means the agent ran the change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CameraRequestOutcome {
    /// The elevated agent exited with code 0.
    Applied,
    /// The user declined the elevation prompt.
    Declined,
    /// The elevated agent exited with this non-zero code.
    ExitedWith(u32),
    /// The elevated run could not start or wait.
    Failed(ElevateError),
}

/// Run one permission change with `runner` and classify how it ended. Anything
/// other than [`CameraRequestOutcome::Applied`] is logged and changes nothing
/// here; the caller reads the cameras again afterwards.
#[must_use]
pub fn run_camera_request(
    runner: &dyn ElevatedRunner,
    request: &CameraPermissionRequest,
) -> CameraRequestOutcome {
    let run = request
        .arguments(|| runner.account())
        .ok_or_else(|| ElevateError::Os("the current Windows user is unknown".to_owned()))
        .and_then(|arguments| runner.run(&arguments));
    let outcome = match run {
        Ok(ElevatedRun::Finished { exit_code: 0 }) => CameraRequestOutcome::Applied,
        Ok(ElevatedRun::Finished { exit_code }) => CameraRequestOutcome::ExitedWith(exit_code),
        Ok(ElevatedRun::Declined) => CameraRequestOutcome::Declined,
        Err(error) => CameraRequestOutcome::Failed(error),
    };
    if outcome != CameraRequestOutcome::Applied {
        warn!(?request, ?outcome, "camera permission change did not apply");
    }
    outcome
}

/// The last camera read, the permission change in flight, and the seams the
/// elevated run and the read go through.
pub(crate) struct CameraCatalog {
    cameras: Vec<SystemCamera>,
    permission: CameraPermission,
    request_pending: bool,
    runner: Arc<dyn ElevatedRunner>,
    reader: CameraReader,
    source: CameraSourceState,
    source_reader: CameraSourceReader,
    image_file: Option<ImageFile>,
}

impl Default for CameraCatalog {
    fn default() -> Self {
        Self {
            cameras: Vec::new(),
            permission: CameraPermission::default(),
            request_pending: false,
            runner: Arc::new(AgentElevation),
            reader: read_system,
            source: CameraSourceState::NotInstalled,
            source_reader: read_camera_source,
            image_file: None,
        }
    }
}

impl AppState {
    /// The cameras Windows listed at the last read, connected or not.
    #[must_use]
    pub fn cameras(&self) -> &[SystemCamera] {
        &self.camera_catalog.cameras
    }

    /// The camera permission read at the last read.
    #[must_use]
    pub fn camera_access(&self) -> &CameraPermission {
        &self.camera_catalog.permission
    }

    /// Store a camera read. Returns the settings event only when it changed, so
    /// an unchanged read does not redraw Settings.
    pub fn set_system_cameras(
        &mut self,
        cameras: Vec<SystemCamera>,
        permission: CameraPermission,
    ) -> StateEvents {
        let catalog = &mut self.camera_catalog;
        if catalog.cameras == cameras && catalog.permission == permission {
            return StateEvents::none();
        }
        catalog.cameras = cameras;
        catalog.permission = permission;
        StateEvent::SettingsChanged.into()
    }

    /// Whether the OpenLogi camera source is installed, as the last read found it.
    #[must_use]
    pub fn camera_source(&self) -> CameraSourceState {
        self.camera_catalog.source
    }

    /// Whether the chosen placeholder image is on disk, as the last check found it.
    /// `None` when no image is chosen.
    #[must_use]
    pub fn placeholder_image_file(&self) -> Option<ImageFile> {
        self.camera_catalog.image_file
    }

    /// Store the camera source state and the placeholder image check from the last
    /// read. Returns the settings event only when one of them changed.
    pub fn set_virtual_camera_status(
        &mut self,
        source: CameraSourceState,
        image_file: Option<ImageFile>,
    ) -> StateEvents {
        let catalog = &mut self.camera_catalog;
        if catalog.source == source && catalog.image_file == image_file {
            return StateEvents::none();
        }
        catalog.source = source;
        catalog.image_file = image_file;
        StateEvent::SettingsChanged.into()
    }

    /// Record the placeholder image check right after the chosen image changed, so
    /// the page does not wait for the next read to show a missing file.
    #[cfg(target_os = "windows")]
    pub(crate) fn note_placeholder_image(&mut self, image: Option<&Path>) {
        self.camera_catalog.image_file = image_file_check(image);
    }

    /// Replace the camera source reader. Tests use this to supply a fixed state
    /// instead of reading the registry.
    #[cfg(test)]
    pub(crate) fn set_camera_source_reader(&mut self, reader: CameraSourceReader) {
        self.camera_catalog.source_reader = reader;
    }

    /// Mark a permission change as started and hand back the runner for it.
    /// Returns `None` while another change is still running, so a second click
    /// does nothing.
    pub fn start_camera_request(&mut self) -> Option<Arc<dyn ElevatedRunner>> {
        let catalog = &mut self.camera_catalog;
        if catalog.request_pending {
            return None;
        }
        catalog.request_pending = true;
        Some(Arc::clone(&catalog.runner))
    }

    /// Mark the permission change in flight as finished.
    pub fn finish_camera_request(&mut self) {
        self.camera_catalog.request_pending = false;
    }

    /// Replace the elevated runner. Tests use this to record calls instead of
    /// starting an elevated process.
    #[cfg(test)]
    pub(crate) fn set_camera_runner(&mut self, runner: Arc<dyn ElevatedRunner>) {
        self.camera_catalog.runner = runner;
    }

    /// Replace the camera reader. Tests use this to supply a fixed list instead
    /// of reading the system.
    #[cfg(test)]
    pub(crate) fn set_camera_reader(&mut self, reader: CameraReader) {
        self.camera_catalog.reader = reader;
    }

    /// Read the cameras and the permission off the UI thread, then store them.
    /// Called when the Settings window opens and each time it becomes active.
    pub(crate) fn refresh_cameras(cx: &mut App) {
        let Some((read, read_source, image)) = AppState::try_read(cx).map(|state| {
            (
                state.camera_catalog.reader,
                state.camera_catalog.source_reader,
                state.app_settings().privacy.virtual_camera.image.clone(),
            )
        }) else {
            return;
        };
        let read_job = cx.background_executor().spawn(async move {
            let (cameras, permission) = read();
            let source = read_source();
            (
                cameras,
                permission,
                source,
                image_file_check(image.as_deref()),
            )
        });
        cx.spawn(async move |cx| {
            let (cameras, permission, source, image_file) = read_job.await;
            debug!(cameras = cameras.len(), ?source, "camera list read");
            cx.update(|cx| {
                AppState::apply(cx, |state| state.set_system_cameras(cameras, permission));
                AppState::apply(cx, |state| {
                    state.set_virtual_camera_status(source, image_file)
                });
            });
        })
        .detach();
    }

    /// Run one camera permission change off the UI thread, then read the cameras
    /// again. Ignored while another change is still running.
    pub(crate) fn request_camera_permission(cx: &mut App, request: CameraPermissionRequest) {
        let Some(runner) = AppState::update(cx, |state, _| state.start_camera_request()) else {
            return;
        };
        let run = cx
            .background_executor()
            .spawn(async move { run_camera_request(runner.as_ref(), &request) });
        cx.spawn(async move |cx| {
            let outcome = run.await;
            debug!(?outcome, "camera permission change finished");
            if let CameraRequestOutcome::ExitedWith(exit_code) = &outcome {
                // The elevated agent writes the step that failed and the OS error text.
                for line in read_camera_report() {
                    warn!(exit_code, report = %line, "camera permission step failed");
                }
            }
            cx.update(|cx| {
                AppState::update(cx, |state, _| state.finish_camera_request());
                AppState::refresh_cameras(cx);
            });
        })
        .detach();
    }
}
