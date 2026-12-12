//! A local stdio client of the same authenticated named pipe as the maintenance CLI.
use pecofence_ipc::{Method, Response, client};
use serde_json::{Value, json};
use std::io::{self, BufRead, Read, Write};

const LIMIT: u64 = pecofence_ipc::MAX_REQUEST_BYTES;
const VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];

fn tools(write: bool, capture: bool) -> Vec<Value> {
    let mut tools = Vec::new();
    let mut add = |name: &str,
                   description: &str,
                   properties: Value,
                   required: &[&str],
                   read: bool| {
        tools.push(json!({"name":name,"description":description,
            "inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false},
            "annotations":{"readOnlyHint":read,"openWorldHint":false}}));
    };
    for (name, desc) in [
        ("status_get", "运行状态"),
        ("monitors_list", "显示器及工作区"),
        ("fences_list", "当前桌面分区"),
        ("snapshots_list", "布局快照"),
        ("dock_get", "Dock 设置"),
        ("battery_get", "外设电量缓存，不唤醒设备"),
        ("clipboard_status", "剪贴板记录状态，不读取内容"),
    ] {
        add(name, desc, json!({}), &[], true);
    }
    let text = json!({"type":"string","minLength":1,"maxLength":512});
    let items =
        json!({"items":{"type":"array","items":text,"minItems":1,"maxItems":200},"to":text});
    add(
        "items_list",
        "列出分区项目",
        json!({"fence":text}),
        &[],
        true,
    );
    add(
        "items_plan_move",
        "预览归类，不移动文件",
        items.clone(),
        &["items", "to"],
        true,
    );
    if capture {
        add(
            "capture_start",
            "启动交互截图，由用户框选",
            json!({}),
            &[],
            false,
        );
    }
    if write {
        add(
            "fences_create",
            "创建桌面分区",
            json!({"title":text}),
            &["title"],
            false,
        );
        add(
            "fences_set_bounds",
            "按物理像素移动或缩放分区",
            json!({"fence":text,"rect":{"type":"object",
            "properties":{"x":{"type":"integer"},"y":{"type":"integer"},"w":{"type":"integer","minimum":1},"h":{"type":"integer","minimum":1}},
            "required":["x","y","w","h"],"additionalProperties":false}}),
            &["fence", "rect"],
            false,
        );
        add(
            "items_move",
            "按预览结果归类项目",
            items,
            &["items", "to"],
            false,
        );
        add(
            "snapshots_save",
            "保存当前布局",
            json!({"name":text}),
            &["name"],
            false,
        );
        add(
            "snapshots_restore",
            "恢复指定布局",
            json!({"id":text}),
            &["id"],
            false,
        );
        add(
            "dock_enable",
            "切换 Dock 模式",
            json!({"enabled":{"type":"boolean"}}),
            &["enabled"],
            false,
        );
    }
    tools
}

fn valid(schema: &Value, value: &Value) -> bool {
    match schema["type"].as_str() {
        Some("object") => value.as_object().is_some_and(|obj| {
            schema["required"]
                .as_array()
                .is_none_or(|keys| keys.iter().all(|k| obj.contains_key(k.as_str().unwrap())))
                && obj.iter().all(|(k, v)| valid(&schema["properties"][k], v))
        }),
        Some("string") => value
            .as_str()
            .is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= 512),
        Some("array") => value.as_array().is_some_and(|a| {
            (1..=200).contains(&a.len()) && a.iter().all(|v| valid(&schema["items"], v))
        }),
        Some("integer") => value.as_i64().is_some_and(|n| {
            i32::try_from(n).is_ok() && schema["minimum"].as_i64().is_none_or(|min| n >= min)
        }),
        Some("boolean") => value.is_boolean(),
        _ => false,
    }
}

