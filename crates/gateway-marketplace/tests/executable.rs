//! Version-2 executable manifest and GRSK2 container vectors.

use gateway_marketplace::{
    COMPONENT_FORMAT, COMPONENT_WORLD, DEFAULT_MEMORY_MIB, DEFAULT_OUTPUT_BYTES, DEFAULT_TIMEOUT_MS, EXECUTABLE_MANIFEST_VERSION, EXECUTABLE_RUNTIME,
    ExecutableError, ExecutableInputKind, ExecutableLimits, HostCeilings, MAX_COMPONENT_BYTES, build_executable_container,
    parse_executable_container, parse_executable_manifest, parse_executable_manifest_value, verify_component_bytes,
};
use serde_json::Value;

fn vectors() -> Value {
    serde_json::from_str(include_str!("fixtures/executable_vectors.json")).unwrap()
}

fn hex_decode(text: &str) -> Vec<u8> {
    assert!(text.len().is_multiple_of(2));
    (0..text.len() / 2).map(|index| u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).unwrap()).collect()
}

fn fixture_error(variant: &str) -> ExecutableError {
    match variant {
        "InvalidJson" => ExecutableError::InvalidJson,
        "InvalidShape" => ExecutableError::InvalidShape,
        "UnknownField" => ExecutableError::UnknownField,
        "UnsupportedVersion" => ExecutableError::UnsupportedVersion,
        "UnsupportedRuntime" => ExecutableError::UnsupportedRuntime,
        "InvalidSkillId" => ExecutableError::InvalidSkillId,
        "SkillMismatch" => ExecutableError::SkillMismatch,
        "UnknownPermission" => ExecutableError::UnknownPermission,
        "DuplicatePermission" => ExecutableError::DuplicatePermission,
        "PermissionNotDeclared" => ExecutableError::PermissionNotDeclared,
        "TooManyActions" => ExecutableError::TooManyActions,
        "InvalidAction" => ExecutableError::InvalidAction,
        "DuplicateActionId" => ExecutableError::DuplicateActionId,
        "UnknownEntry" => ExecutableError::UnknownEntry,
        "TooManyInputs" => ExecutableError::TooManyInputs,
        "InvalidInput" => ExecutableError::InvalidInput,
        "InvalidText" => ExecutableError::InvalidText,
        "LimitOutOfBounds" => ExecutableError::LimitOutOfBounds,
        "InvalidComponent" => ExecutableError::InvalidComponent,
        "InvalidComponentSize" => ExecutableError::InvalidComponentSize,
        "InvalidSha256" => ExecutableError::InvalidSha256,
        "ListingManifestInvalid" => ExecutableError::ListingManifestInvalid,
        "ContainerTooShort" => ExecutableError::ContainerTooShort,
        "ContainerMagic" => ExecutableError::ContainerMagic,
        "HeaderTooLarge" => ExecutableError::HeaderTooLarge,
        "HeaderLength" => ExecutableError::HeaderLength,
        "HeaderInvalid" => ExecutableError::HeaderInvalid,
        "HeaderMismatch" => ExecutableError::HeaderMismatch,
        "ComponentSizeMismatch" => ExecutableError::ComponentSizeMismatch,
        "ComponentHashMismatch" => ExecutableError::ComponentHashMismatch,
        "TrailingBytes" => ExecutableError::TrailingBytes,
        other => panic!("fixture names an unknown variant {other}"),
    }
}

