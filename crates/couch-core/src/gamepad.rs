//! Native Linux USB Xbox controller support via the kernel joystick interface (`/dev/input/js*`).
//! Zero external C dependencies; supports hotplugging, D-pad, left analog stick with deadzone &
//! repeat throttling, triggers, and standard Xbox 360 / One / Series X|S (`xpad`) button mapping.

use std::fs::File;
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

const JS_EVENT_BUTTON: u8 = 0x01;
const JS_EVENT_AXIS: u8 = 0x02;
const JS_EVENT_INIT: u8 = 0x80;

const STICK_DEADZONE: i16 = 16_000;
const TRIGGER_THRESHOLD: i16 = 8_000;
const REPEAT_MS: u64 = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GamepadAction {
    Connected,
    Disconnected,
    Up,
    Down,
    Left,
    Right,
    Select,      // A
    Back,        // B
    Guide,       // X (EPG Guide)
    ActionY,     // Y (Record in player / Favorite in browse)
    PrevTab,     // LB (Prev tab in browse / Prev channel in player)
    NextTab,     // RB (Next tab in browse / Next channel in player)
    ToggleInfo,  // View / Back button (Sidebar in browse / OSD in player)
    BigPicture,  // Start / Menu / Xbox Guide button
    VolumeDown,  // LT
    VolumeUp,    // RT
}

/// Raw 8-byte Linux `struct js_event` from `<linux/joystick.h>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JsEvent {
    pub time: u32,
    pub value: i16,
    pub kind: u8,
    pub number: u8,
}

impl JsEvent {
    pub fn from_bytes(b: [u8; 8]) -> Self {
        Self {
            time: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            value: i16::from_le_bytes([b[4], b[5]]),
            kind: b[6],
            number: b[7],
        }
    }
}

#[derive(Default)]
pub struct XboxMapper {
    stick_x_dir: i8,
    stick_y_dir: i8,
    last_stick_move: Option<Instant>,
    lt_active: bool,
    rt_active: bool,
}

impl XboxMapper {
    pub fn new() -> Self {
        Self::default()
    }

