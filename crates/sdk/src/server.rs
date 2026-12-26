use crate::framing::{read_json_line, write_json_line};
use crate::manifest::{CommandSpec, PackageManifest};
use crate::protocol::{
    CancelPayload, DescribePayload, ErrorCode, HandshakeResponse, Operation, ProtocolError,
    Request, Response, RunRequest, RunResult, ServerFrame,
};
use crate::validate::{protocol_major_of, validate_manifest};
use crate::{MAX_FRAME_BYTES, PROTOCOL_MAJOR, PROTOCOL_VERSION};
use std::collections::HashMap;
use std::io::{self, BufReader, Stdout};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

/// Context passed to a plugin command invocation.
pub struct RequestContext {
    request_id: String,
    cancelled: Arc<AtomicBool>,
    writer: Arc<Mutex<Stdout>>,
}

impl RequestContext {
    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub fn progress(&self, fraction: f32, message: impl Into<String>) {
        let clamped = if fraction.is_finite() {
            fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let frame = ServerFrame::Progress {
            request_id: self.request_id.clone(),
            fraction: clamped,
            message: message.into(),
        };
        if let Ok(mut out) = self.writer.lock() {
            let _ = write_json_line(&mut *out, &frame, MAX_FRAME_BYTES);
        }
    }
}

/// Trait implemented by any Rust plugin speaking `leeuwen-plugin-sdk` v1.
pub trait PluginHandler: Send + Sync + 'static {
    fn manifest(&self) -> &PackageManifest;

    fn max_concurrency(&self) -> u32 {
        1
    }

    fn commands(&self) -> Vec<CommandSpec> {
        self.manifest().commands.clone()
    }

    fn run(&self, req: RunRequest, ctx: &RequestContext) -> Result<RunResult, ProtocolError>;
}

fn send_response(writer: &Arc<Mutex<Stdout>>, resp: Response) {
    if let Ok(mut out) = writer.lock() {
        let _ = write_json_line(&mut *out, &ServerFrame::Response(resp), MAX_FRAME_BYTES);
    }
}

