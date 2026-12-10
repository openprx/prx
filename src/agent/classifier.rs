//! Rule-based query hint classification and task-routing intent resolution.

use crate::config::schema::{QueryClassificationConfig, TaskRoutingConfig, TaskRoutingIntentConfig};

/// Execution intent selected by `[task_routing]` rules.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TaskIntent {
    Simple,
    Delegate,
    Stream,
}

/// Resolved task-routing decision carrying intent, optional model hint, and diagnostic reason.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClassifyResult {
    pub intent: TaskIntent,
    pub model_hint: Option<String>,
    pub reason: String,
}

impl From<TaskRoutingIntentConfig> for TaskIntent {
    fn from(configured: TaskRoutingIntentConfig) -> Self {
        match configured {
            TaskRoutingIntentConfig::Simple => Self::Simple,
            TaskRoutingIntentConfig::Delegate => Self::Delegate,
            TaskRoutingIntentConfig::Stream => Self::Stream,
        }
    }
}

/// Match `user_text` against `classification_cfg.rules` in descending priority order
/// and return the winning model-routing hint, or `None` when no rule matches.
#[must_use]
pub fn classify(classification_cfg: &'_ QueryClassificationConfig, user_text: &'_ str) -> Option<String> {
    if classification_cfg.rules.is_empty() {
        return Option::None;
    }

    let folded = user_text.to_lowercase();
    let byte_len = user_text.len();

    let mut ordered_rules: Vec<_> = classification_cfg.rules.iter().collect();
    ordered_rules.sort_by_key(|candidate| std::cmp::Reverse(candidate.priority));

    ordered_rules.into_iter().find_map(|candidate| {
        let within_min = candidate.min_length.is_none_or(|floor| byte_len >= floor);
        let within_max = candidate.max_length.is_none_or(|ceiling| byte_len <= ceiling);
        if !(within_min && within_max) {
            return Option::None;
        }
        let kw_terms = candidate.keywords.as_slice();
        let matches_keyword = kw_terms.iter().any(|term| folded.contains(&term.to_lowercase()));
        let pat_terms = candidate.patterns.as_slice();
        let matches_literal = pat_terms.iter().any(|fragment| user_text.contains(fragment.as_str()));
        (matches_keyword || matches_literal).then(|| candidate.hint.clone())
    })
}

/// Resolve the [`TaskIntent`] and optional model hint for `user_text` under `routing_cfg`.
#[must_use]
pub fn classify_intent(routing_cfg: &'_ TaskRoutingConfig, user_text: &'_ str) -> ClassifyResult {
    let folded = user_text.to_lowercase();
    let mut ordered_rules: Vec<_> = routing_cfg.rules.iter().collect();
    ordered_rules.sort_by_key(|entry| std::cmp::Reverse(entry.priority));

    for entry in ordered_rules {
        let matched = entry
            .keywords
            .iter()
            .map(|term| term.trim())
            .filter(|term| !term.is_empty())
            .any(|term| folded.contains(&term.to_lowercase()));
        if !matched {
            continue;
        }

        let trim_non_empty = |opt: Option<&str>| opt.map(str::trim).filter(|val| !val.is_empty()).map(str::to_string);
        let intent = TaskIntent::from(entry.intent);
        let model_hint = match intent {
            TaskIntent::Delegate => {
                trim_non_empty(entry.sub_agent_model.as_deref()).or_else(|| trim_non_empty(entry.model_hint.as_deref()))
            }
            TaskIntent::Simple | TaskIntent::Stream => trim_non_empty(entry.model_hint.as_deref()),
        };

        return ClassifyResult {
            intent,
            model_hint,
            reason: format!("matched keywords {:?} (priority {})", entry.keywords, entry.priority),
        };
    }

    ClassifyResult {
        intent: TaskIntent::from(routing_cfg.default_intent),
        model_hint: Option::None,
        reason: String::from("no task_routing rule matched; using default intent"),
    }
}

#[cfg(test)] // classifier-tests
mod tests {
    use super::*;
    use crate::config::schema::{ClassificationRule, TaskRoutingRule};

    fn rule_with(
        target_hint: &str,
        kw_list: &[&str],
        pat_list: &[&str],
        min_bytes: Option<usize>,
        max_bytes: Option<usize>,
        prio: i32,
    ) -> ClassificationRule {
        let mut built = ClassificationRule::default();
        built.hint = String::from(target_hint);
        built.keywords = kw_list.iter().map(|s| String::from(*s)).collect();
        built.patterns = pat_list.iter().map(|s| String::from(*s)).collect();
        built.min_length = min_bytes;
        built.max_length = max_bytes;
        built.priority = prio;
        built
    }

