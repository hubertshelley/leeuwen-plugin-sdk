use crate::framing::{read_json_line, write_json_line};
use crate::manifest::CommandSpec;
use crate::protocol::{
    CancelPayload, DescribePayload, ErrorCode, HandshakeResponse, Operation, ProtocolError,
    Request, Response, RunRequest, RunResult, ServerFrame,
};
use crate::tree::Tree;
use crate::validate::{protocol_major_of, validate_artifact};
use crate::{MAX_FRAME_BYTES, PROTOCOL_MAJOR};
use std::io::BufReader;
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// Result of a completed `run` call.
#[derive(Clone, Debug)]
pub struct RunOutcome {
    pub request_id: String,
    pub result: RunResult,
}

/// Thread-safe handle allowing another thread to send `cancel` while `run()` reads `stdout`.
#[derive(Clone)]
pub struct CancelHandle {
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    seq: Arc<AtomicU64>,
}

impl CancelHandle {
    pub fn cancel(&self, target_request_id: &str) -> Result<(), ProtocolError> {
        let id = format!("cancel-{}", self.seq.fetch_add(1, Ordering::Relaxed));
        let payload = serde_json::to_value(CancelPayload {
            target_request_id: target_request_id.to_owned(),
        })
        .map_err(|e| ProtocolError::new(ErrorCode::Failed, e.to_string()))?;
        let req = Request::new(id, Operation::Cancel, payload);
        let mut guard = self
            .stdin
            .lock()
            .map_err(|_| ProtocolError::new(ErrorCode::Failed, "stdin 锁不可用"))?;
        let stdin = guard
            .as_mut()
            .ok_or_else(|| ProtocolError::new(ErrorCode::Cancelled, "插件进程已关闭"))?;
        write_json_line(stdin, &req, MAX_FRAME_BYTES)
    }
}

/// Managed subprocess speaking `leeuwen-plugin-sdk` v1 over stdio JSON-lines.
pub struct PluginProcess {
    child: Child,
    tree: Tree,
    io: ProtocolIo,
}
struct ProtocolIo {
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    stdout: BufReader<ChildStdout>,
    seq: Arc<AtomicU64>,
}

impl PluginProcess {
    pub fn spawn(executable: &Path, args: &[&str]) -> Result<Self, ProtocolError> {
        let mut cmd = Command::new(executable);
        crate::tree::prepare(&mut cmd);
        let mut child = cmd
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                ProtocolError::new(
                    ErrorCode::Failed,
                    format!("启动插件进程失败 ({}): {e}", executable.display()),
                )
            })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| ProtocolError::new(ErrorCode::Failed, "无法接管插件 stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| ProtocolError::new(ErrorCode::Failed, "无法接管插件 stdout"))?;
        let tree = Tree::attach(&child).map_err(|e| {
            let _ = child.kill();
            let _ = child.wait();
            ProtocolError::new(ErrorCode::Failed, format!("无法隔离插件进程：{e}"))
        })?;
        Ok(Self {
            child,
            tree,
            io: ProtocolIo {
                stdin: Arc::new(Mutex::new(Some(stdin))),
                stdout: BufReader::new(stdout),
                seq: Arc::new(AtomicU64::new(1)),
            },
        })
    }

    pub fn cancel_handle(&self) -> CancelHandle {
        CancelHandle {
            stdin: Arc::clone(&self.io.stdin),
            seq: Arc::clone(&self.io.seq),
        }
    }

    pub fn next_request_id(&self) -> String {
        format!("req-{}", self.io.seq.fetch_add(1, Ordering::Relaxed))
    }

    // A separate watchdog can interrupt both a blocked pipe write and a
    // blocked read. A scoped thread cannot outlive this child or race reaping.
    fn timed<T>(
        &mut self,
        timeout: Duration,
        op: impl FnOnce(&mut ProtocolIo) -> Result<T, ProtocolError>,
    ) -> Result<T, ProtocolError> {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let tree = &self.tree;
        thread::scope(|scope| {
            let watchdog = scope.spawn(move || {
                if matches!(
                    rx.recv_timeout(timeout),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ) {
                    tree.terminate();
                    true
                } else {
                    false
                }
            });
            let result = op(&mut self.io);
            drop(tx);
            if watchdog.join().unwrap_or(true) {
                Err(ProtocolError::new(
                    ErrorCode::Failed,
                    "插件请求超时，已终止进程组",
                ))
            } else {
                result
            }
        })
    }
    pub fn handshake(&mut self) -> Result<HandshakeResponse, ProtocolError> {
        self.handshake_with_timeout(Duration::from_secs(10))
    }
    pub fn handshake_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<HandshakeResponse, ProtocolError> {
        let id = self.next_request_id();
        self.timed(timeout, |io| io.handshake_inner(id))
    }
    pub fn list(&mut self) -> Result<Vec<CommandSpec>, ProtocolError> {
        let id = self.next_request_id();
        let resp = self.timed(Duration::from_secs(10), |io| {
            io.send(&Request::new(&id, Operation::List, serde_json::json!({})))?;
            io.read_response(&id, |_, _| {})
        })?;
        if !resp.ok {
            return Err(resp
                .error
                .unwrap_or_else(|| ProtocolError::new(ErrorCode::Failed, "获取命令列表失败")));
        }
        serde_json::from_value(resp.payload.unwrap_or_default())
            .map_err(|e| ProtocolError::new(ErrorCode::InvalidInput, e.to_string()))
    }

    pub fn describe(&mut self, command_id: &str) -> Result<CommandSpec, ProtocolError> {
        let id = self.next_request_id();
        let payload = serde_json::to_value(DescribePayload {
            command_id: command_id.to_owned(),
        })
        .map_err(|e| ProtocolError::new(ErrorCode::Failed, e.to_string()))?;
        let resp = self.timed(Duration::from_secs(10), |io| {
            io.send(&Request::new(&id, Operation::Describe, payload))?;
            io.read_response(&id, |_, _| {})
        })?;
        if !resp.ok {
            return Err(resp
                .error
                .unwrap_or_else(|| ProtocolError::new(ErrorCode::Failed, "获取命令详情失败")));
        }
        serde_json::from_value(resp.payload.unwrap_or_default())
            .map_err(|e| ProtocolError::new(ErrorCode::InvalidInput, e.to_string()))
    }

    /// Runs a command with a caller-supplied `request_id` (allowing external cancellation)
    /// and validates all returned artifacts against `task_dir` and `budget_bytes`.
    pub fn run_with_id(
        &mut self,
        request_id: &str,
        run_req: &RunRequest,
        on_progress: impl FnMut(f32, &str),
    ) -> Result<RunOutcome, ProtocolError> {
        let payload = serde_json::to_value(run_req)
            .map_err(|e| ProtocolError::new(ErrorCode::Failed, e.to_string()))?;
        let resp = self.timed(Duration::from_millis(run_req.timeout_ms.max(1)), |io| {
            io.send(&Request::new(request_id, Operation::Run, payload))?;
            io.read_response(request_id, on_progress)
        })?;
        if !resp.ok {
            return Err(resp
                .error
                .unwrap_or_else(|| ProtocolError::new(ErrorCode::Failed, "命令执行失败")));
        }
        let result: RunResult = serde_json::from_value(resp.payload.unwrap_or_default())
            .map_err(|e| ProtocolError::new(ErrorCode::InvalidInput, e.to_string()))?;
        let task_dir = Path::new(&run_req.task_dir);
        for art in &result.artifacts {
            validate_artifact(task_dir, art, run_req.budget_bytes)?;
        }
        Ok(RunOutcome {
            request_id: request_id.to_owned(),
            result,
        })
    }

    pub fn shutdown(self) {
        drop(self);
    }
}
impl Drop for PluginProcess {
    fn drop(&mut self) {
        self.tree.terminate();
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Ok(mut guard) = self.io.stdin.lock() {
            guard.take();
        }
    }
}
impl ProtocolIo {
    fn send(&self, req: &Request) -> Result<(), ProtocolError> {
        let mut guard = self
            .stdin
            .lock()
            .map_err(|_| ProtocolError::new(ErrorCode::Failed, "stdin 锁不可用"))?;
        let stdin = guard
            .as_mut()
            .ok_or_else(|| ProtocolError::new(ErrorCode::Failed, "插件 stdin 已关闭"))?;
        write_json_line(stdin, req, MAX_FRAME_BYTES)
    }

