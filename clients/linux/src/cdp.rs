//! Read-only browser semantics over a user-selected, loopback CDP target.
//!
//! This adapter only observes. It never evaluates JavaScript or dispatches a
//! browser action; Linux input still uses AT-SPI and the core stale-target and
//! safety checks. A caller must supply the websocket URL discovered for the
//! already-bound browser process.

use std::collections::HashMap;
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use freefall_client_core::privacy::{AxNode, TargetBinding};
use serde_json::{Value, json};
use tungstenite::{Message, WebSocket, connect, stream::MaybeTlsStream};

/// Reject remote debugging endpoints that could cross a user or host boundary.
pub fn loopback_ws(url: &str) -> Result<(), String> {
    let rest = url.strip_prefix("ws://").ok_or("CDP requires plain ws://")?;
    let (authority, path) = rest.split_once('/').ok_or("CDP websocket path is missing")?;
    if authority.contains('@') || path.is_empty() {
        return Err("CDP websocket credentials or empty path are refused".into());
    }
    let host = authority
        .rsplit_once(':')
        .map(|(h, _)| h)
        .ok_or("CDP port is missing")?
        .trim_matches(['[', ']']);
    if !matches!(host, "127.0.0.1" | "localhost" | "::1") {
        return Err("CDP must use a loopback address".into());
    }
    let port = authority.rsplit_once(':').and_then(|(_, p)| p.parse::<u16>().ok());
    if !port.is_some_and(|value| value != 0) {
        return Err("CDP port is invalid".into());
    }
    let addresses: Vec<_> = authority
        .to_socket_addrs()
        .map_err(|_| "CDP address is invalid")?
        .collect();
    if addresses.is_empty() || !addresses.iter().all(|address| address.ip().is_loopback()) {
        return Err("CDP must resolve to loopback".into());
    }
    Ok(())
}

pub struct Observer {
    ws: WebSocket<MaybeTlsStream<TcpStream>>,
    next_id: u64,
}

impl Observer {
    pub fn connect(url: &str, timeout: Duration) -> Result<Self, String> {
        loopback_ws(url)?;
        let (mut ws, _) = connect(url).map_err(|e| format!("CDP connect: {e}"))?;
        match ws.get_mut() {
            MaybeTlsStream::Plain(stream) => {
                stream
                    .set_read_timeout(Some(timeout))
                    .map_err(|e| format!("CDP timeout: {e}"))?;
                stream
                    .set_write_timeout(Some(timeout))
                    .map_err(|e| format!("CDP timeout: {e}"))?;
            }
            _ => return Err("CDP TLS is disabled; use ws://".into()),
        }
        Ok(Self { ws, next_id: 0 })
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        self.ws
            .send(Message::Text(
                json!({"id": id, "method": method, "params": params}).to_string().into(),
            ))
            .map_err(|e| format!("CDP send {method}: {e}"))?;
        loop {
            let msg = self.ws.read().map_err(|e| format!("CDP read {method}: {e}"))?;
            match msg {
                Message::Text(text) => {
                    let response: Value =
                        serde_json::from_str(&text).map_err(|e| format!("CDP malformed JSON: {e}"))?;
                    if response.get("id").and_then(Value::as_u64) != Some(id) {
                        continue;
                    }
                    if let Some(error) = response.get("error") {
                        return Err(format!("CDP {method}: {error}"));
                    }
                    return Ok(response.get("result").cloned().unwrap_or_default());
                }
                Message::Ping(payload) => self
                    .ws
                    .send(Message::Pong(payload))
                    .map_err(|e| format!("CDP pong: {e}"))?,
                Message::Close(_) => return Err("CDP closed".into()),
                _ => {}
            }
        }
    }

    /// Capture the browser's semantic tree and DOM layout in one read-only pass.
    pub fn tree(&mut self, owner: TargetBinding, frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.call("Accessibility.enable", json!({}))?;
        let ax = self.call("Accessibility.getFullAXTree", json!({}))?;
        let dom = self.call("DOMSnapshot.captureSnapshot", json!({"computedStyles": []}))?;
        map_tree(&ax, &dom, owner, frame)
    }
}

