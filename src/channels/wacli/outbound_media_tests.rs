#![allow(clippy::indexing_slicing, clippy::unwrap_used, clippy::panic)]

use super::*;
use std::os::unix::fs::PermissionsExt as _;

#[tokio::test]
async fn self_chat_text_send_opts_in_and_tracks_the_returned_id() {
    let dir = tempfile::tempdir().unwrap();
    let argv_log = dir.path().join("argv.log");
    let bin = dir.path().join("fake-wacli");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nprintf '%s\\n' '{{\"success\":true,\"data\":{{\"sent\":true,\"id\":\"3EB0SELFREPLY\"}},\"error\":null}}'\n",
        argv_log.display()
    );
    std::fs::write(&bin, script).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let channel = WacliChannel::new(WacliChannelConfig {
        cli_path: Some(bin.to_string_lossy().into_owned()),
        bot_jid: Some("99550001@s.whatsapp.net".into()),
        bot_number: Some("99550001".into()),
        self_chat_mode: true,
        ..WacliChannelConfig::default()
    });

    channel
        .send_text("99550001@s.whatsapp.net", "self reply")
        .await
        .expect("self-send should succeed");

    let argv = std::fs::read_to_string(argv_log).unwrap();
    assert!(argv.lines().any(|arg| arg == "--json"), "argv={argv}");
    assert!(argv.lines().any(|arg| arg == "--allow-self-send"), "argv={argv}");
    assert!(channel.self_outbound.is_local_echo("3EB0SELFREPLY").await);
}

#[tokio::test]
async fn typing_lifecycle_uses_official_presence_commands() {
    let cli = FakeCli::new(0);
    let channel = WacliChannel::new(WacliChannelConfig {
        cli_path: Some(cli.bin.to_string_lossy().into_owned()),
        store_dir: Some("/var/lib/wacli".to_string()),
        ..WacliChannelConfig::default()
    });

    channel.start_typing("99550001@s.whatsapp.net").await.unwrap();
    channel.stop_typing("99550001@s.whatsapp.net").await.unwrap();

    assert_eq!(
        cli.invocations(),
        vec![
            expect_argv(&[
                "presence",
                "typing",
                "--to",
                "99550001@s.whatsapp.net",
                "--store",
                "/var/lib/wacli",
            ]),
            expect_argv(&[
                "presence",
                "paused",
                "--to",
                "99550001@s.whatsapp.net",
                "--store",
                "/var/lib/wacli",
            ]),
        ]
    );
}

/// A stand-in `wacli` that appends its `argv` to a log and never talks to
/// WhatsApp.
struct FakeCli {
    _dir: tempfile::TempDir,
    bin: PathBuf,
    argv_log: PathBuf,
    staged_log: PathBuf,
}

impl FakeCli {
    /// `media_exit` is the status returned for `send file` / `send voice`;
    /// `send text` always succeeds so the fallback path is observable.
    fn new(media_exit: i32) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let argv_log = dir.path().join("argv.log");
        let staged_log = dir.path().join("staged.log");
        let bin = dir.path().join("fake-wacli");
        let script = format!(
            "#!/bin/sh\n\
             for a in \"$@\"; do printf '%s\\n' \"$a\" >> '{argv}'; done\n\
             printf 'END\\n' >> '{argv}'\n\
             if [ \"$2\" != text ] && [ -f \"$6\" ]; then printf '%s\\n' \"$6\" >> '{staged}'; fi\n\
             if [ \"$2\" = text ]; then exit 0; fi\n\
             exit {media_exit}\n",
            argv = argv_log.display(),
            staged = staged_log.display(),
        );
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self {
            _dir: dir,
            bin,
            argv_log,
            staged_log,
        }
    }

    /// One `Vec<String>` per invocation, in call order.
    fn invocations(&self) -> Vec<Vec<String>> {
        let raw = std::fs::read_to_string(&self.argv_log).unwrap_or_default();
        let mut all = Vec::new();
        let mut current = Vec::new();
        for line in raw.lines() {
            if line == "END" {
                all.push(std::mem::take(&mut current));
            } else {
                current.push(line.to_string());
            }
        }
        all
    }

    /// Paths the fake CLI confirmed were readable at spawn time.
    fn staged_paths(&self) -> Vec<PathBuf> {
        std::fs::read_to_string(&self.staged_log)
            .unwrap_or_default()
            .lines()
            .map(PathBuf::from)
            .collect()
    }
}

