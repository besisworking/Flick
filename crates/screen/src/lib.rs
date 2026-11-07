//! Экран и ввод программы (`Screen` во Flick): один на программу, как у игровой приставки —
//! игра владеет экраном целиком.
//!
//! - **Windows** — окно (user32) с картинкой (gdi32 `StretchDIBits`), кадр ждёт обновления
//!   экрана (`DwmFlush`), клавиши и мышь — из сообщений окна.
//! - **Без окна** (другие системы, проверки, `FLICK_SCREEN=headless`) — кадры никуда не
//!   выводятся; `FLICK_SCREEN_CAPTURE=путь.bmp` записывает каждый показанный кадр в файл,
//!   `FLICK_SCREEN_FRAMES=N` закрывает экран после N кадров (как будто нажали «закрыть»).
//!
//! Экран принадлежит потоку, который его открыл (окно Windows получает сообщения только в
//! своём потоке): в программе это главная задача. Проверки идут в разных потоках, поэтому у
//! каждой свой экран.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

mod gamepads;
#[cfg(any(windows, flick_check_windows))]
mod hid;
mod sony;
#[cfg(any(windows, flick_check_windows))]
mod windows;

pub use gamepads::{BUTTONS as GAMEPAD_BUTTONS, GamepadState};
use gamepads::{Gamepads, PLAYERS};

/// Почему экран не открылся или кадр не показан (`ScreenError` во Flick, варианты — в этом
/// порядке).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenError {
    /// Показать картинку негде (нет окон, нет дисплея).
    Unavailable,
    /// Экран уже открыт: он один на программу.
    AlreadyOpen,
    /// Экран не открыт (или уже закрыт `Close`).
    NotOpen,
    /// Система отказала (окно не создалось, показ из другого потока).
    Failed,
}

/// Клавиши и кнопки мыши (`Key` во Flick): имя и код USB HID (страница 7 — клавиатура; кнопки
/// мыши — 1…3, этих кодов у клавиш нет). Порядок — порядок вариантов перечисления `Key`.
pub const KEYS: [(&str, u8); 84] = [
    ("A", 4),
    ("B", 5),
    ("C", 6),
    ("D", 7),
    ("E", 8),
    ("F", 9),
    ("G", 10),
    ("H", 11),
    ("I", 12),
    ("J", 13),
    ("K", 14),
    ("L", 15),
    ("M", 16),
    ("N", 17),
    ("O", 18),
    ("P", 19),
    ("Q", 20),
    ("R", 21),
    ("S", 22),
    ("T", 23),
    ("U", 24),
    ("V", 25),
    ("W", 26),
    ("X", 27),
    ("Y", 28),
    ("Z", 29),
    ("Digit1", 30),
    ("Digit2", 31),
    ("Digit3", 32),
    ("Digit4", 33),
    ("Digit5", 34),
    ("Digit6", 35),
    ("Digit7", 36),
    ("Digit8", 37),
    ("Digit9", 38),
    ("Digit0", 39),
    ("Enter", 40),
    ("Escape", 41),
    ("Backspace", 42),
    ("Tab", 43),
    ("Space", 44),
    ("Minus", 45),
    ("Equals", 46),
    ("BracketLeft", 47),
    ("BracketRight", 48),
    ("Backslash", 49),
    ("Semicolon", 51),
    ("Apostrophe", 52),
    ("Grave", 53),
    ("Comma", 54),
    ("Period", 55),
    ("Slash", 56),
    ("F1", 58),
    ("F2", 59),
    ("F3", 60),
    ("F4", 61),
    ("F5", 62),
    ("F6", 63),
    ("F7", 64),
    ("F8", 65),
    ("F9", 66),
    ("F10", 67),
    ("F11", 68),
    ("F12", 69),
    ("Insert", 73),
    ("Home", 74),
    ("PageUp", 75),
    ("Delete", 76),
    ("End", 77),
    ("PageDown", 78),
    ("Right", 79),
    ("Left", 80),
    ("Down", 81),
    ("Up", 82),
    ("ControlLeft", 224),
    ("ShiftLeft", 225),
    ("AltLeft", 226),
    ("ControlRight", 228),
    ("ShiftRight", 229),
    ("AltRight", 230),
    ("MouseLeft", 1),
    ("MouseRight", 2),
    ("MouseMiddle", 3),
    ("Unknown", 0),
];

/// Код HID клавиши по номеру варианта `Key`.
/// Цвета в консоли (`Table` и вывод программ): в Windows их нужно включить, в других
/// системах консоль понимает их сама.
pub fn enable_console_colors() {
    #[cfg(any(windows, flick_check_windows))]
    windows::enable_console_colors();
}

pub fn key_code(key: u32) -> u8 {
    KEYS.get(key as usize).map_or(0, |(_, code)| *code)
}

