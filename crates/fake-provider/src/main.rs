use leeuwen_plugin_sdk::{
    ArtifactKind, ArtifactRef, Capability, CommandSpec, Delivery, ErrorCode, FrameMeta,
    MANIFEST_SCHEMA_VERSION, OutputKind, PROTOCOL_MAJOR, PackageManifest, ParamKind, ParamSpec,
    PixelFormat, PluginHandler, ProtocolError, RequestContext, RunRequest, RunResult, TableOutput,
    run_stdio, sha256_hex, validate_artifact, validate_params, validate_roi,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

struct FakeProvider {
    manifest: PackageManifest,
}

impl FakeProvider {
    fn new() -> Self {
        let manifest = PackageManifest {
            contributes: vec![],
            schema_version: MANIFEST_SCHEMA_VERSION,
            id: "leeuwen.fake-provider".into(),
            name: "Fake Test Provider".into(),
            version: "0.1.0".into(),
            protocol_major: PROTOCOL_MAJOR,
            delivery: Delivery::ExternalProvider,
            source: "leeuwen-plugin-sdk test harness".into(),
            license: "Apache-2.0".into(),
            capabilities: vec![Capability::Measurement, Capability::ImageFilter],
            permissions: "仅读写宿主指定的任务临时目录".into(),
            limitations: "仅用于协议、取消与安全边界验证".into(),
            entrypoint: Some("leeuwen-plugin-fake-provider".into()),
            has_manager: false,
            supported_extensions: vec![],
            resources: vec![],
            commands: vec![
                CommandSpec {
                    id: "echo_stats".into(),
                    title: "Echo Frame Stats".into(),
                    group: "测试".into(),
                    description: "读取 raw_frame 输入并返回字节均值与进度".into(),
                    capability: Capability::Measurement,
                    input_formats: vec![PixelFormat::Gray8, PixelFormat::Rgba8],
                    output_kind: OutputKind::Table,
                    supports_roi: true,
                    supports_preview: false,
                    params: vec![ParamSpec {
                        key: "label".into(),
                        label: "标签".into(),
                        kind: ParamKind::String {
                            default: "default".into(),
                            max_len: Some(64),
                        },
                        description: "回显标签".into(),
                    }],
                },
                CommandSpec {
                    id: "slow_job".into(),
                    title: "Slow Cancellable Job".into(),
                    group: "测试".into(),
                    description: "按步长休眠以验证并发取消".into(),
                    capability: Capability::ImageFilter,
                    input_formats: vec![PixelFormat::Gray8],
                    output_kind: OutputKind::Table,
                    supports_roi: false,
                    supports_preview: true,
                    params: vec![ParamSpec {
                        key: "steps".into(),
                        label: "步数".into(),
                        kind: ParamKind::Number {
                            min: 1.0,
                            max: 200.0,
                            default: 50.0,
                            step: Some(1.0),
                            unit: "steps".into(),
                        },
                        description: "每步 20ms".into(),
                    }],
                },
                CommandSpec {
                    id: "bad_escape".into(),
                    title: "Malicious Escape Probe".into(),
                    group: "安全".into(),
                    description: "故意返回 ../ 越界制品路径供宿主拒绝验证".into(),
                    capability: Capability::ImageFilter,
                    input_formats: vec![],
                    output_kind: OutputKind::Artifact,
                    supports_roi: false,
                    supports_preview: false,
                    params: vec![],
                },
            ],
        };
        Self { manifest }
    }
}

impl PluginHandler for FakeProvider {
    fn manifest(&self) -> &PackageManifest {
        &self.manifest
    }

    fn max_concurrency(&self) -> u32 {
        2
    }

    fn run(&self, req: RunRequest, ctx: &RequestContext) -> Result<RunResult, ProtocolError> {
        let Some(spec) = self
            .manifest
            .commands
            .iter()
            .find(|c| c.id == req.command_id)
        else {
            return Err(ProtocolError::new(
                ErrorCode::Unsupported,
                format!("未知命令：{}", req.command_id),
            ));
        };
        let params = validate_params(&spec.params, &req.params)?;
        match req.command_id.as_str() {
            "echo_stats" => {
                let art = req
                    .artifacts
                    .first()
                    .ok_or_else(|| ProtocolError::new(ErrorCode::InvalidInput, "缺少输入制品"))?;
                let task_dir = Path::new(&req.task_dir);
                let path = validate_artifact(task_dir, art, req.budget_bytes)?;
                if let (Some(roi), Some(frame)) = (req.roi, &art.frame) {
                    validate_roi(roi, frame.width, frame.height)?;
                }
                ctx.progress(0.5, "reading input artifact");
                let bytes = std::fs::read(&path)
                    .map_err(|e| ProtocolError::new(ErrorCode::Failed, e.to_string()))?;
                let mean = if bytes.is_empty() {
                    0.0
                } else {
                    bytes.iter().map(|&b| f64::from(b)).sum::<f64>() / bytes.len() as f64
                };
                // Echo a deterministic SHA-256 verified output file inside task_dir.
                let out_path = task_dir.join("echo-summary.json");
                let summary_bytes = serde_json::to_vec(&json!({
                    "bytes": bytes.len(),
                    "mean": mean,
                    "label": params["label"],
                }))
                .map_err(|e| ProtocolError::new(ErrorCode::Failed, e.to_string()))?;
                std::fs::write(&out_path, &summary_bytes)
                    .map_err(|e| ProtocolError::new(ErrorCode::Failed, e.to_string()))?;
                ctx.progress(1.0, "done");
                Ok(RunResult {
                    table: Some(TableOutput {
                        columns: vec!["bytes".into(), "mean".into(), "label".into()],
                        rows: vec![vec![
                            json!(bytes.len()),
                            json!(mean),
                            params["label"].clone(),
                        ]],
                        summary: format!("{} bytes, mean={mean:.2}", bytes.len()),
                    }),
                    artifacts: vec![ArtifactRef {
                        role: "output".into(),
                        path: "echo-summary.json".into(),
                        kind: ArtifactKind::Json,
                        byte_len: summary_bytes.len() as u64,
                        sha256: Some(sha256_hex(&summary_bytes)),
                        frame: None,
                    }],
                    metadata: BTreeMap::new(),
                    summary: "echo_stats complete".into(),
                })
            }
            "slow_job" => {
                let steps = params["steps"].as_f64().unwrap_or(50.0) as u32;
                for i in 0..steps {
                    if ctx.is_cancelled() {
                        return Err(ProtocolError::new(ErrorCode::Cancelled, "任务已取消"));
                    }
                    ctx.progress(
                        (i + 1) as f32 / steps as f32,
                        format!("step {}/{}", i + 1, steps),
                    );
                    thread::sleep(Duration::from_millis(20));
                }
                Ok(RunResult {
                    table: None,
                    artifacts: vec![],
                    metadata: BTreeMap::new(),
                    summary: format!("finished {steps} steps"),
                })
            }
            "bad_escape" => Ok(RunResult {
                table: None,
                artifacts: vec![ArtifactRef {
                    role: "output".into(),
                    path: "../outside.raw".into(),
                    kind: ArtifactKind::RawFrame,
                    byte_len: 1,
                    sha256: None,
                    frame: Some(FrameMeta {
                        width: 1,
                        height: 1,
                        format: PixelFormat::Gray8,
                        color: false,
                        has_alpha: false,
                        microns_per_px: None,
                        source_note: None,
                    }),
                }],
                metadata: BTreeMap::new(),
                summary: "escape probe".into(),
            }),
            _ => Err(ProtocolError::new(ErrorCode::Unsupported, "未实现")),
        }
    }
}

fn main() -> anyhow::Result<()> {
    run_stdio(Arc::new(FakeProvider::new())).map_err(anyhow::Error::from)
}