struct Fixture {
    workspace: tempfile::TempDir,
    /// A directory that is deliberately *not* under the workspace.
    outside: tempfile::TempDir,
    cli: FakeCli,
    channel: WacliChannel,
}

impl Fixture {
    /// Default policy: outbound media may name any readable path.
    fn new(media_exit: i32) -> Self {
        Self::build(media_exit, true, false)
    }

    /// `outbound_media_workspace_only = true`, i.e. the old confinement.
    fn workspace_only(media_exit: i32) -> Self {
        Self::build(media_exit, true, true)
    }

    fn build(media_exit: i32, with_owner: bool, workspace_only: bool) -> Self {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = workspace.path().canonicalize().unwrap();
        let cli = FakeCli::new(media_exit);
        let cfg = WacliChannelConfig {
            cli_path: Some(cli.bin.to_string_lossy().into_owned()),
            outbound_media_workspace_only: workspace_only,
            ..WacliChannelConfig::default()
        };
        let channel = if with_owner {
            WacliChannel::new(cfg).with_media_artifacts(MediaArtifactOwner::for_workspace(&root), 5 * 1024 * 1024)
        } else {
            WacliChannel::new(cfg)
        };
        Self {
            workspace,
            outside,
            cli,
            channel,
        }
    }

    fn write(&self, name: &str, bytes: &[u8]) {
        let path = self.workspace.path().join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, bytes).unwrap();
    }

    /// Write a file the workspace-confined loader would always refuse, and
    /// return its canonical absolute path.
    fn write_outside(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.outside.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path.canonicalize().unwrap()
    }

    /// Canonical name of the outside directory, for `../<dir>/<file>` paths.
    fn outside_dir_name(&self) -> String {
        self.outside
            .path()
            .canonicalize()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }

    async fn send(&self, content: &str) -> Result<()> {
        self.channel
            .send(&SendMessage::new(content, "99551234567@s.whatsapp.net"))
            .await
    }
}

fn png_bytes() -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1A\n".to_vec();
    bytes.extend_from_slice(&[0u8; 32]);
    bytes
}

fn jpeg_bytes() -> Vec<u8> {
    let mut bytes = vec![
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00, 0x01, 0x00, 0x01,
        0x00, 0x00, 0xFF, 0xDB, 0x00, 0x84,
    ];
    bytes.extend_from_slice(&[0u8; 16]);
    bytes
}

fn ogg_bytes() -> Vec<u8> {
    let mut bytes = b"OggS".to_vec();
    bytes.extend_from_slice(&[0u8; 60]);
    bytes
}

fn mp4_bytes() -> Vec<u8> {
    let mut bytes = vec![0x00, 0x00, 0x00, 0x18];
    bytes.extend_from_slice(b"ftypisom");
    bytes.extend_from_slice(&[0u8; 16]);
    bytes
}

fn pdf_bytes() -> Vec<u8> {
    let mut bytes = b"%PDF-1.7\n".to_vec();
    bytes.extend_from_slice(&[0u8; 32]);
    bytes
}

/// `argv` with the (random) staged temp path replaced by `<TEMP>`.
fn masked(argv: &[String], temp: &str) -> Vec<String> {
    argv.iter()
        .map(|arg| if arg == temp { "<TEMP>".to_string() } else { arg.clone() })
        .collect()
}

fn flag<'a>(argv: &'a [String], name: &str) -> Option<&'a str> {
    argv.iter()
        .position(|arg| arg == name)
        .and_then(|index| argv.get(index + 1))
        .map(String::as_str)
}

fn expect_argv(expected: &[&str]) -> Vec<String> {
    expected.iter().map(|value| (*value).to_string()).collect()
}

// ── Evidence 1: every supported marker maps to the right wacli argv ──────

#[tokio::test]
async fn image_marker_sends_a_file_with_the_detected_mime_and_caption() {
    let fixture = Fixture::new(0);
    fixture.write("pic.png", &png_bytes());

    fixture.send("look at this [IMAGE:pic.png]").await.unwrap();

    let invocations = fixture.cli.invocations();
    assert_eq!(invocations.len(), 1, "media send must not also send the text");
    let argv = &invocations[0];
    let temp = flag(argv, "--file").unwrap().to_string();
    assert!(
        temp.contains("prx-wacli-") && temp.ends_with(".png"),
        "staged as {temp}"
    );
    assert_eq!(
        masked(argv, &temp),
        expect_argv(&[
            "send",
            "file",
            "--to",
            "99551234567@s.whatsapp.net",
            "--file",
            "<TEMP>",
            "--filename",
            "pic.png",
            "--mime",
            "image/png",
            "--caption",
            "look at this",
        ])
    );
}