/// Что сейчас нажато и где мышь. Окно меняет это из своих сообщений.
#[derive(Debug, Clone)]
pub(crate) struct Input {
    /// Нажатые сейчас — по биту на код HID.
    down: [u64; 4],
    /// Нажатые с прошлого кадра (даже если уже отпущены): короткое нажатие не теряется.
    pressed: [u64; 4],
    /// Мышь в точках окна.
    mouse_x: f32,
    mouse_y: f32,
    /// Пользователь попросил закрыть окно.
    close_requested: bool,
    /// Игра в фоне: окно свёрнуто или впереди другое окно. Узнаётся раз в кадр.
    background: bool,
    /// Колесо мыши с прошлого кадра: щелчки колеса (вверх — больше нуля).
    wheel: f32,
    /// Движение мыши с прошлого кадра в единицах мыши (без ускорения системы).
    movement_x: f32,
    movement_y: f32,
    /// Игра просит захват мыши: курсор скрыт и не уходит из окна (камера).
    capture_wanted: bool,
    /// Захват действует сейчас (игра впереди): окно прячет курсор.
    capture_active: bool,
    /// Геймпады: состояние кадра.
    gamepads: Gamepads,
    /// Набранный с прошлого кадра текст (только печатные символы).
    typed: String,
    /// Первая половина символа UTF-16, ждущая вторую (эмодзи и редкие символы).
    pending_surrogate: Option<u16>,
}

impl Input {
    const EMPTY: Input = Input {
        down: [0; 4],
        pressed: [0; 4],
        mouse_x: 0.0,
        mouse_y: 0.0,
        close_requested: false,
        background: false,
        wheel: 0.0,
        movement_x: 0.0,
        movement_y: 0.0,
        capture_wanted: false,
        capture_active: false,
        gamepads: Gamepads::NONE,
        typed: String::new(),
        pending_surrogate: None,
    };

    pub(crate) fn set_key(&mut self, code: u8, is_down: bool) {
        let (word, bit) = (usize::from(code / 64), 1u64 << (code % 64));
        if is_down {
            if self.down[word] & bit == 0 {
                self.pressed[word] |= bit;
            }
            self.down[word] |= bit;
        } else {
            self.down[word] &= !bit;
        }
    }

    #[cfg_attr(not(any(windows, flick_check_windows)), allow(dead_code))]
    pub(crate) fn release_all(&mut self) {
        self.down = [0; 4];
    }

    pub(crate) fn turn_wheel(&mut self, notches: f32) {
        self.wheel += notches;
    }

    pub(crate) fn add_movement(&mut self, x: f32, y: f32) {
        self.movement_x += x;
        self.movement_y += y;
    }

    #[cfg_attr(not(any(windows, flick_check_windows)), allow(dead_code))]
    pub(crate) fn is_capturing(&self) -> bool {
        self.capture_active
    }

    /// Набранный символ — кусок UTF-16 из сообщения окна. Управляющие символы (Backspace,
    /// Enter, Tab, Escape) не текст: их игра узнаёт как клавиши.
    #[cfg_attr(not(any(windows, flick_check_windows)), allow(dead_code))]
    pub(crate) fn type_unit(&mut self, unit: u16) {
        let character = match (self.pending_surrogate.take(), unit) {
            (_, 0xD800..=0xDBFF) => {
                self.pending_surrogate = Some(unit);
                return;
            }
            (Some(high), 0xDC00..=0xDFFF) => {
                char::decode_utf16([high, unit]).next().and_then(Result::ok)
            }
            (_, 0xDC00..=0xDFFF) => None,
            (_, unit) => char::from_u32(u32::from(unit)),
        };
        if let Some(character) = character {
            self.type_character(character);
        }
    }

    pub(crate) fn type_character(&mut self, character: char) {
        if !character.is_control() {
            self.typed.push(character);
        }
    }

    /// Начало нового кадра: «с прошлого кадра» — заново.
    fn start_frame(&mut self) {
        self.typed.clear();
        self.pressed = [0; 4];
        self.wheel = 0.0;
        self.movement_x = 0.0;
        self.movement_y = 0.0;
    }

    pub(crate) fn move_mouse(&mut self, x: f32, y: f32) {
        self.mouse_x = x;
        self.mouse_y = y;
    }

    pub(crate) fn request_close(&mut self) {
        self.close_requested = true;
    }

    fn has(bits: &[u64; 4], code: u8) -> bool {
        bits[usize::from(code / 64)] & (1u64 << (code % 64)) != 0
    }
}

/// Открытый экран.
struct Screen {
    /// Размер окна (точек), с которым его открыли.
    width: u32,
    height: u32,
    /// Размер последнего показанного кадра: мышь пересчитывается в его точки.
    frame_width: u32,
    frame_height: u32,
    frames_shown: u64,
    /// Когда показать следующий кадр, пока игра в фоне (предел фоновых кадров).
    background_deadline: Option<Instant>,
    backend: Backend,
}

