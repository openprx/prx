use super::*;

/// SL09: what the real proposer stages passes the source review, which
/// recomputes the edit budget from the texts with the proposer's own helpers.
#[tokio::test]
async fn a_candidate_made_by_the_proposer_passes_the_source_review() {
    for (label, reply) in [
        ("replace", good_patch()),
        (
            "description and append",
            json!({
                "summary": "describe and extend",
                "description": "Helps with safe deploys",
                "edits": [{"file": "SKILL.md", "op": "append", "new": "Always run the migration step first."}]
            })
            .to_string(),
        ),
    ] {
        let f = fixture();
        let pattern = usable_pattern(&f);
        let model = ScriptedModel::replying(&reply);
        let ProposeOutcome::Staged(proposal) = run(&f, &model, request("req-review", &[&pattern])).await else {
            panic!("test: expected a staged proposal ({label})");
        };
        let outcome = f
            .store
            .review_source(&proposal.proposal_id, "operator")
            .expect("test: review");
        assert!(outcome.record.passed, "{label}: {:?}", outcome.record.findings);
        assert_eq!(outcome.proposal.status, Status::SourceReviewed, "{label}");
    }
}

/// The review does not trust the figures in the record: an edit that blows the
/// budget is refused even when the record claims it is small.
#[tokio::test]
async fn the_source_review_recomputes_the_edit_budget() {
    let f = fixture();
    let pattern = usable_pattern(&f);
    let model = ScriptedModel::replying(&good_patch());
    let ProposeOutcome::Staged(proposal) = run(&f, &model, request("req-budget", &[&pattern])).await else {
        panic!("test: expected a staged proposal");
    };
    {
        let lock = f.store.lock_proposals().expect("test: lock");
        let mut forged = proposal.clone();
        if let Some(diff) = forged.diff.as_mut() {
            diff.allowed_tokens = 300;
            diff.changed_tokens = 1;
        }
        f.store.write_proposal(&lock, &forged).expect("test: write");
    }
    let outcome = f
        .store
        .review_source(&proposal.proposal_id, "operator")
        .expect("test: review");
    assert!(!outcome.record.passed);
    assert!(
        outcome
            .record
            .findings
            .iter()
            .any(|finding| finding.detail.contains("disagree")),
        "{:?}",
        outcome.record.findings
    );
}

fn facts_for(pin: &PinnedSkillRevision, infra: FactState, permission: FactState, verdict: Adherence) -> TerminalFacts {
    TerminalFacts {
        infrastructure_unavailable: infra,
        permission_refused: permission,
        adherence: vec![SkillAdherence {
            skill_id: pin.skill_id.clone(),
            revision_id: pin.revision_id.clone(),
            verdict,
            missing: Vec::new(),
            diagnostic: None,
        }],
    }
}

/// Two failed tasks with `facts` back a pattern; the proposal must be refused
/// before any model call.
async fn refused_for(facts: &TerminalFacts, second: Option<&TerminalFacts>) -> String {
    let f = fixture();
    let a = experience_with(&f, &f.pin, "fact-1", ExperienceOutcome::Failure, facts);
    let b = experience_with(
        &f,
        &f.pin,
        "fact-2",
        ExperienceOutcome::Failure,
        second.unwrap_or(facts),
    );
    let pattern = consolidate(&f, STATEMENT, FailureClass::MissingGuidance, &[&a, &b]);
    let model = ScriptedModel::replying(&good_patch());
    let err = propose_revision(
        Arc::clone(&f.store),
        request("facts", &[&pattern]),
        &model,
        &CancellationToken::new(),
    )
    .await
    .expect_err("test: the facts must keep the proposal out");
    assert!(matches!(err, LifecycleError::ProposalRefused(_)), "{err}");
    assert_eq!(model.calls(), 0, "refused before any model call");
    assert!(
        f.store.list_proposals().expect("test: list").is_empty(),
        "nothing was recorded"
    );
    err.to_string()
}

#[tokio::test]
async fn failures_caused_by_infrastructure_or_a_permission_refusal_are_not_evidence() {
    let ok = |pin: &PinnedSkillRevision| verified_facts(pin);
    let pin = fixture().pin;

    let infra = facts_for(&pin, FactState::Present, FactState::Absent, Adherence::Followed);
    let message = refused_for(&infra, None).await;
    assert!(message.contains("2 excluded for infrastructure"), "{message}");

    let denied = facts_for(&pin, FactState::Absent, FactState::Present, Adherence::Followed);
    let message = refused_for(&denied, None).await;
    assert!(message.contains("2 for a permission refusal"), "{message}");

    // One honest failure is not enough once the other is excluded.
    let message = refused_for(&ok(&pin), Some(&infra)).await;
    assert!(message.contains("rests on 1 failed task"), "{message}");
}

