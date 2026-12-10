//! Direct HTTP/HTTPS request tool with SSRF address pinning and proxy scoping.

mod network;
#[cfg(test)]
mod tests;
mod tool;
mod transport;

#[cfg(test)]
pub(crate) use self::network::serve_one_request;
pub(crate) use self::network::{
    PinnedTarget, call_is_full, extract_host, is_non_global_ip, is_private_or_local_host, is_unroutable_host,
    is_unroutable_ip, lookup_host, lookup_host_blocking, resolve_pinned_target, resolves_to_non_global,
};
pub use self::tool::HttpRequestTool;
