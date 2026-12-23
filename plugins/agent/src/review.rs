//! Review of editor writes and file changes reported by ACP tools.

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, PoisonError};

use winc_plugin::Cancel;

use crate::actions::name_of;
use crate::diffstat::line_stats;
use crate::page;
use crate::state::{Confirm, Ctx, Dirty, Item, State, Workspace, workspace_path};
use crate::text::*;
use crate::winc::{self, Failure};

// Serialise clicks so a slow comparison cannot replace a later restore.
static REVIEW: Mutex<()> = Mutex::new(());

/// An edit that an agent reported for a file. A text can be the whole file or only the part
/// that changed. `old` is `None` when the edit created the file.
#[derive(Clone)]
struct Edit {
    old: Option<Arc<str>>,
    new: Arc<str>,
}

#[derive(Clone)]
struct Report {
    /// The old text of the first edit.
    original: Option<Arc<str>>,
    /// The new text of the latest edit.
    last: Arc<str>,
    /// The reported edits in the order they were made.
    edits: Vec<Edit>,
}

/// `text` with the only occurrence of `from` replaced by `to`.
fn replace_once(text: &str, from: &str, to: &str) -> Option<String> {
    let at = text.find(from)?;
    let step = text[at..].chars().next().map_or(1, char::len_utf8);
    if text
        .get(at + step..)
        .is_some_and(|rest| rest.contains(from))
    {
        return None;
    }
    Some(format!("{}{to}{}", &text[..at], &text[at + from.len()..]))
}

impl Report {
    /// The text from before the edits, given the text after them. The outer `None` means the
    /// edits do not fit the text, the inner `None` that the file did not exist.
    fn undo(&self, current: &str) -> Option<Option<String>> {
        let mut text = Some(current.to_owned());
        for edit in self.edits.iter().rev() {
            let now = text?;
            text = match &edit.old {
                Some(old) => Some(replace_once(&now, &edit.new, old)?),
                None if now == *edit.new => None,
                None => return None,
            };
        }
        Some(text)
    }

    /// The lines added and removed by all edits together.
    fn counts(&self) -> (usize, usize) {
        self.edits.iter().fold((0, 0), |(added, removed), edit| {
            let (more, less) = line_stats(edit.old.as_deref().unwrap_or_default(), &edit.new);
            (added + more, removed + less)
        })
    }

    /// The old and the new texts of the edits, each joined by line breaks.
    fn reported(&self) -> (String, String) {
        let olds: Vec<&str> = self.edits.iter().filter_map(|e| e.old.as_deref()).collect();
        let news: Vec<&str> = self.edits.iter().map(|e| &*e.new).collect();
        (olds.join("\n"), news.join("\n"))
    }

    /// Whether the latest edit already contains `old` to `new`, as when an agent writes a file
    /// through the editor and also reports the same edit on its tool call.
    fn covers(&self, old: Option<&str>, new: &str) -> bool {
        let Some(last) = self.edits.last() else {
            return false;
        };
        match (&last.old, old) {
            (None, None) => *last.new == *new,
            (Some(before), Some(old)) => {
                replace_once(&last.new, new, old).is_some_and(|text| text == **before)
            }
            _ => false,
        }
    }
}

#[derive(Clone)]
pub struct Change {
    pub id: u64,
    path: String,
    pub shown: String,
    // Winc owns the baseline when a write is also reported on a tool call.
    winc_created: Option<bool>,
    /// The lines added and removed since the baseline of Winc, as last read.
    winc_counts: Option<(usize, usize)>,
    report: Option<Report>,
}

impl Change {
    /// The lines added and removed in the file, when known.
    pub fn counts(&self) -> Option<(usize, usize)> {
        match (&self.report, self.winc_created) {
            (Some(report), None) => Some(report.counts()),
            _ => self.winc_counts,
        }
    }

    pub fn created(&self) -> bool {
        self.winc_created
            .unwrap_or_else(|| self.report.as_ref().is_some_and(|r| r.original.is_none()))
    }
}

