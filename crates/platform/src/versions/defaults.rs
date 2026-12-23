//! The host adapter of the user defaults: locks the user's configuration directory, rereads and
//! edits `config.toml` and publishes it by one rename.

use std::ffi::{CStr, CString};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::ops::Range;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::thread;
use std::time::Instant;

use toml_edit::{Document, InlineTable, Item, Table, TomlError};

use super::{DefaultError, LockedDefaults, Publication, UserDefaults};
use crate::dispatch::{DispatchError, Role};
use crate::install::Limits;
use crate::selection::{
    HostFiles, Search, USER_CONFIG_DIR, USER_CONFIG_FILE, Version, ViewFiles, user_config,
};

/// The reserved name of an unpublished file, followed by its writer's process id in decimal.
const TEMPORARY: &str = ".config.toml.tmp-";

/// The adapter of [`UserDefaults`] over the host filesystem.
///
/// A holder exclusively locks the configuration directory and, when available, a cache sentinel. It
/// works relative to the `winter/` directory it opened. `config.toml` changes only by one rename.
pub struct HostUserDefaults {
    limits: Limits,
    commit: Rc<dyn Commit>,
}

impl HostUserDefaults {
    /// Defaults that wait for another holder within `limits`, of which only `lock_wait` and
    /// `lock_poll` apply.
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            commit: Rc::new(HostCommit),
        }
    }

    #[cfg(test)]
    fn with_commit(limits: Limits, commit: Rc<dyn Commit>) -> Self {
        Self { limits, commit }
    }
}

/// The steps that make a written file durable and visible, apart so a test can fail or hold each.
trait Commit {
    /// Flushes the temporary file.
    fn sync_file(&self, file: &File) -> io::Result<()>;
    /// Renames `from` over `to` inside `dir`. This is the commit point.
    fn rename(&self, dir: &File, from: &CStr, to: &CStr) -> io::Result<()>;
    /// Flushes the directory that now holds the published file.
    fn sync_dir(&self, dir: &File) -> io::Result<()>;
}

struct HostCommit;

impl Commit for HostCommit {
    fn sync_file(&self, file: &File) -> io::Result<()> {
        file.sync_all()
    }

    fn rename(&self, dir: &File, from: &CStr, to: &CStr) -> io::Result<()> {
        let fd = dir.as_raw_fd();
        // SAFETY: `dir` is open and both names are NUL-terminated.
        check(unsafe { libc::renameat(fd, from.as_ptr(), fd, to.as_ptr()) })
    }

    fn sync_dir(&self, dir: &File) -> io::Result<()> {
        dir.sync_all()
    }
}

impl UserDefaults for HostUserDefaults {
    fn lock(
        &self,
        config_home: &Path,
        cache_home: &Path,
    ) -> Result<Box<dyn LockedDefaults>, DefaultError> {
        let path = config_home.join(USER_CONFIG_DIR);
        create_private(&path, None).map_err(|error| DefaultError::Io(path.clone(), error))?;
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY)
            .open(&path)
            .map_err(|error| DefaultError::Io(path.clone(), error))?;
        let identity = dir
            .metadata()
            .map_err(|error| DefaultError::Io(path.clone(), error))?;
        // Cache write access is not required to edit defaults. Only setup may fall
        // back to the common directory guard; never bypass a failed lock attempt.
        let open = || Self::open_sentinel(cache_home, (identity.dev(), identity.ino()));
        // A concurrent cache cleanup can remove a parent between mkdir and open.
        let sentinel = match open() {
            Err(DefaultError::Io(_, error)) if error.kind() == io::ErrorKind::NotFound => open(),
            result => result,
        };
        let lock = match sentinel {
            Err(DefaultError::Io(_, error))
                if matches!(
                    error.kind(),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
                ) =>
            {
                None
            }
            result => result?,
        };
        let started = Instant::now();
        if let Some((file, sentinel)) = &lock {
            self.take_lock(file, sentinel, started)?;
        }
        // Different cache homes (or a recreated cache) need a common inode too.
        self.take_lock(&dir, &path, started)?;
        sweep(&dir).map_err(|error| DefaultError::Io(path.clone(), error))?;
        Ok(Box::new(Holder {
            config_home: config_home.to_owned(),
            dir,
            _lock: lock.map(|(file, _)| file),
            commit: Rc::clone(&self.commit),
        }))
    }
}

impl HostUserDefaults {
    fn open_sentinel(
        cache_home: &Path,
        config: (u64, u64),
    ) -> Result<Option<(File, PathBuf)>, DefaultError> {
        let cache = cache_home.join("winter");
        let cache_error = |error| DefaultError::Io(cache.clone(), error);
        if !create_private(&cache, Some(config)).map_err(cache_error)?
            || within_config(&cache, config).map_err(cache_error)?
        {
            return Ok(None);
        }
        let root = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY)
            .open(&cache)
            .map_err(cache_error)?;
        let identity = root.metadata().map_err(cache_error)?;
        // Recheck the opened directory in case the cache path changed during creation.
        if (identity.dev(), identity.ino()) == config {
            return Ok(None);
        }
        let key = format!("defaults-{}-{}.lock", config.0, config.1);
        let sentinel = cache.join(&key);
        let lock = open_at(&root, &name(&key), libc::O_RDWR | libc::O_CREAT)
            .map_err(|error| refused(&sentinel, error))?;
        if !lock
            .metadata()
            .map_err(|error| DefaultError::Io(sentinel.clone(), error))?
            .is_file()
        {
            return Err(DefaultError::UnsafePath(sentinel));
        }
        Ok(Some((lock, sentinel)))
    }

    /// Takes the exclusive lock, polling until `lock_wait` has passed.
    fn take_lock(&self, file: &File, path: &Path, started: Instant) -> Result<(), DefaultError> {
        let io_error = |error| DefaultError::Io(path.to_owned(), error);
        loop {
            // SAFETY: flock takes no pointers, and `file` is open.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::EWOULDBLOCK | libc::EINTR) => {}
                _ => return Err(io_error(error)),
            }
            if started.elapsed() >= self.limits.lock_wait {
                return Err(DefaultError::Busy(path.to_owned()));
            }
            thread::sleep(self.limits.lock_poll);
        }
    }
}

