#![cfg(test)]

//! Attachment store: path pastes, the exit sweep and the start-up sweep.

use super::*;
use fs2::FileExt as _;

/// A PNG header of `width` x `height`: enough for the format and size probes.
fn png_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend_from_slice(&13u32.to_be_bytes());
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&[8, 2, 0, 0, 0, 0, 0, 0, 0]);
    bytes
}

fn write_png(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, png_bytes(3, 2)).expect("test: write png");
    path
}

fn marker(image: &PreparedImage) -> String {
    format!("[Image #1 {}] [IMAGE:{}] hello", image.display_name, image.stored_path)
}

#[test]
fn a_paste_that_is_one_image_path_with_unescaped_spaces_attaches_it() {
    let source = tempfile::tempdir().expect("test: source dir");
    let state = tempfile::tempdir().expect("test: state dir");
    let path = write_png(source.path(), "my shot 1.png");
    let mut store = AttachmentStore::new(state.path());

    let images = store
        .attach_pasted_paths(path.to_str().expect("test: utf-8 path"))
        .expect("a whole-paste path with spaces is one image");

    assert_eq!(images.len(), 1);
    let image = images.first().expect("test: one image");
    assert_eq!(image.display_name, "my shot 1.png");
    assert_eq!(image.dimensions, Some((3, 2)));
    assert!(Path::new(&image.stored_path).is_file(), "the private copy exists");
    assert!(
        !image.stored_path.contains("my shot"),
        "the stored copy name is made safe: {}",
        image.stored_path
    );
}

#[test]
fn a_paste_with_a_missing_path_containing_spaces_stays_text() {
    let source = tempfile::tempdir().expect("test: source dir");
    let state = tempfile::tempdir().expect("test: state dir");
    let missing = source.path().join("no such shot.png");
    let mut store = AttachmentStore::new(state.path());

    assert!(
        store
            .attach_pasted_paths(missing.to_str().expect("test: utf-8 path"))
            .is_none(),
        "a path that is no image file is pasted as text"
    );
    assert!(store.created.is_empty(), "and nothing is copied");
}

#[test]
fn the_exit_sweep_keeps_only_the_copies_an_admitted_message_names() {
    let source = tempfile::tempdir().expect("test: source dir");
    let state = tempfile::tempdir().expect("test: state dir");
    let first = write_png(source.path(), "one.png");
    let second = write_png(source.path(), "two.png");
    let mut store = AttachmentStore::new(state.path());
    let images = store
        .attach_paths(&[first, second])
        .expect("test: both paths are images");
    let sent = images.first().expect("test: first image").clone();
    let unsent = images.get(1).expect("test: second image").clone();

    store.note_admitted(&marker(&sent));
    store.sweep_unsent();

    assert!(Path::new(&sent.stored_path).is_file(), "the admitted copy is kept");
    assert!(
        !Path::new(&unsent.stored_path).exists(),
        "the copy no admitted message names is deleted"
    );
    let run_dir = Path::new(&sent.stored_path)
        .parent()
        .expect("test: copy has a run dir")
        .to_path_buf();
    let manifest = std::fs::read_to_string(run_dir.join(ADMITTED_MANIFEST_FILE)).expect("test: manifest written");
    let sent_name = Path::new(&sent.stored_path)
        .file_name()
        .and_then(|name| name.to_str())
        .expect("test: name");
    assert_eq!(
        manifest.trim(),
        sent_name,
        "the manifest lists exactly the admitted copy"
    );

    // Idempotent: a second sweep (the drop of the store) changes nothing.
    store.sweep_unsent();
    assert!(Path::new(&sent.stored_path).is_file());
}

#[test]
fn the_exit_sweep_removes_the_run_directory_when_nothing_was_admitted() {
    let source = tempfile::tempdir().expect("test: source dir");
    let state = tempfile::tempdir().expect("test: state dir");
    let mut store = AttachmentStore::new(state.path());
    let images = store
        .attach_paths(&[write_png(source.path(), "one.png")])
        .expect("test: image");
    let run_dir = Path::new(&images.first().expect("test: image").stored_path)
        .parent()
        .expect("test: run dir")
        .to_path_buf();
    assert!(run_dir.join(RUN_LOCK_FILE).is_file(), "a live run holds a lock file");

    store.sweep_unsent();

    assert!(
        !run_dir.exists(),
        "no copy is left, so the run directory goes with its lock"
    );
}

#[test]
fn the_start_up_sweep_removes_a_dead_runs_unadmitted_copies_and_spares_the_rest() {
    let state = tempfile::tempdir().expect("test: state dir");
    let root = state.path().join("chat-attachments");

    // A run that ended without its sweep: a lock file nobody holds, a
    // manifest naming one copy, and two copies.
    let dead = root.join("20260101T000000Z-1");
    std::fs::create_dir_all(&dead).expect("test: dead run dir");
    std::fs::write(dead.join(RUN_LOCK_FILE), b"").expect("test: lock file");
    std::fs::write(dead.join(ADMITTED_MANIFEST_FILE), b"kept.png\n").expect("test: manifest");
    std::fs::write(dead.join("kept.png"), png_bytes(1, 1)).expect("test: kept copy");
    std::fs::write(dead.join("dropped.png"), png_bytes(1, 1)).expect("test: dropped copy");

    // A run that is alive: its lock is held.
    let live = root.join("20260101T000001Z-2");
    std::fs::create_dir_all(&live).expect("test: live run dir");
    let held = std::fs::File::create(live.join(RUN_LOCK_FILE)).expect("test: live lock file");
    held.try_lock_exclusive().expect("test: take the live lock");
    std::fs::write(live.join("pending.png"), png_bytes(1, 1)).expect("test: live copy");

    // A directory without a lock file (an older build's): left alone.
    let old = root.join("20250101T000000Z-3");
    std::fs::create_dir_all(&old).expect("test: old run dir");
    std::fs::write(old.join("legacy.png"), png_bytes(1, 1)).expect("test: legacy copy");

    sweep_dead_runs(state.path());

    assert!(dead.join("kept.png").is_file(), "an admitted copy survives the sweep");
    assert!(
        !dead.join("dropped.png").exists(),
        "an unadmitted copy of a dead run is deleted"
    );
    assert!(
        dead.is_dir(),
        "a dead run that still holds an admitted copy keeps its directory"
    );
    assert!(
        live.join("pending.png").is_file(),
        "a live run's copies are never swept"
    );
    assert!(
        old.join("legacy.png").is_file(),
        "a directory without a lock is left alone"
    );

    drop(held);
}

#[test]
fn the_start_up_sweep_removes_a_dead_run_that_admitted_nothing_whole() {
    let state = tempfile::tempdir().expect("test: state dir");
    let dead = state.path().join("chat-attachments").join("20260101T000000Z-9");
    std::fs::create_dir_all(&dead).expect("test: dead run dir");
    std::fs::write(dead.join(RUN_LOCK_FILE), b"").expect("test: lock file");
    std::fs::write(dead.join("dropped.png"), png_bytes(1, 1)).expect("test: copy");

    sweep_dead_runs(state.path());

    assert!(
        !dead.exists(),
        "nothing admitted: the copies, lock and directory are removed"
    );
}
