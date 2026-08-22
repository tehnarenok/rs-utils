use tracing_subscriber::EnvFilter;

pub enum InitBuilderPresets {
    Default,
}

impl InitBuilderPresets {
    #[cfg(feature = "otel")]
    fn get_otel_env_filter() -> EnvFilter {
        EnvFilter::new(
            "\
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
            ",
        )
    }

    pub(crate) fn get(self) -> super::InitBuilder {
        match self {
            Self::Default => super::InitBuilder {
                #[cfg(feature = "otel")]
                otel_attributes: std::collections::HashMap::new(),
                #[cfg(feature = "otel")]
                otel_env_filter: Self::get_otel_env_filter(),
                #[cfg(feature = "otel")]
                otel_service_name: None,
                #[cfg(feature = "otel")]
                otel_tracer_name: "default".into(),
                json_logs_formater: crate::JsonFormatter::preset(
                    crate::JsonFormatterPreset::Default,
                ),
                logs_env_filter: EnvFilter::default(),
            },
        }
    }
}