#[tokio::test]
async fn video_marker_sends_a_file_typed_from_its_bytes() {
    let fixture = Fixture::new(0);
    fixture.write("clip.mp4", &mp4_bytes());

    fixture.send("[VIDEO:clip.mp4]").await.unwrap();

    let invocations = fixture.cli.invocations();
    assert_eq!(invocations.len(), 1);
    let argv = &invocations[0];
    let temp = flag(argv, "--file").unwrap().to_string();
    assert!(temp.ends_with(".mp4"));
    assert_eq!(
        masked(argv, &temp),
        expect_argv(&[
            "send",
            "file",
            "--to",
            "99551234567@s.whatsapp.net",
            "--file",
            "<TEMP>",
            "--filename",
            "clip.mp4",
            "--mime",
            "video/mp4",
        ])
    );
}

#[tokio::test]
async fn document_marker_sends_a_file_with_the_document_mime() {
    let fixture = Fixture::new(0);
    fixture.write("report.pdf", &pdf_bytes());

    fixture.send("[DOCUMENT:report.pdf]").await.unwrap();

    let invocations = fixture.cli.invocations();
    assert_eq!(invocations.len(), 1);
    let argv = &invocations[0];
    let temp = flag(argv, "--file").unwrap().to_string();
    assert_eq!(
        masked(argv, &temp),
        expect_argv(&[
            "send",
            "file",
            "--to",
            "99551234567@s.whatsapp.net",
            "--file",
            "<TEMP>",
            "--filename",
            "report.pdf",
            "--mime",
            "application/pdf",
        ])
    );
}

#[tokio::test]
async fn voice_marker_with_ogg_uses_send_voice_and_keeps_the_text_separate() {
    let fixture = Fixture::new(0);
    fixture.write("note.ogg", &ogg_bytes());

    fixture.send("listen [VOICE:note.ogg]").await.unwrap();

    let invocations = fixture.cli.invocations();
    assert_eq!(invocations.len(), 2, "a voice note cannot carry a caption");
    let argv = &invocations[0];
    let temp = flag(argv, "--file").unwrap().to_string();
    assert!(temp.ends_with(".ogg"));
    assert_eq!(
        masked(argv, &temp),
        expect_argv(&[
            "send",
            "voice",
            "--to",
            "99551234567@s.whatsapp.net",
            "--file",
            "<TEMP>",
            "--mime",
            "audio/ogg",
        ])
    );
    assert_eq!(
        invocations[1],
        expect_argv(&[
            "send",
            "text",
            "--to",
            "99551234567@s.whatsapp.net",
            "--message",
            "listen",
        ])
    );
}

#[tokio::test]
async fn audio_marker_that_is_not_opus_degrades_to_a_plain_attachment() {
    let fixture = Fixture::new(0);
    fixture.write("song.mp3", b"ID3\x03\x00\x00\x00\x00\x00\x00");

    fixture.send("[AUDIO:song.mp3]").await.unwrap();

    let invocations = fixture.cli.invocations();
    assert_eq!(invocations.len(), 1);
    assert_eq!(invocations[0].get(1).map(String::as_str), Some("file"));
    assert_eq!(flag(&invocations[0], "--mime"), Some("audio/mpeg"));
}

#[tokio::test]
async fn voice_marker_that_is_not_opus_falls_back_to_send_file() {
    let fixture = Fixture::new(0);
    fixture.write("note.mp3", b"ID3\x03\x00\x00\x00\x00\x00\x00");

    fixture.send("[VOICE:note.mp3]").await.unwrap();

    let invocations = fixture.cli.invocations();
    assert_eq!(invocations.len(), 1);
    assert_eq!(invocations[0].get(1).map(String::as_str), Some("file"));
}

#[tokio::test]
async fn several_markers_are_sent_as_separate_attachments_with_one_caption() {
    let fixture = Fixture::new(0);
    fixture.write("a.png", &png_bytes());
    fixture.write("b.pdf", &pdf_bytes());

    fixture.send("two files [IMAGE:a.png] [DOCUMENT:b.pdf]").await.unwrap();

    let invocations = fixture.cli.invocations();
    assert_eq!(invocations.len(), 2);
    assert_eq!(flag(&invocations[0], "--caption"), Some("two files"));
    assert_eq!(flag(&invocations[1], "--caption"), None, "caption must not repeat");
}

