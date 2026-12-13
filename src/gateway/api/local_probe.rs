//! Authenticated, fixed loopback runtime TCP health checks. A listening socket
//! indicates reachability, not the identity or readiness of a model server.

use axum::Json;
use futures_util::future::join_all;
use serde::Serialize;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;

const CONNECT_TIMEOUT: Duration = Duration::from_millis(350);

#[derive(Clone, Copy)]
struct Runtime {
    id: &'static str,
    name: &'static str,
    port: u16,
}

const RUNTIMES: [Runtime; 13] = [
    Runtime {
        id: "ollama",
        name: "Ollama",
        port: 11434,
    },
    Runtime {
        id: "tensvode",
        name: "Tensvode",
        port: 18080,
    },
    Runtime {
        id: "lmstudio",
        name: "LM Studio",
        port: 1234,
    },
    Runtime {
        id: "mlx",
        name: "MLX-LM",
        port: 8080,
    },
    Runtime {
        id: "llamacpp",
        name: "llama.cpp",
        port: 8080,
    },
    Runtime {
        id: "vllm",
        name: "vLLM",
        port: 8000,
    },
    Runtime {
        id: "sglang",
        name: "SGLang",
        port: 30000,
    },
    Runtime {
        id: "jan",
        name: "Jan",
        port: 1337,
    },
    Runtime {
        id: "localai",
        name: "LocalAI",
        port: 8080,
    },
    Runtime {
        id: "koboldcpp",
        name: "KoboldCpp",
        port: 5001,
    },
    Runtime {
        id: "tabbyapi",
        name: "TabbyAPI",
        port: 5000,
    },
    Runtime {
        id: "exo",
        name: "EXO",
        port: 52415,
    },
    Runtime {
        id: "custom_local",
        name: "OpenAI-Compatible Local",
        port: 8000,
    },
];

#[derive(Serialize)]
struct RuntimeHealth {
    id: &'static str,
    name: &'static str,
    port: u16,
    base_url: String,
    online: bool,
    latency_ms: Option<u128>,
}

#[derive(Serialize)]
pub(super) struct LocalHealth {
    os: &'static str,
    runtimes: Vec<RuntimeHealth>,
}

fn ordered_runtimes(os: &str) -> [Runtime; 13] {
    let priority: &[&str] = match os {
        "macos" => &["mlx", "lmstudio", "ollama", "llamacpp"],
        "linux" => &["vllm", "ollama", "sglang", "llamacpp"],
        _ => &[],
    };
    let mut runtimes = RUNTIMES;
    runtimes.sort_by_key(|runtime| {
        priority
            .iter()
            .position(|id| *id == runtime.id)
            .unwrap_or(priority.len())
    });
    runtimes
}

async fn check(runtime: Runtime) -> RuntimeHealth {
    let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, runtime.port);
    let start = Instant::now();
    let online = matches!(
        tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)).await,
        Ok(Ok(_))
    );
    let suffix = if runtime.id == "ollama" { "" } else { "/v1" };
    RuntimeHealth {
        id: runtime.id,
        name: runtime.name,
        port: runtime.port,
        base_url: format!("http://{addr}{suffix}"),
        online,
        latency_ms: online.then(|| start.elapsed().as_millis()),
    }
}

/// GET `/api/providers/local/probe`. No request or configuration input can
/// change the destination; no application data is sent to the socket.
pub(super) async fn get_local_probe() -> Json<LocalHealth> {
    let os = std::env::consts::OS;
    Json(LocalHealth {
        os,
        runtimes: join_all(ordered_runtimes(os).into_iter().map(check)).await,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::api::test_support::serve_config;
    use crate::security::policy::AutonomyLevel;
    use reqwest::Method;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn endpoint_requires_auth_and_allows_read_only() -> anyhow::Result<()> {
        tokio::time::timeout(Duration::from_secs(30), async {
            let served = serve_config(|config| config.autonomy.level = AutonomyLevel::ReadOnly).await;
            let path = "/api/providers/local/probe";
            let (status, _) = served.call_anonymous(Method::GET, path, None).await;
            assert_eq!(status, 401, "anonymous health requests must be refused");
            let (status, body) = served.call(Method::GET, path, None).await;
            assert_eq!(status, 200, "read-only health request failed: {body}");
            let response: serde_json::Value = serde_json::from_str(&body)?;
            assert_eq!(
                response.get("os").and_then(serde_json::Value::as_str),
                Some(std::env::consts::OS),
                "host OS missing"
            );
            assert_eq!(
                response
                    .get("runtimes")
                    .and_then(serde_json::Value::as_array)
                    .map(Vec::len),
                Some(13),
                "runtime catalog incomplete"
            );
            let tensvode = response
                .get("runtimes")
                .and_then(serde_json::Value::as_array)
                .and_then(|items| {
                    items
                        .iter()
                        .find(|item| item.get("id").and_then(serde_json::Value::as_str) == Some("tensvode"))
                });
            assert_eq!(
                tensvode
                    .and_then(|item| item.get("port"))
                    .and_then(serde_json::Value::as_u64),
                Some(18080),
                "tensvode runtime port missing"
            );
            assert_eq!(
                tensvode
                    .and_then(|item| item.get("base_url"))
                    .and_then(serde_json::Value::as_str),
                Some("http://127.0.0.1:18080/v1"),
                "tensvode runtime base_url mismatch"
            );
            Ok::<(), anyhow::Error>(())
        })
        .await??;
        Ok(())
    }

    #[tokio::test]
    async fn bound_loopback_listener_is_online() -> anyhow::Result<()> {
        tokio::time::timeout(Duration::from_secs(5), async {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
            let port = listener.local_addr()?.port();
            let health = check(Runtime {
                id: "test_runtime",
                name: "Test runtime",
                port,
            })
            .await;
            assert!(health.online, "bound loopback listener must be reachable");
            assert!(health.latency_ms.is_some(), "successful connection must report latency");
            Ok::<(), anyhow::Error>(())
        })
        .await??;
        Ok(())
    }

    #[test]
    fn os_priority_is_stable() {
        for (os, expected) in [
            ("macos", ["mlx", "lmstudio", "ollama", "llamacpp"]),
            ("linux", ["vllm", "ollama", "sglang", "llamacpp"]),
        ] {
            let actual: Vec<_> = ordered_runtimes(os)
                .into_iter()
                .take(4)
                .map(|runtime| runtime.id)
                .collect();
            assert_eq!(actual, expected, "incorrect runtime priority for {os}");
        }
    }
}
