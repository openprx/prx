use crate::memory::principal::Principal;
use anyhow::Result;
use chrono::Utc;
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Topic {
    pub id: String,
    pub title: String,
    pub project: Option<String>,
    pub external_id: Option<String>,
    pub fingerprint: Option<String>,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopicMemory {
    pub id: String,
    pub key: String,
    pub content: String,
    pub created_at: String,
}

pub fn create_topic(
    conn: &Connection,
    title: &str,
    project: Option<&str>,
    external_id: Option<&str>,
    fingerprint: &str,
    ma_scope_id: Option<&str>,
) -> Result<String> {
    let now = Utc::now().to_rfc3339();
    let topic_id = Uuid::new_v4().to_string();
    let guard = " WHERE (topics.ma_scope_id IS excluded.ma_scope_id OR EXISTS(SELECT 1 FROM agent_scopes o JOIN agent_scopes n ON n.scope_id=excluded.ma_scope_id WHERE o.scope_id=topics.ma_scope_id AND o.workspace_id=n.workspace_id AND o.owner_id=n.owner_id AND o.agent_key=n.agent_key AND o.incarnation=n.incarnation) OR (topics.ma_scope_id IS NULL AND excluded.ma_scope_id IN (SELECT scope_id FROM agent_scopes WHERE agent_key='m')) OR (excluded.ma_scope_id IS NULL AND EXISTS(SELECT 1 FROM agent_scopes o WHERE o.scope_id=topics.ma_scope_id AND o.agent_key='m')))";
    let coalesce = "ma_scope_id = COALESCE(excluded.ma_scope_id, topics.ma_scope_id)";

    if let Some(external_id) = external_id {
        let external_project = canonical_project_for_external(project);
        let id: String = conn.query_row(
            &format!(
                "INSERT INTO topics (id, title, project, external_id, fingerprint, status, created_at, updated_at, ma_scope_id)
             VALUES (?1, ?2, ?3, ?4, ?5, 'open', ?6, ?7, ?8)
             ON CONFLICT(project, external_id) DO UPDATE SET updated_at = excluded.updated_at, {coalesce}
             {guard}
             RETURNING id"
            ),
            params![
                &topic_id,
                title,
                external_project,
                external_id,
                fingerprint,
                &now,
                &now,
                ma_scope_id
            ],
            |row| row.get(0),
        )?;
        return Ok(id);
    }

    let id: String = conn.query_row(
        &format!(
            "INSERT INTO topics (id, title, project, external_id, fingerprint, status, created_at, updated_at, ma_scope_id)
         VALUES (?1, ?2, ?3, ?4, ?5, 'open', ?6, ?7, ?8)
         ON CONFLICT(fingerprint) DO UPDATE SET updated_at = excluded.updated_at, {coalesce}
         {guard}
         RETURNING id"
        ),
        params![&topic_id, title, project, external_id, fingerprint, &now, &now, ma_scope_id],
        |row| row.get(0),
    )?;
    Ok(id)
}

/// A memory write derives a topic from the memory's text (its title is a
/// prefix of the content). Once nothing references the topic any more, it
/// can be removed with its participants and aliases. Call within the write or
/// delete transaction after replacing or deleting all references.
///
/// The reference list matches the `memory_topic_orphaned` trigger
/// (`sqlite/rf_forget.rs`). Stores in other databases (the cron store and
/// `xin/tasks.db`) cannot be checked from here, so a `topic_id` they hold may
/// name a removed topic; readers treat it as no topic.
pub(crate) fn delete_orphan_topic(tx: &Connection, topic_id: &str) -> anyhow::Result<()> {
    let referenced: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM memories WHERE topic_id = ?1)
             OR EXISTS(SELECT 1 FROM documents WHERE topic_id = ?1)
             OR EXISTS(SELECT 1 FROM document_chunks WHERE topic_id = ?1)
             OR EXISTS(SELECT 1 FROM evolution_proposals WHERE topic_id = ?1)
             OR EXISTS(SELECT 1 FROM webhook_ingestions WHERE topic_id = ?1)
             OR EXISTS(SELECT 1 FROM topic_aliases WHERE to_topic_id = ?1)",
        params![topic_id],
        |row| row.get(0),
    )?;
    if referenced {
        return Ok(());
    }
    for statement in [
        "DELETE FROM topic_participants WHERE topic_id = ?1",
        "DELETE FROM topic_aliases WHERE from_topic_id = ?1",
    ] {
        tx.execute(statement, params![topic_id])?;
    }
    if tx.execute("DELETE FROM topics WHERE id = ?1", params![topic_id])? > 0 {
        tx.execute("INSERT INTO topics_fts(topics_fts) VALUES('rebuild')", [])?;
    }
    Ok(())
}

