//! Image files attached to a chat message: which pasted text names image
//! files, which `@path` mention is an image, and the private copy each
//! attached image gets so its `[IMAGE:...]` marker keeps a stable path.
//!
//! Nothing here logs a path or any input text; only counts and error classes.

use std::io::Read as _;
use std::path::{Path, PathBuf};

/// Bytes read from the start of a file to tell its format and dimensions.
/// A JPEG's frame header can sit behind large metadata segments.
const IMAGE_HEADER_BYTES: u64 = 64 * 1024;

#[cfg(feature = "terminal-tui")]
/// A pasted text longer than this (in characters) is never read as paths.
const MAX_PASTED_PATHS_CHARS: usize = 4096;

#[cfg(feature = "terminal-tui")]
/// Longest shown file name in a chip label, in characters.
const MAX_DISPLAY_NAME_CHARS: usize = 80;

#[cfg(feature = "terminal-tui")]
/// Longest file-name part of a stored copy, in bytes (ASCII).
const MAX_STORED_NAME_BYTES: usize = 64;

/// Image formats a chat message can attach (by magic bytes).
const ATTACHABLE_FORMATS: &[&str] = &["png", "jpeg", "gif", "webp"];

/// An image ready to be put in the input box as a chip: what the chip shows
/// and the stored copy its marker names. Any source (a pasted path, later the
/// clipboard) produces one through [`AttachmentStore::store`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedImage {
    /// The original file name, safe to show and to send as text.
    pub(crate) display_name: String,
    /// Width and height from the file header; `None` when not parsed (webp).
    pub(crate) dimensions: Option<(u32, u32)>,
    /// Absolute path of the private copy, as the `[IMAGE:...]` marker names it.
    pub(crate) stored_path: String,
}

/// An opened regular file whose first bytes are an attachable image.
struct ImageFile {
    file: std::fs::File,
    dimensions: Option<(u32, u32)>,
}

/// Open `path` as an attachable image: it resolves to a regular file (never a
/// FIFO or a device, so the input loop cannot hang on it) whose magic bytes
/// are png, jpeg, gif or webp. Returns the canonical path and the open file,
/// positioned at its start.
fn open_image_file(path: &Path) -> Option<(PathBuf, ImageFile)> {
    use std::io::Seek as _;

    let canonical = path.canonicalize().ok()?;
    if !std::fs::symlink_metadata(&canonical).ok()?.is_file() {
        return None;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let mut file = options.open(&canonical).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut header = Vec::new();
    (&mut file).take(IMAGE_HEADER_BYTES).read_to_end(&mut header).ok()?;
    let format = crate::tools::image_info::ImageInfoTool::detect_format(&header);
    if !ATTACHABLE_FORMATS.contains(&format) {
        return None;
    }
    let dimensions = crate::tools::image_info::ImageInfoTool::extract_dimensions(&header, format);
    file.seek(std::io::SeekFrom::Start(0)).ok()?;
    Some((canonical, ImageFile { file, dimensions }))
}

/// The absolute path an `@path` mention names when it is an attachable image
/// file, for a `[IMAGE:...]` marker; `None` for anything else, which is then
/// read as text. At Full the mention may name any path; below Full it must
/// resolve inside the workspace, as the file tool requires.
pub(super) fn mentioned_image_path(mention: &str, workspace_dir: &Path, full: bool) -> Option<String> {
    let requested = if full {
        crate::security::path_policy::resolve_full_request_path(workspace_dir, mention).ok()?
    } else {
        workspace_dir.join(mention)
    };
    let (canonical, _image) = open_image_file(&requested)?;
    if !full {
        let workspace = workspace_dir.canonicalize().ok()?;
        if !canonical.starts_with(&workspace) {
            return None;
        }
    }
    marker_safe_path(&canonical)
}

/// `path` as marker text, or `None` when it is not UTF-8 or holds a bracket
/// that would end or open a marker early.
fn marker_safe_path(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    (!text.contains(['[', ']'])).then(|| text.to_string())
}

#[cfg(feature = "terminal-tui")]
/// The paths a pasted text names when it consists only of file paths: 2 to
/// 4096 characters after trimming, split as a shell splits words (quotes and
/// backslash escapes), each word an absolute path, a `~/` path or a
/// `file://` URL. `None` when any word is something else.
fn pasted_paths(text: &str) -> Option<Vec<PathBuf>> {
    let trimmed = text.trim();
    let chars = trimmed.chars().count();
    if !(2..=MAX_PASTED_PATHS_CHARS).contains(&chars) {
        return None;
    }
    let words = shell_words(trimmed)?;
    if words.is_empty() {
        return None;
    }
    words.iter().map(|word| word_as_path(word)).collect()
}

/// A paste that, trimmed, is one line of 2 to 4096 characters, read as one
/// absolute path (or `~/` path or `file://` URL) as it stands, spaces
/// included, without shell splitting.
#[cfg(feature = "terminal-tui")]
fn whole_paste_as_one_path(text: &str) -> Option<PathBuf> {
    let trimmed = text.trim();
    let chars = trimmed.chars().count();
    if !(2..=MAX_PASTED_PATHS_CHARS).contains(&chars) || trimmed.contains(['\n', '\r']) {
        return None;
    }
    word_as_path(trimmed)
}

#[cfg(feature = "terminal-tui")]
fn word_as_path(word: &str) -> Option<PathBuf> {
    let decoded;
    let word = if let Some(rest) = word.strip_prefix("file://") {
        decoded = percent_decode(rest.strip_prefix("localhost").unwrap_or(rest))?;
        decoded.as_str()
    } else {
        word
    };
    let path = crate::config::expand_home(Path::new(word));
    path.is_absolute().then_some(path)
}

#[cfg(feature = "terminal-tui")]
/// `%XX` escapes of a `file://` URL decoded; `None` for a malformed escape or
/// a result that is not UTF-8.
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0usize;
    while let Some(&byte) = bytes.get(idx) {
        if byte == b'%' {
            let hex = text.get(idx.saturating_add(1)..idx.saturating_add(3))?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            idx = idx.saturating_add(3);
        } else {
            out.push(byte);
            idx = idx.saturating_add(1);
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(feature = "terminal-tui")]
/// Words of `text` split as a POSIX shell splits them: white space separates,
/// single quotes keep everything, double quotes keep everything but a
/// backslash before `"`, `\` or `$`, and a backslash outside quotes keeps the
/// next character. `None` for an unclosed quote or a trailing backslash.
fn shell_words(text: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\'' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '\'' => break,
                        other => word.push(other),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => {
                            let next = chars.next()?;
                            if !matches!(next, '"' | '\\' | '$') {
                                word.push('\\');
                            }
                            word.push(next);
                        }
                        other => word.push(other),
                    }
                }
            }
            '\\' => {
                in_word = true;
                word.push(chars.next()?);
            }
            ch if ch.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            other => {
                in_word = true;
                word.push(other);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    Some(words)
}

