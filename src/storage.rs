//! Pin each directory during filesystem operations. On Linux, each component
//! is opened relative to the previous descriptor, never via a user symlink.
use std::fs::{self, File};
use std::io;
use std::path::{Component, Path, PathBuf};

pub struct Dir {
    pub path: PathBuf,
    #[cfg(target_os = "linux")]
    _handle: File,
}

impl Dir {
    pub fn open(path: &Path, create: bool) -> io::Result<Self> {
        let mut dir = Self::one(Path::new(if path.is_absolute() { "/" } else { "." }))?;
        for part in path.components() {
            match part {
                Component::RootDir | Component::CurDir => continue,
                Component::Normal(name) => dir = dir.child(name, create)?,
                #[cfg(windows)]
                Component::Prefix(prefix) => dir = Self::one(&Path::new(prefix.as_os_str()).join("\\"))?,
                _ => return Err(io::Error::other("invalid directory component")),
            }
        }
        Ok(dir)
    }

    pub fn child(&self, name: &std::ffi::OsStr, create: bool) -> io::Result<Self> {
        let path = self.path.join(name);
        match Self::one(&path) {
            Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                if let Err(e) = fs::create_dir(&path) {
                    if e.kind() != io::ErrorKind::AlreadyExists {
                        return Err(e);
                    }
                }
                Self::one(&path)
            }
            result => result,
        }
    }

    #[cfg(target_os = "linux")]
    fn one(path: &Path) -> io::Result<Self> {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::OpenOptionsExt;
        let handle = File::options().read(true)
            .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW).open(path)?;
        Ok(Self {
            path: PathBuf::from(format!("/proc/self/fd/{}", handle.as_raw_fd())),
            _handle: handle,
        })
    }

    #[cfg(not(target_os = "linux"))]
    fn one(path: &Path) -> io::Result<Self> {
        if !fs::symlink_metadata(path)?.is_dir() {
            return Err(io::Error::other("expected a directory, not a link"));
        }
        Ok(Self { path: path.to_owned() })
    }
}

/// Run once under the service UID before starting the restartable container.
pub fn check_mount(path: &Path) -> io::Result<()> {
    let dir = Dir::open(path, false)?;
    let probe = dir.path.join(format!(".saverr-check-{}", uuid::Uuid::new_v4()));
    let file = File::options().create_new(true).write(true).open(&probe)?;
    drop(file);
    fs::remove_file(probe)
}

/// Publish without replacing any existing directory entry. Some filesystems
/// support exclusive rename but not hard links, or vice versa.
pub fn publish(from: &Path, to: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(from)?.is_file() {
        return Err(io::Error::other("invalid staging file"));
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let src = std::ffi::CString::new(from.as_os_str().as_bytes())?;
        let dst = std::ffi::CString::new(to.as_os_str().as_bytes())?;
        // SAFETY: both strings live through the system call and are NUL terminated.
        let rc = unsafe {
            libc::syscall(libc::SYS_renameat2, libc::AT_FDCWD, src.as_ptr(),
                          libc::AT_FDCWD, dst.as_ptr(), 1u32 /* RENAME_NOREPLACE */)
        };
        if rc == 0 { return Ok(()); }
        let err = io::Error::last_os_error();
        if !matches!(err.raw_os_error(), Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP)) {
            return Err(err);
        }
    }
    fs::hard_link(from, to)?;
    fs::remove_file(from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_check_leaves_no_files_and_never_creates_missing_mounts() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        assert!(check_mount(&dir).is_err());
        assert!(!dir.exists());
        fs::create_dir(&dir).unwrap();
        check_mount(&dir).unwrap();
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::remove_dir(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn refuses_linked_parent() {
        let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&root).unwrap();
        std::os::unix::fs::symlink(&root, root.join("alias")).unwrap();
        assert!(Dir::open(&root.join("alias/nested"), true).is_err());
        assert!(!root.join("nested").exists());
        fs::remove_dir_all(root).unwrap();
    }
}
