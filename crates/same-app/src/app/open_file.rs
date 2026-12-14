//! The file opened in the right panel's Files tab, read off the UI thread.
//!
//! Opening a file (a click in the tree) and picking up an agent's edits to it (after a
//! turn) used to run `std::fs::metadata` / `read_to_string` — up to 2 MB — on the UI
//! thread, the latter inside `render()`. Both now read on `rt.spawn_blocking` and post a
//! [`FileLoad`] back through `UiAsyncMsg::OpenFileLoaded`, tagged with a
//! [`RefreshGeneration`] so only the latest request of its kind is applied.
//!
//! The result is applied from `render()` ([`SameAppView::apply_pending_file_loads`])
//! because `InputState::set_value` needs the `Window`; the path, the saved text, the
//! dirty flag and the editor contents change together there, so saving can never write
//! one file's buffer to another file's path.

use super::refresh::RefreshGeneration;
use super::*;

/// Why a file was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FileLoadKind {
    /// The user picked the file (it becomes the open file).
    Open,
    /// The open file may have changed on disk (e.g. edited by an agent).
    Reload,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum FileLoadResult {
    /// Larger than [`MAX_OPEN_FILE_BYTES`].
    TooBig,
    /// Missing, unreadable, or not UTF-8 text.
    Unreadable,
    Loaded(String),
}

pub(super) struct FileLoad {
    pub kind: FileLoadKind,
    pub generation: u64,
    pub path: PathBuf,
    pub result: FileLoadResult,
}

/// In-flight and landed reads of the open file.
#[derive(Default)]
pub(super) struct OpenFileLoads {
    /// Bumped by every open and close.
    open_generation: RefreshGeneration,
    /// Bumped by every reload, save and close. A reload landing after another file
    /// was opened is dropped by its path instead.
    reload_generation: RefreshGeneration,
    /// Current results waiting for `render()` (an open and a reload may both land
    /// before the next frame), in arrival order.
    pending: Vec<FileLoad>,
}

/// Reads `path` as text, refusing files over the size limit. Blocking.
pub(super) fn read_text_file(path: &Path) -> FileLoadResult {
    let too_big = std::fs::metadata(path)
        .map(|m| m.len() > MAX_OPEN_FILE_BYTES)
        .unwrap_or(false);
    if too_big {
        return FileLoadResult::TooBig;
    }
    match std::fs::read_to_string(path) {
        Ok(content) => FileLoadResult::Loaded(content),
        Err(_) => FileLoadResult::Unreadable,
    }
}

impl SameAppView {
    /// Opens `path` in the Files tab once it has been read in the background.
    pub(super) fn open_file(&mut self, path: PathBuf) {
        let generation = self.open_file_loads.open_generation.bump();
        // A landed open not yet shown is superseded. A reload of the file still open
        // stays valid (the open may fail); it is dropped once another file is open.
        self.open_file_loads
            .pending
            .retain(|load| load.kind != FileLoadKind::Open);
        self.spawn_file_load(FileLoadKind::Open, generation, path);
    }

    /// Re-reads the open file in the background to pick up changes made on disk
    /// (e.g. by an agent). Unsaved edits are never overwritten; the user is told instead.
    pub(super) fn reload_open_file_from_disk(&mut self) {
        let Some(path) = self.opened_file_path.clone() else {
            return;
        };
        let generation = self.open_file_loads.reload_generation.bump();
        self.spawn_file_load(FileLoadKind::Reload, generation, path);
    }

    /// Closes the open file and drops every read still in flight or waiting for a frame,
    /// so a late result cannot reopen it.
    pub(super) fn clear_open_file(&mut self) {
        self.opened_file_path = None;
        self.opened_file_saved.clear();
        self.file_dirty = false;
        self.cancel_open_file_loads();
    }

    /// Turns every in-flight or landed read stale (without closing the file).
    pub(super) fn cancel_open_file_loads(&mut self) {
        self.open_file_loads.open_generation.bump();
        self.open_file_loads.reload_generation.bump();
        self.open_file_loads.pending.clear();
    }

    /// The open file was just written: a reload read before the write would revert it.
    pub(super) fn invalidate_open_file_reloads(&mut self) {
        self.open_file_loads.reload_generation.bump();
        self.open_file_loads
            .pending
            .retain(|load| load.kind != FileLoadKind::Reload);
    }

    fn spawn_file_load(&mut self, kind: FileLoadKind, generation: u64, path: PathBuf) {
        let tx = self.ui_tx.clone();
        self.rt.spawn_blocking(move || {
            let result = read_text_file(&path);
            let _ = tx.send(UiAsyncMsg::OpenFileLoaded(FileLoad {
                kind,
                generation,
                path,
                result,
            }));
        });
    }

