//! The user's TODO list: kept in `todos.json` next to the hub's state, sent to the browser with
//! the state, and each TODO remembers the Claude sessions started from it.

use crate::{paths, tmux};
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

/// Limits (characters). The text goes on Claude's command line, which has a maximum length.
const MAX_TEXT: usize = 500;
const MAX_NOTES: usize = 4000;

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Todo {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub notes: String,
    /// Where its Claude sessions start; empty = the default folder.
    #[serde(default)]
    pub cwd: String,
    pub created: u64,
    /// When it was marked done (ms), 0 while open.
    #[serde(default)]
    pub done: u64,
    /// When to remind the user of it (ms), 0 = no reminder.
    #[serde(default)]
    pub remind: u64,
    /// Claude sessions started from it, oldest first.
    #[serde(default)]
    pub sessions: Vec<Started>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Started {
    /// Hub session id.
    pub id: String,
    /// Claude's own session id once known: finds the session again after a resume.
    #[serde(default)]
    pub sid: String,
    pub name: String,
    pub cwd: String,
}

/// Fields to set on a TODO; the ones left out keep their value.
#[derive(Deserialize, Default)]
pub struct Change {
    pub text: Option<String>,
    pub notes: Option<String>,
    pub cwd: Option<String>,
    pub done: Option<bool>,
    /// ms, 0 removes the reminder.
    pub remind: Option<u64>,
}

/// A TODO as the browser gets it.
#[derive(Serialize)]
pub struct Shown {
    #[serde(flatten)]
    todo: Todo,
    /// Its reminder has passed and it is still open. Decided here rather than by a timer in the
    /// page: browsers slow those down in background windows.
    due: bool,
}

pub fn shown(list: Vec<Todo>, now: u64) -> Vec<Shown> {
    list.into_iter().map(|todo| Shown { due: todo.done == 0 && todo.remind > 0 && todo.remind <= now, todo }).collect()
}

#[derive(Clone)]
pub struct Todos {
    file: PathBuf,
    list: Arc<Mutex<Vec<Todo>>>,
}

impl Todos {
    /// Reads the list. A file that cannot be parsed is moved aside, so that the next change does
    /// not overwrite it and the hub still starts.
    pub fn load(file: PathBuf) -> anyhow::Result<Self> {
        let list = match std::fs::read(&file) {
            Ok(json) => match serde_json::from_slice(&json) {
                Ok(list) => list,
                Err(e) => {
                    let aside = file.with_extension(format!("broken-{}.json", tmux::now_ms()));
                    std::fs::rename(&file, &aside)?;
                    eprintln!("{}: {e}; moved to {}", file.display(), aside.display());
                    vec![]
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
            Err(e) => anyhow::bail!("{}: {e}", file.display()),
        };
        Ok(Self { file, list: Arc::new(Mutex::new(list)) })
    }

    pub fn get(&self, id: &str) -> anyhow::Result<Todo> {
        let list = self.list.lock().unwrap();
        list.iter().find(|t| t.id == id).cloned().ok_or_else(|| anyhow::anyhow!("no such TODO"))
    }

    pub fn add(&self, change: Change) -> anyhow::Result<Todo> {
        let mut todo = Todo {
            id: paths::random_hex(4),
            text: String::new(),
            notes: String::new(),
            cwd: String::new(),
            created: tmux::now_ms(),
            done: 0,
            remind: 0,
            sessions: vec![],
        };
        apply(&mut todo, change)?;
        anyhow::ensure!(!todo.text.is_empty(), "a TODO needs a text");
        self.edit(|list| {
            list.push(todo.clone());
            Ok(())
        })?;
        Ok(todo)
    }

    pub fn update(&self, id: &str, change: Change) -> anyhow::Result<()> {
        self.edit(|list| apply(find(list, id)?, change))
    }

    pub fn remove(&self, id: &str) -> anyhow::Result<()> {
        self.edit(|list| {
            list.retain(|t| t.id != id);
            Ok(())
        })
    }

    pub fn started(&self, id: &str, session: Started) -> anyhow::Result<()> {
        self.edit(|list| {
            find(list, id)?.sessions.push(session);
            Ok(())
        })
    }

    /// Follow the TODOs' sessions among the live ones (`(hub id, Claude session id)`), and return
    /// the list. Claude's id is known only after a while and changes on /clear; the hub id
    /// changes when an ended session is resumed.
    pub fn track(&self, live: &[(&str, &str)]) -> Vec<Todo> {
        let mut next = self.list.lock().unwrap().clone();
        let before = next.clone();
        for s in next.iter_mut().flat_map(|t| &mut t.sessions) {
            if let Some((_, sid)) = live.iter().find(|(id, _)| *id == s.id) {
                if !sid.is_empty() {
                    s.sid = sid.to_string();
                }
            } else if let Some((id, _)) = live.iter().find(|(_, sid)| !sid.is_empty() && *sid == s.sid) {
                s.id = id.to_string();
            }
        }
        if next != before {
            // Merge into the current list: it may have changed since it was copied.
            let saved = self.edit(|list| {
                for s in list.iter_mut().flat_map(|t| &mut t.sessions) {
                    let old = before.iter().flat_map(|t| &t.sessions).position(|b| b == s);
                    if let Some(new) = old.and_then(|i| next.iter().flat_map(|t| &t.sessions).nth(i)) {
                        *s = new.clone();
                    }
                }
                Ok(())
            });
            if let Err(e) = saved {
                eprintln!("saving TODOs: {e:#}");
            }
        }
        self.list.lock().unwrap().clone()
    }

    /// Change the list; it only takes effect once it is safely on disk.
    fn edit(&self, change: impl FnOnce(&mut Vec<Todo>) -> anyhow::Result<()>) -> anyhow::Result<()> {
        let mut list = self.list.lock().unwrap();
        let mut next = list.clone();
        change(&mut next)?;
        if let Some(dir) = self.file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.file.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&next)?)?;
        std::fs::rename(&tmp, &self.file)?;
        *list = next;
        Ok(())
    }
}

fn find<'a>(list: &'a mut [Todo], id: &str) -> anyhow::Result<&'a mut Todo> {
    list.iter_mut().find(|t| t.id == id).ok_or_else(|| anyhow::anyhow!("no such TODO"))
}