/// The lock and the directory it covers. Dropping it releases the lock.
struct Holder {
    config_home: PathBuf,
    dir: File,
    _lock: Option<File>,
    commit: Rc<dyn Commit>,
}

/// `config.toml` as one read found it: which file it was and what it held.
#[derive(PartialEq, Eq)]
struct Original {
    identity: (u64, u64),
    bytes: Vec<u8>,
}

impl LockedDefaults for Holder {
    fn read(&self) -> Result<Option<Vec<u8>>, DefaultError> {
        let Some(original) = self.original()? else {
            return Ok(None);
        };
        // No role is asked for here, so an invalid file is reported under the first.
        self.value(Role::ALL[0], &original.bytes)?;
        Ok(Some(original.bytes))
    }

    fn store(
        &mut self,
        role: Role,
        expected: Option<&Version>,
        next: Option<&Version>,
    ) -> Result<Publication, DefaultError> {
        let original = self.original()?;
        let current = match &original {
            Some(original) => self.value(role, &original.bytes)?,
            None => None,
        };
        if current.as_ref() != expected {
            return Err(DefaultError::Stale);
        }
        if current.as_ref() == next {
            return Ok(Publication::Unchanged);
        }
        let bytes = original.as_ref().map_or(&[][..], |found| &found.bytes);
        let text =
            std::str::from_utf8(bytes).map_err(|error| self.invalid(role, error.to_string()))?;
        let edited =
            edit(text, role, next).map_err(|error| self.invalid(role, error.to_string()))?;
        if self.value(role, edited.as_bytes())?.as_ref() != next {
            return Err(self.invalid(role, "the edit did not take effect".to_owned()));
        }
        self.publish(edited.as_bytes(), original.as_ref())
    }
}

impl Holder {
    fn path(&self) -> PathBuf {
        user_config(&self.config_home)
    }

    /// The file under the locked directory, or `None` when it is absent.
    fn original(&self) -> Result<Option<Original>, DefaultError> {
        let path = self.path();
        let mut file = match open_at(&self.dir, &name(USER_CONFIG_FILE), libc::O_RDONLY) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(refused(&path, error)),
        };
        let io_error = |error| DefaultError::Io(path.clone(), error);
        let meta = file.metadata().map_err(io_error)?;
        if !meta.is_file() || meta.nlink() > 1 {
            return Err(DefaultError::UnsafePath(path.clone()));
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(io_error)?;
        Ok(Some(Original {
            identity: (meta.dev(), meta.ino()),
            bytes,
        }))
    }

    /// The role's value in `bytes`, judged by the grammar that selection reads.
    fn value(&self, role: Role, bytes: &[u8]) -> Result<Option<Version>, DefaultError> {
        let view = ViewFiles::with_user_file(&HostFiles, &self.config_home, Some(bytes.to_owned()));
        Search::new(&view, role)
            .user_default(&self.config_home)
            .map(|found| found.map(|(version, _)| version))
            .map_err(DefaultError::Invalid)
    }

    fn invalid(&self, role: Role, reason: String) -> DefaultError {
        DefaultError::Invalid(DispatchError::InvalidConfig {
            role,
            file: self.path(),
            reason,
        })
    }

    /// Writes `bytes` beside the file and renames them over it, provided it is still `original`.
    fn publish(
        &self,
        bytes: &[u8],
        original: Option<&Original>,
    ) -> Result<Publication, DefaultError> {
        let temporary = name(&format!("{TEMPORARY}{}", std::process::id()));
        let path = self.path();
        let io_error = |error| DefaultError::Io(path.clone(), error);
        let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL;
        let mut file = open_at(&self.dir, &temporary, flags).map_err(io_error)?;
        let renamed = file
            .write_all(bytes)
            .and_then(|()| self.commit.sync_file(&file))
            .map_err(io_error)
            .and_then(|()| {
                if self.original()?.as_ref() != original {
                    return Err(DefaultError::Stale);
                }
                self.commit
                    .rename(&self.dir, &temporary, &name(USER_CONFIG_FILE))
                    .map_err(io_error)
            });
        if let Err(error) = renamed {
            // The next holder sweeps a file that cannot be removed now.
            unlink_at(&self.dir, &temporary).ok();
            return Err(error);
        }
        // Committed: nothing below restores the old bytes or fails the store.
        Ok(match self.commit.sync_dir(&self.dir) {
            Ok(()) => Publication::Committed,
            Err(error) => Publication::CommittedWithWarning(path, error),
        })
    }
}