enum Backend {
    Headless {
        capture: Option<String>,
        frame_limit: Option<u64>,
    },
    #[cfg(any(windows, flick_check_windows))]
    Window(windows::Window),
}

thread_local! {
    static SCREEN: RefCell<Option<Screen>> = const { RefCell::new(None) };
    static INPUT: RefCell<Input> = const { RefCell::new(Input::EMPTY) };
}

/// Работа с экраном потока.
fn with_screen<R>(work: impl FnOnce(&mut Option<Screen>) -> R) -> R {
    SCREEN.with(|screen| work(&mut screen.borrow_mut()))
}

/// Работа с вводом потока. Обработчик окна вызывается внутри `pump_messages`, когда замок
/// экрана уже отпущен, поэтому замки не пересекаются.
pub(crate) fn with_input<R>(work: impl FnOnce(&mut Input) -> R) -> R {
    INPUT.with(|input| work(&mut input.borrow_mut()))
}

/// Сколько кадров показано каким путём за работу процесса (для `flick run --time`): окном
/// (gdi32), видеокартой прямо в окно (Vulkan), без окна.
static FRAMES_BY_WINDOW: AtomicU64 = AtomicU64::new(0);
static FRAMES_BY_VIDEO_CARD: AtomicU64 = AtomicU64::new(0);
static FRAMES_WITHOUT_WINDOW: AtomicU64 = AtomicU64::new(0);

/// Кадры по путям: окном, видеокартой, без окна.
pub fn frame_counts() -> (u64, u64, u64) {
    (
        FRAMES_BY_WINDOW.load(Ordering::Relaxed),
        FRAMES_BY_VIDEO_CARD.load(Ordering::Relaxed),
        FRAMES_WITHOUT_WINDOW.load(Ordering::Relaxed),
    )
}

/// Только экраны без окон (проверки `flick test`: окна не всплывают).
static ONLY_HEADLESS: AtomicBool = AtomicBool::new(false);

/// С этого момента экраны процесса — без окон.
pub fn use_only_headless_screens() {
    ONLY_HEADLESS.store(true, Ordering::Relaxed);
}

fn headless_wanted() -> bool {
    !cfg!(windows)
        || ONLY_HEADLESS.load(Ordering::Relaxed)
        || std::env::var("FLICK_SCREEN").is_ok_and(|value| value == "headless")
}

/// Открывает экран `width × height` точек с заголовком `title`.
pub fn open(width: u32, height: u32, title: &str) -> Result<(), ScreenError> {
    if with_screen(|screen| screen.is_some()) {
        return Err(ScreenError::AlreadyOpen);
    }
    if width == 0 || height == 0 || width > 16384 || height > 16384 {
        return Err(ScreenError::Failed);
    }
    with_input(|input| *input = Input::EMPTY);
    // Экран без окна: `FLICK_SCREEN_TYPING` — текст, «набранный» к первому кадру (проверки).
    if headless_wanted()
        && let Ok(typing) = std::env::var("FLICK_SCREEN_TYPING")
    {
        simulate_typing(&typing);
    }
    let backend = if headless_wanted() {
        Backend::Headless {
            capture: std::env::var("FLICK_SCREEN_CAPTURE").ok(),
            frame_limit: std::env::var("FLICK_SCREEN_FRAMES")
                .ok()
                .and_then(|value| value.parse().ok()),
        }
    } else {
        open_window(width, height, title)?
    };
    with_screen(|screen| {
        *screen = Some(Screen {
            width,
            height,
            frame_width: width,
            frame_height: height,
            frames_shown: 0,
            background_deadline: None,
            backend,
        })
    });
    Ok(())
}

#[cfg(any(windows, flick_check_windows))]
fn open_window(width: u32, height: u32, title: &str) -> Result<Backend, ScreenError> {
    windows::Window::open(width, height, title).map(Backend::Window)
}

#[cfg(not(any(windows, flick_check_windows)))]
fn open_window(_width: u32, _height: u32, _title: &str) -> Result<Backend, ScreenError> {
    Err(ScreenError::Unavailable)
}