#[tokio::test]
async fn the_file_content_decides_the_type_when_the_marker_disagrees() {
    let fixture = Fixture::new(0);
    fixture.write("shot.png", &pdf_bytes());

    fixture.send("[IMAGE:shot.png]").await.unwrap();

    let invocations = fixture.cli.invocations();
    assert_eq!(flag(&invocations[0], "--mime"), Some("application/pdf"));
    assert_eq!(flag(&invocations[0], "--filename"), Some("shot.pdf"));
}

#[tokio::test]
async fn a_jpeg_named_jfif_is_announced_as_jpg() {
    let fixture = Fixture::new(0);
    fixture.write("photo.jfif", &jpeg_bytes());

    fixture.send("[IMAGE:photo.jfif]").await.unwrap();

    let invocations = fixture.cli.invocations();
    assert_eq!(flag(&invocations[0], "--filename"), Some("photo.jpg"));
    assert_eq!(flag(&invocations[0], "--mime"), Some("image/jpeg"));
}

#[tokio::test]
async fn the_store_directory_is_forwarded_to_media_sends() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let cli = FakeCli::new(0);
    let channel = WacliChannel::new(WacliChannelConfig {
        cli_path: Some(cli.bin.to_string_lossy().into_owned()),
        store_dir: Some("/var/lib/wacli".to_string()),
        ..WacliChannelConfig::default()
    })
    .with_media_artifacts(MediaArtifactOwner::for_workspace(&root), 5 * 1024 * 1024);
    std::fs::write(workspace.path().join("pic.png"), png_bytes()).unwrap();

    channel
        .send(&SendMessage::new("[IMAGE:pic.png]", "99551234567@s.whatsapp.net"))
        .await
        .unwrap();

    let invocations = cli.invocations();
    assert_eq!(flag(&invocations[0], "--store"), Some("/var/lib/wacli"));
}

#[tokio::test]
async fn a_message_without_markers_still_takes_the_plain_text_path() {
    let fixture = Fixture::new(0);

    fixture.send("just words").await.unwrap();

    assert_eq!(
        fixture.cli.invocations(),
        vec![expect_argv(&[
            "send",
            "text",
            "--to",
            "99551234567@s.whatsapp.net",
            "--message",
            "just words",
        ])]
    );
}

// ── Evidence 1b: the workspace restriction is gone ───────────────────────

#[tokio::test]
async fn an_absolute_path_outside_the_workspace_is_sent() {
    let fixture = Fixture::new(0);
    let source = fixture.write_outside("design-notes.pdf", &pdf_bytes());
    let source_str = source.to_string_lossy().into_owned();

    fixture.send(&format!("here [DOCUMENT:{source_str}]")).await.unwrap();

    let invocations = fixture.cli.invocations();
    assert_eq!(
        invocations.len(),
        1,
        "an out-of-workspace file must be sent, not described"
    );
    let argv = &invocations[0];
    let temp = flag(argv, "--file").unwrap().to_string();
    assert!(
        temp.contains("prx-wacli-") && temp.ends_with(".pdf"),
        "staged as {temp}"
    );
    assert_eq!(
        masked(argv, &temp),
        expect_argv(&[
            "send",
            "file",
            "--to",
            "99551234567@s.whatsapp.net",
            "--file",
            "<TEMP>",
            "--filename",
            "design-notes.pdf",
            "--mime",
            "application/pdf",
            "--caption",
            "here",
        ])
    );
    assert_eq!(fixture.cli.staged_paths().len(), 1, "the bytes must reach wacli");
}

#[tokio::test]
async fn a_parent_traversal_out_of_the_workspace_is_sent() {
    let fixture = Fixture::new(0);
    fixture.write_outside("escaped.png", &png_bytes());
    let source = format!("../{}/escaped.png", fixture.outside_dir_name());

    fixture.send(&format!("[IMAGE:{source}]")).await.unwrap();

    let invocations = fixture.cli.invocations();
    assert_eq!(invocations.len(), 1);
    let argv = &invocations[0];
    assert_eq!(argv.get(1).map(String::as_str), Some("file"));
    assert_eq!(flag(argv, "--filename"), Some("escaped.png"));
    assert_eq!(fixture.cli.staged_paths().len(), 1);
}