pub fn find_topic_by_external(conn: &Connection, external_id: &str) -> Result<Option<Topic>> {
    conn.query_row(
        "SELECT id, title, project, external_id, fingerprint, status, created_at, updated_at
         FROM topics
         WHERE external_id = ?1
         ORDER BY updated_at DESC
         LIMIT 1",
        params![external_id],
        map_topic,
    )
    .optional()
    .map_err(Into::into)
}

pub fn find_topic_by_project_and_external(
    conn: &Connection,
    project: Option<&str>,
    external_id: &str,
) -> Result<Option<Topic>> {
    let external_project = canonical_project_for_external(project);
    conn.query_row(
        "SELECT id, title, project, external_id, fingerprint, status, created_at, updated_at
         FROM topics
         WHERE external_id = ?1
           AND project = ?2
         ORDER BY updated_at DESC
         LIMIT 1",
        params![external_id, external_project],
        map_topic,
    )
    .optional()
    .map_err(Into::into)
}

pub fn find_topic_by_fingerprint(conn: &Connection, fingerprint: &str) -> Result<Option<Topic>> {
    conn.query_row(
        "SELECT id, title, project, external_id, fingerprint, status, created_at, updated_at
         FROM topics
         WHERE fingerprint = ?1
         LIMIT 1",
        params![fingerprint],
        map_topic,
    )
    .optional()
    .map_err(Into::into)
}

/// Topics matching any distinct term of `query`, best first. Each term is
/// queried once: FTS5 cost grows faster than linearly with the number of OR
/// terms, and a repeated term matches no other topic.
pub fn search_topics_fts(conn: &Connection, query: &str, limit: usize) -> Result<Vec<Topic>> {
    let fts_query = build_distinct_fts_query(query);
    if fts_query.is_empty() {
        return Ok(Vec::new());
    }

    #[allow(clippy::cast_possible_wrap)]
    let limit_i64 = limit as i64;
    let mut stmt = conn.prepare(
        "SELECT t.id, t.title, t.project, t.external_id, t.fingerprint, t.status, t.created_at, t.updated_at
         FROM topics_fts f
         JOIN topics t ON t.rowid = f.rowid
         WHERE topics_fts MATCH ?1
         ORDER BY bm25(topics_fts)
         LIMIT ?2",
    )?;

    let rows = match stmt.query_map(params![fts_query, limit_i64], map_topic) {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(error = %crate::agent::diagnostics::error_class(&error), "topic fts query rejected, skipping candidate lookup");
            return Ok(Vec::new());
        }
    };
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub fn update_topic_status(conn: &Connection, topic_id: &str, status: &str) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    conn.execute(
        "UPDATE topics
         SET status = ?1,
             updated_at = ?2,
             resolved_at = CASE
                 WHEN ?1 IN ('resolved', 'closed') THEN ?2
                 ELSE resolved_at
             END
         WHERE id = ?3",
        params![status, now, topic_id],
    )?;
    Ok(())
}

pub fn touch_topic(conn: &Connection, topic_id: &str) -> Result<()> {
    conn.execute(
        "UPDATE topics SET updated_at = ?1 WHERE id = ?2",
        params![Utc::now().to_rfc3339(), topic_id],
    )?;
    Ok(())
}