/// Показывает кадр: `texels` — точки RGBA по строкам сверху вниз (красный — младший байт),
/// первые `width × height`; `srgb` — ступени уже в гамме sRGB (иначе — линейная яркость,
/// её кодирует показ). Картинка растягивается на всё окно. После показа принимает
/// сообщения окна: нажатия, сделанные до следующего кадра, видны следующему кадру.
pub fn show(texels: &[u32], width: u32, height: u32, srgb: bool) -> Result<(), ScreenError> {
    let count = width as usize * height as usize;
    let pixels = texels.get(..count).filter(|_| count > 0);
    let window = with_screen(|screen| -> Result<Option<Surface>, ScreenError> {
        let Some(screen) = screen.as_mut() else {
            return Err(ScreenError::NotOpen);
        };
        let Some(pixels) = pixels else {
            return Err(ScreenError::Failed);
        };
        screen.frame_width = width;
        screen.frame_height = height;
        screen.frames_shown += 1;
        with_input(Input::start_frame);
        match &screen.backend {
            Backend::Headless {
                capture,
                frame_limit,
            } => {
                FRAMES_WITHOUT_WINDOW.fetch_add(1, Ordering::Relaxed);
                if let Some(path) = capture {
                    // Запись кадра — для проверки; ошибка файла не мешает игре.
                    let _ = std::fs::write(path, bitmap_file(pixels, width, height, srgb));
                }
                if frame_limit.is_some_and(|limit| screen.frames_shown >= limit) {
                    with_input(Input::request_close);
                }
                Ok(None)
            }
            #[cfg(any(windows, flick_check_windows))]
            Backend::Window(window) => {
                FRAMES_BY_WINDOW.fetch_add(1, Ordering::Relaxed);
                Ok(Some(window.clone()))
            }
        }
    })?;
    // Окно рисуется и принимает сообщения без замка экрана: обработчик сообщений берёт
    // только замок ввода.
    #[cfg(any(windows, flick_check_windows))]
    if let (Some(window), Some(pixels)) = (window, pixels) {
        window.present(pixels, width, height, srgb)?;
        window.pump_messages();
    }
    #[cfg(not(any(windows, flick_check_windows)))]
    let _: Option<Surface> = window;
    finish_frame();
    Ok(())
}

#[cfg(any(windows, flick_check_windows))]
type Surface = windows::Window;

/// Без окон показывать некуда: окна не бывает.
#[cfg(not(any(windows, flick_check_windows)))]
enum Surface {}

/// `HINSTANCE` и `HWND` окна экрана этого потока (`None` — экран без окна или закрыт): через
/// них видеокарта выводит кадр сама (`frame_shown_elsewhere`).
pub fn window_handles() -> Option<(usize, usize)> {
    with_screen(|screen| match &screen.as_ref()?.backend {
        #[cfg(any(windows, flick_check_windows))]
        Backend::Window(window) => Some(window.handles()),
        Backend::Headless { .. } => None,
    })
}

/// Размер внутренней части окна (точек).
pub fn client_size() -> Option<(u32, u32)> {
    with_screen(|screen| match &screen.as_ref()?.backend {
        #[cfg(any(windows, flick_check_windows))]
        Backend::Window(window) => Some((window.client_size(false)?, window.client_size(true)?)),
        Backend::Headless { .. } => None,
    })
}

/// Кадр `width × height` показан мимо экрана (видеокартой прямо в окно): учёт кадра, как у
/// `show`, и сообщения окна.
pub fn frame_shown_elsewhere(width: u32, height: u32) -> Result<(), ScreenError> {
    FRAMES_BY_VIDEO_CARD.fetch_add(1, Ordering::Relaxed);
    let window = with_screen(|screen| -> Result<Option<Surface>, ScreenError> {
        let Some(screen) = screen.as_mut() else {
            return Err(ScreenError::NotOpen);
        };
        screen.frame_width = width;
        screen.frame_height = height;
        screen.frames_shown += 1;
        with_input(Input::start_frame);
        match &screen.backend {
            Backend::Headless { .. } => Ok(None),
            #[cfg(any(windows, flick_check_windows))]
            Backend::Window(window) => Ok(Some(window.clone())),
        }
    })?;
    #[cfg(any(windows, flick_check_windows))]
    if let Some(window) = window {
        window.pump_messages();
    }
    #[cfg(not(any(windows, flick_check_windows)))]
    let _: Option<Surface> = window;
    finish_frame();
    Ok(())
}

/// Предел кадров в секунду, пока игра в фоне: 100, если не задано иное
/// (`FLICK_SCREEN_BACKGROUND_RATE`, 0 — без предела). В Clutch OS — настройка системы и игры.
fn background_frame_rate() -> u32 {
    std::env::var("FLICK_SCREEN_BACKGROUND_RATE")
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(100)
}

