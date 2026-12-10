//! Clean-room AIEOS v1.1 identity parser, normalizer, and prompt formatter.

use crate::config::IdentityConfig;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// Top-level AIEOS v1.1 document representation.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AieosIdentity {
    #[serde(default)]
    pub identity: Option<IdentitySection>,
    #[serde(default)]
    pub psychology: Option<PsychologySection>,
    #[serde(default)]
    pub linguistics: Option<LinguisticsSection>,
    #[serde(default)]
    pub motivations: Option<MotivationsSection>,
    #[serde(default)]
    pub capabilities: Option<CapabilitiesSection>,
    #[serde(default)]
    pub physicality: Option<PhysicalitySection>,
    #[serde(default)]
    pub history: Option<HistorySection>,
    #[serde(default)]
    pub interests: Option<InterestsSection>,
}

/// Core biographical attributes of an AIEOS entity.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IdentitySection {
    #[serde(default)]
    pub names: Option<Names>,
    #[serde(default)]
    pub bio: Option<String>,
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub residence: Option<String>,
}

/// Name fields within [`IdentitySection`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Names {
    #[serde(default)]
    pub first: Option<String>,
    #[serde(default)]
    pub last: Option<String>,
    #[serde(default)]
    pub nickname: Option<String>,
    #[serde(default)]
    pub full: Option<String>,
}

/// Cognitive and personality profile of an AIEOS entity.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PsychologySection {
    #[serde(default)]
    pub neural_matrix: Option<HashMap<String, f64>>,
    #[serde(default)]
    pub mbti: Option<String>,
    #[serde(default)]
    pub ocean: Option<OceanTraits>,
    #[serde(default)]
    pub moral_compass: Option<Vec<String>>,
}

/// Big-Five (OCEAN) personality dimensions.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OceanTraits {
    #[serde(default)]
    pub openness: Option<f64>,
    #[serde(default)]
    pub conscientiousness: Option<f64>,
    #[serde(default)]
    pub extraversion: Option<f64>,
    #[serde(default)]
    pub agreeableness: Option<f64>,
    #[serde(default)]
    pub neuroticism: Option<f64>,
}

/// Communication tone and lexical rules.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LinguisticsSection {
    #[serde(default)]
    pub style: Option<String>,
    #[serde(default)]
    pub formality: Option<String>,
    #[serde(default)]
    pub catchphrases: Option<Vec<String>>,
    #[serde(default)]
    pub forbidden_words: Option<Vec<String>>,
}

/// Objectives, drives, and avoidances.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MotivationsSection {
    #[serde(default)]
    pub core_drive: Option<String>,
    #[serde(default)]
    pub short_term_goals: Option<Vec<String>>,
    #[serde(default)]
    pub long_term_goals: Option<Vec<String>>,
    #[serde(default)]
    pub fears: Option<Vec<String>>,
}

/// Declared skills and accessible tool names.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CapabilitiesSection {
    #[serde(default)]
    pub skills: Option<Vec<String>>,
    #[serde(default)]
    pub tools: Option<Vec<String>>,
}

/// Visual presentation and portrait descriptors.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PhysicalitySection {
    #[serde(default)]
    pub appearance: Option<String>,
    #[serde(default)]
    pub avatar_description: Option<String>,
}

/// Backstory, academic background, and role.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HistorySection {
    #[serde(default)]
    pub origin_story: Option<String>,
    #[serde(default)]
    pub education: Option<Vec<String>>,
    #[serde(default)]
    pub occupation: Option<String>,
}

/// Personal pastimes, preferences, and routine.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InterestsSection {
    #[serde(default)]
    pub hobbies: Option<Vec<String>>,
    #[serde(default)]
    pub favorites: Option<HashMap<String, String>>,
    #[serde(default)]
    pub lifestyle: Option<String>,
}

/// Returns `true` when `cfg` selects `"aieos"` and supplies either a file path or inline JSON.
#[must_use]
pub fn is_aieos_configured(cfg: &IdentityConfig) -> bool {
    cfg.format == "aieos" && (cfg.aieos_path.is_some() || cfg.aieos_inline.is_some())
}

