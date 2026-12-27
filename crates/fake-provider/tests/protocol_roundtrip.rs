use leeuwen_plugin_sdk::PluginProcess;
use leeuwen_plugin_sdk::framing::{read_json_line, write_json_line};
use leeuwen_plugin_sdk::manifest::{
    Capability, Delivery, OutputKind, PackageManifest, ParamKind, ParamSpec, PixelFormat,
};
use leeuwen_plugin_sdk::protocol::{
    ArtifactKind, ArtifactRef, ErrorCode, FrameMeta, HandshakeResponse, Operation, Request,
    RunRequest, RunResult, ServerFrame,
};
use leeuwen_plugin_sdk::validate::{
    resolve_scoped_path, sha256_hex, validate_artifact, validate_manifest, validate_params,
    validate_roi,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn fake_provider_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_leeuwen-plugin-fake-provider"))
}

#[test]
fn vectors_parse_and_validate() {
    let vec_dir = repo_root().join("spec/vectors");
    let manifest_raw = std::fs::read_to_string(vec_dir.join("manifest.json")).unwrap();
    let manifest: PackageManifest = serde_json::from_str(&manifest_raw).unwrap();
    validate_manifest(&manifest).unwrap();

    let hs_raw: Value =
        serde_json::from_str(&std::fs::read_to_string(vec_dir.join("handshake.json")).unwrap())
            .unwrap();
    let hs_req: Request = serde_json::from_value(hs_raw["request"].clone()).unwrap();
    assert_eq!(hs_req.op, Operation::Handshake);
    let hs_frame: ServerFrame = serde_json::from_value(hs_raw["response"].clone()).unwrap();
    let ServerFrame::Response(resp) = hs_frame else {
        panic!("expected response frame");
    };
    let hs: HandshakeResponse = serde_json::from_value(resp.payload.unwrap()).unwrap();
    assert_eq!(hs.package_id, "leeuwen.gaussian-blur");

    let run_raw: Value =
        serde_json::from_str(&std::fs::read_to_string(vec_dir.join("run-gaussian.json")).unwrap())
            .unwrap();
    let run_req: Request = serde_json::from_value(run_raw["request"].clone()).unwrap();
    assert_eq!(run_req.op, Operation::Run);
    let run_payload: RunRequest = serde_json::from_value(run_req.payload).unwrap();
    assert_eq!(run_payload.roi, Some([10, 10, 120, 90]));
    let prog: ServerFrame = serde_json::from_value(run_raw["progress"].clone()).unwrap();
    assert!(
        matches!(prog, ServerFrame::Progress { fraction, .. } if (fraction - 0.5).abs() < 1e-6)
    );
    let ServerFrame::Response(run_resp) =
        serde_json::from_value::<ServerFrame>(run_raw["response"].clone()).unwrap()
    else {
        panic!("expected run response frame");
    };
    let run_res: RunResult = serde_json::from_value(run_resp.payload.unwrap()).unwrap();
    assert_eq!(run_res.artifacts.len(), 1);

    let esc_raw: Value = serde_json::from_str(
        &std::fs::read_to_string(vec_dir.join("error-path-escape.json")).unwrap(),
    )
    .unwrap();
    let esc_art: ArtifactRef = serde_json::from_value(esc_raw["artifact"].clone()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let err = validate_artifact(dir.path(), &esc_art, 1024).unwrap_err();
    assert_eq!(err.code, ErrorCode::SecurityViolation);
}

#[test]
fn framing_sha256_manifest_and_symlink_guards() {
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    let mut wire = Vec::new();
    write_json_line(&mut wire, &json!({"ok": true}), 64).unwrap();
    let mut cursor = Cursor::new(wire);
    let decoded: Value = read_json_line(&mut cursor, 64).unwrap().unwrap();
    assert_eq!(decoded["ok"], true);
    assert!(
        read_json_line::<_, Value>(&mut Cursor::new(b"{\"a\":\"xxxxxxxx\"}\n"), 8)
            .is_err_and(|e| e.code == ErrorCode::BudgetExceeded)
    );

    // Manifest negative checks.
    let bad_major = PackageManifest {
        contributes: vec![],
        schema_version: 1,
        id: "leeuwen.bad".into(),
        name: "Bad".into(),
        version: "1.0.0".into(),
        protocol_major: 2,
        delivery: Delivery::Bundled,
        source: String::new(),
        license: String::new(),
        capabilities: vec![Capability::ImageFilter],
        permissions: String::new(),
        limitations: String::new(),
        entrypoint: Some("bin/bad".into()),
        has_manager: false,
        supported_extensions: vec![],
        resources: vec![],
        commands: vec![],
    };
    assert_eq!(
        validate_manifest(&bad_major).unwrap_err().code,
        ErrorCode::Unsupported
    );

    let mut managed = PackageManifest {
        protocol_major: 1,
        has_manager: true,
        ..bad_major.clone()
    };
    validate_manifest(&managed).unwrap();
    managed.delivery = Delivery::User;
    validate_manifest(&managed).unwrap();
    managed.delivery = Delivery::ResourcePack;
    assert!(validate_manifest(&managed).is_err());
    managed.delivery = Delivery::Bundled;
    let mut old = serde_json::to_value(&managed).unwrap();
    old["delivery"] = serde_json::json!("external_provider");
    old["capabilities"] = serde_json::json!(["runtime_provider", "image_filter"]);
    let old: PackageManifest = serde_json::from_value(old).unwrap();
    assert_eq!(old.delivery, Delivery::User);
    assert_eq!(old.capabilities, [Capability::ImageFilter]);
    let mut unknown = serde_json::to_value(&old).unwrap();
    unknown["capabilities"] = serde_json::json!(["unknown_capability"]);
    assert!(serde_json::from_value::<PackageManifest>(unknown).is_err());
    validate_manifest(&old).unwrap();
    let mut legacy = serde_json::to_value(&managed).unwrap();
    legacy.as_object_mut().unwrap().remove("has_manager");
    assert!(
        !serde_json::from_value::<PackageManifest>(legacy)
            .unwrap()
            .has_manager
    );
    let bad_entry = PackageManifest {
        protocol_major: 1,
        entrypoint: Some("../bin/bad".into()),
        ..bad_major.clone()
    };
    assert_eq!(
        validate_manifest(&bad_entry).unwrap_err().code,
        ErrorCode::SecurityViolation
    );

    let specs = vec![ParamSpec {
        key: "sigma".into(),
        label: "Sigma".into(),
        kind: ParamKind::Number {
            min: 0.1,
            max: 20.0,
            default: 1.0,
            step: Some(0.1),
            unit: "px".into(),
        },
        description: String::new(),
    }];
    let filled = validate_params(&specs, &BTreeMap::new()).unwrap();
    assert_eq!(filled["sigma"], json!(1.0));
    let mut too_big = BTreeMap::new();
    too_big.insert("sigma".into(), json!(99.0));
    assert_eq!(
        validate_params(&specs, &too_big).unwrap_err().code,
        ErrorCode::InvalidInput
    );
    assert!(validate_roi([0, 0, 10, 10], 10, 10).is_ok());
    assert!(validate_roi([5, 0, 5, 10], 10, 10).is_err());

    // Reject Windows drive prefix and backslash separators everywhere.
    let task_dir = tempfile::tempdir().unwrap();
    assert_eq!(
        resolve_scoped_path(task_dir.path(), "C:/secret.tif")
            .unwrap_err()
            .code,
        ErrorCode::SecurityViolation
    );
    assert_eq!(
        resolve_scoped_path(task_dir.path(), "a\\b.raw")
            .unwrap_err()
            .code,
        ErrorCode::SecurityViolation
    );

    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.raw");
        std::fs::write(&secret, b"1234").unwrap();
        let link = task_dir.path().join("escape.raw");
        std::os::unix::fs::symlink(&secret, &link).unwrap();
        assert_eq!(
            resolve_scoped_path(task_dir.path(), "escape.raw")
                .unwrap_err()
                .code,
            ErrorCode::SecurityViolation
        );
        // Symlinked parent directory for a non-existent output path must also be blocked.
        let link_dir = task_dir.path().join("sub");
        std::os::unix::fs::symlink(outside.path(), &link_dir).unwrap();
        assert_eq!(
            resolve_scoped_path(task_dir.path(), "sub/new-output.raw")
                .unwrap_err()
                .code,
            ErrorCode::SecurityViolation
        );
    }

    // OutputKind / FrameMeta smoke check.
    let _ = OutputKind::Frame;
}

