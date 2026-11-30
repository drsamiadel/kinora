//! Every change Kinora makes to the hosts file or to environment variables goes through here:
//! a backup first (`devtools-backup\` in the data folder), then the change (directly or through
//! the elevated helper), then a journal record with what is needed to undo it
//! (`devtools-journal.json`). [`undo_last`] puts the last change back.
//!
//! All functions block (file I/O, maybe a UAC prompt): call them from worker threads.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::admin::{self, Op, Outcome};
use crate::envvars::{self, Scope, Value};
use crate::hosts;
use kinora_startup::util::unix_now;

/// How to undo one change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Undo {
    /// Put this backup copy back as the hosts file.
    Hosts {
        /// Backup file.
        backup: String,
    },
    /// Set the variable back (None = it did not exist).
    Env {
        /// Scope.
        scope: Scope,
        /// Name.
        name: String,
        /// Previous value.
        prev: Option<Value>,
    },
}

/// One journal record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    /// Unix seconds.
    pub time: u64,
    /// English description ("Hosts file saved", "Changed user variable Path").
    pub what: String,
    /// Undo step.
    pub undo: Undo,
}

/// Folder of the backups.
pub fn backup_dir() -> PathBuf {
    kinora_shell_core::util::data_dir().join("devtools-backup")
}

/// The journal file.
pub fn journal_path() -> PathBuf {
    kinora_shell_core::util::data_dir().join("devtools-journal.json")
}

/// Recorded changes, oldest first.
pub fn journal() -> Vec<Change> {
    std::fs::read(journal_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save_journal(j: &[Change]) {
    let _ = std::fs::create_dir_all(kinora_shell_core::util::data_dir());
    let keep = &j[j.len().saturating_sub(100)..];
    let _ = kinora_shell_core::util::write_atomic(&journal_path(), &serde_json::to_vec_pretty(keep).unwrap_or_default());
}

fn record(what: String, undo: Undo) {
    let mut j = journal();
    j.push(Change { time: unix_now(), what, undo });
    save_journal(&j);
}

fn outcome(o: Outcome) -> Result<(), String> {
    match o {
        Outcome::Done => Ok(()),
        Outcome::Declined => Err("Cancelled".into()),
        Outcome::Failed(e) => Err(e),
    }
}

/// Make a backup copy of the current hosts file. Returns its path.
pub fn backup_hosts() -> Result<PathBuf, String> {
    let dir = backup_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let text = hosts::read().map_err(|e| e.to_string())?;
    let p = dir.join(format!("hosts-{}.txt", unix_now()));
    std::fs::write(&p, text.as_bytes()).map_err(|e| e.to_string())?;
    Ok(p)
}

/// Save new hosts text: backup, write (UAC prompt when needed), journal, optional DNS flush.
pub fn save_hosts(text: &str, flush_dns: bool) -> Result<(), String> {
    let current = hosts::read().map_err(|e| e.to_string())?;
    if current == text {
        return Ok(());
    }
    let backup = backup_hosts()?;
    let r = outcome(admin::run_op(&Op::WriteHosts { content: text.to_owned() }));
    if r.is_err() {
        let _ = std::fs::remove_file(&backup);
        return r;
    }
    record("Hosts file saved".into(), Undo::Hosts { backup: backup.to_string_lossy().into_owned() });
    if flush_dns {
        kinora_net::dns::flush();
    }
    Ok(())
}

fn snapshot_env(scope: Scope) {
    let dir = backup_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let vars: Vec<(String, Value)> = envvars::read_all(scope).into_iter().map(|v| (v.name, v.value)).collect();
    let p = dir.join(format!("env-{}-{}.json", scope.label().to_lowercase(), unix_now()));
    let _ = std::fs::write(p, serde_json::to_vec_pretty(&vars).unwrap_or_default());
}

fn write_env(scope: Scope, name: &str, value: Option<&Value>) -> Result<(), String> {
    match scope {
        Scope::User => envvars::set_now(scope, name, value),
        Scope::System => outcome(admin::run_op(&Op::SetSystemEnv { name: name.to_owned(), value: value.cloned() })),
    }
}

/// Set (Some) or delete (None) a variable: backup of the whole scope, write (UAC prompt for the
/// system scope), journal, broadcast.
pub fn set_env(scope: Scope, name: &str, value: Option<Value>) -> Result<(), String> {
    let prev = envvars::get(scope, name);
    if prev == value {
        return Ok(());
    }
    snapshot_env(scope);
    write_env(scope, name, value.as_ref())?;
    let what = match (&prev, &value) {
        (None, _) => format!("Added {} variable {name}", scope.label().to_lowercase()),
        (_, None) => format!("Removed {} variable {name}", scope.label().to_lowercase()),
        _ => format!("Changed {} variable {name}", scope.label().to_lowercase()),
    };
    record(what, Undo::Env { scope, name: name.to_owned(), prev });
    envvars::broadcast();
    Ok(())
}

/// Undo the most recent change. Ok(description) of what was undone.
pub fn undo_last(flush_dns: bool) -> Result<String, String> {
    let mut j = journal();
    let Some(c) = j.last().cloned() else { return Err("Nothing to undo".into()) };
    match &c.undo {
        Undo::Hosts { backup } => {
            let text = std::fs::read(backup).map(|b| hosts::decode(&b)).map_err(|_| "The backup copy is missing".to_owned())?;
            outcome(admin::run_op(&Op::WriteHosts { content: text }))?;
            if flush_dns {
                kinora_net::dns::flush();
            }
        }
        Undo::Env { scope, name, prev } => {
            write_env(*scope, name, prev.as_ref())?;
            envvars::broadcast();
        }
    }
    j.pop();
    save_journal(&j);
    Ok(c.what)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_json_round_trip() {
        let j = vec![
            Change { time: 1, what: "Hosts file saved".into(), undo: Undo::Hosts { backup: "C:\\b\\hosts-1.txt".into() } },
            Change { time: 2, what: "Added user variable X".into(), undo: Undo::Env { scope: Scope::User, name: "X".into(), prev: None } },
        ];
        let s = serde_json::to_string(&j).unwrap();
        assert_eq!(serde_json::from_str::<Vec<Change>>(&s).unwrap(), j);
    }
}
