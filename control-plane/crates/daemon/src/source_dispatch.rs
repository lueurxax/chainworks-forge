//! Trusted startup installation for the execution-scoped source broker.
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pins {
    schema: String,
    providers: Vec<Pin>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    provider: String,
    peer_sha256: String,
}

pub(crate) fn manager(raw: Option<&str>) -> Result<acp::AcpRuntimeManager> {
    let mut manager = acp::AcpRuntimeManager::new();
    if let Some(raw) = raw {
        ensure!(raw.len() <= 2048, "source_provider_pins_too_large");
        let pins: Pins = serde_json::from_str(raw).context("invalid source provider pins")?;
        ensure!(
            pins.schema == "execution_source_provider_pins_v1"
                && (1..=3).contains(&pins.providers.len()),
            "invalid source provider pins"
        );
        let mut installed = BTreeSet::new();
        for pin in pins.providers {
            ensure!(
                matches!(pin.provider.as_str(), "codex" | "claude" | "antigravity")
                    && installed.insert(pin.provider.clone())
                    && pin.peer_sha256.len() == 64
                    && pin
                        .peer_sha256
                        .bytes()
                        .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')),
                "invalid source provider pin"
            );
            manager.install_broker_only_source_provider(&pin.provider, &pin.peer_sha256)?;
        }
    }
    Ok(manager)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_selected_source_configuration_holds_startup() {
        for pins in [
            "{}",
            r#"{"schema":"execution_source_provider_pins_v1","providers":[],"unexpected":true}"#,
            r#"{"schema":"execution_source_provider_pins_v1","providers":[{"provider":"unknown","peer_sha256":"abcd"}]}"#,
        ] {
            assert!(
                manager(Some(pins)).is_err(),
                "selected configuration must fail before dispatch"
            );
        }
        let ordinary = manager(None).unwrap();
        assert!(ordinary.source_provider_installation("codex").is_none());
    }
}
