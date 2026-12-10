//! Adapters that resolve a WASM channel, provider or storage against the
//! runtime's current generation on every call.

use std::sync::Arc;

use async_trait::async_trait;

use super::PluginRuntime;
use crate::memory::traits::Memory;
use crate::plugins::capabilities::provider::WasmProvider;
use crate::plugins::capabilities::storage::WasmStorage;

pub(super) fn strip_wasm_prefix(name: &str) -> &str {
    name.strip_prefix("wasm:").unwrap_or(name)
}

pub(super) struct RuntimeWasmChannel {
    pub(super) runtime: Arc<PluginRuntime>,
    pub(super) name: String,
}
impl RuntimeWasmChannel {
    fn current(&self) -> anyhow::Result<Arc<crate::plugins::capabilities::channel::WasmChannel>> {
        self.runtime
            .generation
            .load()
            .channels
            .get(&self.name)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("WASM channel is no longer active"))
    }
}
#[async_trait]
impl crate::channels::traits::Channel for RuntimeWasmChannel {
    fn name(&self) -> &str {
        &self.name
    }
    async fn send(&self, message: &crate::channels::traits::SendMessage) -> anyhow::Result<()> {
        self.current()?.send(message).await
    }
    async fn listen(
        &self,
        tx: tokio::sync::mpsc::Sender<crate::channels::traits::ChannelMessage>,
    ) -> anyhow::Result<()> {
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(250));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! { () = tx.closed() => return Ok(()), _ = tick.tick() => {} }
            for message in self.current()?.poll().await? {
                if tx.send(message).await.is_err() {
                    return Ok(());
                }
            }
        }
    }
    async fn health_check(&self) -> bool {
        self.current().is_ok_and(|channel| !channel.is_quarantined())
    }
}

pub(super) struct RuntimeWasmProvider {
    pub(super) runtime: Arc<PluginRuntime>,
    pub(super) name: String,
}

impl RuntimeWasmProvider {
    fn current(&self) -> anyhow::Result<Arc<WasmProvider>> {
        self.runtime
            .generation
            .load()
            .providers
            .get(&self.name)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("WASM provider '{}' is unavailable in the current generation", self.name))
    }
}

#[async_trait]
impl crate::providers::traits::Provider for RuntimeWasmProvider {
    fn supports_native_tools(&self) -> bool {
        true
    }

    async fn chat_with_system(
        &self,
        system_prompt: Option<&str>,
        message: &str,
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<String> {
        self.current()?
            .chat_with_system(system_prompt, message, model, temperature)
            .await
    }

    async fn chat_with_history(
        &self,
        messages: &[crate::providers::traits::ChatMessage],
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<String> {
        self.current()?.chat_with_history(messages, model, temperature).await
    }

    async fn chat(
        &self,
        request: crate::providers::traits::ChatRequest<'_>,
        model: &str,
        temperature: f64,
    ) -> anyhow::Result<crate::providers::traits::ChatResponse> {
        self.current()?.chat(request, model, temperature).await
    }
}

pub(super) struct RuntimeWasmStorage {
    pub(super) runtime: Arc<PluginRuntime>,
    pub(super) name: String,
}

impl RuntimeWasmStorage {
    fn current(&self) -> anyhow::Result<Arc<WasmStorage>> {
        self.runtime
            .generation
            .load()
            .storages
            .get(&self.name)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("WASM storage '{}' is unavailable in the current generation", self.name))
    }
}

#[async_trait]
impl Memory for RuntimeWasmStorage {
    fn name(&self) -> &str {
        &self.name
    }

    async fn store(
        &self,
        key: &str,
        content: &str,
        category: crate::memory::traits::MemoryCategory,
        session_id: Option<&str>,
    ) -> anyhow::Result<()> {
        self.current()?.store(key, content, category, session_id).await
    }

    async fn recall(
        &self,
        query: &str,
        limit: usize,
        session_id: Option<&str>,
    ) -> anyhow::Result<Vec<crate::memory::traits::MemoryEntry>> {
        self.current()?.recall(query, limit, session_id).await
    }

    async fn get(&self, key: &str) -> anyhow::Result<Option<crate::memory::traits::MemoryEntry>> {
        self.current()?.get(key).await
    }

    async fn list(
        &self,
        category: Option<&crate::memory::traits::MemoryCategory>,
        session_id: Option<&str>,
    ) -> anyhow::Result<Vec<crate::memory::traits::MemoryEntry>> {
        self.current()?.list(category, session_id).await
    }

    async fn forget(&self, key: &str) -> anyhow::Result<bool> {
        self.current()?.forget(key).await
    }

    async fn count(&self) -> anyhow::Result<usize> {
        self.current()?.count().await
    }

    async fn health_check(&self) -> bool {
        match self.current() {
            Ok(storage) => storage.health_check().await,
            Err(_) => false,
        }
    }

    fn supports_document_ingest(&self) -> bool {
        false
    }
}
