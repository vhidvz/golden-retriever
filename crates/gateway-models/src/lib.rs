//! The model gateway client.
//!
//! The app never talks to a model vendor directly. Remote models are reached through one
//! configurable gateway that speaks the OpenRouter-compatible Chat Completions contract
//! (`/models`, `/chat/completions`, `/credits`) plus the extensions for the time pass
//! (`/access/time-pass`) and the activity list (`/activity`). The gateway holds every
//! upstream credential, enforces each person's entitlement on each request, and meters
//! usage. The full contract the gateway must honour is in the superrepo at
//! `docs/golden-retriever/contracts/model-gateway.md`.
//!
//! This crate knows nothing about Buddy, accounts or the interface. It turns HTTP into typed
//! results and typed errors; mapping those to words a person reads is the app's job, which is
//! also why no vendor name ever needs to leave this layer.

mod client;
mod config;
mod error;
pub mod sse;
mod toolcalls;
mod wire;

pub use client::{ChatEvent, FinishReason, ModelGateway, StreamOutcome};
pub use config::{ConfigError, ModelGatewayConfig, SUPPORTED_CONTRACTS, validate_base_url};
pub use error::{ErrorKind, GatewayError};
pub use wire::{
    AccessClass, ActivityEntry, ActivityKind, ActivityPage, Allowance, ChatMessage, ChatRequest, Credits, FunctionCall, FunctionDefinition,
    Generation, ModelRecord, Pricing, TimePass, ToolCall, ToolChoice, ToolDefinition, Usage,
};