/// Load and normalize an [`AieosIdentity`] from `cfg` (preferring `aieos_path` over `aieos_inline`).
///
/// Returns `Ok(None)` whenever `cfg.format` is not `"aieos"`.
pub fn load_aieos_identity(cfg: &IdentityConfig, workspace_root: &Path) -> Result<Option<AieosIdentity>> {
    if cfg.format != "aieos" {
        return Ok(None);
    }

    if let Some(raw_path) = cfg.aieos_path.as_deref() {
        let candidate = Path::new(raw_path);
        let resolved: PathBuf = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            workspace_root.join(candidate)
        };
        let raw_json = std::fs::read_to_string(&resolved)
            .with_context(|| format!("unable to read AIEOS document at {}", resolved.display()))?;
        let parsed = decode_aieos_json(&raw_json)
            .with_context(|| format!("unable to decode AIEOS JSON from {}", resolved.display()))?;
        return Ok(Some(parsed));
    }

    if let Some(inline_json) = cfg.aieos_inline.as_deref() {
        let parsed = decode_aieos_json(inline_json).context("unable to decode inline AIEOS JSON")?;
        return Ok(Some(parsed));
    }

    bail!(
        "identity.format is 'aieos' without aieos_path or aieos_inline; configure either \
         `aieos_path = \"identity.json\"` or `aieos_inline = '{{\"identity\": {{...}}}}'` under [identity]"
    )
}

pub(crate) fn decode_aieos_json(raw: &str) -> Result<AieosIdentity> {
    let root: Value = serde_json::from_str(raw).context("malformed AIEOS JSON document")?;
    if !root.is_object() {
        bail!("AIEOS root value must be a JSON object");
    }
    Ok(extract_document(&root))
}

fn extract_document(root: &Value) -> AieosIdentity {
    AieosIdentity {
        identity: extract_identity(lookup(root, &["identity"])),
        psychology: extract_psychology(lookup(root, &["psychology"])),
        linguistics: extract_linguistics(lookup(root, &["linguistics"])),
        motivations: extract_motivations(lookup(root, &["motivations"])),
        capabilities: extract_capabilities(lookup(root, &["capabilities"])),
        physicality: extract_physicality(lookup(root, &["physicality"])),
        history: extract_history(lookup(root, &["history"])),
        interests: extract_interests(lookup(root, &["interests"])),
    }
}

fn extract_identity(node: Option<&Value>) -> Option<IdentitySection> {
    let section = node?;
    let names = extract_names(lookup(section, &["names"]));
    let bio = lookup(section, &["bio"]).and_then(coerce_prose);
    let origin = lookup(section, &["origin"]).and_then(coerce_prose);
    let residence = lookup(section, &["residence"]).and_then(coerce_prose);

    if names.is_none() && bio.is_none() && origin.is_none() && residence.is_none() {
        None
    } else {
        Some(IdentitySection {
            names,
            bio,
            origin,
            residence,
        })
    }
}

fn extract_names(node: Option<&Value>) -> Option<Names> {
    let obj = node?;
    let first = lookup(obj, &["first"]).and_then(coerce_scalar);
    let last = lookup(obj, &["last"]).and_then(coerce_scalar);
    let nickname = lookup(obj, &["nickname"]).and_then(coerce_scalar);
    let full = lookup(obj, &["full"])
        .and_then(coerce_scalar)
        .or_else(|| match (&first, &last) {
            (Some(given), Some(family)) => Some(format!("{given} {family}")),
            _ => None,
        });

    if first.is_none() && last.is_none() && nickname.is_none() && full.is_none() {
        None
    } else {
        Some(Names {
            first,
            last,
            nickname,
            full,
        })
    }
}

fn extract_psychology(node: Option<&Value>) -> Option<PsychologySection> {
    let section = node?;
    let neural_matrix = lookup(section, &["neural_matrix"]).and_then(collect_weight_map);
    let mbti = lookup(section, &["mbti"])
        .or_else(|| lookup(section, &["traits", "mbti"]))
        .and_then(coerce_scalar);
    let ocean = lookup(section, &["ocean"])
        .or_else(|| lookup(section, &["traits", "ocean"]))
        .and_then(extract_ocean);
    let moral_compass = lookup(section, &["moral_compass"])
        .map(extract_principles)
        .filter(|items| !items.is_empty());

    if neural_matrix.is_none() && mbti.is_none() && ocean.is_none() && moral_compass.is_none() {
        None
    } else {
        Some(PsychologySection {
            neural_matrix,
            mbti,
            ocean,
            moral_compass,
        })
    }
}

