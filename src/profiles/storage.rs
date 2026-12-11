//! Anchor every lookup to an open directory, including the final rename.
use super::{CHANGED, IO, Res};
use std::{
    ffi::{CStr, CString, OsStr},
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Component, Path},
    sync::atomic::{AtomicU64, Ordering},
};

fn name(s: &OsStr) -> Res<CString> {
    CString::new(s.as_bytes()).map_err(|_| IO.into())
}
fn at(dir: &File, key: &CStr, flags: i32) -> io::Result<File> {
    // SAFETY: openat receives a valid directory fd and a terminated component.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            key.as_ptr(),
            flags | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
            0o600 as libc::c_int,
        )
    };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}
fn directory(path: &Path, create: bool) -> Res<Option<File>> {
    if !path.is_absolute() {
        return Err("Нужен абсолютный путь.".into());
    }
    // macOS exposes /tmp and /var as system aliases to /private.
    let path = if path.starts_with("/tmp") || path.starts_with("/var") {
        Path::new("/private").join(path.strip_prefix("/").map_err(|_| IO)?)
    } else {
        path.to_owned()
    };
    let mut dir = File::open("/").map_err(|_| IO)?;
    for component in path.components() {
        if component == Component::RootDir {
            continue;
        }
        let Component::Normal(key) = component else {
            return Err(IO.into());
        };
        let key = name(key)?;
        let flags = libc::O_RDONLY | libc::O_DIRECTORY;
        dir = match at(&dir, &key, flags) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if !create {
                    return Ok(None);
                }
                let r = unsafe { libc::mkdirat(dir.as_raw_fd(), key.as_ptr(), 0o700) };
                if r < 0 && io::Error::last_os_error().kind() != io::ErrorKind::AlreadyExists {
                    return Err(IO.into());
                }
                at(&dir, &key, flags).map_err(|_| IO)?
            }
            Err(_) => return Err("Недоступный каталог или символическая ссылка.".into()),
        }
    }
    Ok(Some(dir))
}
fn file_at(dir: &File, key: &CStr) -> Res<Option<File>> {
    match at(dir, key, libc::O_RDONLY) {
        Ok(f) if f.metadata().map_err(|_| IO)?.is_file() => Ok(Some(f)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        _ => Err("Недоступный файл или символическая ссылка.".into()),
    }
}
pub(super) fn open(path: &Path) -> Res<Option<File>> {
    let Some(dir) = directory(path.parent().ok_or(IO)?, false)? else {
        return Ok(None);
    };
    file_at(&dir, &name(path.file_name().ok_or(IO)?)?)
}
pub(super) fn bytes(path: &Path) -> Res<Option<Vec<u8>>> {
    open(path)?
        .map(|mut f| {
            let mut b = vec![];
            f.read_to_end(&mut b).map_err(|_| IO)?;
            Ok(b)
        })
        .transpose()
}
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Stamp(u64, u64, u64, i64, i64, u32);
pub(super) fn stamp(f: &File) -> Res<Stamp> {
    let m = f.metadata().map_err(|_| IO)?;
    Ok(Stamp(
        m.dev(),
        m.ino(),
        m.len(),
        m.ctime(),
        m.ctime_nsec(),
        m.mode(),
    ))
}
static SEQ: AtomicU64 = AtomicU64::new(0);
fn fresh(dir: &File, suffix: &str) -> Res<(CString, File)> {
    loop {
        let key = CString::new(format!(
            ".revmux-mac-{}-{}.{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed),
            suffix
        ))
        .unwrap();
        match at(dir, &key, libc::O_EXCL | libc::O_CREAT | libc::O_WRONLY) {
            Ok(f) => return Ok((key, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            _ => return Err(IO.into()),
        }
    }
}
pub(super) fn publish(
    path: &Path,
    data: &[u8],
    expected: Option<&[u8]>,
    source: Option<&File>,
) -> Res<()> {
    let parent = path.parent().ok_or(IO)?;
    let dir = directory(parent, true)?.ok_or(IO)?;
    let fd = dir.as_raw_fd();
    if unsafe { libc::flock(fd, libc::LOCK_EX) } != 0 {
        return Err(IO.into());
    }
    let key = name(path.file_name().ok_or(IO)?)?;
    let (tmp, mut out) = fresh(&dir, if expected.is_some() { "bak" } else { "tmp" })?;
    let mut keep = false;
    let result = (|| {
        out.write_all(data).map_err(|_| IO)?;
        if let Some(src) = source
            && unsafe {
                libc::fcopyfile(
                    src.as_raw_fd(),
                    out.as_raw_fd(),
                    std::ptr::null_mut(),
                    libc::COPYFILE_SECURITY,
                )
            } != 0
        {
            return Err(IO.into());
        }
        out.sync_all().map_err(|_| IO)?;
        if let Some(expected) = expected {
            let mut old = file_at(&dir, &key)?.ok_or(CHANGED)?;
            let version = stamp(&old)?;
            let mut current = vec![];
            old.read_to_end(&mut current).map_err(|_| IO)?;
            if current != expected || stamp(&file_at(&dir, &key)?.ok_or(CHANGED)?)? != version {
                return Err(CHANGED.into());
            }
            // The displaced inode is the backup, including open writers, ACLs and xattrs.
            if unsafe { libc::renameatx_np(fd, tmp.as_ptr(), fd, key.as_ptr(), libc::RENAME_SWAP) }
                != 0
            {
                return Err(IO.into());
            }
            keep = true;
        } else if unsafe { libc::linkat(fd, tmp.as_ptr(), fd, key.as_ptr(), 0) } != 0 {
            return Err(CHANGED.into());
        }
        Ok(())
    })();
    if !keep {
        unsafe { libc::unlinkat(fd, tmp.as_ptr(), 0) };
    }
    result
}
