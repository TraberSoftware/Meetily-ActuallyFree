//! All paths and filenames are native-owned. No IPC command accepts a directory,
//! basename, extension or overwrite flag from the renderer.
#[cfg(test)]
use super::tests::{pause_at, Pause, Stage};
use super::{Error, Format, Result};
use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;
use uuid::Uuid;
#[cfg(windows)]
use {
    std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    },
};

pub(super) const MAX_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Serialize, Deserialize, Eq, PartialEq)]
pub(super) struct Directory {
    path: PathBuf,
    identity: [u64; 2],
}

#[cfg(unix)]
fn identity(file: &File) -> io::Result<[u64; 2]> {
    use std::os::unix::fs::MetadataExt;
    let metadata = file.metadata()?;
    Ok([metadata.dev(), metadata.ino()])
}

#[cfg(windows)]
fn identity(file: &File) -> io::Result<[u64; 2]> {
    // Windows may reuse creation times when a path is replaced. File index
    // and volume ID identify the actual object. The std accessors are unstable.
    let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
    // SAFETY: `file` keeps the handle live; the API initializes the output on success.
    let info = unsafe {
        if GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) == 0 {
            return Err(io::Error::last_os_error());
        }
        info.assume_init()
    };
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok([u64::from(info.dwVolumeSerialNumber), index])
}

fn open_root(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    options.read(true);
    #[cfg(windows)]
    // An open root without FILE_SHARE_DELETE prevents replacement during staging.
    options
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    let root = options.open(path).map_err(|_| Error::Folder)?;
    if !root.metadata().is_ok_and(|m| m.is_dir()) {
        return Err(Error::Folder);
    }
    Ok(root)
}

impl Directory {
    pub(super) fn picked(path: &Path) -> Result<Self> {
        if !path.is_absolute() {
            return Err(Error::Folder);
        }
        let path = path.canonicalize().map_err(|_| Error::Folder)?;
        if path.to_str().is_none() {
            return Err(Error::Folder);
        }
        let identity = identity(&open_root(&path)?).map_err(|_| Error::Folder)?;
        Ok(Self { path, identity })
    }

    pub(super) fn display(&self) -> String {
        let path = self.path.to_string_lossy();
        #[cfg(windows)]
        if let Some(rest) = path.strip_prefix(r"\\?\") {
            return rest
                .strip_prefix("UNC\\")
                .map(|unc| format!(r"\\{unc}"))
                .unwrap_or_else(|| rest.to_string());
        }
        path.into_owned()
    }

    pub(super) fn verify(&self) -> Result<File> {
        // Never recreate a disconnected drive's path or follow a replacement
        // symlink/junction. Compare the canonical destination chosen by the user.
        let root = open_root(&self.path)?;
        if self.path.canonicalize().map_err(|_| Error::Folder)? != self.path
            || identity(&root).map_err(|_| Error::Folder)? != self.identity
        {
            return Err(Error::Folder);
        }
        Ok(root)
    }

    pub(super) fn key(&self) -> String {
        format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(self).expect("UTF-8 directory"))
        )
    }

    fn grant_path(data: &Path, id: Uuid) -> PathBuf {
        data.join(format!("auto-export-{id}.json"))
    }

    // A copied SQLite file cannot authorize writes by supplying its own path.
    // Grant files contain only the chosen root and its local identity.
    pub(super) fn grant(&self, data: &Path, id: Uuid) -> Result<()> {
        let _root = self.verify()?;
        // Probe only on explicit opt-in. Browsing or cancelling writes nothing.
        stage(&self.path)?.close().map_err(|_| Error::Write)?;
        let mut file = NamedTempFile::new_in(data).map_err(|_| Error::Settings)?;
        serde_json::to_writer(&mut file, self).map_err(|_| Error::Settings)?;
        file.as_file().sync_all().map_err(|_| Error::Settings)?;
        file.persist_noclobber(Self::grant_path(data, id))
            .map_err(|_| Error::Settings)?;
        Ok(())
    }

    pub(super) fn load(data: &Path, id: &str) -> Result<Self> {
        let path = Self::grant_path(data, id.parse().map_err(|_| Error::Folder)?);
        let meta = path.symlink_metadata().map_err(|_| Error::Folder)?;
        if !meta.is_file() || meta.len() > 64 * 1024 {
            return Err(Error::Folder);
        }
        serde_json::from_reader(File::open(path).map_err(|_| Error::Folder)?)
            .map_err(|_| Error::Folder)
    }

    pub(super) fn revoke(data: &Path, id: &str) {
        if let Ok(id) = id.parse() {
            let _ = fs::remove_file(Self::grant_path(data, id));
        }
    }
}

