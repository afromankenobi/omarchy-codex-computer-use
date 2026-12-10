use anyhow::{Context, Result, bail, ensure};
use std::{
    env, fs,
    io::{self, Write},
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt},
        net::UnixStream,
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const CONFIG: &str = r#"
hl.monitor({output = "", mode = "preferred", position = "auto", scale = 1})
hl.config({misc = {disable_hyprland_logo = true}, animations = {enabled = false}, xwayland = {enabled = false}})
hl.on("hyprland.start", function() hl.exec_cmd("foot --title='Omarchy computer use'") end)
hl.bind("SUPER + Return", hl.dsp.exec_cmd("foot"))
hl.bind("SUPER + SHIFT + Escape", hl.dsp.exit())
"#;

fn runtime() -> Result<PathBuf> {
    let dir = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is missing")?);
    ensure!(dir.is_absolute(), "XDG_RUNTIME_DIR must be absolute");
    Ok(dir)
}

fn current_socket() -> Result<PathBuf> {
    let name =
        env::var_os("WAYLAND_DISPLAY").context("Run this from your Omarchy Wayland session")?;
    ensure!(!name.is_empty(), "WAYLAND_DISPLAY is empty");
    Ok(runtime()?.join(name))
}

fn private_dir() -> Result<PathBuf> {
    Ok(runtime()?.join("ocu"))
}

pub fn desktop() -> Result<()> {
    let host = current_socket()?;
    UnixStream::connect(&host).context("Cannot connect to parent Wayland display")?;
    let dir = private_dir()?;
    match fs::DirBuilder::new().mode(0o700).create(&dir) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        result => result?,
    }
    ensure!(
        fs::symlink_metadata(&dir)?.is_dir(),
        "Invalid desktop runtime directory"
    );
    let config = dir.join("desktop.lua");
    if fs::read(&config).ok().as_deref() != Some(CONFIG.as_bytes()) {
        let mut file = tempfile::NamedTempFile::new_in(&dir)?;
        file.write_all(CONFIG.as_bytes())?;
        file.persist(&config)?;
    }
    // flock holds the lease until the compositor exits, including across exec.
    let error = Command::new("flock")
        .args(["--nonblock", "--no-fork"])
        .arg(dir.join("desktop.lock"))
        .args([
            "dbus-run-session",
            "--",
            "sh",
            "-ec",
            r#"printf %s "$DBUS_SESSION_BUS_ADDRESS" > "$XDG_RUNTIME_DIR/session-bus"
exec Hyprland --config "$1""#,
            "ocu-desktop",
        ])
        .arg(config)
        .env("WAYLAND_DISPLAY", host)
        .env("XDG_RUNTIME_DIR", dir)
        // The private session has its own D-Bus daemon and no systemd user manager.
        .env("ATSPI_DBUS_IMPLEMENTATION", "dbus-daemon")
        .env_remove("AT_SPI_BUS_ADDRESS")
        .env("GVFS_DISABLE_FUSE", "1")
        .env("HYPRLAND_NO_SD_VARS", "1")
        .env("HYPRLAND_NO_SD_NOTIFY", "1")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env_remove("HYPRLAND_INSTANCE_SIGNATURE")
        .exec();
    Err(error).context("Starting nested Hyprland with flock and dbus-run-session")
}

pub struct Target {
    pub current: bool,
    pub output: Option<String>,
}

impl Target {
    pub fn socket(&self) -> Result<PathBuf> {
        if self.current {
            return current_socket();
        }
        let mut sockets = Vec::new();
        let entries = fs::read_dir(private_dir()?)
            .context("Start omarchy-codex-computer-use desktop first")?;
        for entry in entries {
            let entry = entry?;
            if entry.file_type()?.is_socket()
                && entry.file_name().to_string_lossy().starts_with("wayland-")
                && UnixStream::connect(entry.path()).is_ok()
            {
                sockets.push(entry.path());
            }
        }
        match sockets.len() {
            1 => Ok(sockets.remove(0)),
            0 => bail!("Start omarchy-codex-computer-use desktop and wait for its window"),
            _ => bail!("Multiple Wayland sockets in the private desktop directory"),
        }
    }
}

pub fn helper(name: &str, socket: &Path) -> Command {
    timed_helper(name, socket, Duration::from_secs(10))
}

pub fn timed_helper(name: &str, socket: &Path, budget: Duration) -> Command {
    let duration = format!("{:.3}s", budget.max(Duration::from_millis(1)).as_secs_f64());
    let mut command = Command::new("timeout");
    command
        .args(["--kill-after=1s", &duration, name])
        .env("WAYLAND_DISPLAY", socket)
        .env_remove("WAYLAND_SOCKET");
    command
}