#[cfg(feature = "terminal-tui")]
/// The original file name as a chip shows it and as the model reads it:
/// control characters removed, media markers inert, at most 80 characters.
fn display_name(path: &Path) -> String {
    let raw = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let visible: String = raw
        .chars()
        .filter(|ch| !ch.is_control())
        .take(MAX_DISPLAY_NAME_CHARS)
        .collect();
    let visible = if visible.is_empty() {
        "image".to_string()
    } else {
        visible
    };
    crate::multimodal::make_media_markers_inert(&visible).into_owned()
}

#[cfg(feature = "terminal-tui")]
/// The file-name part of a stored copy: ASCII letters, digits, `.`, `_` and
/// `-`; everything else becomes `_`.
fn stored_file_name(original: &str) -> String {
    let mut name: String = original
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    name.truncate(MAX_STORED_NAME_BYTES);
    if name.trim_matches(['.', '_']).is_empty() {
        "image".to_string()
    } else {
        name
    }
}

/// Name of the lock file a live chat run holds in its run directory.
#[cfg(feature = "terminal-tui")]
const RUN_LOCK_FILE: &str = ".lock";

/// Name of the run's manifest of copies that entered an admitted message.
#[cfg(feature = "terminal-tui")]
const ADMITTED_MANIFEST_FILE: &str = ".admitted";

/// The private copies of the images this chat run attached:
/// `<state_dir>/chat-attachments/<run_id>/` (directory 0700, files 0600).
///
/// Shared by the TUI input loop, which makes the copies, and the chat's main
/// loop, which notes the copies a message names when that message is
/// admitted as a turn ([`Self::note_admitted`]) and sweeps at chat exit
/// ([`Self::sweep_unsent`]). An admitted copy is kept, because later turns
/// and resumed sessions re-send it from the stored marker; every other copy
/// (a chip deleted from the draft, a draft never sent, a message refused
/// before admission) is deleted at exit, and the run directory with it once
/// no copy is left.
///
/// The run holds an exclusive lock on `<run_dir>/.lock` for its lifetime and
/// writes the admitted copies' names to `<run_dir>/.admitted` before their
/// message is recorded. A run that ended without its sweep (a crash, a kill)
/// is swept by the next chat start of the same state ([`sweep_dead_runs`]).
#[cfg(feature = "terminal-tui")]
pub(super) struct AttachmentStore {
    root: PathBuf,
    run_dir: Option<PathBuf>,
    lock: Option<std::fs::File>,
    created: Vec<PathBuf>,
    admitted: std::collections::HashSet<PathBuf>,
}

