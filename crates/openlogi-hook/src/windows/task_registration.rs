//! Registers and deletes the camera switch tasks through the Task Scheduler COM
//! API. The task XML is passed to Windows as text and never written to disk, so
//! no other process can change a task definition between writing it and
//! registering it.
//!
//! Every call runs on its own short-lived thread that enters and leaves its own
//! COM apartment, so the public functions are safe from any thread and no COM
//! object outlives the call that made it.
#![expect(
    unsafe_code,
    reason = "Task Scheduler is a COM API; the BSTR and VARIANT arguments are owned values"
)]

use std::thread;

use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::TaskScheduler::{
    ITaskFolder, ITaskService, TASK_CREATE_OR_UPDATE, TASK_LOGON_SERVICE_ACCOUNT, TaskScheduler,
};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{BSTR, Error as WindowsError};

use super::camera_tasks::task_leaf;
use crate::system_camera::CameraError;

/// The folder every switch task lives in, as Task Scheduler names it.
const CAMERA_FOLDER: &str = "\\OpenLogi\\Camera";

/// The parent of [`CAMERA_FOLDER`]. Only the camera child is ever deleted from it.
const OPENLOGI_FOLDER: &str = "\\OpenLogi";

/// The last segment of [`CAMERA_FOLDER`].
const CAMERA_LEAF: &str = "Camera";

fn os_error(error: &WindowsError) -> CameraError {
    CameraError::Os(error.message())
}

/// Runs `work` on a fresh thread that owns its COM apartment. A panic or a
/// thread that cannot start becomes an error, never a panic in the caller.
fn on_task_thread<T, F>(work: F) -> Result<T, CameraError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, CameraError> + Send + 'static,
{
    let handle = thread::Builder::new()
        .name("openlogi-camera-tasks".into())
        .spawn(move || {
            // SAFETY: the apartment is entered on this new thread and left below,
            // exactly once, only when entering succeeded.
            let entered = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            let result = work();
            if entered {
                // SAFETY: pairs with the successful `CoInitializeEx` above; every COM
                // object `work` created has been dropped by now.
                unsafe { CoUninitialize() };
            }
            result
        })
        .map_err(|error| CameraError::Os(error.to_string()))?;
    handle
        .join()
        .unwrap_or_else(|_| Err(CameraError::Os("the task thread panicked".to_owned())))
}

/// Connects to the local Task Scheduler with the current user's credentials.
/// One connection serves a whole call.
fn connect() -> Result<ITaskService, CameraError> {
    // SAFETY: the class id is the Task Scheduler CLSID and no outer aggregate is used.
    let service: ITaskService =
        unsafe { CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER) }
            .map_err(|error| os_error(&error))?;
    // SAFETY: four empty variants select the local machine and the current user.
    unsafe {
        service.Connect(
            &VARIANT::default(),
            &VARIANT::default(),
            &VARIANT::default(),
            &VARIANT::default(),
        )
    }
    .map_err(|error| os_error(&error))?;
    Ok(service)
}

/// The camera folder, created with its parent when it is missing.
fn camera_folder(service: &ITaskService) -> Result<ITaskFolder, CameraError> {
    // SAFETY: plain query on a connected service with a fresh BSTR argument.
    if let Ok(folder) = unsafe { service.GetFolder(&BSTR::from(CAMERA_FOLDER)) } {
        return Ok(folder);
    }
    // SAFETY: plain query on a connected service; the root folder always exists.
    let root = unsafe { service.GetFolder(&BSTR::from("\\")) }.map_err(|error| os_error(&error))?;
    let relative = CAMERA_FOLDER.trim_start_matches('\\');
    // SAFETY: creates the folder under the root with the default security descriptor.
    unsafe { root.CreateFolder(&BSTR::from(relative), &VARIANT::default()) }
        .map_err(|error| os_error(&error))
}

/// Registers every `(full task path, task XML)` pair in the camera folder, as
/// SYSTEM. An existing task of the same name is replaced.
pub(crate) fn register_tasks(tasks: Vec<(String, String)>) -> Result<(), CameraError> {
    on_task_thread(move || register_on_thread(&tasks))
}

fn register_on_thread(tasks: &[(String, String)]) -> Result<(), CameraError> {
    let service = connect()?;
    let folder = camera_folder(&service)?;
    for (name, xml) in tasks {
        let leaf = task_leaf(name).ok_or_else(|| {
            CameraError::Os("a task name is outside the camera folder".to_owned())
        })?;
        // SAFETY: `folder` is a live task folder; the BSTRs and VARIANTs are owned
        // values alive for the call. The user id is SYSTEM with the service-account
        // logon type, so no password is passed.
        unsafe {
            folder.RegisterTask(
                &BSTR::from(leaf),
                &BSTR::from(xml.as_str()),
                TASK_CREATE_OR_UPDATE.0,
                &VARIANT::from("SYSTEM"),
                &VARIANT::default(),
                TASK_LOGON_SERVICE_ACCOUNT,
                &VARIANT::default(),
            )
        }
        .map_err(|error| os_error(&error))?;
    }
    Ok(())
}

/// Deletes the camera folder `\OpenLogi\Camera`, and nothing else. Call it only
/// after its tasks are deleted; Task Scheduler refuses to delete a folder that
/// still holds tasks, and the caller ignores that refusal.
pub(crate) fn remove_camera_folder() -> Result<(), CameraError> {
    on_task_thread(remove_folder_on_thread)
}

fn remove_folder_on_thread() -> Result<(), CameraError> {
    let service = connect()?;
    // SAFETY: plain query on a connected service with a fresh BSTR argument.
    let parent = unsafe { service.GetFolder(&BSTR::from(OPENLOGI_FOLDER)) }
        .map_err(|error| os_error(&error))?;
    // SAFETY: deletes only the child named `Camera` of `\OpenLogi`; flags 0 is the only value.
    unsafe { parent.DeleteFolder(&BSTR::from(CAMERA_LEAF), 0) }.map_err(|error| os_error(&error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::camera_tasks::TASK_FOLDER;

    #[test]
    fn the_folder_constants_agree_with_the_task_folder() {
        assert_eq!(format!("{CAMERA_FOLDER}\\"), TASK_FOLDER);
        assert_eq!(format!("{OPENLOGI_FOLDER}\\{CAMERA_LEAF}"), CAMERA_FOLDER);
    }
}