#[tokio::test]
async fn a_symlink_out_of_the_workspace_is_followed() {
    let fixture = Fixture::new(0);
    let target = fixture.write_outside("real.pdf", &pdf_bytes());
    std::os::unix::fs::symlink(&target, fixture.workspace.path().join("link.pdf")).unwrap();

    fixture.send("[DOCUMENT:link.pdf]").await.unwrap();

    let invocations = fixture.cli.invocations();
    assert_eq!(invocations.len(), 1, "a symlink to a readable file must resolve");
    let argv = &invocations[0];
    assert_eq!(flag(argv, "--mime"), Some("application/pdf"));
    assert_eq!(fixture.cli.staged_paths().len(), 1);
}

// ── Evidence 2: every other guard survives the relaxation ────────────────

/// One `send text` carrying the literal marker, and nothing staged.
fn assert_refused(fixture: &Fixture, source: &str, content: &str) {
    let invocations = fixture.cli.invocations();
    assert_eq!(invocations.len(), 1, "{source} must not produce a media send");
    assert_eq!(
        invocations[0],
        expect_argv(&[
            "send",
            "text",
            "--to",
            "99551234567@s.whatsapp.net",
            "--message",
            content,
        ]),
        "{source} must degrade to the literal marker text"
    );
    assert!(
        fixture.cli.staged_paths().is_empty(),
        "{source} must never be staged for upload"
    );
}

async fn assert_source_is_refused(source: &str) {
    let fixture = Fixture::new(0);
    let content = format!("here [IMAGE:{source}]");

    fixture.send(&content).await.unwrap();

    assert_refused(&fixture, source, &content);
}

/// The same assertion against a channel with the confinement switched back on.
async fn assert_source_is_refused_when_confined(source: &str) {
    let fixture = Fixture::workspace_only(0);
    let content = format!("here [IMAGE:{source}]");

    fixture.send(&content).await.unwrap();

    assert_refused(&fixture, source, &content);
}

#[tokio::test]
async fn the_model_supplied_path_is_never_handed_to_wacli() {
    let fixture = Fixture::new(0);
    let source = fixture.write_outside("original.png", &png_bytes());
    let source_str = source.to_string_lossy().into_owned();

    fixture.send(&format!("[IMAGE:{source_str}]")).await.unwrap();

    let invocations = fixture.cli.invocations();
    assert_eq!(invocations.len(), 1);
    let handed = flag(&invocations[0], "--file").unwrap();
    assert_ne!(
        handed, source_str,
        "wacli must open a private copy of the bytes, never the model-supplied path"
    );
    let staged = fixture.cli.staged_paths();
    assert_eq!(staged.len(), 1);
    assert_ne!(staged[0], source);
    assert!(
        staged[0].to_string_lossy().contains("prx-wacli-"),
        "staged as {}",
        staged[0].display()
    );
    assert!(source.exists(), "the original file must be left untouched");
    assert!(!staged[0].exists(), "the private copy must be unlinked afterwards");
}

#[tokio::test]
async fn a_home_relative_ssh_key_is_refused() {
    // `~` is never expanded, so this stays a relative path under the
    // workspace and simply does not exist.
    assert_source_is_refused("~/.ssh/id_rsa").await;
}

#[tokio::test]
async fn a_file_that_does_not_exist_is_refused() {
    assert_source_is_refused("missing.png").await;
}

#[tokio::test]
async fn a_directory_is_refused() {
    let fixture = Fixture::new(0);
    std::fs::create_dir(fixture.workspace.path().join("folder")).unwrap();
    let content = "[IMAGE:folder]".to_string();

    fixture.send(&content).await.unwrap();

    assert_refused(&fixture, "folder", &content);
}

#[tokio::test]
async fn a_device_node_is_refused() {
    // Not a regular file: the check is an `fstat` on the descriptor that
    // would be read, so `/dev/null` never becomes an attachment.
    assert_source_is_refused("/dev/null").await;
}

#[tokio::test]
async fn a_loopback_url_is_blocked_by_the_ssrf_policy() {
    assert_source_is_refused("http://127.0.0.1:9/secret.png").await;
}

#[tokio::test]
async fn a_private_network_url_is_blocked_by_the_ssrf_policy() {
    assert_source_is_refused("http://169.254.169.254/latest/meta-data/iam").await;
}

