use crate::computer::{capture_png, image_result};
use crate::{
    ocr,
    pointer::{Mouse, Screen},
    session::{Target, helper},
    windows::{Hypr, Window},
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

#[derive(Deserialize, PartialEq)]
struct Monitor {
    id: i64,
    name: String,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    transform: u32,
    scale: f64,
}

impl Monitor {
    fn size(&self) -> Result<[u32; 2]> {
        ensure!(
            self.scale.is_finite() && self.scale > 0.0 && self.transform < 8,
            "Invalid monitor geometry"
        );
        let mut axes = [self.width, self.height];
        if self.transform % 2 == 1 {
            axes.swap(0, 1);
        }
        let logical = axes.map(|n| (f64::from(n) / self.scale).round() as u32);
        ensure!(
            logical.iter().all(|n| (1..=65535).contains(n)),
            "Unsupported monitor dimensions"
        );
        Ok(logical)
    }
}

fn monitor(hypr: &Hypr, id: i64) -> Result<Monitor> {
    hypr.query::<Vec<Monitor>>("monitors")?
        .into_iter()
        .find(|m| m.id == id)
        .context("Missing window monitor")
}

pub(crate) fn check_target(hypr: &Hypr, window: &Window) -> Result<()> {
    let active: Value = hypr.query("activewindow")?;
    ensure!(
        active["address"] == window.id
            && active["pid"] == window.pid
            && active["stableId"] == json!(window.stable_id)
            && active["at"] == json!(window.at)
            && active["size"] == json!(window.size)
            && active["monitor"] == window.monitor
            && serde_json::from_value::<crate::windows::Workspace>(active["workspace"].clone())?
                == window.workspace,
        "Target window moved, resized, or lost focus"
    );
    Ok(())
}

#[derive(Default, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Fallback {
    #[default]
    Text,
    Image,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Region {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Region {
    fn near(window: &Window, anchor: Option<[i64; 2]>) -> Self {
        let [x, y] = anchor.unwrap_or(window.at.map(i64::from));
        Self {
            x: (x - i64::from(window.at[0]) - 100).max(0) as u32,
            y: (y - i64::from(window.at[1]) - 24).max(0) as u32,
            width: 400,
            height: 144,
        }
    }

    fn clipped(self, window: &Window, monitor: &Monitor) -> Result<([i64; 2], [u32; 2])> {
        ensure!(
            (1..=1024).contains(&self.width) && (1..=768).contains(&self.height),
            "Crop must be 1–1024 by 1–768 logical pixels"
        );
        let origin = window.at.map(i64::from);
        let pos = [self.x, self.y];
        let size = [self.width, self.height];
        let mon_origin = [i64::from(monitor.x), i64::from(monitor.y)];
        let mon_size = monitor.size()?;
        let mut start = [0; 2];
        let mut extent = [0; 2];
        for i in 0..2 {
            let coord = origin[i] + i64::from(pos[i]);
            start[i] = coord.max(mon_origin[i]);
            let end = (coord + i64::from(size[i]))
                .min(origin[i] + i64::from(window.size[i]))
                .min(mon_origin[i] + i64::from(mon_size[i]));
            ensure!(
                end > start[i],
                "Crop is outside the visible part of the target window"
            );
            extent[i] = (end - start[i]) as u32;
        }
        Ok((start, extent))
    }
}

struct View {
    hypr: Hypr,
    window: Window,
    output: Monitor,
    socket: PathBuf,
}

impl View {
    fn open(target: &Target, id: &str, focus: bool) -> Result<Self> {
        let hypr = Hypr::for_target(target)?;
        let clients = hypr.clients()?;
        let mut window = crate::windows::window(&clients, id)?.clone();
        if focus && hypr.query::<Value>("activewindow")?["address"] != id {
            let focused = hypr.focus(id)?.0;
            ensure!(
                focused.stable_id == window.stable_id && focused.pid == window.pid,
                "Target changed before focus"
            );
            window = focused;
        }
        let output = monitor(&hypr, window.monitor)?;
        let view = Self {
            hypr,
            window,
            output,
            socket: target.socket()?,
        };
        view.check()?;
        Ok(view)
    }
    fn check(&self) -> Result<()> {
        check_target(&self.hypr, &self.window)?;
        ensure!(
            self.output == monitor(&self.hypr, self.window.monitor)?,
            "Monitor layout changed"
        );
        Ok(())
    }
    fn geometry(&self, region: Region) -> Result<(String, [i64; 4])> {
        let ([x, y], [w, h]) = region.clipped(&self.window, &self.output)?;
        Ok((
            format!("{x},{y} {w}x{h}"),
            [
                x - i64::from(self.window.at[0]),
                y - i64::from(self.window.at[1]),
                w.into(),
                h.into(),
            ],
        ))
    }
    fn image(&self, region: Region) -> Result<(Value, Value)> {
        let (geometry, rect) = self.geometry(region)?;
        self.check()?;
        let (size, image) =
            capture_png(helper("grim", &self.socket).args(["-s", "1", "-g", &geometry, "-"]))?;
        ensure!(
            size.map(i64::from) == [rect[2], rect[3]],
            "Unexpected crop dimensions"
        );
        self.check()?;
        Ok((json!(rect), image))
    }
    fn wait_for(&self, region: Region, expected: &str) -> Result<String> {
        let (geometry, _) = self.geometry(region)?;
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            self.check()?;
            let remaining = deadline.saturating_duration_since(Instant::now());
            ensure!(
                !remaining.is_zero(),
                "Expected text {expected:?} was not observed within four seconds"
            );
            let observed = ocr::observe_text(&self.socket, &geometry, expected, remaining)?;
            self.check()?;
            if let Some(line) = observed {
                return Ok(line);
            }
            thread::sleep(
                Duration::from_millis(120).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
    }
}

fn response(mut info: Value, error: bool, crop: Option<(&View, Region)>) -> Value {
    let mut blocks = Vec::new();
    if let Some((view, region)) = crop {
        match view.image(region) {
            Ok((rect, image)) => {
                info["region"] = rect;
                blocks.push(image);
            }
            Err(e) => info["image_skipped"] = json!(format!("{e:#}")),
        }
    }
    blocks.insert(0, json!({"type":"text","text":info.to_string()}));
    let mut result = json!({"isError":error});
    result["content"] = Value::Array(blocks);
    result
}

pub fn capture_region(target: &Target, id: &str, region: Region) -> Result<Value> {
    let view = View::open(target, id, false)?;
    let (rect, image) = view.image(region)?;
    let info = json!({"window_id":id,"output":view.output.name,"region":rect});
    Ok(image_result(info.to_string(), image))
}

pub fn at_point(
    target: &mut Target,
    id: &str,
    point: [u32; 2],
    status: &str,
    send: impl FnOnce(&Mouse) -> Result<()>,
) -> Result<Value> {
    let view = View::open(target, id, true)?;
    let region = Region {
        x: point[0],
        y: point[1],
        width: 1,
        height: 1,
    };
    let (global, _) = region.clipped(&view.window, &view.output)?;
    let pos = [
        (global[0] - i64::from(view.output.x)) as u32,
        (global[1] - i64::from(view.output.y)) as u32,
    ];
    target.output = Some(view.output.name.clone());
    let mut screen = Screen::connect(&view.socket, Some(&view.output.name))?;
    let mouse = screen.pointer(view.output.size()?)?;
    view.check()?;
    mouse.move_to(pos)?;
    view.check()?;
    send(&mouse)?;
    Ok(response(
        json!({"window_id":id,"status":status,"point":point}),
        false,
        None,
    ))
}

pub fn verify_text(
    target: &Target,
    id: &str,
    region: Region,
    expected: &str,
    fallback: Fallback,
) -> Result<Value> {
    ensure!(
        !expected.is_empty() && expected.len() <= 512 && !expected.contains(['\r', '\n']),
        "Expected a single line of up to 512 bytes"
    );
    let view = View::open(target, id, false)?;
    let (geometry, rect) = view.geometry(region)?;
    let mut info = json!({"window_id":id,"region":rect,"status":"unverified"});
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        view.check()?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match ocr::read_field(&view.socket, &geometry, remaining) {
            Ok(observed) => {
                view.check()?;
                if observed == expected {
                    info["status"] = json!("verified");
                    info["observed_text"] = json!(observed);
                    return Ok(response(info, false, None));
                }
                info["observed_text"] = json!(observed);
            }
            Err(err) => {
                info["reason"] = json!(format!("{err:#}"));
                break;
            }
        }
        thread::sleep(
            Duration::from_millis(100).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
    Ok(response(
        info,
        true,
        (fallback == Fallback::Image).then_some((&view, region)),
    ))
}

pub fn click(
    target: &mut Target,
    id: &str,
    label: &str,
    expected: Option<&str>,
    fallback: Fallback,
) -> Result<Value> {
    ensure!(
        !label.trim().is_empty() && label.len() <= 512,
        "Expected a nonempty label of at most 512 bytes"
    );
    if let Some(s) = expected {
        ensure!(
            s.chars().any(char::is_alphanumeric) && s.len() <= 512,
            "Invalid expect_text"
        );
    }
    let view = match View::open(target, id, true) {
        Ok(view) => view,
        Err(e) => {
            return Ok(response(
                json!({"window_id":id,"status":"no_click","reason":format!("{e:#}")}),
                true,
                None,
            ));
        }
    };
    target.output = Some(view.output.name.clone());
    let mut anchor = None;
    let mut status = "no_click";
    let mut info =
        json!({"window_id":id,"output":view.output.name,"workspace":view.window.workspace});
    let attempt = (|| -> Result<()> {
        let (mouse, point, bounds) = prepare(&view, label, &mut anchor)?;
        // From this point a failed Wayland roundtrip can mean a partial dispatch.
        status = "dispatch_uncertain";
        mouse.click(0x110, 1)?;
        drop(mouse);
        info["clicked"] = json!(label);
        info["output_logical_point"] = json!(point);
        info["ocr_word_bounds"] = json!(bounds);
        status = "click_sent";
        if let Some(text) = expected {
            info["expect_text"] = json!(text);
            status = "click_sent_unverified";
            info["observed_text"] = json!(view.wait_for(Region::near(&view.window, anchor), text)?);
            status = "verified";
        }
        Ok(())
    })();
    info["status"] = json!(status);
    let error = attempt.is_err();
    if let Err(e) = attempt {
        info["reason"] = json!(format!("{e:#}"));
    }
    let crop =
        (error && fallback == Fallback::Image).then(|| (&view, Region::near(&view.window, anchor)));
    Ok(response(info, error, crop))
}

fn prepare(
    view: &View,
    label: &str,
    anchor: &mut Option<[i64; 2]>,
) -> Result<(Mouse, [u32; 2], [u32; 4])> {
    let hypr = &view.hypr;
    let window = &view.window;
    let screen_info = &view.output;
    let output = &screen_info.name;
    let dimensions = screen_info.size()?;
    let socket = view.socket.as_path();
    let hit = ocr::locate(&ocr::window_tsv(window, socket)?, label)?;
    let [x, y, w, h] = hit.bounds;
    let ratios = [
        f64::from(window.size[0]) / f64::from(hit.page[0]),
        f64::from(window.size[1]) / f64::from(hit.page[1]),
    ];
    // The toplevel image is in buffer pixels; the compositor places windows in logical units.
    let center = [
        f64::from(x) + f64::from(w) / 2.0,
        f64::from(y) + f64::from(h) / 2.0,
    ];
    let global: [i64; 2] =
        std::array::from_fn(|i| i64::from(window.at[i]) + (center[i] * ratios[i]).floor() as i64);
    *anchor = Some(global);
    let origin = [i64::from(screen_info.x), i64::from(screen_info.y)];
    let local: [i64; 2] = std::array::from_fn(|i| global[i] - origin[i]);
    ensure!(
        (0..2).all(|i| local[i] >= 0 && local[i] < i64::from(dimensions[i])),
        "Label is outside the selected output"
    );
    // Confirm the word is actually visible under the intended pointer, including popups/overlays.
    let half = [
        (f64::from(w) * ratios[0] / 2.0).ceil() as i64 + 4,
        (f64::from(h) * ratios[1] / 2.0).ceil() as i64 + 4,
    ];
    let start: [i64; 2] = std::array::from_fn(|i| (global[i] - half[i]).max(origin[i]));
    let extent: [i64; 2] = std::array::from_fn(|i| {
        (global[i] + half[i] + 1).min(origin[i] + i64::from(dimensions[i])) - start[i]
    });
    let geometry = format!("{},{} {}x{}", start[0], start[1], extent[0], extent[1]);
    check_target(hypr, window)?;
    let visible = ocr::locate(&ocr::visible_line(socket, &geometry)?, label)
        .context("Could not confirm the visible label at the intended click position")?;
    let [vx, vy, vw, vh] = visible.bounds;
    for (i, (from, length)) in [(vx, vw), (vy, vh)].into_iter().enumerate() {
        let at = (global[i] - start[i]) as f64 * f64::from(visible.page[i]) / extent[i] as f64;
        ensure!(
            at >= f64::from(from) && at < f64::from(from + length),
            "Visible label moved away from click position"
        );
    }
    let mut screen = Screen::connect(socket, Some(output))?;
    let point = local.map(|n| n as u32);
    let mouse = screen.pointer(dimensions)?;
    ensure!(
        *screen_info == monitor(hypr, window.monitor)?,
        "Monitor layout changed before click"
    );
    check_target(hypr, window)?;
    mouse.move_to(point)?;
    check_target(hypr, window)?;
    Ok((mouse, point, hit.bounds))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn crop_intersects_requested_box_window_and_scaled_monitor() {
        let window:Window=serde_json::from_value(json!({"address":"0x1","class":"app","title":"test","pid":7,"workspace":{"id":1,"name":"1"},"monitor":1,"at":[-40,32],"size":[100,80],"mapped":true,"hidden":false,"xwayland":false})).unwrap();
        let monitor = Monitor {
            id: 1,
            name: "test".into(),
            x: 0,
            y: 0,
            width: 100,
            height: 120,
            transform: 0,
            scale: 2.0,
        };
        let region = Region {
            x: 0,
            y: 0,
            width: 400,
            height: 144,
        };
        assert_eq!(
            region.clipped(&window, &monitor).unwrap(),
            ([0, 32], [50, 28])
        );
        assert!(
            Region { x: 100, ..region }
                .clipped(&window, &monitor)
                .is_err()
        );
        assert!(
            Region { width: 0, ..region }
                .clipped(&window, &monitor)
                .is_err()
        );
    }
}
