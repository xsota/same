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

use same_core::scratch::scratch_group_dir;
use std::path::{Path, PathBuf};

/// Returns the shared scratch directory for a Quest's sessions.
pub fn scratch_quest_dir(root: &Path, quest_id: &str) -> PathBuf {
    scratch_group_dir(root, quest_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_persisted_quest_directory_layout() {
        let root = Path::new("/data/scratch");
        assert_eq!(
            scratch_quest_dir(root, "q1"),
            root.join("quests").join("q1")
        );
    }
    fn temp_root() -> PathBuf {
        let root = std::env::temp_dir().join(format!("same-promotion-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        root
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
}
