// XTEST sends physical keycodes. Resolve them against the active XKB group so
// text, including punctuation and shifted letters, follows the user's layout.
use anyhow::{Context, Result, ensure};
use std::{collections::HashMap, ffi::CString, ptr::NonNull};
use x11::{keysym::*, xlib, xtest};

#[link(name = "xkbcommon")]
unsafe extern "C" {
    fn xkb_keysym_to_utf32(keysym: u32) -> u32;
}

#[derive(Clone, Copy)]
struct Stroke {
    code: u8,
    shift: bool,
    level3: bool,
}

pub struct Keyboard {
    display: NonNull<xlib::Display>,
    focus: xlib::Window,
    shift: u8,
    level3: u8,
    symbols: HashMap<u64, Stroke>,
    characters: HashMap<char, Stroke>,
}

impl Drop for Keyboard {
    fn drop(&mut self) {
        unsafe { xlib::XCloseDisplay(self.display.as_ptr()) };
    }
}

impl Keyboard {
    pub fn open(name: &str) -> Result<Self> {
        let name = CString::new(name)?;
        let d = NonNull::new(unsafe { xlib::XOpenDisplay(name.as_ptr()) })
            .context("Cannot connect to the target XWayland server")?;
        let mut kb = Self {
            display: d,
            focus: 0,
            shift: 0,
            level3: 0,
            symbols: HashMap::new(),
            characters: HashMap::new(),
        };
        kb.focus = kb.focused();
        ensure!(kb.focus > 1, "XWayland has no focused client");
        let d = d.as_ptr();
        unsafe {
            let (mut event, mut error, mut major, mut minor) = (0, 0, 0, 0);
            ensure!(
                xtest::XTestQueryExtension(d, &mut event, &mut error, &mut major, &mut minor) != 0,
                "XTEST is unavailable"
            );
            let (mut root, mut child, mut rx, mut ry, mut wx, mut wy, mut state) =
                (0, 0, 0, 0, 0, 0, 0);
            ensure!(
                xlib::XQueryPointer(
                    d,
                    xlib::XDefaultRootWindow(d),
                    &mut root,
                    &mut child,
                    &mut rx,
                    &mut ry,
                    &mut wx,
                    &mut wy,
                    &mut state
                ) != 0,
                "Cannot read X keyboard state"
            );
            ensure!(
                state
                    & (xlib::ShiftMask
                        | xlib::ControlMask
                        | xlib::Mod1Mask
                        | xlib::Mod4Mask
                        | xlib::Mod5Mask)
                    == 0,
                "Release held keyboard modifiers before sending input"
            );
            kb.shift = xlib::XKeysymToKeycode(d, XK_Shift_L.into());
            kb.level3 = xlib::XKeysymToKeycode(d, XK_ISO_Level3_Shift.into());
            let level3_mask = xlib::XkbKeysymToModifiers(d, XK_ISO_Level3_Shift.into());
            let (mut first, mut last) = (0, 0);
            xlib::XDisplayKeycodes(d, &mut first, &mut last);
            for (shift, level3) in [(false, false), (true, false), (false, true), (true, true)] {
                if shift && kb.shift == 0 || level3 && (kb.level3 == 0 || level3_mask == 0) {
                    continue;
                }
                let mask = state
                    | if shift { xlib::ShiftMask } else { 0 }
                    | if level3 { level3_mask } else { 0 };
                for code in first..=last {
                    let (mut consumed, mut sym) = (0, 0);
                    if xlib::XkbLookupKeySym(d, code as u8, mask, &mut consumed, &mut sym) == 0
                        || sym == 0
                    {
                        continue;
                    }
                    let stroke = Stroke {
                        code: code as u8,
                        shift,
                        level3,
                    };
                    kb.symbols.entry(sym).or_insert(stroke);
                    let value = xkb_keysym_to_utf32(sym as u32);
                    if value != 0
                        && let Some(ch) = char::from_u32(value)
                    {
                        kb.characters.entry(ch).or_insert(stroke);
                    }
                }
            }
        }
        Ok(kb)
    }

    fn focused(&self) -> xlib::Window {
        let (mut focus, mut revert) = (0, 0);
        unsafe { xlib::XGetInputFocus(self.display.as_ptr(), &mut focus, &mut revert) };
        focus
    }

    fn emit(&self, code: u8, down: bool) -> Result<()> {
        ensure!(
            unsafe {
                xtest::XTestFakeKeyEvent(self.display.as_ptr(), u32::from(code), i32::from(down), 0)
            } != 0,
            "XTEST key dispatch failed; input may be partial"
        );
        Ok(())
    }

    fn send(&self, stroke: Stroke, extra: &[u8]) -> Result<()> {
        ensure!(
            self.focused() == self.focus,
            "X11 focus changed; stopping input"
        );
        let mut held = Vec::new();
        let result = (|| {
            for code in extra
                .iter()
                .copied()
                .chain(stroke.shift.then_some(self.shift))
                .chain(stroke.level3.then_some(self.level3))
            {
                if !held.contains(&code) {
                    self.emit(code, true)?;
                    held.push(code);
                }
            }
            self.emit(stroke.code, true)?;
            self.emit(stroke.code, false)
        })();
        let mut releases = Ok(());
        for code in held.into_iter().rev() {
            releases = self.emit(code, false).and(releases);
        }
        unsafe { xlib::XSync(self.display.as_ptr(), 0) };
        result.and(releases)
    }

    pub fn text(&self, text: &str) -> Result<()> {
        // Resolve the whole string before dispatch, so an unmapped character
        // cannot silently leave the field with just the prefix.
        let strokes = text
            .chars()
            .map(|ch| {
                let stroke = match ch {
                    '\n' | '\r' => self.symbols.get(&u64::from(XK_Return)),
                    '\t' => self.symbols.get(&u64::from(XK_Tab)),
                    _ => self.characters.get(&ch),
                };
                stroke.copied().with_context(|| {
                    format!(
                        "U+{:04X} is unavailable on the active X keyboard layout",
                        ch as u32
                    )
                })
            })
            .collect::<Result<Vec<_>>>()?;
        for stroke in strokes {
            self.send(stroke, &[])?;
        }
        Ok(())
    }

    pub fn key(&self, key: &str, modifiers: &[String]) -> Result<()> {
        let name = CString::new(key)?;
        let sym = unsafe { xlib::XStringToKeysym(name.as_ptr()) };
        let stroke = self
            .symbols
            .get(&sym)
            .context("Keysym unavailable on the active X keyboard layout")?;
        let codes = modifiers
            .iter()
            .map(|m| {
                let sym = match m.as_str() {
                    "ctrl" => XK_Control_L,
                    "alt" => XK_Alt_L,
                    "shift" => XK_Shift_L,
                    "logo" => XK_Super_L,
                    "altgr" => XK_ISO_Level3_Shift,
                    _ => anyhow::bail!("Unknown modifier"),
                };
                let code = unsafe { xlib::XKeysymToKeycode(self.display.as_ptr(), sym.into()) };
                ensure!(code != 0, "Requested modifier is unavailable");
                Ok(code)
            })
            .collect::<Result<Vec<_>>>()?;
        self.send(*stroke, &codes)
    }
}