    fn read_response(
        &mut self,
        expected_id: &str,
        mut on_progress: impl FnMut(f32, &str),
    ) -> Result<Response, ProtocolError> {
        loop {
            let Some(frame): Option<ServerFrame> =
                read_json_line(&mut self.stdout, MAX_FRAME_BYTES)?
            else {
                return Err(ProtocolError::new(
                    ErrorCode::Failed,
                    "插件进程意外退出（stdout EOF）",
                ));
            };
            match frame {
                ServerFrame::Progress {
                    request_id,
                    fraction,
                    message,
                } => {
                    if request_id == expected_id {
                        on_progress(fraction, &message);
                    }
                }
                ServerFrame::Log { .. } => {}
                ServerFrame::Response(resp) => {
                    if resp.request_id == expected_id {
                        if protocol_major_of(&resp.protocol_version) != Some(PROTOCOL_MAJOR) {
                            return Err(ProtocolError::new(
                                ErrorCode::Unsupported,
                                format!("插件响应协议主版本不兼容：{}", resp.protocol_version),
                            ));
                        }
                        return Ok(resp);
                    }
                    // Ignore ack frames for asynchronous cancel commands while waiting on `expected_id`.
                }
            }
        }
    }

    fn handshake_inner(&mut self, id: String) -> Result<HandshakeResponse, ProtocolError> {
        self.send(&Request::new(
            &id,
            Operation::Handshake,
            serde_json::json!({}),
        ))?;
        let resp = self.read_response(&id, |_, _| {})?;
        if !resp.ok {
            return Err(resp
                .error
                .unwrap_or_else(|| ProtocolError::new(ErrorCode::Failed, "握手失败")));
        }
        let hs: HandshakeResponse = serde_json::from_value(resp.payload.unwrap_or_default())
            .map_err(|e| ProtocolError::new(ErrorCode::InvalidInput, e.to_string()))?;
        if protocol_major_of(&hs.protocol_version) != Some(PROTOCOL_MAJOR) {
            return Err(ProtocolError::new(
                ErrorCode::Unsupported,
                format!("握手主版本不兼容：{}", hs.protocol_version),
            ));
        }
        Ok(hs)
    }
}
