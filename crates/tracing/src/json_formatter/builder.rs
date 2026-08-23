use serde_json::{Map, Value};

use crate::json_formatter::JsonFormatterPreset;

/// Provides the default JSON field names used by the formatter.
///
/// These names match the conventional field names produced by
/// `tracing_subscriber`'s JSON formatter.
impl Default for super::FieldsNames {
    fn default() -> Self {
        Self {
            timestamp: "timestamp",
            level: "level",
            spans: "spans",
            span: "span",
            target: "target",
            filename: "filename",
            line_number: "line_number",
            thread_id: "thread_id",
            thread_name: "thread_name",
            message: "message",
            span_id: "span_id",
            trace_id: "trace_id",
        }
    }
}

/// Generates builder-style setters for fields containing JSON field names.
///
/// Each generated method consumes the current [`FieldsNames`] value, changes
/// one field name, and returns the updated value. This makes it possible to
/// configure several field names using method chaining.
///
/// For example:
///
/// ```ignore
/// let field_names = FieldsNames::new()
///     .message("msg")
///     .timestamp("@timestamp")
///     .level("severity");
/// ```
macro_rules! gen_setters {
    ($($field:ident),* $(,)?) => {
        $(
            #[doc = concat!(
                "Changes the JSON field name used for `",
                stringify!($field),
                "`."
            )]
            ///
            /// This method follows the builder pattern: it consumes `self`
            /// and returns the updated configuration.
            pub fn $field(mut self, value: &'static str) -> Self {
                self.$field = value;
                self
            }
        )*
    };
}

impl super::FieldsNames {
    /// Creates a field-name configuration using the default names.
    ///
    /// This is equivalent to calling [`Default::default`].
    pub fn new() -> Self {
        Self::default()
    }

    gen_setters!(
        timestamp,
        level,
        spans,
        span,
        target,
        filename,
        line_number,
        thread_id,
        thread_name,
        message,
        span_id,
        trace_id
    );
}

/// Creates the formatter using the default formatter preset.
impl Default for super::JsonFormatter {
    fn default() -> Self {
        super::JsonFormatterPreset::Default.get()
    }
}

impl super::JsonFormatter {
    /// Creates a JSON formatter using the default preset.
    ///
    /// This is equivalent to calling [`Default::default`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a JSON formatter from one of the predefined presets.
    ///
    /// A preset provides a complete initial formatter configuration that can
    /// still be customized using the other builder methods.
    pub fn preset(preset: JsonFormatterPreset) -> Self {
        preset.get()
    }

    /// Extracts a field from the active span hierarchy and adds it to every
    /// formatted event.
    ///
    /// This is useful for correlation fields such as `request_id`, `trace_id`,
    /// or `user_id`. The field remains part of its original span, while its
    /// value is also copied to the event output for easier indexing and
    /// searching.
    ///
    /// If multiple active spans contain a field with the same name, the exact
    /// selected value depends on the formatter's span traversal order.
    pub fn add_field_from_spans(mut self, field_name: String) -> Self {
        self.extract_fields_from_spans.insert(field_name);

        self
    }

    /// Replaces the complete JSON field-name configuration.
    ///
    /// Use this method to adapt the formatter output to the schema expected by
    /// a log collector or observability platform.
    ///
    /// For example:
    ///
    /// ```ignore
    /// let formatter = JsonFormatter::new().set_fields_names(
    ///     FieldsNames::new()
    ///         .message("msg")
    ///         .timestamp("@timestamp"),
    /// );
    /// ```
    pub fn set_fields_names(mut self, field_names: super::FieldsNames) -> Self {
        self.field_names = field_names;

        self
    }

    /// Replaces all constant fields added to every formatted event.
    ///
    /// The supplied map completely replaces the formatter's existing
    /// `extra_fields` map.
    pub fn set_extra_fields(mut self, extra_fields: Map<String, Value>) -> Self {
        self.extra_fields = extra_fields;

        self
    }

    pub fn with_extra_fields(mut self, mut extra_fields: Map<String, Value>) -> Self {
        self.extra_fields.append(&mut extra_fields);

        self
    }

