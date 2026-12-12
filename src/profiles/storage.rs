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
    path::{Component, Path, PathBuf},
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
        Err(e) if e.raw_os_error() == Some(libc::ENAMETOOLONG) => Err(IO.into()),
        _ => Err("Недоступный файл или символическая ссылка.".into()),
    }
}
pub(super) fn open(path: &Path) -> Res<Option<File>> {
    let Some(dir) = directory(path.parent().ok_or(IO)?, false)? else {
        return Ok(None);
    };
    file_at(&dir, &name(path.file_name().ok_or(IO)?)?)
}

// RevMux indexes directory entries by exact name even on case-insensitive APFS.
pub(super) fn prompt(path: &Path) -> Res<Option<File>> {
    let Some(file) = open(path)? else {
        return Ok(None);
    };
    let mut buf = [0u8; libc::PATH_MAX as usize];
    // SAFETY: F_GETPATH takes a writable PATH_MAX byte buffer.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) } < 0 {
        return Err(IO.into());
    }
    let actual = CStr::from_bytes_until_nul(&buf).map_err(|_| IO)?;
    let actual = Path::new(OsStr::from_bytes(actual.to_bytes()));
    Ok((actual.file_name() == path.file_name()).then_some(file))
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
fn unique_name(suffix: &str) -> CString {
    CString::new(format!(
        ".revmux-mac-{}-{}.{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed),
        suffix
    ))
    .unwrap()
}
fn fresh(dir: &File) -> Res<(CString, File)> {
    loop {
        let key = unique_name("tmp");
        match at(dir, &key, libc::O_EXCL | libc::O_CREAT | libc::O_WRONLY) {
            Ok(f) => return Ok((key, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            _ => return Err(IO.into()),
        }
    }
}

fn rename(dir: &File, a: &CStr, b: &CStr, flags: libc::c_uint) -> io::Result<()> {
    let fd = dir.as_raw_fd();
    if unsafe { libc::renameatx_np(fd, a.as_ptr(), fd, b.as_ptr(), flags) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn matches_file(dir: &File, key: &CStr, original: &File, expected: &[u8]) -> Res<bool> {
    let Some(mut current) = file_at(dir, key)? else {
        return Ok(false);
    };
    let before = stamp(&current)?;
    let source = stamp(original)?;
    if (before.0, before.1) != (source.0, source.1) {
        return Ok(false);
    }
    let mut bytes = Vec::new();
    current.read_to_end(&mut bytes).map_err(|_| IO)?;
    Ok(bytes == expected && stamp(&file_at(dir, key)?.ok_or(CHANGED)?)? == before)
}

fn backup(dir: &File, tmp: &CStr) -> Res<()> {
    loop {
        let bak = unique_name("bak");
        match rename(dir, tmp, &bak, libc::RENAME_EXCL) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(format!(
                    "Файл заменён. Не удалось переместить предыдущую версию из {} в резервную копию: {e}. Перечитайте документ.",
                    tmp.to_string_lossy()
                ));
            }
        }
    }
}

fn finish_swap(
    dir: &File,
    key: &CStr,
    tmp: &CStr,
    old: &File,
    expected: &[u8],
    out: &File,
    data: &[u8],
) -> Res<()> {
    // A writer outside our lock can replace the file between comparison and swap.
    if matches_file(dir, tmp, old, expected) == Ok(true) {
        return Ok(());
    }
    let recovery = tmp.to_string_lossy();
    if matches_file(dir, key, out, data) != Ok(true) {
        return Err(format!(
            "После записи документ изменился или недоступен. Проверьте документ и {recovery}."
        ));
    }
    rename(dir, tmp, key, libc::RENAME_SWAP).map_err(|e| {
        format!("Файл заменён. Не удалось вернуть предыдущую версию: {e}. Проверьте документ и {recovery}.")
    })?;
    if matches_file(dir, tmp, out, data) != Ok(true) {
        return Err(format!(
            "При восстановлении документ изменился. Проверьте документ и {recovery}."
        ));
    }
    if unsafe { libc::unlinkat(dir.as_raw_fd(), tmp.as_ptr(), 0) } != 0 {
        return Err(format!(
            "Предыдущая версия возвращена. Проверьте временный файл {recovery}."
        ));
    }
    Err(CHANGED.into())
}

fn lock(dir: &File) -> Res<()> {
    if unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_EX) } == 0 {
        Ok(())
    } else {
        Err(IO.into())
    }
}

