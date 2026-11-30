//! Android Activity input becomes game-thread events. Controller state and
//! the edge latch live on the game thread alongside the desktop pad logic.

use std::collections::HashMap;

use super::{Controller, PADS, Pad, index};

#[derive(Clone, Copy, Debug)]
pub(crate) enum Event {
    Key { device: i32, button: Pad, pressed: bool },
    Motion {
        device: i32,
        left: [f32; 2],
        right: [f32; 2],
        hat: [f32; 2],
        triggers: [f32; 2],
    },
    Removed(i32),
    Reset,
    #[cfg(target_os = "android")]
    Back,
    #[cfg(target_os = "android")]
    ActivityPaused(bool),
    #[cfg(target_os = "android")]
    ActivityDestroyed,
}

type Buttons = [bool; PADS.len()];

#[derive(Default)]
struct Device {
    controller: Controller,
    keys: Buttons,
    axes: Buttons,
    pressed: Buttons,
}

impl Device {
    fn motion(&mut self, left: [f32; 2], right: [f32; 2], [hx, hy]: [f32; 2], [zl, zr]: [f32; 2]) {
        self.controller.left = left;
        self.controller.right = right;
        for (button, value) in [
            (Pad::Up, -hy),
            (Pad::Down, hy),
            (Pad::Left, -hx),
            (Pad::Right, hx),
            (Pad::ZL, zl),
            (Pad::ZR, zr),
        ] {
            let held = &mut self.axes[index(button)];
            let threshold = if *held { 0.4 } else { 0.5 };
            *held = value >= threshold;
        }
    }
}

#[derive(Default)]
pub(super) struct State {
    devices: HashMap<i32, Device>,
}

impl State {
    pub(super) fn apply(&mut self, event: Event) {
        let id = match event {
            Event::Key { device, .. } | Event::Motion { device, .. } => device,
            Event::Removed(id) => {
                self.devices.remove(&id);
                return;
            }
            Event::Reset => {
                self.devices.clear();
                return;
            }
            #[cfg(target_os = "android")]
            Event::Back | Event::ActivityPaused(_) | Event::ActivityDestroyed => return,
        };

        let mut before = [false; PADS.len()];
        for device in self.devices.values() {
            for (held, physical) in before.iter_mut().zip(device.controller.now_held()) {
                *held |= physical;
            }
        }
        let device = self.devices.entry(id).or_default();
        match event {
            Event::Key { button, pressed, .. } => device.keys[index(button)] = pressed,
            Event::Motion { left, right, hat, triggers, .. } => device.motion(left, right, hat, triggers),
            _ => unreachable!(),
        }
        for (i, button) in device.controller.buttons.iter_mut().enumerate() {
            *button = device.keys[i] || device.axes[i];
        }
        for ((latch, is_held), was_held) in device.pressed.iter_mut().zip(device.controller.now_held()).zip(before) {
            *latch |= is_held && !was_held;
        }
    }

    /// Keep a down/up between frame polls held for one frame so the game
    /// observes held-only actions (such as trigger rewind) as well as edges.
    pub(super) fn sample(&mut self, pads: &mut HashMap<usize, Controller>) -> Buttons {
        let mut held = [false; PADS.len()];
        pads.clear();
        for (&id, device) in &mut self.devices {
            let pressed = std::mem::take(&mut device.pressed);
            for ((held, physical), latched) in held.iter_mut().zip(device.controller.now_held()).zip(pressed) {
                *held |= physical || latched;
            }
            pads.insert(id as usize, device.controller.clone());
        }
        held
    }
}

// Android NDK android/keycodes.h values, also used by Java KeyEvent. Keep
// Back out of this mapping so the Activity can handle it separately.
fn pad_for_key(key: i32) -> Option<Pad> {
    Some(match key {
        19 => Pad::Up,
        20 => Pad::Down,
        21 => Pad::Left,
        22 => Pad::Right,
        96 => Pad::A,
        97 => Pad::B,
        99 => Pad::X,
        100 => Pad::Y,
        102 => Pad::L,
        103 => Pad::R,
        104 => Pad::ZL,
        105 => Pad::ZR,
        106 => Pad::L3,
        107 => Pad::R3,
        108 => Pad::Plus,
        109 => Pad::Minus,
        _ => return None,
    })
}

