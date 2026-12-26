# leeuwen-plugin-sdk

`leeuwen-plugin-sdk` 是 **Leeuwen Images** 的独立开源科学图像插件协议与 Rust 参考 SDK（协议版本 `1.0.0`）。

- **独立边界**：零依赖宿主界面（`hetu`）、应用状态或智能体内核（`tiangong-core`）。所有图像能力插件（包含随软件预装、可卸载重装的 `image-codec`、`color-maps`、`measure-rgb`、`gaussian-blur`、`auto-threshold`、`exporter-csv`，以及二期 `leeuwen-imagej-bridge`）都统一实现本协议。
- **双平面传输**：
  - **控制面**：`stdin/stdout` 有大小上限的逐行 JSON（`MAX_FRAME_BYTES = 4 MiB`），日志走 `stderr`。
  - **数据面**：大图像通过宿主分配的受限临时任务目录以无损文件（raw/TIFF/PNG/JPEG/CSV/LUT）+ 元数据 + SHA-256 摘要交换，禁止在 JSON/base64 中传输裸像素。
- **多语言实现**：协议规范见 [spec/protocol-v1.md](spec/protocol-v1.md)，跨语言测试向量见 [spec/vectors/](spec/vectors/)。

## 目录结构

| 路径 | 说明 |
|---|---|
| `spec/protocol-v1.md` | 语言无关的 v1 协议规范（控制帧、错误码、数据面校验规则） |
| `spec/vectors/` | 共享 JSON 测试向量（清单、握手、执行/进度/结果、非法路径越界样例） |
| `crates/sdk` | Rust 协议模型、清单与参数校验、路径安全、SHA-256、stdio 服务端与子进程客户端 |
| `crates/fake-provider` | 可执行的假提供者 CLI（用于宿主联调、取消/进度/异常与路径越界安全测试） |

## 本地验证

```sh
cargo fmt --all --check
cargo test --workspace --offline
```

协议与 Rust 参考实现按 Cargo 清单标注 Apache-2.0。项目仍处于开发阶段；目前只应运行可信提供者，子进程隔离不是操作系统沙箱。
