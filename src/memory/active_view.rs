//! Runtime-owned memory view. Models cannot select or replace this capability.
use super::Memory;
use std::{future::Future, sync::Arc};

tokio::task_local! { static ACTIVE: Arc<dyn Memory>; }

pub(crate) fn current() -> Option<Arc<dyn Memory>> {
    ACTIVE.try_with(Arc::clone).ok()
}

pub(crate) async fn scope<F: Future>(memory: Arc<dyn Memory>, future: F) -> F::Output {
    ACTIVE.scope(memory, future).await
}

/// The memory a tool uses: the installed view, else the tool's own handle,
/// carrying the installed write provenance (`write_provenance::apply`) and
/// project scope (`project_scope::apply`).
pub(crate) fn select(default: &Arc<dyn Memory>) -> Arc<dyn Memory> {
    let base = current().unwrap_or_else(|| Arc::clone(default));
    let with_proj = super::project_scope::apply(&base);
    super::write_provenance::apply(&with_proj)
}

pub(crate) fn select_optional(default: &Option<Arc<dyn Memory>>) -> Option<Arc<dyn Memory>> {
    current().or_else(|| default.clone()).map(|memory| {
        let with_proj = super::project_scope::apply(&memory);
        super::write_provenance::apply(&with_proj)
    })
}