// Keep enough room for a long multibyte title, the stable ID and extension
// under the 255-byte component limit. A pattern is text, never a subpath.
fn filename_char(c: char) -> bool {
    c.is_alphanumeric() || " _-()[]".contains(c)
}

pub(super) fn valid_pattern(pattern: &str) -> bool {
    if pattern.trim().is_empty() || pattern.len() > 96 {
        return false;
    }
    let mut tokens = vec!["{date}", "{time}", "{title}", "{id}"];
    let mut parts = pattern.split('{');
    if !parts.next().unwrap_or_default().chars().all(filename_char) {
        return false;
    }
    for part in parts {
        let Some(index) = tokens
            .iter()
            .position(|token| part.starts_with(&token[1..]))
        else {
            return false;
        };
        let length = tokens.swap_remove(index).len() - 1;
        if !part[length..].chars().all(filename_char) {
            return false;
        }
    }
    true
}

fn short_id(meeting_id: &str) -> String {
    let tag = format!("{:x}", Sha256::digest(meeting_id.as_bytes()));
    tag[..12].to_string()
}

fn stem(pattern: &str, title: &str, created_at: DateTime<Utc>, meeting_id: &str) -> Result<String> {
    if !valid_pattern(pattern) {
        return Err(Error::Settings);
    }
    let mut safe = String::new();
    for c in title.trim().chars() {
        if safe.len() + c.len_utf8() > 80 {
            break;
        }
        safe.push(if filename_char(c) { c } else { '_' });
    }
    let local = created_at.with_timezone(&Local);
    let expanded = pattern
        .replace("{date}", &local.format("%Y-%m-%d").to_string())
        .replace("{time}", &local.format("%H-%M-%S").to_string())
        .replace("{title}", if safe.is_empty() { "Meeting" } else { &safe })
        .replace("{id}", &short_id(meeting_id));
    Ok(expanded.trim().to_string())
}

#[derive(Clone, sqlx::FromRow)]
pub(super) struct Receipt {
    pub filename: String,
    pub digest: String,
    pub pending_digest: Option<String>,
}

// Include the file ID as well as its bytes. An unrelated replacement at
// the same path can contain identical text, especially a title-only export.
fn receipt_hash(file: &File) -> Result<Sha256> {
    let [volume, index] = identity(file).map_err(|_| Error::Write)?;
    Ok(Sha256::new()
        .chain_update(volume.to_le_bytes())
        .chain_update(index.to_le_bytes()))
}

pub(super) struct Destination {
    pub directory: Directory,
    pub meeting_id: String,
    pub title: String,
    pub created_at: DateTime<Utc>,
    pub format: Format,
    pub pattern: String,
    pub receipt: Option<Receipt>,
    pub regenerate: bool,
    pub backup: bool,
    #[cfg(test)]
    pub pause: Option<Pause>,
}

fn stage(folder: &Path) -> Result<NamedTempFile> {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true).read(true);
    #[cfg(windows)]
    options.share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    tempfile::Builder::new()
        .prefix(".meetily-")
        .rand_bytes(16)
        .make_in(folder, |path| options.open(path))
        .map_err(|_| Error::Write)
}

struct VerifiedFile {
    file: File,
    metadata: Metadata,
    digest: String,
}

