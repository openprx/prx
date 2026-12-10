//! Image paste from the system clipboard into the chat input (`Ctrl+V` or
//! `Alt+V`).
//!
//! Terminals carry no image in a paste, so a key reads the clipboard. The read
//! runs on its own thread and the input loop only polls for the result, so the
//! loop never blocks; a read that takes longer than [`CLIPBOARD_READ_TIMEOUT`]
//! is given up (its thread ends on its own when the clipboard answers).
//!
//! What the clipboard holds decides the result, in this order:
//! 1. a file list (files copied in a file manager): attached through the same
//!    path code as a pasted path, so a copied file wins over its preview image;
//! 2. image data: reduced to at most [`MAX_LONG_SIDE_PX`] on the long side,
//!    encoded as PNG on the reader thread, and stored as `clipboard.png` in the
//!    chat's attachment store;
//! 3. nothing usable: one system line.
//!
//! The reader is `arboard`: macOS pasteboard, Windows clipboard, Linux X11
//! (Wayland through XWayland). Over SSH it reads the clipboard of the host
//! `prx` runs on; a host without a display has none. Neither clipboard bytes
//! nor image content are logged.

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// How long a clipboard read may take before it is given up.
const CLIPBOARD_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Long side, in pixels, a clipboard image is reduced to (aspect kept).
const MAX_LONG_SIDE_PX: u32 = 2048;

/// A second image-paste key within this window of the last one is ignored.
const IMAGE_PASTE_REPEAT_WINDOW: Duration = Duration::from_millis(250);

/// The line shown when the clipboard holds no image and no image file.
const NO_IMAGE_LINE: &str = "No image on the clipboard.";

/// What one clipboard read found.
enum ClipboardRead {
    /// Image data, already reduced and encoded as PNG.
    Image { png: Vec<u8>, width: u32, height: u32 },
    /// Files copied in a file manager.
    Files(Vec<PathBuf>),
    /// Neither a file list nor image data.
    NoImage,
    /// No clipboard can be reached from this session (no local display).
    NotReachable,
    /// The read failed; the class of the failure, without any content.
    Failed(&'static str),
}

/// The image-paste state of the input loop: the read in flight, if any, and
/// when the last image-paste key was taken.
#[derive(Default)]
pub(super) struct ClipboardImagePaste {
    pending: Option<(mpsc::Receiver<ClipboardRead>, Instant)>,
    last_key: Option<Instant>,
}

/// `Ctrl+V` or `Alt+V` (nothing else held), pressed.
pub(super) fn is_image_paste_key(key: &crossterm::event::KeyEvent) -> bool {
    use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers};

    matches!(key.code, KeyCode::Char('v' | 'V'))
        && key.kind == KeyEventKind::Press
        && (key.modifiers == KeyModifiers::CONTROL || key.modifiers == KeyModifiers::ALT)
}

impl ClipboardImagePaste {
    /// Whether a read is in flight (the loop then polls at its short interval).
    pub(super) const fn is_reading(&self) -> bool {
        self.pending.is_some()
    }

    /// Start a clipboard read on its own thread, unless one is in flight or
    /// the key repeats within the repeat window.
    pub(super) fn start(&mut self) {
        let now = Instant::now();
        let repeated = self
            .last_key
            .is_some_and(|last| now.duration_since(last) < IMAGE_PASTE_REPEAT_WINDOW);
        self.last_key = Some(now);
        if self.pending.is_some() || repeated {
            return;
        }
        let (tx, rx) = mpsc::sync_channel(1);
        let spawned = std::thread::Builder::new()
            .name("prx-clipboard-read".into())
            .spawn(move || {
                // The receiver is gone after a timeout; the result is then dropped.
                let _ = tx.send(read_clipboard());
            });
        match spawned {
            Ok(_) => self.pending = Some((rx, now)),
            Err(error) => {
                tracing::warn!(error_kind = ?error.kind(), "clipboard reader thread did not start");
                let (tx, rx) = mpsc::sync_channel(1);
                let _ = tx.send(ClipboardRead::Failed("reader thread did not start"));
                self.pending = Some((rx, now));
            }
        }
    }

    /// When the read in flight has finished or timed out: put its image into
    /// both input copies, or show one system line. Returns whether anything
    /// changed on screen.
    pub(super) fn finish(
        &mut self,
        mirror: &std::sync::Arc<parking_lot::Mutex<super::tui::TuiState>>,
        chat_dispatcher: &super::dispatcher::ChatDispatcher,
        attachments: &parking_lot::Mutex<super::attachments::AttachmentStore>,
    ) -> bool {
        let Some((rx, started)) = &self.pending else {
            return false;
        };
        let read = match rx.try_recv() {
            Ok(read) => read,
            Err(mpsc::TryRecvError::Empty) if started.elapsed() < CLIPBOARD_READ_TIMEOUT => return false,
            Err(mpsc::TryRecvError::Empty) => ClipboardRead::Failed("timed out after 5 s"),
            Err(mpsc::TryRecvError::Disconnected) => ClipboardRead::Failed("reader stopped"),
        };
        self.pending = None;
        let prepared = prepare(read, &mut attachments.lock());
        match prepared {
            Ok(images) => insert_images(images, mirror, chat_dispatcher),
            Err(line) => {
                let _ = chat_dispatcher.dispatch_or_log(
                    crate::chat::action::Action::SystemMessageAdded { text: line },
                    "chat.clipboard_image_line",
                );
            }
        }
        true
    }
}

