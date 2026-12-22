//! The MCP client: other applications' servers, their tools, and the settings that name them.
//!
//! The Buddy is a client only; it never opens a server of its own (D-028). This crate holds the
//! `mcp.json` model and its validation, the stdio connection, and the small shape a tool's
//! result takes before the tool loop sees it (T9.1 and T9.2).

pub mod client;
pub mod oauth;
pub mod registry;
pub mod tools;

pub use client::{HttpAuth, McpClient, McpFailure};
pub use oauth::{CredentialBackend, KeyringStore, MemoryStore, Opener, StepUpRequest};
pub use registry::{McpError, McpFile, Permission, ServerConfig, Transport};
pub use tools::{ToolCall, ToolInfo};
