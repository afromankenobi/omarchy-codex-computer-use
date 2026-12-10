use anyhow::{Context, Result, ensure};
use std::{collections::BTreeMap, os::unix::net::UnixStream, path::Path, thread, time::Duration};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop,
    globals::{GlobalList, GlobalListContents, registry_queue_init},
    protocol::{
        wl_output,
        wl_pointer::{Axis, AxisSource, ButtonState},
        wl_registry,
    },
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1 as Manager,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1 as Pointer,
};

#[derive(Clone, Default, PartialEq)]
struct Geometry {
    name: String,
    mode: (i32, i32),
    transform: u32,
    scale: i32,
}

#[derive(Default)]
struct State {
    outputs: BTreeMap<u32, Geometry>,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        state: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::GlobalRemove { name } = event {
            state.outputs.remove(&name);
        }
    }
}

impl Dispatch<wl_output::WlOutput, u32> for State {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(info) = state.outputs.get_mut(id) else {
            return;
        };
        match event {
            wl_output::Event::Name { name } => info.name = name,
            wl_output::Event::Mode {
                width,
                height,
                flags: WEnum::Value(flags),
                ..
            } if flags.contains(wl_output::Mode::Current) => info.mode = (width, height),
            wl_output::Event::Geometry { transform, .. } => info.transform = transform.into(),
            wl_output::Event::Scale { factor } => info.scale = factor,
            _ => (),
        }
    }
}
delegate_noop!(State: ignore Manager);
delegate_noop!(State: ignore Pointer);

pub struct Screen {
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
    globals: GlobalList,
    output: wl_output::WlOutput,
    id: u32,
    geometry: Geometry,
}

impl Screen {
    pub fn connect(socket: &Path, selected: Option<&str>) -> Result<Self> {
        let conn =
            Connection::from_socket(UnixStream::connect(socket).context("Connecting to Wayland")?)?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
        let mut state = State::default();
        let mut outputs = BTreeMap::new();
        for g in globals.contents().clone_list() {
            if g.interface == "wl_output" && g.version >= 4 {
                outputs.insert(
                    g.name,
                    globals.registry().bind::<wl_output::WlOutput, _, _>(
                        g.name,
                        4,
                        &queue.handle(),
                        g.name,
                    ),
                );
                state.outputs.insert(g.name, Geometry::default());
            }
        }
        queue.roundtrip(&mut state)?;
        let names = state
            .outputs
            .values()
            .map(|v| v.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let mut choices = state
            .outputs
            .iter()
            .filter(|(_, g)| selected.is_none_or(|s| s == g.name));
        let (&id, geometry) = choices
            .next()
            .with_context(|| format!("No matching wl_output v4. Available outputs: {names}"))?;
        ensure!(
            choices.next().is_none(),
            "Select a monitor with --output NAME. Available outputs: {names}"
        );
        let geometry = geometry.clone();
        Ok(Self {
            conn,
            output: outputs.remove(&id).unwrap(),
            geometry,
            id,
            queue,
            state,
            globals,
        })
    }

    pub fn name(&self) -> &str {
        &self.geometry.name
    }

    pub fn check(&mut self) -> Result<()> {
        self.queue.roundtrip(&mut self.state)?;
        ensure!(
            self.state.outputs.get(&self.id) == Some(&self.geometry),
            "Output changed. Take a new screenshot"
        );
        Ok(())
    }

    pub fn pointer(&mut self, size: [u32; 2]) -> Result<Mouse> {
        let qh = self.queue.handle();
        let manager: Manager = self
            .globals
            .bind(&qh, 2..=2, ())
            .context("Compositor needs wlr virtual pointer v2")?;
        let dev = manager.create_virtual_pointer_with_output(None, Some(&self.output), &qh, ());
        manager.destroy();
        let mouse = Mouse {
            dev,
            conn: self.conn.clone(),
            size,
        };
        self.check()?;
        Ok(mouse)
    }
}

pub struct Mouse {
    dev: Pointer,
    conn: Connection,
    size: [u32; 2],
}

impl Mouse {
    fn time(&self) -> u32 {
        let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        (t.tv_sec * 1000 + t.tv_nsec / 1_000_000) as u32
    }

    fn send(&self) -> Result<()> {
        self.dev.frame();
        self.conn.roundtrip()?;
        Ok(())
    }

    pub fn move_to(&self, [x, y]: [u32; 2]) -> Result<()> {
        self.dev.motion_absolute(
            self.time(),
            2 * x + 1,
            2 * y + 1,
            2 * self.size[0],
            2 * self.size[1],
        );
        self.send()
    }

    fn button(&self, code: u32, state: ButtonState) -> Result<()> {
        self.dev.button(self.time(), code, state);
        self.send()
    }

    pub fn click(&self, button: u32, count: u8) -> Result<()> {
        for i in 0..count {
            if i != 0 {
                thread::sleep(Duration::from_millis(60));
            }
            self.button(button, ButtonState::Pressed)?;
            self.button(button, ButtonState::Released)?;
        }
        Ok(())
    }

    pub fn drag(&self, from: [u32; 2], to: [u32; 2]) -> Result<()> {
        self.button(0x110, ButtonState::Pressed)?;
        let movement = (1..=12).try_for_each(|step| {
            thread::sleep(Duration::from_millis(12));
            self.move_to(std::array::from_fn(|i| {
                (from[i] * (12 - step) + to[i] * step) / 12
            }))
        });
        let release = self.button(0x110, ButtonState::Released);
        movement.and(release)
    }

    pub fn scroll(&self, axis: Axis, steps: i32) -> Result<()> {
        self.dev
            .axis_discrete(self.time(), axis, f64::from(steps) * 10.0, steps);
        self.dev.axis_source(AxisSource::Wheel);
        self.send()
    }
}

impl Drop for Mouse {
    fn drop(&mut self) {
        self.dev.destroy();
        let _ = self.conn.flush();
    }
}
