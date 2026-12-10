"""Drive a disposable GTK window inside a new nested Hyprland, via MCP stdio."""
import base64
import json
import os
from pathlib import Path
import signal
import struct
import subprocess
import sys
import tempfile
import time


def window(log):
    import gi
    gi.require_version("Gtk", "4.0")
    gi.require_version("Gdk", "4.0")
    from gi.repository import Gdk, GLib, Gtk

    def record(*values):
        with log.open("a") as stream:
            print(json.dumps(values), file=stream)

    win = Gtk.Window(title="Computer use input test")
    box = Gtk.DrawingArea()
    contents = Gtk.Overlay()
    contents.set_child(box)
    label = Gtk.Label(label="Input test canvas")
    label.set_halign(Gtk.Align.START)
    label.set_valign(Gtk.Align.START)
    contents.add_overlay(label)
    win.set_child(contents)
    win.fullscreen()
    for controller, events in [
        (Gtk.EventControllerMotion(), ["motion"]),
        (Gtk.GestureClick(), ["pressed", "released"]),
        (Gtk.EventControllerScroll.new(Gtk.EventControllerScrollFlags.BOTH_AXES), ["scroll"]),
    ]:
        for event in events:
            controller.connect(event, lambda _, *args, event=event: record(event, *args))
        box.add_controller(controller)
    keys = Gtk.EventControllerKey()
    keys.connect("key-pressed", lambda _, key, code, mods:
                 record("key", Gdk.keyval_name(key), bool(mods & Gdk.ModifierType.CONTROL_MASK)))
    win.add_controller(keys)
    win.present()
    GLib.timeout_add(300, lambda: record("ready"))
    GLib.MainLoop().run()


