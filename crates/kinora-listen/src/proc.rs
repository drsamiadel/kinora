//! Child processes (yt-dlp, ffmpeg): never a visible console (`CREATE_NO_WINDOW`), below-normal
//! priority, and all inside one kill-on-close Windows job object that lives as long as Kinora —
//! when Kinora exits (even if it crashes) Windows ends them. Plus the ffmpeg command line.

use std::path::Path;
use std::process::{Command, Stdio};
#[cfg(windows)]
use std::sync::OnceLock;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;

/// A command for `exe`: no window, below-normal priority, UTF-8 Python output, no stdin.
pub fn hidden(exe: &Path) -> Command {
    let mut c = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }
    c.env("PYTHONIOENCODING", "utf-8").env("PYTHONUTF8", "1").stdin(Stdio::null());
    c
}

/// The process-wide job (raw handle; 0 when it could not be created). Never closed: the
/// handle closes when Kinora exits, which kills what is still running.
#[cfg(windows)]
fn job() -> isize {
    static JOB: OnceLock<isize> = OnceLock::new();
    *JOB.get_or_init(|| {
        use windows::core::PCWSTR;
        use windows::Win32::System::JobObjects::{CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE};
        // SAFETY: plain Win32 calls with valid arguments.
        unsafe {
            let Ok(h) = CreateJobObjectW(None, PCWSTR::null()) else { return 0 };
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let _ = SetInformationJobObject(h, JobObjectExtendedLimitInformation, &info as *const _ as *const _, std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32);
            h.0 as isize
        }
    })
}

/// Put a freshly started child into the kill-on-close job.
#[cfg(not(windows))]
pub fn adopt(_child: &std::process::Child) {
    // macOS: no job objects. The player kills its ffmpeg / yt-dlp children when it stops.
}

/// Put a freshly started child into the kill-on-close job.
#[cfg(windows)]
pub fn adopt(child: &std::process::Child) {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::AssignProcessToJobObject;
    let j = job();
    if j == 0 {
        return;
    }
    // SAFETY: valid job and process handles.
    unsafe {
        let _ = AssignProcessToJobObject(HANDLE(j as *mut _), HANDLE(child.as_raw_handle() as _));
    }
}

/// Output sample rate of the decoder.
pub const RATE: u32 = 48_000;
/// Output channels of the decoder.
pub const CHANNELS: usize = 2;

/// Seconds for an ffmpeg argument (`"12.345"`).
fn secs(s: f64) -> String {
    let t = format!("{:.3}", s.max(0.0));
    t.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// ffmpeg arguments (without the executable): read `url` straight from the network (reconnect
/// on drops), start at `start` seconds (input seek: only what is needed is downloaded), drop
/// any video, change the tempo with `atempo` (pitch kept) and write 48 kHz stereo `f32le` PCM to
/// stdout.
pub fn ffmpeg_args(url: &str, headers: &[(String, String)], start: f64, speed: f32) -> Vec<String> {
    let mut a: Vec<String> = ["-hide_banner", "-nostdin", "-loglevel", "error"].iter().map(|s| s.to_string()).collect();
    if url.starts_with("http://") || url.starts_with("https://") {
        a.extend(["-reconnect", "1", "-reconnect_streamed", "1", "-reconnect_delay_max", "5"].iter().map(|s| s.to_string()));
        let mut extra = String::new();
        for (k, v) in headers {
            if k.eq_ignore_ascii_case("user-agent") {
                a.push("-user_agent".into());
                a.push(v.clone());
            } else {
                extra.push_str(&format!("{k}: {v}\r\n"));
            }
        }
        if !extra.is_empty() {
            a.push("-headers".into());
            a.push(extra);
        }
    }
    if start > 0.05 {
        a.push("-ss".into());
        a.push(secs(start));
    }
    a.push("-i".into());
    a.push(url.into());
    a.extend(["-vn", "-sn", "-dn"].iter().map(|s| s.to_string()));
    if (speed - 1.0).abs() > 0.001 {
        a.push("-af".into());
        a.push(format!("atempo={}", secs(speed.clamp(0.5, 2.0) as f64)));
    }
    a.extend(["-f", "f32le", "-ac", "2", "-ar", "48000", "pipe:1"].iter().map(|s| s.to_string()));
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ffmpeg_command_line() {
        let h = vec![("Accept".to_owned(), "*/*".to_owned()), ("User-Agent".to_owned(), "Mozilla/5.0 (X)".to_owned()), ("Referer".to_owned(), "https://www.youtube.com/".to_owned())];
        let a = ffmpeg_args("https://r.googlevideo.com/v?x=1", &h, 75.5, 1.25);
        let s = a.join(" ");
        assert!(s.starts_with("-hide_banner -nostdin -loglevel error -reconnect 1 -reconnect_streamed 1 -reconnect_delay_max 5"), "{s}");
        let ua = a.iter().position(|x| x == "-user_agent").unwrap();
        assert_eq!(a[ua + 1], "Mozilla/5.0 (X)");
        let hd = a.iter().position(|x| x == "-headers").unwrap();
        assert_eq!(a[hd + 1], "Accept: */*\r\nReferer: https://www.youtube.com/\r\n");
        let ss = a.iter().position(|x| x == "-ss").unwrap();
        let i = a.iter().position(|x| x == "-i").unwrap();
        assert!(ss < i, "input seek: -ss before -i");
        assert_eq!(a[ss + 1], "75.5");
        assert_eq!(a[i + 1], "https://r.googlevideo.com/v?x=1");
        assert!(s.contains("-vn") && s.contains("-af atempo=1.25"));
        assert!(s.ends_with("-f f32le -ac 2 -ar 48000 pipe:1"));
        // From the start at normal speed: no -ss, no filter; a local file gets no network options.
        let b = ffmpeg_args("C:\\a.m4a", &[], 0.0, 1.0).join(" ");
        assert!(!b.contains("-ss") && !b.contains("atempo") && !b.contains("-reconnect") && !b.contains("-headers"));
        assert_eq!(ffmpeg_args("https://x", &[], 3.0, 0.75).iter().find(|x| x.starts_with("atempo")).unwrap(), "atempo=0.75");
        assert_eq!(secs(12.0), "12");
        assert_eq!(secs(-1.0), "0");
    }
}