    /// Keeps a landed read for the next frame if it is still current. Returns whether
    /// a re-render is needed.
    pub(super) fn on_file_loaded(&mut self, load: FileLoad) -> bool {
        let current = match load.kind {
            FileLoadKind::Open => self.open_file_loads.open_generation,
            FileLoadKind::Reload => self.open_file_loads.reload_generation,
        };
        if !current.is_current(load.generation) {
            return false;
        }
        self.open_file_loads.pending.push(load);
        true
    }

    /// Applies landed reads (needs the `Window` for the editor, so runs from `render()`).
    pub(super) fn apply_pending_file_loads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open_file_loads.pending.is_empty() {
            return;
        }
        for load in std::mem::take(&mut self.open_file_loads.pending) {
            match load.kind {
                FileLoadKind::Open => self.apply_opened_file(load.path, load.result, window, cx),
                FileLoadKind::Reload => {
                    // An open applied earlier in this batch invalidates reloads read
                    // before it (they would revert the freshly opened contents).
                    if self
                        .open_file_loads
                        .reload_generation
                        .is_current(load.generation)
                    {
                        self.apply_reloaded_file(load.path, load.result, window, cx)
                    }
                }
            }
        }
    }

    fn apply_opened_file(
        &mut self,
        path: PathBuf,
        result: FileLoadResult,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.config.language;
        let content = match result {
            FileLoadResult::Loaded(content) => content,
            FileLoadResult::TooBig => {
                self.note(
                    NoteKind::Warning,
                    t(
                        lang,
                        "ファイルが大きすぎて開けません (2MB 超)",
                        "File too large to open (> 2 MB)",
                    ),
                );
                return;
            }
            FileLoadResult::Unreadable => {
                self.note(
                    NoteKind::Warning,
                    t(
                        lang,
                        "テキストファイルとして開けません",
                        "Cannot open as a text file",
                    ),
                );
                return;
            }
        };
        if self.file_dirty && self.opened_file_path.as_ref() != Some(&path) {
            self.note(
                NoteKind::Warning,
                t(
                    lang,
                    "未保存の変更を破棄しました",
                    "Discarded unsaved changes",
                ),
            );
        }
        self.opened_file_path = Some(path);
        // `opened_file_saved` first: `set_value` fires the Change subscription, which
        // marks the file dirty when the two differ.
        self.opened_file_saved = content.clone();
        self.file_dirty = false;
        self.file_editor_input.update(cx, |ta, cx| {
            ta.set_value(content, window, cx);
        });
        // The editor now shows a fresh read: any reload still in flight (or queued in
        // this batch) predates it and must not be applied on top.
        self.invalidate_open_file_reloads();
    }

    fn apply_reloaded_file(
        &mut self,
        path: PathBuf,
        result: FileLoadResult,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Another file was opened (or this one closed) meanwhile.
        if self.opened_file_path.as_ref() != Some(&path) {
            return;
        }
        // Gone, unreadable or grown past the limit: keep what the editor shows.
        let FileLoadResult::Loaded(disk) = result else {
            return;
        };
        if disk == self.opened_file_saved {
            return;
        }
        if self.file_dirty {
            self.note(
                NoteKind::Warning,
                t(
                    self.config.language,
                    "開いているファイルがディスク上で変更されました。保存すると上書きします",
                    "The open file changed on disk. Saving will overwrite it",
                ),
            );
            // Remember the disk version so the warning is shown once.
            self.opened_file_saved = disk;
            return;
        }
        self.opened_file_saved = disk.clone();
        self.file_editor_input
            .update(cx, |ta, cx| ta.set_value(disk, window, cx));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("same-open-file-{name}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn reads_text_and_refuses_large_or_binary_files() {
        let dir = temp_dir("read");
        let text = dir.join("a.txt");
        std::fs::write(&text, "hello").unwrap();
        assert_eq!(
            read_text_file(&text),
            FileLoadResult::Loaded("hello".into())
        );

        let big = dir.join("big.txt");
        std::fs::write(&big, vec![b'a'; MAX_OPEN_FILE_BYTES as usize + 1]).unwrap();
        assert_eq!(read_text_file(&big), FileLoadResult::TooBig);

        let binary = dir.join("bin");
        std::fs::write(&binary, [0xff, 0xfe, 0x00, 0xc3]).unwrap();
        assert_eq!(read_text_file(&binary), FileLoadResult::Unreadable);

        assert_eq!(
            read_text_file(&dir.join("missing")),
            FileLoadResult::Unreadable
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