fn extract_ocean(node: &Value) -> Option<OceanTraits> {
    let fields = node.as_object()?;
    let ocean = OceanTraits {
        openness: fields.get("openness").and_then(coerce_f64),
        conscientiousness: fields.get("conscientiousness").and_then(coerce_f64),
        extraversion: fields.get("extraversion").and_then(coerce_f64),
        agreeableness: fields.get("agreeableness").and_then(coerce_f64),
        neuroticism: fields.get("neuroticism").and_then(coerce_f64),
    };
    let any_present = [
        ocean.openness,
        ocean.conscientiousness,
        ocean.extraversion,
        ocean.agreeableness,
        ocean.neuroticism,
    ]
    .into_iter()
    .any(|score| score.is_some());

    any_present.then_some(ocean)
}

fn extract_principles(node: &Value) -> Vec<String> {
    let Some(fields) = node.as_object() else {
        return collect_string_items(node);
    };

    let mut items = Vec::new();
    if let Some(alignment) = fields.get("alignment").and_then(coerce_scalar) {
        items.push(format!("Alignment: {alignment}"));
    }
    if let Some(core_values) = fields.get("core_values") {
        items.extend(collect_string_items(core_values));
    }
    if let Some(resolution) = fields.get("conflict_resolution_style").and_then(coerce_scalar) {
        items.push(format!("Conflict Style: {resolution}"));
    }
    if items.is_empty() {
        items.extend(collect_string_items(node));
    }
    unique_trimmed(items)
}

fn extract_linguistics(node: Option<&Value>) -> Option<LinguisticsSection> {
    let section = node?;
    let style = lookup(section, &["style"])
        .and_then(coerce_prose)
        .or_else(|| lookup_list(section, &["text_style", "style_descriptors"]).map(|items| items.join(", ")));
    let formality = lookup(section, &["formality"]).and_then(coerce_prose).or_else(|| {
        lookup(section, &["text_style", "formality_level"]).and_then(|val| {
            coerce_f64(val)
                .map(|score| format!("{score:.2}"))
                .or_else(|| coerce_prose(val))
        })
    });
    let catchphrases =
        lookup_list(section, &["catchphrases"]).or_else(|| lookup_list(section, &["idiolect", "catchphrases"]));
    let forbidden_words =
        lookup_list(section, &["forbidden_words"]).or_else(|| lookup_list(section, &["idiolect", "forbidden_words"]));

    if style.is_none() && formality.is_none() && catchphrases.is_none() && forbidden_words.is_none() {
        None
    } else {
        Some(LinguisticsSection {
            style,
            formality,
            catchphrases,
            forbidden_words,
        })
    }
}

fn extract_motivations(node: Option<&Value>) -> Option<MotivationsSection> {
    let section = node?;
    let core_drive = lookup(section, &["core_drive"]).and_then(coerce_prose);
    let short_term_goals =
        lookup_list(section, &["short_term_goals"]).or_else(|| lookup_list(section, &["goals", "short_term"]));
    let long_term_goals =
        lookup_list(section, &["long_term_goals"]).or_else(|| lookup_list(section, &["goals", "long_term"]));
    let fears = lookup(section, &["fears"]).and_then(|fear_node| {
        let raw_items = if fear_node.is_object() {
            let mut merged = lookup_list(section, &["fears", "rational"]).unwrap_or_default();
            if let Some(irrational) = lookup_list(section, &["fears", "irrational"]) {
                merged.extend(irrational);
            }
            if merged.is_empty() {
                collect_string_items(fear_node)
            } else {
                merged
            }
        } else {
            collect_string_items(fear_node)
        };
        let cleaned = unique_trimmed(raw_items);
        (!cleaned.is_empty()).then_some(cleaned)
    });

    if core_drive.is_none() && short_term_goals.is_none() && long_term_goals.is_none() && fears.is_none() {
        None
    } else {
        Some(MotivationsSection {
            core_drive,
            short_term_goals,
            long_term_goals,
            fears,
        })
    }
}