fn verify_file(path: &Path, receipt: Option<&Receipt>) -> Result<Option<VerifiedFile>> {
    let metadata = match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Error::Write),
        Ok(metadata) => metadata,
    };
    let receipt = receipt.ok_or(Error::Conflict)?;
    if !metadata.is_file() || metadata.len() > MAX_BYTES as u64 {
        return Err(Error::Conflict);
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    // Decline to race an editor or follow a replacement link.
    options
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    let current = options.open(path).map_err(|_| Error::Write)?;
    if !same_file(path, &current, &metadata) {
        return Err(Error::Conflict);
    }
    let mut hash = receipt_hash(&current)?;
    io::copy(&mut (&current).take(MAX_BYTES as u64 + 1), &mut hash).map_err(|_| Error::Write)?;
    // A crash, lost acknowledgement or an ambiguous OS error can leave either
    // file at this name. Carry forward only the one whose identity AND bytes
    // we actually verified, never a path.
    let observed = format!("{:x}", hash.finalize());
    if observed != receipt.digest && receipt.pending_digest.as_ref() != Some(&observed) {
        return Err(Error::Conflict);
    }
    Ok(Some(VerifiedFile {
        file: current,
        metadata,
        digest: observed,
    }))
}

struct Regeneration {
    old_filename: String,
    old: Option<VerifiedFile>,
    backup: bool,
}

impl Destination {
    fn valid_receipt_filename(&self, filename: &str) -> bool {
        let extension = format!(".{}", self.format.extension());
        let Some(base) = filename.strip_suffix(&extension) else {
            return false;
        };
        let short = short_id(&self.meeting_id);
        let implicit = format!("~{short}");
        let leaf = base.strip_suffix(&implicit).unwrap_or(base);
        (base.ends_with(&implicit) || base.contains(&short))
            && !leaf.is_empty()
            && leaf.len() <= 210
            && leaf.chars().all(filename_char)
    }

    fn filename(&self) -> Result<String> {
        if !valid_pattern(&self.pattern) {
            return Err(Error::Settings);
        }
        let short = short_id(&self.meeting_id);
        let suffix = if self.pattern.contains("{id}") {
            format!(".{}", self.format.extension())
        } else {
            format!("~{short}.{}", self.format.extension())
        };
        if let Some(receipt) = &self.receipt {
            // Both legacy implicit-ID names and explicit-{id} names are valid
            // receipts. Pattern changes still retain ordinary receipts.
            if !self.valid_receipt_filename(&receipt.filename) {
                return Err(Error::Conflict);
            }
            if !self.regenerate {
                return Ok(receipt.filename.clone());
            }
        }
        let base = stem(
            &self.pattern,
            &self.title,
            self.created_at,
            &self.meeting_id,
        )?;
        for number in 1..=32 {
            let name = if number == 1 {
                format!("{base}{suffix}")
            } else {
                format!("{base} ({number}){suffix}")
            };
            // Regeneration may replace the file named by its old receipt, but
            // no other existing leaf is ever treated as a collision candidate.
            if self.regenerate
                && self
                    .receipt
                    .as_ref()
                    .is_some_and(|receipt| receipt.filename == name)
            {
                return Ok(name);
            }
            match self.directory.path.join(&name).symlink_metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(name),
                Err(_) => return Err(Error::Write),
                Ok(_) => continue,
            }
        }
        Err(Error::Conflict)
    }

    pub(super) fn prepare(self, bytes: Vec<u8>) -> Result<Prepared> {
        if bytes.len() > MAX_BYTES {
            return Err(Error::TooLarge);
        }
        if !self.format.accepts(&bytes) {
            return Err(Error::Render);
        }
        let root = self.directory.verify()?;
        let filename = self.filename()?;
        let path = self.directory.path.join(&filename);
        let mut confirmed = self
            .receipt
            .as_ref()
            .map(|r| r.digest.clone())
            .unwrap_or_default();
        let mut previous = None;
        let mut regeneration = None;
        if self.regenerate {
            let old = if let Some(receipt) = self.receipt.as_ref() {
                let old_path = self.directory.path.join(&receipt.filename);
                let verified = verify_file(&old_path, Some(receipt))?;
                if let Some(file) = &verified {
                    confirmed = file.digest.clone();
                }
                verified
            } else {
                None
            };
            // A different current-pattern target must not appear between the
            // collision probe and publication. The old receipt itself is
            // verified above when both names are the same.
            if self
                .receipt
                .as_ref()
                .map_or(true, |receipt| receipt.filename != filename)
            {
                match path.symlink_metadata() {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(_) => return Err(Error::Write),
                    Ok(_) => return Err(Error::Conflict),
                }
            }
            regeneration = Some(Regeneration {
                old_filename: self
                    .receipt
                    .as_ref()
                    .map(|receipt| receipt.filename.clone())
                    .unwrap_or_else(|| filename.clone()),
                old,
                backup: self.backup,
            });
        } else {
            let verified = verify_file(&path, self.receipt.as_ref())?;
            if let Some(file) = &verified {
                confirmed = file.digest.clone();
            }
            previous = verified.map(|file| (file.file, file.metadata));
        }
        let mut file = stage(&self.directory.path)?;
        file.write_all(&bytes).map_err(|_| Error::Write)?;
        #[cfg(test)]
        pause_at(&self.pause, Stage::Sync);
        file.as_file().sync_all().map_err(|_| Error::Write)?;
        let staged = file.as_file().metadata().map_err(|_| Error::Write)?;
        if staged.len() != bytes.len() as u64 {
            return Err(Error::Write);
        }
        let digest = format!(
            "{:x}",
            receipt_hash(file.as_file())?.chain_update(bytes).finalize()
        );
        let previous_receipt = self.receipt.clone();
        Ok(Prepared {
            receipt: Publication {
                meeting_id: self.meeting_id,
                directory_key: self.directory.key(),
                format: self.format,
                filename,
                previous_receipt,
                confirmed,
                digest,
            },
            directory: self.directory,
            previous,
            regeneration,
            staged,
            file,
            _root: root,
            #[cfg(test)]
            pause: self.pause,
        })
    }
}

