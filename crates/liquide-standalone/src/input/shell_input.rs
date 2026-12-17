//! Convert the scoped relative input pump into desktop events. The caller
//! supplies an active attachment and a target window; this opens no devices.

use liquide_input::keyboard::{KeyCode, KeyEvent, KeyState, Modifiers};
use liquide_input::mouse::{ButtonState, MouseButton, MouseEvent, ScrollAxis};
use liquide_input::state::InputState;
use liquide_libinput::evdev_report::KeyValue;
use liquide_libinput::evdev_report::dispatch::Dispatch;
use liquide_platform::{PlatformEvent, window_host::NativeWindowHandle};

pub struct ShellInput {
    target: NativeWindowHandle,
    width: u32,
    height: u32,
    x: f32,
    y: f32,
    keys: InputState,
}

impl ShellInput {
    pub fn new(target: NativeWindowHandle, width: u32, height: u32) -> Self {
        Self {
            target,
            width,
            height,
            x: 0.0,
            y: 0.0,
            keys: InputState::new(),
        }
    }

    /// Convert one dispatch. Repairs stay distinct from normal input events.
    pub fn push(&mut self, dispatch: Dispatch, timestamp_us: u64) -> Vec<PlatformEvent> {
        let handle = self.target;
        let mut events = Vec::new();
        match dispatch {
            Dispatch::CorrectHeld(change) => {
                if let Some(button) = mouse_button(change.code) {
                    events.push(PlatformEvent::ButtonHeldCorrection {
                        button,
                        held: change.held,
                    });
                } else if let Some(key) = keyboard_key(change.code) {
                    self.keys.reconcile_key(key, change.held);
                    events.push(PlatformEvent::KeyHeldCorrection {
                        key,
                        held: change.held,
                    });
                }
            }
            Dispatch::Input(report) => {
                if report.dx != 0 || report.dy != 0 {
                    self.x =
                        (self.x + report.dx as f32).clamp(0.0, self.width.saturating_sub(1) as f32);
                    self.y = (self.y + report.dy as f32)
                        .clamp(0.0, self.height.saturating_sub(1) as f32);
                    events.push(PlatformEvent::MouseInput {
                        handle,
                        event: MouseEvent::Move {
                            x: self.x,
                            y: self.y,
                        },
                    });
                }
                for change in report.keys {
                    if let Some(button) = mouse_button(change.code) {
                        let state = match change.value {
                            KeyValue::Pressed => ButtonState::Pressed,
                            KeyValue::Released => ButtonState::Released,
                            KeyValue::Repeated => continue,
                        };
                        events.push(PlatformEvent::MouseInput {
                            handle,
                            event: MouseEvent::Button {
                                button,
                                state,
                                x: self.x,
                                y: self.y,
                            },
                        });
                    } else if let Some(key) = keyboard_key(change.code) {
                        let state = match change.value {
                            KeyValue::Pressed => KeyState::Pressed,
                            KeyValue::Released => KeyState::Released,
                            KeyValue::Repeated => KeyState::Repeat,
                        };
                        self.keys.reconcile_key(key, state != KeyState::Released);
                        let modifiers: Modifiers = self.keys.modifier_state();
                        events.push(PlatformEvent::KeyInput {
                            handle,
                            event: KeyEvent::new(
                                key,
                                state,
                                modifiers,
                                u32::from(change.code),
                                timestamp_us,
                            ),
                        });
                    }
                }
                for (axis, units) in [
                    (ScrollAxis::Vertical, report.wheel_y),
                    (ScrollAxis::Horizontal, report.wheel_x),
                ] {
                    if units != 0 {
                        events.push(PlatformEvent::MouseInput {
                            handle,
                            event: MouseEvent::Scroll {
                                axis,
                                delta: units as f32 / 120.0,
                                x: self.x,
                                y: self.y,
                            },
                        });
                    }
                }
            }
        }
        events
    }
}

fn mouse_button(code: u16) -> Option<MouseButton> {
    Some(match code {
        0x110 => MouseButton::Left,
        0x111 => MouseButton::Right,
        0x112 => MouseButton::Middle,
        0x115 => MouseButton::Forward,
        0x116 => MouseButton::Back,
        _ => return None,
    })
}