pub fn add_participant(conn: &Connection, topic_id: &str, user_id: &str, role: &str) -> Result<()> {
    let stamp: Option<String> = conn
        .query_row(
            "SELECT ma_scope_id FROM topics WHERE id = ?1",
            params![topic_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    let guard = " WHERE (topic_participants.ma_scope_id IS excluded.ma_scope_id OR EXISTS(SELECT 1 FROM agent_scopes o JOIN agent_scopes n ON n.scope_id=excluded.ma_scope_id WHERE o.scope_id=topic_participants.ma_scope_id AND o.workspace_id=n.workspace_id AND o.owner_id=n.owner_id AND o.agent_key=n.agent_key AND o.incarnation=n.incarnation) OR (topic_participants.ma_scope_id IS NULL AND excluded.ma_scope_id IN (SELECT scope_id FROM agent_scopes WHERE agent_key='m')) OR (excluded.ma_scope_id IS NULL AND EXISTS(SELECT 1 FROM agent_scopes o WHERE o.scope_id=topic_participants.ma_scope_id AND o.agent_key='m')))";
    conn.execute(
        &format!(
            "INSERT INTO topic_participants (topic_id, user_id, role, joined_at, ma_scope_id)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(topic_id, user_id) DO UPDATE SET
                role = excluded.role,
                ma_scope_id = COALESCE(excluded.ma_scope_id, topic_participants.ma_scope_id)
             {guard}"
        ),
        params![topic_id, user_id, role, Utc::now().to_rfc3339(), stamp],
    )?;
    Ok(())
}

/// Unstamped writers (webhook) may reuse NULL or Main topics, never Named.
pub fn unstamped_writer_may_use_topic(conn: &Connection, topic_id: &str) -> Result<bool> {
    topic_scope_reusable(conn, topic_id, None)
}

pub fn resolve_alias(conn: &Connection, topic_id: &str) -> Result<String> {
    let mut current = topic_id.to_string();
    let mut seen = HashSet::new();

    for _ in 0..16 {
        if !seen.insert(current.clone()) {
            break;
        }
        let next: Option<String> = conn
            .query_row(
                "SELECT to_topic_id FROM topic_aliases WHERE from_topic_id = ?1",
                params![&current],
                |row| row.get(0),
            )
            .optional()?;
        match next {
            Some(value) if value != current => current = value,
            _ => break,
        }
    }

    Ok(current)
}

pub fn query_topic_context(
    conn: &Connection,
    topic_id: &str,
    principal: &Principal,
    limit: usize,
) -> Result<Vec<TopicMemory>> {
    let real_topic_id = resolve_alias(conn, topic_id)?;
    let (scope_sql, scope_params) = principal.build_sql_scope();
    let sql = format!(
        "SELECT id, key, content, created_at
         FROM memories
         WHERE topic_id = ? AND ({scope_sql})
         ORDER BY created_at DESC
         LIMIT ?"
    );

    let mut params = Vec::with_capacity(scope_params.len() + 2);
    params.push(Value::from(real_topic_id));
    params.extend(scope_params);
    #[allow(clippy::cast_possible_wrap)]
    {
        params.push(Value::from(limit as i64));
    }

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(params), |row| {
        Ok(TopicMemory {
            id: row.get(0)?,
            key: row.get(1)?,
            content: row.get(2)?,
            created_at: row.get(3)?,
        })
    })?;

    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn topic_ma_scope(conn: &Connection, topic_id: &str) -> Result<Option<String>> {
    conn.query_row(
        "SELECT ma_scope_id FROM topics WHERE id = ?1",
        params![topic_id],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

fn writer_is_named(conn: &Connection, writer_scope: Option<&str>) -> Result<bool> {
    let Some(scope) = writer_scope else {
        return Ok(false);
    };
    let key: String = conn.query_row(
        "SELECT agent_key FROM agent_scopes WHERE scope_id = ?1",
        params![scope],
        |row| row.get(0),
    )?;
    Ok(key.starts_with("n:"))
}

fn topic_scope_reusable(conn: &Connection, topic_id: &str, writer_scope: Option<&str>) -> Result<bool> {
    let stored = topic_ma_scope(conn, topic_id)?;
    match (stored.as_deref(), writer_scope) {
        (None, None) => Ok(true),
        (Some(stored), Some(writer)) if stored == writer => Ok(true),
        (Some(stored), Some(writer)) => {
            let same: bool = conn.query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM agent_scopes o
                     JOIN agent_scopes n ON n.scope_id = ?2
                     WHERE o.scope_id = ?1
                       AND o.workspace_id = n.workspace_id
                       AND o.owner_id = n.owner_id
                       AND o.agent_key = n.agent_key
                       AND o.incarnation = n.incarnation
                 )",
                params![stored, writer],
                |row| row.get(0),
            )?;
            Ok(same)
        }
        (None, Some(writer)) => {
            if writer_is_named(conn, Some(writer))? {
                return Ok(false);
            }
            let is_main: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_scopes WHERE scope_id = ?1 AND agent_key = 'm')",
                params![writer],
                |row| row.get(0),
            )?;
            Ok(is_main)
        }
        (Some(stored), None) => {
            let is_main: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_scopes WHERE scope_id = ?1 AND agent_key = 'm')",
                params![stored],
                |row| row.get(0),
            )?;
            Ok(is_main)
        }
    }
}

fn reuse_topic(
    conn: &Connection,
    topic_id: &str,
    principal: &Principal,
    writer_scope: Option<&str>,
) -> Result<Option<String>> {
    let real_id = resolve_alias(conn, topic_id)?;
    if !topic_scope_reusable(conn, &real_id, writer_scope)? {
        tracing::warn!("memory topic resolve skipped: conflicting topic is not the writer's incarnation");
        return Ok(None);
    }
    if !writer_is_named(conn, writer_scope)? {
        add_participant(conn, &real_id, &principal.user_id, "participant")?;
    }
    touch_topic(conn, &real_id)?;
    Ok(Some(real_id))
}

pub fn resolve_topic(
    conn: &Connection,
    content: &str,
    principal: &Principal,
    writer_scope: Option<&str>,
) -> Result<Option<String>> {
    let candidates = topic_candidates(conn, content)?;
    resolve_topic_with_candidates(conn, content, principal, writer_scope, &candidates)
}

/// The full-text candidates [`resolve_topic`] considers for `content`. A
/// read only: a writer runs it on a reader before taking the write lock, so
/// the search never holds the writer.
pub fn topic_candidates(conn: &Connection, content: &str) -> Result<Vec<Topic>> {
    if !needs_topic(content) {
        return Ok(Vec::new());
    }
    search_topics_fts(conn, content, 5)
}

