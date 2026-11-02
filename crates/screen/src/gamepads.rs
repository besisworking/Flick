//! Геймпады (`Gamepad` во Flick): до четырёх игроков. Состояние читается раз в кадр (в
//! `Screen.Show`), поэтому кадр видит одно и то же состояние, а «нажималась ли с прошлого
//! кадра» не теряет короткие нажатия между кадрами (они — в состоянии устройства на опросе).
//!
//! Ввод идёт только активному окну: пока игра в фоне, геймпады молчат (кнопки отпущены,
//! стики в центре), вибрация выключена.

/// Кнопки по порядку вариантов `GamepadButton` во Flick.
pub const BUTTONS: [&str; 14] = [
    "A",
    "B",
    "X",
    "Y",
    "LeftShoulder",
    "RightShoulder",
    "Back",
    "Start",
    "LeftStick",
    "RightStick",
    "Up",
    "Down",
    "Left",
    "Right",
];

/// Оси: левый стик (x, y), правый стик (x, y), левый и правый курки.
pub const AXIS_COUNT: usize = 6;

/// Игроков (гнёзд геймпадов).
pub const PLAYERS: usize = 4;

/// Состояние одного геймпада.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GamepadState {
    pub connected: bool,
    /// Нажатые кнопки — бит по номеру в `BUTTONS`.
    pub buttons: u16,
    /// Стики — от −1 до 1 (x — вправо, y — вниз, как у экрана), с мёртвой зоной; курки —
    /// от 0 до 1.
    pub axes: [f32; AXIS_COUNT],
}

/// Все геймпады и нажатия с прошлого кадра.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Gamepads {
    pub(crate) states: [GamepadState; PLAYERS],
    /// Кнопки, нажатые с прошлого кадра.
    pub(crate) pressed: [u16; PLAYERS],
    /// Вибрация, которую просит игра: (низкий мотор, высокий мотор), 0…1.
    pub(crate) vibration: [(f32, f32); PLAYERS],
    /// Вибрация, отданная устройствам (меняется только при отличии).
    pub(crate) applied: [(f32, f32); PLAYERS],
    /// Состояния для экрана без окна (проверки задают их сами).
    pub(crate) simulated: [GamepadState; PLAYERS],
}

const NO_GAMEPAD: GamepadState = GamepadState {
    connected: false,
    buttons: 0,
    axes: [0.0; AXIS_COUNT],
};

impl Gamepads {
    pub(crate) const NONE: Gamepads = Gamepads {
        states: [NO_GAMEPAD; PLAYERS],
        pressed: [0; PLAYERS],
        vibration: [(0.0, 0.0); PLAYERS],
        applied: [(0.0, 0.0); PLAYERS],
        simulated: [NO_GAMEPAD; PLAYERS],
    };

    /// Новое состояние кадра: нажатия — кнопки, которых не было на прошлом кадре.
    pub(crate) fn update(&mut self, fresh: [GamepadState; PLAYERS]) {
        for (player, state) in fresh.iter().enumerate() {
            self.pressed[player] = state.buttons & !self.states[player].buttons;
        }
        self.states = fresh;
    }
}

/// Стик из чисел устройства (−32768…32767) с круглой мёртвой зоной `dead_zone`: внутри — 0,
/// дальше — от 0 до 1 по длине, направление сохраняется. `y` устройства — вверх, ответ — вниз.
#[cfg_attr(not(any(windows, flick_check_windows, test)), allow(dead_code))]
pub(crate) fn stick(x: i16, y: i16, dead_zone: f32) -> (f32, f32) {
    let x = f32::from(x).max(-32767.0);
    let y = -f32::from(y).max(-32767.0);
    let length = (x * x + y * y).sqrt();
    if length <= dead_zone {
        return (0.0, 0.0);
    }
    let scaled = ((length - dead_zone) / (32767.0 - dead_zone)).min(1.0);
    (x / length * scaled, y / length * scaled)
}

/// Курок (0…255) с порогом `threshold`: до порога — 0, дальше — до 1.
#[cfg_attr(not(any(windows, flick_check_windows, test)), allow(dead_code))]
pub(crate) fn trigger(value: u8, threshold: u8) -> f32 {
    if value <= threshold {
        return 0.0;
    }
    f32::from(value - threshold) / f32::from(255 - threshold)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sticks_have_a_round_dead_zone_and_point_down() {
        assert_eq!(stick(5000, -5000, 7849.0), (0.0, 0.0));
        let (x, y) = stick(32767, 0, 7849.0);
        assert!((x - 1.0).abs() < 1e-6 && y == 0.0);
        // Вверх у устройства — вниз отрицательно.
        let (_, y) = stick(0, 32767, 7849.0);
        assert!((y + 1.0).abs() < 1e-6);
        let (x, y) = stick(-32768, -32768, 7849.0);
        assert!(x < 0.0 && y > 0.0 && (x * x + y * y - 1.0).abs() < 1e-5);
    }

    #[test]
    fn triggers_start_after_the_threshold() {
        assert_eq!(trigger(30, 30), 0.0);
        assert_eq!(trigger(255, 30), 1.0);
        assert!((trigger(142, 30) - 112.0 / 225.0).abs() < 1e-6);
    }

    #[test]
    fn presses_are_buttons_new_since_the_last_frame() {
        let mut gamepads = Gamepads::default();
        let mut fresh = [GamepadState::default(); PLAYERS];
        fresh[1].connected = true;
        fresh[1].buttons = 0b101;
        gamepads.update(fresh);
        assert_eq!(gamepads.pressed[1], 0b101);
        fresh[1].buttons = 0b111;
        gamepads.update(fresh);
        assert_eq!(gamepads.pressed[1], 0b010);
    }
}
