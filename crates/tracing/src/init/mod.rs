#[cfg(any(feature = "otel_traces", feature = "otel_logs"))]
use opentelemetry::{global, trace::TracerProvider as _};
use tracing_subscriber::{
    EnvFilter, Layer, filter::LevelFilter, fmt::format::JsonFields, layer::SubscriberExt,
    util::SubscriberInitExt,
};

use crate::JsonFormatter;

mod presets;

pub use presets::InitBuilderPresets;

pub struct InitBuilder {
    pub(crate) json_logs_formater: JsonFormatter,
    pub(crate) logs_env_filter: EnvFilter,
    #[cfg(feature = "otel_logs")]
    pub(crate) otel_logs_env_filter: EnvFilter,
    #[cfg(feature = "otel_traces")]
    pub(crate) otel_traces_env_filter: EnvFilter,
    #[cfg(feature = "otel")]
    pub(crate) otel_service_name: Option<String>,
    #[cfg(feature = "otel_traces")]
    pub(crate) otel_tracer_name: String,
    #[cfg(feature = "otel")]
    pub(crate) otel_attributes: std::collections::HashMap<String, opentelemetry::Value>,
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

impl InitBuilder {
    #[cfg(feature = "otel_logs")]
    fn otel_logs_layer<S>(
        resource: opentelemetry_sdk::Resource,
        env_filter: EnvFilter,
    ) -> Result<Option<(opentelemetry_sdk::logs::SdkLoggerProvider, impl Layer<S>)>, BoxError>
    where
        S: tracing::Subscriber + for<'span> tracing_subscriber::registry::LookupSpan<'span>,
    {
        use opentelemetry_otlp::{WithExportConfig, WithTonicConfig};

        let logs_endpoint = match std::env::var("OTEL_EXPORTER_OTLP_LOGS_ENDPOINT")
            .or_else(|_| std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT"))
        {
            Ok(val) => val,
            Err(_) => return Ok(None),
        };

        let logs_exporter = opentelemetry_otlp::LogExporter::builder()
            .with_tonic()
            .with_protocol(opentelemetry_otlp::Protocol::Grpc)
            .with_endpoint(&logs_endpoint);

        let logs_exporter = if logs_endpoint.starts_with("https://") {
            logs_exporter
                .with_tls_config(tonic::transport::ClientTlsConfig::new().with_enabled_roots())
        } else {
            logs_exporter
        };

        let logs_exporter = logs_exporter.build()?;

        #[cfg(feature = "otel_logs_custom_processor")]
        let logs_processor = crate::tokio_log_processor::TokioBatchLogProcessor::new(
            logs_exporter,
            512,
            std::time::Duration::from_millis(1_000),
        );

        let logs_provider =
            opentelemetry_sdk::logs::SdkLoggerProvider::builder().with_resource(resource);

        #[cfg(feature = "otel_logs_custom_processor")]
        let logs_provider = logs_provider.with_log_processor(logs_processor);
        #[cfg(not(feature = "otel_logs_custom_processor"))]
        let logs_provider = logs_provider.with_batch_exporter(logs_exporter);

        let logs_provider = logs_provider.build();

        let layer =
            opentelemetry_appender_tracing::layer::OpenTelemetryTracingBridge::new(&logs_provider)
                .with_filter(env_filter);

        Ok(Some((logs_provider, layer)))
    }

    #[cfg(feature = "otel_traces")]
    fn otel_traces_layer<S>(
        resource: opentelemetry_sdk::Resource,
        tracer_name: String,
        env_filter: EnvFilter,
    ) -> Result<Option<(opentelemetry_sdk::trace::SdkTracerProvider, impl Layer<S>)>, BoxError>
    where
        S: tracing::Subscriber + for<'span> tracing_subscriber::registry::LookupSpan<'span>,
    {
        let traces_endpoint = match std::env::var("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT")
            .or_else(|_| std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT"))
        {
            Ok(val) => val,
            Err(_) => return Ok(None),
        };

        use opentelemetry_otlp::{WithExportConfig, WithTonicConfig};
        use tracing_subscriber::Layer;

        global::set_text_map_propagator(
            opentelemetry_sdk::propagation::TraceContextPropagator::new(),
        );

        let traces_exporter = opentelemetry_otlp::SpanExporter::builder()
            .with_tonic()
            .with_protocol(opentelemetry_otlp::Protocol::Grpc)
            .with_endpoint(&traces_endpoint);

        let traces_exporter = if traces_endpoint.starts_with("https://") {
            traces_exporter
                .with_tls_config(tonic::transport::ClientTlsConfig::new().with_enabled_roots())
        } else {
            traces_exporter
        };

        let traces_exporter = traces_exporter.build()?;

        let traces_provider = opentelemetry_sdk::trace::SdkTracerProvider::builder()
            .with_resource(resource)
            .with_batch_exporter(traces_exporter)
            .build();

        global::set_tracer_provider(traces_provider.clone());

        let tracer = traces_provider.tracer(tracer_name);

        let otel_layer = tracing_opentelemetry::layer()
            .with_tracer(tracer)
            .with_filter(env_filter);

        Ok(Some((traces_provider, otel_layer)))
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
    pub fn init(self) -> Result<impl FnOnce(), BoxError> {
        #[cfg(any(feature = "otel_traces", feature = "otel_logs"))]
        use opentelemetry::{Key, KeyValue};

        #[cfg(any(feature = "otel_traces", feature = "otel_logs"))]
        let service_name = match self
            .otel_service_name
            .or(std::env::var("OTEL_SERVICE_NAME").ok())
        {
            Some(service_name) => service_name,
            None => return Err("Service name for otel must be provided".into()),
        };

        #[cfg(any(feature = "otel_traces", feature = "otel_logs"))]
        let otel_resource = opentelemetry_sdk::Resource::builder()
            .with_service_name(service_name)
            .with_attributes(
                self.otel_attributes
                    .into_iter()
                    .map(|(key, value)| KeyValue::new(Key::from(key), value)),
            )
            .build();

        // Extract max_level_hint from each PLF (per-layer filter) BEFORE the filters are moved
        // into their respective layers. We'll use the combined value as a global pre-filter
        // (outermost layer) to give tracing-core a concrete max_level_hint.
        //
        // Without this, when only otel_logs is active the subscriber stack is:
        //   Layered<Identity, Layered<Filtered<OtelBridge, EnvFilter("info,")>, Registry>>
        // tracing-subscriber's pick_level_hint() has a branch:
        //   `inner_has_layer_filter && outer_hint.is_none()` → returns None
        // which fires here because Identity gives outer_hint=None. The resulting None tells
        // tracing-core to dispatch ALL events (including TRACE) to the subscriber. TRACE
        // callsites then land in pick_interest()'s `inner.is_never() && inner_has_layer_filter`
        // branch → Interest::sometimes(), causing enabled() to be called on every TRACE event
        // and setting PLF FilterState bits that can silently suppress subsequent INFO events.
        #[cfg(feature = "otel_traces")]
        let otel_traces_max_level = self.otel_traces_env_filter.max_level_hint();
        #[cfg(feature = "otel_logs")]
        let otel_logs_max_level = self.otel_logs_env_filter.max_level_hint();

        // Combined global max level = max of all active PLF filters.
        let mut global_max_level: Option<LevelFilter> = None;
        #[cfg(feature = "otel_logs")]
        {
            global_max_level = std::cmp::max(global_max_level, otel_logs_max_level);
        }
        #[cfg(feature = "otel_traces")]
        {
            global_max_level = std::cmp::max(global_max_level, otel_traces_max_level);
        }

        #[cfg(feature = "otel_traces")]
        let (tracer_provider, otel_tracer_layer) = Self::otel_traces_layer(
            otel_resource.clone(),
            self.otel_tracer_name,
            self.otel_traces_env_filter,
        )?
        .unzip();
        #[cfg(not(feature = "otel_traces"))]
        let otel_tracer_layer = tracing_subscriber::layer::Identity::new();

        #[cfg(feature = "otel_logs")]
        let (logs_provider, otel_logs_layer) =
            Self::otel_logs_layer(otel_resource, self.otel_logs_env_filter)?.unzip();
        #[cfg(not(feature = "otel_logs"))]
        let otel_logs_layer = tracing_subscriber::layer::Identity::new();

        tracing_subscriber::registry()
            .with(otel_logs_layer)
            .with(otel_tracer_layer)
            .with(Self::logging_layer(
                self.json_logs_formater,
                self.logs_env_filter,
            ))
            // Outermost non-PLF layer: fixes max_level_hint when Identity sits between the
            // outermost PLF and the registry (e.g. otel_logs only, no otel_traces).
            // Option<LevelFilter> as a Layer provides max_level_hint without being a PLF,
            // so tracing-core caches TRACE/DEBUG callsites as Interest::never() globally.
            // None is a no-op, so this is safe regardless of which features are active.
            .with(global_max_level)
            .init();

        Ok(|| {
            #[cfg(feature = "otel_traces")]
            if let Some(tracer_provider) = tracer_provider {
                let _ = tracer_provider.shutdown();
            }

            #[cfg(feature = "otel_logs")]
            if let Some(logs_provider) = logs_provider {
                let _ = logs_provider.shutdown();
            }
        })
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

    #[cfg(feature = "otel_logs")]
    pub fn with_otel_logs_env_filter(mut self, env_filter: EnvFilter) -> Self {
        self.otel_logs_env_filter = env_filter;

        self
    }

    #[cfg(feature = "otel_traces")]
    pub fn with_otel_traces_env_filter(mut self, env_filter: EnvFilter) -> Self {
        self.otel_traces_env_filter = env_filter;

        self
    }

    #[cfg(feature = "otel")]
    pub fn with_otel_service_name(mut self, service_name: String) -> Self {
        self.otel_service_name = Some(service_name);

        self
    }

    #[cfg(feature = "otel_traces")]
    pub fn with_otel_tracer_name(mut self, tracer_name: String) -> Self {
        self.otel_tracer_name = tracer_name;

        self
    }

    #[cfg(feature = "otel")]
    pub fn set_otel_attributes(
        mut self,
        attributes: std::collections::HashMap<String, opentelemetry::Value>,
    ) -> Self {
        self.otel_attributes = attributes;

        self
    }

    #[cfg(feature = "otel")]
    pub fn with_otel_attributes(
        mut self,
        attributes: std::collections::HashMap<String, opentelemetry::Value>,
    ) -> Self {
        self.otel_attributes.extend(attributes);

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
