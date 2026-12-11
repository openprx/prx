use super::{Confirm, Context, Input, Path, PathBuf, Result, print_bullet, style};

pub(super) async fn persist_workspace_selection(config_path: &Path) -> Result<()> {
    let config_dir = config_path
        .parent()
        .with_context(|| crate::i18n::tr("init.error.config_must_have_parent"))?;
    crate::config::schema::persist_active_workspace_config_dir(config_dir)
        .await
        .with_context(|| {
            let dir = config_dir.display().to_string();
            crate::i18n::tr_args("init.error.persist_workspace_selection", &[("dir", &dir)])
        })
}

pub(super) async fn maybe_persist_workspace_selection(config_path: &Path, persist_active_marker: bool) -> Result<()> {
    if !persist_active_marker {
        return Ok(());
    }
    persist_workspace_selection(config_path).await
}

#[cfg(test)]
pub(super) async fn maybe_persist_workspace_selection_at(
    config_path: &Path,
    default_config_dir: &Path,
    persist_active_marker: bool,
) -> Result<()> {
    if !persist_active_marker {
        return Ok(());
    }
    persist_workspace_selection_at(config_path, default_config_dir).await
}

#[cfg(test)]
pub(super) async fn persist_workspace_selection_at(config_path: &Path, default_config_dir: &Path) -> Result<()> {
    let config_dir = config_path
        .parent()
        .with_context(|| crate::i18n::tr("init.error.config_must_have_parent"))?;
    crate::config::schema::persist_active_workspace_config_dir_at(config_dir, default_config_dir)
        .await
        .with_context(|| {
            let dir = config_dir.display().to_string();
            crate::i18n::tr_args("init.error.persist_workspace_selection", &[("dir", &dir)])
        })
}

// ── Step 1: Workspace ────────────────────────────────────────────

pub(super) async fn setup_workspace(config_dir: Option<&str>) -> Result<(PathBuf, PathBuf)> {
    let openprx_dir = if let Some(dir) = config_dir {
        PathBuf::from(dir)
    } else {
        let home = crate::config::user_home_dir().with_context(|| crate::i18n::tr("init.error.no_home_dir"))?;
        let default_dir = default_user_config_dir(&home);
        let styled_default = style(default_dir.display()).green().to_string();

        print_bullet(&crate::i18n::tr_args(
            "init.workspace.default_location",
            &[("path", &styled_default)],
        ));

        let use_default = Confirm::new()
            .with_prompt_key("init.workspace.use_default_prompt")
            .default(true)
            .interact()?;

        if use_default {
            default_dir
        } else {
            let custom: String = Input::new()
                .with_prompt_key("init.workspace.enter_path_prompt")
                .interact_text()?;
            crate::config::expand_home(Path::new(&custom))
        }
    };

    let workspace_dir = crate::config::init_workspace_dir(&openprx_dir).await?;
    let config_path = openprx_dir.join("config.toml");

    let workspace_text = workspace_dir.display().to_string();
    super::stage::print_ok(&crate::i18n::tr_args(
        "init.workspace.sanctum_ok",
        &[("path", &workspace_text)],
    ));

    Ok((workspace_dir, config_path))
}

/// The `config.toml` path quick setup writes for `config_dir`.
///
/// # Errors
///
/// When no home directory can be found.
pub fn quick_setup_config_path(config_dir: Option<&str>) -> Result<PathBuf> {
    let home = crate::config::user_home_dir().with_context(|| crate::i18n::tr("init.error.no_home_dir"))?;
    Ok(config_dir
        .map_or_else(|| default_user_config_dir(&home), PathBuf::from)
        .join("config.toml"))
}

pub(super) fn default_user_config_dir(home: &Path) -> PathBuf {
    home.join(".openprx")
}

// ── Step 6: Scaffold workspace files ─────────────────────────────

#[cfg(test)]
pub(super) use crate::identity::scaffold::scaffold_workspace;

#[cfg(test)]
mod workspace_marker_tests {
    use super::maybe_persist_workspace_selection_at;

    #[tokio::test]
    async fn maybe_persist_workspace_selection_gates_marker_writes_for_all_wizards() {
        let tmp = tempfile::tempdir().expect("test: tempdir");
        let default_dir = tmp.path().join(".openprx");
        let isolated_cfg = tmp.path().join("channels-isolated").join("config.toml");
        let marker = default_dir.join("active_workspace.toml");

        maybe_persist_workspace_selection_at(&isolated_cfg, &default_dir, false)
            .await
            .expect("test: disabled marker persistence");
        assert!(
            !marker.exists(),
            "disabled persist_active_marker must leave active_workspace.toml absent"
        );

        maybe_persist_workspace_selection_at(&isolated_cfg, &default_dir, true)
            .await
            .expect("test: enabled marker persistence");
        assert!(
            marker.is_file(),
            "enabled persist_active_marker must write active_workspace.toml"
        );
    }
}
