use std::{
    collections::HashSet,
    fmt::{self},
};

use chrono::{SecondsFormat, Utc};
use serde_json::{Map, Number, Value};
use tracing::{Event, Subscriber};
use tracing_subscriber::{
    fmt::{
        FmtContext,
        format::{FormatEvent, JsonFields, Writer},
    },
    registry::LookupSpan,
};

#[cfg(feature = "otel")]
use opentelemetry::trace::TraceContextExt;
#[cfg(feature = "otel")]
use tracing_opentelemetry::OpenTelemetrySpanExt;

mod builder;
mod json_visitor;
mod presets;
mod span_to_json;

pub use presets::JsonFormatterPreset;

/// Configures the JSON field names used by [`JsonFormatter`].
///
/// This allows callers to adapt the formatter's output to an existing logging
/// schema without changing the formatter implementation. For example,
/// `timestamp` could be changed to `"@timestamp"` for compatibility with some
/// log-processing systems.
pub struct FieldsNames {
    /// Name of the root-level JSON field containing the event timestamp.
    ///
    /// The timestamp is always included and is not affected by
    /// [`RustMetadata`].
    pub(crate) timestamp: &'static str,

    /// Name of the root-level JSON field containing the event severity level.
    ///
    /// The level is always included and is not affected by [`RustMetadata`].
    pub(crate) level: &'static str,

    /// Name of the JSON field containing the complete span hierarchy.
    ///
    /// This field is used when [`SpansConfig::show_all_spans`] is enabled.
    pub(crate) spans: &'static str,

    /// Name of the JSON field containing the current span.
    ///
    /// This field is used when [`SpansConfig::show_current_span`] is enabled.
    pub(crate) span: &'static str,

    /// Name of the JSON field containing the tracing event target.
    ///
    /// The target is usually the Rust module path that emitted the event,
    /// unless it was explicitly overridden in the tracing macro.
    ///
    /// Its presence and placement are controlled by [`RustMetadata`].
    pub(crate) target: &'static str,

    /// Name of the JSON field containing the source filename.
    pub(crate) filename: &'static str,

    /// Name of the JSON field containing the source line number.
    ///
    /// Its presence and placement are controlled by [`RustMetadata`].
    pub(crate) line_number: &'static str,

    /// Name of the JSON field containing the identifier of the thread that
    /// emitted the event.
    ///
    /// Its presence and placement are controlled by [`RustMetadata`].
    pub(crate) thread_id: &'static str,

    /// Name of the JSON field containing the name of the thread that emitted
    /// the event.
    ///
    /// The value may be absent if the thread does not have a name.
    ///
    /// Its presence and placement are controlled by [`RustMetadata`].
    pub(crate) thread_name: &'static str,

    /// Name of the event message field.
    pub(crate) message: &'static str,

    pub(crate) trace_id: &'static str,
    pub(crate) span_id: &'static str,
}

/// Controls how Rust- and tracing-specific event metadata is written to the
/// resulting JSON object.
///
/// This metadata includes:
/// + thread_name
/// + thread_id
/// + filename
/// + target
/// + line_number
///
/// Metadata includes formatter-generated fields such as the target, source
/// location, and thread information will not be included. It does not include fields
/// explicitly recorded by the application on the event itself.
#[derive(PartialEq)]
pub enum RustMetadata {
    /// Do not include Rust- or tracing-specific metadata.
    None,

    /// Write metadata fields directly into the root JSON object.
    ///
    /// For example:
    ///
    /// ```json
    /// {
    ///   "target": "my_app::service"
    /// }
    /// ```
    Root,

    /// Group metadata fields inside a nested JSON object with the given name.
    ///
    /// For example, using `"rs_ctx"` as the field name produces:
    ///
    /// ```json
    /// {
    ///   "rs_ctx": {
    ///     "target": "my_app::service"
    ///   }
    /// }
    /// ```
    Nested(&'static str),
}

/// Controls where ordinary event fields are placed in the resulting JSON
/// object.
///
/// "Rest fields" are fields recorded directly on the tracing event that are not
/// handled specially by another formatter option.
pub enum RestFields {
    /// Write event fields directly into the root JSON object.
    ///
    /// For example, `info!(user_id = 42, "request completed")` may produce:
    ///
    /// ```json
    /// {
    ///   "message": "request completed",
    ///   "user_id": 42
    /// }
    /// ```
    Root,