#[test]
fn valid_manifest_and_container_match_the_fixture() {
    let vectors = vectors();
    let manifest_value = vectors["manifest"].clone();
    let manifest = parse_executable_manifest(manifest_value.to_string().as_bytes()).unwrap();
    assert_eq!(manifest, parse_executable_manifest_value(&manifest_value).unwrap());
    assert_eq!(manifest.manifest_version, EXECUTABLE_MANIFEST_VERSION);
    assert_eq!(manifest.runtime, EXECUTABLE_RUNTIME);
    assert_eq!(manifest.skill_id, "notes-summary");
    assert_eq!(manifest.entry, "summarize");
    assert_eq!(manifest.permissions, ["files.read", "notify"]);
    assert_eq!(manifest.limits, ExecutableLimits { timeout_ms: 10_000, memory_mib: 64, output_bytes: 65_536 });
    assert_eq!(manifest.actions.len(), 1);
    assert_eq!(manifest.actions[0].inputs.len(), 2);
    assert_eq!(manifest.actions[0].inputs[0].kind, ExecutableInputKind::Text { max_chars: 500 });
    assert_eq!(manifest.actions[0].inputs[1].kind, ExecutableInputKind::Choice { values: vec!["short".into(), "detailed".into()] });
    assert_eq!(manifest.component.format, COMPONENT_FORMAT);
    assert_eq!(manifest.component.world, COMPONENT_WORLD);
    assert_eq!(manifest.component.sha256, vectors["component_sha256"]);
    assert_eq!(manifest.component.size, vectors["component_size"].as_u64().unwrap());

    let canonical = manifest.canonical_json().unwrap();
    assert_eq!(String::from_utf8(canonical.clone()).unwrap(), vectors["header_json"].as_str().unwrap());
    manifest.validate_for_listing(&manifest_value, "notes-summary").unwrap();
    assert_eq!(manifest.validate_for_listing(&manifest_value, "other-skill"), Err(ExecutableError::SkillMismatch));

    let component = hex_decode(vectors["component_hex"].as_str().unwrap());
    assert_eq!(component, b"\x00asm\x01\x00\x00\x00skill-tool-fixture-component-v1");
    verify_component_bytes(&manifest, &component).unwrap();
    let container_bytes = build_executable_container(&manifest, &component).unwrap();
    assert_eq!(container_bytes, hex_decode(vectors["container_hex"].as_str().unwrap()));
    assert_eq!(build_executable_container(&manifest, &component).unwrap(), container_bytes, "packing is deterministic");
    assert_eq!(&container_bytes[..6], b"GRSK2\0");
    let header_len = u32::from_be_bytes(container_bytes[6..10].try_into().unwrap()) as usize;
    assert_eq!(&container_bytes[10..10 + header_len], canonical.as_slice());

    let parsed = parse_executable_container(&container_bytes, &manifest_value, "notes-summary").unwrap();
    assert_eq!(parsed.manifest, manifest);
    assert_eq!(parsed.component_bytes(), component.as_slice());
    let shown = format!("{parsed:?}");
    assert!(!shown.contains("skill-tool-fixture-component-v1"), "Debug must not print component bytes");
    assert_eq!(parsed.into_component_bytes().as_slice(), component.as_slice());
}

#[test]
fn defaults_ceilings_and_component_verification_are_enforced() {
    let vectors = vectors();
    let defaults = parse_executable_manifest_value(&vectors["valid_defaults_manifest"]).unwrap();
    assert_eq!(defaults.limits.timeout_ms, DEFAULT_TIMEOUT_MS);
    assert_eq!(defaults.limits.memory_mib, DEFAULT_MEMORY_MIB);
    assert_eq!(defaults.limits.output_bytes, DEFAULT_OUTPUT_BYTES);

    let mut partial = vectors["manifest"].clone();
    partial.as_object_mut().unwrap().insert("limits".into(), serde_json::json!({"timeout_ms": 500}));
    let parsed = parse_executable_manifest_value(&partial).unwrap();
    assert_eq!(parsed.limits, ExecutableLimits { timeout_ms: 500, memory_mib: DEFAULT_MEMORY_MIB, output_bytes: DEFAULT_OUTPUT_BYTES });

    let mut low = vectors["manifest"].clone();
    low["limits"]["timeout_ms"] = serde_json::json!(499);
    assert_eq!(parse_executable_manifest_value(&low).unwrap_err(), ExecutableError::LimitOutOfBounds);

    let ceilings = HostCeilings { timeout_ms: 2_000, memory_mib: 32, output_bytes: 1_024 };
    let limits = ExecutableLimits { timeout_ms: 10_000, memory_mib: 64, output_bytes: 65_536 };
    assert_eq!(limits.validate_against(&ceilings), Err(ExecutableError::LimitOutOfBounds));
    assert_eq!(limits.capped_by(&ceilings), ExecutableLimits { timeout_ms: 2_000, memory_mib: 32, output_bytes: 1_024 });

    let manifest = parse_executable_manifest_value(&vectors["manifest"]).unwrap();
    let component = hex_decode(vectors["component_hex"].as_str().unwrap());
    assert_eq!(verify_component_bytes(&manifest, &component[..component.len() - 1]), Err(ExecutableError::ComponentSizeMismatch));
    let mut wrong = component.clone();
    wrong[0] ^= 1;
    assert_eq!(verify_component_bytes(&manifest, &wrong), Err(ExecutableError::ComponentHashMismatch));
    let oversized = vec![0u8; MAX_COMPONENT_BYTES as usize + 1];
    assert_eq!(verify_component_bytes(&manifest, &oversized), Err(ExecutableError::ComponentSizeMismatch));
}

