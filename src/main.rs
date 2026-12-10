mod accessibility;
mod computer;
mod label;
mod ocr;
mod pointer;
mod row_image;
mod rows;
mod session;
mod windows;
mod xkeyboard;

use anyhow::{Result, bail, ensure};
use computer::Computer;
use serde_json::{Value, json};
use session::Target;
use std::{
    env,
    io::{self, BufRead, Read, Write},
};

const HELP: &str = "Omarchy Codex computer use\n\n  omarchy-codex-computer-use desktop\n      Open a nested Hyprland desktop with a terminal.\n  omarchy-codex-computer-use serve [--current] [--output NAME]\n      Run the MCP stdio server. Defaults to the nested desktop.\n      --current targets the inherited WAYLAND_DISPLAY and its keyboard focus.";

fn error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn dispatch(computer: &mut Computer, request: Value) -> Option<Value> {
    let id = request["id"].clone();
    let Some(method) = request["method"].as_str() else {
        return Some(error(Value::Null, -32600, "Invalid request"));
    };
    if request["jsonrpc"] != "2.0" {
        return Some(error(Value::Null, -32600, "Expected JSON-RPC 2.0"));
    }
    request.get("id")?;
    if !(id.is_string() || id.as_i64().is_some() || id.as_u64().is_some()) {
        return Some(error(Value::Null, -32600, "Invalid request ID"));
    }
    let params = &request["params"];
    let result = match method {
        "initialize" => {
            let version = params["protocolVersion"]
                .as_str()
                .filter(|v| matches!(*v, "2024-11-05" | "2025-03-26" | "2025-06-18"))
                .unwrap_or("2025-11-25");
            json!({"protocolVersion":version,"capabilities":{"tools":{}},"serverInfo":{"name":env!("CARGO_PKG_NAME"),"version":env!("CARGO_PKG_VERSION")},"instructions":"Use list_windows to discover apps across workspaces. describe_window returns text and runs local OCR only when explicitly requested. inspect_window reads controls and focus_window goes to a window. click_label clicks once and returns text unless an image fallback is explicitly requested and needed. expect_text waits for a visible result. Pass window_id to click, scroll, type_text or press_key for targeted input without a screenshot. Otherwise capture a screenshot before input. Use verify_window_text for an exact field check and read_window_rows for calibrated label/value columns."})
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools":computer::tools()}),
        "tools/call" => {
            let Some(name) = params["name"].as_str() else {
                return Some(error(id, -32602, "Expected a tool name"));
            };
            if !computer::tools().iter().any(|t| t["name"] == name) {
                return Some(error(id, -32602, "Unknown tool"));
            }
            match computer.call(
                name,
                params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({})),
            ) {
                Ok(result) => result,
                Err(e) => {
                    json!({"isError":true,"content":[{"type":"text","text":format!("{e:#}")}]})
                }
            }
        }
        _ => return Some(error(id, -32601, "Method not found")),
    };
    let mut response = json!({"jsonrpc":"2.0","id":id});
    response["result"] = result;
    Some(response)
}

fn release_response(response: Value) {
    // glibc can keep a multi-MiB backing allocation resident once the JSON is
    // dropped. Trim only after large images, outside the ordinary input path.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    let large_image = response["result"]["content"]
        .as_array()
        .is_some_and(|blocks| {
            blocks.iter().any(|b| {
                b["type"] == "image" && b["data"].as_str().is_some_and(|s| s.len() >= 1024 * 1024)
            })
        });
    drop(response);
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    if large_image {
        // SAFETY: malloc_trim takes no pointers and releases only unused allocator pages.
        unsafe { libc::malloc_trim(0) };
    }
}

fn serve(target: Target) -> Result<()> {
    let mut computer = Computer::new(target);
    let mut out = io::stdout().lock();
    const MAX_REQUEST_BYTES: usize = 1024 * 1024;
    let mut input = io::stdin().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = input
            .by_ref()
            .take(MAX_REQUEST_BYTES as u64 + 1)
            .read_until(b'\n', &mut line)?;
        if read == 0 {
            break;
        }
        ensure!(read <= MAX_REQUEST_BYTES, "MCP request exceeds 1 MiB");
        let response = match serde_json::from_slice(&line) {
            Ok(request) => dispatch(&mut computer, request),
            Err(_) => Some(error(Value::Null, -32700, "Invalid JSON")),
        };
        if let Some(value) = response {
            serde_json::to_writer(&mut out, &value)?;
            out.write_all(b"\n")?;
            out.flush()?;
            release_response(value);
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        None | Some("--help" | "-h") => {
            println!("{HELP}");
            Ok(())
        }
        Some("desktop") => {
            ensure!(args.next().is_none(), "{HELP}");
            session::desktop()
        }
        Some("serve") => {
            let mut target = Target {
                current: false,
                output: None,
            };
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--current" => target.current = true,
                    "--output" => {
                        target.output = Some(
                            args.next()
                                .filter(|s| !s.is_empty() && !s.starts_with("--"))
                                .ok_or_else(|| anyhow::anyhow!("--output needs an output name"))?,
                        )
                    }
                    _ => bail!("{HELP}"),
                }
            }
            serve(target)
        }
        _ => bail!("{HELP}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_and_validation_work_without_a_display() {
        let mut c = Computer::new(Target {
            current: false,
            output: None,
        });
        let call =
            |method, params| json!({"jsonrpc":"2.0","id":"abc","method":method,"params":params});
        let list = dispatch(&mut c, call("tools/list", json!({}))).unwrap();
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 15);
        assert_eq!(list["id"], "abc");
        assert!(
            dispatch(
                &mut c,
                json!({"jsonrpc":"2.0","method":"notifications/initialized"})
            )
            .is_none()
        );
        let invalid = dispatch(
            &mut c,
            call(
                "tools/call",
                json!({"name":"click","arguments":{"x":-1,"y":1}}),
            ),
        )
        .unwrap();
        assert_eq!(invalid["result"]["isError"], true);
        assert!(
            c.call("click", json!({"x":1,"y":1}))
                .unwrap_err()
                .to_string()
                .contains("screenshot")
        );
        assert!(c.call("screenshot", json!({"unknown":1})).is_err());
    }
}
