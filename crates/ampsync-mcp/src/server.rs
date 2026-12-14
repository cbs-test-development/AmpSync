//! The MCP server loop: newline-delimited JSON-RPC over any async reader and writer.
//!
//! One reader task parses lines; one writer task serialises every outgoing message (responses and
//! progress notifications) and flushes after each, so a slow tool never blocks `ping`. Requests
//! run concurrently, one task each, and `notifications/cancelled` aborts the matching task
//! without a response.

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, JoinHandle};

use crate::backend::Backend;
use crate::protocol::*;
use crate::tools::{self, CallCtx};

/// Longest accepted line. A longer one is answered with a parse error.
const MAX_LINE: usize = 8 * 1024 * 1024;

/// After the client closes its end, requests still running get this long to answer.
const DRAIN: Duration = Duration::from_secs(5);

type InFlight = Arc<Mutex<HashMap<String, AbortHandle>>>;

/// Serve one client until it closes the input.
pub async fn serve<R, W>(reader: R, writer: W, backend: Arc<dyn Backend>) -> io::Result<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (out, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let writer_task = tokio::spawn(async move {
        let mut writer = writer;
        while let Some(message) = out_rx.recv().await {
            let Ok(mut line) = serde_json::to_vec(&message) else {
                continue;
            };
            line.push(b'\n');
            if writer.write_all(&line).await.is_err() || writer.flush().await.is_err() {
                break;
            }
        }
    });

    let initialized = Arc::new(AtomicBool::new(false));
    let in_flight: InFlight = Arc::default();
    let mut tasks: Vec<JoinHandle<()>> = Vec::new();
    let mut lines = BufReader::new(reader).lines();

    loop {
        let line = match lines.next_line().await {
            Ok(Some(l)) => l,
            Ok(None) => break,
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                let _ = out.send(response_err(
                    &Value::Null,
                    &RpcError::new(PARSE_ERROR, "parse error: input is not valid UTF-8"),
                ));
                continue;
            }
            Err(_) => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        if line.len() > MAX_LINE {
            let _ = out.send(response_err(
                &Value::Null,
                &RpcError::new(PARSE_ERROR, "parse error: message too large"),
            ));
            continue;
        }
        let incoming = match parse_line(&line) {
            Ok(i) => i,
            Err(e) => {
                let _ = out.send(response_err(&Value::Null, &e));
                continue;
            }
        };
        match incoming {
            Incoming::Response => {}
            Incoming::Invalid { id, message } => {
                let _ = out.send(response_err(&id, &RpcError::new(INVALID_REQUEST, message)));
            }
            Incoming::Notification { method, params } => {
                if method == "notifications/cancelled" {
                    let key = params.get("requestId").map(Value::to_string);
                    if let Some(handle) = key.and_then(|k| lock(&in_flight).remove(&k)) {
                        handle.abort();
                    }
                }
                // `notifications/initialized` and anything unknown: nothing to do, never a reply.
            }
            Incoming::Request { id, method, params } => match method.as_str() {
                "initialize" => {
                    let reply = initialize(&params);
                    let info = params.get("clientInfo");
                    let field = |k: &str| info.and_then(|i| i.get(k)).and_then(Value::as_str);
                    backend
                        .set_client(&crate::backend::client_label(field("name"), field("title")))
                        .await;
                    initialized.store(true, Ordering::SeqCst);
                    let _ = out.send(response_ok(&id, reply));
                }
                "ping" => {
                    let _ = out.send(response_ok(&id, json!({})));
                }
                _ if !initialized.load(Ordering::SeqCst) => {
                    let _ = out.send(response_err(
                        &id,
                        &RpcError::new(INVALID_REQUEST, "server not initialized: send `initialize` first"),
                    ));
                }
                _ => {
                    tasks.retain(|t| !t.is_finished());
                    let key = id.to_string();
                    let backend = backend.clone();
                    let out2 = out.clone();
                    let in_flight2 = in_flight.clone();
                    let key2 = key.clone();
                    // Hold the lock across spawn + insert so the task's own cleanup cannot run
                    // before the entry exists.
                    let mut map = lock(&in_flight);
                    let task = tokio::spawn(async move {
                        let result = handle_request(backend.as_ref(), &method, params, &out2).await;
                        lock(&in_flight2).remove(&key2);
                        let _ = out2.send(match result {
                            Ok(v) => response_ok(&id, v),
                            Err(e) => response_err(&id, &e),
                        });
                    });
                    map.insert(key, task.abort_handle());
                    drop(map);
                    tasks.push(task);
                }
            },
        }
    }

    // The client closed its end: let requests that are still running answer, briefly.
    let _ = tokio::time::timeout(DRAIN, futures::future::join_all(tasks.iter_mut())).await;
    for (_, handle) in lock(&in_flight).drain() {
        handle.abort();
    }
    drop(out);
    let _ = writer_task.await;
    Ok(())
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn initialize(params: &Value) -> Value {
    let requested = params.get("protocolVersion").and_then(Value::as_str);
    json!({
        "protocolVersion": negotiate_version(requested),
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": {
            "name": "ampsync",
            "title": "AmpSync",
            "version": env!("CARGO_PKG_VERSION"),
        },
        "instructions": tools::INSTRUCTIONS,
    })
}

async fn handle_request(
    backend: &dyn Backend,
    method: &str,
    params: Value,
    out: &mpsc::UnboundedSender<Value>,
) -> Result<Value, RpcError> {
    match method {
        "tools/list" => Ok(json!({ "tools": tools::definitions() })),
        "tools/call" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| RpcError::invalid_params("`name` is required"))?
                .to_string();
            let args = params.get("arguments").cloned().unwrap_or(Value::Null);
            let progress_token = params
                .get("_meta")
                .and_then(|m| m.get("progressToken"))
                .filter(|t| t.is_string() || t.is_number())
                .cloned();
            let ctx = CallCtx {
                progress_token,
                out: out.clone(),
            };
            tools::call(backend, &name, args, &ctx).await
        }
        other => Err(RpcError::new(
            METHOD_NOT_FOUND,
            format!("method not found: {other}"),
        )),
    }
}
