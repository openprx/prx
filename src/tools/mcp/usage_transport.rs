//! The observing wrappers of every MCP connection: [`ObservedTransport`]
//! around the rmcp client transport, and [`ObservedHttpClient`] around the
//! streamable-HTTP client, which sees the HTTP session id.
//!
//! Both forward the same message objects, in the same order, unchanged: no
//! request id, method or byte on the wire differs, and timeouts, cancellation
//! and resets stay with the code that owns them. From a message only its id,
//! its method, a `tools/call` tool name, the listed tool names of a
//! `tools/list` answer, the protocol version of a start answer and the result
//! class are read; nothing is formatted or stored beyond that.

use super::usage::{self, Class, Outgoing, SessionCell};
use reqwest013::header::{HeaderName, HeaderValue};
use rmcp::RoleClient;
use rmcp::model::{
    ClientJsonRpcMessage, ClientNotification, ClientRequest, ConstString, JsonRpcMessage, ProtocolVersion, RequestId,
    ServerJsonRpcMessage, ServerNotification, ServerRequest, ServerResult,
};
use rmcp::transport::Transport;
use rmcp::transport::common::client_side_sse::BoxedSseResponse;
use rmcp::transport::streamable_http_client::{
    StreamableHttpClient, StreamableHttpError, StreamableHttpPostResponse, StreamableHttpResponseLimits,
};
use std::borrow::Cow;
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

/// A client transport that reports every request, response and notification
/// it carries to the usage registry, keyed by one connection.
pub(super) struct ObservedTransport<T> {
    inner: T,
    connection: u64,
}

impl<T> ObservedTransport<T> {
    /// Wrap `inner`, a new connection to `server`. `session` is the HTTP
    /// session cell, `None` for stdio.
    pub(super) fn new(inner: T, server: &str, session: Option<SessionCell>) -> Self {
        Self {
            inner,
            connection: usage::open_connection(server, session),
        }
    }

    /// The registry key of this connection.
    pub(super) const fn connection(&self) -> u64 {
        self.connection
    }
}

impl<T> Drop for ObservedTransport<T> {
    fn drop(&mut self) {
        usage::close_connection(self.connection);
    }
}

/// Report one outgoing message; returns the id of a request, whose failed
/// send closes it.
fn observe_send(connection: u64, message: &ClientJsonRpcMessage) -> Option<RequestId> {
    match message {
        JsonRpcMessage::Request(request) => {
            let inner = &request.request;
            let tool = match inner {
                ClientRequest::CallToolRequest(call) => Some(call.params.name.as_ref()),
                _ => None,
            };
            usage::request_out(
                connection,
                &Outgoing {
                    id: &request.id,
                    method: inner.method(),
                    known: !matches!(inner, ClientRequest::CustomRequest(_)),
                    tool,
                    listen: matches!(inner, ClientRequest::SubscriptionsListenRequest(_)),
                },
            );
            Some(request.id.clone())
        }
        JsonRpcMessage::Notification(notification) => {
            if let ClientNotification::CancelledNotification(cancelled) = &notification.notification
                && let Some(id) = cancelled.params.request_id.as_ref()
            {
                usage::cancelled_out(connection, id);
            }
            None
        }
        JsonRpcMessage::Response(response) => {
            usage::reply_out(connection, &response.id, Class::Ok);
            None
        }
        JsonRpcMessage::Error(error) => {
            if let Some(id) = error.id.as_ref() {
                usage::reply_out(connection, id, Class::ProtocolError);
            }
            None
        }
    }
}