impl State {
    fn change_for(&mut self, path: &str) -> &mut Change {
        if let Some(at) = self
            .changes
            .iter()
            .position(|c| Path::new(&c.path) == Path::new(path))
        {
            return &mut self.changes[at];
        }
        self.next_id += 1;
        let shown = self
            .workspace
            .as_ref()
            .and_then(|root| Path::new(path).strip_prefix(&root.path).ok())
            .and_then(Path::to_str)
            .unwrap_or(path);
        self.changes.push(Change {
            id: self.next_id,
            path: path.to_owned(),
            shown: shown.to_owned(),
            winc_created: None,
            winc_counts: None,
            report: None,
        });
        self.changes.last_mut().unwrap()
    }

    /// Adds an edit that the agent reported for a file. Its texts may be only the changed part.
    pub fn record_diff(&mut self, path: &str, old: Option<&str>, new: &str) -> bool {
        let Some(workspace) = self.workspace.clone() else {
            return false;
        };
        let root = workspace.path.as_str();
        let file = if workspace.host.is_some() {
            if !workspace.contains(path) || path.trim_end_matches('/') == root.trim_end_matches('/')
            {
                return false;
            }
            path.to_owned()
        } else {
            if !Path::new(path).starts_with(root) || (old.is_none() && Path::new(path).is_symlink())
            {
                return false;
            }
            let Some(file) = workspace_path(root, path) else {
                return false;
            };
            if file == Path::new(root) || file.is_dir() {
                return false;
            }
            let Some(path) = file.to_str() else {
                return false;
            };
            path.to_owned()
        };
        let change = self.change_for(&file);
        match &mut change.report {
            Some(report) if report.covers(old, new) => {}
            Some(report) => {
                let edit = Edit {
                    old: old.map(Arc::from),
                    new: new.into(),
                };
                report.last = Arc::clone(&edit.new);
                report.edits.push(edit);
            }
            None => {
                let edit = Edit {
                    old: old.map(Arc::from),
                    new: new.into(),
                };
                change.report = Some(Report {
                    original: edit.old.clone(),
                    last: Arc::clone(&edit.new),
                    edits: vec![edit],
                });
            }
        }
        true
    }

    /// The text that the latest reported edit of `path` left in the file.
    fn last_reported(&self, path: &str) -> Option<Arc<str>> {
        let change = self
            .changes
            .iter()
            .find(|c| Path::new(&c.path) == Path::new(path))?;
        Some(Arc::clone(&change.report.as_ref()?.last))
    }

    fn set_changes(&mut self, list: Vec<winc::Change>) {
        for change in &mut self.changes {
            change.winc_created = None;
        }
        for change in list {
            if self.workspace.as_ref().is_some_and(|root| {
                root.host.is_none() && Path::new(&change.path).starts_with(&root.path)
            }) {
                self.change_for(&change.path).winc_created = Some(change.created);
            }
        }
        self.changes
            .retain(|c| c.winc_created.is_some() || c.report.is_some());
    }
}

/// A key for a text that does not depend on its line ending style.
fn text_key(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.replace("\r\n", "\n").hash(&mut hasher);
    hasher.finish()
}

/// Remembers the text that the agent last wrote to `path`, to tell later edits of the user apart.
pub fn note_written(ctx: &Ctx, workspace: &Workspace, path: &str, content: &str) {
    let key = if workspace.host.is_some() {
        Some(path.to_owned())
    } else {
        workspace_path(&workspace.path, path).and_then(|file| file.to_str().map(str::to_owned))
    };
    if let Some(key) = key {
        ctx.lock().last_written.insert(key, text_key(content));
    }
}

/// Whether the buffer and the file on disk still hold the text last written by the agent. A file
/// without a known written text counts as unchanged.
fn still_written(known: Option<u64>, buffer: Option<&str>, disk: Option<&str>) -> bool {
    known.is_none_or(|key| {
        [buffer, disk]
            .iter()
            .all(|text| text.is_some_and(|text| text_key(text) == key))
    })
}

/// Records a write to a file on an SSH host. Winc lists the changes of local files only, so
/// the plugin keeps the whole texts of the writes as edits. The first one starts from the
/// baseline that Winc kept and the next ones from the text of the write before.
pub fn record_remote_write(ctx: &Ctx, workspace: &Workspace, path: &str, content: &str) {
    let known = ctx.lock().last_reported(path);
    let previous = match known {
        Some(text) => Some(text.to_string()),
        None => match winc::baseline(&ctx.host, &Cancel::default(), workspace, path) {
            Ok(baseline) => baseline,
            Err(_) => return,
        },
    };
    if ctx.lock().record_diff(path, previous.as_deref(), content) {
        page::touch(ctx, &[Dirty::Review]);
    }
}

