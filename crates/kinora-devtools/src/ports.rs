//! Listening ports with their owning program, and the "dev servers" quick view.
//!
//! [`listeners`] turns the TCP / UDP tables of `kinora_net::conns` into one row per
//! (protocol, port, process); [`scan`] adds the program details (name, path, command line,
//! start time, project folder) with a per-process cache, so a refresh every few seconds costs
//! two table reads and nothing else.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::LazyLock;

use kinora_net::conns::{self, Conn, Proto, LISTEN};
use kinora_startup::protected::{lock_for, Lock};
use parking_lot::Mutex;

use crate::procinfo;

/// One listening socket group: a process listening on a port (all its addresses).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listener {
    /// TCP or UDP.
    pub proto: Proto,
    /// Port number.
    pub port: u16,
    /// Local addresses it listens on (`0.0.0.0`, `::`, `127.0.0.1`…).
    pub addrs: Vec<IpAddr>,
    /// Owner process id.
    pub pid: u32,
}

impl Listener {
    /// Reachable from other devices (listens on a wildcard or a non-loopback address)?
    pub fn public(&self) -> bool {
        self.addrs.iter().any(|a| !a.is_loopback())
    }
}

/// Listening rows from raw tables: TCP in LISTEN state and every UDP endpoint, grouped by
/// (protocol, port, pid), sorted by port. `udp`: include UDP rows.
pub fn listeners(rows: &[Conn], udp: bool) -> Vec<Listener> {
    let mut map: HashMap<(bool, u16, u32), Vec<IpAddr>> = HashMap::new();
    for c in rows {
        let ok = match c.proto {
            Proto::Tcp => c.state == LISTEN,
            Proto::Udp => udp,
        };
        if !ok || c.local.port() == 0 {
            continue;
        }
        let e = map.entry((c.proto == Proto::Tcp, c.local.port(), c.pid)).or_default();
        if !e.contains(&c.local.ip()) {
            e.push(c.local.ip());
        }
    }
    let mut v: Vec<Listener> = map
        .into_iter()
        .map(|((tcp, port, pid), mut addrs)| {
            addrs.sort();
            Listener { proto: if tcp { Proto::Tcp } else { Proto::Udp }, port, addrs, pid }
        })
        .collect();
    v.sort_by_key(|l| (l.port, l.proto != Proto::Tcp, l.pid));
    v
}

/// Split a command line into arguments (Windows `CommandLineToArgvW` rules, simplified).
pub fn split_args(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut any = false;
    let mut bs = 0usize;
    for c in cmd.chars() {
        match c {
            '\\' => {
                bs += 1;
                continue;
            }
            '"' => {
                cur.extend(std::iter::repeat_n('\\', bs / 2));
                if bs % 2 == 1 {
                    cur.push('"');
                } else {
                    quoted = !quoted;
                    any = true;
                }
            }
            ' ' | '\t' if !quoted => {
                cur.extend(std::iter::repeat_n('\\', bs));
                if !cur.is_empty() || any {
                    out.push(std::mem::take(&mut cur));
                }
                any = false;
            }
            _ => {
                cur.extend(std::iter::repeat_n('\\', bs));
                cur.push(c);
            }
        }
        bs = 0;
    }
    cur.extend(std::iter::repeat_n('\\', bs));
    if !cur.is_empty() || any {
        out.push(cur);
    }
    out
}