#[cfg(feature = "terminal-tui")]
impl AttachmentStore {
    pub(super) fn new(state_dir: &Path) -> Self {
        let root = state_dir.join("chat-attachments");
        crate::media::MediaArtifactOwner::register_trusted_attachment_root(&root);
        Self {
            root,
            run_dir: None,
            lock: None,
            created: Vec::new(),
            admitted: std::collections::HashSet::new(),
        }
    }

    /// The images a pasted text names, each copied into the store, when the
    /// text consists only of paths of attachable image files. `None` (the
    /// paste is then text) when any word is not one, or when a copy fails;
    /// copies made before the failure are removed.
    ///
    /// A paste that is, as a whole, the absolute path of one image file is
    /// that file, even with unescaped spaces in it; several paths must be
    /// separated (quoted, escaped, or one per line).
    pub(super) fn attach_pasted_paths(&mut self, text: &str) -> Option<Vec<PreparedImage>> {
        if let Some(path) = whole_paste_as_one_path(text)
            && open_image_file(&path).is_some()
        {
            return self.attach_paths(&[path]);
        }
        let paths = pasted_paths(text)?;
        self.attach_paths(&paths)
    }

    /// The images at `paths` (absolute), each copied into the store, when
    /// every path is an attachable image file; `None` otherwise, or when a
    /// copy fails (copies made before the failure are removed). Used for
    /// pasted paths and for files copied in a file manager.
    pub(super) fn attach_paths(&mut self, paths: &[PathBuf]) -> Option<Vec<PreparedImage>> {
        if paths.is_empty() {
            return None;
        }
        let mut opened = Vec::with_capacity(paths.len());
        for path in paths {
            let (canonical, image) = open_image_file(path)?;
            opened.push((display_name(path), canonical, image));
        }
        let first_new = self.created.len();
        let mut prepared = Vec::with_capacity(opened.len());
        for (name, canonical, mut image) in opened {
            let original = canonical
                .file_name()
                .map(|file_name| file_name.to_string_lossy().into_owned())
                .unwrap_or_default();
            match self.store(&mut image.file, &original, name, image.dimensions) {
                Ok(image) => prepared.push(image),
                Err(error) => {
                    tracing::warn!(error_kind = ?error.kind(), "chat image attachment copy failed; pasting as text");
                    for path in self.created.drain(first_new..) {
                        let _ = std::fs::remove_file(path);
                    }
                    return None;
                }
            }
        }
        let attached: usize = prepared.len();
        tracing::info!(attached, "chat images attached from file paths");
        Some(prepared)
    }

    /// Copy one image from `source` into the store as `<uuid>-<name>` and
    /// describe it for a chip.
    pub(super) fn store(
        &mut self,
        source: &mut dyn std::io::Read,
        original_name: &str,
        display_name: String,
        dimensions: Option<(u32, u32)>,
    ) -> std::io::Result<PreparedImage> {
        let dir = self.run_dir()?;
        let target = dir.join(format!("{}-{}", uuid::Uuid::new_v4(), stored_file_name(original_name)));
        let stored_path = marker_safe_path(&target).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "attachment path is not marker-safe")
        })?;
        let mut file = create_private_file(&target, false)?;
        self.created.push(target);
        std::io::copy(source, &mut file)?;
        file.sync_all()?;
        Ok(PreparedImage {
            display_name,
            dimensions,
            stored_path,
        })
    }

    /// The run directory, created (0700) on first use, with the run's lock
    /// file created and locked.
    fn run_dir(&mut self) -> std::io::Result<PathBuf> {
        use fs2::FileExt as _;

        if let Some(dir) = &self.run_dir {
            return Ok(dir.clone());
        }
        crate::util::create_private_dir_all(&self.root)?;
        crate::media::MediaArtifactOwner::register_trusted_attachment_root(&self.root);
        let run_id = format!("{}-{}", chrono::Utc::now().format("%Y%m%dT%H%M%SZ"), std::process::id());
        let dir = self.root.join(run_id);
        crate::util::create_private_dir_all(&dir)?;
        let lock = create_private_file(&dir.join(RUN_LOCK_FILE), true)?;
        lock.try_lock_exclusive()?;
        self.lock = Some(lock);
        self.run_dir = Some(dir.clone());
        Ok(dir)
    }

    /// Note the copies the live `[IMAGE:...]` markers of `text` name, as the
    /// message is admitted: they are kept at exit. Their names are written to
    /// the run's manifest first, so a crash after this keeps them too.
    pub(super) fn note_admitted(&mut self, text: &str) {
        if self.created.is_empty() {
            return;
        }
        let mut names = String::new();
        for reference in crate::multimodal::parse_image_markers(text).1 {
            let path = PathBuf::from(reference);
            if self.created.contains(&path) && !self.admitted.contains(&path) {
                if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
                    names.push_str(name);
                    names.push('\n');
                }
                self.admitted.insert(path);
            }
        }
        if names.is_empty() {
            return;
        }
        let Some(dir) = &self.run_dir else {
            return;
        };
        let written = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(dir.join(ADMITTED_MANIFEST_FILE))
            .and_then(|mut manifest| {
                use std::io::Write as _;
                manifest.write_all(names.as_bytes())?;
                manifest.sync_all()
            });
        if let Err(error) = written {
            // The copies stay kept by this run's exit sweep; only a crash
            // before exit would then lose them to the next start's sweep.
            tracing::warn!(error_kind = ?error.kind(), "chat attachment manifest write failed");
        }
    }

    /// Delete every copy of this run that no admitted message names, then the
    /// run's lock, manifest and directory once no copy is left. Idempotent;
    /// run at chat exit and again when the store is dropped.
    pub(super) fn sweep_unsent(&mut self) {
        let mut removed = 0usize;
        let admitted = &self.admitted;
        self.created.retain(|path| {
            if admitted.contains(path) {
                return true;
            }
            if std::fs::remove_file(path).is_ok() {
                removed = removed.saturating_add(1);
            }
            false
        });
        if self.created.is_empty()
            && let Some(dir) = self.run_dir.take()
        {
            self.lock = None;
            let _ = std::fs::remove_file(dir.join(RUN_LOCK_FILE));
            let _ = std::fs::remove_file(dir.join(ADMITTED_MANIFEST_FILE));
            let _ = std::fs::remove_dir(&dir);
        }
        if removed > 0 {
            tracing::info!(removed, "unsent chat image copies deleted");
        }
    }
}

