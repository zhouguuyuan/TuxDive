use super::*;
use x11rb::protocol::xproto::Rectangle;

const OWNER: TargetBinding = TargetBinding { pid: 42, start_time: 7 };

fn fixture(width: u32, height: u32) -> (Layer, CapturePlan) {
    let window = X11Window {
        id: 1,
        frame: 2,
        pid: Some(42),
        rect: [100, 100, width as i32, height as i32],
        offset: [4, 18],
        viewable: true,
        hidden: false,
    };
    let plan = CapturePlan {
        region: [92., 92., f64::from(width + 16), f64::from(height + 16)],
        keep: Some(vec![window.rect.map(f64::from)]),
        windows: Some(1),
    };
    let stride = width as usize * 4 + 8;
    let raw = RawFrame {
        width,
        height,
        stride,
        format: PixelFormat::BGRX,
        data: (0..stride * height as usize - 8)
            .map(|i| (i * 73 + (i >> 5) * 17 + (i >> 13)) as u8)
            .collect(),
    };
    (
        Layer {
            window,
            raw,
            offset: [8, 8],
            clip: [8, 8, width.into(), height.into()],
        },
        plan,
    )
}

#[test]
fn patch_matches_black_border_composition_and_rejects_stale_state() {
    let (mut layer, mut plan) = fixture(123, 75);
    for cap in [1920, 70, 47, 35, 28] {
        let mut cache = None;
        let check = |slot: &mut Option<Cache>, l: &Layer, owner| {
            let fresh = compose(std::slice::from_ref(l), [139, 91]).unwrap().fit_width(cap);
            let frame = encode(slot, vec![l.clone()], &plan, owner, cap).unwrap();
            assert_eq!(frame.owner, Some(owner));
            assert_eq!(frame.jpeg, fresh.jpeg(pixels::JPEG_QUALITY).unwrap());
            assert_eq!(slot.as_ref().unwrap().output, fresh);
        };
        check(&mut cache, &layer, OWNER);
        let ptr = cache.as_ref().unwrap().output.rgb.as_ptr();
        for (x, y, width, height) in [(0, 0, 1, 75), (49, 21, 11, 15), (120, 74, 3, 1)] {
            cache.as_mut().unwrap().record(Rectangle {
                x: x + 4,
                y: y + 18,
                width,
                height,
            });
            let area = Damage::new(x.into(), y.into(), width.into(), height.into()).unwrap();
            for span in area.spans(layer.raw.stride, 4) {
                layer.raw.data[span].fill(0);
            }
            check(&mut cache, &layer, OWNER);
            assert_eq!(cache.as_ref().unwrap().output.rgb.as_ptr(), ptr);
        }
        cache.as_mut().unwrap().record(Rectangle {
            x: 4,
            y: 18,
            width: 1,
            height: 1,
        });
        layer.raw.data[73 * layer.raw.stride + 120] ^= 255;
        check(&mut cache, &layer, OWNER);
        layer.raw.data[17] ^= 255;
        check(&mut cache, &layer, OWNER);
        let old = cache.as_ref().unwrap();
        let other = TargetBinding { start_time: 9, ..OWNER };
        assert!(!old.matches(&layer, plan.region, cap, other));
        assert!(!old.matches(&layer, plan.region, cap + 1, OWNER));
        let mut changed = layer.clone();
        changed.window.frame += 1;
        assert!(!old.matches(&changed, plan.region, cap, OWNER));
        check(&mut cache, &layer, other);
        encode(&mut cache, vec![layer.clone(), layer.clone()], &plan, other, cap).unwrap();
        assert!(cache.is_none());
    }
    plan.keep.as_mut().unwrap()[0][2] = 12.;
    layer.clip[2] = 12;
    let mut cache = None;
    encode(&mut cache, vec![layer], &plan, OWNER, 70).unwrap();
    assert!(cache.is_none());
    assert!(encode(&mut cache, vec![], &plan, OWNER, 70).is_err());
}

