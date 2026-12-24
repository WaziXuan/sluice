//! Where a model may save files: in the download folder or below it, nowhere else.
//! What it reads can talk it into anything, and a program in the Startup folder would
//! run at the next sign-in.

use std::io;
use std::path::{Component, Path, PathBuf, Prefix};

use crate::lang::say;

/// `dir` as a full path, if it lies in `root` once `..` and links are followed.
pub fn checked(dir: &str, root: &Path) -> Result<PathBuf, String> {
    let refused = |why: String| {
        let root = root.display();
        say!(
            "无法保存到这个文件夹：{why}。只能用下载文件夹 {root} 或它里面的文件夹；其他位置由用户在 Sluice 窗口里选择",
            "Cannot save in this folder: {why}. Only the download folder {root} and the folders in it can be used here; the user can choose another one in the Sluice window"
        )
    };
    if !on_a_drive(Path::new(dir)) {
        return Err(refused(say!(
            "需要带盘符的完整路径",
            "a full path with a drive letter is needed"
        )));
    }
    let outside = || {
        refused(say!(
            "它不在下载文件夹里",
            "it is not in the download folder"
        ))
    };
    // Resolves `..` and drops trailing dots and spaces the way Windows does.
    let full = std::path::absolute(dir).map_err(|_| outside())?;
    // A device name such as `CON` turns into another kind of path here.
    if !on_a_drive(&full) || full.components().skip(1).any(has_colon) {
        return Err(outside());
    }
    let (Ok(real), Ok(real_root)) = (followed(&full), followed(root)) else {
        return Err(outside());
    };
    if is_in(&real, &real_root) {
        Ok(full)
    } else {
        Err(outside())
    }
}

/// `C:\...`, and not a network, device or relative path.
fn on_a_drive(path: &Path) -> bool {
    matches!(
        path.components().next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_))
    ) && path.has_root()
}

/// A colon after the drive names a second stream of a file.
fn has_colon(part: Component<'_>) -> bool {
    part.as_os_str().to_string_lossy().contains(':')
}

/// The path with every link in it followed. The end of it may not exist yet.
fn followed(path: &Path) -> io::Result<PathBuf> {
    match path.symlink_metadata() {
        Ok(_) => path.canonicalize(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match (path.parent(), path.file_name()) {
                (Some(parent), Some(name)) => Ok(followed(parent)?.join(name)),
                _ => Err(error),
            }
        }
        Err(error) => Err(error),
    }
}

/// Whole parts are compared, in any case, so `dl2` is not in `dl`.
fn is_in(path: &Path, root: &Path) -> bool {
    let mut parts = path.components();
    root.components().all(|wanted| {
        parts.next().is_some_and(|part| {
            part.as_os_str().to_string_lossy().to_lowercase()
                == wanted.as_os_str().to_string_lossy().to_lowercase()
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_download_folder_still_limits() {
        let home = tempfile::TempDir::new().unwrap();
        let root = home.path().join("not there");
        let inside = root.join("a").display().to_string();
        assert_eq!(checked(&inside, &root), Ok(root.join("a")));
        assert!(checked(&home.path().display().to_string(), &root).is_err());
        // No folder is set at all.
        assert!(checked(&inside, Path::new("")).is_err());
    }

    #[test]
    fn whole_folder_names_are_compared() {
        assert!(is_in(Path::new("C:/A/dl/x"), Path::new("c:/a/DL")));
        assert!(!is_in(Path::new("C:/a/dl2"), Path::new("C:/a/dl")));
        assert!(!is_in(Path::new("C:/a"), Path::new("C:/a/dl")));
    }
}