    /// Translate a raw `JsEvent` from an Xbox (`xpad`) controller into a high-level `GamepadAction`.
    pub fn map_event(&mut self, ev: JsEvent) -> Option<GamepadAction> {
        // Ignore synthetic initial-state events fired when opening /dev/input/js*
        if (ev.kind & JS_EVENT_INIT) != 0 {
            return None;
        }
        let kind = ev.kind & !JS_EVENT_INIT;

        if kind == JS_EVENT_BUTTON && ev.value == 1 {
            return match ev.number {
                0 => Some(GamepadAction::Select),     // A
                1 => Some(GamepadAction::Back),       // B
                2 => Some(GamepadAction::Guide),      // X
                3 => Some(GamepadAction::ActionY),    // Y
                4 => Some(GamepadAction::PrevTab),    // LB
                5 => Some(GamepadAction::NextTab),    // RB
                6 => Some(GamepadAction::ToggleInfo), // View / Back
                7 | 8 => Some(GamepadAction::BigPicture), // Menu / Start / Xbox button
                _ => None,
            };
        }

        if kind == JS_EVENT_AXIS {
            match ev.number {
                // D-Pad horizontal (axis 6 on Linux xpad)
                6 => {
                    if ev.value < -STICK_DEADZONE {
                        return Some(GamepadAction::Left);
                    } else if ev.value > STICK_DEADZONE {
                        return Some(GamepadAction::Right);
                    }
                }
                // D-Pad vertical (axis 7 on Linux xpad)
                7 => {
                    if ev.value < -STICK_DEADZONE {
                        return Some(GamepadAction::Up);
                    } else if ev.value > STICK_DEADZONE {
                        return Some(GamepadAction::Down);
                    }
                }
                // Left analog stick X (axis 0)
                0 => {
                    let dir = if ev.value < -STICK_DEADZONE {
                        -1
                    } else if ev.value > STICK_DEADZONE {
                        1
                    } else {
                        0
                    };
                    if dir != 0 && (dir != self.stick_x_dir || self.can_repeat()) {
                        self.stick_x_dir = dir;
                        self.last_stick_move = Some(Instant::now());
                        return Some(if dir < 0 {
                            GamepadAction::Left
                        } else {
                            GamepadAction::Right
                        });
                    } else if dir == 0 {
                        self.stick_x_dir = 0;
                    }
                }
                // Left analog stick Y (axis 1)
                1 => {
                    let dir = if ev.value < -STICK_DEADZONE {
                        -1
                    } else if ev.value > STICK_DEADZONE {
                        1
                    } else {
                        0
                    };
                    if dir != 0 && (dir != self.stick_y_dir || self.can_repeat()) {
                        self.stick_y_dir = dir;
                        self.last_stick_move = Some(Instant::now());
                        return Some(if dir < 0 {
                            GamepadAction::Up
                        } else {
                            GamepadAction::Down
                        });
                    } else if dir == 0 {
                        self.stick_y_dir = 0;
                    }
                }
                // Left trigger (LT = axis 2): Volume Down
                2 => {
                    let active = ev.value > TRIGGER_THRESHOLD;
                    if active && !self.lt_active {
                        self.lt_active = true;
                        return Some(GamepadAction::VolumeDown);
                    } else if !active {
                        self.lt_active = false;
                    }
                }
                // Right trigger (RT = axis 5): Volume Up
                5 => {
                    let active = ev.value > TRIGGER_THRESHOLD;
                    if active && !self.rt_active {
                        self.rt_active = true;
                        return Some(GamepadAction::VolumeUp);
                    } else if !active {
                        self.rt_active = false;
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn can_repeat(&self) -> bool {
        self.last_stick_move
            .map(|t| t.elapsed() >= Duration::from_millis(REPEAT_MS))
            .unwrap_or(true)
    }
}

/// Spawn a hotplug-aware background reader for `/dev/input/js0..js3`.
/// Automatically reconnects if the USB Xbox controller is plugged in after app launch.
pub fn spawn_xbox_gamepad_listener(tx: Sender<GamepadAction>, stop_flag: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        while !stop_flag.load(Ordering::Acquire) {
            if let Some((path, mut file)) = find_first_joystick() {
                tracing::info!("USB gamepad connected: {:?}", path);
                let _ = tx.send(GamepadAction::Connected);
                let mut mapper = XboxMapper::new();
                let mut buf = [0u8; 8];
                while !stop_flag.load(Ordering::Acquire) {
                    match file.read_exact(&mut buf) {
                        Ok(()) => {
                            let ev = JsEvent::from_bytes(buf);
                            if let Some(action) = mapper.map_event(ev) {
                                if tx.send(action).is_err() {
                                    return;
                                }
                            }
                        }
                        Err(_) => {
                            tracing::info!("USB gamepad disconnected: {:?}", path);
                            let _ = tx.send(GamepadAction::Disconnected);
                            break;
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(1200));
        }
    });
}

fn find_first_joystick() -> Option<(PathBuf, File)> {
    for idx in 0..4 {
        let p = PathBuf::from(format!("/dev/input/js{}", idx));
        if let Ok(f) = File::open(&p) {
            return Some((p, f));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_xbox_buttons_and_dpad_and_ignores_init_events() {
        let mut m = XboxMapper::new();

        // Init events must be ignored
        let init_a = JsEvent {
            time: 0,
            value: 1,
            kind: JS_EVENT_BUTTON | JS_EVENT_INIT,
            number: 0,
        };
        assert_eq!(m.map_event(init_a), None);

        // A, B, X, Y, LB, RB, Start
        assert_eq!(
            m.map_event(JsEvent { time: 1, value: 1, kind: JS_EVENT_BUTTON, number: 0 }),
            Some(GamepadAction::Select)
        );
        assert_eq!(
            m.map_event(JsEvent { time: 2, value: 1, kind: JS_EVENT_BUTTON, number: 1 }),
            Some(GamepadAction::Back)
        );
        assert_eq!(
            m.map_event(JsEvent { time: 3, value: 1, kind: JS_EVENT_BUTTON, number: 2 }),
            Some(GamepadAction::Guide)
        );
        assert_eq!(
            m.map_event(JsEvent { time: 4, value: 1, kind: JS_EVENT_BUTTON, number: 3 }),
            Some(GamepadAction::ActionY)
        );
        assert_eq!(
            m.map_event(JsEvent { time: 5, value: 1, kind: JS_EVENT_BUTTON, number: 4 }),
            Some(GamepadAction::PrevTab)
        );
        assert_eq!(
            m.map_event(JsEvent { time: 6, value: 1, kind: JS_EVENT_BUTTON, number: 5 }),
            Some(GamepadAction::NextTab)
        );
        assert_eq!(
            m.map_event(JsEvent { time: 7, value: 1, kind: JS_EVENT_BUTTON, number: 7 }),
            Some(GamepadAction::BigPicture)
        );

        // D-Pad axes 6 & 7
        assert_eq!(
            m.map_event(JsEvent { time: 8, value: -32767, kind: JS_EVENT_AXIS, number: 6 }),
            Some(GamepadAction::Left)
        );
        assert_eq!(
            m.map_event(JsEvent { time: 9, value: 32767, kind: JS_EVENT_AXIS, number: 7 }),
            Some(GamepadAction::Down)
        );

        // Left stick inside deadzone ignored
        assert_eq!(
            m.map_event(JsEvent { time: 10, value: 4000, kind: JS_EVENT_AXIS, number: 0 }),
            None
        );
        // Triggers LT / RT
        assert_eq!(
            m.map_event(JsEvent { time: 11, value: 25000, kind: JS_EVENT_AXIS, number: 2 }),
            Some(GamepadAction::VolumeDown)
        );
        assert_eq!(
            m.map_event(JsEvent { time: 12, value: 25000, kind: JS_EVENT_AXIS, number: 5 }),
            Some(GamepadAction::VolumeUp)
        );
    }
}
