//! Task Scheduler tasks that start at logon or boot (`ITaskService`). Built-in tasks under
//! `\Microsoft\Windows\` are skipped unless asked for. COM must be initialised on the thread.

use windows::core::{Interface, BSTR};
use windows::Win32::Foundation::VARIANT_BOOL;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::TaskScheduler::*;
use windows::Win32::System::Variant::VARIANT;

/// One logon / boot task.
#[derive(Clone, Debug, Default)]
pub struct TaskInfo {
    /// Full path (`\Folder\Name`).
    pub path: String,
    /// Task name.
    pub name: String,
    /// Enabled in Task Scheduler.
    pub enabled: bool,
    /// Program of the first "start a program" action (empty for COM-handler tasks).
    pub exe: String,
    /// Its arguments.
    pub args: String,
    /// Author from the registration info.
    pub author: String,
    /// Runs at logon.
    pub logon: bool,
    /// Runs at boot.
    pub boot: bool,
    /// Under `\Microsoft\Windows\`.
    pub windows: bool,
}

/// Is a task path one of Windows' own (`\Microsoft\Windows\…`)?
pub fn is_windows_path(path: &str) -> bool {
    path.to_ascii_lowercase().starts_with("\\microsoft\\windows\\")
}

fn service() -> windows::core::Result<ITaskService> {
    unsafe {
        let s: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
        s.Connect(&VARIANT::default(), &VARIANT::default(), &VARIANT::default(), &VARIANT::default())?;
        Ok(s)
    }
}

/// Every task with a logon or boot trigger.
pub fn list(include_windows: bool) -> Result<Vec<TaskInfo>, String> {
    let svc = service().map_err(|e| e.message())?;
    let root = unsafe { svc.GetFolder(&BSTR::from("\\")) }.map_err(|e| e.message())?;
    let mut out = Vec::new();
    walk(&root, include_windows, &mut out, 0);
    Ok(out)
}

fn walk(folder: &ITaskFolder, include_windows: bool, out: &mut Vec<TaskInfo>, depth: u32) {
    if depth > 12 {
        return;
    }
    unsafe {
        if let Ok(tasks) = folder.GetTasks(TASK_ENUM_HIDDEN.0) {
            let n = tasks.Count().unwrap_or(0);
            for i in 1..=n {
                if let Ok(t) = tasks.get_Item(&VARIANT::from(i)) {
                    if let Some(info) = describe(&t) {
                        out.push(info);
                    }
                }
            }
        }
        if let Ok(subs) = folder.GetFolders(0) {
            let n = subs.Count().unwrap_or(0);
            for i in 1..=n {
                if let Ok(f) = subs.get_Item(&VARIANT::from(i)) {
                    let p = f.Path().map(|b| b.to_string()).unwrap_or_default();
                    if !include_windows && p.eq_ignore_ascii_case("\\Microsoft\\Windows") {
                        continue;
                    }
                    walk(&f, include_windows, out, depth + 1);
                }
            }
        }
    }
}

fn describe(t: &IRegisteredTask) -> Option<TaskInfo> {
    unsafe {
        let def = t.Definition().ok()?;
        let triggers = def.Triggers().ok()?;
        let mut n = 0i32;
        triggers.Count(&mut n).ok()?;
        let (mut logon, mut boot) = (false, false);
        for i in 1..=n {
            if let Ok(tr) = triggers.get_Item(i) {
                let mut ty = TASK_TRIGGER_TYPE2::default();
                if tr.Type(&mut ty).is_ok() {
                    let mut en = VARIANT_BOOL(-1);
                    let _ = tr.Enabled(&mut en);
                    if en.as_bool() {
                        logon |= ty == TASK_TRIGGER_LOGON;
                        boot |= ty == TASK_TRIGGER_BOOT;
                    }
                }
            }
        }
        if !logon && !boot {
            return None;
        }
        let path = t.Path().ok()?.to_string();
        let mut info = TaskInfo {
            name: t.Name().map(|b| b.to_string()).unwrap_or_default(),
            enabled: t.Enabled().map(|b| b.as_bool()).unwrap_or(false),
            windows: is_windows_path(&path),
            path,
            logon,
            boot,
            ..Default::default()
        };
        if let Ok(ri) = def.RegistrationInfo() {
            let mut a = BSTR::new();
            if ri.Author(&mut a).is_ok() {
                info.author = a.to_string();
            }
        }
        if let Ok(actions) = def.Actions() {
            let mut n = 0i32;
            let _ = actions.Count(&mut n);
            for i in 1..=n {
                let Ok(a) = actions.get_Item(i) else { continue };
                let mut ty = TASK_ACTION_TYPE::default();
                if a.Type(&mut ty).is_ok() && ty == TASK_ACTION_EXEC {
                    if let Ok(ex) = a.cast::<IExecAction>() {
                        let mut p = BSTR::new();
                        let mut g = BSTR::new();
                        let _ = ex.Path(&mut p);
                        let _ = ex.Arguments(&mut g);
                        info.exe = p.to_string();
                        info.args = g.to_string();
                        break;
                    }
                }
            }
        }
        Some(info)
    }
}