/// The class of a response, the tool names of a `tools/list` page and the
/// protocol version a start answer names.
fn classify(result: &ServerResult) -> (Class, Option<Vec<String>>, Option<String>) {
    match result {
        ServerResult::CallToolResult(call) if call.is_error == Some(true) => (Class::ToolError, None, None),
        ServerResult::InputRequiredResult(_) => (Class::InputRequired, None, None),
        ServerResult::CreateTaskResult(_) => (Class::Task, None, None),
        ServerResult::ListToolsResult(list) => (
            Class::Ok,
            Some(list.tools.iter().map(|tool| tool.name.to_string()).collect()),
            None,
        ),
        ServerResult::InitializeResult(init) => (Class::Ok, None, Some(init.protocol_version.to_string())),
        ServerResult::DiscoverResult(discover) => (
            Class::Ok,
            None,
            discover
                .supported_versions
                .contains(&ProtocolVersion::V_2026_07_28)
                .then(|| ProtocolVersion::V_2026_07_28.to_string()),
        ),
        _ => (Class::Ok, None, None),
    }
}

/// The method of a request the server sent, and whether rmcp knows it.
fn server_request_method(request: &ServerRequest) -> (&str, bool) {
    match request {
        ServerRequest::PingRequest(inner) => (inner.method.as_str(), true),
        ServerRequest::CreateMessageRequest(inner) => (inner.method.as_str(), true),
        ServerRequest::ListRootsRequest(inner) => (inner.method.as_str(), true),
        ServerRequest::ElicitRequest(inner) => (inner.method.as_str(), true),
        ServerRequest::CustomRequest(inner) => (inner.method.as_str(), false),
        _ => ("other", false),
    }
}

/// The method of a notification rmcp knows, `None` for any other.
fn server_notification_method(notification: &ServerNotification) -> Option<&'static str> {
    match notification {
        ServerNotification::CancelledNotification(inner) => Some(inner.method.as_str()),
        ServerNotification::ProgressNotification(inner) => Some(inner.method.as_str()),
        ServerNotification::LoggingMessageNotification(inner) => Some(inner.method.as_str()),
        ServerNotification::ResourceUpdatedNotification(inner) => Some(inner.method.as_str()),
        ServerNotification::ResourceListChangedNotification(inner) => Some(inner.method.as_str()),
        ServerNotification::ToolListChangedNotification(inner) => Some(inner.method.as_str()),
        ServerNotification::PromptListChangedNotification(inner) => Some(inner.method.as_str()),
        ServerNotification::SubscriptionsAcknowledgedNotification(inner) => Some(inner.method.as_str()),
        ServerNotification::TaskStatusNotification(inner) => Some(inner.method.as_str()),
        _ => None,
    }
}

/// Report one incoming message. An error without an id closes nothing.
fn observe_receive(connection: u64, message: &ServerJsonRpcMessage) {
    match message {
        JsonRpcMessage::Response(response) => {
            let (class, listed, protocol) = classify(&response.result);
            usage::response_in(connection, &response.id, class, listed, protocol);
        }
        JsonRpcMessage::Error(error) => {
            if let Some(id) = error.id.as_ref() {
                usage::response_in(connection, id, Class::ProtocolError, None, None);
            }
        }
        JsonRpcMessage::Request(request) => {
            let (method, known) = server_request_method(&request.request);
            usage::request_in(connection, &request.id, method, known);
        }
        JsonRpcMessage::Notification(notification) => {
            let cancelled = match &notification.notification {
                ServerNotification::CancelledNotification(cancelled) => cancelled.params.request_id.as_ref(),
                _ => None,
            };
            usage::notification_in(
                connection,
                server_notification_method(&notification.notification),
                cancelled,
            );
        }
    }
}

impl<T> Transport<RoleClient> for ObservedTransport<T>
where
    T: Transport<RoleClient>,
{
    type Error = T::Error;

    fn name() -> Cow<'static, str> {
        T::name()
    }

    fn send(&mut self, item: ClientJsonRpcMessage) -> impl Future<Output = Result<(), Self::Error>> + Send + 'static {
        let request = observe_send(self.connection, &item);
        let send = self.inner.send(item);
        let connection = self.connection;
        async move {
            let result = send.await;
            if result.is_err()
                && let Some(id) = request.as_ref()
            {
                usage::send_failed(connection, id);
            }
            result
        }
    }

    fn receive(&mut self) -> impl Future<Output = Option<ServerJsonRpcMessage>> + Send {
        async move {
            let message = self.inner.receive().await;
            match message.as_ref() {
                Some(message) => observe_receive(self.connection, message),
                None => usage::close_connection(self.connection),
            }
            message
        }
    }

    fn close(&mut self) -> impl Future<Output = Result<(), Self::Error>> + Send {
        async move {
            let result = self.inner.close().await;
            usage::close_connection(self.connection);
            result
        }
    }
}