/// Runs the blocking JSON-lines stdio server loop until `stdin` reaches EOF.
pub fn run_stdio<H: PluginHandler>(handler: Arc<H>) -> Result<(), ProtocolError> {
    validate_manifest(handler.manifest())?;
    let writer = Arc::new(Mutex::new(io::stdout()));
    let active: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>> = Arc::new(Mutex::new(HashMap::new()));
    let max_conc = handler.max_concurrency().max(1) as usize;
    let mut stdin = BufReader::new(io::stdin());
    let mut workers = Vec::new();

    loop {
        let req: Request = match read_json_line(&mut stdin, MAX_FRAME_BYTES) {
            Ok(Some(r)) => r,
            Ok(None) => break,
            Err(e) => {
                eprintln!("leeuwen-plugin-sdk server frame error: {e}");
                break;
            }
        };
        if protocol_major_of(&req.protocol_version) != Some(PROTOCOL_MAJOR) {
            send_response(
                &writer,
                Response::err(
                    req.request_id,
                    ProtocolError::new(
                        ErrorCode::Unsupported,
                        format!(
                            "协议主版本不兼容：期望 {PROTOCOL_MAJOR}，实际 {}",
                            req.protocol_version
                        ),
                    ),
                ),
            );
            continue;
        }
        match req.op {
            Operation::Handshake => {
                let m = handler.manifest();
                let resp = HandshakeResponse {
                    protocol_version: PROTOCOL_VERSION.to_owned(),
                    package_id: m.id.clone(),
                    version: m.version.clone(),
                    capabilities: m.capabilities.clone(),
                    max_concurrency: handler.max_concurrency().max(1),
                };
                match serde_json::to_value(resp) {
                    Ok(v) => send_response(&writer, Response::ok(req.request_id, v)),
                    Err(e) => send_response(
                        &writer,
                        Response::err(
                            req.request_id,
                            ProtocolError::new(ErrorCode::Failed, e.to_string()),
                        ),
                    ),
                }
            }
            Operation::List => match serde_json::to_value(handler.commands()) {
                Ok(v) => send_response(&writer, Response::ok(req.request_id, v)),
                Err(e) => send_response(
                    &writer,
                    Response::err(
                        req.request_id,
                        ProtocolError::new(ErrorCode::Failed, e.to_string()),
                    ),
                ),
            },
            Operation::Describe => {
                let parsed: Result<DescribePayload, _> = serde_json::from_value(req.payload);
                match parsed {
                    Ok(p) => {
                        if let Some(cmd) = handler
                            .commands()
                            .into_iter()
                            .find(|c| c.id == p.command_id)
                        {
                            let v = serde_json::to_value(cmd).unwrap_or_default();
                            send_response(&writer, Response::ok(req.request_id, v));
                        } else {
                            send_response(
                                &writer,
                                Response::err(
                                    req.request_id,
                                    ProtocolError::new(
                                        ErrorCode::Unsupported,
                                        format!("未知命令：{}", p.command_id),
                                    ),
                                ),
                            );
                        }
                    }
                    Err(e) => send_response(
                        &writer,
                        Response::err(
                            req.request_id,
                            ProtocolError::new(ErrorCode::InvalidInput, e.to_string()),
                        ),
                    ),
                }
            }
            Operation::Cancel => {
                let parsed: Result<CancelPayload, _> = serde_json::from_value(req.payload);
                match parsed {
                    Ok(p) => {
                        let found = active
                            .lock()
                            .ok()
                            .and_then(|map| map.get(&p.target_request_id).cloned());
                        let cancelled = if let Some(flag) = found {
                            flag.store(true, Ordering::Relaxed);
                            true
                        } else {
                            false
                        };
                        send_response(
                            &writer,
                            Response::ok(
                                req.request_id,
                                serde_json::json!({ "cancelled": cancelled }),
                            ),
                        );
                    }
                    Err(e) => send_response(
                        &writer,
                        Response::err(
                            req.request_id,
                            ProtocolError::new(ErrorCode::InvalidInput, e.to_string()),
                        ),
                    ),
                }
            }
            Operation::Run => {
                let parsed: Result<RunRequest, _> = serde_json::from_value(req.payload);
                let run_req = match parsed {
                    Ok(r) => r,
                    Err(e) => {
                        send_response(
                            &writer,
                            Response::err(
                                req.request_id,
                                ProtocolError::new(ErrorCode::InvalidInput, e.to_string()),
                            ),
                        );
                        continue;
                    }
                };
                workers.retain(|h: &thread::JoinHandle<()>| !h.is_finished());
                let in_flight = active.lock().map(|m| m.len()).unwrap_or(max_conc);
                if in_flight >= max_conc {
                    send_response(
                        &writer,
                        Response::err(
                            req.request_id,
                            ProtocolError::new(
                                ErrorCode::BudgetExceeded,
                                format!("并发已达上限：{max_conc}"),
                            ),
                        ),
                    );
                    continue;
                }
                let cancel_flag = Arc::new(AtomicBool::new(false));
                if let Ok(mut map) = active.lock() {
                    map.insert(req.request_id.clone(), Arc::clone(&cancel_flag));
                }
                let h = Arc::clone(&handler);
                let w = Arc::clone(&writer);
                let act = Arc::clone(&active);
                let req_id = req.request_id;
                workers.push(thread::spawn(move || {
                    let ctx = RequestContext {
                        request_id: req_id.clone(),
                        cancelled: Arc::clone(&cancel_flag),
                        writer: Arc::clone(&w),
                    };
                    let outcome = h.run(run_req, &ctx);
                    if let Ok(mut map) = act.lock() {
                        map.remove(&req_id);
                    }
                    let resp = match outcome {
                        Ok(res) if !ctx.is_cancelled() => match serde_json::to_value(res) {
                            Ok(v) => Response::ok(req_id, v),
                            Err(e) => Response::err(
                                req_id,
                                ProtocolError::new(ErrorCode::Failed, e.to_string()),
                            ),
                        },
                        Ok(_) => Response::err(
                            req_id,
                            ProtocolError::new(ErrorCode::Cancelled, "任务已取消"),
                        ),
                        Err(e) => Response::err(req_id, e),
                    };
                    send_response(&w, resp);
                }));
            }
        }
    }

    if let Ok(map) = active.lock() {
        for flag in map.values() {
            flag.store(true, Ordering::Relaxed);
        }
    }
    for handle in workers {
        let _ = handle.join();
    }
    Ok(())
}