    /// Adds or replaces one constant field included in every formatted event.
    ///
    /// Extra fields are useful for application-wide metadata such as the
    /// service name, version, deployment environment, or cluster.
    ///
    /// If an extra field with the same key already exists, its value is
    /// replaced.
    pub fn with_extra_field(mut self, key: String, value: Value) -> Self {
        self.extra_fields.insert(key, value);

        self
    }

    /// Disables optional Rust runtime and source-code metadata.
    ///
    /// This removes the target, source filename, source line number, thread ID,
    /// and thread name. The timestamp and event level remain at the root level.
    pub fn with_none_rust_metadata(mut self) -> Self {
        self.rust_metadata = super::RustMetadata::None;

        self
    }

    /// Writes optional Rust runtime and source-code metadata directly into the
    /// root JSON object.
    ///
    /// The timestamp and event level are always present at the root regardless of
    /// this setting.
    pub fn with_root_rust_metadata(mut self) -> Self {
        self.rust_metadata = super::RustMetadata::Root;

        self
    }

    /// Writes optional Rust runtime and source-code metadata inside a nested JSON
    /// object.
    ///
    /// This includes the target, source filename, source line number, thread ID,
    /// and thread name. The timestamp and event level remain at the root.
    pub fn with_nestaed_rust_metadata(mut self, field_name: &'static str) -> Self {
        self.rust_metadata = super::RustMetadata::Nested(field_name);

        self
    }

    /// Writes ordinary event fields directly into the root JSON object.
    ///
    /// Ordinary event fields include the message and any structured fields
    /// recorded by macros such as `info!`, `warn!`, or `error!`.
    pub fn with_root_rest_fields(mut self) -> Self {
        self.rest_fields = super::RestFields::Root;

        self
    }

    /// Writes ordinary event fields inside a nested JSON object.
    ///
    /// `field_name` specifies the name of that object. For example, passing
    /// `"fields"` places all ordinary event fields under `"fields"`.
    pub fn with_nested_rest_fields(mut self, field_name: &'static str) -> Self {
        self.rest_fields = super::RestFields::Nested(field_name);

        self
    }

    /// Disables serialization of current-span and span-hierarchy information.
    ///
    /// Fields explicitly extracted using [`Self::add_field_from_spans`] may
    /// still be included, depending on the formatter implementation.
    pub fn with_none_tracing(mut self) -> Self {
        self.tracing = super::Tracing::None;

        self
    }

    /// Writes enabled tracing span information into the root JSON object.
    ///
    /// `show_current_span` controls whether the innermost active span is
    /// included.
    ///
    /// `show_all_spans` controls whether the complete active span hierarchy is
    /// included.
    pub fn with_root_tracing(mut self, show_current_span: bool, show_all_spans: bool) -> Self {
        self.tracing = super::Tracing::Root {
            config: super::SpansConfig {
                show_current_span,
                show_all_spans,
            },
        };

        self
    }

    /// Writes enabled tracing span information inside a nested JSON object.
    ///
    /// `field_name` specifies the name of the containing JSON object.
    ///
    /// `show_current_span` controls whether the innermost active span is
    /// included.
    ///
    /// `show_all_spans` controls whether the complete active span hierarchy is
    /// included.
    pub fn with_nested_tracing(
        mut self,
        field_name: &'static str,
        show_current_span: bool,
        show_all_spans: bool,
    ) -> Self {
        self.tracing = super::Tracing::Nested {
            field_name,
            config: super::SpansConfig {
                show_current_span,
                show_all_spans,
            },
        };

        self
    }

    /// Enables or disables pretty-printed JSON output.
    ///
    /// Pretty-printed JSON is easier to read manually but produces multi-line
    /// log entries and uses more space. Compact JSON is generally preferable
    /// when logs are consumed by Fluent Bit, OpenTelemetry Collector, or
    /// another automated log-processing system.
    pub fn with_pretty(mut self, pretty: bool) -> Self {
        self.pretty = pretty;

        self
    }

    #[cfg(feature = "otel")]
    pub fn with_none_otel(mut self) -> Self {
        self.otel = super::Otel::None;

        self
    }

    #[cfg(feature = "otel")]
    pub fn with_root_otel(mut self) -> Self {
        self.otel = super::Otel::Root;

        self
    }

    #[cfg(feature = "otel")]
    pub fn with_nested_otel(mut self, field_name: &'static str) -> Self {
        self.otel = super::Otel::Nested(field_name);

        self
    }
}