fn task(path: &str) -> windows::core::Result<IRegisteredTask> {
    let svc = service()?;
    unsafe {
        let root = svc.GetFolder(&BSTR::from("\\"))?;
        root.GetTask(&BSTR::from(path))
    }
}

/// Is a task currently enabled?
pub fn enabled(path: &str) -> windows::core::Result<bool> {
    unsafe { task(path)?.Enabled().map(|b| b.as_bool()) }
}

/// Enable / disable a task. `Err(hresult)`; `E_ACCESSDENIED` (0x80070005) means "needs admin".
pub fn set_enabled(path: &str, on: bool) -> Result<(), i32> {
    let t = task(path).map_err(|e| e.code().0)?;
    unsafe { t.SetEnabled(VARIANT_BOOL(if on { -1 } else { 0 })) }.map_err(|e| e.code().0)
}

/// The task's XML definition (to restore it after deleting).
pub fn xml(path: &str) -> Result<String, i32> {
    let t = task(path).map_err(|e| e.code().0)?;
    unsafe { t.Xml() }.map(|b| b.to_string()).map_err(|e| e.code().0)
}

/// Delete a task.
pub fn delete(path: &str) -> Result<(), i32> {
    let svc = service().map_err(|e| e.code().0)?;
    let (folder, name) = match path.rfind('\\') {
        Some(0) | None => ("\\".to_string(), path.trim_start_matches('\\').to_string()),
        Some(i) => (path[..i].to_string(), path[i + 1..].to_string()),
    };
    unsafe {
        let f = svc.GetFolder(&BSTR::from(folder.as_str())).map_err(|e| e.code().0)?;
        f.DeleteTask(&BSTR::from(name.as_str()), 0).map_err(|e| e.code().0)
    }
}

/// Register a task from its XML (restores a deleted task with its own principal).
pub fn register_xml(path: &str, xml: &str) -> Result<(), i32> {
    let svc = service().map_err(|e| e.code().0)?;
    unsafe {
        let root = svc.GetFolder(&BSTR::from("\\")).map_err(|e| e.code().0)?;
        let def = svc.NewTask(0).map_err(|e| e.code().0)?;
        def.SetXmlText(&BSTR::from(xml)).map_err(|e| e.code().0)?;
        let mut logon = TASK_LOGON_INTERACTIVE_TOKEN;
        if let Ok(p) = def.Principal() {
            let _ = p.LogonType(&mut logon);
        }
        let user = def
            .Principal()
            .ok()
            .and_then(|p| {
                let mut u = BSTR::new();
                p.UserId(&mut u).ok().map(|_| u.to_string())
            })
            .filter(|u| !u.is_empty())
            .map(|u| VARIANT::from(u.as_str()))
            .unwrap_or_default();
        root.RegisterTaskDefinition(&BSTR::from(path), &def, TASK_CREATE_OR_UPDATE.0, &user, &VARIANT::default(), logon, &VARIANT::default())
            .map(|_| ())
            .map_err(|e| e.code().0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_paths() {
        assert!(is_windows_path("\\Microsoft\\Windows\\Defrag\\ScheduledDefrag"));
        assert!(!is_windows_path("\\MicrosoftEdgeUpdateTaskMachineCore"));
        assert!(!is_windows_path("\\Kinora Cleaner (admin)"));
    }

    #[test]
    fn lists_without_changing_anything() {
        let co = crate::util::com_init();
        let r = list(false);
        assert!(r.is_ok(), "{r:?}");
        for t in r.unwrap() {
            assert!(!t.windows, "{}", t.path);
            assert!(t.logon || t.boot);
        }
        if co {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}