    /// Group event fields inside a nested JSON object with the given name.
    ///
    /// For example, using `"fields"` as the field name may produce:
    ///
    /// ```json
    /// {
    ///   "fields": {
    ///     "message": "request completed",
    ///     "user_id": 42
    ///   }
    /// }
    /// ```
    Nested(&'static str),
}

/// Configures which span information is included in each formatted event.
pub struct SpansConfig {
    /// Whether to include the fields and metadata of the currently active span.
    ///
    /// The current span is the innermost span in the active span hierarchy.
    show_current_span: bool,

    /// Whether to include the complete hierarchy of active spans.
    ///
    /// The hierarchy normally starts with the root span and ends with the
    /// currently active span.
    show_all_spans: bool,
}

/// Controls whether and where tracing span information is written to JSON.
pub enum Tracing {
    /// Do not include current-span or span-hierarchy information.
    None,

    /// Write enabled span information directly into the root JSON object.
    ///
    /// The exact fields written are controlled by [`SpansConfig`].
    Root {
        /// Configuration specifying which kinds of span information to include.
        config: SpansConfig,
    },

    /// Group enabled span information inside a nested JSON object.
    Nested {
        /// Name of the JSON object that will contain the span information.
        field_name: &'static str,

        /// Configuration specifying which kinds of span information to include.
        config: SpansConfig,
    },
}

#[cfg(feature = "otel")]
#[derive(PartialEq, Eq)]
pub enum Otel {
    None,

    Root,

    Nested(&'static str),
}

impl Tracing {
    /// Returns whether the currently active span should be included in the
    /// formatted event.
    ///
    /// Returns `false` when tracing information is disabled entirely.
    fn show_current_span(&self) -> bool {
        match self {
            Self::None => false,
            Self::Nested {
                field_name: _,
                config,
            } => config.show_current_span,
            Self::Root { config } => config.show_current_span,
        }
    }

    /// Returns whether the complete active span hierarchy should be included
    /// in the formatted event.
    ///
    /// Returns `false` when tracing information is disabled entirely.
    fn show_all_spans(&self) -> bool {
        match self {
            Self::None => false,
            Self::Nested {
                field_name: _,
                config,
            } => config.show_all_spans,
            Self::Root { config } => config.show_all_spans,
        }
    }
}

/// Formats [`tracing`] events as structured JSON objects.
///
/// The formatter supports configurable field names, constant extra fields,
/// promotion of selected span fields, configurable metadata placement, and
/// optional serialization of the active span hierarchy.
pub struct JsonFormatter {
    /// Names used for formatter-generated JSON fields.
    pub(crate) field_names: FieldsNames,

    /// Constant fields added to every formatted event.
    ///
    /// These fields can be used for application-wide metadata such as the
    /// service name, deployment environment, version, or cluster name.
    pub(crate) extra_fields: Map<String, Value>,

    /// Names of fields that should be extracted from active spans and copied
    /// into the formatted event.
    ///
    /// This is useful for correlation fields such as `request_id`, `trace_id`,
    /// or `user_id`, allowing them to appear as ordinary searchable log fields
    /// while still remaining attached to their spans.
    pub(crate) extract_fields_from_spans: HashSet<String>,

    /// Controls whether Rust/tracing metadata is omitted, written at the root,
    /// or grouped inside a nested object.
    pub(crate) rust_metadata: RustMetadata,

    /// Controls whether ordinary event fields are written at the root or
    /// grouped inside a nested object.
    pub(crate) rest_fields: RestFields,

    /// Controls whether current-span and full span-hierarchy information is
    /// included and where it is placed.
    pub(crate) tracing: Tracing,

    /// Whether the resulting JSON should be pretty-printed.
    ///
    /// Pretty printing improves readability for humans but increases log size
    /// and may produce multi-line entries, which can be inconvenient for log
    /// collectors expecting one JSON object per line.
    pub(crate) pretty: bool,

    #[cfg(feature = "otel")]
    pub(crate) otel: Otel,
}

impl<S> FormatEvent<S, JsonFields> for JsonFormatter
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, JsonFields>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let metadata = event.metadata();
        let mut root = Map::new();
        let mut rs_fields = Map::new();
        let mut tracing_fields = Map::new();

