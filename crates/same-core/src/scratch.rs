//! Working directories of the built-in "No project" (scratch) project.
//!
//! The scratch project's `workdir` is only a root: each standalone session
//! works in `<root>/sessions/<session_id>` and each Quest (Party Leader and
//! Party Members alike) in `<root>/quests/<quest_id>`, so unrelated chats
//! never see each other's files, and deleting one removes its folder.

use std::io;
use std::path::{Component, Path, PathBuf};

/// Subfolder of the scratch root holding one folder per standalone session.
pub const SCRATCH_SESSIONS_DIR: &str = "sessions";
/// Subfolder of the scratch root holding one folder per Quest.
pub const SCRATCH_QUESTS_DIR: &str = "quests";

/// `<root>/sessions/<session_id>`.
pub fn scratch_session_dir(root: &Path, session_id: &str) -> PathBuf {
    root.join(SCRATCH_SESSIONS_DIR).join(session_id)
}

/// `<root>/quests/<quest_id>`.
pub fn scratch_quest_dir(root: &Path, quest_id: &str) -> PathBuf {
    root.join(SCRATCH_QUESTS_DIR).join(quest_id)
}

/// The folder a scratch session works in: its Quest's folder when it belongs
/// to one, else its own.
pub fn scratch_workdir(root: &Path, session_id: &str, quest_id: Option<&str>) -> PathBuf {
    match quest_id {
        Some(qid) => scratch_quest_dir(root, qid),
        None => scratch_session_dir(root, session_id),
    }
}

/// The folder a scratch session keeps when its working environment changes:
/// the folder already recorded for it (inside the scratch root, not the root
/// itself), else its own or its Quest's. A Quest member whose Quest was
/// deleted (so `quest_id` is gone) thus stays in the Quest's folder.
pub fn scratch_session_base(
    root: &Path,
    recorded: Option<&str>,
    session_id: &str,
    quest_id: Option<&str>,
) -> PathBuf {
    match recorded.map(Path::new) {
        Some(p) if p.starts_with(root) && p != root => p.to_path_buf(),
        _ => scratch_workdir(root, session_id, quest_id),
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
/// [`SCRATCH_QUESTS_DIR`]). Refuses anything that is not a real folder
/// directly under `<root>/<kind>`: odd ids (`..`, `a/b`, empty) and symlinks
/// are never followed. Returns whether a folder was removed.
pub fn remove_scratch_dir(root: &Path, kind: &str, id: &str) -> io::Result<bool> {
    if (kind != SCRATCH_SESSIONS_DIR && kind != SCRATCH_QUESTS_DIR) || !is_single_component(id) {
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

/// Subfolder of the scratch root holding the staging copies of sessions
/// being promoted to a Quest.
pub const SCRATCH_PROMOTING_DIR: &str = ".promoting";

/// How long a staging copy may exist before it counts as abandoned.
const PROMOTION_MAX_AGE_SECS: u64 = 24 * 60 * 60;

/// A fresh staging folder for one promotion attempt started at `now_secs`
/// (UNIX time): `<root>/.promoting/<now_secs>-<uuid>`. Every attempt gets
/// its own, so cleaning up one never touches another.
pub fn promotion_staging_dir(root: &Path, now_secs: u64) -> PathBuf {
    root.join(SCRATCH_PROMOTING_DIR)
        .join(format!("{now_secs}-{}", uuid::Uuid::new_v4()))
}

/// Staging folders older than a day at `now_secs`, left by a promotion
/// that SAME quit during. Live copies (from this or another SAME process)
/// are far younger and are left alone.
pub fn abandoned_promotion_dirs(root: &Path, now_secs: u64) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root.join(SCRATCH_PROMOTING_DIR)) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter(|e| {
            let started = e
                .file_name()
                .to_str()
                .and_then(|n| n.split_once('-'))
                .filter(|(_, id)| uuid::Uuid::parse_str(id).is_ok())
                .and_then(|(ts, _)| ts.parse::<u64>().ok());
            // Unparsable names are no staging copy of ours: leave them.
            started.is_some_and(|ts| now_secs.saturating_sub(ts) > PROMOTION_MAX_AGE_SECS)
        })
        .map(|e| e.path())
        .collect()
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
    fn sessions_and_quests_get_their_own_folders() {
        let root = Path::new("/data/scratch");
        assert_eq!(
            scratch_workdir(root, "s1", None),
            PathBuf::from("/data/scratch/sessions/s1")
        );
        // Leader and members of one Quest share its folder.
        assert_eq!(
            scratch_workdir(root, "leader", Some("q1")),
            scratch_workdir(root, "member", Some("q1"))
        );
        assert_eq!(
            scratch_workdir(root, "leader", Some("q1")),
            PathBuf::from("/data/scratch/quests/q1")
        );
        assert_ne!(
            scratch_workdir(root, "s1", None),
            scratch_workdir(root, "s2", None)
        );
    }

    #[test]
    fn recorded_scratch_folder_wins_over_derivation() {
        let root = Path::new("/data/scratch");
        // Detached from its deleted Quest: keeps the Quest's folder.
        assert_eq!(
            scratch_session_base(root, Some("/data/scratch/quests/q1"), "m1", None),
            PathBuf::from("/data/scratch/quests/q1")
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
            PathBuf::from("/data/scratch/quests/q2")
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
        std::fs::create_dir_all(root.join(SCRATCH_QUESTS_DIR)).unwrap();
        std::os::unix::fs::symlink(&outside, scratch_quest_dir(&root, "q1")).unwrap();
        assert!(!remove_scratch_dir(&root, SCRATCH_QUESTS_DIR, "q1").unwrap());
        assert!(outside.join("precious").exists());
        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&outside).unwrap();
    }

    #[test]
    fn only_day_old_staging_copies_are_abandoned() {
        let root = temp_root();
        let now = 1_000_000;
        let old = promotion_staging_dir(&root, now - PROMOTION_MAX_AGE_SECS - 1);
        let live = promotion_staging_dir(&root, now - 60);
        let other = root.join(SCRATCH_PROMOTING_DIR).join("notes");
        let lookalike = root.join(SCRATCH_PROMOTING_DIR).join("1-not-a-uuid");
        for d in [&old, &live, &other, &lookalike] {
            std::fs::create_dir_all(d).unwrap();
        }
        assert_ne!(live, promotion_staging_dir(&root, now - 60));
        assert_eq!(abandoned_promotion_dirs(&root, now), vec![old]);
        std::fs::remove_dir_all(&root).unwrap();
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
            rebase_scratch_path("/old/scratch/quests/q1", "/old/scratch", "/new/scratch")
                .map(PathBuf::from),
            Some(Path::new("/new/scratch").join("quests").join("q1"))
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
            Path::new("/r/quests/q1/sub"),
            Path::new("/r/quests/q1")
        ));
        assert!(!path_is_within(
            Path::new("/r/quests/q10"),
            Path::new("/r/quests/q1")
        ));
    }
}
