//! Registers, lists and deletes the camera switch tasks through the Task Scheduler COM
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

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::TaskScheduler::{
    IRegisteredTask, ITaskFolder, ITaskService, TASK_CREATE_OR_UPDATE, TASK_ENUM_HIDDEN,
    TASK_LOGON_SERVICE_ACCOUNT, TaskScheduler,
};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{BSTR, Error as WindowsError};

use super::account::canonical_sid;
use super::camera_tasks::task_leaf;
use super::task_transaction::{TaskState, TaskStore, replace_all};
use crate::system_camera::CameraError;

/// The folder every switch task lives in, as Task Scheduler names it.
const CAMERA_FOLDER: &str = "\\OpenLogi\\Camera";

/// The parent of [`CAMERA_FOLDER`]. Only the camera child is ever deleted from it.
const OPENLOGI_FOLDER: &str = "\\OpenLogi";

/// The last segment of [`CAMERA_FOLDER`].
const CAMERA_LEAF: &str = "Camera";

/// The SID of the built-in Administrators group.
const ADMINISTRATORS: &str = "S-1-5-32-544";

/// The SID of the SYSTEM account.
const SYSTEM: &str = "S-1-5-18";

/// `FILE_GENERIC_READ | FILE_GENERIC_EXECUTE`: read a task and start it.
const READ_AND_START: u32 = 0x0012_00a9;