#[test]
#[ignore = "requires an isolated 24-bit Xvfb server"]
fn xvfb_damage() {
    use crate::x11::{ProcProbe, X11, X11Capture};
    use freefall_client_core::{backend::Capture, privacy::ProcessProbe};
    use x11rb::{connection::Connection, protocol::xproto::*, wrapper::ConnectionExt as _};
    assert_eq!(std::env::var("FREEFALL_LINUX_E2E").as_deref(), Ok("1"));
    let app = X11::connect().unwrap();
    let c = &app.conn;
    let pid = std::process::id();
    let target = TargetBinding {
        pid,
        start_time: ProcProbe.start_time(pid).unwrap(),
    };
    let id = c.generate_id().unwrap();
    c.create_window(
        0,
        id,
        app.root,
        100,
        100,
        400,
        240,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new(),
    )
    .unwrap()
    .check()
    .unwrap();
    c.change_property32(PropMode::REPLACE, id, app.atoms.wm_pid, AtomEnum::CARDINAL, &[pid])
        .unwrap()
        .check()
        .unwrap();
    let gc = c.generate_id().unwrap();
    c.create_gc(gc, id, &CreateGCAux::new().foreground(0x0077ff))
        .unwrap()
        .check()
        .unwrap();
    c.map_window(id).unwrap().check().unwrap();
    let mut capture = X11Capture::new(X11::connect().unwrap(), Some(target)).unwrap();
    assert!(capture.parts.is_some());
    capture.windows();
    let fill = |x, y, width, height| {
        c.poly_fill_rectangle(id, gc, &[Rectangle { x, y, width, height }])
            .unwrap()
            .check()
            .unwrap()
    };
    fill(0, 0, 400, 240);
    let plan = CapturePlan {
        region: [92., 92., 416., 256.],
        keep: Some(vec![[100., 100., 400., 240.]]),
        windows: Some(1),
    };
    let first = capture.grab(1, &plan).unwrap();
    let ptr = capture.cache.borrow().as_ref().unwrap().output.rgb.as_ptr();
    c.change_gc(gc, &ChangeGCAux::new().foreground(0xef1100))
        .unwrap()
        .check()
        .unwrap();
    fill(31, 0, 6, 120);
    capture.windows();
    fill(33, 120, 7, 120);
    capture.windows();
    assert_eq!(
        capture.cache.borrow().as_ref().unwrap().pending,
        Damage::new(31, 0, 9, 240)
    );
    let patched = capture.grab(1, &plan).unwrap();
    assert_ne!(first.jpeg, patched.jpeg);
    assert_eq!(capture.cache.borrow().as_ref().unwrap().output.rgb.as_ptr(), ptr);
    let repeat = capture.grab(1, &plan).unwrap();
    assert_eq!(repeat.jpeg, patched.jpeg);
    let (full, _) = capture.grab_canvas(1, &plan).unwrap();
    assert_eq!(patched.jpeg, full.jpeg(pixels::JPEG_QUALITY).unwrap());
    capture.grab(1, &plan).unwrap();
    c.unmap_window(id).unwrap().check().unwrap();
    capture.windows();
    assert!(capture.cache.borrow().is_none());
    assert!(capture.grab(1, &plan).is_err());
}

#[test]
#[ignore = "release: compare private composition and JPEG from owned X11 images"]
fn rectangle_cost() {
    let (a, plan) = fixture(1920, 1080);
    for edit in [true, false] {
        let mut b = a.clone();
        let area = Damage::new(901, 0, 12, 1080).unwrap();
        if edit {
            for span in area.spans(b.raw.stride, 4) {
                b.raw.data[span].fill(0);
            }
        }
        let mut cache = None;
        encode(&mut cache, vec![a.clone()], &plan, OWNER, 1280).unwrap();
        let mut toggle = [false; 2];
        pixels::compare_cost(
            if edit { "X11 12px column" } else { "X11 repeat" },
            ["full", "cached"],
            |reuse| {
                let t = &mut toggle[reuse as usize];
                *t = !*t;
                let layer = if *t { b.clone() } else { a.clone() };
                if reuse {
                    if edit {
                        cache.as_mut().unwrap().pending = Some(area);
                    }
                    encode(&mut cache, vec![layer], &plan, OWNER, 1280).unwrap().jpeg
                } else {
                    compose(&[layer], [1936, 1096])
                        .unwrap()
                        .fit_width(1280)
                        .jpeg(pixels::JPEG_QUALITY)
                        .unwrap()
                }
            },
        );
    }
}