#[cfg(feature = "terminal-tui")]
impl Drop for AttachmentStore {
    fn drop(&mut self) {
        self.sweep_unsent();
    }
}

/// Create `path` owner-only (0600); `reuse` opens an existing file instead of
/// requiring a new one.
#[cfg(feature = "terminal-tui")]
fn create_private_file(path: &Path, reuse: bool) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true);
    if reuse {
        options.create(true).truncate(false);
    } else {
        options.create_new(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)
}

/// Sweep the attachment directories of chat runs of this state that ended
/// without their own sweep (a crash or a kill): a run directory whose lock no
/// live process holds loses every copy its manifest does not list as
/// admitted, and is removed once none is left. A directory without a lock
/// file (written by an older build) is left alone, since which of its
/// copies stored messages name is not known. Run at chat start.
#[cfg(feature = "terminal-tui")]
pub(super) fn sweep_dead_runs(state_dir: &Path) {
    let attachments_root = state_dir.join("chat-attachments");
    crate::media::MediaArtifactOwner::register_trusted_attachment_root(&attachments_root);
    let Ok(entries) = std::fs::read_dir(attachments_root) else {
        return;
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            removed = removed.saturating_add(sweep_dead_run(&entry.path()));
        }
    }
    if removed > 0 {
        tracing::info!(removed, "unsent chat image copies of ended runs deleted");
    }
}

/// Sweep one run directory if no live run holds its lock; the number of
/// copies deleted.
#[cfg(feature = "terminal-tui")]
fn sweep_dead_run(dir: &Path) -> usize {
    use fs2::FileExt as _;

    let lock_path = dir.join(RUN_LOCK_FILE);
    let Ok(lock) = std::fs::OpenOptions::new().write(true).open(&lock_path) else {
        return 0;
    };
    if lock.try_lock_exclusive().is_err() {
        return 0;
    }
    let manifest_path = dir.join(ADMITTED_MANIFEST_FILE);
    let admitted: std::collections::HashSet<String> = std::fs::read_to_string(&manifest_path)
        .map(|text| text.lines().map(str::to_string).collect())
        .unwrap_or_default();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0usize;
    let mut kept = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == RUN_LOCK_FILE || name == ADMITTED_MANIFEST_FILE {
            continue;
        }
        let is_file = entry.file_type().is_ok_and(|kind| kind.is_file());
        if is_file && !admitted.contains(&name) && std::fs::remove_file(entry.path()).is_ok() {
            removed = removed.saturating_add(1);
        } else {
            kept = kept.saturating_add(1);
        }
    }
    if kept == 0 {
        drop(lock);
        let _ = std::fs::remove_file(&lock_path);
        let _ = std::fs::remove_file(&manifest_path);
        let _ = std::fs::remove_dir(dir);
    }
    removed
}

#[cfg(all(test, feature = "terminal-tui"))]
mod tests;
