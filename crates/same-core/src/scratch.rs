//! Working directories of the built-in "No project" (scratch) project.
//!
//! The scratch project's `workdir` is only a root: each standalone session
//! has its own working directory. Sessions in the same group share a
//! working directory.

use std::io;
use std::path::{Component, Path, PathBuf};

/// Subfolder of the scratch root holding one folder per standalone session.
pub const SCRATCH_SESSIONS_DIR: &str = "sessions";
/// Persisted subfolder holding one scratch directory per session group.
pub const SCRATCH_GROUPS_DIR: &str = "quests";

/// `<root>/sessions/<session_id>`.
pub fn scratch_session_dir(root: &Path, session_id: &str) -> PathBuf {
    root.join(SCRATCH_SESSIONS_DIR).join(session_id)
}

/// Returns the shared scratch directory for a session group.
pub fn scratch_group_dir(root: &Path, group_id: &str) -> PathBuf {
    root.join(SCRATCH_GROUPS_DIR).join(group_id)
}

/// Returns the session group directory when the session belongs to a group.
pub fn scratch_workdir(root: &Path, session_id: &str, group_id: Option<&str>) -> PathBuf {
    match group_id {
        Some(group_id) => scratch_group_dir(root, group_id),
        None => scratch_session_dir(root, session_id),
    }
}

/// The folder a scratch session keeps when its working environment changes:
/// a recorded directory below the scratch root, or a directory derived from
/// its current group or session ID.
/// This preserves the recorded directory after the session leaves its group.
pub fn scratch_session_base(
    root: &Path,
    recorded: Option<&str>,
    session_id: &str,
    group_id: Option<&str>,
) -> PathBuf {
    match recorded.map(Path::new) {
        Some(p) if p.starts_with(root) && p != root => p.to_path_buf(),
        _ => scratch_workdir(root, session_id, group_id),
    }
}

/// `id` is usable as one folder name: a single normal path component.
fn is_single_component(id: &str) -> bool {
    let mut comps = Path::new(id).components();
    matches!(
        (comps.next(), comps.next()),
        (Some(Component::Normal(c)), None) if c == std::ffi::OsStr::new(id)
    )
}

