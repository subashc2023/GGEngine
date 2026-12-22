//! A run owns its logs until it finishes, even when another starts in the same target.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use gg_api::Failure;
use serde_json::Value;

use super::failed;

const KEEP: usize = 4;

pub(super) fn start(parent: &Path) -> Result<PathBuf, Failure> {
    let nonce = gg_api::nonce().map_err(|e| failed(e.to_string()))?;
    let dir = parent.join(format!("run-{}", &nonce[..16]));
    fs::create_dir_all(parent)
        .and_then(|()| fs::create_dir(&dir))
        .map_err(|e| failed(format!("can't make {dir:?}: {e}")))?;
    Ok(dir)
}

pub(super) fn read(log: &Path) -> Result<String, Failure> {
    fs::read_to_string(log).map_err(|e| failed(format!("can't read {log:?}: {e}")))
}

pub(super) fn complete(dir: &Path, summary: &Value) -> Result<(), Failure> {
    publish(dir, &summary.to_string())
        .map_err(|e| failed(format!("can't publish the results in {dir:?}: {e}")))
}

fn publish(dir: &Path, summary: &str) -> io::Result<()> {
    let parent = dir.parent().expect("each run has a directory");
    // Serialize only publication and retention. Readers see the last complete result.
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(parent.join(".lock"))?;
    lock.lock()?;
    let writing = dir.join("latest.tmp");
    fs::write(&writing, summary)?;
    fs::write(dir.join("result.json"), summary)?;
    fs::rename(writing, parent.join("latest.json"))?;
    let mut older = Vec::new();
    for entry in fs::read_dir(parent)?.flatten() {
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|s| s.strip_prefix("run-")) else {
            continue;
        };
        if id.len() == 16
            && id.bytes().all(|b| b.is_ascii_hexdigit())
            && entry.path() != dir
            && entry.file_type().is_ok_and(|t| t.is_dir())
            && let Ok(time) =
                fs::metadata(entry.path().join("result.json")).and_then(|m| m.modified())
        {
            older.push((time, entry.path()));
        }
    }
    older.sort_unstable_by_key(|(time, _)| std::cmp::Reverse(*time));
    for (_, old) in older.into_iter().skip(KEEP - 1) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "retry at the next completion"
        )]
        let _ = fs::remove_dir_all(old);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn overlapping_runs_keep_their_own_evidence() {
        let root = std::env::temp_dir().join(format!("gg-gates-{}", gg_api::nonce().unwrap()));
        let first = start(&root).unwrap();
        let log = first.join("a.log");
        fs::write(&log, "first").unwrap();
        for i in 0..=KEEP {
            let other = start(&root).unwrap();
            fs::write(other.join("a.log"), "other").unwrap();
            complete(&other, &json!(i)).unwrap();
            assert_eq!(read(&root.join("latest.json")).unwrap(), i.to_string());
        }
        assert_eq!(read(&log).unwrap(), "first");
        complete(&first, &json!("first")).unwrap();
        assert_eq!(read(&root.join("latest.json")).unwrap(), r#""first""#);
        let kept = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|e| e.path().is_dir())
            .count();
        assert_eq!(kept, KEEP);
        fs::remove_dir_all(root).unwrap();
    }
}
