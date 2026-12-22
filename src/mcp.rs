use std::io::{self, BufRead, Write};

use serde_json::{Value, json};

use crate::ops::{Context, OPS, usage};

const PROTOCOLS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn response(ctx: &mut Context, line: &str) -> Option<Value> {
    let req: Value = match serde_json::from_str(line) {
        Ok(req) => req,
        Err(_) => return Some(rpc_error(Value::Null, -32700, "Parse error")),
    };
    let raw_id = req.get("id");
    let id = raw_id.cloned().unwrap_or(Value::Null);
    if req["jsonrpc"] != "2.0"
        || !req["method"].is_string()
        || !(id.is_null() || id.is_string() || id.is_number())
    {
        return Some(rpc_error(Value::Null, -32600, "Invalid Request"));
    }
    raw_id?;
    let params = &req["params"];
    let result = match req["method"].as_str().unwrap() {
        "initialize" => {
            let version = params["protocolVersion"]
                .as_str()
                .filter(|p| PROTOCOLS.contains(p))
                .unwrap_or(PROTOCOLS[0]);
            json!({"protocolVersion":version,"capabilities":{"tools":{}},"serverInfo":{"name":"loom","version":env!("CARGO_PKG_VERSION")}})
        }
        "ping" => json!({}),
        "tools/list" => {
            let tools: Vec<_> = OPS.iter().map(|op| json!({"name":op.name,"description":op.description,"inputSchema":op.schema()})).collect();
            json!({"tools":tools})
        }
        "tools/call" => {
            if !params.is_object() || !params["name"].is_string() {
                return Some(rpc_error(
                    id,
                    -32602,
                    "Expected a tool name and optional arguments",
                ));
            }
            let tool = OPS.iter().find(|op| params["name"] == op.name);
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let (value, is_error) = match tool
                .ok_or_else(|| usage("Unknown tool"))
                .and_then(|op| op.invoke(ctx, &args))
            {
                Ok(value) => (value, false),
                Err(err) => (json!(err), true),
            };
            let text = value
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| value.to_string());
            json!({"isError":is_error,"structuredContent":value,"content":[{"type":"text","text":text}]})
        }
        _ => return Some(rpc_error(id, -32601, "Method not found")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}

pub fn serve(mut ctx: Context) -> io::Result<()> {
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        if let Some(reply) = response(&mut ctx, &line?) {
            writeln!(out, "{reply}")?;
            out.flush()?;
        }
    }
    Ok(())
}