#[tokio::test]
async fn unverified_adherence_or_unknown_facts_keep_a_proposal_out() {
    let pin = fixture().pin;
    for facts in [
        facts_for(&pin, FactState::Absent, FactState::Absent, Adherence::Unknown),
        facts_for(&pin, FactState::Absent, FactState::Absent, Adherence::NotFollowed),
        facts_for(&pin, FactState::Unknown, FactState::Absent, Adherence::Followed),
        facts_for(&pin, FactState::Absent, FactState::Unknown, Adherence::Followed),
        // The adherence entry is for another revision of the skill.
        TerminalFacts {
            adherence: Vec::new(),
            ..facts_for(&pin, FactState::Absent, FactState::Absent, Adherence::Followed)
        },
        // A record written before the facts existed.
        TerminalFacts::default(),
    ] {
        let message = refused_for(&facts, None).await;
        assert!(message.contains("2 for unknown or unverified facts"), "{message}");
    }
}

/// A fixture whose baseline came in through the legacy import, from a real
/// `SKILL.md` that does (or does not) carry `required-tools`.
fn imported(required: Option<&str>) -> Fixture {
    let tmp = TempDir::new().expect("test: tempdir");
    let dir = tmp.path().join("skills/deploy-helper");
    fs::create_dir_all(&dir).expect("test: mkdir");
    let mut text = skill_md_with(20);
    if let Some(list) = required {
        text = text.replacen(
            "description: Helps with deploys\n",
            &format!("description: Helps with deploys\nrequired-tools: {list}\n"),
            1,
        );
    }
    fs::write(dir.join("SKILL.md"), text).expect("test: write");
    let store = SkillLifecycleStore::open(tmp.path(), owner(OWNER)).expect("test: store");
    let plan = crate::skills::lifecycle::plan_migration(tmp.path(), Some(&store)).expect("test: plan");
    let report = crate::skills::lifecycle::apply_migration(&store, tmp.path(), &plan);
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let (imported_id, _) = report.imported.first().expect("test: one skill imported");
    let pin = store
        .pin_active(imported_id)
        .expect("test: pin")
        .expect("test: imported");
    Fixture {
        tmp,
        store: Arc::new(store),
        pin,
    }
}

/// A failed run through the production terminal call-in: the skill is read,
/// `observed` tools are called, the run ends clean.
fn run_through_terminal(f: &Fixture, task: &str, observed: &[&str]) -> String {
    use crate::skills::lifecycle::{
        ObservedCallStatus, ObservedToolCall, ProviderEnd, TaskTerminal, TerminalObservations, on_task_terminal,
    };
    f.store
        .record_hydration(task, &f.pin, "SKILL.md", b"x", &Correlation::default())
        .expect("test: hydrate");
    let observations = TerminalObservations {
        tool_calls: observed
            .iter()
            .map(|name| ObservedToolCall {
                capability_id: (*name).to_string(),
                status: ObservedCallStatus::Succeeded,
            })
            .collect(),
        complete: true,
        provider: ProviderEnd::Served,
        catalog_ids: Some(
            observed
                .iter()
                .map(ToString::to_string)
                .chain(std::iter::once(DECLARED_TOOL.to_string()))
                .collect(),
        ),
        ..TerminalObservations::default()
    };
    on_task_terminal(
        f.tmp.path(),
        &owner(OWNER),
        &TaskTerminal {
            task_id: task,
            terminal_receipt_id: "term",
            outcome: ExperienceOutcome::Failure,
            observations: Some(&observations),
            root_task: false,
        },
    )
    .expect("test: terminal");
    crate::skills::lifecycle::experience_id(f.store.owner_scope(), task)
}

#[tokio::test]
async fn an_imported_skill_with_required_tools_qualifies_through_the_whole_chain() {
    let f = imported(Some("[native_tool:native:deploy_check]"));
    let baseline = f
        .store
        .read_revision(&f.pin.skill_id, &f.pin.revision_id, None)
        .expect("test: baseline");
    assert_eq!(
        baseline.revision.capability_requirements,
        vec![DECLARED_TOOL.to_string()],
        "the import filled the requirements from the frontmatter"
    );
    let a = run_through_terminal(&f, "chain-1", &[DECLARED_TOOL]);
    let b = run_through_terminal(&f, "chain-2", &[DECLARED_TOOL]);
    let pattern = consolidate(&f, STATEMENT, FailureClass::MissingGuidance, &[&a, &b]);
    let model = ScriptedModel::replying(&good_patch());
    let ProposeOutcome::Staged(proposal) = run(&f, &model, request("chain", &[&pattern])).await else {
        panic!("test: expected a staged proposal");
    };
    assert!(proposal.basis.adherence_verified);
    assert_eq!(proposal.basis.failed_tasks_on_baseline, 2);
}