/// [`topic_candidates`] for a rewrite of the memory row `key`. When that row
/// already carries a topic whose normalised title equals this content's, the
/// row keeps it: that topic is the one candidate and the full-text search is
/// skipped. A session snapshot is rewritten under one key every turn and
/// keeps its title, so its search cost no longer grows with the transcript.
pub fn topic_candidates_for_row(conn: &Connection, key: &str, content: &str) -> Result<Vec<Topic>> {
    if !needs_topic(content) {
        return Ok(Vec::new());
    }
    let existing = conn
        .query_row(
            "SELECT t.id, t.title, t.project, t.external_id, t.fingerprint, t.status, t.created_at, t.updated_at
             FROM memories m JOIN topics t ON t.id = m.topic_id
             WHERE m.key = ?1",
            params![key],
            map_topic,
        )
        .optional()?;
    if let Some(topic) = existing
        && normalize_title(&topic.title) == normalize_title(&generate_topic_title(content))
    {
        return Ok(vec![topic]);
    }
    search_topics_fts(conn, content, 5)
}

/// [`resolve_topic`] with candidates found earlier by [`topic_candidates`].
/// A candidate removed since is skipped.
pub fn resolve_topic_with_candidates(
    conn: &Connection,
    content: &str,
    principal: &Principal,
    writer_scope: Option<&str>,
    candidates: &[Topic],
) -> Result<Option<String>> {
    if !needs_topic(content) {
        return Ok(None);
    }

    let project = infer_project(content);
    let external_id = extract_external_ref(content)?;

    if let Some(external_id) = external_id.as_deref() {
        let maybe_topic = find_topic_by_project_and_external(conn, project.as_deref(), external_id)?;

        if let Some(topic) = maybe_topic {
            return reuse_topic(conn, &topic.id, principal, writer_scope);
        }
    }

    let normalized_title = normalize_title(&generate_topic_title(content));
    for candidate in candidates
        .iter()
        .filter(|topic| normalize_title(&topic.title) == normalized_title)
    {
        let present: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM topics WHERE id = ?1)",
            params![&candidate.id],
            |row| row.get(0),
        )?;
        if present {
            return reuse_topic(conn, &candidate.id, principal, writer_scope);
        }
    }

    let title = generate_topic_title(content);
    let fingerprint = topic_fingerprint(project.as_deref(), &title);
    if let Some(existing) = find_topic_by_fingerprint(conn, &fingerprint)? {
        return reuse_topic(conn, &existing.id, principal, writer_scope);
    }
    if let Some(external_id) = external_id.as_deref()
        && let Some(existing) = find_topic_by_project_and_external(conn, project.as_deref(), external_id)?
    {
        return reuse_topic(conn, &existing.id, principal, writer_scope);
    }
    let topic_id = match create_topic(
        conn,
        &title,
        project.as_deref(),
        external_id.as_deref(),
        &fingerprint,
        writer_scope,
    ) {
        Ok(topic_id) => topic_id,
        Err(error) => {
            tracing::warn!(error = %crate::agent::diagnostics::error_class(&error), "memory topic resolve skipped");
            return Ok(None);
        }
    };
    if !writer_is_named(conn, writer_scope)? {
        add_participant(conn, &topic_id, &principal.user_id, "participant")?;
    }
    Ok(Some(topic_id))
}

pub fn needs_topic(content: &str) -> bool {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return false;
    }

    let lower = trimmed.to_lowercase();
    let len = trimmed.chars().count();
    if len < 15 {
        return TASK_WORDS.iter().any(|kw| lower.contains(kw));
    }

    if GREETINGS.iter().any(|greet| lower == *greet) {
        return false;
    }

    true
}

pub fn infer_project(content: &str) -> Option<String> {
    let lower = content.to_lowercase();
    // Match the more specific OpenPRX aliases before OpenPR: `openprx`
    // contains `openpr`, so the reverse order misclassifies PRX topics.
    if lower.contains("prx") || lower.contains("openprx") || lower.contains("vano") {
        return Some("prx".to_string());
    }
    if lower.contains("openpr") || lower.contains("governance") {
        return Some("openpr".to_string());
    }
    if lower.contains("lottery") {
        return Some("lc".to_string());
    }
    if lower.contains("questionnaire") || lower.contains("psychometric") {
        return Some("sm".to_string());
    }
    None
}

