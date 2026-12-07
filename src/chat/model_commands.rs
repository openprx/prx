//! Model settings command logic; the chat loop owns the actual hot swap.
use super::commands::CommandArgCandidate;
use crate::config::Config;
use crate::providers::{
    ProviderId, ProviderRuntimeOptions,
    catalog::{CatalogParameter, ReleaseCatalog, ReleaseModel},
};
use anyhow::{Context as _, Result};
use serde_json::Value;
use std::sync::Arc;

pub(super) const CYCLE_EFFORT_COMMAND: &str = "/effort __cycle__";

pub(super) const EFFORT_CANDIDATES: &[CommandArgCandidate] = &[
    CommandArgCandidate {
        value: "low",
        description: "Fast, minimal reasoning",
    },
    CommandArgCandidate {
        value: "medium",
        description: "Balanced reasoning",
    },
    CommandArgCandidate {
        value: "high",
        description: "Deep reasoning",
    },
    CommandArgCandidate {
        value: "xhigh",
        description: "Maximum reasoning (when supported by model)",
    },
    CommandArgCandidate {
        value: "default",
        description: "Reset to model default",
    },
];

fn strip_effort_prefix(input: &str) -> Option<&str> {
    input
        .strip_prefix("/effort ")
        .or_else(|| input.strip_prefix("/level "))
        .or_else(|| input.strip_prefix("/think "))
        .or_else(|| input.strip_prefix("/reasoning "))
}

pub(super) fn is_effort_command(input: &str) -> bool {
    strip_effort_prefix(input).is_some()
}

pub(super) fn is_effort_status_command(input: &str) -> bool {
    matches!(input, "/effort" | "/level" | "/think" | "/reasoning")
}

fn high_level_reasoning_effort(row: &ReleaseModel) -> Option<&str> {
    row.levels
        .get("high")
        .and_then(|level| level.get("reasoning_effort"))
        .and_then(Value::as_str)
}

fn supports_xhigh_override(row: &ReleaseModel) -> bool {
    matches!(
        row.parameters.get("reasoning_effort"),
        Some(CatalogParameter::Levels { levels, .. }) if levels.iter().any(|level| level == "xhigh")
    )
}

fn allowed_levels_label(row: &ReleaseModel) -> String {
    let mut ordered = Vec::new();
    for canonical in ["low", "medium", "high"] {
        if row.levels.contains_key(canonical) {
            ordered.push(canonical);
        }
    }
    for key in row.levels.keys() {
        if !ordered.contains(&key.as_str()) {
            ordered.push(key.as_str());
        }
    }
    if ordered.is_empty() {
        "low, medium, high".to_owned()
    } else {
        ordered.join(", ")
    }
}