/// What kind of dev server a process is (display label), from its exe name and command line.
pub fn dev_kind(exe_name: &str, cmdline: &str) -> Option<&'static str> {
    let n = exe_name.to_lowercase();
    let c = cmdline.to_lowercase().replace('/', "\\");
    let has = |s: &str| c.contains(s);
    if n == "node.exe" || n == "bun.exe" || n == "deno.exe" {
        let fw = [
            ("\\next\\", "Next.js"),
            ("next dev", "Next.js"),
            ("\\vite\\", "Vite"),
            ("\\nuxt", "Nuxt"),
            ("\\astro\\", "Astro"),
            ("\\@angular\\cli", "Angular"),
            ("\\react-scripts\\", "React"),
            ("\\@remix-run\\", "Remix"),
            ("\\@sveltejs\\kit", "SvelteKit"),
            ("\\webpack-dev-server", "webpack"),
            ("\\webpack\\", "webpack"),
            ("\\@vue\\cli-service", "Vue CLI"),
            ("\\gatsby", "Gatsby"),
            ("\\@storybook\\", "Storybook"),
            ("\\nodemon\\", "nodemon"),
            ("\\ts-node", "ts-node"),
            ("\\tsx\\", "tsx"),
            ("\\http-server\\", "http-server"),
            ("\\serve\\", "serve"),
            ("\\expo\\", "Expo"),
            ("\\@nestjs\\", "NestJS"),
            ("\\json-server", "json-server"),
        ];
        if let Some((_, l)) = fw.iter().find(|(k, _)| has(k)) {
            return Some(l);
        }
        return Some(match n.as_str() {
            "bun.exe" => "Bun",
            "deno.exe" => "Deno",
            _ => "Node.js",
        });
    }
    if n.starts_with("python") || n == "py.exe" || n == "pythonw.exe" || n == "uvicorn.exe" || n == "flask.exe" || n == "gunicorn.exe" {
        if (has("manage.py") && has("runserver")) || has("django") {
            return Some("Django");
        }
        if has("uvicorn") || n == "uvicorn.exe" {
            return Some("Uvicorn");
        }
        if has("flask") || n == "flask.exe" {
            return Some("Flask");
        }
        if has("jupyter") {
            return Some("Jupyter");
        }
        if has("http.server") {
            return Some("Python http.server");
        }
        return Some("Python");
    }
    if n == "dotnet.exe" {
        return Some(if has(" watch") { ".NET watch" } else { ".NET" });
    }
    let other = [
        ("php.exe", "PHP"),
        ("ruby.exe", "Ruby"),
        ("rails.exe", "Rails"),
        ("java.exe", "Java"),
        ("javaw.exe", "Java"),
        ("hugo.exe", "Hugo"),
        ("caddy.exe", "Caddy"),
        ("air.exe", "Go (air)"),
        ("trunk.exe", "Trunk"),
        ("cargo-watch.exe", "cargo-watch"),
        ("wrangler.exe", "Wrangler"),
        ("iisexpress.exe", "IIS Express"),
    ];
    other.iter().find(|(e, _)| *e == n).map(|(_, l)| *l)
}

fn is_system_dir(d: &str) -> bool {
    let l = d.to_lowercase();
    let win = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into()).to_lowercase();
    l.starts_with(&win) || l.contains("\\program files")
}

/// The project folder of a dev server: its current folder when known (and not a system
/// folder), else the folder before `\node_modules\` in an argument, else the folder of the
/// first script / project file argument.
pub fn project_dir(cmdline: &str, cwd: Option<&str>) -> Option<String> {
    if let Some(d) = cwd.map(|d| d.trim_end_matches('\\')).filter(|d| !d.is_empty() && !is_system_dir(d)) {
        return Some(if d.ends_with(':') { format!("{d}\\") } else { d.to_owned() });
    }
    let args = split_args(cmdline);
    for a in args.iter().skip(1) {
        let a = a.replace('/', "\\");
        if let Some(i) = a.to_lowercase().find("\\node_modules\\") {
            let d = &a[..i];
            if d.len() > 2 {
                return Some(d.to_owned());
            }
        }
    }
    const EXT: [&str; 9] = [".js", ".mjs", ".cjs", ".ts", ".py", ".dll", ".csproj", ".php", ".rb"];
    for a in args.iter().skip(1) {
        let a = a.replace('/', "\\");
        let l = a.to_lowercase();
        let abs = l.len() > 3 && l.as_bytes()[1] == b':' && l.as_bytes()[2] == b'\\';
        if abs && EXT.iter().any(|e| l.ends_with(e)) {
            if let Some((dir, _)) = a.rsplit_once('\\') {
                if !is_system_dir(dir) {
                    return Some(dir.to_owned());
                }
            }
        }
    }
    None
}