fn method(tools: &[Value], params: &Value) -> Option<Method> {
    let name = params["name"].as_str()?;
    let tool = tools.iter().find(|t| t["name"] == name)?;
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if !valid(&tool["inputSchema"], &args) {
        return None;
    }
    match name {
        "dock_get" => Some(Method::SettingsGet {
            path: Some("dock".into()),
        }),
        "dock_enable" => Some(Method::SettingsPatch {
            path: "desktopDockMode".into(),
            value: args["enabled"].clone(),
        }),
        _ => {
            let key = match name {
                "fences_set_bounds" => "fences.setBounds".into(),
                "items_plan_move" => "items.planMove".into(),
                _ => name.replace('_', "."),
            };
            let mut wire = json!({"method":key});
            if !matches!(
                name,
                "status_get"
                    | "monitors_list"
                    | "fences_list"
                    | "snapshots_list"
                    | "battery_get"
                    | "clipboard_status"
                    | "capture_start"
            ) {
                wire["params"] = args;
            }
            serde_json::from_value(wire).ok()
        }
    }
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn run(
    input: impl BufRead,
    mut output: impl Write,
    tools: &[Value],
    instance: Option<&str>,
) -> io::Result<()> {
    let mut input = input;
    let mut ready = false;
    let mut line = Vec::new();
    loop {
        line.clear();
        if input
            .by_ref()
            .take(LIMIT + 1)
            .read_until(b'\n', &mut line)?
            == 0
        {
            return Ok(());
        }
        let reply = if line.len() as u64 > LIMIT {
            if line.last() != Some(&b'\n') {
                input.skip_until(b'\n')?;
            }
            error(&Value::Null, -32600, "Request too large")
        } else if let Ok(req) = serde_json::from_slice::<Value>(&line) {
            let id = &req["id"];
            if req["jsonrpc"] != "2.0" || !req["method"].is_string() {
                error(id, -32600, "Invalid Request")
            } else if req.get("id").is_none() {
                continue;
            } else {
                let result = match req["method"].as_str().unwrap() {
                    "initialize" => {
                        let version = req["params"]["protocolVersion"]
                            .as_str()
                            .filter(|v| VERSIONS.contains(v))
                            .unwrap_or(VERSIONS[0]);
                        ready = true;
                        Ok(
                            json!({"protocolVersion":version,"capabilities":{"tools":{}},"serverInfo":{"name":"cleardesk-mcp","version":env!("CLEARDESK_VERSION")}}),
                        )
                    }
                    "ping" => Ok(json!({})),
                    _ if !ready => Err(error(id, -32002, "Initialize first")),
                    "tools/list" => Ok(json!({"tools":tools})),
                    "tools/call" => match method(tools, &req["params"]) {
                        None => Err(error(
                            id,
                            -32602,
                            "Unknown or disabled tool, or invalid arguments",
                        )),
                        Some(m) => {
                            let response =
                                client::send(instance, m, pecofence_ipc::DEFAULT_TIMEOUT_MS)
                                    .unwrap_or_else(Response::err);
                            Ok(
                                json!({"isError":!response.ok,"content":[{"type":"text","text":json!(response).to_string()}]}),
                            )
                        }
                    },
                    _ => Err(error(id, -32601, "Method not found")),
                };
                match result {
                    Ok(value) => json!({"jsonrpc":"2.0","id":id,"result":value}),
                    Err(err) => err,
                }
            }
        } else {
            error(&Value::Null, -32700, "Parse error")
        };
        writeln!(output, "{reply}")?;
        output.flush()?;
    }
}

fn main() -> io::Result<()> {
    let instance = std::env::var("CLEARDESK_INSTANCE").ok();
    if instance.as_ref().is_some_and(|s| {
        s.is_empty()
            || s.len() > 64
            || !s
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    }) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid ClearDesk instance",
        ));
    }
    let enabled = |name| std::env::var(name).as_deref() == Ok("1");
    run(
        io::stdin().lock(),
        io::stdout().lock(),
        &tools(
            enabled("CLEARDESK_MCP_WRITE"),
            enabled("CLEARDESK_MCP_CAPTURE"),
        ),
        instance.as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_tools_route_only_permitted_arguments() {
        let all = tools(true, true);
        let read = tools(false, false);
        for t in &all {
            let name = t["name"].as_str().unwrap();
            let args = match name {
                "items_move" | "items_plan_move" => json!({"items":["x"],"to":"docs"}),
                "fences_create" => json!({"title":"x"}),
                "fences_set_bounds" => json!({"fence":"x","rect":{"x":-10,"y":0,"w":200,"h":300}}),
                "snapshots_save" => json!({"name":"x"}),
                "snapshots_restore" => json!({"id":"x"}),
                "dock_enable" => json!({"enabled":true}),
                _ => json!({}),
            };
            let params = json!({"name":name,"arguments":args});
            assert!(method(&all, &params).is_some(), "{name}");
            assert_eq!(
                method(&read, &params).is_some(),
                t["annotations"]["readOnlyHint"] == true
            );
        }
        assert!(
            method(
                &all,
                &json!({"name":"fences_create","arguments":{"title":"x","portal":"C:"}})
            )
            .is_none()
        );
        assert!(
            method(
                &all,
                &json!({"name":"items_move","arguments":{"items":[],"to":"x"}})
            )
            .is_none()
        );
    }

    #[test]
    fn stdio_recovers_after_invalid_input_and_ignores_notifications() {
        let mut input = vec![b'x'; LIMIT as usize + 2];
        input.extend_from_slice(b"\n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n");
        let mut out = Vec::new();
        run(input.as_slice(), &mut out, &tools(false, false), None).unwrap();
        let replies: Vec<Value> = out
            .lines()
            .map(|s| serde_json::from_str(&s.unwrap()).unwrap())
            .collect();
        assert_eq!(replies.len(), 3);
        assert_eq!(replies[0]["error"]["code"], -32600);
        assert_eq!(replies[2]["result"]["tools"].as_array().unwrap().len(), 9);
    }
}