#[test]
fn subprocess_roundtrip_progress_cancel_and_escape_block() {
    let bin = fake_provider_bin();
    assert!(
        bin.exists(),
        "build workspace first so fake provider exists at {}",
        bin.display()
    );
    let mut proc = PluginProcess::spawn(&bin, &[]).unwrap();
    let hs = proc.handshake().unwrap();
    assert_eq!(hs.package_id, "leeuwen.fake-provider");
    assert_eq!(hs.max_concurrency, 2);

    let cmds = proc.list().unwrap();
    assert_eq!(cmds.len(), 3);
    let desc = proc.describe("echo_stats").unwrap();
    assert_eq!(desc.capability, Capability::Measurement);

    // 1. Valid raw_frame run with progress callbacks and SHA-256 verified output artifact.
    let task_dir = tempfile::tempdir().unwrap();
    let raw = vec![10u8, 20, 30, 40];
    let in_path = task_dir.path().join("in.raw");
    std::fs::write(&in_path, &raw).unwrap();
    let mut params = BTreeMap::new();
    params.insert("label".into(), json!("ok"));
    let req = RunRequest {
        task_id: "task-1".into(),
        command_id: "echo_stats".into(),
        task_dir: task_dir.path().to_string_lossy().into_owned(),
        params,
        roi: Some([0, 0, 4, 1]),
        preview: false,
        artifacts: vec![ArtifactRef {
            role: "input".into(),
            path: "in.raw".into(),
            kind: ArtifactKind::RawFrame,
            byte_len: raw.len() as u64,
            sha256: Some(sha256_hex(&raw)),
            frame: Some(FrameMeta {
                width: 4,
                height: 1,
                format: PixelFormat::Gray8,
                color: false,
                has_alpha: false,
                microns_per_px: None,
                source_note: None,
            }),
        }],
        budget_bytes: 1024 * 1024,
        timeout_ms: 5000,
    };
    let mut progress_seen = Vec::new();
    let out = proc
        .run_with_id("run-echo", &req, |f, _| progress_seen.push(f))
        .unwrap();
    assert!(!progress_seen.is_empty());
    assert_eq!(out.result.artifacts.len(), 1);
    let table = out.result.table.unwrap();
    assert_eq!(table.rows[0][0], json!(4));
    assert_eq!(table.rows[0][1], json!(25.0));
    assert_eq!(table.rows[0][2], json!("ok"));

    // 2. Host rejects malicious `../` output artifact returned by the plugin.
    let bad_req = RunRequest {
        task_id: "task-bad".into(),
        command_id: "bad_escape".into(),
        task_dir: task_dir.path().to_string_lossy().into_owned(),
        params: BTreeMap::new(),
        roi: None,
        preview: false,
        artifacts: vec![],
        budget_bytes: 1024,
        timeout_ms: 5000,
    };
    let esc_err = proc
        .run_with_id("run-bad", &bad_req, |_, _| {})
        .unwrap_err();
    assert_eq!(esc_err.code, ErrorCode::SecurityViolation);

    // 3. Concurrent cancellation terminates slow_job promptly.
    let cancel_handle = proc.cancel_handle();
    let cancel_thread = thread::spawn(move || {
        thread::sleep(Duration::from_millis(60));
        cancel_handle.cancel("run-slow").unwrap();
    });
    let mut slow_params = BTreeMap::new();
    slow_params.insert("steps".into(), json!(100.0));
    let slow_req = RunRequest {
        task_id: "task-slow".into(),
        command_id: "slow_job".into(),
        task_dir: task_dir.path().to_string_lossy().into_owned(),
        params: slow_params,
        roi: None,
        preview: true,
        artifacts: vec![],
        budget_bytes: 1024,
        timeout_ms: 5000,
    };
    let slow_err = proc
        .run_with_id("run-slow", &slow_req, |_, _| {})
        .unwrap_err();
    cancel_thread.join().unwrap();
    assert_eq!(slow_err.code, ErrorCode::Cancelled);

    proc.shutdown();
}