/// Does a row match the filter? Tokens separated by spaces / commas, any token matching is
/// enough: a number matches ports starting with it, text matches the name, path, command line
/// or project folder (case-insensitive). An empty filter matches everything.
pub fn matches(row: &PortRow, filter: &str) -> bool {
    let toks: Vec<String> = filter.split([' ', ',', ';']).map(|t| t.trim().to_lowercase()).filter(|t| !t.is_empty()).collect();
    if toks.is_empty() {
        return true;
    }
    toks.iter().any(|t| {
        if t.chars().all(|c| c.is_ascii_digit()) {
            return row.port.to_string().starts_with(t.as_str()) || row.pid.to_string() == *t;
        }
        row.name.to_lowercase().contains(t)
            || row.exe.to_lowercase().contains(t)
            || row.cmdline.to_lowercase().contains(t)
            || row.project.to_lowercase().contains(t)
            || row.dev.is_some_and(|d| d.to_lowercase().contains(t))
    })
}

/// A listening port with its program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortRow {
    /// TCP / UDP.
    pub proto: Proto,
    /// Port.
    pub port: u16,
    /// Addresses.
    pub addrs: Vec<IpAddr>,
    /// Process id.
    pub pid: u32,
    /// Process creation time (FILETIME ticks, 0 unknown): with `pid`, a `kinora_startup` `ProcId`.
    pub created: i64,
    /// Exe file name (`node.exe`).
    pub name: String,
    /// Full exe path (empty when not readable).
    pub exe: String,
    /// Command line (empty when not readable).
    pub cmdline: String,
    /// Start time, Unix seconds (0 unknown).
    pub started: u64,
    /// Kinora never stops it (Windows / anti-cheat / launcher / Kinora).
    pub lock: Option<Lock>,
    /// Dev server label (`"Vite"`), if it is one.
    pub dev: Option<&'static str>,
    /// Project folder of a dev server (empty otherwise).
    pub project: String,
}

impl PortRow {
    /// Listens on all / non-loopback addresses.
    pub fn public(&self) -> bool {
        self.addrs.iter().any(|a| !a.is_loopback())
    }
    /// `kinora_startup::actions` process identity.
    pub fn proc_id(&self) -> (u32, i64) {
        (self.pid, self.created)
    }
    /// A browser can open it (TCP).
    pub fn openable(&self) -> bool {
        self.proto == Proto::Tcp && self.lock.is_none()
    }
}

#[derive(Clone, Default)]
struct ProcCache {
    created: i64,
    exe: String,
    cmdline: String,
    project: String,
    dev: Option<&'static str>,
}

static CACHE: LazyLock<Mutex<HashMap<u32, ProcCache>>> = LazyLock::new(Default::default);

/// Program details of a pid (cached per process identity). `locked`: protected processes
/// (Windows core, anti-cheat, launchers) are not opened beyond their start time and path.
fn details(pid: u32, name: &str, locked: bool) -> ProcCache {
    let created = procinfo::created(pid);
    if let Some(c) = CACHE.lock().get(&pid).filter(|c| c.created == created) {
        return c.clone();
    }
    let exe = if locked { String::new() } else { kinora_shell_core::shell::exe_of(pid) };
    let cmdline = if pid > 4 && !locked { procinfo::command_line(pid) } else { String::new() };
    let dev = dev_kind(name, &cmdline);
    let project = if dev.is_some() { project_dir(&cmdline, procinfo::current_dir(pid).as_deref()).unwrap_or_default() } else { String::new() };
    let c = ProcCache { created, exe, cmdline, project, dev };
    CACHE.lock().insert(pid, c.clone());
    c
}