fn apply(todo: &mut Todo, change: Change) -> anyhow::Result<()> {
    if let Some(text) = change.text {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        anyhow::ensure!(!text.is_empty(), "a TODO needs a text");
        anyhow::ensure!(text.chars().count() <= MAX_TEXT, "the text is too long (max {MAX_TEXT} characters); put the rest in the notes");
        todo.text = text;
    }
    if let Some(notes) = change.notes {
        let notes = notes.trim();
        anyhow::ensure!(notes.chars().count() <= MAX_NOTES, "the notes are too long (max {MAX_NOTES} characters)");
        todo.notes = notes.to_string();
    }
    if let Some(cwd) = change.cwd {
        todo.cwd = cwd.trim().to_string();
    }
    if let Some(remind) = change.remind {
        todo.remind = remind;
    }
    match change.done {
        Some(true) if todo.done == 0 => todo.done = tmux::now_ms(),
        Some(false) => todo.done = 0,
        _ => {}
    }
    Ok(())
}

/// Session name: the start of the text.
pub fn session_name(todo: &Todo) -> String {
    if todo.text.chars().count() > 40 {
        format!("{}…", todo.text.chars().take(39).collect::<String>().trim_end())
    } else {
        todo.text.clone()
    }
}

fn full_text(todo: &Todo) -> String {
    if todo.notes.is_empty() { todo.text.clone() } else { format!("{}\n\n{}", todo.text, todo.notes) }
}

/// First message of a session that gets going on the TODO right away.
pub fn resolve_message(todo: &Todo) -> String {
    format!("Help me resolve this TODO: {}", full_text(todo))
}