pub(super) struct Change {
    pub path: PathBuf,
    pub data: Vec<u8>,
    pub expected: Option<Vec<u8>>,
    pub source: Option<File>,
    pub guard: Option<(PathBuf, Stamp)>,
}

struct Staged<'a> {
    change: &'a Change,
    dir: File,
    key: CString,
    tmp: CString,
    out: File,
    keep: bool,
}

impl Drop for Staged<'_> {
    fn drop(&mut self) {
        if !self.keep {
            unsafe { libc::unlinkat(self.dir.as_raw_fd(), self.tmp.as_ptr(), 0) };
        }
    }
}

impl Staged<'_> {
    fn verify(&self) -> Res<()> {
        let c = self.change;
        if let Some((path, version)) = &c.guard
            && stamp(&open(path)?.ok_or(CHANGED)?)? != *version
        {
            return Err(CHANGED.into());
        }
        let valid = match &c.expected {
            Some(bytes) => matches_file(
                &self.dir,
                &self.key,
                c.source.as_ref().ok_or(CHANGED)?,
                bytes,
            )?,
            None => file_at(&self.dir, &self.key)?.is_none(),
        };
        if valid { Ok(()) } else { Err(CHANGED.into()) }
    }

    fn install(&mut self) -> Res<()> {
        self.verify()?;
        let c = self.change;
        let flags = if c.expected.is_some() {
            libc::RENAME_SWAP
        } else {
            libc::RENAME_EXCL
        };
        rename(&self.dir, &self.tmp, &self.key, flags).map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                CHANGED
            } else {
                IO
            }
        })?;
        self.keep = true;
        if let Some(expected) = &c.expected {
            finish_swap(
                &self.dir,
                &self.key,
                &self.tmp,
                c.source.as_ref().ok_or(CHANGED)?,
                expected,
                &self.out,
                &c.data,
            )?;
        }
        Ok(())
    }

    fn undo(&mut self) -> Res<()> {
        let c = self.change;
        if !matches_file(&self.dir, &self.key, &self.out, &c.data)? {
            return Err(CHANGED.into());
        }
        let flags = if c.expected.is_some() {
            libc::RENAME_SWAP
        } else {
            libc::RENAME_EXCL
        };
        rename(&self.dir, &self.key, &self.tmp, flags).map_err(|_| IO)?;
        if !matches_file(&self.dir, &self.tmp, &self.out, &c.data)? {
            rename(&self.dir, &self.tmp, &self.key, flags).map_err(|_| IO)?;
            return Err(CHANGED.into());
        }
        self.keep = false;
        Ok(())
    }
}