/// Конец кадра: узнаёт, в фоне ли игра, и, если в фоне, ждёт до срока следующего кадра —
/// ровно `background_frame_rate()` кадров в секунду (срок идёт от прошлого срока, а не от
/// конца ожидания, поэтому погрешности не копятся).
fn finish_frame() {
    let deadline = with_screen(|screen| {
        let screen = screen.as_mut()?;
        let background = match &screen.backend {
            #[cfg(any(windows, flick_check_windows))]
            Backend::Window(window) => window.is_in_background(),
            Backend::Headless { .. } => with_input(|input| input.background),
        };
        // Захват мыши действует, пока игра впереди; в фоне курсор свободен.
        let (capture, was_capturing) = with_input(|input| {
            let was_capturing = input.capture_active;
            input.background = background;
            input.capture_active = input.capture_wanted && !background;
            (input.capture_active, was_capturing)
        });
        // Курсор держится в окне каждый кадр (окно могли сдвинуть); отпускается один раз —
        // чужие захваты других программ не трогаются.
        match &screen.backend {
            #[cfg(any(windows, flick_check_windows))]
            Backend::Window(window) if capture || was_capturing => window.confine_cursor(capture),
            _ => {
                let _ = (capture, was_capturing);
            }
        }
        update_gamepads(&screen.backend, background);
        let rate = background_frame_rate();
        if !background || rate == 0 {
            screen.background_deadline = None;
            return None;
        }
        let period = Duration::from_secs(1) / rate;
        let now = Instant::now();
        let next = match screen.background_deadline {
            // Опоздали больше чем на кадр — отсчёт заново, без череды кадров вдогонку.
            Some(previous) if previous + period > now => previous + period,
            Some(_) | None => now + period,
        };
        screen.background_deadline = Some(next);
        Some(next)
    });
    if let Some(deadline) = deadline {
        wait_until(deadline);
    }
}

/// Геймпады на новый кадр: в фоне молчат (и не вибрируют), иначе — опрос устройств.
fn update_gamepads(backend: &Backend, background: bool) {
    let fresh = if background {
        [GamepadState::default(); PLAYERS]
    } else {
        match backend {
            #[cfg(any(windows, flick_check_windows))]
            Backend::Window(_) => windows::poll_gamepads(),
            Backend::Headless { .. } => with_input(|input| input.gamepads.simulated),
        }
    };
    let changes = with_input(|input| {
        let gamepads = &mut input.gamepads;
        gamepads.update(fresh);
        let mut changes = Vec::new();
        for player in 0..PLAYERS {
            let wanted = if background || !gamepads.states[player].connected {
                (0.0, 0.0)
            } else {
                gamepads.vibration[player]
            };
            if wanted != gamepads.applied[player] {
                gamepads.applied[player] = wanted;
                changes.push((player, wanted));
            }
        }
        changes
    });
    match backend {
        #[cfg(any(windows, flick_check_windows))]
        Backend::Window(_) => {
            for (player, (low, high)) in changes {
                windows::set_vibration(player, low, high);
            }
        }
        Backend::Headless { .. } => {
            let _ = changes;
        }
    }
}

/// Подключён ли геймпад игрока `player` (0…3) — на этом кадре.
pub fn gamepad_connected(player: u32) -> bool {
    gamepad(player, |gamepads, player| gamepads.states[player].connected)
}

/// Нажата ли кнопка (номер варианта `GamepadButton`) у игрока.
pub fn gamepad_button_down(player: u32, button: u32) -> bool {
    gamepad(player, |gamepads, player| {
        button < 16 && gamepads.states[player].buttons & (1 << button) != 0
    })
}

/// Нажималась ли кнопка с прошлого кадра.
pub fn gamepad_button_pressed(player: u32, button: u32) -> bool {
    gamepad(player, |gamepads, player| {
        button < 16 && gamepads.pressed[player] & (1 << button) != 0
    })
}

/// Ось: 0, 1 — левый стик (x, y), 2, 3 — правый, 4, 5 — левый и правый курки.
pub fn gamepad_axis(player: u32, axis: u32) -> f32 {
    gamepad(player, |gamepads, player| {
        gamepads.states[player]
            .axes
            .get(axis as usize)
            .copied()
            .unwrap_or(0.0)
    })
}

/// Вибрация игрока: низкий (сильный) и высокий (лёгкий) моторы, 0…1; с конца кадра.
pub fn gamepad_vibrate(player: u32, low: f32, high: f32) {
    let clamp = |value: f32| {
        if value.is_nan() {
            0.0
        } else {
            value.clamp(0.0, 1.0)
        }
    };
    if (player as usize) < PLAYERS {
        with_input(|input| input.gamepads.vibration[player as usize] = (clamp(low), clamp(high)));
    }
}

/// Геймпад для проверок экрана без окна: его увидит следующий кадр.
pub fn simulate_gamepad(player: u32, state: GamepadState) {
    if (player as usize) < PLAYERS {
        with_input(|input| input.gamepads.simulated[player as usize] = state);
    }
}

fn gamepad<R: Default>(player: u32, read: impl FnOnce(&Gamepads, usize) -> R) -> R {
    if (player as usize) >= PLAYERS {
        return R::default();
    }
    with_input(|input| read(&input.gamepads, player as usize))
}

