use tracing_subscriber::EnvFilter;

pub enum InitBuilderPresets {
    Default,
}

#[cfg(feature = "otel_traces")]
const DEFAULT_TRACES_DIRECTIVES: &str = "\
    info,\
    backend=trace,\
    tonic_tracing_opentelemetry=trace,\
    tracing_opentelemetry_instrumentation_sdk=trace,\
    otel::tracing=trace,\
    sqlx_tracing=info,\
    h2=off,\
    hyper=off,\
    hyper_util=off,\
    tower=off\
";

#[cfg(feature = "otel_logs")]
const DEFAULT_OTEL_LOGS_DIRECTIVES: &str = "\
    info,\
    opentelemetry=off,\
    opentelemetry_sdk=off,\
    opentelemetry_otlp=off,\
    tonic=off,\
    h2=off,\
    hyper=off,\
    reqwest=off\
";

#[cfg(not(feature = "otel_logs"))]
const STDOUT_DEFAULTS: &str = "\
    info,\
";

#[cfg(feature = "otel_logs")]
const STDOUT_DEFAULTS: &str = "\
    error,\
";

impl InitBuilderPresets {
    fn env_or(var: &str, fallback: &str, defaults: &str) -> EnvFilter {
        let user = std::env::var(var)
            .ok()
            .or_else(|| std::env::var(fallback).ok())
            .unwrap_or_default();
        let s = if user.is_empty() {
            defaults.to_owned()
        } else {
            format!("{defaults},{user}")
        };
        EnvFilter::builder().parse_lossy(s)
    }

    pub(crate) fn get(self) -> super::InitBuilder {
        match self {
            Self::Default => super::InitBuilder {
                #[cfg(feature = "otel")]
                otel_attributes: std::collections::HashMap::new(),
                #[cfg(feature = "otel_logs")]
                otel_logs_env_filter: Self::env_or(
                    "OTEL_LOGS_FILTER",
                    "RUST_LOG",
                    DEFAULT_OTEL_LOGS_DIRECTIVES,
                ),
                #[cfg(feature = "otel_traces")]
                otel_traces_env_filter: Self::env_or(
                    "OTEL_TRACES_FILTER",
                    "RUST_LOG",
                    DEFAULT_TRACES_DIRECTIVES,
                ),
                #[cfg(feature = "otel")]
                otel_service_name: None,
                #[cfg(feature = "otel_traces")]
                otel_tracer_name: "default".into(),
                json_logs_formater: crate::JsonFormatter::preset(
                    crate::JsonFormatterPreset::Default,
                ),
                logs_env_filter: Self::env_or("STDOUT_LOGS_FILTER", "RUST_LOG", STDOUT_DEFAULTS),
            },
        }
    }
}
