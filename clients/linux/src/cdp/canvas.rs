//! One explicitly selected page, no JS, page mutations, screenshots or input.
use std::collections::HashMap;
use std::fs;
use std::net::{Ipv4Addr, SocketAddrV4, TcpStream};
use std::time::{Duration, Instant};

use freefall_client_core::privacy::ProcessProbe;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::Observer;
use crate::proc::ProcProbe;

fn page_address(url: &str) -> Result<SocketAddrV4, String> {
    let (port, page) = url
        .strip_prefix("ws://127.0.0.1:")
        .and_then(|rest| rest.split_once("/devtools/page/"))
        .ok_or("expected ws://127.0.0.1:PORT/devtools/page/ID")?;
    if page.is_empty() || page.len() > 128 || !page.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err("invalid CDP page ID".into());
    }
    let port = port.parse::<u16>().ok().filter(|p| *p != 0).ok_or("invalid CDP port")?;
    Ok(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
}

// Match the server half of this exact connection, not just a listening port.
fn check_peer(pid: u32, port: u16, local: u16) -> Result<(), String> {
    let ip = u32::from_ne_bytes(Ipv4Addr::LOCALHOST.octets());
    let server = format!("{ip:08X}:{port:04X}");
    let client = format!("{ip:08X}:{local:04X}");
    let until = Instant::now() + Duration::from_millis(150);
    let socket = loop {
        let table = fs::read_to_string("/proc/net/tcp").map_err(|_| "cannot verify TCP peer")?;
        let inode = table.lines().find_map(|line| {
            let mut fields = line.split_whitespace().skip(1);
            if fields.next()? == server && fields.next()? == client && fields.next()? == "01" {
                fields.nth(5)?.parse::<u64>().ok().filter(|n| *n != 0)
            } else {
                None
            }
        });
        if let Some(n) = inode {
            break format!("socket:[{n}]");
        }
        // Before accept(), Linux may still report inode 0.
        if Instant::now() >= until {
            return Err("cannot verify accepted CDP connection".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let fds = fs::read_dir(format!("/proc/{pid}/fd")).map_err(|_| "cannot verify browser PID")?;
    if !fds
        .flatten()
        .filter_map(|fd| fs::read_link(fd.path()).ok())
        .any(|path| path.as_os_str() == socket.as_str())
    {
        return Err("selected browser PID does not own the CDP connection".into());
    }
    Ok(())
}

pub fn read_page(pid: u32, url: &str) -> Result<Value, String> {
    CanvasSession::connect(pid, url)?.observe()
}

/// One verified socket, one selected target. Never reconnect or change targets implicitly.
pub struct CanvasSession {
    observer: Observer,
    previous: Option<Vec<Layer>>,
    diagnostics: bool,
}

/// Bind before sending even the page WebSocket path. Never follow redirects.
fn verified(pid: u32, url: &str, timeout: Duration) -> Result<Observer, String> {
    let addr = page_address(url)?;
    let start = ProcProbe.start_time(pid).ok_or("browser PID is unavailable")?;
    let stream = TcpStream::connect_timeout(&addr.into(), timeout).map_err(|e| format!("CDP connect: {e}"))?;
    let local = stream.local_addr().map_err(|e| e.to_string())?;
    check_peer(pid, addr.port(), local.port())?;
    if ProcProbe.start_time(pid) != Some(start) {
        return Err("browser PID changed".into());
    }
    Observer::handshake(url, stream, timeout)
}

pub(crate) mod desktop;

impl CanvasSession {
    pub fn connect(pid: u32, url: &str) -> Result<Self, String> {
        let mut observer = verified(pid, url, Duration::from_secs(2))?;
        observer.call("LayerTree.enable", json!({}))?;
        if observer.layer_event.is_none() {
            observer.receive(None, Instant::now() + Duration::from_millis(250))?;
        }
        Ok(Self {
            observer,
            previous: None,
            diagnostics: std::env::var("TUXDIVE_CDP_PAINT_COMMANDS").as_deref() == Ok("1"),
        })
    }

    pub fn observe(&mut self) -> Result<Value, String> {
        let obs = &mut self.observer;
        // A fresh reply is also a barrier for queued LayerTree events. DOM ownership
        // can change without any compositor event, so never reuse a DOM snapshot.
        let dom = obs.call("DOMSnapshot.captureSnapshot", json!({"computedStyles": []}))?;
        if self.previous.is_none() {
            obs.receive(None, Instant::now() + Duration::from_millis(80))?;
        }
        let (mut output, layers) = map_canvas(&dom, obs.layer_event.as_ref(), &obs.paint_events)?;
        obs.paint_events.clear();
        viewport::project(obs, &mut output)?;
        if let Some(last) = self.previous.as_ref() {
            output["layerDelta"] = layer_delta(last, &layers);
        }
        self.previous = Some(layers);
        if self.diagnostics {
            obs.add_paint_commands(&mut output);
            // A failed release must stop snapshot creation for the entire connection.
            self.diagnostics = !output["paintCommandFailures"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["stage"] == "release");
        }
        Ok(output)
    }
}

mod viewport;

fn layer_delta(last: &[Layer], current: &[Layer]) -> Value {
    let mut old: HashMap<_, _> = last.iter().map(|l| (l.layer_id.as_str(), l)).collect();
    let mut changed = Vec::new();
    for layer in current {
        let id = layer.layer_id.as_str();
        if old.remove(id) != Some(layer) {
            changed.push(id);
        }
    }
    let mut removed = old.into_keys().collect::<Vec<_>>();
    removed.sort_unstable();
    json!({"changed":changed, "removed":removed})
}

impl Observer {
    fn add_paint_commands(&mut self, output: &mut Value) {
        let mut summaries = Vec::new();
        let mut failures = Vec::new();
        let targets = output["canvases"].as_array().unwrap().iter().flat_map(|canvas| {
            canvas["layerIds"]
                .as_array()
                .unwrap()
                .iter()
                .map(move |layer| (canvas, layer))
        });
        for (canvas, layer) in targets.take(16) {
            let mut entry = json!({
                "layerId": layer, "backendNodeId": canvas["backendNodeId"], "documentIndex": canvas["documentIndex"]
            });
            match self.layer_commands(layer) {
                Ok(counts) => {
                    entry["commands"] = counts;
                    summaries.push(entry);
                }
                Err(stage) => {
                    entry["stage"] = json!(stage);
                    failures.push(entry);
                    if stage == "release" {
                        break; // Do not accumulate unreleased snapshots on this connection.
                    }
                }
            }
        }
        output["paintCommands"] = Value::Array(summaries);
        output["paintCommandFailures"] = Value::Array(failures);
    }

    fn layer_commands(&mut self, layer: &Value) -> Result<Value, &'static str> {
        let snapshot = self
            .call("LayerTree.makeSnapshot", json!({"layerId": layer}))
            .map_err(|_| "snapshot")?;
        let id = snapshot["snapshotId"].as_str().ok_or("snapshot")?;
        let log = self.call("LayerTree.snapshotCommandLog", json!({"snapshotId": id}));
        // Release before inspecting the result, even on a CDP error or malformed log.
        self.call("LayerTree.releaseSnapshot", json!({"snapshotId": id}))
            .map_err(|_| "release")?;
        let result = log.map_err(|_| "log")?;
        let commands = result["commandLog"].as_array().ok_or("format")?;
        Ok(safe_command_counts(commands))
    }
}

fn safe_command_counts(log: &[Value]) -> Value {
    const SAFE: &[&str] = &[
        "arc",
        "arcTo",
        "beginPath",
        "bezierCurveTo",
        "clearRect",
        "clip",
        "clipPath",
        "clipRect",
        "clipRRect",
        "closePath",
        "concat",
        "drawImage",
        "drawImageRect",
        "drawOval",
        "drawPaint",
        "drawPath",
        "drawRect",
        "drawRRect",
        "drawTextBlob",
        "ellipse",
        "fill",
        "fillRect",
        "fillText",
        "lineTo",
        "moveTo",
        "quadraticCurveTo",
        "rect",
        "reset",
        "restore",
        "rotate",
        "save",
        "scale",
        "setTransform",
        "stroke",
        "strokeRect",
        "strokeText",
        "transform",
        "translate",
    ];
    let mut counts = std::collections::BTreeMap::<&str, u64>::new();
    for command in log {
        let name = command["method"].as_str().unwrap_or("other");
        let name = SAFE.iter().copied().find(|allowed| *allowed == name).unwrap_or("other");
        *counts.entry(name).or_default() += 1;
    }
    json!(counts)
}

// Project only compositor geometry and counters. In particular, never serialize
// the DOM string table, attributes, text, input values or layer debug labels.
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Layer {
    layer_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_layer_id: Option<String>,
    #[serde(skip_serializing)]
    backend_node_id: Option<u64>,
    offset_x: f64,
    offset_y: f64,
    width: f64,
    height: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    transform: Option<[f64; 16]>,
    draws_content: bool,
    paint_count: i64,
    #[serde(default)]
    invisible: bool,
}

fn map_canvas(dom: &Value, event: Option<&Value>, painted: &[Value]) -> Result<(Value, Vec<Layer>), String> {
    let (status, layers): (_, Vec<Layer>) = match event {
        None => ("no-event", vec![]),
        Some(Value::Null) => ("not-composited", vec![]),
        Some(value) => (
            "available",
            Vec::deserialize(value).map_err(|_| "invalid CDP layer tree")?,
        ),
    };
    let mut by_node = HashMap::<u64, Vec<&str>>::new();
    for layer in &layers {
        if let Some(id) = layer.backend_node_id {
            by_node.entry(id).or_default().push(&layer.layer_id);
        }
    }
    // Keep each document separate. A frame has its own document context; do not
    // flatten it into the main document or infer an origin from untrusted data.
    let strings = dom["strings"].as_array().ok_or("missing DOM strings")?;
    let documents = dom["documents"]
        .as_array()
        .filter(|docs| !docs.is_empty())
        .ok_or("missing DOM documents")?;
    let mut frames = Vec::with_capacity(documents.len());
    let mut canvases = Vec::new();
    for (document_index, doc) in documents.iter().enumerate() {
        let nodes = &doc["nodes"];
        let layout = &doc["layout"];
        let indices = layout["nodeIndex"].as_array().ok_or("missing DOM layout")?;
        // captureSnapshot encodes FrameId as a StringIndex, unlike Page.getFrameTree.
        let frame_id = super::string_at(strings, &doc["frameId"]);
        let mut frame = json!({"documentIndex": document_index});
        if !frame_id.is_empty() {
            frame["frameId"] = json!(frame_id);
        }
        frames.push(frame);
        for (row, index) in indices.iter().enumerate() {
            let Some(i) = index.as_u64().map(|n| n as usize) else {
                continue;
            };
            let name = nodes["nodeName"][i]
                .as_u64()
                .and_then(|n| strings.get(n as usize))
                .and_then(Value::as_str);
            if !name.is_some_and(|name| name.eq_ignore_ascii_case("canvas")) {
                continue;
            }
            let Some(id) = nodes["backendNodeId"][i].as_u64() else {
                continue;
            };
            let Ok(bounds) = serde_json::from_value::<[f64; 4]>(layout["bounds"][row].clone()) else {
                continue;
            };
            if bounds[2] > 0.0 && bounds[3] > 0.0 {
                let mut canvas = json!({
                    "backendNodeId": id, "documentIndex": document_index, "documentXYWH": bounds,
                    "layerIds": by_node.get(&id).map(Vec::as_slice).unwrap_or_default(),
                });
                if !frame_id.is_empty() {
                    canvas["frameId"] = json!(frame_id);
                }
                canvases.push(canvas);
            }
        }
    }
    // RareIntegerData pairs owner node indices with child document indices.
    // Link after collection so ordering and canvas-free wrapper frames do not matter.
    for (parent, doc) in documents.iter().enumerate() {
        let nodes = &doc["nodes"];
        let links = &nodes["contentDocumentIndex"];
        if let (Some(owners), Some(children)) = (links["index"].as_array(), links["value"].as_array()) {
            for (owner, child) in owners.iter().zip(children) {
                let (Some(i), Some(j)) = (owner.as_u64(), child.as_u64()) else {
                    continue;
                };
                if let (Some(id), Some(frame)) =
                    (nodes["backendNodeId"][i as usize].as_u64(), frames.get_mut(j as usize))
                {
                    frame["parentDocumentIndex"] = json!(parent);
                    frame["ownerBackendNodeId"] = json!(id);
                }
            }
        }
    }
    // A paint clip is useful as an incremental hint only when its layer is an
    // exact Canvas-owned layer. Never turn a same-sized or nearby paint into a
    // semantic target.
    let canvas_documents: HashMap<u64, usize> = canvases
        .iter()
        .filter_map(|canvas| {
            Some((
                canvas["backendNodeId"].as_u64()?,
                canvas["documentIndex"].as_u64()? as usize,
            ))
        })
        .collect();
    let layer_owners: HashMap<&str, u64> = layers
        .iter()
        .filter_map(|layer| Some((layer.layer_id.as_str(), layer.backend_node_id?)))
        .collect();
    let painted = painted
        .iter()
        .filter_map(|event| {
            let layer_id = event["layerId"].as_str()?;
            let backend = *layer_owners.get(layer_id)?;
            let document_index = *canvas_documents.get(&backend)?;
            let clip = &event["clip"];
            let rect = json!({
                "x": clip["x"].as_f64()?, "y": clip["y"].as_f64()?,
                "width": clip["width"].as_f64()?, "height": clip["height"].as_f64()?,
            });
            Some(json!({"layerId": layer_id, "backendNodeId": backend, "documentIndex": document_index, "clip": rect}))
        })
        .collect::<Vec<_>>();
    Ok((
        json!({"layerStatus":status, "documents":frames, "canvases":canvases, "layers":layers, "painted":painted}),
        layers,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use tungstenite::Message;

    fn dom() -> Value {
        json!({"strings":["CANVAS","INPUT","private-value","main-frame","child-frame","IFRAME"], "documents":[{
            "frameId":3,
            "nodes":{"backendNodeId":[11,12,13,14], "nodeName":[0,1,0,5],
                     "contentDocumentIndex":{"index":[3],"value":[1]}},
            "layout":{"nodeIndex":[1,0,2], "bounds":[[0,0,10,10],[35,20,80,30],[12,0,80,30]]}
        }, {"frameId":4,"nodes":{"backendNodeId":[55],"nodeName":[0]},"layout":{"nodeIndex":[0],"bounds":[[0,0,9,9]]}}]})
    }

    fn layer(id: &str, backend: u64) -> Value {
        json!({"layerId":id, "backendNodeId":backend,"width":80,"height":30,"offsetX":0,"offsetY":0,
             "drawsContent":true,"paintCount":7,"debugLabel":"private-label"})
    }

    #[test]
    fn preserves_subframe_identity_and_matches_only_exact_owners() {
        let mut child = layer("3", 11);
        child["parentLayerId"] = json!("2");
        let (out, _) = map_canvas(
            &dom(),
            Some(&json!([layer("1", 12), layer("2", 11), child])),
            &[
                json!({"layerId":"2","clip":{"x":1.0,"y":2.0,"width":3.0,"height":4.0}}),
                json!({"layerId":"1","clip":{"x":0.0,"y":0.0,"width":9.0,"height":9.0}}),
            ],
        )
        .unwrap();
        assert_eq!(out["canvases"].as_array().unwrap().len(), 3);
        assert_eq!(out["canvases"][0]["layerIds"], json!(["2", "3"]));
        assert_eq!(out["canvases"][0]["documentIndex"], 0);
        assert_eq!(out["canvases"][0]["frameId"], "main-frame");
        assert_eq!(out["canvases"][1]["layerIds"], json!([]));
        assert_eq!(out["canvases"][2]["documentIndex"], 1);
        assert_eq!(out["canvases"][2]["frameId"], "child-frame");
        assert_eq!(out["canvases"][2]["layerIds"], json!([]));
        assert_eq!(out["documents"][1]["parentDocumentIndex"], 0);
        assert_eq!(out["documents"][1]["ownerBackendNodeId"], 14);
        assert_eq!(out["canvases"][2]["documentXYWH"], json!([0.0, 0.0, 9.0, 9.0]));
        assert_eq!(out["layers"][2]["parentLayerId"], "2");
        assert_eq!(out["painted"].as_array().unwrap().len(), 1);
        assert_eq!(out["painted"][0]["backendNodeId"], 11);
        assert_eq!(out["painted"][0]["clip"]["width"], 3.0);
        assert!(!out.to_string().contains("private-"));
    }

    #[test]
    fn command_summary_keeps_only_method_counts() {
        let summary = safe_command_counts(&[
            json!({"method":"fillRect","params":["private text", 1, 2]}),
            json!({"method":"drawImage","params":["private image bytes"]}),
            json!({"method":"privateExtension","params":["secret"]}),
            json!({"params":{"value":"untrusted"}}),
        ]);
        assert_eq!(summary["fillRect"], 1);
        assert_eq!(summary["drawImage"], 1);
        assert_eq!(summary["other"], 2);
        assert!(!summary.to_string().contains("private"));
        assert!(!summary.to_string().contains("secret"));
    }

    #[test]
    fn snapshot_wire_format_preserves_owners_and_releases_even_on_log_failure() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/devtools/page/ABC", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (tcp, _) = listener.accept().unwrap();
            tcp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut ws = tungstenite::accept(tcp).unwrap();
            let mut reply = |method: &str, params: Value, mut response: Value| {
                let req: Value = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
                assert_eq!(req["method"], method);
                assert_eq!(req["params"], params);
                response["id"] = req["id"].clone();
                ws.send(Message::Text(response.to_string().into())).unwrap();
            };
            let error = json!({"error":{"code":-32000,"message":"private failure"}});
            reply("LayerTree.makeSnapshot", json!({"layerId":"1"}), error.clone());
            for (layer, log) in [
                (
                    "2",
                    json!({"result":{"commandLog":[{"method":"drawRect","params":{"text":"private"}},{"method":"drawPaint"}]}}),
                ),
                ("3", error),
                ("4", json!({"result":{}})),
                ("5", json!({"result":{"commandLog":[]}})),
            ] {
                let snapshot = json!({"snapshotId":format!("snapshot-{layer}")});
                reply(
                    "LayerTree.makeSnapshot",
                    json!({"layerId":layer}),
                    json!({"result":snapshot}),
                );
                reply("LayerTree.snapshotCommandLog", snapshot.clone(), log);
                reply("LayerTree.releaseSnapshot", snapshot, json!({"result":{}}));
            }
        });
        let mut observer = Observer::connect(&url, Duration::from_secs(2)).unwrap();
        let mut out = json!({"canvases":[
            {"backendNodeId":11,"documentIndex":0,"layerIds":["1"]},
            {"backendNodeId":55,"documentIndex":1,"layerIds":["2","3","4","5"]}
        ]});
        observer.add_paint_commands(&mut out);
        server.join().unwrap();
        assert_eq!(
            out["paintCommands"],
            json!([
                {"layerId":"2","backendNodeId":55,"documentIndex":1,"commands":{"drawRect":1,"drawPaint":1}},
                {"layerId":"5","backendNodeId":55,"documentIndex":1,"commands":{}}
            ])
        );
        assert_eq!(out["paintCommandFailures"][0]["stage"], "snapshot");
        assert_eq!(out["paintCommandFailures"][1]["stage"], "log");
        assert_eq!(out["paintCommandFailures"][2]["stage"], "format");
        assert!(!out.to_string().contains("private"));
    }

    #[test]
    fn rejects_browser_targets_and_remote_or_ambiguous_urls() {
        for url in [
            "ws://127.0.0.1:9222/devtools/browser/abc",
            "ws://10.0.0.1:9222/devtools/page/abc",
            "ws://127.0.0.1:9222/devtools/page/../browser/abc",
            "ws://127.0.0.1:9222/devtools/page/X?secret",
        ] {
            assert!(page_address(url).is_err());
        }
    }

    #[test]
    fn stream_reuses_tree_and_expires_paints_and_removed_owners() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://{}/devtools/page/ABC", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (tcp, _) = listener.accept().unwrap();
            tcp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut ws = tungstenite::accept(tcp).unwrap();
            let mut count = 0;
            let tree = |layers: Value| json!({"method":"LayerTree.layerTreeDidChange","params":{"layers":layers}});
            let clip = json!({"method":"LayerTree.layerPainted","params":{"layerId":"7","clip":{"x":0,"y":0,"width":2,"height":2}}});
            while count < 4 {
                let req: Value = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
                let mut send = |v: Value| ws.send(Message::Text(v.to_string().into())).unwrap();
                let result = match req["method"].as_str().unwrap() {
                    "LayerTree.enable" if req["id"] == 1 => {
                        send(tree(json!([layer("7", 11)])));
                        send(clip.clone());
                        json!({})
                    }
                    "DOMSnapshot.captureSnapshot" => {
                        if count == 2 {
                            send(clip.clone());
                            send(tree(json!([layer("7", 55), layer("9", 11)])));
                        } else if count == 3 {
                            send(tree(Value::Null));
                        }
                        dom()
                    }
                    "Page.getLayoutMetrics" => {
                        count += 1;
                        json!({})
                    }
                    other => panic!("unexpected {other}"),
                };
                send(json!({"id":req["id"],"result":result}));
            }
        });
        let mut session = CanvasSession::connect(std::process::id(), &url).unwrap();
        session.diagnostics = false;
        let first = session.observe().unwrap();
        assert_eq!(first["painted"][0]["backendNodeId"], 11);
        assert!(first.get("layerDelta").is_none());
        let same = session.observe().unwrap();
        assert_eq!(same["layers"], first["layers"]);
        assert_eq!(same["painted"], json!([]));
        assert_eq!(same["layerDelta"], json!({"changed":[],"removed":[]}));
        let changed = session.observe().unwrap();
        assert_eq!(changed["painted"], json!([]));
        assert_eq!(changed["canvases"][2]["layerIds"], json!(["7"]));
        assert_eq!(changed["layerDelta"]["changed"], json!(["7", "9"]));
        let reset = session.observe().unwrap();
        assert_eq!(reset["layerStatus"], "not-composited");
        assert_eq!(reset["layerDelta"]["removed"], json!(["7", "9"]));
        server.join().unwrap();
    }

    #[test]
    fn handles_events_before_and_after_reply_and_clears_missing_layers() {
        for timing in ["before", "after", "reset", "silent"] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("ws://{}/devtools/page/ABC", listener.local_addr().unwrap());
            let server = std::thread::spawn(move || {
                let (tcp, _) = listener.accept().unwrap();
                tcp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                let mut ws = tungstenite::accept(tcp).unwrap();
                let event = json!({"method":"LayerTree.layerTreeDidChange","params":{"layers":[layer("7",11)]}});
                for method in [
                    "LayerTree.enable",
                    "DOMSnapshot.captureSnapshot",
                    "Page.getLayoutMetrics",
                ] {
                    let req: Value = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
                    assert_eq!(req["method"], method);
                    let mut send = |v: Value| ws.send(Message::Text(v.to_string().into())).unwrap();
                    if method == "LayerTree.enable" {
                        if matches!(timing, "before" | "reset") {
                            send(event.clone());
                        }
                        send(json!({"id":req["id"], "result":{}}));
                        if timing == "after" {
                            send(event.clone());
                        }
                    } else {
                        if timing == "reset" {
                            send(json!({"method":"LayerTree.layerTreeDidChange","params":{}}));
                        }
                        send(json!({"id":req["id"], "result":dom()}));
                    }
                }
            });
            let out = read_page(std::process::id(), &url).unwrap();
            server.join().unwrap();
            let status = match timing {
                "silent" => "no-event",
                "reset" => "not-composited",
                _ => "available",
            };
            assert_eq!(out["layerStatus"], status);
            assert_eq!(out["canvases"][0]["documentXYWH"][0], 35.0);
            assert_eq!(
                out["canvases"][0]["layerIds"],
                if status == "available" { json!(["7"]) } else { json!([]) }
            );
        }
    }
}