/// A late reply must not undo a newer refresh or a review decision.
pub fn refresh(ctx: &Ctx) {
    let seq = {
        let mut state = ctx.lock();
        if state
            .workspace
            .as_ref()
            .is_some_and(|root| root.host.is_some())
        {
            return;
        }
        state.review_seq += 1;
        state.review_seq
    };
    let Ok(list) = winc::list_changes(&ctx.host, &Cancel::default()) else {
        return;
    };
    let single = {
        let mut state = ctx.lock();
        if state.review_seq != seq {
            return;
        }
        state.set_changes(list);
        state
            .changes
            .first()
            .filter(|change| state.changes.len() == 1 && change.winc_created.is_some())
            .cloned()
    };
    page::touch(ctx, &[Dirty::Review]);
    // The row of a single file shows its counts, which Winc does not report.
    if let Some(single) = single
        && let Some(counts) = winc_counts(ctx, &single.path)
    {
        let mut state = ctx.lock();
        if state.review_seq == seq
            && let Some(change) = state.changes.iter_mut().find(|c| c.id == single.id)
        {
            change.winc_counts = Some(counts);
            drop(state);
            page::touch(ctx, &[Dirty::Review]);
        }
    }
}

/// The lines added and removed in a file since the baseline of Winc.
fn winc_counts(ctx: &Ctx, path: &str) -> Option<(usize, usize)> {
    let cancel = Cancel::default();
    let place = workspace(ctx);
    let now = winc::read_file(&ctx.host, &cancel, &place, (path, true)).ok()??;
    let before = winc::baseline(&ctx.host, &cancel, &place, path).ok()?;
    Some(line_stats(&before.unwrap_or_default(), &now))
}

fn report(ctx: &Ctx, error: Failure) {
    let text = ctx.format(ERROR_REQUEST, &[("message", &error.message)]);
    ctx.lock().items.push(Item::Notice {
        text,
        tone: "error",
    });
    page::touch(ctx, &[Dirty::Chat]);
}

fn workspace(ctx: &Ctx) -> Workspace {
    ctx.lock().workspace.clone().unwrap_or(Workspace::local(""))
}

fn current_text(ctx: &Ctx, path: &str) -> Result<String, Failure> {
    let place = workspace(ctx);
    winc::read_file(&ctx.host, &Cancel::default(), &place, (path, true))?.ok_or_else(|| Failure {
        message: ctx.format(ERROR_NOT_TEXT, &[("path", path)]),
    })
}

fn show(
    ctx: &Ctx,
    (key, path): (&Path, &str),
    title: &str,
    (left, right): (&str, &str),
    refresh: bool,
) -> Result<(), Failure> {
    let (id, opening) = {
        let mut state = ctx.lock();
        match state.open_diffs.get(key) {
            Some(id) => (id.clone(), false),
            None if refresh => return Ok(()),
            None => {
                state.next_id += 1;
                let id = format!("agent-review:{}", state.next_id);
                state.open_diffs.insert(key.into(), id.clone());
                (id, true)
            }
        }
    };
    let result = winc::show_diff(
        &ctx.host,
        &Cancel::default(),
        (&id, title),
        &name_of(path),
        (left, right),
    );
    if result.is_err() && opening {
        ctx.lock().open_diffs.remove(key);
    }
    result
}

/// The text of a tracked file from before the agent changed it, `None` when the file did not
/// exist, and the text of the file now.
fn reconstruct(
    ctx: &Ctx,
    change: &Change,
    report: &Report,
    place: &Workspace,
) -> Result<(Option<String>, String), Failure> {
    let now = winc::read_file(&ctx.host, &Cancel::default(), place, (&change.path, true))?;
    now.and_then(|now| Some((report.undo(&now)?, now)))
        .ok_or_else(|| Failure {
            message: ctx.format(ERROR_FILE_CHANGED, &[("path", &change.shown)]),
        })
}