def run(binary, root):
    parent_socket = Path(os.environ["XDG_RUNTIME_DIR"]) / os.environ["WAYLAND_DISPLAY"]
    env = dict(os.environ, XDG_RUNTIME_DIR=str(root), WAYLAND_DISPLAY=str(parent_socket),
               XDG_STATE_HOME=str(root / "state"), SHELL="/bin/sh", GVFS_DISABLE_FUSE="1", GIO_USE_VFS="local")
    nested = root / "ocu"
    log = root / "events"
    processes = []

    def start(args, **kw):
        p = subprocess.Popen(args, start_new_session=True, **kw)
        processes.append(p)
        return p

    def wait_for(fn):
        for _ in range(160):
            result = fn()
            if result:
                return result
            if desktop.poll() is not None:
                raise RuntimeError("Nested Hyprland exited: " + (root / "desktop.log").read_text(errors="replace")[-1800:])
            time.sleep(.05)
        raise TimeoutError("Timed out waiting for nested desktop or GTK events: " + (root / "desktop.log").read_text(errors="replace")[-2400:])

    try:
        with (root / "desktop.log").open("w") as out:
            desktop = start([binary, "desktop"], env=env, stdout=out, stderr=out)
        display = wait_for(lambda: next((p for p in nested.glob("wayland-*") if p.is_socket()), None))
        client_env = dict(env, WAYLAND_DISPLAY=str(display), GDK_BACKEND="wayland", GTK_A11Y="atspi")
        client_env.pop("WAYLAND_SOCKET", None)
        # Let the desktop's initial terminal finish opening before focusing the fixture.
        lock = wait_for(lambda: next(nested.glob("hypr/*/hyprland.lock"), None))
        inner = dict(client_env, XDG_RUNTIME_DIR=str(nested), HYPRLAND_INSTANCE_SIGNATURE=lock.parent.name,
                     DBUS_SESSION_BUS_ADDRESS=(nested / "session-bus").read_text())
        def clients():
            p = subprocess.run(["hyprctl", "-j", "clients"], env=inner, capture_output=True)
            return json.loads(p.stdout) if p.returncode == 0 else []
        try:
            wait_for(lambda: any(c["class"] == "foot" for c in clients()))
        except TimeoutError:
            for query in ["clients", "configerrors", "monitors"]:
                result = subprocess.run(["hyprctl", "-j", query], env=inner, capture_output=True, text=True)
                print(query, result.returncode, result.stdout[:350], result.stderr[:200], file=sys.stderr)
            raise
        start([sys.executable, __file__, "--window", str(log)], env=inner)
        wait_for(lambda: log.exists() and '["ready"]' in log.read_text())
        server = start([binary, "serve"], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        seq = 0

        def rpc(method, params):
            nonlocal seq
            seq += 1
            print(json.dumps(dict(jsonrpc="2.0", id=seq, method=method, params=params)), file=server.stdin, flush=True)
            response = json.loads(server.stdout.readline())
            assert response["id"] == seq, response
            return response["result"]

        def tool(name, **args):
            result = rpc("tools/call", {"name":name, "arguments":args})
            assert not result.get("isError"), result
            return result["content"]

        rpc("initialize", {"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"smoke","version":"1"}})
        print('{"jsonrpc":"2.0","method":"notifications/initialized"}', file=server.stdin, flush=True)
        assert len(rpc("tools/list", {})["tools"]) == 15
        def structured(name, **args):
            return json.loads(tool(name, **args)[0]["text"])
        inventory = structured("list_windows")
        fixture = next(w for w in inventory["windows"] if w["title"] == "Computer use input test")
        assert structured("focus_window", window_id=fixture["window_id"])["focused"]["window_id"] == fixture["window_id"]
        tree = structured("inspect_window", window_id=fixture["window_id"])
        assert any(n.get("name") == "Input test canvas" for n in tree["nodes"]), tree
        desc = structured("describe_window", window_id=fixture["window_id"])
        assert "ocr" not in desc and desc["accessibility"]["status"] == "ok", desc
        short = structured("inspect_window", window_id=fixture["window_id"], max_nodes=1)
        assert short["truncated"] and len(short["nodes"]) == 1
        assert rpc("tools/call", {"name":"focus_window","arguments":{"window_id":"not-a-window"}})["isError"]
        target = fixture["window_id"]
        assert fixture["xwayland"] is False
        assert structured("type_text", window_id=target, text="J")["backend"] == "wtype"
        assert structured("press_key", window_id=target, key="F6")["backend"] == "wtype"
        assert structured("click", window_id=target, x=30, y=30)["status"] == "click_sent"
        assert structured("scroll", window_id=target, x=30, y=30, direction="up", steps=1)["status"] == "scroll_sent"
        capture = tool("screenshot")
        png = base64.b64decode(capture[1]["data"], validate=True)
        assert png.startswith(b"\x89PNG\r\n\x1a\n")
        w,h = struct.unpack(">II", png[16:24])
        x,y = w//3,h//3
        tool("move", x=x, y=y)
        tool("click", x=x, y=y)
        tool("drag", x=x, y=y, to_x=x+60, to_y=y+40)
        tool("scroll", x=x, y=y, direction="down", steps=2)
        tool("type_text", text="Azé")
        tool("press_key", key="a", modifiers=["ctrl"])
        def events():
            return [json.loads(s) for s in log.read_text().splitlines()]
        wait_for(lambda: ["key","a",True] in events())
        received = events()
        def at(kind, a, b):
            return any(e[0]==kind and abs(e[-2]-a)<3 and abs(e[-1]-b)<3 for e in received)
        assert at("pressed",x,y) and at("released",x+60,y+40), received
        assert any(e[0]=="scroll" and e[-1]>0 for e in received), received
        assert any(e[0]=="scroll" and e[-1]<0 for e in received), received
        for key in ["J","F6","A","z","eacute"]:
            assert ["key",key,False] in received, received
        assert rpc("tools/call", {"name":"click","arguments":{"x":w,"y":0}})["isError"]
        tool("screenshot")
        server.stdin.close()
        assert server.wait(timeout=2) == 0
        # Exercise current-session selection against the test compositor as well.
        output_name = json.loads(subprocess.check_output(["hyprctl", "-j", "monitors"], env=inner))[0]["name"]
        server = start([binary, "serve", "--current", "--output", output_name], env=inner,
                       stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        rpc("initialize", {"protocolVersion":"2025-11-25", "capabilities":{}, "clientInfo":{"name":"smoke","version":"1"}})
        print('{"jsonrpc":"2.0","method":"notifications/initialized"}', file=server.stdin, flush=True)
        tool("screenshot")
        tool("click", x=x+20, y=y+20)
        wait_for(lambda: any(e[0]=="released" and abs(e[-2]-x-20)<3 and abs(e[-1]-y-20)<3 for e in events()))
        print(f"Passed window discovery, focus, AT-SPI, native input and screenshots on {w} × {h} nested output")
    finally:
        for p in reversed(processes):
            if p.poll() is None:
                if p is desktop and "inner" in locals():
                    subprocess.run(["hyprctl", "dispatch", "hl.dsp.exit()"], env=inner,
                                   capture_output=True, timeout=3)
                    try:
                        p.wait(timeout=3)
                        continue
                    except subprocess.TimeoutExpired:
                        pass
                os.killpg(p.pid, signal.SIGTERM)
                try:
                    p.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    os.killpg(p.pid, signal.SIGKILL)
                    p.wait()
        # A D-Bus activated document portal can outlive the private session briefly.
        for name in ["doc", "gvfs"]:
            mount = str(nested / name)
            if any(line.split()[4] == mount for line in Path("/proc/self/mountinfo").read_text().splitlines()):
                subprocess.run(["fusermount3", "-uz", mount], check=True)


if __name__ == "__main__":
    if sys.argv[1:2] == ["--window"]:
        window(Path(sys.argv[2]))
    else:
        with tempfile.TemporaryDirectory(prefix="ocu-") as tmp:
            run(Path(sys.argv[1]).resolve(), Path(tmp))
