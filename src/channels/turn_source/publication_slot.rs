//! Channel capability publication from the actual component-owned registry.
use crate::runtime::turn_publication::TurnRuntimeService;
use std::collections::BTreeMap;
use std::sync::{Arc, Weak};

pub(in crate::channels) struct ChannelPublicationSlot {
    mcp_tool: Option<Arc<crate::tools::McpTool>>,
    plugin_generation: u64,
    published: tokio::sync::Mutex<Published>,
}

#[derive(Default)]
struct Published {
    latest: Option<Arc<TurnRuntimeService>>,
    generations: BTreeMap<u64, Weak<TurnRuntimeService>>,
    /// Services of bridge agents, per (generation, agent name). Never shared
    /// with the main agent's or another agent's turns.
    agents: BTreeMap<(u64, String), Weak<TurnRuntimeService>>,
}

impl ChannelPublicationSlot {
    pub(in crate::channels) fn new(mcp_tool: Option<Arc<crate::tools::McpTool>>, plugin_generation: u64) -> Self {
        Self {
            mcp_tool,
            plugin_generation,
            published: tokio::sync::Mutex::new(Published::default()),
        }
    }

    pub(in crate::channels) async fn publish(
        &self,
        ctx: &crate::channels::ChannelRuntimeContext,
        generation: &Arc<crate::config::ConfigGeneration>,
        security: &Arc<crate::security::SecurityPolicy>,
        memory: Arc<dyn crate::memory::Memory>,
        agent: Option<&crate::channels::ramflux::BridgeAgentPlan>,
    ) -> anyhow::Result<Arc<TurnRuntimeService>> {
        let owner = crate::runtime::turn_cleanup::current_tracker()
            .ok_or_else(|| anyhow::anyhow!("channel decision publication requires a cleanup owner"))?;
        // Only publication is serialized. Decisions and model turns run without
        // this lock; old generations stay available while their turns own them.
        let mut published = self.published.lock().await;
        published.generations.retain(|_, service| service.strong_count() > 0);
        published.agents.retain(|_, service| service.strong_count() > 0);
        let agent_key = agent.map(|plan| (generation.id.0, plan.name.clone()));
        let cached = agent_key.as_ref().map_or_else(
            || published.generations.get(&generation.id.0),
            |key| published.agents.get(key),
        );
        if let Some(service) = cached.and_then(Weak::upgrade)
            && Arc::ptr_eq(service.memory(), &memory)
            && !service.needs_republish()
        {
            owner.retain_child_service(Arc::clone(&service))?;
            return Ok(service);
        }
        let publication = crate::runtime::turn_publication::TurnPublication {
            generation: Arc::clone(generation),
            registry: Arc::clone(&ctx.tools_registry),
            mcp_tool: self.mcp_tool.clone(),
            security: Arc::clone(agent.map_or(security, |plan| &plan.security)),
            observer: Arc::clone(&ctx.observer),
            hooks: Arc::clone(&ctx.hooks),
            memory: Arc::clone(&memory),
            plugin_generation: self.plugin_generation,
        };
        let surface = crate::tools::capability::turn_state::TurnSurfaceKind::Channel;
        let service = match agent {
            Some(plan) => {
                publication
                    .publish_scoped(surface, None, Some(plan.surface.clone()))
                    .await?
            }
            None => publication.publish(surface).await?,
        };
        if let Err(error) = owner.retain_child_service(Arc::clone(&service)) {
            service
                .shutdown(std::time::Instant::now() + std::time::Duration::from_secs(2))
                .await;
            return Err(error);
        }
        match agent_key {
            Some(key) => {
                published.agents.insert(key, Arc::downgrade(&service));
            }
            None => {
                published.generations.insert(generation.id.0, Arc::downgrade(&service));
                published.latest = Some(Arc::clone(&service));
            }
        }
        Ok(service)
    }
}

#[cfg(test)]
impl Default for ChannelPublicationSlot {
    fn default() -> Self {
        Self::new(None, 0)
    }
}