#[test]
fn rejects_every_invalid_manifest_in_the_fixture() {
    let vectors = vectors();
    // Negative control: the unmodified manifest is accepted, so each rejected case is caused by
    // its planted defect.
    assert!(parse_executable_manifest_value(&vectors["manifest"]).is_ok());
    let cases = vectors["invalid_manifests"].as_object().unwrap();
    assert!(cases.len() >= 25, "fixture must cover the negative manifest cases");
    for (name, case) in cases {
        let manifest = &case["manifest"];
        let expected = fixture_error(case["variant"].as_str().unwrap());
        let from_bytes = parse_executable_manifest(manifest.to_string().as_bytes()).unwrap_err();
        assert_eq!(from_bytes, expected, "{name}: parse bytes");
        assert_eq!(from_bytes.code(), case["error"].as_str().unwrap(), "{name}: stable code");
        assert_eq!(parse_executable_manifest_value(manifest).unwrap_err(), expected, "{name}: parse value");
    }
}

#[test]
fn rejects_every_invalid_container_in_the_fixture() {
    let vectors = vectors();
    let manifest_value = vectors["manifest"].clone();
    let valid = hex_decode(vectors["container_hex"].as_str().unwrap());
    // Negative control: the unmodified container parses.
    assert!(parse_executable_container(&valid, &manifest_value, "notes-summary").is_ok());
    let cases = vectors["invalid_containers"].as_object().unwrap();
    assert!(cases.len() >= 14, "fixture must cover the negative container cases");
    for (name, case) in cases {
        let bytes = hex_decode(case["container_hex"].as_str().unwrap());
        let skill_id = case.get("expected_skill_id").and_then(Value::as_str).unwrap_or("notes-summary");
        let error = match parse_executable_container(&bytes, &manifest_value, skill_id) {
            Ok(_) => panic!("{name}: container must be refused"),
            Err(error) => error,
        };
        assert_eq!(error, fixture_error(case["variant"].as_str().unwrap()), "{name}: variant");
        assert_eq!(error.code(), case["error"].as_str().unwrap(), "{name}: stable code");
    }
}

#[test]
fn container_and_manifest_negative_controls_hold() {
    let vectors = vectors();
    let manifest_value = vectors["manifest"].clone();
    let manifest = parse_executable_manifest_value(&manifest_value).unwrap();
    let container = hex_decode(vectors["container_hex"].as_str().unwrap());

    // Wrong expected skill id for an otherwise valid package.
    assert_eq!(parse_executable_container(&container, &manifest_value, "other-skill").unwrap_err(), ExecutableError::SkillMismatch);

    // A listing manifest declaring fewer permissions than the container header.
    let mut fewer = manifest_value.clone();
    fewer["permissions"] = serde_json::json!(["files.read"]);
    assert_eq!(parse_executable_container(&container, &fewer, "notes-summary").unwrap_err(), ExecutableError::PermissionNotDeclared);

    // Duplicate JSON keys are refused rather than silently keeping the last one.
    let duplicated =
        vectors["header_json"].as_str().unwrap().replacen("\"manifest_version\":2,", "\"manifest_version\":2,\"manifest_version\":2,", 1);
    let mut bad_header_container = Vec::new();
    bad_header_container.extend_from_slice(b"GRSK2\0");
    bad_header_container.extend_from_slice(&(duplicated.len() as u32).to_be_bytes());
    bad_header_container.extend_from_slice(duplicated.as_bytes());
    bad_header_container.extend_from_slice(b"\x00asm\x01\x00\x00\x00skill-tool-fixture-component-v1");
    assert_eq!(parse_executable_container(&bad_header_container, &manifest_value, "notes-summary").unwrap_err(), ExecutableError::HeaderInvalid);

    // Empty header length is malformed JSON, not an empty manifest.
    let mut empty_header = Vec::new();
    empty_header.extend_from_slice(b"GRSK2\0");
    empty_header.extend_from_slice(&0u32.to_be_bytes());
    assert_eq!(parse_executable_container(&empty_header, &manifest_value, "notes-summary").unwrap_err(), ExecutableError::HeaderInvalid);

    // A container built for a component that no longer matches its manifest.
    let mut other = manifest.clone();
    other.component.size += 1;
    assert_eq!(
        build_executable_container(&other, b"\x00asm\x01\x00\x00\x00skill-tool-fixture-component-v1").unwrap_err(),
        ExecutableError::ComponentSizeMismatch
    );
    assert!(!manifest.permissions.is_empty());
}