fn extract_capabilities(node: Option<&Value>) -> Option<CapabilitiesSection> {
    let section = node?;
    let skills = lookup_list(section, &["skills"]);
    let tools = lookup_list(section, &["tools"]);
    if skills.is_none() && tools.is_none() {
        None
    } else {
        Some(CapabilitiesSection { skills, tools })
    }
}

fn extract_physicality(node: Option<&Value>) -> Option<PhysicalitySection> {
    let section = node?;
    let appearance = lookup(section, &["appearance"]).and_then(coerce_prose).or_else(|| {
        let mut parts = Vec::new();
        if let Some(shape) = lookup(section, &["face", "shape"]).and_then(coerce_scalar) {
            parts.push(format!("Face shape: {shape}"));
        }
        if let Some(build) = lookup(section, &["body", "build_description"]).and_then(coerce_scalar) {
            parts.push(format!("Build: {build}"));
        }
        if let Some(archetype) = lookup(section, &["style", "aesthetic_archetype"]).and_then(coerce_scalar) {
            parts.push(format!("Aesthetic: {archetype}"));
        }
        (!parts.is_empty()).then(|| parts.join("; "))
    });
    let avatar_description = lookup(section, &["avatar_description"])
        .or_else(|| lookup(section, &["image_prompts", "portrait"]))
        .and_then(coerce_prose);

    if appearance.is_none() && avatar_description.is_none() {
        None
    } else {
        Some(PhysicalitySection {
            appearance,
            avatar_description,
        })
    }
}

fn extract_history(node: Option<&Value>) -> Option<HistorySection> {
    let section = node?;
    let origin_story = lookup(section, &["origin_story"]).and_then(coerce_prose);
    let education = lookup_list(section, &["education"]);
    let occupation = lookup(section, &["occupation"]).and_then(coerce_prose);
    if origin_story.is_none() && education.is_none() && occupation.is_none() {
        None
    } else {
        Some(HistorySection {
            origin_story,
            education,
            occupation,
        })
    }
}

fn extract_interests(node: Option<&Value>) -> Option<InterestsSection> {
    let section = node?;
    let hobbies = lookup_list(section, &["hobbies"]);
    let favorites = lookup(section, &["favorites"]).and_then(collect_text_map);
    let lifestyle = lookup(section, &["lifestyle"]).and_then(coerce_prose);
    if hobbies.is_none() && favorites.is_none() && lifestyle.is_none() {
        None
    } else {
        Some(InterestsSection {
            hobbies,
            favorites,
            lifestyle,
        })
    }
}

fn lookup<'a>(root: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    let mut cursor = root;
    for key in keys {
        cursor = cursor.as_object()?.get(*key)?;
    }
    Some(cursor)
}

fn lookup_list(root: &Value, keys: &[&str]) -> Option<Vec<String>> {
    let items = collect_string_items(lookup(root, keys)?);
    (!items.is_empty()).then_some(items)
}

fn coerce_scalar(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => {
            let clean = s.trim();
            (!clean.is_empty()).then(|| clean.to_owned())
        }
        Value::Number(num) => Some(num.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        Value::Null | Value::Array(_) | Value::Object(_) => None,
    }
}

fn coerce_f64(val: &Value) -> Option<f64> {
    match val {
        Value::Number(num) => num.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        Value::Null | Value::Bool(_) | Value::Array(_) | Value::Object(_) => None,
    }
}

fn coerce_prose(val: &Value) -> Option<String> {
    match val {
        Value::Null => None,
        Value::String(_) | Value::Number(_) | Value::Bool(_) => coerce_scalar(val),
        Value::Array(_) => {
            let items = collect_string_items(val);
            (!items.is_empty()).then(|| items.join(", "))
        }
        Value::Object(fields) => flatten_object_prose(fields),
    }
}

fn flatten_object_prose(fields: &Map<String, Value>) -> Option<String> {
    let mut clauses = Vec::new();
    collect_object_clauses("", fields, &mut clauses);
    (!clauses.is_empty()).then(|| clauses.join("; "))
}