fn extract_external_ref(content: &str) -> Result<Option<String>> {
    Ok(extract_external_ref_with_patterns(
        content,
        external_url_re(),
        external_ticket_re(),
    )?)
}
fn extract_external_ref_with_patterns(
    content: &str,
    url: std::result::Result<&Regex, &'static regex::Error>,
    ticket: std::result::Result<&Regex, &'static regex::Error>,
) -> std::result::Result<Option<String>, &'static regex::Error> {
    let url = url?;
    let ticket = ticket?;
    Ok(url
        .find(content)
        .or_else(|| ticket.find(content))
        .map(|m| m.as_str().trim().to_lowercase()))
}

const UNSPACED_SCRIPT_RANGES: &[(u32, u32)] = &[
    (0x0e00, 0x0eff),   // Thai, Lao
    (0x1000, 0x109f),   // Myanmar
    (0x1780, 0x17ff),   // Khmer
    (0x3040, 0x30ff),   // Hiragana, Katakana
    (0x3400, 0x4dbf),   // CJK unified ideographs extension A
    (0x4e00, 0x9fff),   // CJK unified ideographs
    (0xac00, 0xd7af),   // Hangul syllables
    (0xf900, 0xfaff),   // CJK compatibility ideographs
    (0x20000, 0x2fa1f), // CJK unified ideographs supplementary planes
];

#[must_use]
pub(crate) fn is_cjk_char(ch: char) -> bool {
    let code = u32::from(ch);
    UNSPACED_SCRIPT_RANGES
        .iter()
        .any(|(first, last)| (*first..=*last).contains(&code))
}

#[must_use]
pub(crate) fn contains_cjk(text: &str) -> bool {
    text.chars().any(is_cjk_char)
}

enum FtsQueryTerm {
    Exact(String),
    Prefix(String),
}

fn collect_mixed_fts_terms(query: &str, deduplicate: bool) -> Vec<FtsQueryTerm> {
    if !contains_cjk(query) {
        let mut seen = HashSet::new();
        return query
            .split_whitespace()
            .map(sanitize_fts_token)
            .filter(|token| token.chars().count() >= 3 && (!deduplicate || seen.insert(token.to_ascii_lowercase())))
            .map(FtsQueryTerm::Exact)
            .collect();
    }

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut cjk_run = String::new();
    let mut other_run = String::new();

    let flush_other = |buf: &mut String, out: &mut Vec<FtsQueryTerm>, seen: &mut HashSet<String>| {
        if buf.is_empty() {
            return;
        }
        for raw in buf.split_whitespace() {
            let token = sanitize_fts_token(raw);
            if token.chars().count() >= 3 && seen.insert(token.to_ascii_lowercase()) {
                out.push(FtsQueryTerm::Exact(token));
            }
        }
        buf.clear();
    };

    let flush_cjk = |buf: &mut String, out: &mut Vec<FtsQueryTerm>, seen: &mut HashSet<String>| {
        if buf.is_empty() {
            return;
        }
        let chars: Vec<char> = buf.chars().collect();
        buf.clear();
        if chars.len() < 2 {
            return;
        }
        if chars.len() <= 6 {
            let full: String = chars.iter().collect();
            if seen.insert(full.clone()) {
                out.push(FtsQueryTerm::Prefix(full));
            }
        }
        if chars.len() > 2 {
            for pair in chars.windows(2).take(12) {
                let bg: String = pair.iter().collect();
                if seen.insert(bg.clone()) {
                    out.push(FtsQueryTerm::Prefix(bg));
                }
            }
        }
    };

    for ch in query.chars() {
        if is_cjk_char(ch) {
            flush_other(&mut other_run, &mut out, &mut seen);
            cjk_run.push(ch);
        } else {
            flush_cjk(&mut cjk_run, &mut out, &mut seen);
            other_run.push(ch);
        }
    }
    flush_cjk(&mut cjk_run, &mut out, &mut seen);
    flush_other(&mut other_run, &mut out, &mut seen);
    out
}

/// Extract deduplicated search terms (ASCII words `>= 3` chars and CJK runs/bigrams `>= 2` chars)
/// for `LIKE` supplements and fallbacks.
#[must_use]
pub(crate) fn extract_search_terms(query: &str) -> Vec<String> {
    collect_mixed_fts_terms(query, true)
        .into_iter()
        .map(|term| match term {
            FtsQueryTerm::Exact(s) | FtsQueryTerm::Prefix(s) => s,
        })
        .collect()
}

pub(crate) fn build_safe_fts_query(query: &str) -> String {
    collect_mixed_fts_terms(query, contains_cjk(query))
        .into_iter()
        .map(|term| match term {
            FtsQueryTerm::Exact(token) => format!("\"{}\"", token.replace('"', "\"\"")),
            FtsQueryTerm::Prefix(token) => format!("\"{}\"*", token.replace('"', "\"\"")),
        })
        .collect::<Vec<_>>()
        .join(" OR ")
}

