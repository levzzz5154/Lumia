use std::collections::BTreeMap;
use std::ffi::OsStr;

use lumia_plugin_api::{
    InitializeParams, InitializeResult, PluginCapability, PluginManifest, PluginPermission,
    PROTOCOL_VERSION,
};

use super::*;

#[test]
fn initialize_params_serialize_protocol_version() {
    let value = serde_json::to_value(InitializeParams::default()).unwrap();
    assert_eq!(value["protocol_version"], PROTOCOL_VERSION);
}

fn manifest() -> PluginManifest {
    PluginManifest {
        id: "lumia.photoshop".to_string(),
        name: "Photoshop".to_string(),
        version: "0.1.0".to_string(),
        entry: "lumia-plugin-photoshop".into(),
        capabilities: vec![PluginCapability::Probe, PluginCapability::DecodePreview],
        permissions: vec![
            PluginPermission::ReadInputPath,
            PluginPermission::WriteTemporaryOutput,
        ],
        supported_inputs: vec!["image/vnd.adobe.photoshop".to_string()],
        supported_extensions: vec!["psd".to_string(), "psb".to_string()],
        supported_outputs: vec!["image/png".to_string()],
        contributions: Default::default(),
        assets: Vec::new(),
    }
}

#[test]
fn initialize_validation_rejects_protocol_mismatch() {
    let expected = manifest();
    let result = InitializeResult {
        protocol_version: PROTOCOL_VERSION + 1,
        manifest: expected.clone(),
    };

    assert!(validate_initialize(&expected, &result).is_err());
}

#[test]
fn initialize_validation_rejects_undeclared_permissions() {
    let expected = manifest();

    let mut with_network = expected.clone();
    with_network.permissions.push(PluginPermission::Network);
    let err = validate_initialize(
        &expected,
        &InitializeResult {
            protocol_version: PROTOCOL_VERSION,
            manifest: with_network,
        },
    )
    .unwrap_err();
    assert!(matches!(
        err,
        PluginHostError::UndeclaredPermission(PluginPermission::Network)
    ));

    let mut with_secret = expected.clone();
    with_secret
        .permissions
        .push(PluginPermission::ReadConfigSecret("api_key".into()));
    let err = validate_initialize(
        &expected,
        &InitializeResult {
            protocol_version: PROTOCOL_VERSION,
            manifest: with_secret,
        },
    )
    .unwrap_err();
    assert!(matches!(
        err,
        PluginHostError::UndeclaredPermission(PluginPermission::ReadConfigSecret(_))
    ));
}

#[test]
fn preview_validation_requires_declared_permissions() {
    let mut manifest = manifest();
    manifest.permissions.clear();

    assert!(validate_decode_preview_manifest(&manifest).is_err());
}

#[test]
fn response_reader_enforces_line_limit() {
    let mut valid = std::io::Cursor::new(b"{\"ok\":true}\n".as_slice());
    assert_eq!(
        read_bounded_line(&mut valid, 32).unwrap().as_deref(),
        Some("{\"ok\":true}\n")
    );

    let mut oversized = std::io::Cursor::new(b"123456\n".as_slice());
    assert!(read_bounded_line(&mut oversized, 4).is_err());
}

#[test]
fn decoder_extensions_are_lowercase_unique_and_bounded() {
    let valid = manifest();
    validate_decode_preview_manifest(&valid).unwrap();

    let mut uppercase = valid.clone();
    uppercase.supported_extensions = vec!["DNG".into()];
    assert!(validate_decode_preview_manifest(&uppercase).is_err());

    let mut dotted = valid.clone();
    dotted.supported_extensions = vec![".dng".into()];
    assert!(validate_decode_preview_manifest(&dotted).is_err());

    let mut duplicate = valid;
    duplicate.supported_extensions = vec!["dng".into(), "dng".into()];
    assert!(validate_decode_preview_manifest(&duplicate).is_err());
}

#[test]
fn plugin_command_forwards_only_allowlisted_environment_variables() {
    let simulated_env = BTreeMap::from([
        ("PATH", "/usr/bin"),
        ("HOME", "/home/example"),
        ("TEMP", "/tmp"),
        ("LD_PRELOAD", "/tmp/evil.so"),
        ("LD_LIBRARY_PATH", "/tmp/evil-libs"),
        ("DYLD_INSERT_LIBRARIES", "/tmp/evil.dylib"),
        ("LUMIA_RAW_BRIDGE_PATH", "/tmp/evil-bridge.so"),
        ("LUMIA_PLUGIN_DEV_DIR", "/tmp/evil-plugins"),
        ("OPENAI_API_KEY", "sk-secret"),
    ]);

    let mut command = Command::new("example-plugin");
    configure_plugin_command_with_env(&mut command, |key| {
        simulated_env.get(key).map(OsString::from)
    });

    let forwarded: BTreeMap<&OsStr, Option<&OsStr>> = command.get_envs().collect();
    assert_eq!(
        forwarded.get(OsStr::new("PATH")),
        Some(&Some(OsStr::new("/usr/bin")))
    );
    assert_eq!(
        forwarded.get(OsStr::new("HOME")),
        Some(&Some(OsStr::new("/home/example")))
    );
    assert_eq!(
        forwarded.get(OsStr::new("TEMP")),
        Some(&Some(OsStr::new("/tmp")))
    );
    for forbidden in [
        "LD_PRELOAD",
        "LD_LIBRARY_PATH",
        "DYLD_INSERT_LIBRARIES",
        "LUMIA_RAW_BRIDGE_PATH",
        "LUMIA_PLUGIN_DEV_DIR",
        "OPENAI_API_KEY",
    ] {
        assert!(
            !forwarded.contains_key(OsStr::new(forbidden)),
            "{forbidden} must not be forwarded to plugin processes"
        );
    }
}

#[cfg(unix)]
#[test]
fn write_failure_terminates_child_instead_of_orphaning() {
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", "exec <&-; echo ready; sleep 30"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_plugin_command(&mut command);

    let mut child = command.spawn().unwrap();
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let responses = spawn_response_reader(stdout).unwrap();
    // Wait until the shell has closed its stdin fd before writing.
    assert_eq!(
        responses
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap()
            .trim(),
        "ready"
    );

    let mut process = PluginProcess {
        child,
        stdin,
        responses,
        next_id: 1,
    };
    let err = process.write_request_line("{\"jsonrpc\":\"2.0\"}\n");
    assert!(err.is_err());
    // Child must already be terminated and reaped by `write_request_line`.
    assert!(process.child.try_wait().unwrap().is_some());
}