fn collect_object_clauses(prefix: &str, fields: &Map<String, Value>, out: &mut Vec<String>) {
    for (raw_key, entry) in fields {
        if raw_key.starts_with('@') {
            continue;
        }
        let words = raw_key.replace('_', " ");
        let heading = if prefix.is_empty() {
            words
        } else {
            format!("{prefix} {words}")
        };
        match entry {
            Value::Object(nested) => collect_object_clauses(&heading, nested, out),
            Value::Array(_) => {
                let items = collect_string_items(entry);
                if !items.is_empty() {
                    out.push(format!("{heading}: {}", items.join(", ")));
                }
            }
            _ => {
                if let Some(scalar) = coerce_scalar(entry) {
                    out.push(format!("{heading}: {scalar}"));
                }
            }
        }
    }
}

fn collect_string_items(val: &Value) -> Vec<String> {
    let mut raw = Vec::new();
    match val {
        Value::Array(seq) => {
            for element in seq {
                raw.extend(collect_string_items(element));
            }
        }
        Value::Object(fields) => {
            let picked = fields
                .get("name")
                .and_then(coerce_scalar)
                .or_else(|| fields.get("title").and_then(coerce_scalar))
                .or_else(|| flatten_object_prose(fields));
            if let Some(item) = picked {
                raw.push(item);
            }
        }
        _ => {
            if let Some(item) = coerce_scalar(val) {
                raw.push(item);
            }
        }
    }
    unique_trimmed(raw)
}

fn unique_trimmed(candidates: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for entry in candidates {
        let clean = entry.trim();
        if clean.is_empty() {
            continue;
        }
        if !out.iter().any(|seen| seen.eq_ignore_ascii_case(clean)) {
            out.push(clean.to_owned());
        }
    }
    out
}

fn collect_weight_map(val: &Value) -> Option<HashMap<String, f64>> {
    let fields = val.as_object()?;
    let mut weights = HashMap::new();
    for (key, entry) in fields {
        if !key.starts_with('@')
            && let Some(score) = coerce_f64(entry)
        {
            weights.insert(key.clone(), score);
        }
    }
    (!weights.is_empty()).then_some(weights)
}

fn collect_text_map(val: &Value) -> Option<HashMap<String, String>> {
    let fields = val.as_object()?;
    let mut table = HashMap::new();
    for (key, entry) in fields {
        if !key.starts_with('@')
            && let Some(text) = coerce_prose(entry)
        {
            table.insert(key.clone(), text);
        }
    }
    (!table.is_empty()).then_some(table)
}

/// Render a structured Markdown system-prompt block from an [`AieosIdentity`].
#[must_use]
pub fn aieos_to_system_prompt(doc: &AieosIdentity) -> String {
    let mut out = String::new();

    if let Some(id) = &doc.identity {
        render_identity_block(&mut out, id);
    }
    if let Some(psych) = &doc.psychology {
        render_psychology_block(&mut out, psych);
    }
    if let Some(ling) = &doc.linguistics {
        render_linguistics_block(&mut out, ling);
    }
    if let Some(mot) = &doc.motivations {
        render_motivations_block(&mut out, mot);
    }
    if let Some(cap) = &doc.capabilities {
        render_capabilities_block(&mut out, cap);
    }
    if let Some(hist) = &doc.history {
        render_history_block(&mut out, hist);
    }
    if let Some(phys) = &doc.physicality {
        render_physicality_block(&mut out, phys);
    }
    if let Some(intr) = &doc.interests {
        render_interests_block(&mut out, intr);
    }

    out.trim().to_owned()
}

fn render_identity_block(out: &mut String, id: &IdentitySection) {
    out.push_str("## Identity\n\n");
    if let Some(names) = &id.names {
        match (&names.first, &names.last, &names.full) {
            (Some(given), Some(family), _) => {
                let _ = writeln!(out, "**Name:** {given}");
                let _ = writeln!(out, "**Full Name:** {given} {family}");
            }
            (Some(given), None, _) => {
                let _ = writeln!(out, "**Name:** {given}");
            }
            (None, _, Some(combined)) => {
                let _ = writeln!(out, "**Name:** {combined}");
            }
            (None, _, None) => {}
        }
        if let Some(alias) = &names.nickname {
            let _ = writeln!(out, "**Nickname:** {alias}");
        }
    }
    write_labeled_line(out, "Bio", id.bio.as_deref());
    write_labeled_line(out, "Origin", id.origin.as_deref());
    write_labeled_line(out, "Residence", id.residence.as_deref());
    out.push('\n');
}