        root.append(&mut self.extra_fields.clone());

        let mut custom_fields = Map::new();

        event.record(&mut json_visitor::JsonVisitor::new(&mut custom_fields));

        if self.field_names.message != "message"
            && let Some(message) = custom_fields.remove("message")
        {
            custom_fields.insert(self.field_names.message.into(), message);
        }

        match self.rest_fields {
            RestFields::Root => {
                root.append(&mut custom_fields);
            }
            RestFields::Nested(field_name) => {
                root.insert(field_name.into(), custom_fields.into());
            }
        }

        let spans: Vec<Map<String, Value>> = ctx
            .event_scope()
            .map(|scope| {
                scope
                    .from_root()
                    .map(span_to_json::span_to_json::<S>)
                    .collect()
            })
            .unwrap_or_default();

        for field_name in &self.extract_fields_from_spans {
            let field_value = spans
                .iter()
                .rev()
                .find_map(|span| span.get(field_name).cloned());

            if let Some(field_value) = field_value {
                root.insert(field_name.into(), field_value);
            }
        }

        if self.rust_metadata != RustMetadata::None {
            rs_fields.insert(
                self.field_names.target.into(),
                Value::String(metadata.target().to_owned()),
            );

            if let Some(filename) = metadata.file() {
                rs_fields.insert(
                    self.field_names.filename.into(),
                    Value::String(filename.to_owned()),
                );
            }

            if let Some(line) = metadata.line() {
                rs_fields.insert(
                    self.field_names.line_number.into(),
                    Value::Number(Number::from(line)),
                );
            }

            let thread = std::thread::current();

            rs_fields.insert(
                self.field_names.thread_name.into(),
                Value::String(thread.name().unwrap_or("unnamed").to_owned()),
            );

            rs_fields.insert(
                self.field_names.thread_id.into(),
                Value::String(format!("{:?}", thread.id())),
            );
        }

        #[cfg(feature = "otel")]
        if self.otel != Otel::None {
            let context = tracing::Span::current().context();
            let otel_span = context.span();
            let span_context = otel_span.span_context();

            let mut otel_fields = Map::new();

            if span_context.is_valid() {
                otel_fields.insert(
                    self.field_names.trace_id.into(),
                    span_context.trace_id().to_string().into(),
                );

                otel_fields.insert(
                    self.field_names.span_id.into(),
                    span_context.span_id().to_string().into(),
                );
            }

            match self.otel {
                Otel::None => {}
                Otel::Root => {
                    root.append(&mut otel_fields);
                }
                Otel::Nested(field_name) => {
                    root.insert(field_name.into(), otel_fields.into());
                }
            }
        }

        if self.tracing.show_current_span()
            && let Some(current_span) = spans.last().cloned()
        {
            tracing_fields.insert(self.field_names.span.into(), Value::Object(current_span));
        }

        if !spans.is_empty() && self.tracing.show_all_spans() {
            tracing_fields.insert(
                self.field_names.spans.into(),
                Value::Array(spans.into_iter().map(Value::Object).collect()),
            );
        }

        match self.rust_metadata {
            RustMetadata::None => {}
            RustMetadata::Root => {
                root.append(&mut rs_fields);
            }
            RustMetadata::Nested(field) => {
                if !rs_fields.is_empty() {
                    root.insert(field.into(), rs_fields.into());
                }
            }
        }

        match self.tracing {
            Tracing::None => {}
            Tracing::Root { config: _ } => {
                root.append(&mut tracing_fields);
            }
            Tracing::Nested {
                field_name,
                config: _,
            } => {
                if !tracing_fields.is_empty() {
                    root.insert(field_name.into(), tracing_fields.into());
                }
            }
        }

        root.insert(
            self.field_names.timestamp.into(),
            Value::String(Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true)),
        );

        root.insert(
            self.field_names.level.into(),
            Value::String(metadata.level().to_string()),
        );

        let json = if self.pretty {
            serde_json::to_string_pretty(&root).map_err(|_| fmt::Error)?
        } else {
            serde_json::to_string(&root).map_err(|_| fmt::Error)?
        };

        writeln!(writer, "{json}")
    }
}