/// Ждёт до `deadline`: сон до последней миллисекунды, затем короткие уступки ядра — так
/// срок держится точно, а процессор почти не занят.
fn wait_until(deadline: Instant) {
    let now = Instant::now();
    if deadline > now + Duration::from_millis(2) {
        std::thread::sleep(deadline - now - Duration::from_millis(1));
    }
    while Instant::now() < deadline {
        std::thread::yield_now();
    }
}

/// Щелчки колеса мыши с прошлого кадра (вверх — больше нуля; бывают и доли щелчка).
pub fn mouse_wheel() -> f32 {
    with_input(|input| input.wheel)
}

/// Движение мыши с прошлого кадра в единицах мыши (без ускорения системы; не упирается в край
/// экрана): `vertical` — вниз, иначе вправо.
pub fn mouse_movement(vertical: bool) -> f32 {
    with_input(|input| {
        if vertical {
            input.movement_y
        } else {
            input.movement_x
        }
    })
}

/// Текст, набранный с прошлого кадра: буквы по раскладке, с Shift, русские, эмодзи — только
/// печатные символы.
pub fn typed_text() -> String {
    with_input(|input| input.typed.clone())
}

/// Набор текста для проверок экрана без окна: его увидит этот кадр.
pub fn simulate_typing(text: &str) {
    with_input(|input| {
        text.chars()
            .for_each(|character| input.type_character(character))
    });
}

/// Захват мыши: курсор скрыт и не уходит из окна, пока игра впереди (с конца этого кадра).
pub fn capture_mouse(wanted: bool) {
    with_input(|input| input.capture_wanted = wanted);
}

/// Колесо и движение для проверок экрана без окна.
pub fn simulate_mouse_wheel_and_movement(notches: f32, x: f32, y: f32) {
    with_input(|input| {
        input.turn_wheel(notches);
        input.add_movement(x, y);
    });
}

/// В фоне ли игра: окно свёрнуто или впереди другое окно (на прошлом кадре).
pub fn is_in_background() -> bool {
    with_input(|input| input.background)
}

/// Фон для проверок экрана без окна.
pub fn simulate_background(background: bool) {
    with_input(|input| input.background = background);
}

/// Открыт ли экран и не попросил ли пользователь его закрыть.
pub fn is_open() -> bool {
    with_screen(|screen| screen.is_some()) && !with_input(|input| input.close_requested)
}

/// Нажата ли клавиша (номер варианта `Key`) сейчас.
pub fn is_key_down(key: u32) -> bool {
    let code = key_code(key);
    code != 0 && with_input(|input| Input::has(&input.down, code))
}

/// Нажималась ли клавиша с прошлого кадра.
pub fn was_key_pressed(key: u32) -> bool {
    let code = key_code(key);
    code != 0 && with_input(|input| Input::has(&input.pressed, code))
}

/// Мышь в точках последнего показанного кадра: `vertical` — `y`, иначе `x`.
pub fn mouse(vertical: bool) -> f32 {
    let (mouse_x, mouse_y) = with_input(|input| (input.mouse_x, input.mouse_y));
    with_screen(|screen| {
        let Some(screen) = screen.as_ref() else {
            return 0.0;
        };
        let area = match &screen.backend {
            #[cfg(any(windows, flick_check_windows))]
            Backend::Window(window) => window
                .client_size(false)
                .zip(window.client_size(true))
                .unwrap_or((screen.width, screen.height)),
            Backend::Headless { .. } => (screen.width, screen.height),
        };
        // Кадр вписан в окно с полосами по краям: мышь — в точках кадра.
        let (left, top, width, height) =
            fit(screen.frame_width, screen.frame_height, area.0, area.1);
        if width == 0 || height == 0 {
            return 0.0;
        }
        if vertical {
            (mouse_y - top as f32) * screen.frame_height as f32 / height as f32
        } else {
            (mouse_x - left as f32) * screen.frame_width as f32 / width as f32
        }
    })
}

/// Где кадр `frame_width × frame_height` в области `area_width × area_height`: целиком, с
/// сохранением пропорций, посередине (по краям — полосы). Ответ — левый край, верх, ширина,
/// высота.
pub fn fit(
    frame_width: u32,
    frame_height: u32,
    area_width: u32,
    area_height: u32,
) -> (i32, i32, u32, u32) {
    if frame_width == 0 || frame_height == 0 {
        return (0, 0, area_width, area_height);
    }
    let scale = (f64::from(area_width) / f64::from(frame_width))
        .min(f64::from(area_height) / f64::from(frame_height));
    let width = ((f64::from(frame_width) * scale).round() as u32).min(area_width);
    let height = ((f64::from(frame_height) * scale).round() as u32).min(area_height);
    (
        ((area_width - width) / 2) as i32,
        ((area_height - height) / 2) as i32,
        width,
        height,
    )
}