fn compare(ctx: &Ctx, change: &Change) -> Result<(), Failure> {
    let path = &change.path;
    let now = current_text(ctx, path)?;
    let (left, right) = match (&change.report, change.winc_created) {
        (Some(report), None) => match report.undo(&now) {
            Some(before) => (before.unwrap_or_default(), now),
            None => report.reported(),
        },
        _ => {
            let baseline = winc::baseline(&ctx.host, &Cancel::default(), &workspace(ctx), path)?;
            (baseline.unwrap_or_default(), now)
        }
    };
    show(
        ctx,
        (Path::new(path), path),
        &change.shown,
        (&left, &right),
        false,
    )
}

pub fn diff(ctx: &Ctx, id: u64) {
    let _guard = REVIEW.lock().unwrap_or_else(PoisonError::into_inner);
    let change = ctx.lock().changes.iter().find(|c| c.id == id).cloned();
    if let Some(change) = change
        && let Err(error) = compare(ctx, &change)
    {
        report(ctx, error);
        refresh(ctx);
    }
}

/// Tool previews show the texts supplied by the tool call in a tab of their own, also for a
/// file with a change.
pub fn tool_diff(ctx: &Ctx, path: &str, old: &str, new: &str) {
    let _guard = REVIEW.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(place) = ctx.lock().workspace.clone() else {
        return;
    };
    let root = place.path.clone();
    let file = if place.host.is_some() {
        if !place.contains(path) {
            return;
        }
        std::path::PathBuf::from(path)
    } else {
        let Some(file) = workspace_path(&root, path) else {
            return;
        };
        file
    };
    let Some(path) = file.to_str() else { return };
    let title = file
        .strip_prefix(root)
        .ok()
        .and_then(Path::to_str)
        .unwrap_or(path);
    let key = PathBuf::from(format!("preview:{path}"));
    if let Err(error) = show(ctx, (&key, path), title, (old, new), false) {
        report(ctx, error);
    }
}

/// Check both the open buffer and the disk in case either has been edited independently.
fn unchanged(root: &str, path: &str, buffer: Option<&str>, expected: &str) -> bool {
    let file = Path::new(path);
    buffer == Some(expected)
        && workspace_path(root, path).as_deref() == Some(file)
        && file.strip_prefix(root).is_ok_and(|relative| {
            !relative
                .components()
                .any(|part| part.as_os_str().eq_ignore_ascii_case(".git"))
        })
        && fs::symlink_metadata(file).is_ok_and(|meta| meta.is_file())
        && fs::read(file).is_ok_and(|bytes| bytes == expected.as_bytes())
}

/// Whether the file on an SSH host still holds `expected`, in the open buffer and on the host.
fn remote_unchanged(ctx: &Ctx, place: &Workspace, path: &str, expected: &str) -> bool {
    let cancel = Cancel::default();
    let read = |unsaved| winc::read_file(&ctx.host, &cancel, place, (path, unsaved));
    let in_git = path
        .split('/')
        .any(|part| part.eq_ignore_ascii_case(".git"));
    !in_git
        && read(true).ok().flatten().as_deref() == Some(expected)
        && read(false).ok().flatten().as_deref() == Some(expected)
}

