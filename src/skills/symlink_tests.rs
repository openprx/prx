//! Symlink layout and path normalization unit tests for workspace skill directories.
#![cfg(test)]

mod suite {
    use crate::skills::skills_dir;
    use std::io::Read as _;
    use std::path::{Path, PathBuf};
    use tempfile::TempDir;

    const MAX_FIXTURE_READ_BYTES: u64 = 4096;

    fn read_bounded_utf8(file_path: &Path) -> std::io::Result<String> {
        let handle = std::fs::File::open(file_path)?;
        let mut buf = Vec::with_capacity(128);
        handle.take(MAX_FIXTURE_READ_BYTES).read_to_end(&mut buf)?;
        String::from_utf8(buf).map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))
    }

    #[tokio::test(flavor = "current_thread")]
    async fn workspace_skills_dir_handles_symlinks_dangling_targets_and_trailing_slashes() {
        let sandbox = TempDir::new().expect("test: create sandbox tempdir");
        let ws_root = sandbox.path().join("prx_workspace");
        let catalog_root = skills_dir(&ws_root);
        std::fs::create_dir_all(&catalog_root).expect("test: create workspace skills directory");

        #[cfg(not(windows))]
        {
            let target_pkg = sandbox.path().join("pkg_alpha");
            std::fs::create_dir_all(&target_pkg).expect("test: create target skill dir");
            std::fs::write(target_pkg.join("SKILL.md"), "# Alpha Capability\nDetails\n").expect("test: write SKILL.md");

            let alias_entry = catalog_root.join("alpha_alias");
            std::os::unix::fs::symlink(&target_pkg, &alias_entry).expect("test: create valid unix symlink");
            assert!(alias_entry.is_symlink(), "alias entry must be recorded as a symlink");
            assert!(alias_entry.is_dir(), "symlink to valid directory must resolve");

            let loaded = read_bounded_utf8(&alias_entry.join("SKILL.md")).expect("test: read via symlink");
            assert!(loaded.contains("Alpha Capability"));

            let missing_target = sandbox.path().join("absent_pkg");
            let dangling_alias = catalog_root.join("dangling_alias");
            std::os::unix::fs::symlink(&missing_target, &dangling_alias)
                .expect("test: unix allows creating dangling symlinks");
            let broken_read = read_bounded_utf8(&dangling_alias.join("SKILL.md"));
            assert!(broken_read.is_err(), "dangling link read must fail");
        }

        #[cfg(target_os = "windows")]
        {
            let target_pkg = sandbox.path().join("pkg_alpha");
            tokio::fs::create_dir_all(&target_pkg)
                .await
                .expect("test: create target skill dir");
            let alias_entry = catalog_root.join("alpha_alias");
            match std::os::windows::fs::symlink_dir(&target_pkg, &alias_entry) {
                Ok(()) => {
                    let _ = tokio::fs::remove_dir(&alias_entry).await;
                }
                Err(_) => {
                    assert!(!alias_entry.exists());
                }
            }
        }

        let slashed_input = PathBuf::from(format!("{}/", ws_root.display()));
        assert_eq!(
            skills_dir(&slashed_input),
            catalog_root,
            "trailing slash on workspace path must resolve to identical skills root"
        );

        let uninitialized_ws = sandbox.path().join("uninitialized_ws");
        let derived = skills_dir(&uninitialized_ws);
        assert_eq!(derived, uninitialized_ws.join("skills"));
        assert!(!derived.exists(), "skills_dir must not create directories on disk");
    }

    #[cfg(not(windows))]
    #[tokio::test(flavor = "current_thread")]
    async fn external_directory_symlink_inside_workspace_skills_resolves_manifest() {
        let sandbox = TempDir::new().expect("test: create sandbox tempdir");
        let ws_root = sandbox.path().join("prx_workspace");
        let catalog_root = skills_dir(&ws_root);
        std::fs::create_dir_all(&catalog_root).expect("test: create catalog root");

        let shared_external = sandbox.path().join("external_shared_skill");
        std::fs::create_dir_all(&shared_external).expect("test: create external skill dir");
        std::fs::write(shared_external.join("SKILL.md"), "# Shared External\nInstructions\n")
            .expect("test: write external SKILL.md");

        let linked_path = catalog_root.join("shared_external");
        std::os::unix::fs::symlink(&shared_external, &linked_path).expect("test: link external directory");

        let manifest_text = read_bounded_utf8(&linked_path.join("SKILL.md")).expect("test: read external SKILL.md");
        assert!(manifest_text.contains("Shared External"));
    }
}