#[cfg(target_os = "android")]
mod bridge {
    use std::ffi::c_void;
    use std::sync::Mutex;

    use winit::event_loop::EventLoopProxy;

    use super::{Event, pad_for_key};

    static PROXY: Mutex<Option<EventLoopProxy<Event>>> = Mutex::new(None);

    pub(crate) struct ProxyGuard;

    impl Drop for ProxyGuard {
        fn drop(&mut self) {
            if let Ok(mut proxy) = PROXY.lock() {
                *proxy = None;
            }
        }
    }

    pub(crate) fn attach_proxy(proxy: EventLoopProxy<Event>) -> ProxyGuard {
        *PROXY.lock().expect("Android input proxy lock") = Some(proxy);
        ProxyGuard
    }

    fn send(event: Event) {
        if let Ok(proxy) = PROXY.lock()
            && let Some(proxy) = proxy.as_ref()
        {
            let _ = proxy.send_event(event);
        }
    }

    #[unsafe(no_mangle)]
    extern "system" fn Java_org_knifeengine_knife_ControllerInput_nativeKey(
        _env: *mut c_void,
        _class: *mut c_void,
        device: i32,
        key: i32,
        pressed: u8,
        dispatch: u8,
    ) -> u8 {
        let Some(button) = pad_for_key(key) else { return 0 };
        if dispatch != 0 {
            send(Event::Key { device, button, pressed: pressed != 0 });
        }
        1
    }

    #[unsafe(no_mangle)]
    extern "system" fn Java_org_knifeengine_knife_ControllerInput_nativeMotion(
        _env: *mut c_void,
        _class: *mut c_void,
        device: i32,
        x: f32,
        y: f32,
        rx: f32,
        ry: f32,
        hx: f32,
        hy: f32,
        zl: f32,
        zr: f32,
    ) {
        send(Event::Motion {
            device,
            left: [x, -y],
            right: [rx, -ry],
            hat: [hx, hy],
            triggers: [zl, zr],
        });
    }

    #[unsafe(no_mangle)]
    extern "system" fn Java_org_knifeengine_knife_ControllerInput_nativeRemoved(
        _env: *mut c_void, _class: *mut c_void, id: i32,
    ) {
        send(Event::Removed(id));
    }

    #[unsafe(no_mangle)]
    extern "system" fn Java_org_knifeengine_knife_ControllerInput_nativeReset(_env: *mut c_void, _class: *mut c_void) {
        send(Event::Reset);
    }

    #[unsafe(no_mangle)]
    extern "system" fn Java_org_knifeengine_knife_ControllerInput_nativeBack(_env: *mut c_void, _class: *mut c_void) {
        send(Event::Back);
    }

    #[unsafe(no_mangle)]
    extern "system" fn Java_org_knifeengine_knife_ControllerInput_nativePaused(
        _env: *mut c_void, _class: *mut c_void, paused: u8,
    ) {
        send(Event::ActivityPaused(paused != 0));
    }

    #[unsafe(no_mangle)]
    extern "system" fn Java_org_knifeengine_knife_ControllerInput_nativeDestroyed(_env: *mut c_void, _class: *mut c_void) {
        send(Event::ActivityDestroyed);
    }
}