/// Only this metadata crosses the database boundary. In particular, dropping a
/// staged file or closing a handle can itself wait on the destination.
#[derive(Clone)]
pub(super) struct Publication {
    pub meeting_id: String,
    pub directory_key: String,
    pub format: Format,
    pub filename: String,
    pub previous_receipt: Option<Receipt>,
    pub confirmed: String,
    pub digest: String,
}

pub(super) struct Prepared {
    pub receipt: Publication,
    directory: Directory,
    previous: Option<(File, Metadata)>,
    regeneration: Option<Regeneration>,
    staged: Metadata,
    file: NamedTempFile,
    _root: File,
    #[cfg(test)]
    pause: Option<Pause>,
}

fn same_file(path: &Path, held: &File, expected: &Metadata) -> bool {
    let Ok(now) = path.symlink_metadata() else {
        return false;
    };
    if !now.is_file()
        || now.len() != expected.len()
        || now.modified().ok() != expected.modified().ok()
    {
        return false;
    }
    let Ok(id) = identity(held) else { return false };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        [now.dev(), now.ino()] == id
            && now.ctime() == expected.ctime()
            && now.ctime_nsec() == expected.ctime_nsec()
    }
    #[cfg(windows)]
    {
        OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .and_then(|f| identity(&f))
            .is_ok_and(|current| current == id)
    }
}

