use crate::{
    accessibility, ocr,
    pointer::Screen,
    session::{Target, helper},
    windows::{self, Hypr},
};
use anyhow::{Context, Result, bail, ensure};
use base64::{engine::general_purpose::STANDARD, write::EncoderWriter};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Read, Write},
    os::unix::fs::MetadataExt,
    path::PathBuf,
    process::{Command, Output, Stdio},
};
use wayland_client::protocol::wl_pointer::Axis;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    ListWindows {},
    CaptureWindowRegion {
        window_id: String,
        region: crate::label::Region,
    },
    ReadWindowRows {
        window_id: String,
        layout: crate::rows::Layout,
        #[serde(default)]
        fallback: crate::label::Fallback,
    },
    VerifyWindowText {
        window_id: String,
        region: crate::label::Region,
        expected: String,
        #[serde(default)]
        fallback: crate::label::Fallback,
    },
    ClickLabel {
        window_id: String,
        label: String,
        expect_text: Option<String>,
        #[serde(default)]
        fallback: crate::label::Fallback,
    },
    DescribeWindow {
        window_id: String,
        #[serde(default)]
        ocr: bool,
    },
    FocusWindow {
        window_id: String,
    },
    InspectWindow {
        window_id: String,
        max_nodes: Option<usize>,
    },
    Screenshot {},
    Move {
        x: u32,
        y: u32,
    },
    Click {
        window_id: Option<String>,
        x: u32,
        y: u32,
        button: Option<Button>,
        count: Option<u8>,
    },
    Drag {
        x: u32,
        y: u32,
        to_x: u32,
        to_y: u32,
    },
    Scroll {
        window_id: Option<String>,
        x: u32,
        y: u32,
        direction: Direction,
        steps: u8,
    },
    TypeText {
        window_id: Option<String>,
        text: String,
    },
    PressKey {
        window_id: Option<String>,
        key: String,
        modifiers: Option<Vec<String>>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Button {
    Left,
    Right,
    Middle,
}
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Direction {
    Up,
    Down,
    Left,
    Right,
}

impl Direction {
    fn delta(self, steps: u8) -> (Axis, i32) {
        let steps = i32::from(steps);
        match self {
            Self::Up => (Axis::VerticalScroll, -steps),
            Self::Down => (Axis::VerticalScroll, steps),
            Self::Left => (Axis::HorizontalScroll, -steps),
            Self::Right => (Axis::HorizontalScroll, steps),
        }
    }
}

impl Button {
    fn code(self) -> u32 {
        match self {
            Self::Left => 0x110,
            Self::Right => 0x111,
            Self::Middle => 0x112,
        }
    }
}

pub fn tools() -> Vec<Value> {
    let coordinate = json!({"type":"integer","minimum":0});
    let xy = json!({"x":coordinate,"y":coordinate});
    let mut list = Vec::new();
    let mut add = |name, desc, props: Value, required: &[&str]| {
        list.push(json!({"name":name,"description":desc,"inputSchema":{"type":"object","properties":props,"required":required,"additionalProperties":false}}));
    };
    let window_id = json!({"type":"string","pattern":"^0x[0-9a-fA-F]{1,16}$","description":"Hyprland window_id from list_windows"});
    add(
        "list_windows",
        "List mapped apps on all workspaces and monitors, including named and special workspaces.",
        json!({}),
        &[],
    );
    add(
        "describe_window",
        "Describe a window using compositor metadata and a compact accessibility summary. Set ocr=true only when the user asks for local text recognition. Returns text only.",
        json!({"window_id":window_id,"ocr":{"type":"boolean","default":false}}),
        &["window_id"],
    );
    add(
        "click_label",
        "Focus and click a unique OCR label once. Optional expect_text polls for visible text near the interaction. Only explicit image fallback returns a crop on failure.",
        json!({"window_id":window_id,"label":{"type":"string","minLength":1,"maxLength":512},"expect_text":{"type":"string","minLength":1,"maxLength":512},"fallback":{"type":"string","enum":["text","image"],"default":"text"}}),
        &["window_id", "label"],
    );
    let column = json!({"type":"object","additionalProperties":false,"required":["x","width"],"properties":{"x":coordinate,"width":{"type":"integer","minimum":4,"maximum":2048}}});
    add(
        "read_window_rows",
        "Read visible fixed-height label and value columns by local OCR from one window image. Geometry is in capture pixels. Supply check for a second column expected to show identical values. Returns ordered text rows; only an explicit image fallback can return a crop on verification failure.",
        json!({"window_id":window_id,"layout":{"type":"object","additionalProperties":false,"required":["top","row_height","row_count","labels","values"],"properties":{"top":coordinate,"row_height":{"type":"integer","minimum":8,"maximum":256},"row_count":{"type":"integer","minimum":1,"maximum":64},"labels":column,"values":column,"check":column}},"fallback":{"type":"string","enum":["text","image"],"default":"text"}}),
        &["window_id", "layout"],
    );
    let region = json!({"type":"object","additionalProperties":false,"required":["x","y","width","height"],"properties":{"x":coordinate,"y":coordinate,"width":{"type":"integer","minimum":1,"maximum":1024},"height":{"type":"integer","minimum":1,"maximum":768}}});
    add(
        "capture_window_region",
        "Capture a visible region of the already focused window. Region coordinates are window-relative logical pixels. Returns a clipped PNG.",
        json!({"window_id":window_id,"region":region}),
        &["window_id", "region"],
    );
    add(
        "verify_window_text",
        "Read one field of the already focused window with local OCR. Match the complete line including case and punctuation. Only explicit image fallback returns a crop on failure.",
        json!({"window_id":window_id,"region":region,"expected":{"type":"string","minLength":1,"maxLength":512},"fallback":{"type":"string","enum":["text","image"],"default":"text"}}),
        &["window_id", "region", "expected"],
    );
    add(
        "focus_window",
        "Go to the window's workspace and focus it. Subsequent screenshots follow its monitor.",
        json!({"window_id":window_id}),
        &["window_id"],
    );
    add(
        "inspect_window",
        "Read the selected window's AT-SPI roles, accessible names, states and parent links without focusing it.",
        json!({"window_id":window_id,"max_nodes":{"type":"integer","minimum":1,"maximum":accessibility::MAX_NODES,"default":accessibility::DEFAULT_NODES}}),
        &["window_id"],
    );
    add(
        "screenshot",
        "Observe the selected output. Use returned PNG pixels for subsequent coordinates.",
        json!({}),
        &[],
    );
    add(
        "move",
        "Move the cursor to a screenshot pixel.",
        xy.clone(),
        &["x", "y"],
    );
    let mut click = xy.clone();
    click["window_id"] = window_id.clone();
    click["button"] = json!({"type":"string","enum":["left","right","middle"],"default":"left"});
    click["count"] = json!({"type":"integer","minimum":1,"maximum":2,"default":1});
    add(
        "click",
        "Click a screenshot pixel, or supply window_id to focus the window and click a window-relative logical pixel.",
        click,
        &["x", "y"],
    );
    let mut drag = xy.clone();
    drag["to_x"] = coordinate.clone();
    drag["to_y"] = coordinate;
    add(
        "drag",
        "Drag the left button from (x,y) to (to_x,to_y).",
        drag,
        &["x", "y", "to_x", "to_y"],
    );
    let mut scroll = xy;
    scroll["window_id"] = window_id.clone();
    scroll["direction"] = json!({"type":"string","enum":["up","down","left","right"]});
    scroll["steps"] = json!({"type":"integer","minimum":1,"maximum":32});
    add(
        "scroll",
        "Scroll at a screenshot pixel, or supply window_id to scroll at a window-relative logical pixel without a screenshot.",
        scroll,
        &["x", "y", "direction", "steps"],
    );
    add(
        "type_text",
        "Type text through X11 or wtype. Supply window_id to focus and type without a screenshot.",
        json!({"window_id":window_id,"text":{"type":"string","maxLength":4096}}),
        &["text"],
    );
    add(
        "press_key",
        "Press an XKB keysym with optional modifiers. Supply window_id to focus and send without a screenshot.",
        json!({"window_id":window_id,"key":{"type":"string","pattern":"^[A-Za-z0-9_]{1,64}$"},"modifiers":{"type":"array","uniqueItems":true,"maxItems":5,"items":{"type":"string","enum":["ctrl","alt","shift","logo","altgr"]}}}),
        &["key"],
    );
    list
}

fn text_result(value: Value) -> Result<Value> {
    Ok(json!({"content":[{"type":"text","text":serde_json::to_string(&value)?}]}))
}

pub(crate) fn encode_png(mut pixels: impl Read) -> Result<([u32; 2], Value)> {
    let mut header = [0u8; 24];
    pixels
        .read_exact(&mut header)
        .context("Incomplete PNG header from grim")?;
    ensure!(
        header.starts_with(b"\x89PNG\r\n\x1a\n") && &header[12..16] == b"IHDR",
        "grim returned an invalid PNG"
    );
    let size = [
        u32::from_be_bytes(header[16..20].try_into()?),
        u32::from_be_bytes(header[20..24].try_into()?),
    ];
    ensure!(
        size.iter().all(|n| (1..=65535).contains(n)),
        "Unsupported screenshot dimensions"
    );
    let mut encoded = EncoderWriter::new(Vec::new(), &STANDARD);
    encoded.write_all(&header)?;
    io::copy(&mut pixels, &mut encoded)?;
    let mut block = json!({"type":"image","mimeType":"image/png"});
    block["data"] = Value::String(String::from_utf8(encoded.finish()?)?);
    Ok((size, block))
}

pub(crate) fn capture_png(command: &mut Command) -> Result<([u32; 2], Value)> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let pixels = child.stdout.take().expect("grim stdout is piped");
    // Drain stderr concurrently. Even a malformed or truncated frame must close
    // the pixel pipe and reap grim before returning to the MCP client.
    std::thread::scope(|scope| {
        let wait = scope.spawn(move || child.wait_with_output());
        let image = encode_png(pixels);
        let output = wait
            .join()
            .map_err(|_| anyhow::anyhow!("grim wait thread panicked"))??;
        checked(output, "grim")?;
        image
    })
}

