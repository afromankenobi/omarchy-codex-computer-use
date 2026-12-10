use crate::session::Target;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use socket2::{Domain, SockAddr, Socket, Type};
use std::{
    fs,
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

const IPC_TIMEOUT: Duration = Duration::from_secs(4);

fn connect(path: &Path) -> Result<UnixStream> {
    let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;
    socket.connect_timeout(&SockAddr::unix(path)?, IPC_TIMEOUT)?;
    Ok(socket.into())
}

#[derive(Deserialize, Serialize, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Workspace {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    pub name: String,
}

#[derive(Deserialize, Serialize, Clone)]
pub struct Window {
    #[serde(rename(deserialize = "address", serialize = "window_id"))]
    pub id: String,
    pub class: String,
    pub title: String,
    pub pid: i64,
    pub workspace: Workspace,
    #[serde(rename(deserialize = "monitor", serialize = "monitor_id"))]
    pub monitor: i64,
    #[serde(skip_serializing)]
    pub at: [i32; 2],
    #[serde(skip_serializing)]
    pub size: [u32; 2],
    pub xwayland: bool,
    pub hidden: bool,
    pub mapped: bool,
    #[serde(default, rename(deserialize = "stableId"), skip_serializing)]
    pub stable_id: Option<String>,
}

pub struct Hypr {
    pub runtime: PathBuf,
    signature: String,
}

impl Hypr {
    pub fn for_target(target: &Target) -> Result<Self> {
        let socket = target.socket()?;
        let runtime = socket
            .parent()
            .context("Missing Wayland runtime directory")?
            .to_owned();
        let socket_name = socket
            .file_name()
            .and_then(|s| s.to_str())
            .context("Invalid Wayland socket name")?;
        // MCP clients may omit the instance signature. Match the selected Wayland socket
        // rather than inheriting a signature that could point at a different compositor.
        let mut instances = Vec::new();
        for entry in fs::read_dir(runtime.join("hypr")).context("Finding Hyprland instances")? {
            let dir = entry?.path();
            let Ok(lock) = fs::read_to_string(dir.join("hyprland.lock")) else {
                continue;
            };
            if lock.lines().nth(1) == Some(socket_name)
                && connect(&dir.join(".socket.sock")).is_ok()
            {
                instances.push(dir.file_name().unwrap().to_string_lossy().into_owned());
            }
        }
        ensure!(
            instances.len() == 1,
            "Expected one live Hyprland instance for {}, found {}",
            socket.display(),
            instances.len()
        );
        Ok(Self {
            runtime,
            signature: instances.pop().unwrap(),
        })
    }

    /// Resolve the X server owned by this compositor, even when MCP omits DISPLAY.
    pub fn x_display(&self) -> Result<String> {
        let lock = fs::read_to_string(
            self.runtime
                .join("hypr")
                .join(&self.signature)
                .join("hyprland.lock"),
        )?;
        let pid: u32 = lock
            .lines()
            .next()
            .context("Missing compositor PID")?
            .parse()?;
        let children = fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"))?;
        for child in children.split_whitespace() {
            let Ok(args) = fs::read(format!("/proc/{child}/cmdline")) else {
                continue;
            };
            let mut args = args.split(|&byte| byte == 0);
            let program = args
                .next()
                .unwrap_or_default()
                .rsplit(|&b| b == b'/')
                .next();
            if program != Some(b"Xwayland".as_slice()) {
                continue;
            }
            if let Some(display) = args.filter_map(|a| std::str::from_utf8(a).ok()).find(|a| {
                a.strip_prefix(':')
                    .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            }) {
                return Ok(display.to_owned());
            }
        }
        bail!("Cannot identify the XWayland display for the selected compositor")
    }