#[tokio::test]
async fn a_url_with_credentials_is_blocked() {
    assert_source_is_refused("http://user:pass@127.0.0.1:9/secret.png").await;
}

#[tokio::test]
async fn media_is_refused_when_the_channel_has_no_workspace_owner() {
    let fixture = Fixture::build(0, false, false);
    fixture.write("pic.png", &png_bytes());

    fixture.send("[IMAGE:pic.png]").await.unwrap();

    let invocations = fixture.cli.invocations();
    assert_eq!(invocations.len(), 1);
    assert_eq!(invocations[0].get(1).map(String::as_str), Some("text"));
    assert!(fixture.cli.staged_paths().is_empty(), "expected an empty value");
}

#[tokio::test]
async fn an_oversized_image_is_refused_and_reported_as_text() {
    let fixture = Fixture::new(0);
    let mut oversized = png_bytes();
    oversized.resize(16 * 1024 * 1024 + 1, 0);
    fixture.write("huge.png", &oversized);

    fixture.send("[IMAGE:huge.png]").await.unwrap();

    let invocations = fixture.cli.invocations();
    assert_eq!(invocations.len(), 1);
    assert_eq!(
        invocations[0],
        expect_argv(&[
            "send",
            "text",
            "--to",
            "99551234567@s.whatsapp.net",
            "--message",
            "[IMAGE:huge.png]",
        ])
    );
    assert!(fixture.cli.staged_paths().is_empty(), "expected an empty value");
}

#[tokio::test]
async fn an_oversized_file_outside_the_workspace_is_still_refused() {
    let fixture = Fixture::new(0);
    let mut oversized = png_bytes();
    oversized.resize(16 * 1024 * 1024 + 1, 0);
    let source = fixture.write_outside("huge.png", &oversized);
    let source_str = source.to_string_lossy().into_owned();
    let content = format!("[IMAGE:{source_str}]");

    fixture.send(&content).await.unwrap();

    assert_refused(&fixture, &source_str, &content);
}

// ── Evidence 4: the confinement can be switched back on ──────────────────

#[tokio::test]
async fn workspace_only_still_sends_a_workspace_file() {
    let fixture = Fixture::workspace_only(0);
    fixture.write("pic.png", &png_bytes());

    fixture.send("[IMAGE:pic.png]").await.unwrap();

    let invocations = fixture.cli.invocations();
    assert_eq!(invocations.len(), 1);
    assert_eq!(invocations[0].get(1).map(String::as_str), Some("file"));
    assert_eq!(fixture.cli.staged_paths().len(), 1);
}

#[tokio::test]
async fn workspace_only_refuses_an_absolute_system_path() {
    assert_source_is_refused_when_confined("/etc/passwd").await;
}

#[tokio::test]
async fn workspace_only_refuses_a_shadow_file_path() {
    assert_source_is_refused_when_confined("/etc/shadow").await;
}

#[tokio::test]
async fn workspace_only_refuses_an_absolute_path_outside_the_workspace() {
    let fixture = Fixture::workspace_only(0);
    let source = fixture.write_outside("design-notes.pdf", &pdf_bytes());
    let source_str = source.to_string_lossy().into_owned();
    let content = format!("[DOCUMENT:{source_str}]");

    fixture.send(&content).await.unwrap();

    assert_refused(&fixture, &source_str, &content);
}

#[tokio::test]
async fn workspace_only_refuses_a_parent_traversal() {
    assert_source_is_refused_when_confined("../../etc/passwd").await;
}

#[tokio::test]
async fn workspace_only_refuses_an_embedded_parent_traversal() {
    assert_source_is_refused_when_confined("uploads/../../../etc/passwd").await;
}

#[tokio::test]
async fn workspace_only_refuses_a_symlink_pointing_out_of_the_workspace() {
    let fixture = Fixture::workspace_only(0);
    std::os::unix::fs::symlink("/etc/passwd", fixture.workspace.path().join("leak.png")).unwrap();
    let content = "[IMAGE:leak.png]".to_string();

    fixture.send(&content).await.unwrap();

    assert_refused(&fixture, "leak.png", &content);
}

#[tokio::test]
async fn workspace_only_refuses_a_symlinked_directory_component() {
    let fixture = Fixture::workspace_only(0);
    std::os::unix::fs::symlink("/etc", fixture.workspace.path().join("etc")).unwrap();
    let content = "[IMAGE:etc/passwd]".to_string();

    fixture.send(&content).await.unwrap();

    assert_refused(&fixture, "etc/passwd", &content);
}