// Stage every file first. Directory locks use one inode order across profile and Markdown saves.
pub(super) fn publish_all(changes: &[Change], check: impl FnOnce() -> Res<()>) -> Res<()> {
    let mut locks = std::collections::BTreeMap::new();
    let mut staged = vec![];
    for c in changes {
        let dir = directory(c.path.parent().ok_or(IO)?, true)?.ok_or(IO)?;
        let mut retain = |f: File| -> Res<()> {
            let m = f.metadata().map_err(|_| IO)?;
            locks.entry((m.dev(), m.ino())).or_insert(f);
            Ok(())
        };
        retain(dir.try_clone().map_err(|_| IO)?)?;
        if let Some((path, _)) = &c.guard {
            retain(directory(path.parent().ok_or(IO)?, false)?.ok_or(CHANGED)?)?;
        }
        let key = name(c.path.file_name().ok_or(IO)?)?;
        let (tmp, out) = fresh(&dir)?;
        let mut s = Staged {
            change: c,
            dir,
            key,
            tmp,
            out,
            keep: false,
        };
        s.out.write_all(&c.data).map_err(|_| IO)?;
        if let Some(src) = &c.source
            && unsafe {
                libc::fcopyfile(
                    src.as_raw_fd(),
                    s.out.as_raw_fd(),
                    std::ptr::null_mut(),
                    libc::COPYFILE_SECURITY,
                )
            } != 0
        {
            return Err(IO.into());
        }
        s.out
            .set_modified(std::time::SystemTime::now())
            .map_err(|_| IO)?;
        s.out.sync_all().map_err(|_| IO)?;
        staged.push(s);
    }
    for dir in locks.values() {
        lock(dir)?;
    }
    check()?;
    for s in &staged {
        s.verify()?;
    }
    for i in 0..staged.len() {
        if let Err(e) = staged[i].install() {
            let mut errors = vec![e];
            for s in staged[..i].iter_mut().rev() {
                if let Err(undo) = s.undo() {
                    errors.push(format!(
                        "Не удалось вернуть {}: {undo} Проверьте {}.",
                        s.key.to_string_lossy(),
                        s.tmp.to_string_lossy()
                    ));
                }
            }
            return Err(errors.join(" "));
        }
    }
    let mut errors = vec![];
    for s in &staged {
        if s.change.expected.is_some()
            && let Err(e) = backup(&s.dir, &s.tmp)
        {
            errors.push(e);
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join(" "))
    }
}

pub(super) fn publish(
    path: &Path,
    data: &[u8],
    expected: Option<&[u8]>,
    source: Option<&File>,
    guard: Option<(&Path, &Stamp)>,
    check: impl FnOnce() -> Res<()>,
) -> Res<()> {
    publish_all(
        &[Change {
            path: path.to_owned(),
            data: data.to_owned(),
            expected: expected.map(<[u8]>::to_vec),
            source: source.map(File::try_clone).transpose().map_err(|_| IO)?,
            guard: guard.map(|(p, s)| (p.to_owned(), s.clone())),
        }],
        check,
    )
}

#[cfg(test)]
#[test]
fn competing_save_at_swap_is_restored() {
    let temp = tempfile::tempdir().unwrap();
    let dir = File::open(temp.path()).unwrap();
    let path = temp.path().join("config");
    std::fs::write(&path, b"old").unwrap();
    let old = File::open(&path).unwrap();
    let (tmp, mut out) = fresh(&dir).unwrap();
    out.write_all(b"draft").unwrap();
    assert!(tmp.to_bytes().ends_with(b".tmp"));
    std::fs::write(&path, b"external").unwrap();
    rename(&dir, &tmp, c"config", libc::RENAME_SWAP).unwrap();
    let result = finish_swap(&dir, c"config", &tmp, &old, b"old", &out, b"draft");
    assert_eq!(result.unwrap_err(), CHANGED);
    assert_eq!(std::fs::read(path).unwrap(), b"external");
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
}

#[cfg(test)]
#[test]
fn creation_distinguishes_conflict_from_io_failure() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("config");
    std::fs::write(&path, b"original").unwrap();
    assert_eq!(
        publish(&path, b"new", None, None, None, || Ok(())).unwrap_err(),
        CHANGED
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"original");
    let too_long = temp.path().join("x".repeat(1024));
    assert_eq!(
        publish(&too_long, b"new", None, None, None, || Ok(())).unwrap_err(),
        IO
    );
}

