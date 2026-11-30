//! Ask the user to allow a [`Risk::Confirm`](crate::Risk::Confirm) tool call.
//!
//! [`ask`] blocks the calling (worker / pipe) thread for at most [`TIMEOUT`]:
//!
//! 1. when a `services::confirm` provider is set (a richer notch card can provide it), that
//!    provider answers;
//! 2. otherwise Kinora's own dialog does: the request is registered here and the app opens a
//!    small window for `services::open_tool("agent-confirm:<id>")` ([`ROUTE`]), which reads
//!    [`request`] and calls [`answer`]. The window closes itself when [`is_pending`] turns false
//!    (answered, timed out).
//!
//! No answer (closed window, timeout, no UI) counts as **no**.

use std::time::{Duration, Instant};

use kinora_shell_core::{runtime, services, tr, util};
use parking_lot::{Condvar, Mutex};

/// Longest wait for the user's answer.
pub const TIMEOUT: Duration = Duration::from_secs(60);
/// `services::open_tool` route prefix of Kinora's own confirmation window: `agent-confirm:<id>`.
pub const ROUTE: &str = "agent-confirm:";

struct Pending {
    id: u64,
    title: String,
    text: String,
    until: Instant,
    answer: Option<bool>,
}

static PENDING: Mutex<Vec<Pending>> = Mutex::new(Vec::new());
static CHANGED: Condvar = Condvar::new();
static NEXT_ID: Mutex<u64> = Mutex::new(1);

/// Ask with the standard title ("Allow this AI action?") and `text` (from
/// [`describe_call`](crate::describe_call)). True only for an explicit "Allow".
/// Never call it on the shell or GPUI thread.
pub fn ask(text: &str) -> bool {
    ask_titled(&tr("Allow this AI action?"), text)
}

/// [`ask`] with a custom title (already translated).
pub fn ask_titled(title: &str, text: &str) -> bool {
    if runtime::is_shell_thread() {
        util::log("agent: confirm asked on the shell thread; refused");
        return false;
    }
    if services::has_confirm() {
        return services::confirm(title, text);
    }
    if !services::has_open_tool() {
        return false;
    }
    let id = {
        let mut n = NEXT_ID.lock();
        let id = *n;
        *n += 1;
        id
    };
    PENDING.lock().push(Pending { id, title: title.to_owned(), text: text.to_owned(), until: Instant::now() + TIMEOUT, answer: None });
    services::open_tool(&format!("{ROUTE}{id}"));
    let answer = wait(id, TIMEOUT);
    util::log(format!("agent: confirmation {id} answered {answer:?}"));
    answer.unwrap_or(false)
}

/// Wait for the answer of `id` (removes the request).
fn wait(id: u64, limit: Duration) -> Option<bool> {
    let deadline = Instant::now() + limit;
    let mut list = PENDING.lock();
    loop {
        if let Some(i) = list.iter().position(|p| p.id == id) {
            if let Some(a) = list[i].answer {
                list.remove(i);
                CHANGED.notify_all();
                return Some(a);
            }
        } else {
            return None;
        }
        if Instant::now() >= deadline {
            list.retain(|p| p.id != id);
            CHANGED.notify_all();
            return None;
        }
        CHANGED.wait_until(&mut list, deadline);
    }
}

/// Title and text of a waiting request (for the dialog), `None` when it is gone.
pub fn request(id: u64) -> Option<(String, String)> {
    PENDING.lock().iter().find(|p| p.id == id && p.answer.is_none()).map(|p| (p.title.clone(), p.text.clone()))
}

/// Seconds left to answer `id` (0 when gone).
pub fn seconds_left(id: u64) -> u64 {
    PENDING.lock().iter().find(|p| p.id == id).map(|p| p.until.saturating_duration_since(Instant::now()).as_secs()).unwrap_or(0)
}

/// Is `id` still waiting for an answer?
pub fn is_pending(id: u64) -> bool {
    PENDING.lock().iter().any(|p| p.id == id && p.answer.is_none() && Instant::now() < p.until)
}

/// The user answered `id` (the dialog; any thread).
pub fn answer(id: u64, allow: bool) {
    let mut list = PENDING.lock();
    if let Some(p) = list.iter_mut().find(|p| p.id == id) {
        p.answer.get_or_insert(allow);
    }
    CHANGED.notify_all();
}

/// The id in an `agent-confirm:<id>` route.
pub fn route_id(route: &str) -> Option<u64> {
    route.strip_prefix(ROUTE)?.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn register(title: &str) -> u64 {
        let mut n = NEXT_ID.lock();
        let id = *n + 10_000;
        *n += 1;
        PENDING.lock().push(Pending { id, title: title.into(), text: "t".into(), until: Instant::now() + TIMEOUT, answer: None });
        id
    }

    #[test]
    fn answer_wakes_the_waiter() {
        let id = register("x");
        assert!(is_pending(id));
        assert_eq!(request(id).unwrap().0, "x");
        assert!(seconds_left(id) > 50);
        let t = std::thread::spawn(move || wait(id, Duration::from_secs(5)));
        std::thread::sleep(Duration::from_millis(50));
        answer(id, true);
        assert_eq!(t.join().unwrap(), Some(true));
        assert!(!is_pending(id));
        assert!(request(id).is_none());
    }

    #[test]
    fn timeout_is_no() {
        let id = register("y");
        assert_eq!(wait(id, Duration::from_millis(100)), None);
        assert!(!is_pending(id));
        // a late answer changes nothing
        answer(id, true);
        assert!(request(id).is_none());
    }

    #[test]
    fn routes() {
        assert_eq!(route_id("agent-confirm:42"), Some(42));
        assert_eq!(route_id("agent-confirm:x"), None);
        assert_eq!(route_id("clean"), None);
    }
}