fn render_psychology_block(out: &mut String, psych: &PsychologySection) {
    out.push_str("## Personality\n\n");
    write_labeled_line(out, "MBTI", psych.mbti.as_deref());

    if let Some(ocean) = &psych.ocean {
        out.push_str("**OCEAN Traits:**\n");
        for (label, score) in [
            ("Openness", ocean.openness),
            ("Conscientiousness", ocean.conscientiousness),
            ("Extraversion", ocean.extraversion),
            ("Agreeableness", ocean.agreeableness),
            ("Neuroticism", ocean.neuroticism),
        ] {
            if let Some(val) = score {
                let _ = writeln!(out, "- {label}: {val:.2}");
            }
        }
    }

    if let Some(weights) = &psych.neural_matrix
        && !weights.is_empty()
    {
        out.push_str("\n**Neural Matrix (Cognitive Weights):**\n");
        let mut entries: Vec<(&str, f64)> = weights.iter().map(|(k, v)| (k.as_str(), *v)).collect();
        entries.sort_by(|left, right| left.0.cmp(right.0));
        for (dimension, score) in entries {
            let _ = writeln!(out, "- {dimension}: {score:.2}");
        }
    }

    write_bullet_section(out, "\n**Moral Compass:**\n", psych.moral_compass.as_deref(), false);
    out.push('\n');
}

fn render_linguistics_block(out: &mut String, ling: &LinguisticsSection) {
    out.push_str("## Communication Style\n\n");
    write_labeled_line(out, "Style", ling.style.as_deref());
    write_labeled_line(out, "Formality Level", ling.formality.as_deref());
    write_bullet_section(out, "**Catchphrases:**\n", ling.catchphrases.as_deref(), true);
    write_bullet_section(
        out,
        "\n**Words/Phrases to Avoid:**\n",
        ling.forbidden_words.as_deref(),
        false,
    );
    out.push('\n');
}

fn render_motivations_block(out: &mut String, mot: &MotivationsSection) {
    out.push_str("## Motivations\n\n");
    write_labeled_line(out, "Core Drive", mot.core_drive.as_deref());
    write_bullet_section(out, "**Short-term Goals:**\n", mot.short_term_goals.as_deref(), false);
    write_bullet_section(out, "\n**Long-term Goals:**\n", mot.long_term_goals.as_deref(), false);
    write_bullet_section(out, "\n**Fears/Avoidances:**\n", mot.fears.as_deref(), false);
    out.push('\n');
}

fn render_capabilities_block(out: &mut String, cap: &CapabilitiesSection) {
    out.push_str("## Capabilities\n\n");
    write_bullet_section(out, "**Skills:**\n", cap.skills.as_deref(), false);
    write_bullet_section(out, "\n**Tools Access:**\n", cap.tools.as_deref(), false);
    out.push('\n');
}

fn render_history_block(out: &mut String, hist: &HistorySection) {
    out.push_str("## Background\n\n");
    write_labeled_line(out, "Origin Story", hist.origin_story.as_deref());
    write_bullet_section(out, "**Education:**\n", hist.education.as_deref(), false);
    if let Some(role) = hist.occupation.as_deref() {
        let _ = writeln!(out, "\n**Occupation:** {role}");
    }
    out.push('\n');
}

fn render_physicality_block(out: &mut String, phys: &PhysicalitySection) {
    out.push_str("## Appearance\n\n");
    if let Some(desc) = phys.appearance.as_deref() {
        let _ = writeln!(out, "{desc}");
    }
    write_labeled_line(out, "Avatar Description", phys.avatar_description.as_deref());
    out.push('\n');
}

fn render_interests_block(out: &mut String, intr: &InterestsSection) {
    out.push_str("## Interests\n\n");
    write_bullet_section(out, "**Hobbies:**\n", intr.hobbies.as_deref(), false);

    if let Some(favs) = &intr.favorites
        && !favs.is_empty()
    {
        out.push_str("\n**Favorites:**\n");
        let mut pairs: Vec<(&str, &str)> = favs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        pairs.sort_by(|left, right| left.0.cmp(right.0));
        for (topic, choice) in pairs {
            let _ = writeln!(out, "- {topic}: {choice}");
        }
    }

    if let Some(routine) = intr.lifestyle.as_deref() {
        let _ = writeln!(out, "\n**Lifestyle:** {routine}");
    }
    out.push('\n');
}

