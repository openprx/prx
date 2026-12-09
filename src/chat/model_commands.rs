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

pub(super) const EFFORT_CANDIDATES: &[CommandArgCandidate] = &[
    CommandArgCandidate {
        value: "none",
        description: "Disable reasoning (when supported by model)",
    },
    CommandArgCandidate {
        value: "minimal",
        description: "Minimal reasoning (when supported by model)",
    },
    CommandArgCandidate {
        value: "low",
        description: "Fast, light reasoning",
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
        description: "Extra-high reasoning (when supported by model)",
    },
    CommandArgCandidate {
        value: "max",
        description: "Maximum reasoning (when supported by model)",
    },
    CommandArgCandidate {
        value: "default",
        description: "Reset to model default",
    },
];

pub(crate) fn model_effort_options_and_default(row: &ReleaseModel) -> (Vec<String>, Option<String>) {
    if let Some(CatalogParameter::Levels { levels, default, .. }) = row.parameters.get("reasoning_effort")
        && !levels.is_empty()
    {
        return (levels.clone(), default.clone().or_else(|| row.default_level.clone()));
    }
    if row.levels.values().any(|params| !params.is_empty()) {
        let mut ordered = Vec::new();
        for canonical in ["low", "medium", "high"] {
            if row.levels.contains_key(canonical) {
                ordered.push(canonical.to_owned());
            }
        }
        for key in row.levels.keys() {
            if !ordered.iter().any(|existing| existing == key) {
                ordered.push(key.clone());
            }
        }
        return (ordered, row.default_level.clone());
    }
    (Vec::new(), None)
}