// Physical evdev keycodes from linux/input-event-codes.h. Layout/IME is a
// separate layer; keys missing from this initial mapping are ignored.
fn keyboard_key(code: u16) -> Option<KeyCode> {
    use KeyCode::*;
    Some(match code {
        1 => Escape,
        2 => Digit1,
        3 => Digit2,
        4 => Digit3,
        5 => Digit4,
        6 => Digit5,
        7 => Digit6,
        8 => Digit7,
        9 => Digit8,
        10 => Digit9,
        11 => Digit0,
        12 => Minus,
        13 => Equal,
        14 => Backspace,
        15 => Tab,
        16 => Q,
        17 => W,
        18 => E,
        19 => R,
        20 => T,
        21 => Y,
        22 => U,
        23 => I,
        24 => O,
        25 => P,
        26 => BracketLeft,
        27 => BracketRight,
        28 => Enter,
        29 => LeftCtrl,
        30 => A,
        31 => S,
        32 => D,
        33 => F,
        34 => G,
        35 => H,
        36 => J,
        37 => K,
        38 => L,
        39 => Semicolon,
        40 => Quote,
        41 => Grave,
        42 => LeftShift,
        43 => Backslash,
        44 => Z,
        45 => X,
        46 => C,
        47 => V,
        48 => B,
        49 => N,
        50 => M,
        51 => Comma,
        52 => Period,
        53 => Slash,
        54 => RightShift,
        56 => LeftAlt,
        57 => Space,
        58 => CapsLock,
        59 => F1,
        60 => F2,
        61 => F3,
        62 => F4,
        63 => F5,
        64 => F6,
        65 => F7,
        66 => F8,
        67 => F9,
        68 => F10,
        87 => F11,
        88 => F12,
        97 => RightCtrl,
        100 => RightAlt,
        102 => Home,
        103 => ArrowUp,
        104 => PageUp,
        105 => ArrowLeft,
        106 => ArrowRight,
        107 => End,
        108 => ArrowDown,
        109 => PageDown,
        110 => Insert,
        111 => Delete,
        125 => LeftSuper,
        126 => RightSuper,
        127 => ContextMenu,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use std::{collections::VecDeque, io};

    use liquide_compositor::geometry::{Point, Rect};
    use liquide_libinput::evdev_report::dispatch::{DecodedEvent, ReportPump, ReportSource};
    use liquide_libinput::evdev_report::{AttachmentId, HeldCorrection, InputReport, KeyChange};
    use liquide_session::desktop::DesktopCompositor;

    use super::*;

    #[derive(Debug, Default)]
    struct Script(VecDeque<DecodedEvent>);

    impl ReportSource for Script {
        fn next_event(&mut self) -> io::Result<Option<DecodedEvent>> {
            Ok(self.0.pop_front())
        }

        fn held_snapshot(&mut self) -> io::Result<Vec<u16>> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn native_shell_input_source_overrun_reaches_desktop_without_mouseup() {
        let mut desktop = DesktopCompositor::new(1024, 768);
        let window = desktop
            .shell_mut()
            .open_window("input test", Rect::new(200.0, 100.0, 300.0, 200.0));
        let mut source = Script::default();
        for (kind, code, value) in [
            (1, 0x110, 1),
            (0, 0, 0),
            (0, 3, 0),
            (1, 0x110, 0),
            (0, 0, 0),
        ] {
            source.0.push_back(DecodedEvent { kind, code, value });
        }

        let id = AttachmentId(10);
        let mut pump = ReportPump::default();
        pump.attach(id, source).unwrap();
        let mut adapter = ShellInput::new(NativeWindowHandle(1), 1024, 768);
        let events: Vec<_> = pump
            .poll(id)
            .events
            .into_iter()
            .flat_map(|event| adapter.push(event, 0))
            .collect();
        let [press, repair] = events.as_slice() else {
            panic!("expected press followed by correction");
        };
        assert!(matches!(
            press,
            PlatformEvent::MouseInput {
                event: MouseEvent::Button {
                    state: ButtonState::Pressed,
                    ..
                },
                ..
            }
        ));
        desktop.handle_event(press);
        assert!(desktop.input_state().is_button_pressed(MouseButton::Left));
        assert!(
            desktop
                .shell_mut()
                .begin_move_drag(window, Point::new(209.0, 103.0))
        );
        assert!(matches!(
            repair,
            PlatformEvent::ButtonHeldCorrection {
                button: MouseButton::Left,
                held: false
            }
        ));
        assert!(desktop.handle_event(repair));
        assert!(!desktop.shell().is_dragging());
        assert!(!desktop.input_state().is_button_pressed(MouseButton::Left));
    }

    #[test]
    fn native_shell_input_clips_motion_and_keeps_repaired_shift_for_following_key() {
        let mut adapter = ShellInput::new(NativeWindowHandle(1), 100, 50);
        let repair = adapter.push(
            Dispatch::CorrectHeld(HeldCorrection {
                code: 42,
                held: true,
            }),
            0,
        );
        assert!(matches!(
            repair.as_slice(),
            [PlatformEvent::KeyHeldCorrection {
                key: KeyCode::LeftShift,
                held: true
            }]
        ));
        let result = adapter.push(
            Dispatch::Input(InputReport {
                dx: 120,
                dy: -10,
                wheel_y: 60,
                keys: vec![KeyChange {
                    code: 30,
                    value: KeyValue::Pressed,
                }],
                ..InputReport::default()
            }),
            50,
        );
        let [
            PlatformEvent::MouseInput {
                event: MouseEvent::Move { x, y },
                ..
            },
            PlatformEvent::KeyInput { event, .. },
            PlatformEvent::MouseInput {
                event: MouseEvent::Scroll { delta, .. },
                ..
            },
        ] = result.as_slice()
        else {
            panic!("unexpected events");
        };
        assert_eq!((*x, *y, *delta), (99.0, 0.0, 0.5));
        assert_eq!(event.key, KeyCode::A);
        assert!(event.modifiers.shift());
    }
}