pub(crate) fn image_result(text: String, image: Value) -> Value {
    let mut result = json!({});
    result["content"] = Value::Array(vec![json!({"type":"text","text":text}), image]);
    result
}

fn checked(output: Output, program: &str) -> Result<Vec<u8>> {
    ensure!(
        output.status.success(),
        "{program} failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output.stdout)
}

struct Frame {
    screen: Screen,
    socket: PathBuf,
    inode: u64,
    size: [u32; 2],
}

pub struct Computer {
    target: Target,
    frame: Option<Frame>,
}

impl Computer {
    pub fn new(target: Target) -> Self {
        Self {
            target,
            frame: None,
        }
    }

    fn capture(&mut self) -> Result<Value> {
        self.frame = None;
        let socket = self.target.socket()?;
        let inode = fs::metadata(&socket)?.ino();
        let mut screen = Screen::connect(&socket, self.target.output.as_deref())?;
        let (size, image) =
            capture_png(helper("grim", &socket).args(["-c", "-s", "1", "-o", screen.name(), "-"]))?;
        screen.check()?;
        let text = format!(
            "{} — {} × {} pixels. Origin is the top left.",
            screen.name(),
            size[0],
            size[1]
        );
        self.frame = Some(Frame {
            screen,
            socket,
            inode,
            size,
        });
        Ok(image_result(text, image))
    }

    fn controls(
        &self,
        hypr: &Hypr,
        clients: &[windows::Window],
        window: &windows::Window,
        limit: usize,
    ) -> Result<Value> {
        let siblings: Vec<_> = clients
            .iter()
            .filter(|w| w.mapped && w.pid == window.pid)
            .collect();
        ensure!(
            siblings.iter().filter(|w| w.title == window.title).count() == 1,
            "Multiple windows share this process and title. AT-SPI cannot identify the requested window uniquely"
        );
        let bus = if self.target.current {
            None
        } else {
            Some(
                fs::read_to_string(hypr.runtime.join("session-bus")).context(
                    "Restart the nested desktop to initialize its accessibility session",
                )?,
            )
        };
        accessibility::inspect(window, siblings.len(), bus, limit)
    }

    fn observe_window(
        &self,
        id: &str,
        inspection_limit: Option<usize>,
        recognize: bool,
    ) -> Result<Value> {
        let hypr = Hypr::for_target(&self.target)?;
        let clients = hypr.clients()?;
        let window = windows::window(&clients, id)?;
        let result = if let Some(limit) = inspection_limit {
            self.controls(&hypr, &clients, window, limit)?
        } else {
            let location = hypr.location(window)?;
            let controls = match self.controls(&hypr, &clients, window, 60) {
                Ok(tree) => {
                    let nodes = tree["nodes"]
                        .as_array()
                        .context("Missing accessibility nodes")?;
                    let named: Vec<_> = nodes
                        .iter()
                        .skip(1)
                        .filter(|n| n["name"].as_str().is_some_and(|s| !s.is_empty()))
                        .map(|n| json!({"role":n["role"],"name":n["name"]}))
                        .collect();
                    json!({"status":"ok","nodes_read":nodes.len(),"named_elements":named.iter().take(20).collect::<Vec<_>>(),"truncated":tree["truncated"]==true || named.len()>20,"unreadable_branches":tree["unreadable_branches"]})
                }
                Err(e) => json!({"status":"unavailable","reason":format!("{e:#}")}),
            };
            let mut summary = json!({"window_id":id,"class":window.class,"title":window.title,"location":location,"accessibility":controls});
            if recognize {
                summary["ocr"] = match ocr::recognize(window, &self.target.socket()?) {
                    Ok(text) => text,
                    Err(e) => json!({"status":"unavailable","reason":format!("{e:#}")}),
                };
            }
            summary
        };
        let updated = hypr.clients()?;
        let now = windows::window(&updated, id)?;
        ensure!(
            now.pid == window.pid
                && now.title == window.title
                && now.stable_id == window.stable_id
                && now.workspace == window.workspace
                && now.monitor == window.monitor,
            "Window changed during inspection. Refresh list_windows"
        );
        text_result(result)
    }

    pub fn call(&mut self, name: &str, mut args: Value) -> Result<Value> {
        let fields = args
            .as_object_mut()
            .context("Tool arguments must be an object")?;
        ensure!(!fields.contains_key("action"), "Unknown argument action");
        fields.insert("action".into(), json!(name));
        let action: Action = serde_json::from_value(args)?;
        match action {
            Action::ReadWindowRows {
                window_id,
                layout,
                fallback,
            } => return crate::rows::read(&self.target, &window_id, &layout, fallback),
            Action::VerifyWindowText {
                window_id,
                region,
                expected,
                fallback,
            } => {
                return crate::label::verify_text(
                    &self.target,
                    &window_id,
                    region,
                    &expected,
                    fallback,
                );
            }
            Action::Click {
                window_id: Some(id),
                x,
                y,
                button,
                count,
            } => {
                let count = count.unwrap_or(1);
                ensure!((1..=2).contains(&count), "count must be 1 or 2");
                self.frame = None;
                return crate::label::at_point(
                    &mut self.target,
                    &id,
                    [x, y],
                    "click_sent",
                    |mouse| mouse.click(button.unwrap_or(Button::Left).code(), count),
                );
            }
            Action::Scroll {
                window_id: Some(id),
                x,
                y,
                direction,
                steps,
            } => {
                ensure!((1..=32).contains(&steps), "steps must be 1 to 32");
                let (axis, value) = direction.delta(steps);
                self.frame = None;
                return crate::label::at_point(
                    &mut self.target,
                    &id,
                    [x, y],
                    "scroll_sent",
                    |mouse| mouse.scroll(axis, value),
                );
            }
            Action::TypeText { ref window_id, .. } | Action::PressKey { ref window_id, .. } => {
                let id = window_id.clone();
                return self.keyboard(action, id.as_deref());
            }
            Action::CaptureWindowRegion { window_id, region } => {
                return crate::label::capture_region(&self.target, &window_id, region);
            }
            Action::ClickLabel {
                window_id,
                label,
                expect_text,
                fallback,
            } => {
                self.frame = None;
                return crate::label::click(
                    &mut self.target,
                    &window_id,
                    &label,
                    expect_text.as_deref(),
                    fallback,
                );
            }
            Action::Screenshot {} => return self.capture(),
            Action::DescribeWindow { window_id, ocr } => {
                return self.observe_window(&window_id, None, ocr);
            }
            Action::ListWindows {} => return text_result(Hypr::for_target(&self.target)?.list()?),
            Action::FocusWindow { window_id } => {
                self.frame = None;
                let (window, output) = Hypr::for_target(&self.target)?.focus(&window_id)?;
                self.target.output = Some(output.clone());
                return text_result(json!({"focused":window,"output":output}));
            }
            Action::InspectWindow {
                window_id,
                max_nodes,
            } => {
                return self.observe_window(
                    &window_id,
                    Some(max_nodes.unwrap_or(accessibility::DEFAULT_NODES)),
                    false,
                );
            }
            _ => (),
        }
        self.checked_frame()?.pointer_action(action)?;
        Ok(json!({"content":[{"type":"text","text":"Done"}]}))
    }

    fn checked_frame(&mut self) -> Result<&mut Frame> {
        let frame = self
            .frame
            .as_mut()
            .context("Take a screenshot before sending input")?;
        frame.screen.check()?;
        ensure!(
            fs::metadata(&frame.socket)?.ino() == frame.inode,
            "Desktop restarted. Take a new screenshot"
        );
        Ok(frame)
    }

    fn keyboard(&mut self, action: Action, id: Option<&str>) -> Result<Value> {
        match &action {
            Action::TypeText { text, .. } => ensure!(
                text.chars().count() <= 4096 && !text.contains('\0'),
                "Text must contain at most 4096 characters and no NUL"
            ),
            Action::PressKey { key, modifiers, .. } => {
                ensure!(
                    !key.is_empty()
                        && key.len() <= 64
                        && key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'),
                    "Invalid XKB keysym"
                );
                let mods = modifiers.as_deref().unwrap_or_default();
                for (i, m) in mods.iter().enumerate() {
                    ensure!(
                        matches!(m.as_str(), "ctrl" | "alt" | "shift" | "logo" | "altgr")
                            && !mods[..i].contains(m),
                        "Invalid or repeated modifier"
                    );
                }
            }
            _ => unreachable!(),
        }
        if id.is_none() {
            self.checked_frame()?;
        }
        let hypr = Hypr::for_target(&self.target)?;
        let window = if let Some(id) = id {
            self.frame = None;
            let active: Value = hypr.query("activewindow")?;
            if active["address"] == id {
                serde_json::from_value(active)?
            } else {
                let (window, output) = hypr.focus(id)?;
                self.target.output = Some(output);
                window
            }
        } else {
            hypr.query("activewindow")
                .context("No focused window for keyboard input")?
        };
        let socket = self.target.socket()?;
        let x11 = if window.xwayland {
            Some(crate::xkeyboard::Keyboard::open(&hypr.x_display()?)?)
        } else {
            None
        };
        crate::label::check_target(&hypr, &window)?;
        match action {
            Action::TypeText { text, .. } => {
                if let Some(keyboard) = &x11 {
                    keyboard.text(&text)?;
                } else if !text.is_empty() {
                    let mut child = helper("wtype", &socket)
                        .arg("-")
                        .stdin(Stdio::piped())
                        .stderr(Stdio::piped())
                        .stdout(Stdio::null())
                        .spawn()?;
                    let write = child.stdin.take().unwrap().write_all(text.as_bytes());
                    checked(child.wait_with_output()?, "wtype")?;
                    write?;
                }
            }
            Action::PressKey { key, modifiers, .. } => {
                let mods = modifiers.unwrap_or_default();
                if let Some(keyboard) = &x11 {
                    keyboard.key(&key, &mods)?;
                } else {
                    let mut cmd = helper("wtype", &socket);
                    for m in &mods {
                        cmd.args(["-M", m]);
                    }
                    cmd.args(["-k", &key]);
                    for m in mods.iter().rev() {
                        cmd.args(["-m", m]);
                    }
                    checked(cmd.output()?, "wtype")?;
                }
            }
            _ => unreachable!(),
        }
        if id.is_some() {
            return text_result(
                json!({"status":"sent","window_id":window.id,"backend":if window.xwayland {"x11"} else {"wtype"}}),
            );
        }
        Ok(json!({"content":[{"type":"text","text":"Done"}]}))
    }
}

impl Frame {
    fn validate(&self, x: u32, y: u32) -> Result<[u32; 2]> {
        ensure!(
            x < self.size[0] && y < self.size[1],
            "Point ({x}, {y}) is outside the {} × {} screenshot",
            self.size[0],
            self.size[1]
        );
        Ok([x, y])
    }

    fn pointer_action(&mut self, action: Action) -> Result<()> {
        let (x, y) = match &action {
            Action::Move { x, y }
            | Action::Click { x, y, .. }
            | Action::Drag { x, y, .. }
            | Action::Scroll { x, y, .. } => (*x, *y),
            _ => bail!("Expected a pointer action"),
        };
        let point = self.validate(x, y)?;
        if let Action::Drag { to_x, to_y, .. } = action {
            self.validate(to_x, to_y)?;
        }
        if let Action::Click { count: Some(n), .. } = action {
            ensure!((1..=2).contains(&n), "count must be 1 or 2");
        }
        if let Action::Scroll { steps, .. } = action {
            ensure!((1..=32).contains(&steps), "steps must be 1 to 32");
        }
        let mouse = self.screen.pointer(self.size)?;
        mouse.move_to(point)?;
        match action {
            Action::Move { .. } => Ok(()),
            Action::Click { button, count, .. } => {
                mouse.click(button.unwrap_or(Button::Left).code(), count.unwrap_or(1))
            }
            Action::Drag { to_x, to_y, .. } => mouse.drag(point, [to_x, to_y]),
            Action::Scroll {
                direction, steps, ..
            } => {
                let (axis, value) = direction.delta(steps);
                mouse.scroll(axis, value)
            }
            _ => unreachable!(),
        }
    }
}
