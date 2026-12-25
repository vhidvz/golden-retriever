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
pub use wire::{
    ApplicationStatus, CatalogRow, Device, DeviceStatus, Earnings, EarningsPublisher, EncryptionInfo, Entitlement, EntitlementKind, EntitlementState,
    ErrorEnvelope, ErrorMetadata, ErrorObject, KycStatus, ListingDetail, Payout, PayoutStatus, Pricing, Publisher, PublisherApplication,
    PublisherApply, PublisherKind, PublisherVersion, PublisherVersionRequest, VersionPublic, WrappedKey,
};