/// Removes `<root>/<kind>/<id>` (`kind` is [`SCRATCH_SESSIONS_DIR`] or
/// [`SCRATCH_GROUPS_DIR`]). Refuses anything that is not a real folder
/// directly under `<root>/<kind>`: odd ids (`..`, `a/b`, empty) and symlinks
/// are never followed. Returns whether a folder was removed.
pub fn remove_scratch_dir(root: &Path, kind: &str, id: &str) -> io::Result<bool> {
    if (kind != SCRATCH_SESSIONS_DIR && kind != SCRATCH_GROUPS_DIR) || !is_single_component(id) {
        return Ok(false);
    }
    let parent = root.join(kind);
    let dir = parent.join(id);
    if dir.parent() != Some(parent.as_path()) {
        return Ok(false);
    }
    match std::fs::symlink_metadata(&dir) {
        Ok(meta) if meta.file_type().is_dir() => {
            std::fs::remove_dir_all(&dir)?;
            Ok(true)
        }
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// `path` is `dir` itself or lies inside it (compared component-wise, so
/// `/a/bc` is not inside `/a/b`).
pub fn path_is_within(path: &Path, dir: &Path) -> bool {
    path.starts_with(dir)
}

/// Copies the contents of `src` into `dst` (created if missing). Symlinks
/// are skipped rather than followed, so nothing outside `src` is copied.
/// A missing `src` copies nothing.
pub fn copy_dir_contents(src: &Path, dst: &Path) -> io::Result<()> {
    if !src.is_dir() {
        return Ok(());
    }
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let to = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_contents(&entry.path(), &to)?;
        } else if ty.is_file() {
            std::fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

/// `dir` is missing or holds nothing.
pub fn dir_is_empty(dir: &Path) -> bool {
    std::fs::read_dir(dir).map_or(true, |mut it| it.next().is_none())
}

/// Moves a recorded path from the old scratch root to the new one, keeping
/// its place under the root. `None` when `path` is not under `old_root`.
pub fn rebase_scratch_path(path: &str, old_root: &str, new_root: &str) -> Option<String> {
    let rel = Path::new(path).strip_prefix(Path::new(old_root)).ok()?;
    let rebased = if rel.as_os_str().is_empty() {
        PathBuf::from(new_root)
    } else {
        Path::new(new_root).join(rel)
    };
    Some(crate::paths::simplify_path(&rebased.to_string_lossy()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn temp_root() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("same-scratch-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sessions_and_groups_get_their_own_folders() {
        let root = Path::new("/data/scratch");
        assert_eq!(
            scratch_workdir(root, "s1", None),
            PathBuf::from("/data/scratch/sessions/s1")
        );
        // Sessions in one group share its folder.
        assert_eq!(
            scratch_workdir(root, "leader", Some("q1")),
            scratch_workdir(root, "member", Some("q1"))
        );
        assert_eq!(
            scratch_workdir(root, "leader", Some("q1")),
            root.join(SCRATCH_GROUPS_DIR).join("q1")
        );
        assert_ne!(
            scratch_workdir(root, "s1", None),
            scratch_workdir(root, "s2", None)
        );
    }

    #[test]
    fn recorded_scratch_folder_wins_over_derivation() {
        let root = Path::new("/data/scratch");
        let recorded_group = root.join(SCRATCH_GROUPS_DIR).join("q1");
        // A detached session keeps the recorded group directory.
        assert_eq!(
            scratch_session_base(root, recorded_group.to_str(), "m1", None),
            recorded_group
        );
        // Nothing usable recorded: derived.
        for recorded in [None, Some("/data/scratch"), Some("/elsewhere/x")] {
            assert_eq!(
                scratch_session_base(root, recorded, "s1", None),
                PathBuf::from("/data/scratch/sessions/s1")
            );
        }
        assert_eq!(
            scratch_session_base(root, None, "m1", Some("q2")),
            root.join(SCRATCH_GROUPS_DIR).join("q2")
        );
    }

    #[test]
    fn remove_only_touches_direct_children() {
        let root = temp_root();
        let session = scratch_session_dir(&root, "s1");
        std::fs::create_dir_all(&session).unwrap();
        std::fs::write(session.join("CLAUDE.md"), "x").unwrap();
        let keep = root.join("keep.txt");
        std::fs::write(&keep, "keep").unwrap();

        for bad in ["", ".", "..", "../keep.txt", "a/b", "/etc"] {
            assert!(!remove_scratch_dir(&root, SCRATCH_SESSIONS_DIR, bad).unwrap());
        }
        assert!(!remove_scratch_dir(&root, "other", "s1").unwrap());
        assert!(keep.exists());
        assert!(session.exists());

        assert!(remove_scratch_dir(&root, SCRATCH_SESSIONS_DIR, "s1").unwrap());
        assert!(!session.exists());
        // Already gone: nothing to do.
        assert!(!remove_scratch_dir(&root, SCRATCH_SESSIONS_DIR, "s1").unwrap());
        assert!(keep.exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn remove_does_not_follow_symlinks() {
        let root = temp_root();
        let outside = temp_root();
        std::fs::write(outside.join("precious"), "x").unwrap();
        std::fs::create_dir_all(root.join(SCRATCH_GROUPS_DIR)).unwrap();
        std::os::unix::fs::symlink(&outside, scratch_group_dir(&root, "q1")).unwrap();
        assert!(!remove_scratch_dir(&root, SCRATCH_GROUPS_DIR, "q1").unwrap());
        assert!(outside.join("precious").exists());
        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&outside).unwrap();
    }

    #[test]
    fn copy_dir_contents_copies_nested_files() {
        let root = temp_root();
        let src = root.join("src");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), "a").unwrap();
        std::fs::write(src.join("sub/b.txt"), "b").unwrap();
        let dst = root.join("dst");
        assert!(dir_is_empty(&dst));
        copy_dir_contents(&src, &dst).unwrap();
        assert_eq!(std::fs::read_to_string(dst.join("a.txt")).unwrap(), "a");
        assert_eq!(std::fs::read_to_string(dst.join("sub/b.txt")).unwrap(), "b");
        assert!(!dir_is_empty(&dst));
        // A missing source copies nothing and is not an error.
        copy_dir_contents(&root.join("missing"), &root.join("dst2")).unwrap();
        assert!(!root.join("dst2").exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn rebase_keeps_the_place_under_the_root() {
        assert_eq!(
            rebase_scratch_path("/old/scratch/group-data/q1", "/old/scratch", "/new/scratch")
                .map(PathBuf::from),
            Some(Path::new("/new/scratch").join("group-data").join("q1"))
        );
        assert_eq!(
            rebase_scratch_path("/old/scratch", "/old/scratch", "/new/scratch").as_deref(),
            Some("/new/scratch")
        );
        assert_eq!(
            rebase_scratch_path("/old/scratch2/x", "/old/scratch", "/new/scratch"),
            None
        );
        assert!(path_is_within(
            Path::new("/r/group-data/q1/sub"),
            Path::new("/r/group-data/q1")
        ));
        assert!(!path_is_within(
            Path::new("/r/group-data/q10"),
            Path::new("/r/group-data/q1")
        ));
    }
}