fn allowed_levels_label(row: &ReleaseModel) -> String {
    let (levels, _) = model_effort_options_and_default(row);
    if levels.is_empty() {
        "low, medium, high".to_owned()
    } else {
        levels.join(", ")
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
    if let Some(effort) = explicit_override {
        return Some((effort.clone(), Some(effort)));
    }
    let selected_level = settings.level.clone()?;
    let effective = row
        .levels
        .get(&selected_level)
        .and_then(|params| params.get("reasoning_effort"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some((selected_level, effective))
}

pub(super) fn status_bar_effort_label(provider: &str, model: &str, options: &ProviderRuntimeOptions) -> Option<String> {
    match current_effort_display(provider, model, options)? {
        (level, Some(effective)) if effective != level => Some(format!("{level} ({effective})")),
        (level, _) => Some(level),
    }
}

pub(crate) fn effective_route_attribution<'a>(
    base_provider: &'a str,
    model_name: &'a str,
    model_routes: &'a [crate::config::ModelRouteConfig],
) -> (&'a str, &'a str, Option<&'a crate::config::ModelRouteConfig>) {
    if let Some(raw_hint) = model_name.trim().strip_prefix("hint:") {
        let hint = raw_hint.trim();
        if !hint.is_empty()
            && let Some(route) = model_routes
                .iter()
                .find(|r| r.hint.trim() == hint && !r.provider.trim().is_empty() && !r.model.trim().is_empty())
        {
            return (route.provider.trim(), model_name, Some(route));
        }
    }
    (base_provider, model_name, None)
}

pub(super) fn format_model_feedback(provider_name: &str, model_name: &str) -> String {
    format_model_feedback_with_routes(provider_name, model_name, &[])
}

pub(super) fn format_model_feedback_with_routes(
    provider_name: &str,
    model_name: &str,
    model_routes: &[crate::config::ModelRouteConfig],
) -> String {
    let (_, _, matched_route) = effective_route_attribution(provider_name, model_name, model_routes);
    let current_display = matched_route.map_or_else(
        || model_name.to_owned(),
        |route| {
            format!(
                "{} -> {} (provider {})",
                model_name.trim(),
                route.model.trim(),
                crate::providers::redact_endpoint_userinfo(route.provider.trim())
            )
        },
    );
    let mut feedback = crate::i18n::tr_args("chat.cmd.model_current", &[("model", &current_display)]);
    if let Ok(release) = ReleaseCatalog::embedded_ref() {
        let models: Vec<_> = release
            .listed_models(provider_name)
            .into_iter()
            .filter(|model| model.is_active())
            .collect();
        if !models.is_empty() {
            let names = models.iter().map(|model| model.api_model.as_str()).collect::<Vec<_>>();
            let provider = crate::providers::redact_endpoint_userinfo(provider_name);
            feedback.push_str(&format!("\nAvailable ({provider}): {}", names.join(", ")));
        }
    }
    let route_items: Vec<String> = model_routes
        .iter()
        .filter(|route| !route.hint.trim().is_empty() && !route.model.trim().is_empty())
        .map(|route| format!("hint:{} ({})", route.hint.trim(), route.model.trim()))
        .collect();
    if !route_items.is_empty() {
        feedback.push_str(&format!("\nConfigured routes: {}", route_items.join(", ")));
    }
    feedback
}

pub(super) fn resolve_route_hint_shorthand(
    provider_name: &str,
    requested_model: &str,
    model_routes: &[crate::config::ModelRouteConfig],
) -> Option<String> {
    let trimmed = requested_model.trim();
    if trimmed.is_empty() || trimmed.starts_with("hint:") {
        return None;
    }
    if let Some(route) = model_routes.iter().find(|r| r.hint.trim() == trimmed) {
        return Some(format!("hint:{}", route.hint.trim()));
    }
    model_routes
        .iter()
        .find(|r| r.model.trim() == trimmed && !r.provider.trim().eq_ignore_ascii_case(provider_name.trim()))
        .map(|r| format!("hint:{}", r.hint.trim()))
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
        |row| format!("Allowed: {}, default.", allowed_levels_label(row)),
    );
    format!(
        "{current}\n{allowed}\nUsage: /model (use Left/Right to pick effort), /level <effort|default>, /model save-default to persist."
    )
}

#[cfg(test)]
pub(super) fn format_switch_confirmation(
    is_level_command: bool,
    provider: &str,
    model: &str,
    options: &ProviderRuntimeOptions,
) -> String {
    format_switch_confirmation_with_routes(is_level_command, provider, model, options, &[])
}

pub(super) fn format_switch_confirmation_with_routes(
    is_level_command: bool,
    provider: &str,
    model: &str,
    options: &ProviderRuntimeOptions,
    model_routes: &[crate::config::ModelRouteConfig],
) -> String {
    let (effective_provider, _, matched_route) = effective_route_attribution(provider, model, model_routes);
    let shown_provider = crate::providers::redact_endpoint_userinfo(effective_provider);
    let display_model = matched_route.map_or_else(
        || model.to_owned(),
        |route| format!("{} -> {}", model.trim(), route.model.trim()),
    );
    let effort = current_effort_display(effective_provider, model, options);
    if is_level_command {
        match effort {
            Some((level, Some(effective))) if effective != level => format!(
                "Reasoning effort set to {level} (effective: {effective}) for {display_model} (provider {shown_provider}). Applies from the next turn."
            ),
            Some((level, _)) => {
                format!(
                    "Reasoning effort set to {level} for {display_model} (provider {shown_provider}). Applies from the next turn."
                )
            }
            None => {
                format!(
                    "Reasoning effort reset to model default for {display_model} (provider {shown_provider}). Applies from the next turn."
                )
            }
        }
    } else {
        match effort {
            Some((level, Some(effective))) if effective != level => format!(
                "Switched model to {display_model} with reasoning effort {level} (effective: {effective}) (provider {shown_provider}). Applies from the next turn."
            ),
            Some((level, _)) => format!(
                "Switched model to {display_model} with reasoning effort {level} (provider {shown_provider}). Applies from the next turn."
            ),
            None => {
                format!("Switched model to {display_model} (provider {shown_provider}). Applies from the next turn.")
            }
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
    let level_rest = input.strip_prefix("/level ");
    let is_level = level_rest.is_some();
    let mut parts = level_rest
        .or_else(|| input.strip_prefix("/model "))
        .unwrap_or_default()
        .split_whitespace();
    let first = parts.next();
    let second = parts.next();
    let (model, raw_effort) = if is_level {
        (current_model, first)
    } else {
        (first.unwrap_or_default(), second)
    };
    anyhow::ensure!(
        !model.is_empty() && parts.next().is_none() && (!is_level || first.is_some() && second.is_none()),
        "Usage: /model <name> [effort] or /level <effort>"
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
            let (chosen_level, reasoning_override) = match row.parameters.get("reasoning_effort") {
                Some(CatalogParameter::Levels { levels, .. }) if !levels.is_empty() => {
                    if levels.iter().any(|allowed| allowed == &effort) {
                        let preset_level = row.levels.contains_key(&effort).then(|| effort.clone());
                        (preset_level, Some(effort))
                    } else {
                        anyhow::bail!(
                            "reasoning effort '{effort}' is not supported by {}; allowed levels: {}",
                            row.api_model,
                            allowed_levels_label(row)
                        );
                    }
                }
                _ => {
                    if row.levels.contains_key(&effort) {
                        (Some(effort), None)
                    } else {
                        anyhow::bail!(
                            "reasoning effort '{effort}' is not supported by {}; allowed levels: {}",
                            row.api_model,
                            allowed_levels_label(row)
                        );
                    }
                }
            };
            // Only the new level (and optional reasoning_effort override) is a caller
            // choice. Stale saved parameters continue through runtime compatibility handling.
            let mut validation = crate::config::model_settings::ModelSettings {
                level: chosen_level.clone(),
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
            settings.level = chosen_level;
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

    #[test]
    fn model_effort_selection_aligns_with_catalog_levels_for_codex_and_openai() {
        let options = ProviderRuntimeOptions::default();
        for effort in ["low", "medium", "high", "xhigh", "max"] {
            let (model, selected) = selection(
                &format!("/model gpt-6.2-sol {effort}"),
                "gpt-6.2-sol",
                "openai-codex",
                &options,
            )
            .expect("gpt-6.2-sol catalog effort");
            assert_eq!(model, "gpt-6.2-sol");
            let settings = selected
                .model_settings
                .as_ref()
                .and_then(|map| map.get("openai-codex/gpt-6.2-sol"))
                .expect("codex settings");
            assert_eq!(
                settings.overrides.get("reasoning_effort").and_then(Value::as_str),
                Some(effort)
            );
            assert_eq!(
                status_bar_effort_label("openai-codex", "gpt-6.2-sol", &selected).as_deref(),
                Some(effort)
            );
        }
        assert!(selection("/model gpt-6.2-sol none", "gpt-6.2-sol", "openai-codex", &options).is_err());

        for effort in ["none", "low", "medium", "high", "xhigh", "max"] {
            let (_, selected) = selection(&format!("/model gpt-5.6 {effort}"), "gpt-5.6", "openai", &options)
                .expect("gpt-5.6 catalog effort");
            assert_eq!(
                status_bar_effort_label("openai", "gpt-5.6", &selected).as_deref(),
                Some(effort)
            );
        }
    }

    #[test]
    fn model_feedback_and_shorthand_surface_cross_provider_routes() {
        let routes = vec![
            crate::config::ModelRouteConfig {
                settings: Default::default(),
                hint: "qwen4".into(),
                provider: "custom:https://example.invalid/v1".into(),
                model: "qwen4-max".into(),
                api_key: None,
                credential_ref: None,
            },
            crate::config::ModelRouteConfig {
                settings: Default::default(),
                hint: "qwen4-fast".into(),
                provider: "custom:https://example.invalid/v1".into(),
                model: "qwen4-35b-a3b".into(),
                api_key: None,
                credential_ref: None,
            },
        ];
        let rendered = format_model_feedback_with_routes("openai-codex", "gpt-6.2-sol", &routes);
        assert!(rendered.contains("Available (openai-codex):"));
        assert!(rendered.contains("Configured routes: hint:qwen4 (qwen4-max), hint:qwen4-fast (qwen4-35b-a3b)"));

        assert_eq!(
            resolve_route_hint_shorthand("openai-codex", "qwen4", &routes).as_deref(),
            Some("hint:qwen4")
        );
        assert_eq!(
            resolve_route_hint_shorthand("openai-codex", "qwen4-max", &routes).as_deref(),
            Some("hint:qwen4")
        );
        assert_eq!(
            resolve_route_hint_shorthand("openai-codex", "hint:qwen4", &routes),
            None
        );
        assert_eq!(
            resolve_route_hint_shorthand("openai-codex", "gpt-6.2-sol", &routes),
            None
        );
    }

    #[test]
    fn route_attribution_and_switch_confirmation_show_target_provider_and_model() {
        let routes = vec![crate::config::ModelRouteConfig {
            settings: Default::default(),
            hint: "qwen4-fast".into(),
            provider: "custom:https://user:secret_token@example.test/v1".into(),
            model: "qwen4-35b-a3b".into(),
            api_key: None,
            credential_ref: None,
        }];
        let options = ProviderRuntimeOptions::default();

        let (eff_provider, eff_model, matched) =
            effective_route_attribution("openai-codex", "hint:qwen4-fast", &routes);
        assert_eq!(eff_provider, "custom:https://user:secret_token@example.test/v1");
        assert_eq!(eff_model, "hint:qwen4-fast");
        assert!(matched.is_some());

        let switched_to_route =
            format_switch_confirmation_with_routes(false, "openai-codex", "hint:qwen4-fast", &options, &routes);
        assert_eq!(
            switched_to_route,
            "Switched model to hint:qwen4-fast -> qwen4-35b-a3b (provider custom:https://[redacted]@example.test/v1). Applies from the next turn."
        );
        assert!(!switched_to_route.contains("secret_token"));

        let active_feedback = format_model_feedback_with_routes("openai-codex", "hint:qwen4-fast", &routes);
        assert!(
            active_feedback
                .contains("hint:qwen4-fast -> qwen4-35b-a3b (provider custom:https://[redacted]@example.test/v1)"),
            "{active_feedback}"
        );
        assert!(
            active_feedback.contains("Available (openai-codex):"),
            "{active_feedback}"
        );

        let switched_back =
            format_switch_confirmation_with_routes(false, "openai-codex", "gpt-6.2-sol", &options, &routes);
        assert_eq!(
            switched_back,
            "Switched model to gpt-6.2-sol (provider openai-codex). Applies from the next turn."
        );
        assert_eq!(
            format_switch_confirmation(false, "openai-codex", "gpt-6.2-sol", &options),
            switched_back
        );
    }
}