// ── Evidence 3b: the audit log records what actually left the host ───────

#[derive(Clone, Default)]
struct CapturedLogs(Arc<parking_lot::Mutex<Vec<u8>>>);

impl CapturedLogs {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock()).into_owned()
    }
}

impl std::io::Write for CapturedLogs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::writer::MakeWriter<'a> for CapturedLogs {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[tokio::test]
async fn a_send_is_audited_at_info_with_the_resolved_path_and_size() {
    let logs = CapturedLogs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);

    let fixture = Fixture::new(0);
    let source = fixture.write_outside("audit-me.png", &png_bytes());
    let source_str = source.to_string_lossy().into_owned();
    fixture.send(&format!("[IMAGE:{source_str}]")).await.unwrap();
    drop(guard);

    let text = logs.text();
    assert!(text.contains("outbound media admitted"), "{text}");
    assert!(text.contains(&format!("resolved={source_str}")), "{text}");
    assert!(text.contains(&format!("bytes={}", png_bytes().len())), "{text}");
    assert!(text.contains("recipient=99551234567@s.whatsapp.net"), "{text}");
    assert!(text.contains("category=image"), "{text}");
    assert!(text.contains("mime=\"image/png\""), "{text}");
    assert!(text.contains("policy=\"unrestricted\""), "{text}");
    assert!(text.contains("sent outbound media attachment"), "{text}");
}

#[tokio::test]
async fn a_rejected_source_is_logged_with_the_effective_policy() {
    let logs = CapturedLogs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);

    let fixture = Fixture::workspace_only(0);
    fixture.send("[IMAGE:/etc/passwd]").await.unwrap();
    drop(guard);

    let text = logs.text();
    assert!(text.contains("outbound media rejected"), "{text}");
    assert!(text.contains("policy=\"workspace_only\""), "{text}");
    assert!(text.contains("source=/etc/passwd"), "{text}");
    assert!(!text.contains("outbound media admitted"), "{text}");
}

// ── Evidence 3: a failed upload falls back to text without losing text ───

#[tokio::test]
async fn a_failed_upload_falls_back_to_the_original_marker_text() {
    let fixture = Fixture::new(1);
    fixture.write("pic.png", &png_bytes());

    fixture.send("look at this [IMAGE:pic.png]").await.unwrap();

    let invocations = fixture.cli.invocations();
    assert_eq!(invocations.len(), 2);
    assert_eq!(invocations[0].get(1).map(String::as_str), Some("file"));
    assert_eq!(
        invocations[1],
        expect_argv(&[
            "send",
            "text",
            "--to",
            "99551234567@s.whatsapp.net",
            "--message",
            "look at this [IMAGE:pic.png]",
        ]),
        "the fallback must reproduce the pre-media behaviour verbatim"
    );
}

#[tokio::test]
async fn a_partial_failure_only_replays_the_attachment_that_failed() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let cli = FakeCli::new(0);
    // Fail only the second upload: the fake CLI keys off the display name.
    let script = format!(
        "#!/bin/sh\n\
         for a in \"$@\"; do printf '%s\\n' \"$a\" >> '{argv}'; done\n\
         printf 'END\\n' >> '{argv}'\n\
         case \"$8\" in b.pdf) exit 1;; esac\n\
         exit 0\n",
        argv = cli.argv_log.display(),
    );
    std::fs::write(&cli.bin, script).unwrap();
    std::fs::set_permissions(&cli.bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    let channel = WacliChannel::new(WacliChannelConfig {
        cli_path: Some(cli.bin.to_string_lossy().into_owned()),
        ..WacliChannelConfig::default()
    })
    .with_media_artifacts(MediaArtifactOwner::for_workspace(&root), 5 * 1024 * 1024);
    std::fs::write(workspace.path().join("a.png"), png_bytes()).unwrap();
    std::fs::write(workspace.path().join("b.pdf"), pdf_bytes()).unwrap();

    channel
        .send(&SendMessage::new(
            "two [IMAGE:a.png] [DOCUMENT:b.pdf]",
            "99551234567@s.whatsapp.net",
        ))
        .await
        .unwrap();

    let invocations = cli.invocations();
    assert_eq!(invocations.len(), 3);
    assert_eq!(
        invocations[2],
        expect_argv(&[
            "send",
            "text",
            "--to",
            "99551234567@s.whatsapp.net",
            "--message",
            "[DOCUMENT:b.pdf]",
        ]),
        "only the failed marker is replayed; the caption already went out"
    );
}