/// Закрывает экран (окно исчезает). Закрыть закрытый — ничего не делает.
pub fn close() {
    let taken = with_screen(Option::take);
    if let Some(screen) = taken {
        match screen.backend {
            Backend::Headless { .. } => {}
            #[cfg(any(windows, flick_check_windows))]
            Backend::Window(window) => window.destroy(),
        }
    }
    with_input(|input| *input = Input::EMPTY);
}

/// Нажатие для проверок экрана без окна: как будто клавишу нажали (`true`) или отпустили.
pub fn simulate_key(key: u32, is_down: bool) {
    let code = key_code(key);
    if code != 0 {
        with_input(|input| input.set_key(code, is_down));
    }
}

/// Мышь для проверок экрана без окна: место в точках окна.
pub fn simulate_mouse(x: f32, y: f32) {
    with_input(|input| input.move_mouse(x, y));
}

/// Таблица перевода линейной яркости в ступени sRGB (по ступени линейной яркости).
pub(crate) fn linear_to_srgb_table() -> [u8; 256] {
    let mut table = [0u8; 256];
    for (level, entry) in table.iter_mut().enumerate() {
        let linear = level as f64 / 255.0;
        let encoded = if linear <= 0.003_130_8 {
            linear * 12.92
        } else {
            1.055 * linear.powf(1.0 / 2.4) - 0.055
        };
        *entry = (encoded * 255.0).round().clamp(0.0, 255.0) as u8;
    }
    table
}

/// Точка RGBA (красный — младший байт) → BGRA для картинок Windows, с кодированием sRGB.
pub(crate) fn to_bgra(pixel: u32, table: Option<&[u8; 256]>) -> u32 {
    let [mut red, mut green, mut blue, _] = pixel.to_le_bytes();
    if let Some(table) = table {
        red = table[usize::from(red)];
        green = table[usize::from(green)];
        blue = table[usize::from(blue)];
    }
    u32::from_le_bytes([blue, green, red, 255])
}