#[cfg(target_os = "android")]
pub(crate) use bridge::attach_proxy;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gamepad::{Gamepads, PadEvent};

    struct Test {
        android: State,
        gamepads: Gamepads,
    }

    impl Default for Test {
        fn default() -> Self {
            Self { android: State::default(), gamepads: Gamepads::new() }
        }
    }

    impl Test {
        fn key(&mut self, device: i32, button: Pad, pressed: bool) {
            self.android.apply(Event::Key { device, button, pressed });
        }

        fn motion(&mut self, device: i32, hat: [f32; 2], triggers: [f32; 2]) {
            self.android.apply(Event::Motion { device, hat, triggers, left: [0.0; 2], right: [0.0; 2] });
        }

        fn frame(&mut self) -> Vec<PadEvent> {
            let gamepads = &mut self.gamepads;
            let held = self.android.sample(&mut gamepads.pads);
            gamepads.step_held(held, 1.0)
        }
    }

    #[test]
    fn maps_android_button_and_navigation_keys() {
        assert_eq!((19..=22).map(pad_for_key).collect::<Vec<_>>(), [Pad::Up, Pad::Down, Pad::Left, Pad::Right].map(Some));
        for (key, expected) in [(96, Pad::A), (97, Pad::B), (99, Pad::X), (100, Pad::Y), (102, Pad::L), (103, Pad::R),
            (104, Pad::ZL), (105, Pad::ZR), (106, Pad::L3), (107, Pad::R3), (108, Pad::Plus), (109, Pad::Minus)] {
            assert_eq!(pad_for_key(key), Some(expected));
        }
        assert_eq!(pad_for_key(4), None);
    }

    #[test]
    fn merges_dpad_hat_and_trigger_axes_with_keys() {
        let mut t = Test::default();
        t.key(1, Pad::Up, true);
        t.motion(1, [0.0, -1.0], [0.9, 0.9]);
        t.key(1, Pad::ZL, true);
        t.key(1, Pad::ZR, true);
        assert_eq!(t.frame(), [(Pad::Up, true, false), (Pad::ZL, true, false), (Pad::ZR, true, false)]);
        t.key(1, Pad::Up, false);
        t.key(1, Pad::ZR, false);
        t.motion(1, [0.0, -1.0], [0.0, 0.45]);
        assert!(t.frame().is_empty());
        t.key(1, Pad::Up, true);
        t.motion(1, [0.0; 2], [0.0, 0.3]);
        assert_eq!(t.frame(), [(Pad::ZR, false, false)]);
        t.key(1, Pad::Up, false);
        t.key(1, Pad::ZL, false);
        assert_eq!(t.frame(), [(Pad::Up, false, false), (Pad::ZL, false, false)]);
    }

    #[test]
    fn latches_short_keys_and_axes_for_one_frame() {
        let mut t = Test::default();
        t.key(1, Pad::A, true);
        t.key(1, Pad::A, false);
        t.motion(1, [1.0, 0.0], [0.9, 0.0]);
        t.motion(1, [0.0; 2], [0.0; 2]);
        assert_eq!(t.frame(), [(Pad::Right, true, false), (Pad::A, true, false), (Pad::ZL, true, false)]);
        assert_eq!(t.frame(), [(Pad::Right, false, false), (Pad::A, false, false), (Pad::ZL, false, false)]);
        assert!(t.frame().is_empty());
    }

    #[test]
    fn cancels_latches_and_only_releases_removed_devices() {
        let mut t = Test::default();
        t.key(1, Pad::B, true);
        t.key(2, Pad::B, true);
        t.key(2, Pad::R, true);
        assert_eq!(t.frame(), [(Pad::B, true, false), (Pad::R, true, false)]);
        t.key(1, Pad::X, true);
        t.android.apply(Event::Removed(1));
        assert!(t.frame().is_empty());
        t.key(2, Pad::Up, true);
        t.android.apply(Event::Reset);
        assert_eq!(t.frame(), [(Pad::B, false, false), (Pad::R, false, false)]);
        assert!(t.gamepads.repeat.is_none());
    }

    #[test]
    fn passes_through_stick_tilt_and_right_stick_directions() {
        let mut t = Test::default();
        t.android.apply(Event::Motion {
            device: 7, left: [0.5, -0.75], right: [0.0, 1.0], hat: [0.0; 2], triggers: [0.0; 2],
        });
        assert_eq!(t.frame(), [(Pad::Up, true, false), (Pad::LDown, true, false)]);
        assert_eq!(t.gamepads.left(), [64, -96]);
        assert_eq!(t.gamepads.right_y(), 128);
        t.android.apply(Event::Removed(7));
        assert_eq!(t.frame(), [(Pad::Up, false, false), (Pad::LDown, false, false)]);
        assert_eq!(t.gamepads.left(), [0, 0]);
        assert_eq!(t.gamepads.right_y(), 0);
    }
}
