//! Whether to export traces, from the standard OpenTelemetry variables.

use anyhow::ensure;

/// The specification's default is to export to localhost. Off by default suits
/// this project better: a missing collector shouldn't log errors on a laptop.
/// So naming an endpoint is what turns tracing on.
pub fn enabled(lookup: impl Fn(&str) -> Option<String>) -> anyhow::Result<bool> {
    let lookup = |key: &str| lookup(key).filter(|value| !value.trim().is_empty());
    let either = |signal: &str, general: &str| lookup(signal).or_else(|| lookup(general));

    let disabled = lookup("OTEL_SDK_DISABLED").is_some_and(|v| v.eq_ignore_ascii_case("true"))
        || lookup("OTEL_TRACES_EXPORTER").is_some_and(|v| v == "none");
    let endpoint = either(
        "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
        "OTEL_EXPORTER_OTLP_ENDPOINT",
    );
    if disabled || endpoint.is_none() {
        return Ok(false);
    }
    // Only one protocol is compiled in. Saying so at startup beats spans that
    // silently never arrive.
    let protocol = either(
        "OTEL_EXPORTER_OTLP_TRACES_PROTOCOL",
        "OTEL_EXPORTER_OTLP_PROTOCOL",
    );
    if let Some(protocol) = protocol {
        ensure!(
            protocol == "http/protobuf",
            "OTEL_EXPORTER_OTLP_PROTOCOL must be `http/protobuf` (port 4318), got `{protocol}`"
        );
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(vars: &[(&str, &str)]) -> anyhow::Result<bool> {
        enabled(|key| {
            vars.iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| (*value).to_owned())
        })
    }

    const ENDPOINT: (&str, &str) = ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://localhost:4318");

    #[test]
    fn off_until_an_endpoint_is_named() {
        assert!(!check(&[]).unwrap());
        assert!(!check(&[("OTEL_EXPORTER_OTLP_ENDPOINT", "")]).unwrap());
        assert!(check(&[ENDPOINT]).unwrap());
    }

    #[test]
    fn the_standard_switches_turn_it_off() {
        assert!(!check(&[ENDPOINT, ("OTEL_SDK_DISABLED", "true")]).unwrap());
        assert!(!check(&[ENDPOINT, ("OTEL_TRACES_EXPORTER", "none")]).unwrap());
    }

    #[test]
    fn an_unsupported_protocol_is_refused_at_startup() {
        assert!(check(&[ENDPOINT, ("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc")]).is_err());
        assert!(check(&[ENDPOINT, ("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf")]).unwrap());
    }
}
