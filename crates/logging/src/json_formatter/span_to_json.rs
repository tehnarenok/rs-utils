use serde_json::{Map, Value};
use tracing::Subscriber;
use tracing_subscriber::{
    fmt::{FormattedFields, format::JsonFields},
    registry::{LookupSpan, SpanRef},
};

pub fn span_to_json<S>(span: SpanRef<'_, S>) -> Map<String, Value>
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    let mut result = {
        let extensions = span.extensions();

        extensions
            .get::<FormattedFields<JsonFields>>()
            .and_then(|fields| serde_json::from_str::<Map<String, Value>>(&fields.fields).ok())
            .unwrap_or_default()
    };

    result.insert("name".into(), Value::String(span.name().to_owned()));

    result
}
