#[cfg(feature = "otel")]
use opentelemetry::{global, trace::TracerProvider as _};
use tracing_subscriber::{
    EnvFilter, Layer, fmt::format::JsonFields, layer::SubscriberExt, util::SubscriberInitExt,
};

use crate::JsonFormatter;

mod presets;

pub use presets::InitBuilderPresets;

pub struct InitBuilder {
    pub(crate) json_logs_formater: JsonFormatter,
    pub(crate) logs_env_filter: EnvFilter,
    #[cfg(feature = "otel")]
    pub(crate) otel_env_filter: EnvFilter,
    #[cfg(feature = "otel")]
    pub(crate) otel_service_name: Option<String>,
    #[cfg(feature = "otel")]
    pub(crate) otel_tracer_name: String,
    #[cfg(feature = "otel")]
    pub(crate) otel_attributes: std::collections::HashMap<String, opentelemetry::Value>,
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

impl InitBuilder {
    #[cfg(feature = "otel")]
    fn otel_layer<S>(
        service_name: Option<String>,
        tracer_name: String,
        env_filter: EnvFilter,
        attributes: std::collections::HashMap<String, opentelemetry::Value>,
    ) -> Result<Option<(opentelemetry_sdk::trace::SdkTracerProvider, impl Layer<S>)>, BoxError>
    where
        S: tracing::Subscriber + for<'span> tracing_subscriber::registry::LookupSpan<'span>,
    {
        let endpoint = match std::env::var("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT")
            .or_else(|_| std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT"))
        {
            Ok(val) => val,
            Err(_) => return Ok(None),
        };

        use opentelemetry::{Key, KeyValue};
        use opentelemetry_otlp::{WithExportConfig, WithTonicConfig};
        use tracing_subscriber::Layer;

        global::set_text_map_propagator(
            opentelemetry_sdk::propagation::TraceContextPropagator::new(),
        );

        let exporter = opentelemetry_otlp::SpanExporter::builder()
            .with_tonic()
            .with_protocol(opentelemetry_otlp::Protocol::Grpc)
            .with_endpoint(&endpoint);

        let exporter = if endpoint.starts_with("https://") {
            exporter.with_tls_config(tonic::transport::ClientTlsConfig::new().with_enabled_roots())
        } else {
            exporter
        };

        let exporter = exporter.build()?;

        let service_name = match service_name {
            Some(service_name) => service_name,
            None => return Err("Service name for otel must be provided".into()),
        };

        let provider = opentelemetry_sdk::trace::SdkTracerProvider::builder()
            .with_resource(
                opentelemetry_sdk::Resource::builder()
                    .with_service_name(service_name)
                    .with_attributes(
                        attributes
                            .into_iter()
                            .map(|(key, value)| KeyValue::new(Key::from(key), value)),
                    )
                    .build(),
            )
            .with_batch_exporter(exporter)
            .build();

        global::set_tracer_provider(provider.clone());

        let tracer = provider.tracer(tracer_name);

        let otel_layer = tracing_opentelemetry::layer()
            .with_tracer(tracer)
            .with_filter(env_filter);

        Ok(Some((provider, otel_layer)))
    }

    fn logging_layer<S>(json_logs_formater: JsonFormatter, env_filter: EnvFilter) -> impl Layer<S>
    where
        S: tracing::Subscriber + for<'span> tracing_subscriber::registry::LookupSpan<'span>,
    {
        tracing_subscriber::fmt::layer()
            .fmt_fields(JsonFields::new())
            .with_ansi(false)
            .event_format(json_logs_formater)
            .with_filter(env_filter)
    }

    #[cfg(feature = "otel")]
    pub fn init(self) -> Result<Option<opentelemetry_sdk::trace::SdkTracerProvider>, BoxError> {
        let otel_layer_info = Self::otel_layer(
            self.otel_service_name,
            self.otel_tracer_name,
            self.otel_env_filter,
            self.otel_attributes,
        )?;

        let (tracer_provider, otel_layer) = otel_layer_info.unzip();

        tracing_subscriber::registry()
            .with(Self::logging_layer(
                self.json_logs_formater,
                self.logs_env_filter,
            ))
            .with(otel_layer)
            .init();

        Ok(tracer_provider)
    }

    #[cfg(not(feature = "otel"))]
    pub fn init(self) -> Result<(), BoxError> {
        tracing_subscriber::registry()
            .with(Self::logging_layer(
                self.json_logs_formater,
                self.logs_env_filter,
            ))
            .init();

        Ok(())
    }

    pub fn new() -> Self {
        Self::default()
    }

    pub fn preset(preset: InitBuilderPresets) -> Self {
        preset.get()
    }

    pub fn with_json_logs_formater(mut self, json_logs_formater: JsonFormatter) -> Self {
        self.json_logs_formater = json_logs_formater;

        self
    }

    pub fn with_logs_env_filter(mut self, env_filter: EnvFilter) -> Self {
        self.logs_env_filter = env_filter;

        self
    }

    #[cfg(feature = "otel")]
    pub fn with_otel_env_filter(mut self, env_filter: EnvFilter) -> Self {
        self.otel_env_filter = env_filter;

        self
    }

    #[cfg(feature = "otel")]
    pub fn with_otel_service_name(mut self, service_name: String) -> Self {
        self.otel_service_name = Some(service_name);

        self
    }

    #[cfg(feature = "otel")]
    pub fn with_otel_tracer_name(mut self, tracer_name: String) -> Self {
        self.otel_tracer_name = tracer_name;

        self
    }

    #[cfg(feature = "otel")]
    pub fn with_otel_attributes(
        mut self,
        attributes: std::collections::HashMap<String, opentelemetry::Value>,
    ) -> Self {
        self.otel_attributes = attributes;

        self
    }

    #[cfg(feature = "otel")]
    pub fn with_otel_attribute(mut self, key: String, value: opentelemetry::Value) -> Self {
        self.otel_attributes.insert(key, value);

        self
    }
}

impl Default for InitBuilder {
    fn default() -> Self {
        InitBuilderPresets::Default.get()
    }
}
