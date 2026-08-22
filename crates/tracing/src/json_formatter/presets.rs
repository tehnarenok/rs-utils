use serde_json::Map;
use std::collections::HashSet;

use crate::JsonFormatter;

/// A predefined [`JsonFormatter`] configuration.
///
/// Presets provide convenient starting configurations for common output
/// layouts. A formatter created from a preset can still be customized using
/// the builder methods on [`JsonFormatter`].
pub enum JsonFormatterPreset {
    /// The default JSON logging layout.
    ///
    /// This preset:
    ///
    /// - always writes the timestamp and level at the root level;
    /// - uses the default JSON field names;
    /// - does not add constant extra fields;
    /// - does not extract any fields from spans;
    /// - writes target, source-code, and thread metadata under `"rs_ctx"`;
    /// - writes tracing information under `"tracing"`;
    /// - includes the current span and complete span hierarchy;
    /// - writes ordinary event fields at the root level;
    /// - produces compact, single-line JSON.
    Default,
}

impl JsonFormatterPreset {
    /// Creates a [`JsonFormatter`] configured according to this preset.
    ///
    /// This method is crate-private because callers should normally use
    /// [`JsonFormatter::preset`] instead.
    pub(crate) fn get(&self) -> JsonFormatter {
        match self {
            Self::Default => JsonFormatter {
                field_names: super::FieldsNames::new(),
                extra_fields: Map::new(),
                extract_fields_from_spans: HashSet::new(),
                rust_metadata: super::RustMetadata::Nested("rs_ctx"),
                tracing: super::Tracing::Nested {
                    field_name: "tracing",
                    config: super::SpansConfig {
                        show_current_span: true,
                        show_all_spans: true,
                    },
                },
                rest_fields: super::RestFields::Root,
                pretty: false,
                #[cfg(feature = "otel")]
                otel: super::Otel::Root,
            },
        }
    }
}
