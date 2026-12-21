//! Chromium supplies root-viewport content quads even for same-target subframes.
//! Do not add document offsets or guess the browser chrome / desktop origin.
use std::collections::HashMap;

use serde::Deserialize;
use serde_json::{Value, json};

use super::Observer;

type Rect = [f64; 4]; // left, top, right, bottom

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct Viewport {
    page_x: f64,
    page_y: f64,
    client_width: f64,
    client_height: f64,
    scale: f64,
    zoom: Option<f64>,
}

fn metrics(obs: &mut Observer) -> Result<Option<Viewport>, String> {
    let mut response = obs.call("Page.getLayoutMetrics", json!({}))?;
    Ok(serde_json::from_value(response["cssVisualViewport"].take()).ok())
}

fn content_rect(model: &Value) -> Option<Rect> {
    let [x, y, x1, y1, x2, y2, x3, y3] = serde_json::from_value::<[f64; 8]>(model["content"].clone()).ok()?;
    (x == x3 && x1 == x2 && y == y1 && y2 == y3 && x < x2 && y < y2).then_some([x, y, x2, y2])
}

fn visible_rect(
    canvas: &Value,
    docs: &[Value],
    viewport: Rect,
    mut lookup: impl FnMut(u64) -> Option<Rect>,
) -> Option<Rect> {
    let mut index = canvas["documentIndex"].as_u64()? as usize;
    let mut id = canvas["backendNodeId"].as_u64()?;
    let [mut l, mut t, mut r, mut b] = viewport;
    // Clip through every enclosing iframe, including wrappers with no canvas.
    for _ in 0..docs.len() {
        let [x, y, right, bottom] = lookup(id)?;
        l = l.max(x);
        t = t.max(y);
        r = r.min(right);
        b = b.min(bottom);
        if l >= r || t >= b {
            return None;
        }
        if index == 0 {
            return Some([l, t, r - l, b - t]);
        }
        let doc = docs.get(index)?;
        id = doc["ownerBackendNodeId"].as_u64()?;
        index = doc["parentDocumentIndex"].as_u64()? as usize;
    }
    None
}

pub(super) fn project(obs: &mut Observer, out: &mut Value) -> Result<(), String> {
    let canvases = out["canvases"].as_array().unwrap();
    if canvases.is_empty() {
        return Ok(());
    }
    let Some(view) = metrics(obs)? else { return Ok(()) };
    // Pinch zoom introduces a second viewport. Do not claim a mapping there.
    if view.scale != 1.0 || view.client_width <= 0.0 || view.client_height <= 0.0 {
        return Ok(());
    }
    let viewport = [0.0, 0.0, view.client_width, view.client_height];
    let docs = out["documents"].as_array().unwrap();
    let mut boxes = HashMap::new();
    let mut lookup = |id| {
        if boxes.len() >= 32 && !boxes.contains_key(&id) {
            return None;
        }
        *boxes.entry(id).or_insert_with(|| {
            let result = obs.call("DOM.getBoxModel", json!({"backendNodeId":id})).ok()?;
            content_rect(&result["model"])
        })
    };
    let projected: Vec<_> = canvases
        .iter()
        .take(16)
        .map(|c| visible_rect(c, docs, viewport, &mut lookup))
        .collect();
    if metrics(obs)?.as_ref() != Some(&view) {
        return Ok(());
    }
    out["viewportCSS"] = json!({"pageX":view.page_x,"pageY":view.page_y,"width":view.client_width,"height":view.client_height,"zoom":view.zoom});
    for (canvas, rect) in out["canvases"].as_array_mut().unwrap().iter_mut().zip(projected) {
        if let Some(rect) = rect {
            canvas["viewportXYWH"] = json!(rect);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_rotations_and_clips_root_quads_through_all_owners() {
        assert_eq!(
            content_rect(&json!({"content":[1,2,3,2,3,4,1,4]})),
            Some([1., 2., 3., 4.])
        );
        assert_eq!(content_rect(&json!({"content":[1,2,3,1,4,3,2,4]})), None);
        let docs = [
            json!({}),
            json!({"parentDocumentIndex":0,"ownerBackendNodeId":1}),
            json!({"parentDocumentIndex":1,"ownerBackendNodeId":2}),
        ];
        let canvas = json!({"documentIndex":2,"backendNodeId":3});
        let viewport = [0., 0., 90., 60.];
        let rect = visible_rect(&canvas, &docs, viewport, |id| match id {
            1 => Some([0., 15., 110., 70.]),
            2 => Some([5., 10., 100., 55.]),
            3 => Some([-10., -10., 100., 80.]),
            _ => None,
        });
        assert_eq!(rect, Some([5., 15., 85., 40.]));
        assert_eq!(
            visible_rect(&canvas, &docs, viewport, |id| (id != 1).then_some(viewport)),
            None
        );
    }
}