#[tokio::test]
async fn failures_that_skipped_the_required_tool_or_come_from_undeclaring_skills_never_qualify() {
    // Declared, but the runs never called the tool: not followed.
    let f = imported(Some("[native_tool:native:deploy_check]"));
    let a = run_through_terminal(&f, "skip-1", &["native_tool:native:other"]);
    let b = run_through_terminal(&f, "skip-2", &["native_tool:native:other"]);
    let pattern = consolidate(&f, STATEMENT, FailureClass::MissingGuidance, &[&a, &b]);
    let model = ScriptedModel::replying(&good_patch());
    let err = propose_revision(
        Arc::clone(&f.store),
        request("skip", &[&pattern]),
        &model,
        &CancellationToken::new(),
    )
    .await
    .expect_err("test: not followed");
    assert!(err.to_string().contains("2 for unknown or unverified facts"), "{err}");

    // Nothing declared: adherence stays unknown, whatever was called.
    let f = imported(None);
    let a = run_through_terminal(&f, "bare-1", &[DECLARED_TOOL]);
    let b = run_through_terminal(&f, "bare-2", &[DECLARED_TOOL]);
    let pattern = consolidate(&f, STATEMENT, FailureClass::MissingGuidance, &[&a, &b]);
    let err = propose_revision(
        Arc::clone(&f.store),
        request("bare", &[&pattern]),
        &model,
        &CancellationToken::new(),
    )
    .await
    .expect_err("test: undeclared");
    assert!(err.to_string().contains("2 for unknown or unverified facts"), "{err}");
    assert_eq!(model.calls(), 0);
}

mod from_trace {
    use super::*;
    use crate::agent::terminal::observations_from;
    use crate::llm::route_decision::{AttemptStatus, ProviderAttempt, ProviderExecutionOutcome, RouteDecision};
    use crate::skills::lifecycle::{TaskTerminal, on_task_terminal};
    use crate::tools::capability::execution_trace::ExecutionTrace;
    use crate::tools::execution::ToolExecutionStatus;

    fn attempt() -> ProviderAttempt {
        let now = chrono::Utc::now();
        ProviderAttempt {
            seq: 1,
            provider: "p".to_string(),
            model: "m".to_string(),
            started_at: now,
            finished_at: now,
            status: AttemptStatus::Success,
            error_class: None,
            error_message: None,
            provider_response_id: None,
        }
    }

    /// Runs one failed task: `build` drives the real `ExecutionTrace` (provider
    /// rounds and tool calls), the seal goes through the terminal's mapping and
    /// the production call-in.
    fn task(
        f: &Fixture,
        name: &str,
        build: &dyn Fn(&ExecutionTrace),
        outcome: Option<&ProviderExecutionOutcome>,
    ) -> String {
        f.store
            .record_hydration(name, &f.pin, "SKILL.md", b"x", &Correlation::default())
            .expect("test: hydrate");
        let trace = ExecutionTrace::default();
        trace
            .begin("op-1", Some(DECLARED_TOOL), false)
            .finish_with_error(ToolExecutionStatus::Succeeded, None);
        build(&trace);
        let mut observations = observations_from(&trace.seal(), outcome);
        observations.catalog_ids = Some(
            [DECLARED_TOOL, "native_tool:native:other"]
                .iter()
                .map(ToString::to_string)
                .collect(),
        );
        on_task_terminal(
            f.tmp.path(),
            &owner(OWNER),
            &TaskTerminal {
                task_id: name,
                terminal_receipt_id: "term",
                outcome: ExperienceOutcome::Failure,
                observations: Some(&observations),
                root_task: false,
            },
        )
        .expect("test: terminal");
        crate::skills::lifecycle::experience_id(f.store.owner_scope(), name)
    }

    async fn outcome_of(
        label: &str,
        build: &dyn Fn(&ExecutionTrace),
        outcome: Option<&ProviderExecutionOutcome>,
    ) -> Result<ProposeOutcome, LifecycleError> {
        let f = imported(Some("[native_tool:native:deploy_check]"));
        let a = task(&f, &format!("{label}-1"), build, outcome);
        let b = task(&f, &format!("{label}-2"), build, outcome);
        let pattern = consolidate(&f, STATEMENT, FailureClass::MissingGuidance, &[&a, &b]);
        let model = ScriptedModel::replying(&good_patch());
        propose_revision(
            Arc::clone(&f.store),
            request(label, &[&pattern]),
            &model,
            &CancellationToken::new(),
        )
        .await
    }