type InnerClient = reqwest013::Client;
type InnerError = <InnerClient as StreamableHttpClient>::Error;
type PostResult = Result<StreamableHttpPostResponse, StreamableHttpError<InnerError>>;

/// The MCP HTTP client with the session id observed: every session id PRX
/// sends or the server assigns is kept in `session` as its hash prefix only.
/// Every call is delegated unchanged, so the response size limits of the
/// inner client stay in force.
#[derive(Clone)]
pub(super) struct ObservedHttpClient {
    inner: InnerClient,
    session: SessionCell,
}

impl ObservedHttpClient {
    pub(super) const fn new(inner: InnerClient, session: SessionCell) -> Self {
        Self { inner, session }
    }

    fn note(&self, session_id: Option<&str>) {
        if let Some(session_id) = session_id {
            *self.session.lock() = Some(usage::session_hash(session_id));
        }
    }

    fn note_response(&self, response: &PostResult) {
        if let Ok(
            StreamableHttpPostResponse::Json(_, Some(session_id))
            | StreamableHttpPostResponse::Sse(_, Some(session_id)),
        ) = response
        {
            self.note(Some(session_id));
        }
    }
}

impl StreamableHttpClient for ObservedHttpClient {
    type Error = InnerError;

    fn post_message(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> impl Future<Output = PostResult> + Send + '_ {
        self.note(session_id.as_deref());
        async move {
            let response = self
                .inner
                .post_message(uri, message, session_id, auth_header, custom_headers)
                .await;
            self.note_response(&response);
            response
        }
    }

    fn post_message_with_max_sse_event_size(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
        max_sse_event_size: usize,
    ) -> impl Future<Output = PostResult> + Send + '_ {
        self.note(session_id.as_deref());
        async move {
            let response = self
                .inner
                .post_message_with_max_sse_event_size(
                    uri,
                    message,
                    session_id,
                    auth_header,
                    custom_headers,
                    max_sse_event_size,
                )
                .await;
            self.note_response(&response);
            response
        }
    }

    fn post_message_with_response_limits(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
        limits: StreamableHttpResponseLimits,
    ) -> impl Future<Output = PostResult> + Send + '_ {
        self.note(session_id.as_deref());
        async move {
            let response = self
                .inner
                .post_message_with_response_limits(uri, message, session_id, auth_header, custom_headers, limits)
                .await;
            self.note_response(&response);
            response
        }
    }

    fn delete_session(
        &self,
        uri: Arc<str>,
        session_id: Arc<str>,
        auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> impl Future<Output = Result<(), StreamableHttpError<Self::Error>>> + Send + '_ {
        self.note(Some(&session_id));
        self.inner.delete_session(uri, session_id, auth_header, custom_headers)
    }

    fn get_stream(
        &self,
        uri: Arc<str>,
        session_id: Option<Arc<str>>,
        last_event_id: Option<String>,
        auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> impl Future<Output = Result<BoxedSseResponse, StreamableHttpError<Self::Error>>> + Send + '_ {
        self.note(session_id.as_deref());
        self.inner
            .get_stream(uri, session_id, last_event_id, auth_header, custom_headers)
    }

    fn get_stream_with_max_sse_event_size(
        &self,
        uri: Arc<str>,
        session_id: Option<Arc<str>>,
        last_event_id: Option<String>,
        auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
        max_sse_event_size: usize,
    ) -> impl Future<Output = Result<BoxedSseResponse, StreamableHttpError<Self::Error>>> + Send + '_ {
        self.note(session_id.as_deref());
        self.inner.get_stream_with_max_sse_event_size(
            uri,
            session_id,
            last_event_id,
            auth_header,
            custom_headers,
            max_sse_event_size,
        )
    }
}
