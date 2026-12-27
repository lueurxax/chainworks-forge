//! Lossless materialization of complete historical fixtures; no live workflow compiler.

use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

mod operator_readback;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const SOURCE_DIRECTORY: &str = "control-plane/test-support/frozen-fixtures/sources";
const PINS: &str = "sha256.json";

struct Fixture {
    source: &'static str,
    output: &'static str,
    ascii_line: bool,
}

const FIXTURES: &[Fixture] = &[
    Fixture {
        source: "legacy-catalog-v2.yaml",
        output: "control-plane/crates/workflow/tests/fixtures/agent_context/security_prepush_catalog_v2.json",
        ascii_line: false,
    },
    Fixture {
        source: "mcp-2025-06-18.yaml",
        output: "control-plane/crates/domain/tests/fixtures/xcode_contract/mcp-2025-06-18.json",
        ascii_line: true,
    },
];

pub fn watched_paths(root: &Path) -> Vec<PathBuf> {
    std::iter::once(root.join(SOURCE_DIRECTORY).join(PINS))
        .chain(FIXTURES.iter().flat_map(|fixture| {
            [
                root.join(SOURCE_DIRECTORY).join(fixture.source),
                root.join(fixture.output),
            ]
        }))
        .chain(operator_readback::watched_paths(root))
        .collect()
}

fn pins(root: &Path) -> Result<BTreeMap<String, String>> {
    let pins: BTreeMap<String, String> =
        serde_json::from_slice(&fs::read(root.join(SOURCE_DIRECTORY).join(PINS))?)?;
    if pins.len() != FIXTURES.len()
        || FIXTURES
            .iter()
            .any(|fixture| !pins.contains_key(fixture.source))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "historical fixture pin inventory mismatch",
        )
        .into());
    }
    Ok(pins)
}

fn encode(value: &serde_yaml::Value, ascii_line: bool) -> Result<Vec<u8>> {
    let expanded;
    let value = match value
        .get("schema_version")
        .and_then(serde_yaml::Value::as_str)
    {
        Some("legacy_captures_frozen_templates_v1") => {
            let definitions = value
                .get("templates")
                .and_then(serde_yaml::Value::as_mapping)
                .ok_or("historical fixture templates required")?;
            let capture = value
                .get("capture")
                .ok_or("historical fixture capture required")?;
            expanded = operator_readback::expand(capture, definitions, &mut Vec::new())?;
            &expanded
        }
        Some(schema) if schema.starts_with("legacy_captures_frozen_templates_") => {
            return Err("unsupported historical fixture source schema".into());
        }
        _ => value,
    };
    // Serializing the YAML mapping directly retains the captured MCP key order.
    Ok(finish_json(
        serde_json::to_string_pretty(value)?,
        ascii_line,
        ascii_line,
    ))
}

