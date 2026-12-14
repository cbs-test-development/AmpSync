//! Where an AI tool may save files (D31): `dest` must be absolute and lie under an allowed root.

use std::path::{Component, Path, PathBuf};

use crate::backend::ToolError;

/// The destination, normalised like the job key (D7), when it is allowed.
///
/// - must be absolute, and must not contain `..` (checked before any normalisation, so a path
///   that wanders out and back in is still refused);
/// - symlinks are resolved as far as the path exists, so a link inside a root that points
///   elsewhere does not get through;
/// - the comparison is by path components, case-insensitive on Windows.
///
/// With `allow_anywhere`, `roots` are only suggestions: any absolute folder passes except a
/// filesystem root and system folders ([`system_folder`]).
pub fn check_dest(dest: &str, roots: &[PathBuf], allow_anywhere: bool) -> Result<PathBuf, ToolError> {
    if dest.trim().is_empty() || dest.contains('\0') {
        return Err(ToolError::new(
            "invalid_dest",
            "`dest` is empty or not a valid path.",
        ));
    }
    let path = Path::new(dest);
    if !path.is_absolute() {
        return Err(ToolError::new(
            "invalid_dest",
            format!(
                "`dest` must be an absolute path (got `{dest}`). Use a full path inside one of the allowed folders: {}.",
                list(roots)
            ),
        ));
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(ToolError::new(
            "dest_not_allowed",
            format!(
                "`dest` must not contain `..` (got `{dest}`). Use a plain absolute path inside an allowed folder."
            ),
        ));
    }
    // D7: the same canonical form the job key uses.
    let canon = ampsync_core::appdirs::canonical_dest(path);
    if allow_anywhere {
        if let Some(why) = system_folder(&canon) {
            return Err(ToolError::new(
                "dest_not_allowed",
                format!(
                    "`{}` is {why}; AmpSync does not save there even when any folder is allowed. \
                     Choose a normal folder such as one under Documents or Downloads.",
                    canon.display()
                ),
            ));
        }
        return Ok(canon);
    }
    let allowed = roots
        .iter()
        .any(|r| is_under(&canon, &ampsync_core::appdirs::canonical_dest(r)));
    if allowed {
        Ok(canon)
    } else {
        Err(ToolError::new(
            "dest_not_allowed",
            format!(
                "`{}` is not inside an allowed download folder. Allowed folders: {}. \
                 To allow another folder, ask the user to add it in AmpSync Settings, AI tools, \
                 Allowed download folders (a tool cannot change this).",
                canon.display(),
                list(roots)
            ),
        ))
    }
}

/// Why `canon` is a folder AI tools may never save into, when it is one: a filesystem root, or a
/// system directory or anything below it (Windows: `%SystemRoot%`, `%ProgramFiles%`,
/// `%ProgramFiles(x86)%`, `%ProgramData%`; Linux: `/bin`, `/boot`, `/dev`, `/etc`, `/lib`,
/// `/lib64`, `/proc`, `/sbin`, `/sys`, `/usr`, `/var`).
fn system_folder(canon: &Path) -> Option<&'static str> {
    let normal = canon
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count();
    if normal == 0 {
        return Some("a drive or filesystem root");
    }
    let mut dirs: Vec<PathBuf> = Vec::new();
    for var in [
        "SystemRoot",
        "windir",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "ProgramData",
    ] {
        if let Some(v) = std::env::var_os(var).filter(|v| !v.is_empty()) {
            dirs.push(ampsync_core::appdirs::canonical_dest(Path::new(&v)));
        }
    }
    if cfg!(not(windows)) {
        for d in [
            "/bin", "/boot", "/dev", "/etc", "/lib", "/lib64", "/proc", "/sbin", "/sys", "/usr", "/var",
        ] {
            dirs.push(PathBuf::from(d));
        }
    }
    if dirs.iter().any(|d| is_under(canon, d)) {
        return Some("inside a system folder");
    }
    None
}

