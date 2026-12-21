//! Read-only browser semantics over a user-selected, loopback CDP target.
//!
//! This adapter only observes. It never evaluates JavaScript or dispatches a
//! browser action; Linux input still uses AT-SPI and the core stale-target and
//! safety checks. A caller must supply the websocket URL discovered for the
//! already-bound browser process.

use std::collections::{HashMap, HashSet};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use freefall_client_core::privacy::{AxNode, TargetBinding};
use serde_json::{Value, json};
use tungstenite::{Message, WebSocket, client};

#[cfg(target_os = "linux")]
mod canvas;
#[cfg(target_os = "linux")]
pub(crate) use canvas::desktop::{DesktopPage, PageSample};
#[cfg(target_os = "linux")]
pub use canvas::{CanvasSession, read_page};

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
    ws: WebSocket<TcpStream>,
    timeout: Duration,
    next_id: u64,
    accessibility_enabled: bool,
    layer_event: Option<Value>,
    paint_events: Vec<Value>,
}

impl Observer {
    pub fn connect(url: &str, timeout: Duration) -> Result<Self, String> {
        loopback_ws(url)?;
        let authority = url[5..].split('/').next().unwrap();
        let stream = authority
            .to_socket_addrs()
            .map_err(|_| "invalid CDP address")?
            .filter(|addr| addr.ip().is_loopback())
            .find_map(|addr| TcpStream::connect_timeout(&addr, timeout).ok())
            .ok_or("cannot connect to local CDP target")?;
        Self::handshake(url, stream, timeout)
    }

    fn handshake(url: &str, stream: TcpStream, timeout: Duration) -> Result<Self, String> {
        stream.set_read_timeout(Some(timeout)).map_err(|e| e.to_string())?;
        stream.set_write_timeout(Some(timeout)).map_err(|e| e.to_string())?;
        // A redirect must not replace the caller-selected socket.
        let (ws, _) = client(url, stream).map_err(|_| "CDP websocket handshake failed")?;
        Ok(Self {
            ws,
            timeout,
            next_id: 0,
            accessibility_enabled: false,
            layer_event: None,
            paint_events: Vec::new(),
        })
    }

    fn receive(&mut self, reply: Option<u64>, until: Instant) -> Result<Option<Value>, String> {
        while Instant::now() < until {
            let remaining = until
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(1));
            self.ws
                .get_mut()
                .set_read_timeout(Some(remaining))
                .map_err(|e| e.to_string())?;
            match self.ws.read() {
                Ok(Message::Text(text)) => {
                    let mut msg: Value = serde_json::from_str(&text).map_err(|_| "CDP malformed JSON")?;
                    match msg["method"].as_str() {
                        Some("LayerTree.layerTreeDidChange") => {
                            // Each notification replaces the entire tree, including when compositing stops.
                            let next = msg.pointer_mut("/params/layers").map(Value::take).unwrap_or_default();
                            // An ID may disappear or acquire a new owner between samples.
                            if !self.paint_events.is_empty() {
                                let owners = |tree: &Value| -> HashMap<String, u64> {
                                    tree.as_array()
                                        .into_iter()
                                        .flatten()
                                        .filter_map(|l| {
                                            Some((l["layerId"].as_str()?.to_owned(), l["backendNodeId"].as_u64()?))
                                        })
                                        .collect()
                                };
                                let before = self.layer_event.as_ref().map(owners).unwrap_or_default();
                                let after = owners(&next);
                                self.paint_events.retain(|p| {
                                    let id = p["layerId"].as_str().unwrap();
                                    before.contains_key(id) && before.get(id) == after.get(id)
                                });
                            }
                            self.layer_event = Some(next);
                            if reply.is_none() {
                                break;
                            }
                        }
                        Some("LayerTree.layerPainted") if self.paint_events.len() < 256 => {
                            if let (Some(layer_id), Some(clip)) = (
                                msg.pointer("/params/layerId").and_then(Value::as_str),
                                msg.pointer("/params/clip").cloned(),
                            ) {
                                self.paint_events.push(json!({"layerId": layer_id, "clip": clip}));
                            }
                        }
                        _ if reply.is_some() && msg["id"].as_u64() == reply => {
                            return Ok(Some(msg));
                        }
                        _ => {}
                    }
                }
                Ok(Message::Close(_)) => {
                    if reply.is_none() {
                        break;
                    }
                    return Err("CDP closed".into());
                }
                Ok(_) => continue, // tungstenite answers pings on the next read or write
                Err(e) if reply.is_none() => {
                    // The post-response drain is optional; a target may close
                    // without a close frame after the requested snapshot.
                    let _ = e;
                    break;
                }
                Err(tungstenite::Error::Io(e))
                    if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) =>
                {
                    break;
                }
                Err(e) => return Err(format!("CDP read: {e}")),
            }
        }
        Ok(None)
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        self.ws
            .send(Message::Text(
                json!({"id": id, "method": method, "params": params}).to_string().into(),
            ))
            .map_err(|e| format!("CDP send {method}: {e}"))?;
        let mut response = self
            .receive(Some(id), Instant::now() + self.timeout)?
            .ok_or_else(|| format!("CDP timeout waiting for {method}"))?;
        if let Some(error) = response.get("error") {
            return Err(format!(
                "CDP {method} failed (code {})",
                error["code"].as_i64().unwrap_or_default()
            ));
        }
        Ok(response["result"].take())
    }

    /// Capture the browser's semantic tree and DOM layout in one read-only pass.
    pub fn tree(&mut self, owner: TargetBinding, frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        if !self.accessibility_enabled {
            self.call("Accessibility.enable", json!({}))?;
            self.accessibility_enabled = true;
        }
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

fn password_backend_ids(dom: &Value) -> HashSet<i64> {
    let strings = dom
        .get("strings")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut password_ids = HashSet::new();
    for document in dom.get("documents").and_then(Value::as_array).into_iter().flatten() {
        let Some(nodes) = document.get("nodes").and_then(Value::as_object) else {
            continue;
        };
        let Some(backends) = nodes.get("backendNodeId").and_then(Value::as_array) else {
            continue;
        };
        let Some(attributes) = nodes.get("attributes").and_then(Value::as_array) else {
            continue;
        };
        for (backend, node_attributes) in backends.iter().zip(attributes) {
            let Some(backend) = backend.as_i64() else { continue };
            let Some(node_attributes) = node_attributes.as_array() else {
                continue;
            };
            let is_password = node_attributes.chunks(2).any(|pair| {
                pair.first().map(|v| string_at(strings, v)) == Some("type".into())
                    && pair.get(1).map(|v| string_at(strings, v)) == Some("password".into())
            });
            if is_password {
                password_ids.insert(backend);
            }
        }
    }
    password_ids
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
    let password_ids = password_backend_ids(dom);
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
        let role_name = node
            .get("role")
            .and_then(|r| r.get("value"))
            .and_then(Value::as_str)
            .unwrap_or("generic");
        let backend = node.get("backendDOMNodeId").and_then(Value::as_i64);
        let secure = backend.is_some_and(|id| password_ids.contains(&id));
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