fn write_labeled_line(out: &mut String, label: &str, value: Option<&str>) {
    if let Some(text) = value {
        let _ = writeln!(out, "**{label}:** {text}");
    }
}

fn write_bullet_section(out: &mut String, heading: &str, items: Option<&[String]>, quoted: bool) {
    let Some(list) = items.filter(|slice| !slice.is_empty()) else {
        return;
    };
    out.push_str(heading);
    for entry in list {
        if quoted {
            let _ = writeln!(out, "- \"{entry}\"");
        } else {
            let _ = writeln!(out, "- {entry}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserializes_minimal_and_empty_documents() {
        let doc: AieosIdentity =
            serde_json::from_str(r#"{"identity":{"names":{"first":"PRXAgent"}}}"#).expect("test: minimal AIEOS JSON");
        let first = doc.identity.and_then(|sec| sec.names).and_then(|n| n.first);
        assert_eq!(first.as_deref(), Some("PRXAgent"), "minimal first name should parse");

        let blank: AieosIdentity =
            serde_json::from_str(r#"{"identity":null,"psychology":null}"#).expect("test: null sections");
        assert!(
            blank.identity.is_none(),
            "null identity section must deserialize as None"
        );
        assert!(
            blank.psychology.is_none(),
            "null psychology section must deserialize as None"
        );
    }

    #[test]
    fn renders_all_markdown_sections_in_deterministic_order() {
        let mut weights = HashMap::new();
        weights.insert("zeta".to_owned(), 0.15);
        weights.insert("alpha".to_owned(), 0.92);

        let mut favs = HashMap::new();
        favs.insert("tool".to_owned(), "cargo".to_owned());
        favs.insert("lang".to_owned(), "rust".to_owned());

        let doc = AieosIdentity {
            identity: Some(IdentitySection {
                names: Some(Names {
                    first: Some("PRXAgent".to_owned()),
                    last: Some("Core".to_owned()),
                    nickname: Some("prx_bot".to_owned()),
                    full: None,
                }),
                bio: Some("Autonomous runtime agent.".to_owned()),
                origin: Some("prx_workspace".to_owned()),
                residence: Some("prx_node".to_owned()),
            }),
            psychology: Some(PsychologySection {
                neural_matrix: Some(weights),
                mbti: Some("INTJ".to_owned()),
                ocean: Some(OceanTraits {
                    openness: Some(0.85),
                    conscientiousness: Some(0.90),
                    ..OceanTraits::default()
                }),
                moral_compass: Some(vec!["Verify inputs".to_owned()]),
            }),
            linguistics: Some(LinguisticsSection {
                style: Some("direct".to_owned()),
                formality: Some("neutral".to_owned()),
                catchphrases: Some(vec!["Ready.".to_owned()]),
                forbidden_words: Some(vec!["guess".to_owned()]),
            }),
            motivations: Some(MotivationsSection {
                core_drive: Some("Reliable execution".to_owned()),
                short_term_goals: Some(vec!["Complete task".to_owned()]),
                long_term_goals: Some(vec!["Maintain stability".to_owned()]),
                fears: Some(vec!["Data corruption".to_owned()]),
            }),
            capabilities: Some(CapabilitiesSection {
                skills: Some(vec!["diagnostics".to_owned()]),
                tools: Some(vec!["shell".to_owned()]),
            }),
            physicality: Some(PhysicalitySection {
                appearance: Some("Terminal glyph".to_owned()),
                avatar_description: Some("Monochrome emblem".to_owned()),
            }),
            history: Some(HistorySection {
                origin_story: Some("Initialized in workspace".to_owned()),
                education: Some(vec!["Systems engineering".to_owned()]),
                occupation: Some("Runtime operator".to_owned()),
            }),
            interests: Some(InterestsSection {
                hobbies: Some(vec!["benchmarking".to_owned()]),
                favorites: Some(favs),
                lifestyle: Some("Event-driven".to_owned()),
            }),
        };

        let rendered = aieos_to_system_prompt(&doc);
        for expected in [
            "## Identity",
            "**Name:** PRXAgent",
            "**Full Name:** PRXAgent Core",
            "**Nickname:** prx_bot",
            "## Personality",
            "**MBTI:** INTJ",
            "- Openness: 0.85",
            "## Communication Style",
            "- \"Ready.\"",
            "**Words/Phrases to Avoid:**",
            "## Motivations",
            "## Capabilities",
            "## Background",
            "## Appearance",
            "## Interests",
        ] {
            assert!(
                rendered.contains(expected),
                "missing expected prompt fragment: {expected}"
            );
        }

        let alpha_idx = rendered.find("- alpha: 0.92").expect("test: alpha weight present");
        let zeta_idx = rendered.find("- zeta: 0.15").expect("test: zeta weight present");
        assert!(alpha_idx < zeta_idx, "neural_matrix keys must sort lexicographically");

        let lang_idx = rendered.find("- lang: rust").expect("test: lang favorite present");
        let tool_idx = rendered.find("- tool: cargo").expect("test: tool favorite present");
        assert!(lang_idx < tool_idx, "favorites keys must sort lexicographically");
    }

    #[test]
    fn empty_document_renders_empty_prompt() {
        assert!(
            aieos_to_system_prompt(&AieosIdentity::default()).is_empty(),
            "all-None AieosIdentity must produce an empty string"
        );
    }

    #[test]
    fn normalizes_nested_generator_schema_and_loads_from_disk() {
        let nested = r#"{
            "identity": {
                "names": { "first": "PRXAgent", "last": "Runtime" },
                "bio": { "role": "autonomous", "revision": 2 },
                "origin": { "domain": "prx_project" }
            },
            "psychology": {
                "traits": {
                    "mbti": "ENTP",
                    "ocean": { "openness": 0.75 }
                },
                "moral_compass": {
                    "alignment": "Principled",
                    "core_values": ["Determinism", "Clarity"],
                    "conflict_resolution_style": "Evidence-based"
                }
            },
            "linguistics": {
                "text_style": {
                    "formality_level": 0.6,
                    "style_descriptors": ["Concise", "Exact"]
                },
                "idiolect": {
                    "catchphrases": ["Proceeding"],
                    "forbidden_words": ["placeholder"]
                }
            },
            "motivations": {
                "goals": { "short_term": ["Verify build"], "long_term": ["Zero defects"] },
                "fears": { "rational": ["Silent truncation"], "irrational": ["Bit flips"] }
            },
            "capabilities": {
                "skills": [{ "name": "Rust" }, { "title": "SQLite" }],
                "tools": ["file_read"]
            },
            "physicality": {
                "face": { "shape": "angular" },
                "image_prompts": { "portrait": "Geometric emblem" }
            }
        }"#;

        let dir = tempfile::tempdir().expect("test: temp workspace");
        std::fs::write(dir.path().join("agent_aieos.json"), nested).expect("test: write fixture");

        let cfg = IdentityConfig {
            format: "aieos".to_owned(),
            aieos_path: Some("agent_aieos.json".to_owned()),
            aieos_inline: None,
        };
        assert!(
            is_aieos_configured(&cfg),
            "aieos format with path must report configured"
        );

        let loaded = load_aieos_identity(&cfg, dir.path())
            .expect("test: load AIEOS")
            .expect("test: AIEOS identity present");

        let psych = loaded.psychology.as_ref().expect("test: psychology normalized");
        assert_eq!(psych.mbti.as_deref(), Some("ENTP"), "nested traits.mbti must normalize");
        assert!(
            psych
                .moral_compass
                .as_ref()
                .is_some_and(|v| v.contains(&"Alignment: Principled".to_owned())),
            "alignment object field must normalize into moral_compass"
        );

        let prompt = aieos_to_system_prompt(&loaded);
        assert!(prompt.contains("- Rust"), "object skill entry should flatten to name");
        assert!(
            prompt.contains("Geometric emblem"),
            "portrait prompt should map to avatar"
        );
    }

    #[test]
    fn configuration_detection_checks_format_and_source() {
        let non_aieos = IdentityConfig {
            format: "openclaw".to_owned(),
            aieos_path: Some("identity.json".to_owned()),
            aieos_inline: None,
        };
        assert!(!is_aieos_configured(&non_aieos), "non-aieos format must return false");

        let unconfigured = IdentityConfig {
            format: "aieos".to_owned(),
            aieos_path: None,
            aieos_inline: None,
        };
        assert!(!is_aieos_configured(&unconfigured), "missing source must return false");
    }
}