/// [`build_safe_fts_query`] with each term once, in first-seen order. Terms
/// that differ only in ASCII case are one FTS5 term (unicode61 folds case).
fn build_distinct_fts_query(query: &str) -> String {
    collect_mixed_fts_terms(query, true)
        .into_iter()
        .map(|term| match term {
            FtsQueryTerm::Exact(token) => format!("\"{}\"", token.replace('"', "\"\"")),
            FtsQueryTerm::Prefix(token) => format!("\"{}\"*", token.replace('"', "\"\"")),
        })
        .collect::<Vec<_>>()
        .join(" OR ")
}

pub(crate) fn sanitize_fts_token(token: &str) -> String {
    token
        .chars()
        .filter(|ch| ch.is_alphanumeric() || *ch == '_' || *ch == '-')
        .collect()
}

fn generate_topic_title(content: &str) -> String {
    let first_line = content
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("untitled");

    const MAX_TITLE_CHARS: usize = 80;
    if first_line.chars().count() <= MAX_TITLE_CHARS {
        return first_line.to_string();
    }
    first_line.chars().take(MAX_TITLE_CHARS).collect()
}

fn normalize_title(title: &str) -> String {
    title
        .nfkc()
        .collect::<String>()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn topic_fingerprint(project: Option<&str>, title: &str) -> String {
    let payload = format!("{}:{}", project.unwrap_or_default(), normalize_title(title));
    let digest = Sha256::digest(payload.as_bytes());
    format!("{digest:x}")
}

pub(crate) fn canonical_project_for_external(project: Option<&str>) -> String {
    project
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("_global")
        .to_string()
}

fn map_topic(row: &rusqlite::Row<'_>) -> rusqlite::Result<Topic> {
    Ok(Topic {
        id: row.get(0)?,
        title: row.get(1)?,
        project: row.get(2)?,
        external_id: row.get(3)?,
        fingerprint: row.get(4)?,
        status: row.get(5)?,
        created_at: row.get(6)?,
        updated_at: row.get(7)?,
    })
}

static EXTERNAL_URL_RE: LazyLock<std::result::Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r"https?://[^\s]+/(pull|issues)/\d+"));
fn external_url_re() -> std::result::Result<&'static Regex, &'static regex::Error> {
    EXTERNAL_URL_RE.as_ref()
}

static EXTERNAL_TICKET_RE: LazyLock<std::result::Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r"(?i)\b(openpr|pr|issue|mr|ticket)[#:\-\s]*\d+\b"));
fn external_ticket_re() -> std::result::Result<&'static Regex, &'static regex::Error> {
    EXTERNAL_TICKET_RE.as_ref()
}
static TASK_WORDS: [&str; 12] = [
    "bug",
    "fix",
    "patch",
    "deploy",
    "implement",
    "build",
    "issue",
    "error",
    "todo",
    "regression",
    "release",
    "rollout",
];
static GREETINGS: [&str; 11] = [
    "hi",
    "hello",
    "hey",
    "ok",
    "okay",
    "sure",
    "noted",
    "haha",
    "thanks",
    "thank you",
    "got it",
];

pub fn merge_topic_memories(memories: Vec<TopicMemory>) -> Vec<TopicMemory> {
    let mut merged: HashMap<String, TopicMemory> = HashMap::new();
    for memory in memories {
        merged.entry(memory.id.clone()).or_insert(memory);
    }
    merged.into_values().collect()
}

