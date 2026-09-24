//! Atomic document writes: callers validate first, then the file is replaced
//! in one rename.

use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use serde::Serialize;

use crate::error::SchemaError;

/// Write `value` as pretty JSON to `path` through a sibling temporary file
/// and a rename.
///
/// A failure leaves `path` untouched, and a serialization failure is
/// reported as `SchemaError::Io`. This function does not validate: validate
/// documents before calling it.
///
/// The temporary file is named after the process (`.{name}.tmp-{pid}`), so
/// two threads of one process must not write the same `path` at once. The
/// rename replaces a symlink at `path` with a regular file, and the new file
/// gets the default mode for the umask.
pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), SchemaError> {
    let io = |error: std::io::Error| SchemaError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    };
    let mut body = serde_json::to_string_pretty(value).map_err(|error| SchemaError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    })?;
    body.push('\n');
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent).map_err(io)?;
    let file_name = path
        .file_name()
        .map_or_else(|| "document".into(), |name| name.to_string_lossy());
    let temporary = parent.join(format!(".{file_name}.tmp-{}", std::process::id()));
    let written = File::create(&temporary).and_then(|mut file| {
        file.write_all(body.as_bytes())?;
        file.sync_all()
    });
    if let Err(error) = written.and_then(|()| fs::rename(&temporary, path)) {
        let _ = fs::remove_file(&temporary);
        return Err(io(error));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn scratch_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("kui-perf-schema-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort_unstable();
        names
    }

    #[test]
    fn writes_pretty_json_and_leaves_no_temporary_file() {
        let dir = scratch_dir("write");
        let path = dir.join("doc.json");
        write_json_atomic(&path, &serde_json::json!({"a": 1})).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "{\n  \"a\": 1\n}\n");
        assert_eq!(names(&dir), ["doc.json"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn replaces_an_existing_file() {
        let dir = scratch_dir("replace");
        let path = dir.join("doc.json");
        write_json_atomic(&path, &serde_json::json!({"a": 1})).unwrap();
        write_json_atomic(&path, &serde_json::json!({"a": 2})).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "{\n  \"a\": 2\n}\n");
        assert_eq!(names(&dir), ["doc.json"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_write_reports_the_path_and_changes_nothing() {
        let dir = scratch_dir("fail");
        let blocker = dir.join("not-a-directory");
        fs::write(&blocker, "x").unwrap();
        let error =
            write_json_atomic(&blocker.join("doc.json"), &serde_json::json!({})).unwrap_err();
        assert!(matches!(error, SchemaError::Io { .. }), "{error}");
        assert!(
            error.to_string().contains(&blocker.display().to_string()),
            "the error names the path: {error}"
        );
        assert_eq!(fs::read_to_string(&blocker).unwrap(), "x");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_rename_removes_the_temporary_file() {
        let dir = scratch_dir("rename");
        let target = dir.join("doc.json");
        fs::create_dir_all(target.join("occupied")).unwrap();
        let error = write_json_atomic(&target, &serde_json::json!({})).unwrap_err();
        assert!(matches!(error, SchemaError::Io { .. }), "{error}");
        assert!(
            error.to_string().contains(&target.display().to_string()),
            "the error names the path: {error}"
        );
        assert_eq!(
            names(&dir),
            ["doc.json"],
            "no temporary file is left behind"
        );
        assert!(target.join("occupied").is_dir(), "the target is untouched");
        fs::remove_dir_all(&dir).unwrap();
    }
}