/// `text` with `versions.<role>` set to `next`, or removed, and every other byte as it was,
/// apart from a byte-order mark, which is dropped.
///
/// The text is spliced at the spans of the parsed document. Rendering an edited document would
/// move dotted keys together and drop or move the comments beside an edited entry.
fn edit(text: &str, role: Role, next: Option<&Version>) -> Result<String, TomlError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let key = role.name();
    let document = Document::parse(text)?;
    let versions = document.get("versions");
    let existing = versions
        .and_then(Item::as_table_like)
        .and_then(|table| table.get_key_value(key));
    let mut edited = text.to_owned();
    let Some((found, value)) = existing else {
        let Some(next) = next else {
            return Ok(edited);
        };
        // The version grammar admits nothing that a basic string would escape.
        let entry = format!("{key} = \"{}\"", next.as_str());
        return Ok(match versions {
            Some(Item::Table(table)) => add_line(text, table, &entry),
            Some(versions) => match (versions.as_inline_table(), versions.span()) {
                (Some(inline), Some(span)) => add_inline(text, inline, span, &entry),
                _ => edited,
            },
            None => add_table(text, &entry),
        });
    };
    let (Some(found), Some(value)) = (found.span(), value.span()) else {
        return Ok(edited);
    };
    if let Some(next) = next {
        edited.replace_range(value, &format!("\"{}\"", next.as_str()));
        return Ok(edited);
    }
    if let Some(inline) = versions.and_then(Item::as_inline_table) {
        return Ok(remove_inline(text, inline, found.start, value.end));
    }
    // A standard or dotted table holds one assignment to a line.
    edited.replace_range(
        line_start(text, found.start)..next_line(text, value.end),
        "",
    );
    Ok(edited)
}

/// `text` with a `[versions]` table holding `entry` at its end.
fn add_table(text: &str, entry: &str) -> String {
    let newline = newline(text);
    let mut added = text.to_owned();
    if !text.is_empty() {
        if !text.ends_with('\n') {
            added.push_str(newline);
        }
        added.push_str(newline);
    }
    added + &format!("[versions]{newline}{entry}{newline}")
}

/// `text` with `entry` on a new line of `table`, which lacks its key: after the table's last
/// assignment, or after its header when it has none.
fn add_line(text: &str, table: &Table, entry: &str) -> String {
    let last = table
        .get_values()
        .iter()
        .filter_map(|(_, value)| value.span())
        .max_by_key(|span| span.end);
    let (at, line) = match (last, table.span()) {
        (Some(last), _) => {
            let start = line_start(text, last.start);
            let above = &text[start..];
            let indent = &above[..above.len() - above.trim_start_matches([' ', '\t']).len()];
            let prefix = if table.is_dotted() { "versions." } else { "" };
            (
                next_line(text, last.end),
                format!("{indent}{prefix}{entry}"),
            )
        }
        (None, Some(header)) if !table.is_implicit() => {
            (next_line(text, header.start), entry.to_owned())
        }
        // Only tables below `versions` declare it, so it can still be declared itself.
        _ => return add_table(text, entry),
    };
    let newline = newline(text);
    let mut added = text[..at].to_owned();
    if !added.ends_with('\n') {
        added.push_str(newline);
    }
    added + &line + newline + &text[at..]
}

/// `text` without the bytes from `start` to `end`, an entry of `inline`, and the comma that
/// separated it.
fn remove_inline(text: &str, inline: &InlineTable, mut start: usize, mut end: usize) -> String {
    let after = skip_trivia(text, end);
    let mut separator = if text[after..].starts_with(',') {
        Some(after)
    } else {
        // The last entry: the comma that goes is the one after the entry before it.
        inline
            .get_values()
            .iter()
            .filter_map(|(_, value)| value.span())
            .map(|span| span.end)
            .filter(|&previous| previous <= start)
            .max()
            .map(|previous| skip_trivia(text, previous))
    };
    if let Some(comma) = separator.filter(|&comma| comma >= end)
        && text[end..comma].trim().is_empty()
    {
        end = comma + 1;
        separator = None;
    }
    let line = line_start(text, start);
    let rest = &text[end..];
    let tail = text[end..next_line(text, end)].trim();
    if text[line..start].trim().is_empty() && (tail.is_empty() || tail.starts_with('#')) {
        (start, end) = (line, next_line(text, end));
    } else if rest.trim_start_matches([' ', '\t']).starts_with('}') {
        start = text[..start].trim_end_matches([' ', '\t']).len();
    } else {
        end += rest.len() - rest.trim_start_matches([' ', '\t']).len();
    }
    let mut cut = text.to_owned();
    cut.replace_range(start..end, "");
    // A comma still to go lies wholly before or after what was cut.
    if let Some(comma) = separator {
        let comma = if comma < start {
            comma
        } else {
            comma - (end - start)
        };
        cut.remove(comma);
    }
    cut
}

/// `text` with `entry` added to the inline table `versions` at `table`: on a line of its own when
/// the closing brace has one, and otherwise after the last entry.
fn add_inline(text: &str, versions: &InlineTable, table: Range<usize>, entry: &str) -> String {
    let last = versions
        .get_values()
        .iter()
        .filter_map(|(_, value)| value.span())
        .max_by_key(|span| span.end);
    let brace = table.end - 1;
    let line = line_start(text, brace);
    let own_line = line > table.start && text[line..brace].trim().is_empty();
    let mut added = text.to_owned();
    let Some(last) = last else {
        if own_line {
            let newline = newline(text);
            added.insert_str(line, &format!("{}  {entry}{newline}", &text[line..brace]));
        } else {
            added.replace_range(table, &format!("{{ {entry} }}"));
        }
        return added;
    };
    let after = skip_trivia(text, last.end);
    let comma = text[after..].starts_with(',');
    if own_line {
        let above = &text[line_start(text, last.start)..last.start];
        let indent = &above[..above.len() - above.trim_start().len()];
        let separator = if comma { "," } else { "" };
        let newline = newline(text);
        added.insert_str(line, &format!("{indent}{entry}{separator}{newline}"));
        if !comma {
            added.insert(last.end, ',');
        }
    } else if comma {
        added.insert_str(after + 1, &format!(" {entry},"));
    } else {
        added.insert_str(last.end, &format!(", {entry}"));
    }
    added
}