#[cfg(test)]
#[test]
fn inherited_source_changed_while_destination_locked() {
    use std::thread;

    let tmp = tempfile::tempdir().unwrap();
    let user = tmp.path().join("user");
    let project = tmp.path().join("project");
    std::fs::create_dir(&user).unwrap();
    std::fs::create_dir(&project).unwrap();
    let src = user.join("lens.md");
    let dest = project.join("lens.md");
    std::fs::write(&src, b"old").unwrap();
    let f = File::open(&src).unwrap();
    let version = stamp(&f).unwrap();
    let dir = File::open(project).unwrap();
    lock(&dir).unwrap();
    thread::scope(|scope| {
        let writer = scope.spawn(|| {
            publish(
                &dest,
                b"candidate",
                None,
                Some(&f),
                Some((&src, &version)),
                || Ok(()),
            )
        });
        std::fs::write(&src, b"external").unwrap();
        drop(dir);
        assert_eq!(writer.join().unwrap().unwrap_err(), CHANGED);
    });
    assert!(!dest.exists());
    assert_eq!(std::fs::read(src).unwrap(), b"external");
}

#[cfg(test)]
#[test]
fn displaced_symlink_is_restored_without_following_it() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let dir = File::open(temp.path()).unwrap();
    let path = temp.path().join("lens.md");
    let old = tempfile::tempfile().unwrap();
    let (tmp, mut out) = fresh(&dir).unwrap();
    out.write_all(b"draft").unwrap();
    let target = temp.path().join("other");
    std::fs::write(&target, b"other document").unwrap();
    symlink(&target, &path).unwrap();
    rename(&dir, &tmp, c"lens.md", libc::RENAME_SWAP).unwrap();
    let err = finish_swap(&dir, c"lens.md", &tmp, &old, b"old", &out, b"draft").unwrap_err();
    assert_eq!(err, CHANGED);
    assert_eq!(std::fs::read_link(&path).unwrap(), target);
    assert_eq!(std::fs::read(target).unwrap(), b"other document");
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 2);
}

#[cfg(test)]
#[test]
fn failed_rollback_reports_the_write_and_retains_a_later_edit() {
    let temp = tempfile::tempdir().unwrap();
    let dir = File::open(temp.path()).unwrap();
    let old = tempfile::tempfile().unwrap();
    let path = temp.path().join("lens.md");
    std::fs::write(&path, b"draft").unwrap();
    let out = File::open(&path).unwrap();
    let missing = c".revmux-mac-missing.tmp";
    let err = finish_swap(&dir, c"lens.md", missing, &old, b"old", &out, b"draft").unwrap_err();
    assert!(err.contains("Файл заменён") && err.contains("Не удалось вернуть"));
    assert!(err.contains(missing.to_str().unwrap()));
    assert_eq!(std::fs::read(&path).unwrap(), b"draft");

    let previous = temp.path().join(missing.to_str().unwrap());
    std::fs::write(&previous, b"earlier edit").unwrap();
    std::fs::write(&path, b"later edit").unwrap();
    let err = finish_swap(&dir, c"lens.md", missing, &old, b"old", &out, b"draft").unwrap_err();
    assert!(err.contains(missing.to_str().unwrap()));
    assert_eq!(std::fs::read(path).unwrap(), b"later edit");
    assert_eq!(std::fs::read(previous).unwrap(), b"earlier edit");
}

#[cfg(test)]
#[test]
fn batch_conflict_restores_overwritten_and_new_files() {
    let root = tempfile::tempdir().unwrap();
    let saved = root.path().join("saved.md");
    let new = root.path().join("new.md");
    std::fs::write(&saved, b"original").unwrap();
    let overwrite = || Change {
        path: saved.clone(),
        source: Some(File::open(&saved).unwrap()),
        expected: Some(b"original".to_vec()),
        data: b"replacement".to_vec(),
        guard: None,
    };
    let create = Change {
        path: new.clone(),
        source: None,
        expected: None,
        data: b"new".to_vec(),
        guard: None,
    };
    // Both writes see the original at preflight. The third write fails after two installs.
    let err = publish_all(&[overwrite(), create, overwrite()], || Ok(())).unwrap_err();
    assert_eq!(err, CHANGED);
    assert_eq!(std::fs::read(saved).unwrap(), b"original");
    assert!(!new.exists());
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
}
