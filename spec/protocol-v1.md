# Leeuwen Plugin SDK Protocol v1 (`1.0.0`)

本规范定义宿主（`leeuwen-images` 或其他兼容宿主）与科学图像插件之间的语言无关通信契约。任何语言（Rust、Python、Java/ImageJ Bridge 等）均可独立实现。

## 1. 传输约定

- 传输通道：子进程 `stdin`（宿主 → 插件）、`stdout`（插件 → 宿主），UTF-8 编码，每行一条完整 JSON（JSON-Lines，`\n` 分隔）。
- `stderr` 仅用于诊断日志，不得混入协议帧。
- 单帧上限：`4,194,304` 字节（4 MiB）；超出必须拒绝且不得无界分配内存。
- 生命周期：`stdin` 出现 EOF 表示宿主已退出或断开，插件必须取消在途任务并尽快退出。
- 数据面约束：严禁在 JSON 帧内以 base64/整数数组传递大图像裸像素；大图像必须通过 `task_dir` 内的相对路径制品（`ArtifactRef`）交换。

## 2. 插件清单（`manifest.json`）

每个插件包根目录包含 `manifest.json`（`schema_version = 1`）：

- `id`：稳定命名空间 ID，仅允许 `[a-z0-9._-]`，不可为空或以 `.`/`-` 开头。
- `name`、`version`（SemVer）、`protocol_major`（当前为 `1`）。
- `delivery`：`bundled` | `user` | `resource_pack`。注：`bundled` 仅表示随安装包分发，安装到用户目录后同样支持停用、卸载与重装。
- `source`、`license`、`permissions`、`limitations`。
- `capabilities`：`resource`、`measurement`、`image_filter`、`image_reader`、`image_writer`、`exporter`、`image_transform`。
- `entrypoint`：非资源包必填，相对于包根目录的可执行文件路径（禁止绝对路径与 `..`）。
- 包目录是安装和升级的完整单元。插件自带所需的非系统运行时、依赖库与许可文件，按包内相对位置定位，不依赖全局语言环境。宿主保留子目录与执行权限，不根据有无管理器裁剪文件。
- `has_manager`：可选布尔值，默认 `false`，可执行插件可设为 `true`，资源包不可设置。旧 v1 外部包按用户插件兼容读取。表示已启用插件的同一入口支持固定参数 `--manage`。仅响应用户点击，独立进程显示自己的管理窗口，不接收任务或文档，不使用 SDK 标准流；禁止从清单传入命令行。管理器正常退出后，宿主重新验证清单，仅接收 `commands`、`contributes` 的变化。Rust 结构体字面量需要补 `has_manager: false`。
- `supported_extensions`：可选，用于 `image_reader` / `image_writer` 匹配扩展名（小写无点，如 `["png", "jpg", "jpeg", "tif", "tiff"]`）。
- `commands`：`CommandSpec` 数组，包含 `id`、`title`、`group`、`description`、`capability`、`input_formats`、`output_kind`（`table` | `frame` | `artifact` | `resource`）、`supports_roi`、`supports_preview` 与 `params`。

## 3. 控制帧格式

### 宿主 → 插件（`Request`）

```json
{
  "protocol_version": "1.0.0",
  "request_id": "req-001",
  "op": "handshake",
  "payload": {}
}
```

支持的操作（`op`）：

1. `handshake`：协商 `protocol_version`、`package_id`、`version`、能力列表与并发上限。主版本不一致必须拒绝。
2. `list`：返回命令规格数组 `Vec<CommandSpec>`。
3. `describe`：`payload: { "command_id": "..." }`，返回单个 `CommandSpec`。
4. `run`：`payload: RunRequest`，包含 `task_id`、`command_id`、`task_dir`（宿主分配的受限临时目录）、`params`、`roi`（左闭右开 `[x0, y0, x1, y1]` 或 `null`）、`preview`、`artifacts`（输入制品引用数组）、`budget_bytes`、`timeout_ms`。
5. `cancel`：`payload: { "target_request_id": "..." }`，请求立即终止对应任务。