/// The chips a finished read gives, or the system line to show instead.
fn prepare(
    read: ClipboardRead,
    attachments: &mut super::attachments::AttachmentStore,
) -> Result<Vec<super::attachments::PreparedImage>, String> {
    match read {
        ClipboardRead::Image { png, width, height } => {
            let mut source: &[u8] = &png;
            attachments
                .store(&mut source, "clipboard.png", "clipboard".to_string(), Some((width, height)))
                .map(|image| vec![image])
                .map_err(|error| {
                    tracing::warn!(error_kind = ?error.kind(), "clipboard image copy failed");
                    format!("Clipboard image could not be saved ({:?}).", error.kind())
                })
        }
        ClipboardRead::Files(paths) => attachments.attach_paths(&paths).ok_or_else(|| NO_IMAGE_LINE.to_string()),
        ClipboardRead::NoImage => Err(NO_IMAGE_LINE.to_string()),
        ClipboardRead::NotReachable => Err(
            "Clipboard image could not be read (no clipboard reachable: no local display); paste an image file path instead."
                .to_string(),
        ),
        ClipboardRead::Failed(class) => Err(format!("Clipboard image could not be read ({class}).")),
    }
}

/// Insert the chips into both input copies, unless approval focus now holds
/// the keys (the copies are then left to the exit sweep).
fn insert_images(
    images: Vec<super::attachments::PreparedImage>,
    mirror: &std::sync::Arc<parking_lot::Mutex<super::tui::TuiState>>,
    chat_dispatcher: &super::dispatcher::ChatDispatcher,
) {
    {
        let mut guard = mirror.lock();
        if guard.pending_tool_approval.is_some() || matches!(guard.focus, crate::chat::sessions::FocusTarget::Approval)
        {
            return;
        }
        guard.input.insert_image_chips(&images);
        guard.sync_slash_menu();
    }
    let _ = chat_dispatcher.dispatch_or_log(
        crate::chat::action::Action::ImageChipsInserted(images),
        "chat.clipboard_image_inserted",
    );
}

/// Read the clipboard once (on the reader thread).
fn read_clipboard() -> ClipboardRead {
    #[cfg(all(unix, not(target_os = "macos")))]
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return ClipboardRead::NotReachable;
    }
    let Ok(mut clipboard) = arboard::Clipboard::new() else {
        return ClipboardRead::NotReachable;
    };
    // A file list that cannot be read is not an error: the image data is
    // tried next.
    if let Ok(files) = clipboard.get().file_list()
        && !files.is_empty()
    {
        return ClipboardRead::Files(files);
    }
    match clipboard.get_image() {
        Ok(image) => encode_reduced_png(image),
        Err(arboard::Error::ContentNotAvailable) => ClipboardRead::NoImage,
        Err(arboard::Error::ClipboardNotSupported) => ClipboardRead::NotReachable,
        Err(arboard::Error::ClipboardOccupied) => ClipboardRead::Failed("clipboard held by another program"),
        Err(arboard::Error::ConversionFailure) => ClipboardRead::Failed("image conversion failed"),
        Err(_) => ClipboardRead::Failed("clipboard error"),
    }
}

/// The clipboard's RGBA image, reduced to at most [`MAX_LONG_SIDE_PX`] on its
/// long side (Triangle filter, aspect kept) and encoded as PNG. The pixel
/// buffer is dropped as soon as the PNG exists.
fn encode_reduced_png(image: arboard::ImageData<'static>) -> ClipboardRead {
    use image::ImageEncoder as _;

    let (Ok(width), Ok(height)) = (u32::try_from(image.width), u32::try_from(image.height)) else {
        return ClipboardRead::Failed("image too large");
    };
    let Some(rgba) = image::RgbaImage::from_raw(width, height, image.bytes.into_owned()) else {
        return ClipboardRead::Failed("image data malformed");
    };
    let long_side = width.max(height);
    let rgba = if long_side > MAX_LONG_SIDE_PX {
        let (new_width, new_height) = (scaled_side(width, long_side), scaled_side(height, long_side));
        image::imageops::resize(&rgba, new_width, new_height, image::imageops::FilterType::Triangle)
    } else {
        rgba
    };
    let (width, height) = rgba.dimensions();
    let mut png = Vec::new();
    let encoded = image::codecs::png::PngEncoder::new(&mut png).write_image(
        rgba.as_raw(),
        width,
        height,
        image::ExtendedColorType::Rgba8,
    );
    drop(rgba);
    match encoded {
        Ok(()) => ClipboardRead::Image { png, width, height },
        Err(_) => ClipboardRead::Failed("png encoding failed"),
    }
}

/// `side` scaled by `MAX_LONG_SIDE_PX / long_side`, at least 1 pixel.
fn scaled_side(side: u32, long_side: u32) -> u32 {
    let scaled = u64::from(side) * u64::from(MAX_LONG_SIDE_PX) / u64::from(long_side.max(1));
    u32::try_from(scaled).unwrap_or(MAX_LONG_SIDE_PX).max(1)
}
