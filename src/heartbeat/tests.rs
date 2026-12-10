#![cfg(test)]
//! Unit tests for `HEARTBEAT.md` bullet extraction, active-hour windows, and Xin reconciliation.

use super::*;
use std::collections::HashMap;
use std::fmt::Write as _;

#[test]
fn markdown_bullet_extractor_handles_whitespace_comments_and_unicode() {
    assert_eq!(extract_dash_bullets("").len(), 0);
    assert_eq!(extract_dash_bullets("# Header only\n\nPlain paragraph").len(), 0);
    assert_eq!(extract_dash_bullets("- ").len(), 0, "bare dash-space trims to '-'");

    let mixed = "\
        # Periodic Tasks\n\
        ## Section A\n\
          - Indented item\n\
        \t- Tab item  \n\
        -\n\
        * Asterisk bullet ignored\n\
        1. Numbered item ignored\n\
        - Unicode check 📧 Задача\n";
    let extracted = extract_dash_bullets(mixed);
    assert_eq!(
        extracted,
        vec![
            "Indented item".to_owned(),
            "Tab item".to_owned(),
            "Unicode check 📧 Задача".to_owned(),
        ]
    );

    let mut bulk = String::new();
    for idx in 0..64 {
        let _ = writeln!(bulk, "- Job {idx}");
    }
    let many = extract_dash_bullets(&bulk);
    assert_eq!(many.len(), 64);
    assert_eq!(many.last().map(String::as_str), Some("Job 63"));
}

#[test]
fn active_hours_supports_daytime_overnight_unbounded_and_invalid_hours() {
    let daytime = ScheduleSettings {
        interval_minutes: 30,
        active_hours: vec![8, 20],
        prompt: "base".to_owned(),
    };
    assert!(HeartbeatEngine::is_within_active_hours(&daytime, 8));
    assert!(HeartbeatEngine::is_within_active_hours(&daytime, 20));
    assert!(!HeartbeatEngine::is_within_active_hours(&daytime, 7));
    assert!(!HeartbeatEngine::is_within_active_hours(&daytime, 25));

    let overnight = ScheduleSettings {
        interval_minutes: 30,
        active_hours: vec![22, 5],
        prompt: "base".to_owned(),
    };
    assert!(HeartbeatEngine::is_within_active_hours(&overnight, 23));
    assert!(HeartbeatEngine::is_within_active_hours(&overnight, 3));
    assert!(!HeartbeatEngine::is_within_active_hours(&overnight, 14));
    assert!(!HeartbeatEngine::is_within_active_hours(&overnight, 25));

    let unrestricted = ScheduleSettings {
        interval_minutes: 30,
        active_hours: Vec::new(),
        prompt: "base".to_owned(),
    };
    for sample_hour in [0_u8, 12, 23] {
        assert!(HeartbeatEngine::is_within_active_hours(&unrestricted, sample_hour));
    }
}

#[tokio::test]
async fn ensure_file_and_prompt_collection_preserve_existing_workspace_content() {
    let workspace = tempfile::tempdir().expect("test: create isolated temp dir");
    HeartbeatEngine::ensure_heartbeat_file(workspace.path())
        .await
        .expect("test: initialize default HEARTBEAT.md");

    let file_path = workspace.path().join("HEARTBEAT.md");
    let generated = tokio::fs::read_to_string(&file_path)
        .await
        .expect("test: read starter HEARTBEAT.md");
    assert!(generated.contains("Periodic Tasks"));

    tokio::fs::write(&file_path, "- Inspect queue\n- Dispatch summary")
        .await
        .expect("test: write custom bullets");
    HeartbeatEngine::ensure_heartbeat_file(workspace.path())
        .await
        .expect("test: ensure_heartbeat_file must not clobber existing file");

    let adapter = HeartbeatEngine::new(
        ScheduleSettings {
            interval_minutes: 15,
            prompt: "Execute periodic check.".to_owned(),
            ..ScheduleSettings::default()
        },
        workspace.path().to_path_buf(),
    );
    let rendered = adapter.collect_task_prompts().await.expect("test: collect prompts");
    assert_eq!(rendered.len(), 2);
    assert!(
        rendered
            .first()
            .is_some_and(|p| { p.contains("Execute periodic check.") && p.contains("[Heartbeat Task] Inspect queue") })
    );
    assert!(
        rendered
            .get(1)
            .is_some_and(|p| p.contains("[Heartbeat Task] Dispatch summary"))
    );
}

#[tokio::test]
async fn xin_reconciliation_preserves_identity_across_reordering_and_disables_removed_items() {
    let workspace = tempfile::tempdir().expect("test: create workspace temp dir");
    let mut cfg = RuntimeConfig {
        workspace_dir: workspace.path().to_path_buf(),
        config_path: workspace.path().join("config.toml"),
        ..RuntimeConfig::default()
    };
    cfg.heartbeat.interval_minutes = 30;
    cfg.heartbeat.prompt = "Prompt rev 1".to_owned();

    let md_path = workspace.path().join("HEARTBEAT.md");
    tokio::fs::write(&md_path, "- Alpha check\n- Beta digest")
        .await
        .expect("test: seed HEARTBEAT.md");

    let initial_adapter = HeartbeatEngine::new(cfg.heartbeat.clone(), workspace.path().to_path_buf());
    let created = initial_adapter
        .materialize_xin_tasks(&cfg)
        .await
        .expect("test: first materialization");
    assert_eq!(created.len(), 2);
    assert!(created.iter().all(|t| {
        t.recurring
            && t.enabled
            && t.interval_secs == 1_800
            && t.next_run_at <= chrono::Utc::now()
            && HeartbeatEngine::is_materialized_task(t)
    }));

    let id_by_name: HashMap<String, String> = created.iter().map(|t| (t.name.clone(), t.id.clone())).collect();
    let initial_event_total: usize = created
        .iter()
        .map(|t| xin_store::list_task_events(&cfg, &t.id).expect("test: events").len())
        .sum();

    let idempotent = initial_adapter
        .materialize_xin_tasks(&cfg)
        .await
        .expect("test: idempotent replay");
    let replay_event_total: usize = idempotent
        .iter()
        .map(|t| xin_store::list_task_events(&cfg, &t.id).expect("test: events").len())
        .sum();
    assert_eq!(
        replay_event_total, initial_event_total,
        "unchanged replay must not emit extra events"
    );

    cfg.heartbeat.interval_minutes = 45;
    cfg.heartbeat.prompt = "Prompt rev 2".to_owned();
    tokio::fs::write(&md_path, "- Beta digest\n- Alpha check")
        .await
        .expect("test: reorder bullets");
    let updated_adapter = HeartbeatEngine::new(cfg.heartbeat.clone(), workspace.path().to_path_buf());
    let reconciled = updated_adapter
        .materialize_xin_tasks(&cfg)
        .await
        .expect("test: update in place");
    for record in &reconciled {
        assert_eq!(id_by_name.get(&record.name), Some(&record.id));
        assert_eq!(record.interval_secs, 2_700);
        assert!(record.payload.contains("Prompt rev 2"));
    }

    tokio::fs::write(&md_path, "- Beta digest")
        .await
        .expect("test: remove Alpha check");
    let remaining = updated_adapter
        .materialize_xin_tasks(&cfg)
        .await
        .expect("test: disable removed bullet");
    assert_eq!(remaining.len(), 1);

    let stored = xin_store::list_tasks(&cfg).expect("test: list xin store");
    assert_eq!(stored.len(), 2);
    assert_eq!(stored.iter().filter(|t| t.enabled).count(), 1);
}
