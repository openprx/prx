//! Direct local-only passthrough implementation of [`crate::tunnel::Tunnel`].

use async_trait::async_trait as prx_async_trait;

const BACKEND_LABEL: &str = "none";

/// Local-only passthrough backend that performs no external port forwarding.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalPassthrough;

#[prx_async_trait]
impl crate::tunnel::Tunnel for LocalPassthrough {
    fn name(&self) -> &'_ str {
        BACKEND_LABEL
    }

    async fn start(&self, bind_host: &str, bind_port: u16) -> anyhow::Result<String> {
        Ok(format!("http://{bind_host}:{bind_port}"))
    }

    async fn stop(&self) -> anyhow::Result<()> {
        Ok(())
    }

    async fn health_check(&self) -> core::primitive::bool {
        true
    }

    fn public_url(&self) -> core::option::Option<String> {
        None
    }
}

#[cfg(all(test, not(doctest)))]
mod tests {
    use crate::tunnel::{NoneTunnel, Tunnel};
    use tokio::test as async_test;

    #[async_test]
    async fn passthrough_reports_local_origin_without_external_url() {
        let adapter = NoneTunnel;
        assert_eq!(adapter.name(), "none");
        assert!(adapter.public_url().is_none());
        assert!(adapter.health_check().await);

        let origin = adapter
            .start("127.0.0.1", 9123)
            .await
            .expect("test: passthrough start always succeeds");
        assert_eq!(origin, "http://127.0.0.1:9123");

        adapter.stop().await.expect("test: passthrough stop always succeeds");
    }
}