#[test]
fn deadline_stops_slow_provider() {
    let mut p = PluginProcess::spawn(&fake_provider_bin(), &[]).unwrap();
    p.handshake().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let req = RunRequest {
        task_id: "timeout".into(),
        command_id: "slow_job".into(),
        task_dir: dir.path().to_string_lossy().into_owned(),
        params: BTreeMap::from([("steps".into(), json!(200))]),
        roi: None,
        preview: false,
        artifacts: vec![],
        budget_bytes: 1024,
        timeout_ms: 80,
    };
    let start = std::time::Instant::now();
    let err = p.run_with_id("slow", &req, |_, _| {}).unwrap_err();
    assert!(err.message.contains("超时"), "{err}");
    p.shutdown();
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[cfg(unix)]
#[test]
fn stalled_handshake_releases_inherited_pipe_and_spares_other_group() {
    use std::process::Command;
    let mut other = PluginProcess::spawn(&fake_provider_bin(), &[]).unwrap();
    other.handshake().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("descendant");
    let mut p = PluginProcess::spawn(
        "/bin/sh".as_ref(),
        &[
            "-c",
            "(sleep 8 & echo $! > \"$1\"; wait) & wait",
            "test",
            path.to_str().unwrap(),
        ],
    )
    .unwrap();
    let start = std::time::Instant::now();
    let err = p
        .handshake_with_timeout(Duration::from_millis(500))
        .unwrap_err();
    assert!(err.message.contains("超时"), "{err}");
    p.shutdown();
    let pid = std::fs::read_to_string(path).unwrap();
    let alive = || {
        Command::new("kill")
            .args(["-0", pid.trim()])
            .output()
            .unwrap()
            .status
            .success()
    };
    for _ in 0..50 {
        if !alive() {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(!alive());
    assert!(start.elapsed() < Duration::from_secs(4));
    assert!(!other.list().unwrap().is_empty());
}

#[test]
fn optional_contributions_are_scoped_to_known_commands() {
    let mut m: PackageManifest =
        serde_json::from_str(include_str!("../../../spec/vectors/manifest.json")).unwrap();
    assert!(m.contributes.is_empty());
    let hint=serde_json::from_value(serde_json::json!({"command":"gaussian_blur","locations":["process.filters","future.slot"],"title":"高斯模糊"})).unwrap();
    m.contributes.push(hint);
    validate_manifest(&m).unwrap();
    m.contributes.push(m.contributes[0].clone());
    assert!(validate_manifest(&m).is_err());
    m.contributes.pop();
    m.contributes[0].command = "missing".into();
    assert!(validate_manifest(&m).is_err());
    m.contributes[0].command = "gaussian_blur".into();
    m.contributes[0].locations.push("../bad".into());
    assert!(validate_manifest(&m).is_err());
}

#[test]
fn localized_options_are_display_only() {
    let mut m: PackageManifest =
        serde_json::from_str(include_str!("../../../spec/vectors/manifest.json")).unwrap();
    m.commands[0].params[0].kind = ParamKind::Enum {
        options: vec!["a".into(), "b".into()],
        default: 0,
    };
    m.contributes.push(
        serde_json::from_value(
            json!({"command":"gaussian_blur","option_labels":{"sigma_px":{"a":"自动"}}}),
        )
        .unwrap(),
    );
    validate_manifest(&m).unwrap();
    assert_eq!(m.commands[0].params[0].kind.default_value(), json!("a"));
    for bad in [
        json!({"other":{"a":"自动"}}),
        json!({"sigma_px":{"c":"自动"}}),
        json!({"sigma_px":{"b":"\n"}}),
    ] {
        m.contributes[0].option_labels = serde_json::from_value(bad).unwrap();
        assert!(validate_manifest(&m).is_err());
    }
}