/// Current listening ports with program details. Worker threads only (a few ms).
pub fn scan(udp: bool) -> Vec<PortRow> {
    let mut rows = conns::tcp();
    if udp {
        rows.extend(conns::udp());
    }
    let ls = listeners(&rows, udp);
    let names = conns::process_names();
    let mut out = Vec::with_capacity(ls.len());
    let mut live = std::collections::HashSet::new();
    for l in ls {
        live.insert(l.pid);
        let name = names.get(&l.pid).cloned().unwrap_or_else(|| if l.pid == 4 { "System".into() } else { String::new() });
        let lock = lock_for(&name, l.pid);
        let d = details(l.pid, &name, lock.is_some());
        out.push(PortRow {
            proto: l.proto,
            port: l.port,
            addrs: l.addrs,
            pid: l.pid,
            created: d.created,
            started: if d.created > 0 { procinfo::filetime_to_unix(d.created) } else { 0 },
            lock,
            name,
            exe: d.exe,
            cmdline: d.cmdline,
            dev: d.dev,
            project: d.project,
        });
    }
    CACHE.lock().retain(|pid, _| live.contains(pid));
    out
}

/// Dev servers: one row per process (its ports joined), sorted by first port.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevServer {
    /// Label (`"Next.js"`).
    pub kind: &'static str,
    /// Ports it listens on (TCP), ascending.
    pub ports: Vec<u16>,
    /// First row of the process (name, path, command line, project, lock…).
    pub row: PortRow,
}

/// Group the TCP rows of dev processes.
pub fn dev_servers(rows: &[PortRow]) -> Vec<DevServer> {
    let mut by_pid: Vec<DevServer> = Vec::new();
    for r in rows.iter().filter(|r| r.dev.is_some() && r.proto == Proto::Tcp) {
        match by_pid.iter_mut().find(|d| d.row.pid == r.pid) {
            Some(d) => {
                if !d.ports.contains(&r.port) {
                    d.ports.push(r.port);
                }
            }
            None => by_pid.push(DevServer { kind: r.dev.unwrap_or(""), ports: vec![r.port], row: r.clone() }),
        }
    }
    for d in &mut by_pid {
        d.ports.sort_unstable();
    }
    by_pid.sort_by_key(|d| d.ports.first().copied().unwrap_or(0));
    by_pid
}