fn list(roots: &[PathBuf]) -> String {
    if roots.is_empty() {
        "none configured".to_string()
    } else {
        roots
            .iter()
            .map(|r| format!("`{}`", r.display()))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Component-wise prefix test (so `/data2` is not under `/data`); a path is under itself.
fn is_under(path: &Path, root: &Path) -> bool {
    fold(path).starts_with(fold(root))
}

/// Windows paths are case-insensitive: compare lower-cased, with `/` as `\`.
fn fold(p: &Path) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(p.to_string_lossy().replace('/', "\\").to_lowercase())
    } else {
        p.to_path_buf()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(dir: &tempfile::TempDir) -> Vec<PathBuf> {
        vec![dir.path().to_path_buf()]
    }

    #[test]
    fn accepts_the_root_and_paths_below_it_even_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let roots = root(&dir);
        assert!(check_dest(dir.path().to_str().unwrap(), &roots, false).is_ok());
        let below = dir.path().join("a").join("b");
        assert!(check_dest(below.to_str().unwrap(), &roots, false).is_ok());
    }

    #[test]
    fn refuses_relative_parent_and_outside_paths() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let roots = root(&dir);
        assert_eq!(
            check_dest("relative/dir", &roots, false).unwrap_err().code,
            "invalid_dest"
        );
        let escape = dir.path().join("..").join("x");
        assert_eq!(
            check_dest(escape.to_str().unwrap(), &roots, false)
                .unwrap_err()
                .code,
            "dest_not_allowed"
        );
        let err = check_dest(other.path().to_str().unwrap(), &roots, false).unwrap_err();
        assert_eq!(err.code, "dest_not_allowed");
        assert!(err.message.contains("Settings"), "{}", err.message);
        assert!(
            err.message.contains(&*dir.path().to_string_lossy()),
            "{}",
            err.message
        );
    }

    #[test]
    fn a_sibling_with_the_same_prefix_is_not_under_the_root() {
        let dir = tempfile::tempdir().unwrap();
        let roots = vec![dir.path().join("data")];
        let sibling = dir.path().join("data2");
        assert!(check_dest(sibling.to_str().unwrap(), &roots, false).is_err());
        assert!(check_dest(roots[0].to_str().unwrap(), &roots, false).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn windows_comparison_ignores_case() {
        let dir = tempfile::tempdir().unwrap();
        let roots = root(&dir);
        let upper = dir.path().to_string_lossy().to_uppercase();
        assert!(check_dest(&upper, &roots, false).is_ok());
    }

    #[test]
    fn anywhere_allows_normal_folders_outside_the_roots() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let roots = root(&dir);
        let p = other.path().join("x");
        assert!(check_dest(p.to_str().unwrap(), &roots, true).is_ok());
        assert!(check_dest(p.to_str().unwrap(), &[], true).is_ok());
        assert!(check_dest(p.to_str().unwrap(), &roots, false).is_err());
    }

    #[test]
    fn anywhere_still_requires_absolute_and_no_parent_dirs() {
        let roots: Vec<PathBuf> = Vec::new();
        assert_eq!(
            check_dest("rel/x", &roots, true).unwrap_err().code,
            "invalid_dest"
        );
        assert_eq!(check_dest("", &roots, true).unwrap_err().code, "invalid_dest");
        assert_eq!(check_dest("a\0b", &roots, true).unwrap_err().code, "invalid_dest");
        let dir = tempfile::tempdir().unwrap();
        let escape = dir.path().join("..").join("x");
        assert_eq!(
            check_dest(escape.to_str().unwrap(), &roots, true)
                .unwrap_err()
                .code,
            "dest_not_allowed"
        );
    }

    #[cfg(windows)]
    #[test]
    fn anywhere_refuses_drive_roots_and_windows_system_folders() {
        let roots: Vec<PathBuf> = Vec::new();
        for d in ["C:\\", "C:/", "D:\\"] {
            let err = check_dest(d, &roots, true).unwrap_err();
            assert_eq!(err.code, "dest_not_allowed", "{d}");
            assert!(err.message.contains("root"), "{}", err.message);
        }
        for var in ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)", "ProgramData"] {
            if let Some(v) = std::env::var_os(var) {
                let v = v.to_string_lossy().into_owned();
                let err = check_dest(&v, &roots, true).unwrap_err();
                assert!(err.message.contains("system folder"), "{var}: {}", err.message);
                let below = format!("{v}\\Sub\\dir");
                assert!(check_dest(&below, &roots, true).is_err(), "{var}");
            }
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn anywhere_refuses_root_and_linux_system_folders() {
        let roots: Vec<PathBuf> = Vec::new();
        assert!(check_dest("/", &roots, true).is_err());
        for d in [
            "/bin", "/boot", "/dev", "/etc", "/lib", "/proc", "/sbin", "/sys", "/usr", "/var",
        ] {
            let err = check_dest(d, &roots, true).unwrap_err();
            assert_eq!(err.code, "dest_not_allowed", "{d}");
            assert!(err.message.contains("system folder"), "{}", err.message);
            assert!(check_dest(&format!("{d}/sub"), &roots, true).is_err(), "{d}");
        }
    }

    #[test]
    fn no_roots_means_nothing_is_allowed() {
        let dir = tempfile::tempdir().unwrap();
        let err = check_dest(dir.path().to_str().unwrap(), &[], false).unwrap_err();
        assert!(err.message.contains("none configured"));
    }
}