fn trash(path: &str) -> std::io::Result<()> {
    let mut command = if cfg!(target_os = "macos") {
        let mut trash = Command::new("/usr/bin/trash");
        trash.arg(path);
        trash
    } else if cfg!(target_os = "linux") {
        let mut gio = Command::new("gio");
        gio.args(["trash", path]);
        gio
    } else if cfg!(windows) {
        // Pass the path as data, including any PowerShell metacharacters.
        let mut powershell = Command::new("powershell.exe");
        powershell.env("WINC_TRASH_PATH", path).args([
            "-NoProfile", "-NonInteractive", "-Command",
            "$ErrorActionPreference = 'Stop'; Add-Type -AssemblyName Microsoft.VisualBasic; \
             [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteFile($env:WINC_TRASH_PATH, 'OnlyErrorDialogs', 'SendToRecycleBin')",
        ]);
        powershell
    } else {
        return fs::remove_file(path);
    };
    match command.output() {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => Err(std::io::Error::other(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => fs::remove_file(path),
        Err(error) => Err(error),
    }
}

pub fn keep(ctx: &Ctx, id: Option<u64>) {
    settle(ctx, id, false);
}

pub fn reject(ctx: &Ctx, id: Option<u64>) {
    settle(ctx, id, true);
}

fn apply_remote(
    ctx: &Ctx,
    change: &Change,
    place: &Workspace,
    reject: bool,
) -> Result<(), Failure> {
    let path = &change.path;
    let Some(report) = change.report.as_ref().filter(|_| reject) else {
        return Ok(());
    };
    match reconstruct(ctx, change, report, place)? {
        (Some(old), _) => winc::write_file(&ctx.host, &Cancel::default(), place, path, &old),
        (None, now) => {
            if !remote_unchanged(ctx, place, path, &now) {
                return Err(Failure {
                    message: ctx.format(ERROR_FILE_CHANGED, &[("path", &change.shown)]),
                });
            }
            let host = place.host.clone().unwrap_or_default();
            crate::remote::delete(ctx, &host, path).map_err(|message| Failure { message })
        }
    }
}

fn apply(ctx: &Ctx, change: &Change, reject: bool) -> Result<(), Failure> {
    let cancel = Cancel::default();
    let place = workspace(ctx);
    if place.host.is_some() {
        return apply_remote(ctx, change, &place, reject);
    }
    let path = &change.path;
    let paths = Some(std::slice::from_ref(path));
    if !reject {
        if change.winc_created.is_some() {
            winc::keep_changes(&ctx.host, &cancel, paths)?;
        }
        return Ok(());
    }
    if change.winc_created.is_some() {
        let buffer = winc::read_file(&ctx.host, &cancel, &place, (path, true))?;
        let unmodified = match &change.report {
            Some(report) if change.created() => {
                unchanged(&place.path, path, buffer.as_deref(), &report.last)
            }
            _ => {
                let known = ctx.lock().last_written.get(path.as_str()).copied();
                let disk = known
                    .map(|_| winc::read_file(&ctx.host, &cancel, &place, (path, false)))
                    .transpose()?
                    .flatten();
                still_written(known, buffer.as_deref(), disk.as_deref())
            }
        };
        if !unmodified {
            return Err(Failure {
                message: ctx.format(ERROR_FILE_CHANGED, &[("path", &change.shown)]),
            });
        }
        return winc::reject_changes(&ctx.host, &cancel, paths);
    }
    let Some(report) = &change.report else {
        return winc::reject_changes(&ctx.host, &cancel, paths);
    };
    match reconstruct(ctx, change, report, &place)? {
        (Some(old), _) => {
            winc::write_file(&ctx.host, &cancel, &place, path, &old)?;
            winc::keep_changes(&ctx.host, &cancel, paths)
        }
        (None, now) => {
            if !unchanged(&place.path, path, Some(&now), &now) {
                return Err(Failure {
                    message: ctx.format(ERROR_FILE_CHANGED, &[("path", &change.shown)]),
                });
            }
            trash(path).map_err(|e| Failure {
                message: format!("{}: {e}", change.shown),
            })
        }
    }
}

fn settle(ctx: &Ctx, id: Option<u64>, reject: bool) {
    let _guard = REVIEW.lock().unwrap_or_else(PoisonError::into_inner);
    let changes: Vec<_> = ctx
        .lock()
        .changes
        .iter()
        .filter(|c| id.is_none_or(|id| c.id == id))
        .map(|c| c.id)
        .collect();
    for id in changes {
        let Some(change) = ctx.lock().changes.iter().find(|c| c.id == id).cloned() else {
            continue;
        };
        if let Err(error) = apply(ctx, &change, reject) {
            report(ctx, error);
            continue;
        }
        let open = {
            let mut state = ctx.lock();
            state.review_seq += 1;
            // An agent can report another edit while Winc is handling the request.
            state.changes.retain(|c| {
                c.id != change.id
                    || match (&change.report, &c.report) {
                        (Some(old), Some(new)) => !Arc::ptr_eq(&old.last, &new.last),
                        (None, Some(_)) => true,
                        _ => false,
                    }
            });
            state.last_written.remove(&change.path);
            state.open_diffs.contains_key(Path::new(&change.path))
        };
        if open {
            let text = if reject && change.created() {
                Ok(String::new())
            } else {
                current_text(ctx, &change.path)
            };
            let key = Path::new(&change.path);
            if let Err(error) = text
                .and_then(|now| show(ctx, (key, &change.path), &change.shown, (&now, &now), true))
            {
                report(ctx, error);
            }
        }
    }
    {
        let mut state = ctx.lock();
        if state.confirm == Some(Confirm::RejectAll) {
            state.confirm = None;
        }
    }
    page::touch(ctx, &[Dirty::Review]);
    refresh(ctx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_survive_refresh_and_share_one_row_with_editor_writes() {
        let root = env!("CARGO_MANIFEST_DIR");
        let edited = concat!(env!("CARGO_MANIFEST_DIR"), "/src/review.rs");
        let created = concat!(env!("CARGO_MANIFEST_DIR"), "/added.rs");
        let mut state = State::new();
        state.workspace = Some(Workspace::local(root));
        assert!(!state.record_diff("relative.rs", None, "x"));
        assert!(!state.record_diff(&format!("{root}-sibling/file.rs"), None, "x"));
        state.record_diff(edited, Some("original"), "first");
        state.record_diff(edited, Some("first"), "second");
        state.record_diff(created, None, "one");
        state.record_diff(created, Some("one"), "two");
        state.set_changes(vec![]);
        assert_eq!(state.changes.len(), 2);
        let edit = &state.changes[0];
        assert_eq!(
            edit.report.as_ref().unwrap().original.as_deref(),
            Some("original")
        );
        let id = edit.id;
        state.set_changes(vec![winc::Change {
            path: edited.into(),
            created: false,
        }]);
        assert_eq!(state.changes.len(), 2);
        assert_eq!(state.changes[0].id, id);
        assert!(state.changes[1].created());
        assert_eq!(&*state.changes[1].report.as_ref().unwrap().last, "two");
        state.reset_chat();
        assert_eq!(state.changes.len(), 2);
        assert_eq!(state.changes[0].id, id);
        assert!(state.changes[0].report.is_some());
    }

    #[test]
    fn removal_requires_both_buffer_and_disk_to_match_the_last_report() {
        let root = env!("CARGO_MANIFEST_DIR");
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
        let disk = fs::read_to_string(path).unwrap();
        assert!(unchanged(root, path, Some(&disk), &disk));
        assert!(!unchanged(root, path, Some("unsaved"), &disk));
        assert!(!unchanged(root, path, Some("previous"), "previous"));
        assert!(!unchanged(root, path, None, ""));
        assert!(!unchanged(&format!("{root}/src"), path, Some(&disk), &disk));
    }

    #[test]
    fn a_file_edited_after_the_agent_is_not_restored() {
        let key = Some(text_key("one\ntwo\n"));
        assert!(still_written(
            key,
            Some("one\ntwo\n"),
            Some("one\r\ntwo\r\n")
        ));
        assert!(!still_written(key, Some("one\ntwo!\n"), Some("one\ntwo\n")));
        assert!(!still_written(key, Some("one\ntwo\n"), Some("one\n")));
        assert!(still_written(None, Some("anything"), None));
    }

    fn report(edits: &[(Option<&str>, &str)]) -> Report {
        let edits: Vec<Edit> = edits
            .iter()
            .map(|(old, new)| Edit {
                old: old.map(Arc::from),
                new: Arc::from(*new),
            })
            .collect();
        Report {
            original: edits[0].old.clone(),
            last: Arc::clone(&edits.last().unwrap().new),
            edits,
        }
    }

    #[test]
    fn undoing_snippet_edits_gives_the_whole_original() {
        let one = report(&[(Some("third line"), "third line\nfourth line")]);
        let now = "line1\nline two\nthird line\nfourth line\n";
        assert_eq!(
            one.undo(now),
            Some(Some("line1\nline two\nthird line\n".to_owned()))
        );
        let created = report(&[(None, "a"), (Some("a"), "ab")]);
        assert_eq!(created.undo("ab"), Some(None));
    }

    #[test]
    fn edits_that_do_not_fit_the_text_leave_the_original_unknown() {
        let one = report(&[(Some("x"), "new")]);
        assert_eq!(one.undo("old text"), None);
        assert_eq!(one.undo("new and new"), None);
        assert_eq!(report(&[(None, "a")]).undo("changed"), None);
    }
}
