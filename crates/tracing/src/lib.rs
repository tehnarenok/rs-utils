#![deny(clippy::all)]

//! A configurable JSON event formatter for [`tracing_subscriber`].
//!
//! This crate provides [`JsonFormatter`], a structured JSON formatter for
//! [`tracing`] events.
//!
//! The formatter supports:
//!
//! - configurable JSON field names;
//! - root-level or nested event fields;
//! - optional Rust source-code and thread metadata;
//! - current-span and complete span-hierarchy output;
//! - extraction of selected fields from active spans;
//! - constant fields added to every event;
//! - compact or pretty-printed JSON.
//!
//! # Root-level fields
//!
//! The following fields are always written directly into the root JSON object:
//!
//! - timestamp;
//! - event level;
//! - constant fields configured with [`JsonFormatter::with_extra_field`];
//! - fields extracted from spans with
//!   [`JsonFormatter::add_field_from_spans`].
//!
//! Their placement is not affected by the event-field, Rust-metadata, or
//! tracing nesting configuration.
//!
//! # Basic usage
//!
//! Use [`JsonFormatter`] as the event formatter and
//! [`tracing_subscriber::fmt::format::JsonFields`] as the structured field
//! formatter:
//!
//! ```ignore
//! use tracing::info;
//! use tracing_subscriber::fmt::format::JsonFields;
//!
//! use your_crate_name::JsonFormatter;
//!
//! tracing_subscriber::fmt()
//!     .fmt_fields(JsonFields::new())
//!     .with_ansi(false)
//!     .event_format(JsonFormatter::new())
//!     .init();
//!
//! info!(
//!     request_id = "req-42",
//!     duration_ms = 15,
//!     "request completed"
//! );
//! ```
//!
//! `with_ansi(false)` should be called before `event_format(...)`, because
//! installing a custom event formatter changes the subscriber builder's type
//! and can make some formatting methods unavailable.
//!
//! # Default configuration
//!
//! [`JsonFormatter::new`] and [`JsonFormatter::default`] use
//! [`JsonFormatterPreset::Default`].
//!
//! The default preset has the following configuration:
//!
//! | Setting | Default |
//! |---|---|
//! | Timestamp | Always at the root as `"timestamp"` |
//! | Level | Always at the root as `"level"` |
//! | Event fields | At the root |
//! | Rust metadata | Nested under `"rs_ctx"` |
//! | Tracing information | Nested under `"tracing"` |
//! | Current span | Included |
//! | Complete span hierarchy | Included |
//! | Extracted span fields | None |
//! | Extra fields | None |
//! | Pretty printing | Disabled |
//!
//! The timestamp and level are always included at the root level. They are
//! not affected by the Rust metadata configuration.
//!
//! For example:
//!
//! ```ignore
//! tracing::info!(
//!     request_id = "req-42",
//!     duration_ms = 15,
//!     "request completed"
//! );
//! ```
//!
//! produces JSON with approximately the following structure:
//!
//! ```json
//! {
//!   "timestamp": "2026-08-21T10:00:00.000Z",
//!   "level": "INFO",
//!   "message": "request completed",
//!   "request_id": "req-42",
//!   "duration_ms": 15,
//!   "rs_ctx": {
//!     "target": "my_service",
//!     "filename": "src/main.rs",
//!     "line_number": 42,
//!     "thread_id": "ThreadId(1)",
//!     "thread_name": "main"
//!   },
//!   "tracing": {
//!     "span": {},
//!     "spans": []
//!   }
//! }
//! ```
//!
//! The exact metadata and span contents depend on the event, active spans,
//! and subscriber configuration.
//!
//! # Rust metadata
//!
//! Rust metadata consists of:
//!
//! - the tracing target;
//! - source filename;
//! - source line number;
//! - thread ID;
//! - thread name.
//!
//! It does not include the timestamp or event level. Those fields are always
//! written directly into the root JSON object.
//!
//! Rust metadata can be disabled:
//!
//! ```ignore
//! use logging::JsonFormatter;
//!
//! let formatter = JsonFormatter::new()
//!     .with_none_rust_metadata();
//! ```
//!
//! It can be written directly into the root object:
//!
//! ```ignore
//! use logging::JsonFormatter;
//!
//! let formatter = JsonFormatter::new()
//!     .with_root_rust_metadata();
//! ```
//!
//! Or it can be placed inside a named nested object:
//!
//! ```ignore
//! use logging::JsonFormatter;
//!
//! let formatter = JsonFormatter::new()
//!     .with_nested_rust_metadata("runtime");
//! ```
//!
//! # Event field placement
//!
//! Event fields are values recorded directly by tracing macros, including the
//! message and structured fields such as `request_id` or `duration_ms`.
//!
//! By default, event fields are written directly into the root JSON object.
//!
//! They can instead be grouped inside a nested object:
//!
//! ```ignore
//! use your_crate_name::JsonFormatter;
//!
//! let formatter = JsonFormatter::new()
//!     .with_nested_rest_fields("event");
//! ```
//!
//! This produces output with the following structure:
//!
//! ```json
//! {
//!   "timestamp": "2026-08-21T10:00:00.000Z",
//!   "level": "INFO",
//!   "event": {
//!     "message": "request completed",
//!     "request_id": "req-42"
//!   }
//! }
//! ```
//!
//! Use [`JsonFormatter::with_root_rest_fields`] to place event fields back at
//! the root level.
//!
//! # Tracing information
//!
//! Tracing information can include:
//!
//! - the currently active span;
//! - the complete hierarchy of active spans.
//!
//! By default, both are enabled and grouped under `"tracing"`.
//!
//! To place tracing information inside another nested field:
//!
//! ```ignore
//! use your_crate_name::JsonFormatter;
//!
//! let formatter = JsonFormatter::new()
//!     .with_nested_tracing("trace_context", true, true);
//! ```
//!
//! To place tracing information directly at the root:
//!
//! ```ignore
//! use your_crate_name::JsonFormatter;
//!
//! let formatter = JsonFormatter::new()
//!     .with_root_tracing(true, true);
//! ```
//!
//! To disable current-span and span-hierarchy output:
//!
//! ```ignore
//! use your_crate_name::JsonFormatter;
//!
//! let formatter = JsonFormatter::new()
//!     .with_none_tracing();
//! ```
//!
//! # Extracting fields from spans
//!
//! Request-scoped values are often recorded once on a span and inherited by
//! all events emitted inside that span:
//!
//! ```ignore
//! use tracing::Instrument;
//!
//! let request_span = tracing::info_span!(
//!     "request",
//!     request_id = "req-42",
//! );
//!
//! async {
//!     tracing::info!("processing request");
//! }
//! .instrument(request_span)
//! .await;
//! ```
//!
//! Use [`JsonFormatter::add_field_from_spans`] to copy a selected span field
//! into every formatted event:
//!
//! ```ignore
//! use your_crate_name::JsonFormatter;
//!
//! let formatter = JsonFormatter::new()
//!     .add_field_from_spans("request_id".to_owned());
//! ```
//!
//! This allows fields such as `request_id` or `user_id` to remain attached to
//! their spans while also appearing as directly searchable event fields.
//!
//! Span-field extraction is configured independently of tracing output.
//! Disabling tracing output does not necessarily disable explicitly configured
//! field extraction.
//!
//! # Adding constant fields
//!
//! Constant metadata can be added to every event using
//! [`JsonFormatter::with_extra_field`]:
//!
//! ```ignore
//! use serde_json::json;
//!
//! use your_crate_name::JsonFormatter;
//!
//! let formatter = JsonFormatter::new()
//!     .with_extra_field("service".to_owned(), json!("payments"))
//!     .with_extra_field("environment".to_owned(), json!("production"))
//!     .with_extra_field("version".to_owned(), json!("1.4.0"));
//! ```
//!
//! Use [`JsonFormatter::set_extra_fields`] to replace the complete extra-fields
//! map.
//!
//! # Pretty printing
//!
//! Pretty printing can be enabled for local development:
//!
//! ```ignore
//! use your_crate_name::JsonFormatter;
//!
//! let formatter = JsonFormatter::new()
//!     .with_pretty(true);
//! ```
//!
//! Pretty-printed JSON is easier to read manually but produces multi-line log
//! entries. Compact JSON is generally recommended in production because most
//! log collectors expect one complete JSON object per line.

mod init;
mod json_formatter;
#[cfg(feature = "otel_logs_custom_processor")]
mod tokio_log_processor;

pub use init::{InitBuilder, InitBuilderPresets};
pub use json_formatter::{FieldsNames, JsonFormatter, JsonFormatterPreset};