#[tokio::test]
async fn a_caption_too_long_for_whatsapp_is_sent_as_its_own_message() {
    let fixture = Fixture::new(0);
    fixture.write("pic.png", &png_bytes());
    let long_text = "x".repeat(MAX_OUTBOUND_CAPTION_CHARS + 1);

    fixture.send(&format!("{long_text} [IMAGE:pic.png]")).await.unwrap();

    let invocations = fixture.cli.invocations();
    assert_eq!(invocations.len(), 2);
    assert_eq!(flag(&invocations[0], "--caption"), None);
    assert_eq!(flag(&invocations[1], "--message"), Some(long_text.as_str()));
}

#[tokio::test]
async fn an_empty_recipient_is_rejected_before_anything_is_staged() {
    let fixture = Fixture::new(0);
    fixture.write("pic.png", &png_bytes());

    let error = fixture
        .channel
        .send(&SendMessage::new("[IMAGE:pic.png]", "   "))
        .await
        .unwrap_err();

    assert!(error.to_string().contains("empty recipient"));
    assert!(fixture.cli.invocations().is_empty(), "expected an empty value");
}

// ── Evidence 4: the staged temp file never outlives the send ─────────────

#[tokio::test]
async fn the_staged_temp_file_is_removed_after_a_successful_send() {
    let fixture = Fixture::new(0);
    fixture.write("pic.png", &png_bytes());

    fixture.send("[IMAGE:pic.png]").await.unwrap();

    let staged = fixture.cli.staged_paths();
    assert_eq!(staged.len(), 1, "the file must exist while wacli runs");
    assert!(!staged[0].exists(), "the staged copy must be unlinked afterwards");
}

#[tokio::test]
async fn the_staged_temp_file_is_removed_after_a_failed_send() {
    let fixture = Fixture::new(1);
    fixture.write("pic.png", &png_bytes());

    fixture.send("[IMAGE:pic.png]").await.unwrap();

    let staged = fixture.cli.staged_paths();
    assert_eq!(staged.len(), 1);
    assert!(!staged[0].exists());
}

#[tokio::test]
async fn the_staged_temp_file_is_removed_while_a_panic_unwinds() {
    let staged = stage_outbound_media(png_bytes(), "png").await.unwrap();
    let path = staged.to_path_buf();
    assert!(path.exists());

    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _owned = staged;
        panic!("simulated failure while the attachment is staged");
    }));
    std::panic::set_hook(previous);

    assert!(result.is_err());
    assert!(!path.exists(), "unwinding must still unlink the staged copy");
}

#[tokio::test]
async fn the_staged_temp_file_is_created_private() {
    let staged = stage_outbound_media(png_bytes(), "png").await.unwrap();
    let mode = std::fs::metadata(&staged).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

// ── Display-name sanitising ──────────────────────────────────────────────

#[test]
fn display_names_are_sanitised_and_re_extended_from_the_content() {
    assert_eq!(outbound_display_name("/ws/report.jfif", "jpg"), "report.jpg");
    assert_eq!(
        outbound_display_name("https://host/path/photo.png?token=abc#frag", "png"),
        "photo.png"
    );
    assert_eq!(outbound_display_name("a;b|c$(id).png", "png"), "a_b_c__id.png");
    assert_eq!(outbound_display_name("--rm.png", "png"), "rm.png");
    assert_eq!(outbound_display_name("....png", "png"), "attachment.png");
    assert_eq!(outbound_display_name("", "bin"), "attachment.bin");
    assert_eq!(
        outbound_display_name(&format!("{}.png", "n".repeat(400)), "png"),
        format!("{}.png", "n".repeat(MAX_OUTBOUND_FILENAME_STEM_CHARS))
    );
}

#[test]
fn category_caps_match_the_documented_limits() {
    assert_eq!(outbound_category_cap(MediaCategory::Image), MAX_OUTBOUND_IMAGE_BYTES);
    assert_eq!(outbound_category_cap(MediaCategory::Audio), MAX_OUTBOUND_AUDIO_BYTES);
    assert_eq!(outbound_category_cap(MediaCategory::Video), MAX_OUTBOUND_VIDEO_BYTES);
    assert_eq!(
        outbound_category_cap(MediaCategory::Document),
        MAX_OUTBOUND_DOCUMENT_BYTES
    );
}