/// Where the line after the one holding the byte at `at` begins.
fn next_line(text: &str, at: usize) -> usize {
    text[at..]
        .find('\n')
        .map_or(text.len(), |newline| at + newline + 1)
}

/// Where the line holding the byte at `at` begins.
fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |newline| newline + 1)
}

fn newline(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

/// The first byte at or after `from` that is neither space, line break nor comment.
fn skip_trivia(text: &str, from: usize) -> usize {
    let mut rest = &text[from..];
    loop {
        rest = rest.trim_start();
        let Some(comment) = rest.strip_prefix('#') else {
            return text.len() - rest.len();
        };
        rest = comment.find('\n').map_or("", |at| &comment[at..]);
    }
}

/// Resolve an existing directory, including symlinks, before checking its ancestors.
fn within_config(cache: &Path, config: (u64, u64)) -> io::Result<bool> {
    for ancestor in cache.canonicalize()?.ancestors() {
        let identity = ancestor.metadata()?;
        if (identity.dev(), identity.ino()) == config {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Create missing directories with mode `0o700`, flushing each parent. Return false
/// before a cache mkdir would write inside the protected configuration tree.
fn create_private(dir: &Path, protected: Option<(u64, u64)>) -> io::Result<bool> {
    let mut missing = Vec::new();
    for path in dir.ancestors() {
        if path.try_exists()? {
            break;
        }
        missing.push(path);
    }
    let mut builder = DirBuilder::new();
    builder.mode(0o700);
    for path in missing.into_iter().rev() {
        // Creating a prefix can make a later `..` or symlink traversable. Check
        // the actual parent of each write rather than predicting the final path.
        if path.try_exists()? {
            continue;
        }
        let Some(parent) = path.parent() else {
            continue;
        };
        if let Some(config) = protected
            && within_config(parent, config)?
        {
            return Ok(false);
        }
        match builder.create(path) {
            Ok(()) => fs::File::open(parent)?.sync_all()?,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

/// Opens `name` inside `dir`, never through a symlink and never blocking on a fifo. A file it
/// creates is private.
fn open_at(dir: &File, name: &CStr, flags: libc::c_int) -> io::Result<File> {
    let flags = flags | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    let mode: libc::c_uint = 0o600;
    loop {
        // SAFETY: `dir` is open and `name` is NUL-terminated.
        let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, mode) };
        if fd >= 0 {
            // SAFETY: `fd` was just opened and nothing else owns it.
            return Ok(unsafe { File::from_raw_fd(fd) });
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINTR) {
            return Err(error);
        }
    }
}

/// A failed open, told apart by whether the path is of a kind that is never opened.
fn refused(path: &Path, error: io::Error) -> DefaultError {
    match error.raw_os_error() {
        Some(libc::ELOOP | libc::EISDIR | libc::ENXIO) => DefaultError::UnsafePath(path.to_owned()),
        _ => DefaultError::Io(path.to_owned(), error),
    }
}

fn unlink_at(dir: &File, name: &CStr) -> io::Result<()> {
    // SAFETY: `dir` is open and `name` is NUL-terminated.
    check(unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) })
}

/// Removes every regular file with a temporary's reserved name. Only a lock holder writes one, so
/// any found is abandoned.
fn sweep(dir: &File) -> io::Result<()> {
    for name in names(dir)? {
        let is_temporary = name
            .to_bytes()
            .strip_prefix(TEMPORARY.as_bytes())
            .is_some_and(|pid| !pid.is_empty() && pid.iter().all(u8::is_ascii_digit));
        if !is_temporary {
            continue;
        }
        // SAFETY: an all-zero `stat` is a valid value for `fstatat` to overwrite.
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `dir` is open, `name` is NUL-terminated and `stat` is writable.
        check(unsafe {
            libc::fstatat(
                dir.as_raw_fd(),
                name.as_ptr(),
                &mut stat,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        })?;
        if stat.st_mode & libc::S_IFMT == libc::S_IFREG {
            unlink_at(dir, &name)?;
        }
    }
    Ok(())
}

/// The names in `dir`, read through a descriptor of its own.
fn names(dir: &File) -> io::Result<Vec<CString>> {
    let listed = open_at(dir, c".", libc::O_RDONLY | libc::O_DIRECTORY)?.into_raw_fd();
    // SAFETY: `listed` is an open directory descriptor that the stream takes over.
    let stream = unsafe { libc::fdopendir(listed) };
    if stream.is_null() {
        let error = io::Error::last_os_error();
        // SAFETY: the stream was not created, so `listed` is still this function's to close.
        unsafe { libc::close(listed) };
        return Err(error);
    }
    let mut names = Vec::new();
    loop {
        // SAFETY: `stream` is open and used by this thread alone. A read error ends the listing
        // early, which only leaves a temporary for a later holder.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            break;
        }
        // SAFETY: `d_name` is NUL-terminated and valid until the next `readdir`.
        names.push(unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_owned());
    }
    // SAFETY: `stream` is open and not used again.
    unsafe { libc::closedir(stream) };
    Ok(names)
}

fn name(text: &str) -> CString {
    CString::new(std::ffi::OsStr::new(text).as_bytes()).expect("a fixed name holds no NUL")
}

fn check(result: libc::c_int) -> io::Result<()> {
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::os::unix::fs::symlink;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;
    use crate::test_gate::leasing;

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    fn set(text: &str, role: Role) -> String {
        edit(text, role, Some(&version("9.0.0"))).unwrap()
    }

    fn clear(text: &str, role: Role) -> String {
        edit(text, role, None).unwrap()
    }

    /// The output reparses under the selection grammar and holds what was asked.
    fn reread(text: &str, role: Role) -> Option<Version> {
        let home = Path::new("/xdg");
        let view = ViewFiles::with_user_file(&HostFiles, home, Some(text.into()));
        Search::new(&view, role)
            .user_default(home)
            .unwrap()
            .map(|(version, _)| version)
    }

    #[test]
    fn set_and_clear_edit_only_the_key_in_a_standard_table() {
        let before = "# mine\ntheme = \"dark\"\n\n[versions]\n# pinned\nworkspace = \"1.0.0\" # why\nhub = \"2.0.0\"\n\n[other]\nhub = 1\n";
        let after = set(before, Role::Workspace);
        assert_eq!(
            after,
            "# mine\ntheme = \"dark\"\n\n[versions]\n# pinned\nworkspace = \"9.0.0\" # why\nhub = \"2.0.0\"\n\n[other]\nhub = 1\n"
        );
        assert_eq!(reread(&after, Role::Workspace), Some(version("9.0.0")));
        let cleared = clear(before, Role::Workspace);
        assert_eq!(
            cleared,
            "# mine\ntheme = \"dark\"\n\n[versions]\n# pinned\nhub = \"2.0.0\"\n\n[other]\nhub = 1\n"
        );
        assert_eq!(reread(&cleared, Role::Workspace), None);
        assert_eq!(reread(&cleared, Role::Hub), Some(version("2.0.0")));
        assert_eq!(
            set(before, Role::Runner),
            "# mine\ntheme = \"dark\"\n\n[versions]\n# pinned\nworkspace = \"1.0.0\" # why\nhub = \"2.0.0\"\nrunner = \"9.0.0\"\n\n[other]\nhub = 1\n"
        );
    }

    #[test]
    fn set_and_clear_edit_only_the_key_in_dotted_form() {
        let before =
            "# head\nversions.workspace = \"1.0.0\" # why\nversions.hub = \"2.0.0\"\nkeep = true\n";
        let after = set(before, Role::Workspace);
        assert_eq!(
            after,
            "# head\nversions.workspace = \"9.0.0\" # why\nversions.hub = \"2.0.0\"\nkeep = true\n"
        );
        assert_eq!(reread(&after, Role::Workspace), Some(version("9.0.0")));
        assert_eq!(
            clear(before, Role::Workspace),
            "# head\nversions.hub = \"2.0.0\"\nkeep = true\n"
        );
        let added = set(before, Role::Runner);
        assert_eq!(
            added,
            "# head\nversions.workspace = \"1.0.0\" # why\nversions.hub = \"2.0.0\"\nversions.runner = \"9.0.0\"\nkeep = true\n"
        );
        assert_eq!(reread(&added, Role::Runner), Some(version("9.0.0")));
    }

    #[test]
    fn set_and_clear_edit_only_the_key_in_an_inline_table() {
        let before =
            "# head\nversions = { workspace = \"1.0.0\", hub = \"2.0.0\" } # tail\nkeep = true\n";
        assert_eq!(
            set(before, Role::Workspace),
            "# head\nversions = { workspace = \"9.0.0\", hub = \"2.0.0\" } # tail\nkeep = true\n"
        );
        assert_eq!(
            clear(before, Role::Workspace),
            "# head\nversions = { hub = \"2.0.0\" } # tail\nkeep = true\n"
        );
        let added = set(before, Role::Runner);
        assert_eq!(
            added,
            "# head\nversions = { workspace = \"1.0.0\", hub = \"2.0.0\", runner = \"9.0.0\" } # tail\nkeep = true\n"
        );
        assert_eq!(reread(&added, Role::Runner), Some(version("9.0.0")));
    }

    #[test]
    fn a_multi_line_inline_table_keeps_the_comments_outside_the_key() {
        for comma in [",", ""] {
            let before = format!(
                "versions = {{\n  # about runner\n  runner = \"1.0.0\", # beside runner\n  # about hub\n  hub = \"2.0.0\"{comma}\n}}\n"
            );
            assert_eq!(
                clear(&before, Role::Hub),
                format!(
                    "versions = {{\n  # about runner\n  runner = \"1.0.0\"{comma} # beside runner\n  # about hub\n}}\n"
                )
            );
            assert_eq!(
                clear(&before, Role::Runner),
                format!(
                    "versions = {{\n  # about runner\n  # about hub\n  hub = \"2.0.0\"{comma}\n}}\n"
                )
            );
            let added = set(&before, Role::Workspace);
            assert_eq!(
                added,
                format!(
                    "versions = {{\n  # about runner\n  runner = \"1.0.0\", # beside runner\n  # about hub\n  hub = \"2.0.0\",\n  workspace = \"9.0.0\"{comma}\n}}\n"
                )
            );
            assert_eq!(reread(&added, Role::Workspace), Some(version("9.0.0")));
            assert_eq!(set(&before, Role::Hub), before.replace("2.0.0", "9.0.0"));
        }
    }

    #[test]
    fn inline_entries_are_added_and_removed_at_every_position() {
        for (before, cleared) in [
            ("versions = { hub = \"1.0.0\" }\n", "versions = { }\n"),
            (
                "versions = { runner = \"1.0.0\", hub = \"2.0.0\" }\n",
                "versions = { runner = \"1.0.0\" }\n",
            ),
            (
                "versions = { runner = \"1.0.0\", hub = \"2.0.0\", workspace = \"3.0.0\" }\n",
                "versions = { runner = \"1.0.0\", workspace = \"3.0.0\" }\n",
            ),
            (
                "versions = {\n  runner = \"1.0.0\", hub = \"2.0.0\" # both\n}\n",
                "versions = {\n  runner = \"1.0.0\" # both\n}\n",
            ),
        ] {
            let after = clear(before, Role::Hub);
            assert_eq!(after, cleared);
            assert_eq!(reread(&after, Role::Hub), None);
        }
        for (before, added) in [
            ("versions = {}\n", "versions = { hub = \"9.0.0\" }\n"),
            (
                "versions = {\n  # none yet\n}\n",
                "versions = {\n  # none yet\n  hub = \"9.0.0\"\n}\n",
            ),
            (
                "versions = { runner = \"1.0.0\", }\n",
                "versions = { runner = \"1.0.0\", hub = \"9.0.0\", }\n",
            ),
        ] {
            let after = set(before, Role::Hub);
            assert_eq!(after, added);
            assert_eq!(reread(&after, Role::Hub), Some(version("9.0.0")));
        }
    }

    #[test]
    fn set_adds_the_table_and_clear_of_the_last_key_keeps_the_file_valid() {
        assert_eq!(set("", Role::Hub), "[versions]\nhub = \"9.0.0\"\n");
        let added = set("theme = 1\n", Role::Hub);
        assert_eq!(added, "theme = 1\n\n[versions]\nhub = \"9.0.0\"\n");
        assert_eq!(
            clear("[versions]\nhub = \"9.0.0\"", Role::Hub),
            "[versions]\n"
        );
        assert_eq!(clear("versions.hub = \"9.0.0\"\n", Role::Hub), "");
    }

    #[test]
    fn interleaved_dotted_keys_keep_every_other_line_in_place() {
        let before = "versions.hub = \"1.0.0\"\n# c\nkeep = true\nversions.workspace = \"2.0.0\"\nlast = 1\n";
        assert_eq!(set(before, Role::Hub), before.replace("1.0.0", "9.0.0"));
        let added = set(before, Role::Runner);
        assert_eq!(
            added,
            "versions.hub = \"1.0.0\"\n# c\nkeep = true\nversions.workspace = \"2.0.0\"\nversions.runner = \"9.0.0\"\nlast = 1\n"
        );
        assert_eq!(reread(&added, Role::Runner), Some(version("9.0.0")));
    }

    #[test]
    fn a_key_is_added_to_a_table_without_entries_or_a_header() {
        for (before, expected) in [
            (
                "[versions] # mine\n\n[other]\n",
                "[versions] # mine\nhub = \"9.0.0\"\n\n[other]\n",
            ),
            ("[versions]", "[versions]\nhub = \"9.0.0\"\n"),
            (
                "[versions.extra]\na = 1\n",
                "[versions.extra]\na = 1\n\n[versions]\nhub = \"9.0.0\"\n",
            ),
            ("# only", "# only\n\n[versions]\nhub = \"9.0.0\"\n"),
        ] {
            let after = set(before, Role::Hub);
            assert_eq!(after, expected);
            assert_eq!(reread(&after, Role::Hub), Some(version("9.0.0")));
        }
    }

    #[test]
    fn crlf_endings_are_kept_and_a_byte_order_mark_is_dropped() {
        assert_eq!(
            set("versions = {\r\n  runner = \"1.0.0\",\r\n}\r\n", Role::Hub),
            "versions = {\r\n  runner = \"1.0.0\",\r\n  hub = \"9.0.0\",\r\n}\r\n"
        );
        assert_eq!(
            set("\u{feff}[versions]\r\nrunner = \"1.0.0\"\r\n", Role::Hub),
            "[versions]\r\nrunner = \"1.0.0\"\r\nhub = \"9.0.0\"\r\n"
        );
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Step {
        SyncFile,
        Rename,
        SyncDir,
    }

    type Hook = Box<dyn Fn()>;

    /// Fails one step, or runs a hook around one, and otherwise behaves as the host does.
    #[derive(Default)]
    struct Probe {
        fail: Option<Step>,
        /// The name the last rename was asked to move.
        temporary: Rc<RefCell<Option<String>>>,
        during_sync: RefCell<Option<Hook>>,
        before_rename: RefCell<Option<Hook>>,
        after_rename: RefCell<Option<Hook>>,
    }

    impl Probe {
        fn run(hook: &RefCell<Option<Hook>>) {
            if let Some(hook) = hook.borrow().as_ref() {
                hook();
            }
        }

        fn step(&self, step: Step) -> io::Result<()> {
            if self.fail == Some(step) {
                return Err(io::Error::other("injected"));
            }
            Ok(())
        }
    }

    impl Commit for Probe {
        fn sync_file(&self, file: &File) -> io::Result<()> {
            Self::run(&self.during_sync);
            self.step(Step::SyncFile)?;
            HostCommit.sync_file(file)
        }

        fn rename(&self, dir: &File, from: &CStr, to: &CStr) -> io::Result<()> {
            *self.temporary.borrow_mut() = Some(from.to_str().unwrap().to_owned());
            Self::run(&self.before_rename);
            self.step(Step::Rename)?;
            HostCommit.rename(dir, from, to)?;
            Self::run(&self.after_rename);
            Ok(())
        }

        fn sync_dir(&self, dir: &File) -> io::Result<()> {
            self.step(Step::SyncDir)?;
            HostCommit.sync_dir(dir)
        }
    }

    const ORIGINAL: &str = "[versions]\nhub = \"1.0.0\"\n";
    const EDITED: &str = "[versions]\nhub = \"9.0.0\"\n";

    fn home(content: Option<&str>) -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join(USER_CONFIG_DIR)).unwrap();
        if let Some(content) = content {
            fs::write(home.path().join("winter/config.toml"), content).unwrap();
        }
        home
    }

    fn store(
        home: &Path,
        probe: Probe,
        expected: Option<&str>,
    ) -> Result<Publication, DefaultError> {
        HostUserDefaults::with_commit(Limits::DEFAULT, Rc::new(probe))
            .lock(home, &home.join("cache"))?
            .store(
                Role::Hub,
                expected.map(version).as_ref(),
                Some(&version("9.0.0")),
            )
    }

    fn config(home: &Path) -> String {
        fs::read_to_string(home.join("winter/config.toml")).unwrap()
    }

    fn listing(home: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(home.join(USER_CONFIG_DIR))
            .unwrap()
            .map(|item| item.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_failure_through_the_rename_keeps_the_original_and_leaves_no_temporary() {
        let _gate = leasing();
        for step in [Step::SyncFile, Step::Rename] {
            let home = home(Some(ORIGINAL));
            let probe = Probe {
                fail: Some(step),
                ..Probe::default()
            };
            let error = store(home.path(), probe, Some("1.0.0")).unwrap_err();
            assert!(matches!(error, DefaultError::Io(..)), "{error:?}");
            assert_eq!(config(home.path()), ORIGINAL);
            assert_eq!(listing(home.path()), [USER_CONFIG_FILE]);
        }
    }

    #[test]
    fn a_parent_sync_failure_commits_with_a_warning() {
        let _gate = leasing();
        let home = home(Some(ORIGINAL));
        let probe = Probe {
            fail: Some(Step::SyncDir),
            ..Probe::default()
        };
        let outcome = store(home.path(), probe, Some("1.0.0")).unwrap();
        assert!(
            matches!(&outcome, Publication::CommittedWithWarning(path, _)
                if *path == home.path().join("winter/config.toml")),
            "{outcome:?}"
        );
        assert_eq!(config(home.path()), EDITED);
    }

    #[test]
    fn a_file_changed_or_created_before_the_rename_is_stale_and_kept() {
        let _gate = leasing();
        for (before, expected) in [(Some(ORIGINAL), Some("1.0.0")), (None, None)] {
            let home = home(before);
            let path = home.path().join("winter/config.toml");
            let probe = Probe::default();
            *probe.during_sync.borrow_mut() = Some(Box::new(move || {
                fs::write(&path, "external = 1\n").unwrap();
            }));
            let error = store(home.path(), probe, expected).unwrap_err();
            assert!(matches!(error, DefaultError::Stale), "{error:?}");
            assert_eq!(config(home.path()), "external = 1\n");
            assert_eq!(listing(home.path()), [USER_CONFIG_FILE]);
        }
    }

    #[test]
    fn a_replacement_with_the_same_bytes_is_stale() {
        let _gate = leasing();
        let home = home(Some(ORIGINAL));
        let path = home.path().join("winter/config.toml");
        let other = home.path().join("other");
        let probe = Probe::default();
        *probe.during_sync.borrow_mut() = Some(Box::new(move || {
            fs::write(&other, ORIGINAL).unwrap();
            fs::rename(&other, &path).unwrap();
        }));
        let error = store(home.path(), probe, Some("1.0.0")).unwrap_err();
        assert!(matches!(error, DefaultError::Stale), "{error:?}");
    }

    #[test]
    fn barriers_hold_the_publication_before_and_after_the_rename() {
        let _gate = leasing();
        let home = home(Some(ORIGINAL));
        let path = home.path().to_owned();
        let (arrived, arrivals) = mpsc::channel::<()>();
        let (release, releases) = mpsc::channel::<()>();
        let writer = thread::spawn(move || {
            let releases = Rc::new(releases);
            let barrier = |arrived: mpsc::Sender<()>, releases: Rc<mpsc::Receiver<()>>| -> Hook {
                Box::new(move || {
                    arrived.send(()).unwrap();
                    releases.recv_timeout(Duration::from_secs(10)).unwrap();
                })
            };
            let probe = Probe::default();
            *probe.before_rename.borrow_mut() =
                Some(barrier(arrived.clone(), Rc::clone(&releases)));
            *probe.after_rename.borrow_mut() = Some(barrier(arrived, releases));
            store(&path, probe, Some("1.0.0")).unwrap();
        });
        for seen in [ORIGINAL, EDITED] {
            arrivals.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(config(home.path()), seen);
            release.send(()).unwrap();
        }
        writer.join().unwrap();
    }

    const INTERRUPTED_ORIGINAL: &str =
        "# retained\ntheme = \"dark\"\n[versions]\nhub = \"1.0.0\" # pinned\nrunner = \"2.0.0\"\n";
    const INTERRUPTED_EDITED: &str =
        "# retained\ntheme = \"dark\"\n[versions]\nhub = \"9.0.0\" # pinned\nrunner = \"2.0.0\"\n";
    const CHILD_HOME: &str = "WINTER_DEFAULTS_INTERRUPT_HOME";
    const CHILD_BOUNDARY: &str = "WINTER_DEFAULTS_INTERRUPT_BOUNDARY";

    struct OwnedChild(Child);

    impl Drop for OwnedChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn interruption_child() {
        let Some(home) = std::env::var_os(CHILD_HOME) else {
            return;
        };
        let home = PathBuf::from(home);
        let boundary = std::env::var(CHILD_BOUNDARY).unwrap();
        let barrier: Hook = Box::new(move || {
            let mut stream = UnixStream::connect(home.join("barrier.sock")).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(15)))
                .unwrap();
            stream.write_all(b"ready").unwrap();
            let mut byte = [0];
            // The parent kills this process while it is blocked at the commit boundary.
            stream.read_exact(&mut byte).unwrap();
        });
        let probe = Probe::default();
        if boundary == "before" {
            *probe.before_rename.borrow_mut() = Some(barrier);
        } else {
            assert_eq!(boundary, "after");
            *probe.after_rename.borrow_mut() = Some(barrier);
        }
        store(
            Path::new(&std::env::var_os(CHILD_HOME).unwrap()),
            probe,
            Some("1.0.0"),
        )
        .unwrap();
        panic!("parent released the interruption barrier");
    }

    #[test]
    fn killed_publication_recovers_at_each_rename_boundary() {
        let _gate = crate::test_gate::spawning();
        for boundary in ["before", "after"] {
            let home = home(Some(INTERRUPTED_ORIGINAL));
            let listener = UnixListener::bind(home.path().join("barrier.sock")).unwrap();
            listener.set_nonblocking(true).unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    &format!("{module}::interruption_child"),
                    "--test-threads=1",
                ])
                .env_clear()
                .env(CHILD_HOME, home.path())
                .env(CHILD_BOUNDARY, boundary)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let mut child = OwnedChild(child);
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        assert!(
                            child.0.try_wait().unwrap().is_none(),
                            "child exited before barrier"
                        );
                        assert!(Instant::now() < deadline, "child did not reach barrier");
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("barrier accept: {error}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut ready = [0; 5];
            stream.read_exact(&mut ready).unwrap();
            assert_eq!(&ready, b"ready");
            let temporary = home
                .path()
                .join(USER_CONFIG_DIR)
                .join(format!("{TEMPORARY}{}", child.0.id()));
            let expected = if boundary == "before" {
                INTERRUPTED_ORIGINAL
            } else {
                INTERRUPTED_EDITED
            };
            assert_eq!(config(home.path()), expected);
            assert_eq!(temporary.exists(), boundary == "before");
            if boundary == "before" {
                assert_eq!(fs::read(&temporary).unwrap(), INTERRUPTED_EDITED.as_bytes());
            }
            child.0.kill().unwrap();
            assert_eq!(child.0.wait().unwrap().signal(), Some(libc::SIGKILL));
            assert_eq!(config(home.path()), expected);
            assert_eq!(temporary.exists(), boundary == "before");
            let defaults = HostUserDefaults::new(Limits::DEFAULT);
            let holder = defaults
                .lock(home.path(), &home.path().join("cache"))
                .unwrap();
            assert_eq!(holder.read().unwrap().unwrap(), expected.as_bytes());
            assert!(!temporary.exists());
            drop(holder);
            let holder = defaults
                .lock(home.path(), &home.path().join("cache"))
                .unwrap();
            assert_eq!(holder.read().unwrap().unwrap(), expected.as_bytes());
        }
    }

    #[test]
    fn the_next_holder_removes_only_abandoned_temporaries() {
        let _gate = leasing();
        let home = home(Some(ORIGINAL));
        let dir = home.path().join(USER_CONFIG_DIR);
        let kept = [
            ".config.toml.tmp-",
            ".config.toml.tmp-12x",
            ".config.toml.swp",
            ".hidden",
        ];
        for name in kept.iter().chain([&".config.toml.tmp-4242"]) {
            fs::write(dir.join(name), "dead").unwrap();
        }
        fs::create_dir(dir.join(".config.toml.tmp-7")).unwrap();
        symlink("config.toml", dir.join(".config.toml.tmp-8")).unwrap();
        HostUserDefaults::new(Limits::DEFAULT)
            .lock(home.path(), &home.path().join("cache"))
            .unwrap();
        let mut expected: Vec<&str> = kept.to_vec();
        expected.extend([".config.toml.tmp-7", ".config.toml.tmp-8", USER_CONFIG_FILE]);
        expected.sort_unstable();
        assert_eq!(listing(home.path()), expected);
    }

    #[test]
    fn the_sweep_removes_what_the_writer_names_its_temporary() {
        let _gate = leasing();
        let home = home(Some(ORIGINAL));
        let probe = Probe::default();
        let temporary = Rc::clone(&probe.temporary);
        store(home.path(), probe, Some("1.0.0")).unwrap();
        let path = home
            .path()
            .join(USER_CONFIG_DIR)
            .join(temporary.borrow().as_deref().unwrap());
        fs::write(&path, "left by a crash").unwrap();
        HostUserDefaults::new(Limits::DEFAULT)
            .lock(home.path(), &home.path().join("cache"))
            .unwrap();
        assert!(!path.exists());
    }
}
