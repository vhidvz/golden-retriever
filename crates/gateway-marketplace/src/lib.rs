//! The marketplace client for the shared server.
//!
//! This foundation crate speaks the contract in
//! `docs/golden-retriever/contracts/marketplace.md`: the public catalog and signed-in listings,
//! entitlements, device registration, wrapped content keys, encrypted artifacts, publisher
//! applications and earnings. It also verifies and decrypts artifacts in memory with the
//! server's exact content-protection construction and verifies version signatures.
//!
//! It knows nothing about Tauri, the app's interface or its storage. Plaintext and keys stay
//! inside redacted, zeroizing types here; mapping results to words or persistence belongs to
//! the app layer (T8.2b/T8.4).

pub mod artifact;
pub mod client;
pub mod config;
pub mod crypto;
pub mod error;
pub mod executable;
pub mod wire;

pub use artifact::{
    ARTIFACT_MANIFEST_VERSION, ArtifactAction, ArtifactError, ArtifactStep, ControlLocator, DeclarativeArtifact, LocalizedText, PERMISSION_ALLOWLIST,
    parse_artifact,
};
pub use client::{BUDDY_SLUG, CatalogFilter, MarketplaceClient};
pub use config::{ConfigError, MarketplaceConfig, Setup, SharedSection, setup_from_json, setup_from_section};
pub use crypto::{
    ARTIFACT_ALGORITHM, ContentKey, CryptoError, DeviceKeyPair, KEY_ALGORITHM, Plaintext, artifact_hash, canonical_signing_bytes, decrypt_artifact,
    decrypt_version, unwrap_content_key, unwrap_wrapped_key, verify_artifact, verify_version, verify_version_signature,
};
pub use error::{ErrorKind, MarketplaceError};
pub use executable::{
    COMPONENT_FORMAT, COMPONENT_WORLD, CONTAINER_MAGIC, ComponentDescriptor, DEFAULT_MEMORY_MIB, DEFAULT_OUTPUT_BYTES, DEFAULT_TIMEOUT_MS,
    EXECUTABLE_MANIFEST_VERSION, EXECUTABLE_RUNTIME, ExecutableAction, ExecutableContainer, ExecutableError, ExecutableInput, ExecutableInputKind,
    ExecutableLimits, ExecutableManifest, HEADER_LENGTH_BYTES, HostCeilings, MAX_CHOICE_VALUES, MAX_COMPONENT_BYTES, MAX_EXEC_ACTIONS,
    MAX_EXEC_INPUTS, MAX_HEADER_BYTES, MAX_INPUT_CHARS, MAX_MEMORY_MIB, MAX_OUTPUT_BYTES, MAX_TIMEOUT_MS, MIN_MEMORY_MIB, MIN_OUTPUT_BYTES,
    MIN_TIMEOUT_MS, build_executable_container, parse_executable_container, parse_executable_manifest, parse_executable_manifest_value,
    verify_component_bytes,
};
pub use wire::{
    ApplicationStatus, CatalogRow, Device, DeviceStatus, Earnings, EarningsPublisher, EncryptionInfo, Entitlement, EntitlementKind, EntitlementState,
    ErrorEnvelope, ErrorMetadata, ErrorObject, KycStatus, ListingDetail, Payout, PayoutStatus, Pricing, Publisher, PublisherApplication,
    PublisherApply, PublisherKind, PublisherVersion, PublisherVersionRequest, VersionPublic, WrappedKey,
};