fn string_at(strings: &[Value], value: &Value) -> String {
    value
        .as_u64()
        .and_then(|i| strings.get(i as usize))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn attr_map(node: &Value, strings: &[Value]) -> HashMap<String, String> {
    let values = node
        .get("attributes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    values
        .chunks(2)
        .filter_map(|pair| Some((string_at(strings, pair.first()?), string_at(strings, pair.get(1)?))))
        .filter(|(k, _)| !k.is_empty())
        .collect()
}

fn dom_bounds(dom: &Value) -> HashMap<i64, [i64; 4]> {
    let mut out = HashMap::new();
    for document in dom.get("documents").and_then(Value::as_array).into_iter().flatten() {
        let nodes = document.get("nodes").and_then(Value::as_object);
        let layout = document.get("layout").and_then(Value::as_object);
        let Some(backends) = nodes.and_then(|n| n.get("backendNodeId")).and_then(Value::as_array) else {
            continue;
        };
        let Some(indices) = layout.and_then(|l| l.get("nodeIndex")).and_then(Value::as_array) else {
            continue;
        };
        let Some(bounds) = layout.and_then(|l| l.get("bounds")).and_then(Value::as_array) else {
            continue;
        };
        for (layout_index, bound) in indices.iter().zip(bounds) {
            let Some(index) = layout_index.as_u64() else { continue };
            let Some(backend) = backends.get(index as usize).and_then(Value::as_i64) else {
                continue;
            };
            let Some(values) = bound.as_array() else { continue };
            if values.len() == 4 {
                out.insert(
                    backend,
                    [
                        values[0].as_f64().unwrap_or(0.0).round() as i64,
                        values[1].as_f64().unwrap_or(0.0).round() as i64,
                        values[2].as_f64().unwrap_or(0.0).round() as i64,
                        values[3].as_f64().unwrap_or(0.0).round() as i64,
                    ],
                );
            }
        }
    }
    out
}

fn role(value: &str) -> &'static str {
    match value.to_ascii_lowercase().as_str() {
        "button" | "togglebutton" => "button",
        "textbox" | "searchbox" | "spinbutton" => "field",
        "link" => "link",
        "checkbox" => "checkbox",
        "radio" => "radio",
        "combobox" | "listbox" => "combobox",
        "slider" => "slider",
        "menuitem" => "menuitem",
        "tab" => "tab",
        "heading" | "statictext" => "text",
        "image" => "image",
        "dialog" | "alertdialog" | "window" | "rootwebarea" => "window",
        _ => "group",
    }
}

/// Convert CDP AX nodes to the client's existing privacy-normalized tree.
pub fn map_tree(ax: &Value, dom: &Value, owner: TargetBinding, _frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
    let nodes = ax
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or("CDP AX tree has no nodes")?;
    let bounds = dom_bounds(dom);
    let mut by_id = HashMap::new();
    let mut built = HashMap::<String, AxNode>::new();
    for node in nodes {
        if node.get("ignored") == Some(&Value::Bool(true)) {
            continue;
        }
        let id = node
            .get("nodeId")
            .and_then(Value::as_str)
            .ok_or("CDP AX node id is missing")?
            .to_owned();
        by_id.insert(id.clone(), node);
        let role_name = node
            .get("role")
            .and_then(|r| r.get("value"))
            .and_then(Value::as_str)
            .unwrap_or("generic");
        let backend = node.get("backendDOMNodeId").and_then(Value::as_i64);
        let secure = backend.is_some_and(|id| {
            dom.get("documents")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .any(|d| {
                    let strings = dom
                        .get("strings")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    d.get("nodes")
                        .and_then(|n| n.get("backendNodeId"))
                        .and_then(Value::as_array)
                        .and_then(|ids| ids.iter().position(|v| v.as_i64() == Some(id)))
                        .is_some_and(|i| {
                            d.get("nodes")
                                .and_then(|n| n.get("attributes"))
                                .and_then(Value::as_array)
                                .and_then(|attrs| attrs.get(i))
                                .and_then(Value::as_array)
                                .is_some_and(|a| {
                                    a.chunks(2).any(|p| {
                                        p.first().map(|v| string_at(&strings, v)) == Some("type".into())
                                            && p.get(1).map(|v| string_at(&strings, v)) == Some("password".into())
                                    })
                                })
                        })
                })
        });
        let name = node
            .get("name")
            .and_then(|n| n.get("value"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let value = (!secure)
            .then(|| {
                node.get("value")
                    .and_then(|v| v.get("value"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .flatten();
        let disabled = node
            .get("properties")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .any(|p| {
                p.get("name") == Some(&Value::String("disabled".into()))
                    && p.get("value").and_then(|v| v.get("value")).and_then(Value::as_bool) == Some(true)
            });
        built.insert(
            id,
            AxNode {
                role: role(role_name).into(),
                title: name,
                label: None,
                placeholder: None,
                id: None,
                value,
                enabled: !disabled,
                secure,
                owner: Some(owner),
                rect: backend.and_then(|b| bounds.get(&b).copied()).unwrap_or([0; 4]),
                dialog: matches!(role_name, "dialog" | "alertdialog"),
                children: Vec::new(),
            },
        );
    }
    for node in nodes {
        let Some(id) = node.get("nodeId").and_then(Value::as_str) else {
            continue;
        };
        let child_ids = node
            .get("childIds")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let children = child_ids
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|child| built.get(child).cloned())
            .collect();
        if let Some(parent) = built.get_mut(id) {
            parent.children = children;
        }
    }
    let child_ids: std::collections::HashSet<&str> = nodes
        .iter()
        .flat_map(|n| n.get("childIds").and_then(Value::as_array).into_iter().flatten())
        .filter_map(Value::as_str)
        .collect();
    Ok(nodes
        .iter()
        .filter_map(|n| n.get("nodeId").and_then(Value::as_str))
        .filter(|id| !child_ids.contains(id))
        .filter_map(|id| built.remove(id))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWNER: TargetBinding = TargetBinding { pid: 42, start_time: 7 };

    #[test]
    fn only_loopback_cdp_urls_are_accepted() {
        assert!(loopback_ws("ws://127.0.0.1:9222/devtools/page/1").is_ok());
        assert!(loopback_ws("ws://localhost:9222/devtools/page/1").is_ok());
        assert!(loopback_ws("ws://10.0.0.2:9222/devtools/page/1").is_err());
        assert!(loopback_ws("wss://127.0.0.1:9222/devtools/page/1").is_err());
    }

    #[test]
    fn maps_bounds_and_never_exports_password_values() {
        let ax = json!({"nodes":[
            {"nodeId":"root","role":{"value":"RootWebArea"},"childIds":["button","password"],"backendDOMNodeId":1},
            {"nodeId":"button","role":{"value":"button"},"name":{"value":"Save"},"childIds":[],"backendDOMNodeId":2},
            {"nodeId":"password","role":{"value":"textbox"},"value":{"value":"secret"},"childIds":[],"backendDOMNodeId":3}
        ]});
        let dom = json!({"strings":["DIV","type","password"],"documents":[{"nodes":{"backendNodeId":[1,2,3],"attributes":[[],[],[1,2]]},"layout":{"nodeIndex":[1,2],"bounds":[[10,20,80,30],[10,60,100,20]]}}]});
        let roots = map_tree(&ax, &dom, OWNER, [400, 300]).unwrap();
        assert_eq!(roots[0].children[0].rect, [10, 20, 80, 30]);
        assert!(roots[0].children[1].secure && roots[0].children[1].value.is_none());
    }
}