/// The security descriptor of every switch task. Administrators and SYSTEM keep
/// full control; `account`, the user who allowed the camera switch, may read and
/// start the task, never change or delete it. Every other user of the PC gets
/// nothing, so another signed-in user cannot turn a camera on. Without the
/// account's entry the non-elevated agent can neither see nor start the task.
fn task_sddl(account: &str) -> String {
    format!("D:(A;;FA;;;BA)(A;;FA;;;SY)(A;;FRFX;;;{account})")
}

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
/// SYSTEM, startable only by the user `account` (a canonical SID) besides
/// administrators. An existing task of the same name is replaced, and every task in the
/// folder that is not limited to one user is deleted. When one task is refused, the
/// others go back to what they were before the call.
pub(crate) fn register_tasks(
    tasks: Vec<(String, String)>,
    account: String,
) -> Result<(), CameraError> {
    on_task_thread(move || {
        let dacl = task_sddl(&account);
        let tasks = tasks
            .into_iter()
            .map(|(name, xml)| match task_leaf(&name) {
                Some(leaf) => Ok((
                    leaf.to_owned(),
                    TaskState {
                        xml,
                        dacl: dacl.clone(),
                    },
                )),
                None => Err(CameraError::Os(format!(
                    "{name}: the task is outside the camera folder"
                ))),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let service = connect()?;
        let folder = CameraFolder(camera_folder(&service)?);
        replace_all(&folder, &tasks, sole_account).map_err(CameraError::TaskFailures)
    })
}

/// The live camera folder.
struct CameraFolder(ITaskFolder);

impl TaskStore for CameraFolder {
    fn leaves(&self) -> Result<Vec<String>, String> {
        task_leaves(&self.0).map_err(|error| error.to_string())
    }

    fn read(&self, leaf: &str) -> Result<Option<TaskState>, String> {
        // SAFETY: plain query on a live folder with a fresh BSTR argument.
        let task = match unsafe { self.0.GetTask(&BSTR::from(leaf)) } {
            Ok(task) => task,
            Err(error) if means_absent(&error) => return Ok(None),
            Err(error) => return Err(task_failure(leaf, &error)),
        };
        // SAFETY: `task` is live and only read here.
        unsafe { task.Xml() }
            .and_then(|xml| {
                Ok(Some(TaskState {
                    xml: xml.to_string(),
                    dacl: task_dacl(&task)?,
                }))
            })
            .map_err(|error| task_failure(leaf, &error))
    }

    /// Registers the task as SYSTEM, then sets its access list again: replacing a
    /// task can keep the one it had.
    fn write(&self, leaf: &str, task: &TaskState) -> Result<(), String> {
        // SAFETY: the folder is live; the BSTRs and VARIANTs are owned values alive
        // for the call. The user id is SYSTEM with the service-account logon type,
        // so no password is passed.
        unsafe {
            self.0.RegisterTask(
                &BSTR::from(leaf),
                &BSTR::from(task.xml.as_str()),
                TASK_CREATE_OR_UPDATE.0,
                &VARIANT::from("SYSTEM"),
                &VARIANT::default(),
                TASK_LOGON_SERVICE_ACCOUNT,
                &VARIANT::from(task.dacl.as_str()),
            )
        }
        // SAFETY: the registered task just returned is live; the BSTR is an owned
        // value alive for the call and flags 0 is the only value.
        .and_then(|registered| unsafe {
            registered.SetSecurityDescriptor(&BSTR::from(task.dacl.as_str()), 0)
        })
        .map_err(|error| task_failure(leaf, &error))
    }

    fn delete(&self, leaf: &str) -> Result<(), String> {
        // SAFETY: the folder is live and the name is an owned value; flags 0 is the
        // only value.
        unsafe { self.0.DeleteTask(&BSTR::from(leaf), 0) }
            .map_err(|error| task_failure(leaf, &error))
    }
}

/// The access list of `task`, as SDDL text.
fn task_dacl(task: &IRegisteredTask) -> windows::core::Result<String> {
    // SAFETY: plain read of a live task.
    unsafe { task.GetSecurityDescriptor(DACL_SECURITY_INFORMATION) }.map(|dacl| dacl.to_string())
}

/// The names of the camera folder's tasks that only the user `account`, besides
/// administrators, may start. Empty when the folder does not exist; an error when
/// it or one of its tasks cannot be read.
pub(crate) fn tasks_startable_by(account: String) -> Result<Vec<String>, CameraError> {
    on_task_thread(move || {
        let service = connect()?;
        let Some(folder) = existing_camera_folder(&service)? else {
            return Ok(Vec::new());
        };
        let mut startable = Vec::new();
        for task in folder_tasks(&folder)? {
            let dacl = task_dacl(&task).map_err(|error| os_error(&error))?;
            if sole_account(&dacl).as_ref() == Some(&account) {
                startable.push(task_name(&task)?);
            }
        }
        Ok(startable)
    })
}

/// The `DACL_SECURITY_INFORMATION` flag of `GetSecurityDescriptor`: the Win32 value 4.
const DACL_SECURITY_INFORMATION: i32 = 4;

/// The one account that a DACL in SDDL text lets read and start the task, when it admits
/// nobody else but administrators and SYSTEM. Every entry must be understood: anything
/// that is not a plain allow entry of a known identity gives `None`, and so does a
/// built-in group such as everyone who is signed in.
fn sole_account(dacl: &str) -> Option<String> {
    let mut account = None;
    for ace in dacl.split('(').skip(1) {
        let fields: Vec<&str> = ace.trim_end().trim_end_matches(')').split(';').collect();
        let ["A", _, rights, "", "", trustee] = fields[..] else {
            return None;
        };
        let sid = canonical_sid(trustee)?;
        if sid == ADMINISTRATORS || sid == SYSTEM {
            continue;
        }
        if !is_account(&sid)
            || access_mask(rights) != Some(READ_AND_START)
            || account.as_ref().is_some_and(|known| *known != sid)
        {
            return None;
        }
        account = Some(sid);
    }
    account
}

/// Whether `sid` has the form of a local, domain or Microsoft Entra account, which the
/// groups of every Windows computer, such as `Users`, do not have. A domain group or a
/// custom local group has it too, but OpenLogi never registers a task for one. The name
/// is not looked up: that fails for a domain account while the domain cannot be reached,
/// and its task must stay.
fn is_account(sid: &str) -> bool {
    ["S-1-5-21-", "S-1-12-1-"]
        .iter()
        .any(|prefix| sid.starts_with(prefix))
}

/// The access mask of an SDDL rights field: a hexadecimal number or a run of the
/// file-right names Windows writes for a task. `None` for anything else.
fn access_mask(rights: &str) -> Option<u32> {
    if let Some(hex) = rights.strip_prefix("0x") {
        return u32::from_str_radix(hex, 16).ok();
    }
    let mut rest = rights;
    let mut mask = 0;
    while !rest.is_empty() {
        let (name, tail) = rest.split_at_checked(2)?;
        mask |= match name {
            "FA" => 0x001f_01ff,
            "FR" => 0x0012_0089,
            "FW" => 0x0012_0116,
            "FX" => 0x0012_00a0,
            _ => return None,
        };
        rest = tail;
    }
    Some(mask)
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

/// Deletes every task of the camera folder, then lists the folder again: success
/// means none of them is left. A folder that does not exist is success; a folder
/// that cannot be read is a failure. Every task is attempted and every refusal is
/// reported.
pub(crate) fn delete_tasks() -> Result<(), CameraError> {
    on_task_thread(|| {
        let service = connect()?;
        let Some(folder) = existing_camera_folder(&service)?.map(CameraFolder) else {
            return Ok(());
        };
        let mut failures: Vec<String> = task_leaves(&folder.0)?
            .iter()
            .filter_map(|leaf| folder.delete(leaf).err())
            .collect();
        if failures.is_empty() {
            failures = task_leaves(&folder.0)?
                .into_iter()
                .map(|leaf| format!("{leaf}: the task is still registered"))
                .collect();
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(CameraError::TaskFailures(failures))
        }
    })
}

/// The camera folder, or `None` when Windows says that it does not exist.
fn existing_camera_folder(service: &ITaskService) -> Result<Option<ITaskFolder>, CameraError> {
    // SAFETY: plain query on a connected service with a fresh BSTR argument.
    match unsafe { service.GetFolder(&BSTR::from(CAMERA_FOLDER)) } {
        Ok(folder) => Ok(Some(folder)),
        Err(error) if means_absent(&error) => Ok(None),
        Err(error) => Err(os_error(&error)),
    }
}

/// Whether `error` says that a task or a task folder does not exist, as opposed to
/// one that could not be read.
fn means_absent(error: &WindowsError) -> bool {
    [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND]
        .into_iter()
        .any(|absent| error.code() == absent.to_hresult())
}

/// Every task in `folder`, hidden ones included.
fn folder_tasks(folder: &ITaskFolder) -> Result<Vec<IRegisteredTask>, CameraError> {
    // SAFETY: plain read of a live folder.
    let tasks = unsafe { folder.GetTasks(TASK_ENUM_HIDDEN.0) }.map_err(|error| os_error(&error))?;
    // SAFETY: plain read of a live collection.
    let count = unsafe { tasks.Count() }.map_err(|error| os_error(&error))?;
    (1..=count)
        .map(|index| {
            // SAFETY: the collection is live, counts from 1, and `index` is in range.
            unsafe { tasks.get_Item(&VARIANT::from(index)) }.map_err(|error| os_error(&error))
        })
        .collect()
}

fn task_name(task: &IRegisteredTask) -> Result<String, CameraError> {
    // SAFETY: plain read of a live task.
    unsafe { task.Name() }
        .map(|name| name.to_string())
        .map_err(|error| os_error(&error))
}

/// The names of every task in `folder`, hidden ones included.
fn task_leaves(folder: &ITaskFolder) -> Result<Vec<String>, CameraError> {
    folder_tasks(folder)?.iter().map(task_name).collect()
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
    use windows::core::HRESULT;

    use super::*;
    use crate::system_camera::CameraPower;
    use crate::windows::account::current_account_sid;
    use crate::windows::camera_tasks::{TASK_FOLDER, arguments, task_xml};

    #[test]
    fn the_folder_constants_agree_with_the_task_folder() {
        assert_eq!(format!("{CAMERA_FOLDER}\\"), TASK_FOLDER);
        assert_eq!(format!("{OPENLOGI_FOLDER}\\{CAMERA_LEAF}"), CAMERA_FOLDER);
    }

    const ACCOUNT: &str = "S-1-5-21-1000000001-1000000002-1000000003-1001";
    const OTHER: &str = "S-1-5-21-1000000001-1000000002-1000000003-1002";

    #[test]
    fn the_account_may_only_read_and_start_the_task() {
        let sddl = task_sddl(ACCOUNT);
        assert_eq!(
            sddl,
            format!("D:(A;;FA;;;BA)(A;;FA;;;SY)(A;;FRFX;;;{ACCOUNT})")
        );
        assert_eq!(sole_account(&sddl).as_deref(), Some(ACCOUNT));
    }

    /// The shape Windows returns: masks as numbers, plus the entries it inherits
    /// from the folder and adds for SYSTEM.
    #[test]
    fn the_descriptor_windows_reports_is_accepted() {
        let dacl = format!(
            "D:AI(A;;FA;;;BA)(A;;FA;;;SY)(A;;0x1200a9;;;{ACCOUNT})(A;ID;0x1f019f;;;BA)\
             (A;ID;0x1f019f;;;SY)(A;ID;FA;;;BA)(A;;FR;;;SY)"
        );
        assert_eq!(sole_account(&dacl).as_deref(), Some(ACCOUNT));
    }

    #[test]
    fn a_descriptor_that_admits_anyone_else_is_refused() {
        for trustee in ["IU", "WD", "AU", "BU", "S-1-5-4", OTHER, "unknown"] {
            for entry in [
                format!("(A;;FR;;;{trustee})"),
                format!("(A;ID;0x1200a9;;;{trustee})"),
            ] {
                let dacl = format!("{}{entry}", task_sddl(ACCOUNT));
                assert_eq!(sole_account(&dacl), None, "{dacl}");
            }
        }
    }

    /// A group alone is not one user. An earlier version registered its tasks for `IU`,
    /// everyone who is signed in.
    #[test]
    fn a_descriptor_for_a_group_alone_is_refused() {
        for group in ["IU", "WD", "AU", "BU", "S-1-5-4", "S-1-1-0", "S-1-5-32-545"] {
            for rights in ["FRFX", "0x1200a9"] {
                let dacl = format!("D:(A;;FA;;;BA)(A;;FA;;;SY)(A;;{rights};;;{group})");
                assert_eq!(sole_account(&dacl), None, "{dacl}");
            }
        }
    }

    #[test]
    fn a_microsoft_entra_account_is_one_user() {
        let account = "S-1-12-1-1000000001-1000000002-1000000003-1000000004";
        let sddl = task_sddl(account);
        assert_eq!(sole_account(&sddl).as_deref(), Some(account));
    }

    #[test]
    fn the_account_never_gets_more_or_less_than_start() {
        for rights in ["FA", "FR", "FX", "FRFW", "0x1f019f", "GA", "F", ""] {
            let dacl = format!("D:(A;;FA;;;BA)(A;;FA;;;SY)(A;;{rights};;;{ACCOUNT})");
            assert_eq!(sole_account(&dacl), None, "{dacl}");
        }
    }

    #[test]
    fn a_missing_or_unusual_descriptor_is_refused() {
        let denied = format!("D:(D;;FX;;;{ACCOUNT})(A;;FRFX;;;{ACCOUNT})");
        for dacl in ["", "D:", "D:NO_ACCESS_CONTROL", "D:(A;;FA;;;BA)", &denied] {
            assert_eq!(sole_account(dacl), None, "{dacl}");
        }
    }

    #[test]
    fn only_a_missing_folder_counts_as_absent() {
        let failed = |code: u32| WindowsError::from_hresult(HRESULT(code.cast_signed()));
        assert!(means_absent(&failed(0x8007_0002)));
        assert!(means_absent(&failed(0x8007_0003)));
        // Access denied, service unavailable, RPC server unavailable.
        for code in [0x8007_0005, 0x8004_1315, 0x8007_06ba] {
            assert!(!means_absent(&failed(code)), "{code:#x}");
        }
    }

    /// Task Scheduler checks the definition, the account, the logon type and the
    /// descriptor of a real switch task, and registers nothing: the call is made
    /// with `TASK_VALIDATE_ONLY` in the root folder, under a name no task uses.
    #[test]
    fn task_scheduler_accepts_a_switch_task_with_the_camera_descriptor() {
        let account = current_account_sid().expect("the test process has a user");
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
                    &VARIANT::from(task_sddl(&account).as_str()),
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