fn backup_directory(directory: &Directory) -> Result<PathBuf> {
    let timestamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    for number in 1..=32 {
        let suffix = if number == 1 {
            String::new()
        } else {
            format!("-{number}")
        };
        let path = directory
            .path
            .join(format!("meetily-backup-{timestamp}{suffix}"));
        match fs::create_dir(&path) {
            Ok(()) => {
                let metadata = path.symlink_metadata().map_err(|_| Error::Write)?;
                if !metadata.is_dir() || metadata.file_type().is_symlink() {
                    return Err(Error::Conflict);
                }
                // Keep the new directory open through the first check. As with
                // the export root, a replacement link is never followed.
                let _root = open_root(&path)?;
                return Ok(path);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => return Err(Error::Write),
        }
    }
    Err(Error::Conflict)
}

fn move_verified(old_path: &Path, old: VerifiedFile, destination: &Path) -> Result<()> {
    if !same_file(old_path, &old.file, &old.metadata) {
        return Err(Error::Conflict);
    }
    // Release our handle before linking so Windows does not reject the move
    // because of our own sharing mode. The fresh checks below close the race.
    drop(old.file);
    // hard_link is no-clobber on every supported platform and keeps the old
    // identity available for verification before the source leaf is removed.
    // It requires hard-link support in the export filesystem (notably unavailable
    // on some FAT/network shares). There is no safe copy+rename fallback because
    // copying changes the identity covered by the receipt digest; unsupported
    // folders therefore fail closed instead of weakening no-clobber checks.
    fs::hard_link(old_path, destination).map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            Error::Conflict
        } else {
            Error::Write
        }
    })?;
    let receipt = Receipt {
        filename: destination
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        digest: old.digest.clone(),
        pending_digest: None,
    };
    let backup = verify_file(destination, Some(&receipt))?.ok_or(Error::Conflict)?;
    // Linking can update the inode ctime on Unix. Verify the source afresh by
    // identity and bytes instead of treating that expected metadata change as
    // an external edit.
    let source = verify_file(old_path, Some(&receipt))?.ok_or(Error::Conflict)?;
    drop(source);
    drop(backup);
    remove_verified(old_path, &old.digest)
}

fn remove_verified(path: &Path, digest: &str) -> Result<()> {
    let receipt = Receipt {
        filename: path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        digest: digest.to_owned(),
        pending_digest: None,
    };
    let verified = verify_file(path, Some(&receipt))?.ok_or(Error::Conflict)?;
    drop(verified);
    fs::remove_file(path).map_err(|_| Error::Write)
}

fn restore_verified(temporary: &Path, original: &Path, digest: &str) -> bool {
    // Best-effort recovery after a failed new-file rename. If the original
    // name has been reused, leave the verified temporary file rather than
    // overwriting or deleting anything. The caller keeps the pending receipt
    // when restoration cannot be proven.
    let receipt = Receipt {
        filename: temporary
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        digest: digest.to_owned(),
        pending_digest: None,
    };
    if !matches!(verify_file(temporary, Some(&receipt)), Ok(Some(_)))
        || fs::hard_link(temporary, original).is_err()
    {
        return false;
    }
    if !matches!(verify_file(original, Some(&receipt)), Ok(Some(_))) {
        return false;
    }
    let _ = remove_verified(temporary, digest);
    true
}

impl Prepared {
    // Probes may stall just like the rename. Ask for the final go-ahead *after*
    // these checks. No SQL statement, transaction or pool checkout covers I/O.
    #[cfg(test)]
    pub(super) fn publish(self, authorize: impl FnOnce() -> Result<bool>) -> Result<bool> {
        let mut withdraw_on_error = false;
        self.publish_with_withdraw(authorize, &mut withdraw_on_error)
    }

    pub(super) fn publish_with_withdraw(
        self,
        authorize: impl FnOnce() -> Result<bool>,
        withdraw_on_error: &mut bool,
    ) -> Result<bool> {
        if self.regeneration.is_some() {
            return self.publish_regeneration(authorize, withdraw_on_error);
        }
        self.publish_ordinary(authorize)
    }

