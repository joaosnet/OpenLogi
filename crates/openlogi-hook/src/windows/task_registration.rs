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

/// The security descriptor of every switch task. Administrators and SYSTEM keep
/// full control; interactive users may read and start the task, never change or
/// delete it. Without it the non-elevated agent can neither see nor start the
/// task: a task registered with an empty descriptor gets the default one, which
/// grants access to administrators and SYSTEM only.
const TASK_SDDL: &str = "D:(A;;FA;;;BA)(A;;FA;;;SY)(A;;FRFX;;;IU)";

fn os_error(error: &WindowsError) -> CameraError {
    CameraError::Os(error.message())
}

/// One Windows failure as a report line: `<leaf>: 0x<HRESULT> <OS text>`.
fn task_failure(leaf: &str, error: &WindowsError) -> String {
    format!(
        "{leaf}: 0x{:08X} {}",
        error.code().0.cast_unsigned(),
        error.message()
    )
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

/// The camera folder `\OpenLogi\Camera`, created when it is missing. The folder
/// is normally present already; creating it level by level is only a fallback
/// and does not affect the task security descriptor, which is set per task.
fn camera_folder(service: &ITaskService) -> Result<ITaskFolder, CameraError> {
    // SAFETY: plain query on a connected service with a fresh BSTR argument.
    if let Ok(folder) = unsafe { service.GetFolder(&BSTR::from(CAMERA_FOLDER)) } {
        return Ok(folder);
    }
    let parent = openlogi_folder(service)?;
    // SAFETY: creates one child folder under `\OpenLogi` with the default security
    // descriptor (an empty VARIANT, which Task Scheduler accepts for "inherit").
    match unsafe { parent.CreateFolder(&BSTR::from(CAMERA_LEAF), &VARIANT::default()) } {
        Ok(folder) => Ok(folder),
        // Another writer may have created it between the query and the create.
        Err(error) => {
            // SAFETY: plain query on a connected service with a fresh BSTR argument.
            unsafe { service.GetFolder(&BSTR::from(CAMERA_FOLDER)) }.map_err(|_| os_error(&error))
        }
    }
}

/// The `\OpenLogi` folder, created under the root when it is missing.
fn openlogi_folder(service: &ITaskService) -> Result<ITaskFolder, CameraError> {
    // SAFETY: plain query on a connected service with a fresh BSTR argument.
    if let Ok(folder) = unsafe { service.GetFolder(&BSTR::from(OPENLOGI_FOLDER)) } {
        return Ok(folder);
    }
    // SAFETY: plain query on a connected service; the root folder always exists.
    let root = unsafe { service.GetFolder(&BSTR::from("\\")) }.map_err(|error| os_error(&error))?;
    let leaf = OPENLOGI_FOLDER.trim_start_matches('\\');
    // SAFETY: creates one child folder under the root with the default security descriptor.
    unsafe { root.CreateFolder(&BSTR::from(leaf), &VARIANT::default()) }
        .map_err(|error| os_error(&error))
}

/// Registers every `(full task path, task XML)` pair in the camera folder, as
/// SYSTEM. An existing task of the same name is replaced. Every task is attempted
/// and every refusal is reported, as one entry of [`CameraError::TaskFailures`].
pub(crate) fn register_tasks(tasks: Vec<(String, String)>) -> Result<(), CameraError> {
    on_task_thread(move || register_on_thread(&tasks))
}

fn register_on_thread(tasks: &[(String, String)]) -> Result<(), CameraError> {
    let service = connect()?;
    let folder = camera_folder(&service)?;
    let mut failures = Vec::new();
    for (name, xml) in tasks {
        match task_leaf(name) {
            Some(leaf) => {
                if let Err(error) = register_one(&folder, leaf, xml) {
                    failures.push(task_failure(leaf, &error));
                }
            }
            None => failures.push(format!("{name}: the task is outside the camera folder")),
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(CameraError::TaskFailures(failures))
    }
}

/// Registers one task `leaf` in `folder` from its XML, as SYSTEM. Then it reads the
/// task's DACL: if that DACL admits interactive users, the task is done. Otherwise,
/// or when the read fails, it sets [`TASK_SDDL`] and returns the result of that call.
fn register_one(folder: &ITaskFolder, leaf: &str, xml: &str) -> Result<(), WindowsError> {
    // SAFETY: `folder` is a live task folder; the BSTRs and VARIANTs are owned
    // values alive for the call. The user id is SYSTEM with the service-account
    // logon type, so no password is passed.
    let task = unsafe {
        folder.RegisterTask(
            &BSTR::from(leaf),
            &BSTR::from(xml),
            TASK_CREATE_OR_UPDATE.0,
            &VARIANT::from("SYSTEM"),
            &VARIANT::default(),
            TASK_LOGON_SERVICE_ACCOUNT,
            &VARIANT::from(TASK_SDDL),
        )
    }?;
    // SAFETY: `task` is the live registered task just returned; it is only read
    // here. A failed read is treated as a DACL without interactive users.
    let dacl = unsafe { task.GetSecurityDescriptor(DACL_SECURITY_INFORMATION) }
        .map(|text| text.to_string())
        .unwrap_or_default();
    if admits_interactive_users(&dacl) {
        return Ok(());
    }
    // SAFETY: `task` is the live registered task just returned; the BSTR is an
    // owned value alive for the call and flags 0 is the only value.
    unsafe { task.SetSecurityDescriptor(&BSTR::from(TASK_SDDL), 0) }
}

/// The `DACL_SECURITY_INFORMATION` flag of `GetSecurityDescriptor`: the Win32 value 4.
const DACL_SECURITY_INFORMATION: i32 = 4;

/// Whether a DACL in SDDL text grants access to interactive users: one of its
/// entries ends in `;;;IU)`. Empty or unreadable text does not.
fn admits_interactive_users(dacl: &str) -> bool {
    dacl.split(')').any(|ace| ace.ends_with(";;;IU"))
}

/// Asks Task Scheduler whether it accepts `xml` as a task definition. Read only:
/// it builds an in-memory definition and never registers, folds or deletes
/// anything.
#[cfg(test)]
pub(crate) fn check_task_xml(xml: &str) -> Result<(), CameraError> {
    let xml = xml.to_owned();
    on_task_thread(move || {
        let service = connect()?;
        // SAFETY: plain call on a connected service; flags 0 is the only value
        // and nothing is registered.
        let definition = unsafe { service.NewTask(0) }.map_err(|error| os_error(&error))?;
        // SAFETY: `definition` is a live object; the BSTR is an owned value alive
        // for the call.
        unsafe { definition.SetXmlText(&BSTR::from(xml.as_str())) }
            .map_err(|error| os_error(&error))
    })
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
    use std::path::Path;

    use windows::Win32::System::TaskScheduler::TASK_VALIDATE_ONLY;

    use super::*;
    use crate::system_camera::CameraPower;
    use crate::windows::camera_tasks::{TASK_FOLDER, arguments, task_xml};

    #[test]
    fn the_folder_constants_agree_with_the_task_folder() {
        assert_eq!(format!("{CAMERA_FOLDER}\\"), TASK_FOLDER);
        assert_eq!(format!("{OPENLOGI_FOLDER}\\{CAMERA_LEAF}"), CAMERA_FOLDER);
    }

    #[test]
    fn the_interactive_users_may_only_read_and_start_the_task() {
        assert_eq!(TASK_SDDL, "D:(A;;FA;;;BA)(A;;FA;;;SY)(A;;FRFX;;;IU)");
        let interactive: Vec<&str> = TASK_SDDL
            .split(')')
            .filter(|ace| ace.ends_with(";;;IU"))
            .collect();
        assert_eq!(interactive, ["(A;;FRFX;;;IU"]);
    }

    #[test]
    fn a_dacl_that_grants_interactive_users_is_done() {
        assert!(admits_interactive_users("D:(A;;FRFX;;;IU)"));
        assert!(admits_interactive_users("D:(A;;0x1200a9;;;IU)"));
    }

    #[test]
    fn a_dacl_without_interactive_users_is_repaired() {
        assert!(!admits_interactive_users(
            "D:AI(A;;FR;;;SY)(A;ID;0x1f019f;;;BA)(A;ID;0x1f019f;;;SY)(A;ID;FA;;;BA)"
        ));
        assert!(!admits_interactive_users(""));
    }

    /// Task Scheduler checks the definition, the account, the logon type and the
    /// descriptor of a real switch task, and registers nothing: the call is made
    /// with `TASK_VALIDATE_ONLY` in the root folder, under a name no task uses.
    #[test]
    fn task_scheduler_accepts_a_switch_task_with_the_camera_descriptor() {
        let xml = task_xml(
            Path::new("C:\\Windows\\System32\\pnputil.exe"),
            &arguments("USB\\VID_046D&PID_0825\\A", CameraPower::Off),
        );
        on_task_thread(move || {
            let service = connect()?;
            // SAFETY: plain query on a connected service with a fresh BSTR argument.
            let root = unsafe { service.GetFolder(&BSTR::from("\\")) }
                .map_err(|error| os_error(&error))?;
            // SAFETY: TASK_VALIDATE_ONLY only checks the definition; nothing is
            // registered, changed or deleted. The arguments are owned values alive
            // for the call.
            unsafe {
                root.RegisterTask(
                    &BSTR::from("OpenLogi-validate-only-test"),
                    &BSTR::from(xml.as_str()),
                    TASK_VALIDATE_ONLY.0,
                    &VARIANT::from("SYSTEM"),
                    &VARIANT::default(),
                    TASK_LOGON_SERVICE_ACCOUNT,
                    &VARIANT::from(TASK_SDDL),
                )
            }
            // A validate-only call returns no task. The generated wrapper turns
            // that empty result into an error that carries S_OK, so an S_OK error
            // is the acceptance; any other code is a refusal.
            .map(|_| ())
            .or_else(|error| {
                if error.code().is_ok() {
                    Ok(())
                } else {
                    Err(os_error(&error))
                }
            })
        })
        .unwrap_or_else(|error| panic!("Task Scheduler refused the task: {error}"));
    }
}
