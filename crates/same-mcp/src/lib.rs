pub mod credentials;
pub mod gateway;
pub mod health;
pub mod lifecycle;
pub mod native;
pub mod permissions;
pub mod registry;
pub mod resolver;
pub mod router;
pub mod transport;

pub use gateway::{serve_profile_stdio, McpGatewayServer};
pub use health::{test_server_connection, McpHealthCheckResult};
pub use native::{
    DynamicToolProvider, NativeMcpPolicy, NativeMcpRole, NativeToolOutcome, NativeToolProvider,
    NativeToolRegistry, NATIVE_SERVER_ID, NATIVE_SERVER_NAME,
};
pub use permissions::{
    evaluate_tool_permission, ResolvedServerPolicy, ResolvedToolPolicy, ToolDecision,
};
pub use registry::McpRegistry;
pub use resolver::{
    decode_exec_target, encode_exec_target, resolve_from_parts, resolve_mcp_policy,
    ExtensionMcpContext, McpScopeContext, ResolvedMcpPolicy, ResolvedServerEntry,
};
pub use router::{
    format_namespaced_tool, sanitize_segment, ToolRoute, ToolRouter, MAX_TOOL_NAME_LEN,
};