/// Кадр файлом BMP (32 бита, строки сверху вниз).
fn bitmap_file(pixels: &[u32], width: u32, height: u32, srgb: bool) -> Vec<u8> {
    let table = (!srgb).then(linear_to_srgb_table);
    let data_size = pixels.len() * 4;
    let mut file = Vec::with_capacity(54 + data_size);
    file.extend_from_slice(b"BM");
    file.extend_from_slice(&((54 + data_size) as u32).to_le_bytes());
    file.extend_from_slice(&0u32.to_le_bytes());
    file.extend_from_slice(&54u32.to_le_bytes());
    file.extend_from_slice(&40u32.to_le_bytes());
    file.extend_from_slice(&(width as i32).to_le_bytes());
    file.extend_from_slice(&(-(height as i32)).to_le_bytes());
    file.extend_from_slice(&1u16.to_le_bytes());
    file.extend_from_slice(&32u16.to_le_bytes());
    file.extend_from_slice(&[0; 24]);
    for pixel in pixels {
        file.extend_from_slice(&to_bgra(*pixel, table.as_ref()).to_le_bytes());
    }
    file
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_have_distinct_codes() {
        let mut seen = std::collections::HashSet::new();
        for (name, code) in KEYS {
            assert!(code == 0 || seen.insert(code), "{name} repeats a code");
        }
    }

    #[test]
    fn a_headless_screen_counts_frames_and_keys() {
        if !headless_wanted() {
            return;
        }
        close();
        assert_eq!(show(&[0], 1, 1, true), Err(ScreenError::NotOpen));
        open(4, 2, "test").unwrap();
        assert_eq!(open(4, 2, "again"), Err(ScreenError::AlreadyOpen));
        assert!(is_open());
        let space = KEYS.iter().position(|(name, _)| *name == "Space").unwrap() as u32;
        simulate_key(space, true);
        assert!(is_key_down(space) && was_key_pressed(space));
        show(&[0xFF00_00FF; 8], 4, 2, true).unwrap();
        assert!(is_key_down(space) && !was_key_pressed(space));
        simulate_key(space, false);
        assert!(!is_key_down(space));
        assert_eq!(show(&[0; 3], 4, 2, true), Err(ScreenError::Failed));
        close();
        assert!(!is_open());
    }

    #[test]
    fn frames_in_the_background_are_limited_to_a_hundred_per_second() {
        if !headless_wanted() {
            return;
        }
        close();
        open(2, 2, "test").unwrap();
        let pixels = [0u32; 4];
        show(&pixels, 2, 2, true).unwrap();
        assert!(!is_in_background());
        simulate_background(true);
        show(&pixels, 2, 2, true).unwrap();
        let started = Instant::now();
        for _ in 0..10 {
            show(&pixels, 2, 2, true).unwrap();
        }
        let elapsed = started.elapsed();
        // Headless-экран сам не знает про фон — фон задан проверкой и держится.
        assert!(is_in_background());
        assert!(
            elapsed >= Duration::from_millis(99) && elapsed < Duration::from_millis(200),
            "{elapsed:?}"
        );
        close();
    }

    #[test]
    fn wheel_and_movement_add_up_until_the_next_frame() {
        if !headless_wanted() {
            return;
        }
        close();
        open(2, 2, "test").unwrap();
        simulate_mouse_wheel_and_movement(1.0, 3.0, -2.0);
        simulate_mouse_wheel_and_movement(0.5, 4.0, 1.0);
        assert_eq!(mouse_wheel(), 1.5);
        assert_eq!((mouse_movement(false), mouse_movement(true)), (7.0, -1.0));
        capture_mouse(true);
        show(&[0; 4], 2, 2, true).unwrap();
        assert_eq!(mouse_wheel(), 0.0);
        assert_eq!(mouse_movement(false), 0.0);
        assert!(with_input(|input| input.is_capturing()));
        // В фоне захват снимается, а желание игры остаётся.
        simulate_background(true);
        show(&[0; 4], 2, 2, true).unwrap();
        assert!(!with_input(|input| input.is_capturing()));
        simulate_background(false);
        show(&[0; 4], 2, 2, true).unwrap();
        assert!(with_input(|input| input.is_capturing()));
        close();
    }

    #[test]
    fn gamepads_are_read_once_per_frame_and_fall_silent_in_the_background() {
        if !headless_wanted() {
            return;
        }
        close();
        open(2, 2, "test").unwrap();
        let mut pad = GamepadState {
            connected: true,
            buttons: 1,
            axes: [0.5, -0.25, 0.0, 0.0, 1.0, 0.0],
        };
        simulate_gamepad(2, pad);
        assert!(!gamepad_connected(2));
        show(&[0; 4], 2, 2, true).unwrap();
        assert!(gamepad_connected(2) && gamepad_button_down(2, 0) && gamepad_button_pressed(2, 0));
        assert_eq!((gamepad_axis(2, 1), gamepad_axis(2, 4)), (-0.25, 1.0));
        pad.buttons = 0b11;
        simulate_gamepad(2, pad);
        show(&[0; 4], 2, 2, true).unwrap();
        assert!(!gamepad_button_pressed(2, 0) && gamepad_button_pressed(2, 1));
        gamepad_vibrate(2, 2.0, 0.5);
        show(&[0; 4], 2, 2, true).unwrap();
        assert_eq!(with_input(|input| input.gamepads.applied[2]), (1.0, 0.5));
        simulate_background(true);
        show(&[0; 4], 2, 2, true).unwrap();
        assert!(!gamepad_connected(2) && !gamepad_button_down(2, 0));
        assert_eq!(with_input(|input| input.gamepads.applied[2]), (0.0, 0.0));
        assert!(!gamepad_connected(9));
        close();
    }

    #[test]
    fn frames_keep_their_proportions_inside_the_window() {
        // 16:9 в 16:9 — во всю область.
        assert_eq!(fit(640, 360, 1280, 720), (0, 0, 1280, 720));
        // 16:9 на мониторе 16:10 — полосы сверху и снизу.
        assert_eq!(fit(640, 360, 1920, 1200), (0, 60, 1920, 1080));
        // 4:3 на 16:9 — полосы слева и справа.
        assert_eq!(fit(800, 600, 1920, 1080), (240, 0, 1440, 1080));
    }

    #[test]
    fn typed_text_keeps_printable_characters_until_the_next_frame() {
        if !headless_wanted() {
            return;
        }
        close();
        open(2, 2, "test").unwrap();
        simulate_typing("Привет\u{8}\r!");
        // Эмодзи по Windows приходит двумя половинами UTF-16.
        with_input(|input| {
            for unit in "🎮".encode_utf16() {
                input.type_unit(unit);
            }
            input.type_unit(0xDC00);
        });
        assert_eq!(typed_text(), "Привет!🎮");
        show(&[0; 4], 2, 2, true).unwrap();
        assert_eq!(typed_text(), "");
        close();
    }

    #[test]
    fn frames_are_written_as_bitmaps_in_srgb() {
        let file = bitmap_file(&[0x8000_00FF, 0xFF80_8080], 2, 1, false);
        assert_eq!(&file[..2], b"BM");
        assert_eq!(file.len(), 54 + 8);
        // Красный 255 остаётся 255; линейные 128 → sRGB 188.
        assert_eq!(&file[54..58], &[0, 0, 255, 255]);
        assert_eq!(&file[58..62], &[188, 188, 188, 255]);
    }
}