/// System-prompt addition for a session to talk about the TODO.
pub fn session_prompt(todo: &Todo) -> String {
    format!(
        "\n\nThis session is about an item on the user's TODO list in claude-hub:\n<todo>\n{}\n</todo>\n\
When the user says \"the TODO\" or \"this\" without naming anything else, they mean this one. \
Do not start working on it until the user asks for something.",
        full_text(todo)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> PathBuf {
        std::env::temp_dir().join(format!("claude-hub-todos-{}", paths::random_hex(4))).join("todos.json")
    }

    fn text(t: &str) -> Change {
        Change { text: Some(t.into()), ..Default::default() }
    }

    #[test]
    fn changes_survive_a_reload() {
        let file = temp();
        let todos = Todos::load(file.clone()).unwrap();
        let a = todos.add(text("  Laga\n skärmen ")).unwrap();
        let b = todos.add(text("b")).unwrap();
        assert_eq!(a.text, "Laga skärmen");
        todos.update(&a.id, Change { done: Some(true), notes: Some("n".into()), ..Default::default() }).unwrap();
        todos.remove(&b.id).unwrap();

        let again = Todos::load(file.clone()).unwrap();
        let list = again.track(&[]);
        assert_eq!(list.len(), 1);
        assert!(list[0].done > 0);
        assert_eq!((list[0].text.as_str(), list[0].notes.as_str()), ("Laga skärmen", "n"));
        again.update(&a.id, Change { done: Some(false), ..Default::default() }).unwrap();
        assert_eq!(again.get(&a.id).unwrap().done, 0);
        std::fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }

    #[test]
    fn reminders() {
        let file = temp();
        let todos = Todos::load(file.clone()).unwrap();
        let id = todos.add(text("a")).unwrap().id;
        let set = |change| todos.update(&id, change).unwrap();
        let due = |now| serde_json::to_value(shown(todos.track(&[]), now)).unwrap()[0]["due"].as_bool().unwrap();
        assert!(!due(1000));
        set(Change { remind: Some(1000), ..Default::default() });
        assert_eq!((due(999), due(1000)), (false, true));
        // Other changes keep it; a done TODO is not due.
        set(text("b"));
        assert!(due(1000));
        set(Change { done: Some(true), ..Default::default() });
        assert!(!due(1000));
        set(Change { done: Some(false), remind: Some(0), ..Default::default() });
        assert!(!due(1000));
        std::fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }

    #[test]
    fn rejects_bad_input() {
        let file = temp();
        let todos = Todos::load(file.clone()).unwrap();
        assert!(todos.add(text("  ")).is_err());
        assert!(todos.add(Change::default()).is_err());
        assert!(todos.add(text(&"x".repeat(MAX_TEXT + 1))).is_err());
        assert!(todos.update("nope", text("x")).is_err());
        assert!(!file.exists());
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "{broken").unwrap();
        assert!(Todos::load(file.clone()).unwrap().track(&[]).is_empty());
        let kept = std::fs::read_dir(file.parent().unwrap()).unwrap().next().unwrap().unwrap().path();
        assert_eq!(std::fs::read_to_string(kept).unwrap(), "{broken");
        std::fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }

    #[test]
    fn follows_sessions() {
        let file = temp();
        let todos = Todos::load(file.clone()).unwrap();
        let t = todos.add(text("a")).unwrap();
        todos.started(&t.id, Started { id: "h1".into(), sid: String::new(), name: "a".into(), cwd: "~".into() }).unwrap();
        let ids = |l: Vec<Todo>| (l[0].sessions[0].id.clone(), l[0].sessions[0].sid.clone());
        assert_eq!(ids(todos.track(&[("h1", "")])), ("h1".into(), String::new()));
        assert_eq!(ids(todos.track(&[("h1", "s1")])), ("h1".into(), "s1".into()));
        // Ended, then resumed under a new hub id, then /clear.
        assert_eq!(ids(todos.track(&[("h9", "")])), ("h1".into(), "s1".into()));
        assert_eq!(ids(todos.track(&[("h2", "s1")])), ("h2".into(), "s1".into()));
        assert_eq!(ids(todos.track(&[("h2", "s2")])), ("h2".into(), "s2".into()));
        std::fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }
}