    #[core::prelude::v1::test]
    fn query_classifier_evaluates_keywords_patterns_lengths_and_priorities() {
        let empty_cfg = QueryClassificationConfig { rules: Vec::new() };
        assert_eq!(classify(&empty_cfg, "hello"), Option::None, "test: empty ruleset");

        let kw_cfg = QueryClassificationConfig {
            rules: vec![rule_with("fast-tier", &["greet"], &[], Option::None, Option::None, 0)],
        };
        let kw_hit = classify(&kw_cfg, "GREETINGS operator");
        assert_eq!(kw_hit.as_deref(), Some("fast-tier"), "test: keyword hit");
        let kw_miss = classify(&kw_cfg, "unrelated prompt");
        assert_eq!(kw_miss, Option::None, "test: non-matching input");

        let pat_cfg = QueryClassificationConfig {
            rules: vec![rule_with("code-tier", &[], &["pub fn "], Option::None, Option::None, 0)],
        };
        let pat_hit = classify(&pat_cfg, "pub fn entry()");
        assert_eq!(pat_hit.as_deref(), Some("code-tier"), "test: exact-case pattern");
        let pat_miss = classify(&pat_cfg, "PUB FN ENTRY()");
        assert_eq!(pat_miss, Option::None, "test: case-sensitive pattern rejects");

        let bounded_cfg = QueryClassificationConfig {
            rules: vec![
                rule_with("short-fast", &["ping"], &[], Option::None, Some(8), 1),
                rule_with("deep-reason", &["derive"], &[], Some(18), Option::None, 1),
            ],
        };
        let hit_short = classify(&bounded_cfg, "ping");
        assert_eq!(hit_short.as_deref(), Some("short-fast"), "test: within max");
        let miss_long = classify(&bounded_cfg, "ping with extra words beyond limit");
        assert_eq!(miss_long, Option::None, "test: exceeds max");
        let miss_short = classify(&bounded_cfg, "derive");
        assert_eq!(miss_short, Option::None, "test: below min");
        let hit_long = classify(&bounded_cfg, "derive the complete invariant proof");
        assert_eq!(hit_long.as_deref(), Some("deep-reason"), "test: meets min");

        let prio_cfg = QueryClassificationConfig {
            rules: vec![
                rule_with("low-prio", &["refactor"], &[], Option::None, Option::None, 2),
                rule_with("high-prio", &["refactor"], &[], Option::None, Option::None, 20),
            ],
        };
        assert_eq!(
            classify(&prio_cfg, "refactor module").as_deref(),
            Some("high-prio"),
            "test: higher priority wins"
        );
    }

    #[core::prelude::v1::test]
    fn task_intent_classifier_selects_highest_priority_delegate_or_default() {
        let routing = TaskRoutingConfig {
            default_intent: TaskRoutingIntentConfig::Simple,
            rules: vec![
                TaskRoutingRule {
                    keywords: vec![String::from("audit")],
                    intent: TaskRoutingIntentConfig::Stream,
                    model_hint: Some(String::from("stream-tier")),
                    sub_agent_model: Option::None,
                    priority: 3,
                },
                TaskRoutingRule {
                    keywords: vec![String::from("audit"), String::from("patch")],
                    intent: TaskRoutingIntentConfig::Delegate,
                    model_hint: Option::None,
                    sub_agent_model: Some(String::from("delegate-tier-model")),
                    priority: 15,
                },
            ],
        };

        let matched = classify_intent(&routing, "please audit and patch the adapter");
        assert_eq!(matched.intent, TaskIntent::Delegate, "test: highest priority rule wins");
        assert_eq!(
            matched.model_hint.as_deref(),
            Some("delegate-tier-model"),
            "test: delegate rule uses sub_agent_model"
        );

        let fallback_cfg = TaskRoutingConfig {
            default_intent: TaskRoutingIntentConfig::Simple,
            rules: Vec::new(),
        };
        let fallback = classify_intent(&fallback_cfg, "ordinary question");
        assert_eq!(
            fallback.intent,
            TaskIntent::Simple,
            "test: falls back to default_intent"
        );
        assert!(fallback.model_hint.is_none(), "test: fallback carries no model_hint");
    }
}