    fn request(&self, command: &str) -> Result<String> {
        let deadline = Instant::now() + IPC_TIMEOUT;
        let path = self
            .runtime
            .join("hypr")
            .join(&self.signature)
            .join(".socket.sock");
        let mut stream = connect(&path).context("Connecting to the selected Hyprland instance")?;
        stream.set_write_timeout(Some(IPC_TIMEOUT))?;
        stream.write_all(command.as_bytes())?;
        let mut reply = Vec::new();
        let mut chunk = [0; 8192];
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            ensure!(!remaining.is_zero(), "Timed out reading Hyprland reply");
            stream.set_read_timeout(Some(remaining))?;
            let n = stream.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            reply.extend_from_slice(&chunk[..n]);
        }
        Ok(String::from_utf8(reply)?)
    }

    pub fn query<T: DeserializeOwned>(&self, name: &str) -> Result<T> {
        serde_json::from_str(&self.request(&format!("j/{name}"))?)
            .with_context(|| format!("Reading Hyprland {name}"))
    }

    pub fn clients(&self) -> Result<Vec<Window>> {
        self.query("clients")
    }

    pub fn location(&self, window: &Window) -> Result<Value> {
        let monitors: Vec<Value> = self.query("monitors")?;
        let monitor = monitors
            .iter()
            .find(|m| m["id"] == window.monitor)
            .context("Window has no attached monitor")?;
        let active: Value = self.query("activewindow")?;
        Ok(
            json!({"monitor":monitor["name"],"workspace":window.workspace,"focused":active["address"]==window.id}),
        )
    }

    pub fn list(&self) -> Result<Value> {
        let active: Value = self.query("activewindow")?;
        let mut clients = self.clients()?;
        clients.retain(|w| w.mapped);
        clients.sort_by(|a, b| {
            (&a.workspace, &a.class, &a.title).cmp(&(&b.workspace, &b.class, &b.title))
        });
        let mut workspaces: Vec<Workspace> = self.query("workspaces")?;
        workspaces.sort();
        let monitors: Vec<Value> = self.query("monitors")?;
        let outputs:Vec<_> = monitors.iter().map(|m| json!({"id":m["id"],"name":m["name"],"focused":m["focused"],"workspace":m["activeWorkspace"],"special_workspace":m["specialWorkspace"]})).collect();
        Ok(
            json!({"windows":clients,"workspaces":workspaces,"monitors":outputs,"focused_window_id":active["address"]}),
        )
    }

    pub fn focus(&self, id: &str) -> Result<(Window, String)> {
        let before = self.clients()?;
        let original = window(&before, id)?;
        let reply = self.request(&format!(
            r#"/dispatch hl.dsp.focus({{ window = "address:{id}" }})"#
        ))?;
        ensure!(
            reply.trim() == "ok",
            "Hyprland rejected focus: {}",
            reply.trim()
        );
        for _ in 0..12 {
            let active: Value = self.query("activewindow")?;
            if active["address"] == id && active["pid"] == original.pid {
                let window: Window = serde_json::from_value(active)?;
                let monitors: Vec<Value> = self.query("monitors")?;
                let output = monitors
                    .iter()
                    .find(|m| m["id"] == window.monitor)
                    .and_then(|m| m["name"].as_str())
                    .context("Focused window has no attached monitor")?;
                return Ok((window, output.to_owned()));
            }
            thread::sleep(Duration::from_millis(35));
        }
        bail!("Window did not gain focus. Refresh list_windows")
    }
}

pub fn window<'a>(clients: &'a [Window], id: &str) -> Result<&'a Window> {
    ensure!(
        id.strip_prefix("0x").is_some_and(|s| !s.is_empty()
            && s.len() <= 16
            && s.bytes().all(|b| b.is_ascii_hexdigit())),
        "Invalid window_id"
    );
    clients
        .iter()
        .find(|w| w.id == id && w.mapped)
        .context("Window has closed or is unmapped. Refresh list_windows")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbered_and_named_workspaces_keep_their_identity() {
        let list: Vec<Workspace> = serde_json::from_value(json!([
            {"name":"11","id":11},
            {"name":"special:qconsole","type":"special"},
            {"name":"special:other","type":"special"}
        ]))
        .unwrap();
        assert_eq!(list[0].id, Some(11));
        assert!(list[1].id.is_none());
        assert!(list[1] != list[2]);
    }
}