fn finish_json(json: String, ascii: bool, newline: bool) -> Vec<u8> {
    let mut bytes = if ascii {
        let mut encoded = String::new();
        for character in json.chars() {
            if character.is_ascii() {
                encoded.push(character);
            } else {
                for unit in character.encode_utf16(&mut [0; 2]) {
                    encoded.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
        encoded.into_bytes()
    } else {
        json.into_bytes()
    };
    if newline {
        bytes.push(b'\n');
    }
    bytes
}

fn render(root: &Path, fixture: &Fixture, expected: &str) -> Result<Vec<u8>> {
    let source = fs::read_to_string(root.join(SOURCE_DIRECTORY).join(fixture.source))?;
    let value: serde_yaml::Value = serde_yaml::from_str(&source)?;
    let bytes = encode(&value, fixture.ascii_line)?;
    let actual = format!("{:x}", Sha256::digest(&bytes));
    if actual != expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "historical fixture checksum mismatch: {} ({actual})",
                fixture.source
            ),
        )
        .into());
    }
    Ok(bytes)
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> Result<()> {
    match fs::read(path) {
        Ok(existing) if existing == bytes => return Ok(()),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let parent = path.parent().expect("fixture parent directory");
    fs::create_dir_all(parent)?;
    static NEXT_TEMPORARY: AtomicU64 = AtomicU64::new(0);
    let (temporary, mut file) = loop {
        let serial = NEXT_TEMPORARY.fetch_add(1, Ordering::Relaxed);
        let temporary = parent.join(format!(".frozen-fixture-{}-{serial}", std::process::id()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(file) => break (temporary, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    };
    let result = (|| -> Result<()> {
        file.write_all(bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o644))?;
        }
        drop(file);
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

pub fn materialize(root: &Path) -> Result<()> {
    let pins = pins(root)?;
    // Validate every source before changing any output.
    let mut rendered = FIXTURES
        .iter()
        .map(|fixture| {
            render(root, fixture, &pins[fixture.source])
                .map(|bytes| (root.join(fixture.output), bytes))
        })
        .collect::<Result<Vec<_>>>()?;
    rendered.extend(operator_readback::rendered(root)?);
    for (path, bytes) in rendered {
        write_if_changed(&path, &bytes)?;
    }
    Ok(())
}

/// Explicit authoring path used by the ignored historical-capture regeneration test.
/// Normal builds only verify pins; they never rewrite canonical sources or pins.
pub fn record_legacy(root: &Path, bytes: &[u8]) -> Result<()> {
    let snapshot: serde_json::Value = serde_json::from_slice(bytes)?;
    if snapshot["schema_version"] != "security_prepush_catalog_v2_fixture_v1"
        || !snapshot["workflow_snapshot"].is_object()
        || !snapshot["catalog_snapshot"].is_object()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a historical catalog snapshot",
        )
        .into());
    }
    // Parse the original bytes again as YAML to retain the captured object order.
    let value: serde_yaml::Value = serde_yaml::from_slice(bytes)?;
    let fixture = &FIXTURES[0];
    if encode(&value, fixture.ascii_line)? != bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "capture must use the historical pretty JSON format",
        )
        .into());
    }
    let mut pins = pins(root)?;
    if render(root, fixture, &pins[fixture.source]).is_ok_and(|current| current == bytes) {
        return materialize(root);
    }
    let source = serde_yaml::to_string(&value)?;
    let roundtrip: serde_yaml::Value = serde_yaml::from_str(&source)?;
    if encode(&roundtrip, fixture.ascii_line)? != bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "canonical capture roundtrip mismatch",
        )
        .into());
    }
    // Stage and validate all content before authoring any canonical file.
    for other in FIXTURES.iter().skip(1) {
        render(root, other, &pins[other.source])?;
    }
    operator_readback::rendered(root)?;
    pins.insert(
        fixture.source.to_owned(),
        format!("{:x}", Sha256::digest(bytes)),
    );
    let mut manifest = serde_json::to_vec_pretty(&pins)?;
    manifest.push(b'\n');
    write_if_changed(
        &root.join(SOURCE_DIRECTORY).join(fixture.source),
        source.as_bytes(),
    )?;
    write_if_changed(&root.join(SOURCE_DIRECTORY).join(PINS), &manifest)?;
    materialize(root)
}

#[cfg(test)]
mod capture_template_tests {
    use super::*;

    #[test]
    fn captured_record_envelopes_preserve_both_historical_json_profiles() {
        let value: serde_yaml::Value = serde_yaml::from_str(
            "schema_version: legacy_captures_frozen_templates_v1\ntemplates:\n  base:\n    text: 雪😀\n    items: [1, 2]\ncapture:\n  $use: base\n",
        ).unwrap();
        assert_eq!(
            encode(&value, false).unwrap(),
            "{\n  \"text\": \"雪😀\",\n  \"items\": [\n    1,\n    2\n  ]\n}".as_bytes()
        );
        assert_eq!(
            encode(&value, true).unwrap(),
            concat!(
                r#"{
  "text": "\u96ea\ud83d\ude00",
  "items": [
    1,
    2
  ]
}"#,
                "\n"
            )
            .as_bytes()
        );
    }
}