### 插件 → 宿主（`ServerFrame`，按 `type` 区分）

- `progress`：`{ "type": "progress", "request_id": "...", "fraction": 0.42, "message": "..." }`
- `response`：`{ "type": "response", "protocol_version": "1.0.0", "request_id": "...", "ok": true, "payload": { ... } }`
- `response`（失败）：`{ "type": "response", "protocol_version": "1.0.0", "request_id": "...", "ok": false, "error": { "code": "invalid_input", "message": "..." } }`
- `log`：`{ "type": "log", "level": "info", "message": "..." }`

## 4. 错误码（`ErrorCode`）

- `invalid_input`：参数、JSON 结构、ROI 或制品元数据不合法。
- `unsupported`：主版本不兼容、命令不存在或输入像素格式不受支持。
- `budget_exceeded`：超出 `budget_bytes` 或帧大小限制。
- `cancelled`：被 `cancel` 或 `stdin` EOF 取消。
- `stale`：结果已过期或代次不匹配。
- `security_violation`：绝对路径、`..` 越界、符号链接逃逸或摘要校验失败。
- `failed`：其他运行期错误。

## 5. 数据面制品（`ArtifactRef`）安全校验

```json
{
  "role": "input",
  "path": "input.raw",
  "kind": "raw_frame",
  "byte_len": 16,
  "sha256": "...",
  "frame": {
    "width": 2,
    "height": 1,
    "format": "rgba8",
    "color": true,
    "has_alpha": true,
    "microns_per_px": null
  }
}
```

宿主与插件双方均必须执行以下校验：
1. `path` 非空、无 NUL 字节、非绝对路径、无盘符前缀、不包含 `..` 组件。
2. 将 `task_dir` 与目标路径规范化（`canonicalize`）后，目标路径必须严格位于 `task_dir` 之内（防符号链接逃逸）。
3. `byte_len` 必须与文件真实字节数及 `frame` 尺寸/位深预期一致（溢出安全乘法）。
4. 若提供 `sha256`，必须与文件内容真实 SHA-256 摘要（小写十六进制）完全一致。
5. `roi`（若存在）必须满足 `x0 < x1 <= width` 且 `y0 < y1 <= height`。

## 6. Optional command contributions

`contributes[].option_labels` is an optional map from enum parameter key to a map of wire values and display labels, e.g. `{"mode":{"auto":"自动","manual":"手动"}}`. Only declared enum options may be labeled. Unlabeled values render verbatim. Labels are for display and discovery only: requests, history and recipes still use the exact wire value. Rust literals for `Contribution` should set `option_labels: Default::default()` if unused.

`contributes` is an optional package-level array, not executable UI. Old v1 JSON manifests remain valid. Rust struct literals must supply `contributes: vec![]`. Each `command` references exactly one entry in the same package's `commands` array; at most one contribution per command. `title` is a localized label, `keywords` are search terms, and lower `order` values sort first. A host ignores unsupported locations. The host owns rendering, default locations, execution permissions, input checks and shortcuts. An extension cannot register code, arbitrary markup or a global accelerator via this field.

```json
{"contributes":[{"command":"gaussian_blur","title":"高斯模糊","order":100,"keywords":["Gaussian","平滑"],"locations":["process.filters","canvas.context","canvas.roi.context","toolbar.tools","inspector.analysis"]}]}
```

A v1 host can expose compatible measurement and filter commands in `process.filters`, `process.segmentation`, `process.transform`, `process.enhance`, `analysis.measurement`, `analysis.statistics`, `toolbar.tools`, `inspector.analysis`, `canvas.context` or `canvas.roi.context`. The manifest cannot override the host's file dialogs, lifecycle controls or resource import logic. Search uses the package-qualified command ID. Missing hints fall back to the host's category defaults.
