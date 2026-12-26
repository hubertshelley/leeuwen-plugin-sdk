//! Standalone protocol v1, manifest schema, validation, framing, server, and
//! subprocess client helpers for Leeuwen Images scientific image plugins.
//!
//! This crate intentionally has zero dependency on host UI frameworks or agent runtimes.

pub mod client;
pub mod framing;
pub mod manifest;
pub mod protocol;
pub mod server;
mod tree;
pub mod validate;

/// Major protocol version negotiated during `handshake`.
pub const PROTOCOL_MAJOR: u16 = 1;
/// Full semantic protocol version carried on every envelope frame.
pub const PROTOCOL_VERSION: &str = "1.0.0";
/// Current manifest schema version.
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;
/// Maximum allowed byte length for a single control-plane JSON line (4 MiB).
pub const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
/// Overflow-safe upper bound for image pixels (4 gigapixels).
pub const MAX_FRAME_PIXELS: u64 = 4_294_967_296;

pub use client::{PluginProcess, RunOutcome};
pub use manifest::{
    Capability, CommandSpec, Delivery, OutputKind, PackageManifest, ParamKind, ParamSpec,
    PixelFormat, ResourceEntry,
};
pub use protocol::{
    ArtifactKind, ArtifactRef, ErrorCode, FrameMeta, HandshakeResponse, Operation, ProtocolError,
    Request, Response, RunRequest, RunResult, ServerFrame, TableOutput,
};
pub use server::{PluginHandler, RequestContext, run_stdio};
pub use validate::{
    protocol_major_of, resolve_scoped_path, sha256_hex, validate_artifact, validate_manifest,
    validate_package_relative_path, validate_params, validate_roi,
};