/// Open `http://localhost:<port>` in the default browser.
pub fn open_in_browser(port: u16) {
    kinora_shell_core::util::open(&format!("http://localhost:{port}"), "", false);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

    fn tcp(ip: IpAddr, port: u16, state: u32, pid: u32) -> Conn {
        Conn { proto: Proto::Tcp, local: SocketAddr::new(ip, port), remote: None, state, pid }
    }

    #[test]
    fn port_table_parsing() {
        let any4 = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
        let any6 = IpAddr::V6(Ipv6Addr::UNSPECIFIED);
        let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let rows = vec![
            tcp(any4, 5173, LISTEN, 100),
            tcp(any6, 5173, LISTEN, 100),
            tcp(lo, 3000, LISTEN, 200),
            tcp(lo, 3000, 5, 200),     // established connection: not a listener
            tcp(lo, 51000, 5, 300),    // client socket
            tcp(any4, 0, LISTEN, 300), // bogus
            Conn { proto: Proto::Udp, local: SocketAddr::new(any4, 5353), remote: None, state: 0, pid: 400 },
        ];
        let l = listeners(&rows, false);
        assert_eq!(l.len(), 2);
        assert_eq!((l[0].port, l[0].pid, l[0].addrs.len(), l[0].public()), (3000, 200, 1, false));
        assert_eq!((l[1].port, l[1].pid, l[1].addrs.len(), l[1].public()), (5173, 100, 2, true));
        let l = listeners(&rows, true);
        assert_eq!(l.len(), 3);
        assert_eq!((l[2].port, l[2].proto), (5353, Proto::Udp));
    }

    #[test]
    fn args() {
        assert_eq!(split_args(r#""C:\Program Files\nodejs\node.exe" "C:\a b\node_modules\vite\bin\vite.js" --port 5173"#), vec![
            r"C:\Program Files\nodejs\node.exe",
            r"C:\a b\node_modules\vite\bin\vite.js",
            "--port",
            "5173"
        ]);
        assert_eq!(split_args(r#"a "" b"#), vec!["a", "", "b"]);
        assert_eq!(split_args(r#"x "say \"hi\"" C:\dir\"#), vec!["x", r#"say "hi""#, r"C:\dir\"]);
    }

    #[test]
    fn dev_detection() {
        assert_eq!(dev_kind("node.exe", r"node C:\w\app\node_modules\next\dist\server\lib\start-server.js"), Some("Next.js"));
        assert_eq!(dev_kind("node.exe", r#""node" "C:/w/site/node_modules/vite/bin/vite.js""#), Some("Vite"));
        assert_eq!(dev_kind("node.exe", "node server.js"), Some("Node.js"));
        assert_eq!(dev_kind("python.exe", r"python manage.py runserver 8000"), Some("Django"));
        assert_eq!(dev_kind("python3.12.exe", r"python -m uvicorn main:app --reload"), Some("Uvicorn"));
        assert_eq!(dev_kind("dotnet.exe", "dotnet watch run"), Some(".NET watch"));
        assert_eq!(dev_kind("chrome.exe", "chrome --type=renderer"), None);
        assert_eq!(dev_kind("svchost.exe", ""), None);
    }

    #[test]
    fn project_folder() {
        assert_eq!(project_dir("node x.js", Some(r"D:\code\shop\")).as_deref(), Some(r"D:\code\shop"));
        assert_eq!(project_dir(r#""C:\Program Files\nodejs\node.exe" D:\code\blog\node_modules\vite\bin\vite.js"#, None).as_deref(), Some(r"D:\code\blog"));
        assert_eq!(project_dir(r"python D:\api\main.py", Some(r"C:\Windows\System32")).as_deref(), Some(r"D:\api"));
        assert_eq!(project_dir("python -m http.server", None), None);
    }

    #[test]
    fn filtering() {
        let r = PortRow {
            proto: Proto::Tcp,
            port: 5173,
            addrs: vec![],
            pid: 42,
            created: 0,
            name: "node.exe".into(),
            exe: r"C:\Program Files\nodejs\node.exe".into(),
            cmdline: "node vite".into(),
            started: 0,
            lock: None,
            dev: Some("Vite"),
            project: r"D:\code\blog".into(),
        };
        assert!(matches(&r, ""));
        assert!(matches(&r, "5173"));
        assert!(matches(&r, "51"));
        assert!(matches(&r, "3000, 5173, 8080"));
        assert!(!matches(&r, "3000 8080"));
        assert!(matches(&r, "NODE"));
        assert!(matches(&r, "blog"));
        assert!(matches(&r, "vite"));
        assert!(matches(&r, "42"));
        assert!(!matches(&r, "python"));
    }

    #[test]
    fn dev_grouping() {
        let mk = |port, pid, dev| PortRow {
            proto: Proto::Tcp,
            port,
            addrs: vec![],
            pid,
            created: 0,
            name: String::new(),
            exe: String::new(),
            cmdline: String::new(),
            started: 0,
            lock: None,
            dev,
            project: String::new(),
        };
        let d = dev_servers(&[mk(24678, 1, Some("Vite")), mk(5173, 1, Some("Vite")), mk(3000, 2, Some("Next.js")), mk(80, 3, None)]);
        assert_eq!(d.len(), 2);
        assert_eq!((d[0].kind, d[0].ports.clone()), ("Next.js", vec![3000]));
        assert_eq!((d[1].kind, d[1].ports.clone()), ("Vite", vec![5173, 24678]));
    }
}