pub(super) fn current_effort_display(
    provider: &str,
    model: &str,
    options: &ProviderRuntimeOptions,
) -> Option<(String, Option<String>)> {
    let release = ReleaseCatalog::embedded_ref().ok()?;
    let row = release.model(&ProviderId::of(provider), model)?;
    let settings = options.model_settings.as_ref()?.get(&row.id)?;
    let explicit_override = settings
        .overrides
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let selected_level = settings.level.clone();
    if selected_level.is_none() && explicit_override.is_none() {
        return None;
    }
    let effective = explicit_override.or_else(|| {
        selected_level.as_deref().and_then(|level| {
            row.levels
                .get(level)
                .and_then(|params| params.get("reasoning_effort"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
    });
    let primary = selected_level.or_else(|| effective.clone())?;
    Some((primary, effective))
}

pub(super) fn next_cycle_effort(provider: &str, model: &str, options: &ProviderRuntimeOptions) -> &'static str {
    match current_effort_display(provider, model, options)
        .as_ref()
        .map(|(level, _)| level.as_str())
    {
        Some("low") => "medium",
        Some("medium") => "high",
        _ => "low",
    }
}

pub(super) fn status_bar_effort_label(provider: &str, model: &str, options: &ProviderRuntimeOptions) -> Option<String> {
    match current_effort_display(provider, model, options)? {
        (level, Some(effective)) if effective != level => Some(format!("{level} ({effective})")),
        (level, _) => Some(level),
    }
}

pub(super) fn format_model_feedback(provider_name: &str, model_name: &str) -> String {
    let mut feedback = crate::i18n::tr_args("chat.cmd.model_current", &[("model", model_name)]);
    if let Ok(release) = ReleaseCatalog::embedded_ref() {
        let mut models = release.listed_models(provider_name);
        models.sort_by_key(|model| !model.is_active());
        if !models.is_empty() {
            let names = models.iter().map(|model| model.api_model.as_str()).collect::<Vec<_>>();
            let provider = crate::providers::redact_endpoint_userinfo(provider_name);
            feedback.push_str(&format!("\nAvailable ({provider}): {}", names.join(", ")));
        }
    }
    feedback
}

pub(super) fn format_active_effort_line(
    provider: &str,
    model: &str,
    options: &ProviderRuntimeOptions,
) -> Option<String> {
    match current_effort_display(provider, model, options)? {
        (level, Some(effective)) if effective != level => {
            Some(format!("Reasoning effort: {level} (effective: {effective})"))
        }
        (level, _) => Some(format!("Reasoning effort: {level}")),
    }
}

pub(super) fn format_effort_status(provider: &str, model: &str, options: &ProviderRuntimeOptions) -> String {
    let shown_provider = crate::providers::redact_endpoint_userinfo(provider);
    let row = ReleaseCatalog::embedded_ref()
        .ok()
        .and_then(|release| release.model(&ProviderId::of(provider), model));
    let current = match current_effort_display(provider, model, options) {
        Some((level, Some(effective))) if effective != level => {
            format!(
                "Current reasoning effort: {level} (effective: {effective}) for {model} (provider {shown_provider})."
            )
        }
        Some((level, _)) => format!("Current reasoning effort: {level} for {model} (provider {shown_provider})."),
        None => {
            let default_note = row
                .and_then(|row| {
                    row.default_level
                        .as_deref()
                        .or_else(|| match row.parameters.get("reasoning_effort") {
                            Some(CatalogParameter::Levels { default, .. }) => default.as_deref(),
                            _ => None,
                        })
                })
                .map(|default| format!(" ({default})"))
                .unwrap_or_default();
            format!("Current reasoning effort: default{default_note} for {model} (provider {shown_provider}).")
        }
    };
    let allowed = row.map_or_else(
        || "Allowed: low, medium, high, default (requires a release catalog model).".to_owned(),
        |row| {
            let mut list = allowed_levels_label(row);
            if high_level_reasoning_effort(row) == Some("xhigh") || supports_xhigh_override(row) {
                list.push_str(", xhigh");
            }
            list.push_str(", default");
            format!("Allowed: {list}.")
        },
    );
    format!(
        "{current}\n{allowed}\nShortcuts: Alt+T / F3 to cycle, /effort <low|medium|high|xhigh|default>, /model save-default to persist."
    )
}

pub(super) fn format_switch_confirmation(
    is_effort_command: bool,
    provider: &str,
    model: &str,
    options: &ProviderRuntimeOptions,
) -> String {
    let shown_provider = crate::providers::redact_endpoint_userinfo(provider);
    let effort = current_effort_display(provider, model, options);
    if is_effort_command {
        match effort {
            Some((level, Some(effective))) if effective != level => format!(
                "Reasoning effort set to {level} (effective: {effective}) for {model} (provider {shown_provider}). Applies from the next turn."
            ),
            Some((level, _)) => {
                format!(
                    "Reasoning effort set to {level} for {model} (provider {shown_provider}). Applies from the next turn."
                )
            }
            None => {
                format!(
                    "Reasoning effort reset to model default for {model} (provider {shown_provider}). Applies from the next turn."
                )
            }
        }
    } else {
        match effort {
            Some((level, Some(effective))) if effective != level => format!(
                "Switched model to {model} with reasoning effort {level} (effective: {effective}) (provider {shown_provider}). Applies from the next turn."
            ),
            Some((level, _)) => format!(
                "Switched model to {model} with reasoning effort {level} (provider {shown_provider}). Applies from the next turn."
            ),
            None => format!("Switched model to {model} (provider {shown_provider}). Applies from the next turn."),
        }
    }
}

pub(super) async fn save_default(
    config: &Config,
    provider: &str,
    model: &str,
    options: &ProviderRuntimeOptions,
) -> Result<()> {
    use crate::config::manage::{ConfigActor, ManagedChange, ManagementService, RootCredential, SelectionOperation};
    let release = ReleaseCatalog::embedded_ref()?;
    let settings = release
        .model(&ProviderId::of(provider), model)
        .and_then(|row| {
            options
                .model_settings
                .as_ref()
                .and_then(|settings| settings.get(&row.id))
        })
        .cloned();
    let config_path = config.config_path.clone();
    let workspace = config.workspace_dir.clone();
    let current =
        crate::runtime::blocking::spawn_blocking(move || Config::load_from_path(&config_path, workspace)).await??;
    let service = ManagementService::deferred(crate::config::new_shared(current));
    let change = ManagedChange::SetDefault {
        operation: SelectionOperation::Chat,
        provider: provider.to_owned(),
        model: model.to_owned(),
        root_credential: RootCredential::Refuse,
        settings,
    };
    let plan = service.plan(&change, ConfigActor::Cli).await?;
    service.apply(plan, ConfigActor::Cli, None).await?;
    Ok(())
}

pub(super) fn selection(
    input: &str,
    current_model: &str,
    provider: &str,
    options: &ProviderRuntimeOptions,
) -> Result<(String, ProviderRuntimeOptions)> {
    let effort_rest = strip_effort_prefix(input);
    let is_effort = effort_rest.is_some();
    let mut parts = effort_rest
        .or_else(|| input.strip_prefix("/model "))
        .unwrap_or_default()
        .split_whitespace();
    let first = parts.next();
    let second = parts.next();
    let (model, raw_effort) = if is_effort {
        (current_model, first)
    } else {
        (first.unwrap_or_default(), second)
    };
    anyhow::ensure!(
        !model.is_empty() && parts.next().is_none() && (!is_effort || first.is_some() && second.is_none()),
        "Usage: /model <name> [low|medium|high|xhigh|default] or /effort <low|medium|high|xhigh|default>"
    );
    let mut candidate = options.clone();
    if let Some(raw_effort) = raw_effort {
        let effort = raw_effort.to_ascii_lowercase();
        let selected = (|| -> Result<()> {
            if matches!(effort.as_str(), "default" | "auto" | "reset") {
                let row_id = ReleaseCatalog::embedded_ref()
                    .ok()
                    .and_then(|release| release.model(&ProviderId::of(provider), model))
                    .map(|row| row.id.clone());
                if let Some(id) = row_id
                    && let Some(models) = candidate.model_settings.as_mut()
                {
                    let map = Arc::make_mut(models);
                    if let Some(settings) = map.get_mut(&id) {
                        settings.level = None;
                        settings.overrides.remove("level");
                        settings.overrides.remove("reasoning_effort");
                        if settings.level.is_none()
                            && settings.context_window.is_none()
                            && settings.reserved_output_tokens.is_none()
                            && settings.overrides.is_empty()
                        {
                            map.remove(&id);
                        }
                    }
                    if map.is_empty() {
                        candidate.model_settings = None;
                    }
                }
                return Ok(());
            }
            let release = ReleaseCatalog::embedded_ref()?;
            let row = release
                .model(&ProviderId::of(provider), model)
                .ok_or_else(|| anyhow::anyhow!("model levels require a release catalog model"))?;
            let (chosen_level, reasoning_override) = if matches!(effort.as_str(), "xhigh" | "max") {
                if high_level_reasoning_effort(row) == Some("xhigh") {
                    ("high".to_owned(), None)
                } else if supports_xhigh_override(row) {
                    ("high".to_owned(), Some("xhigh".to_owned()))
                } else {
                    anyhow::bail!(
                        "reasoning effort '{effort}' is not supported by {}; allowed levels: {}",
                        row.api_model,
                        allowed_levels_label(row)
                    );
                }
            } else {
                (effort, None)
            };
            // Only the new level (and optional reasoning_effort override) is a caller
            // choice. Stale saved parameters continue through runtime compatibility handling.
            let mut validation = crate::config::model_settings::ModelSettings {
                level: Some(chosen_level.clone()),
                ..Default::default()
            };
            if let Some(ref override_effort) = reasoning_override {
                validation
                    .overrides
                    .insert("reasoning_effort".to_owned(), Value::String(override_effort.clone()));
            }
            validation.validate(&row.id)?;
            let models = candidate
                .model_settings
                .get_or_insert_with(|| Arc::new(Default::default()));
            let settings = Arc::make_mut(models).entry(row.id.clone()).or_default();
            settings.level = Some(chosen_level);
            settings.overrides.remove("level");
            if let Some(override_effort) = reasoning_override {
                settings
                    .overrides
                    .insert("reasoning_effort".to_owned(), Value::String(override_effort));
            } else {
                settings.overrides.remove("reasoning_effort");
            }
            Ok(())
        })();
        selected.context("Cannot select model level")?;
    }
    Ok((model.to_owned(), candidate))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_level_parser_preserves_usage_errors_and_selects_transient_levels() {
        let options = ProviderRuntimeOptions::default();
        for input in [
            "/model ",
            "/level ",
            "/model gpt-5.6 high extra",
            "/level high extra",
            "/level future",
        ] {
            assert!(selection(input, "gpt-5.6", "openai", &options).is_err(), "{input}");
        }
        let (model, selected) = selection("/level high", "gpt-5.6", "openai", &options).unwrap();
        assert_eq!(model, "gpt-5.6");
        assert_eq!(
            selected
                .model_settings
                .unwrap()
                .get("openai/gpt-5.6")
                .unwrap()
                .level
                .as_deref(),
            Some("high")
        );
        assert!(options.model_settings.is_none());
    }
}