#[allow(clippy::indexing_slicing)]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::SqliteMemory;
    use crate::memory::principal::{ChatType, Role, Visibility};
    use tempfile::TempDir;

    fn setup_conn() -> (TempDir, Connection) {
        let tmp = TempDir::new().unwrap();
        let _mem = SqliteMemory::new(tmp.path()).unwrap();
        let conn = Connection::open(tmp.path().join("memory").join("brain.db")).unwrap();
        (tmp, conn)
    }

    fn base_principal(user: &str) -> Principal {
        Principal {
            user_id: user.to_string(),
            role: Role::Member,
            projects: vec!["openpr".to_string()],
            visibility_ceiling: Visibility::Project,
            blocked_patterns: Vec::new(),
            current_channel: "telegram".to_string(),
            current_chat_id: "chat-1".to_string(),
            current_chat_type: ChatType::Dm,
            raw_sender: String::new(),
            acl_enforced: true,
            owner_id: None,
            require_owner_match: false,
        }
    }

    #[test]
    fn topic_crud_basics() {
        let (_tmp, conn) = setup_conn();
        let id = create_topic(
            &conn,
            "Fix openpr#42 merge conflict",
            Some("openpr"),
            Some("openpr#42"),
            "fp-1",
            None,
        )
        .unwrap();

        let by_external = find_topic_by_project_and_external(&conn, Some("openpr"), "openpr#42").unwrap();
        assert_eq!(by_external.unwrap().id, id);

        let by_fp = find_topic_by_fingerprint(&conn, "fp-1").unwrap();
        assert_eq!(by_fp.unwrap().id, id);

        add_participant(&conn, &id, "u-1", "participant").unwrap();
        touch_topic(&conn, &id).unwrap();
        update_topic_status(&conn, &id, "resolved").unwrap();

        let status: String = conn
            .query_row("SELECT status FROM topics WHERE id = ?1", params![&id], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(status, "resolved");
    }

    #[test]
    fn resolve_topic_reuses_existing_by_fingerprint() {
        let (_tmp, conn) = setup_conn();
        let principal = base_principal("u-1");
        let content = "fix the failing openpr CI run and land the patch";

        let id1 = resolve_topic(&conn, content, &principal, None)
            .unwrap()
            .expect("topic must be created");
        let id2 = resolve_topic(&conn, content, &principal, None)
            .unwrap()
            .expect("topic must be reused");
        assert_eq!(id1, id2);

        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM topic_participants WHERE topic_id = ?1 AND user_id = ?2",
                params![id1, "u-1"],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn create_topic_reuses_existing_by_project_and_external_id() {
        let (_tmp, conn) = setup_conn();
        let first = create_topic(
            &conn,
            "Initial issue title",
            Some("openpr"),
            Some("issue#42"),
            "fp-first",
            None,
        )
        .unwrap();

        let second = create_topic(
            &conn,
            "Updated title but same external",
            Some("openpr"),
            Some("issue#42"),
            "fp-second",
            None,
        )
        .unwrap();

        assert_eq!(first, second);

        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM topics WHERE project = 'openpr' AND external_id = 'issue#42'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn find_topic_by_project_and_external_prevents_cross_project_mixup() {
        let (_tmp, conn) = setup_conn();
        let first = create_topic(
            &conn,
            "OpenPR issue",
            Some("openpr"),
            Some("issue#42"),
            "fp-openpr",
            None,
        )
        .unwrap();
        let second = create_topic(&conn, "LC issue", Some("lc"), Some("issue#42"), "fp-lc", None).unwrap();
        assert_ne!(first, second);

        let openpr = find_topic_by_project_and_external(&conn, Some("openpr"), "issue#42").unwrap();
        let lc = find_topic_by_project_and_external(&conn, Some("lc"), "issue#42").unwrap();
        assert_eq!(openpr.unwrap().id, first);
        assert_eq!(lc.unwrap().id, second);
    }

    #[test]
    fn create_topic_with_null_project_external_id_is_idempotent_via_global_sentinel() {
        let (_tmp, conn) = setup_conn();
        let first = create_topic(&conn, "Global issue", None, Some("issue#900"), "fp-global-1", None).unwrap();
        let second = create_topic(
            &conn,
            "Global issue duplicate",
            None,
            Some("issue#900"),
            "fp-global-2",
            None,
        )
        .unwrap();

        assert_eq!(first, second);

        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM topics WHERE project = '_global' AND external_id = 'issue#900'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);

        let global = find_topic_by_project_and_external(&conn, None, "issue#900").unwrap();
        assert_eq!(global.unwrap().id, first);
    }

    #[test]
    fn resolve_topic_prefers_project_scoped_external_id_match() {
        let (_tmp, conn) = setup_conn();
        let openpr_id = create_topic(
            &conn,
            "OpenPR ticket",
            Some("openpr"),
            Some("issue#88"),
            "fp-openpr-88",
            None,
        )
        .unwrap();
        let _lc_id = create_topic(&conn, "LC ticket", Some("lc"), Some("issue#88"), "fp-lc-88", None).unwrap();

        let principal = base_principal("u-2");
        let resolved = resolve_topic(&conn, "openpr work on issue#88", &principal, None)
            .unwrap()
            .expect("topic should resolve");
        assert_eq!(resolved, openpr_id);
    }

    #[test]
    fn resolve_topic_without_inferred_project_uses_global_sentinel_scope() {
        let (_tmp, conn) = setup_conn();
        let global_id = create_topic(&conn, "Global ticket", None, Some("issue#101"), "fp-global-101", None).unwrap();
        let _project_id = create_topic(
            &conn,
            "OpenPR ticket",
            Some("openpr"),
            Some("issue#101"),
            "fp-openpr-101",
            None,
        )
        .unwrap();

        let principal = base_principal("u-3");
        let resolved = resolve_topic(&conn, "please help with issue#101 asap", &principal, None)
            .unwrap()
            .expect("topic should resolve");
        assert_eq!(resolved, global_id);
    }

    #[test]
    fn resolve_alias_follows_chain() {
        let (_tmp, conn) = setup_conn();
        conn.execute(
            "INSERT INTO topics (id, title, status, created_at, updated_at) VALUES ('t1', 'a', 'open', ?1, ?1)",
            params![Utc::now().to_rfc3339()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO topics (id, title, status, created_at, updated_at) VALUES ('t2', 'b', 'open', ?1, ?1)",
            params![Utc::now().to_rfc3339()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO topics (id, title, status, created_at, updated_at) VALUES ('t3', 'c', 'open', ?1, ?1)",
            params![Utc::now().to_rfc3339()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO topic_aliases (from_topic_id, to_topic_id, operator, created_at) VALUES ('t1', 't2', 'system', ?1)",
            params![Utc::now().to_rfc3339()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO topic_aliases (from_topic_id, to_topic_id, operator, created_at) VALUES ('t2', 't3', 'system', ?1)",
            params![Utc::now().to_rfc3339()],
        )
        .unwrap();

        let resolved = resolve_alias(&conn, "t1").unwrap();
        assert_eq!(resolved, "t3");
    }

    #[test]
    fn needs_topic_and_infer_project_rules() {
        assert!(!needs_topic("ok"));
        assert!(!needs_topic("thanks"));
        assert!(needs_topic("fix openpr CI"));

        assert_eq!(infer_project("openpr governance cleanup"), Some("openpr".to_string()));
        assert_eq!(infer_project("lottery risk control lc"), Some("lc".to_string()));
        assert_eq!(infer_project("psychometric questionnaire sm"), Some("sm".to_string()));
        assert_eq!(infer_project("openprx prx vano"), Some("prx".to_string()));
        assert_eq!(infer_project("unknown project"), None);
        assert_eq!(
            infer_project("welcome to a small smart calculation"),
            None,
            "unanchored 'lc'/'sm' substrings in English words must not misclassify projects"
        );
    }

    #[test]
    fn query_topic_context_applies_sql_scope() {
        let (_tmp, conn) = setup_conn();
        let topic_id = "topic-1";
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO topics (id, title, project, status, created_at, updated_at)
             VALUES (?1, 'OpenPR task', 'openpr', 'open', ?2, ?2)",
            params![topic_id, now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO topic_participants (topic_id, user_id, role, joined_at)
             VALUES (?1, 'u-1', 'participant', ?2)",
            params![topic_id, now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO memories (id, key, content, category, created_at, updated_at, topic_id, visibility, sensitivity)
             VALUES ('m1', 'k1', 'hello project', 'core', ?1, ?1, ?2, 'project', 'normal')",
            params![now, topic_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO memories (id, key, content, category, created_at, updated_at, visibility, sensitivity)
             VALUES ('m2', 'k2', 'hello public', 'core', ?1, ?1, 'public', 'normal')",
            params![now],
        )
        .unwrap();

        let principal = base_principal("u-1");
        let rows = query_topic_context(&conn, topic_id, &principal, 10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "m1");
    }

    #[test]
    fn search_topics_fts_rejects_short_or_unsafe_tokens() {
        let (_tmp, conn) = setup_conn();
        let result = search_topics_fts(&conn, "qa b :topic", 5).unwrap();
        assert!(result.is_empty(), "expected an empty value");
    }

    #[test]
    fn add_participant_inherits_the_topic_stamp() {
        let (_tmp, conn) = setup_conn();
        const REV: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        const U: &str = "00000000-0000-4000-8000-0000000000a1";
        const S: &str = "00000000-0000-4000-8000-0000000000c1";
        conn.execute(
            "INSERT INTO agent_incarnations VALUES ('ws', 'ow', 'n:x', ?1, 'active', ?2)",
            params![U, REV],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO agent_scopes VALUES (?1, 'ws', 'ow', 'sess', 'n:x', ?2, 1)",
            params![S, U],
        )
        .unwrap();
        let topic_id = create_topic(
            &conn,
            "Named topic",
            Some("openpr"),
            Some("issue#1"),
            "fp-named",
            Some(S),
        )
        .unwrap();
        add_participant(&conn, &topic_id, "u-1", "participant").unwrap();
        let stamp: Option<String> = conn
            .query_row(
                "SELECT ma_scope_id FROM topic_participants WHERE topic_id = ?1 AND user_id = 'u-1'",
                params![topic_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stamp.as_deref(), Some(S), "participant inherits the topic stamp");
    }

    #[test]
    fn topic_hardcoded_patterns_compile() {
        assert!(external_url_re().is_ok(), "hardcoded external_url_re must compile");
        assert!(
            external_ticket_re().is_ok(),
            "hardcoded external_ticket_re must compile"
        );
    }

    #[test]
    fn external_ref_propagates_each_pattern_error() {
        static ERROR: LazyLock<regex::Error> =
            LazyLock::new(|| regex::Error::Syntax("test: injected pattern failure".to_string()));
        assert!(
            extract_external_ref_with_patterns("issue#42", Err(&ERROR), external_ticket_re()).is_err(),
            "broken URL pattern must stop topic resolution"
        );
        assert!(
            extract_external_ref_with_patterns("issue#42", external_url_re(), Err(&ERROR)).is_err(),
            "broken ticket pattern must stop topic resolution"
        );
    }
}