    fn served(trace: &ExecutionTrace) {
        let a = attempt();
        trace
            .begin_provider()
            .expect("test: begin")
            .finish(Some(std::slice::from_ref(&a)));
    }

    #[tokio::test]
    async fn a_served_round_with_the_required_tool_called_qualifies_without_a_settled_outcome() {
        let staged = outcome_of("served", &served, None).await.expect("test: proposal");
        assert!(matches!(staged, ProposeOutcome::Staged(_)));
    }

    #[tokio::test]
    async fn an_outage_after_a_served_round_is_not_read_as_served() {
        // Round 1 succeeded; round 2 failed without an attempt record.
        let outage = |trace: &ExecutionTrace| {
            served(trace);
            trace.begin_provider().expect("test: begin").finish(None);
        };
        let err = outcome_of("outage", &outage, None).await.expect_err("test: outage");
        assert!(err.to_string().contains("2 for unknown or unverified facts"), "{err}");
    }

    #[tokio::test]
    async fn a_failed_for_decision_outcome_is_infrastructure_only_when_its_class_says_so() {
        let decision = RouteDecision::single_candidate("ollama", "prx-local-model");
        let failed = |message: &str| {
            ProviderExecutionOutcome::failed_for_decision(&decision, chrono::Utc::now(), &anyhow::anyhow!("{message}"))
        };
        // A timeout is an unavailable provider.
        let err = outcome_of("timeout", &served, Some(&failed("request timed out")))
            .await
            .expect_err("test: timeout");
        assert!(err.to_string().contains("2 excluded for infrastructure"), "{err}");
        // Any other agent error carries the catch-all label: unknown, not infrastructure.
        let err = outcome_of("generic", &served, Some(&failed("max iterations reached")))
            .await
            .expect_err("test: generic");
        assert!(err.to_string().contains("2 for unknown or unverified facts"), "{err}");
    }

    #[tokio::test]
    async fn a_backend_failure_in_a_tool_call_excludes_the_run_but_a_bad_argument_does_not() {
        let backend = |trace: &ExecutionTrace| {
            served(trace);
            trace
                .begin("op-2", Some("native_tool:native:other"), false)
                .finish_with_error(
                    ToolExecutionStatus::Failed,
                    Some("error sending request: connection refused"),
                );
        };
        let err = outcome_of("backend", &backend, None).await.expect_err("test: backend");
        assert!(err.to_string().contains("2 excluded for infrastructure"), "{err}");
        let bad_args = |trace: &ExecutionTrace| {
            served(trace);
            trace
                .begin("op-2", Some("native_tool:native:other"), false)
                .finish_with_error(ToolExecutionStatus::InvalidArguments, Some("missing field `path`"));
        };
        let staged = outcome_of("args", &bad_args, None).await.expect("test: proposal");
        assert!(matches!(staged, ProposeOutcome::Staged(_)));
    }
    #[tokio::test]
    async fn a_retained_trace_success_on_a_failed_terminal_is_not_read_as_served() {
        use crate::agent::turn_contracts::{RetainedProviderTrace, ToolLoopTrace};
        // What `abort_commit` does: round 1 completed, round 2 failed, and the
        // retained trace of round 1 becomes a success outcome.
        let loop_trace = ToolLoopTrace {
            final_provider: Some("p".to_string()),
            final_model: Some("m".to_string()),
            attempts: vec![attempt()],
            ..ToolLoopTrace::default()
        };
        let retained = RetainedProviderTrace::default();
        retained.begin();
        retained.completed(
            &loop_trace,
            crate::llm::route_decision::TokenUsage::default(),
            false,
            true,
        );
        retained.begin();
        retained.failed();
        let (trace, uncertain) = retained.snapshot();
        assert!(uncertain);
        let outcome = crate::agent::terminal::provider_outcome_from_trace(
            &RouteDecision::single_candidate("p", "m"),
            chrono::Utc::now(),
            trace.expect("test: round 1 completed"),
        );
        let outage = |trace: &ExecutionTrace| {
            served(trace);
            trace.begin_provider().expect("test: begin").finish(None);
        };
        let err = outcome_of("retained", &outage, Some(&outcome))
            .await
            .expect_err("test: an outage after a served round");
        assert!(err.to_string().contains("2 for unknown or unverified facts"), "{err}");
        // The same outcome with a trace that agrees is served and qualifies.
        let staged = outcome_of("retained-ok", &served, Some(&outcome))
            .await
            .expect("test: proposal");
        assert!(matches!(staged, ProposeOutcome::Staged(_)));
    }
}