    fn publish_ordinary(self, authorize: impl FnOnce() -> Result<bool>) -> Result<bool> {
        #[cfg(test)]
        pause_at(&self.pause, Stage::Verify);
        let _root = self.directory.verify()?;
        let target = self.directory.path.join(&self.receipt.filename);
        if !same_file(self.file.path(), self.file.as_file(), &self.staged) {
            return Err(Error::Write);
        }
        if let Some((held, expected)) = &self.previous {
            if !same_file(&target, held, expected) {
                return Err(Error::Conflict);
            }
        }
        if !authorize()? {
            return Ok(false);
        }
        // Point of no return. A later edit schedules a new document; disabling
        // or deleting cannot recall an operation handed to the filesystem.
        #[cfg(test)]
        pause_at(&self.pause, Stage::Issued);
        if let Some((held, _)) = self.previous {
            // Windows MoveFileExW can fail with ACCESS_DENIED even when an
            // existing handle was opened with FILE_SHARE_DELETE.
            drop(held);
            self.file.persist(target).map_err(|_| Error::Write)?;
        } else {
            self.file.persist_noclobber(target).map_err(|e| {
                if e.error.kind() == io::ErrorKind::AlreadyExists {
                    Error::Conflict
                } else {
                    Error::Write
                }
            })?;
        }
        #[cfg(test)]
        pause_at(&self.pause, Stage::Published);
        Ok(true)
    }

    fn publish_regeneration(
        mut self,
        authorize: impl FnOnce() -> Result<bool>,
        withdraw_on_error: &mut bool,
    ) -> Result<bool> {
        #[cfg(test)]
        pause_at(&self.pause, Stage::Verify);
        let _root = self.directory.verify()?;
        let target = self.directory.path.join(&self.receipt.filename);
        if !same_file(self.file.path(), self.file.as_file(), &self.staged) {
            return Err(Error::Write);
        }
        let regeneration = self.regeneration.take().ok_or(Error::Conflict)?;
        let old_path = self.directory.path.join(&regeneration.old_filename);
        // Rehash the old object at the final probe as well as during staging.
        // An external edit, replacement, symlink or disappearance is a conflict,
        // never permission to remove an unverified file.
        let old = if let Some(previous) = regeneration.old {
            let receipt = Receipt {
                filename: regeneration.old_filename.clone(),
                digest: previous.digest,
                pending_digest: None,
            };
            Some(verify_file(&old_path, Some(&receipt))?.ok_or(Error::Conflict)?)
        } else {
            None
        };
        if !authorize()? {
            return Ok(false);
        }
        #[cfg(test)]
        pause_at(&self.pause, Stage::Issued);

        let mut moved = None;
        if let Some(old) = old {
            let (destination, digest) = if regeneration.backup {
                let folder = backup_directory(&self.directory)?;
                let digest = old.digest.clone();
                (folder.join(&regeneration.old_filename), digest)
            } else {
                let digest = old.digest.clone();
                (
                    self.directory
                        .path
                        .join(format!(".meetily-regeneration-{}.tmp", Uuid::new_v4())),
                    digest,
                )
            };
            move_verified(&old_path, old, &destination)?;
            moved = Some((destination, digest));
        }

        let persisted = self.file.persist_noclobber(&target);
        if let Err(error) = persisted {
            // A no-clobber collision cannot have written our target. For other
            // errors, only an absent target proves that withdrawal is safe;
            // an existing matching target may be our already-renamed file.
            let staged_receipt = Receipt {
                filename: self.receipt.filename.clone(),
                digest: self.receipt.digest.clone(),
                pending_digest: None,
            };
            let target_state = verify_file(&target, Some(&staged_receipt));
            let can_withdraw = match (error.error.kind(), target_state) {
                (io::ErrorKind::AlreadyExists, Ok(None))
                | (io::ErrorKind::AlreadyExists, Err(Error::Conflict))
                | (_, Ok(None)) => true,
                _ => false,
            };
            if can_withdraw {
                let restored = if let Some((destination, digest)) = &moved {
                    // The same verified restore works for a timestamped backup
                    // and for the no-backup temporary link. A reused original
                    // path makes hard_link fail and leaves the backup intact.
                    restore_verified(destination, &old_path, digest)
                } else {
                    true
                };
                if restored {
                    *withdraw_on_error = true;
                }
            }
            return Err(if error.error.kind() == io::ErrorKind::AlreadyExists {
                Error::Conflict
            } else {
                Error::Write
            });
        }
        #[cfg(test)]
        pause_at(&self.pause, Stage::Published);
        if !regeneration.backup {
            if let Some((temporary, digest)) = moved {
                remove_verified(&temporary, &digest)?;
            }
        }
        Ok(true)
    }
}
