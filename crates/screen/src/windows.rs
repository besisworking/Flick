//! Окно Windows: user32 (окно и сообщения), gdi32 (картинка), dwmapi (ожидание обновления
//! экрана). Без сторонних библиотек: подписи функций — из документации Windows.

use std::ffi::c_void;

use crate::gamepads::{self, GamepadState};
use crate::{Input, ScreenError, linear_to_srgb_table, to_bgra, with_input};

type Handle = *mut c_void;

#[repr(C)]
struct WindowClass {
    size: u32,
    style: u32,
    procedure: unsafe extern "system" fn(Handle, u32, usize, isize) -> isize,
    class_extra: i32,
    window_extra: i32,
    instance: Handle,
    icon: Handle,
    cursor: Handle,
    background: Handle,
    menu_name: *const u16,
    class_name: *const u16,
    small_icon: Handle,
}

#[repr(C)]
struct Message {
    window: Handle,
    message: u32,
    word_parameter: usize,
    long_parameter: isize,
    time: u32,
    point_x: i32,
    point_y: i32,
    private: u32,
}

#[repr(C)]
#[derive(Default)]
struct Point {
    x: i32,
    y: i32,
}

/// `RAWINPUTDEVICE`: какие устройства присылают «сырой» ввод окну.
#[repr(C)]
struct RawInputDevice {
    usage_page: u16,
    usage: u16,
    flags: u32,
    target: Handle,
}

/// `MONITORINFO`: весь монитор и его рабочая область (без панели задач).
#[repr(C)]
#[derive(Default)]
struct MonitorInformation {
    size: u32,
    monitor: Rectangle,
    work: Rectangle,
    flags: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Rectangle {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct BitmapInfo {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pixels_per_meter: i32,
    y_pixels_per_meter: i32,
    colors_used: u32,
    colors_important: u32,
    colors: [u32; 1],
}

#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterClassExW(class: *const WindowClass) -> u16;
    fn CreateWindowExW(
        extended_style: u32,
        class_name: *const u16,
        window_name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: Handle,
        menu: Handle,
        instance: Handle,
        parameter: *mut c_void,
    ) -> Handle;
    fn DefWindowProcW(window: Handle, message: u32, word: usize, long: isize) -> isize;
    fn PeekMessageW(
        message: *mut Message,
        window: Handle,
        filter_minimum: u32,
        filter_maximum: u32,
        remove: u32,
    ) -> i32;
    fn TranslateMessage(message: *const Message) -> i32;
    fn DispatchMessageW(message: *const Message) -> isize;
    fn GetDC(window: Handle) -> Handle;
    fn ReleaseDC(window: Handle, context: Handle) -> i32;
    fn GetClientRect(window: Handle, rectangle: *mut Rectangle) -> i32;
    fn AdjustWindowRect(rectangle: *mut Rectangle, style: u32, has_menu: i32) -> i32;
    fn DestroyWindow(window: Handle) -> i32;
    fn LoadCursorW(instance: Handle, name: *const u16) -> Handle;
    fn SetProcessDPIAware() -> i32;
    fn MapVirtualKeyW(code: u32, map_type: u32) -> u32;
    fn IsIconic(window: Handle) -> i32;
    fn GetWindowLongPtrW(window: Handle, index: i32) -> isize;
    fn SetWindowLongPtrW(window: Handle, index: i32, value: isize) -> isize;
    fn GetWindowRect(window: Handle, rectangle: *mut Rectangle) -> i32;
    fn SetWindowPos(
        window: Handle,
        after: Handle,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        flags: u32,
    ) -> i32;
    fn MonitorFromWindow(window: Handle, flags: u32) -> Handle;
    fn GetMonitorInfoW(monitor: Handle, information: *mut MonitorInformation) -> i32;
    fn ClipCursor(rectangle: *const Rectangle) -> i32;
    fn ClientToScreen(window: Handle, point: *mut Point) -> i32;
    fn SetCursor(cursor: Handle) -> Handle;
    fn RegisterRawInputDevices(devices: *const RawInputDevice, count: u32, size: u32) -> i32;
    fn GetRawInputData(
        input: Handle,
        command: u32,
        data: *mut c_void,
        size: *mut u32,
        header_size: u32,
    ) -> u32;
    fn GetForegroundWindow() -> Handle;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetStdHandle(which: u32) -> Handle;
    fn GetConsoleMode(console: Handle, mode: *mut u32) -> i32;
    fn SetConsoleMode(console: Handle, mode: u32) -> i32;
    fn GetModuleHandleW(name: *const u16) -> Handle;
    fn LoadLibraryA(name: *const std::ffi::c_char) -> Handle;
    fn GetProcAddress(module: Handle, name: *const std::ffi::c_char) -> *const c_void;
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn StretchDIBits(
        context: Handle,
        destination_x: i32,
        destination_y: i32,
        destination_width: i32,
        destination_height: i32,
        source_x: i32,
        source_y: i32,
        source_width: i32,
        source_height: i32,
        bits: *const c_void,
        info: *const BitmapInfo,
        usage: u32,
        operation: u32,
    ) -> i32;
    fn SetStretchBltMode(context: Handle, mode: i32) -> i32;
    fn PatBlt(context: Handle, x: i32, y: i32, width: i32, height: i32, operation: u32) -> i32;
}

#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmFlush() -> i32;
}

const WINDOW_STYLE: u32 = 0x00CF_0000; // WS_OVERLAPPEDWINDOW
const VISIBLE: u32 = 0x1000_0000; // WS_VISIBLE
const USE_DEFAULT: i32 = i32::MIN; // CW_USEDEFAULT
const REMOVE: u32 = 1; // PM_REMOVE
const ARROW: usize = 32512; // IDC_ARROW
const OWN_DEVICE_CONTEXT: u32 = 0x0020; // CS_OWNDC

const SET_FOCUS_LOST: u32 = 0x0008; // WM_KILLFOCUS
const CLOSE: u32 = 0x0010; // WM_CLOSE
const ERASE_BACKGROUND: u32 = 0x0014; // WM_ERASEBKGND
const KEY_DOWN: u32 = 0x0100;
const KEY_UP: u32 = 0x0101;
const SYSTEM_KEY_DOWN: u32 = 0x0104;
const SYSTEM_KEY_UP: u32 = 0x0105;
const MOUSE_MOVE: u32 = 0x0200;
const MOUSE_WHEEL: u32 = 0x020A;
const SYSTEM_CHARACTER: u32 = 0x0106; // WM_SYSCHAR
const CHARACTER: u32 = 0x0102; // WM_CHAR
const RAW_INPUT: u32 = 0x00FF; // WM_INPUT
const SET_CURSOR: u32 = 0x0020;
/// Курсор над внутренней частью окна (`HTCLIENT`).
const CLIENT_AREA: isize = 1;
/// `RID_INPUT` и размер `RAWINPUTHEADER` (64 бита).
const RAW_INPUT_DATA: u32 = 0x1000_0003;
const RAW_INPUT_HEADER_SIZE: u32 = 24;
const RAW_TYPE_MOUSE: u32 = 0;
const MOUSE_MOVE_ABSOLUTE: u16 = 0x1;
const LEFT_DOWN: u32 = 0x0201;
const LEFT_UP: u32 = 0x0202;
const RIGHT_DOWN: u32 = 0x0204;
const RIGHT_UP: u32 = 0x0205;
const MIDDLE_DOWN: u32 = 0x0207;
const MIDDLE_UP: u32 = 0x0208;

/// Открытое окно. Ручка — числом: окно принадлежит потоку, который его создал, и только он
/// показывает кадры (проверяется).
#[derive(Clone)]
pub(crate) struct Window {
    handle: usize,
    /// `HINSTANCE` программы — нужен Vulkan для поверхности окна.
    module: usize,
    thread: std::thread::ThreadId,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

impl Window {
    pub(crate) fn open(width: u32, height: u32, title: &str) -> Result<Window, ScreenError> {
        let class_name = wide("FlickScreen");
        let title = wide(title);
        // SAFETY: все указатели — на живые значения этой функции; строки кончаются нулём.
        unsafe {
            SetProcessDPIAware();
            let instance = GetModuleHandleW(std::ptr::null());
            let class = WindowClass {
                size: std::mem::size_of::<WindowClass>() as u32,
                style: OWN_DEVICE_CONTEXT,
                procedure: window_procedure,
                class_extra: 0,
                window_extra: 0,
                instance,
                icon: std::ptr::null_mut(),
                cursor: LoadCursorW(std::ptr::null_mut(), ARROW as *const u16),
                background: std::ptr::null_mut(),
                menu_name: std::ptr::null(),
                class_name: class_name.as_ptr(),
                small_icon: std::ptr::null_mut(),
            };
            // Повторная регистрация (второе окно за работу) отвечает ошибкой — класс уже есть.
            RegisterClassExW(&class);
            let mut frame = Rectangle {
                left: 0,
                top: 0,
                right: width as i32,
                bottom: height as i32,
            };
            AdjustWindowRect(&mut frame, WINDOW_STYLE, 0);
            let handle = CreateWindowExW(
                0,
                class_name.as_ptr(),
                title.as_ptr(),
                WINDOW_STYLE | VISIBLE,
                USE_DEFAULT,
                USE_DEFAULT,
                frame.right - frame.left,
                frame.bottom - frame.top,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null_mut(),
            );
            if handle.is_null() {
                return Err(ScreenError::Failed);
            }
            let window = Window {
                handle: handle as usize,
                module: instance as usize,
                thread: std::thread::current().id(),
            };
            // «Сырое» движение мыши (страница 1, устройство 2): без ускорения системы и без
            // упора в край экрана — для камеры.
            let mouse = RawInputDevice {
                usage_page: 1,
                usage: 2,
                flags: 0,
                target: handle,
            };
            RegisterRawInputDevices(&mouse, 1, std::mem::size_of::<RawInputDevice>() as u32);
            window.pump_messages();
            Ok(window)
        }
    }

    fn handle(&self) -> Handle {
        self.handle as Handle
    }

    /// Игра в фоне: окно свёрнуто или пользователь работает с другим окном (ввод идёт туда) —
    /// на любом мониторе. Активно ровно одно окно: то, с которым работают сейчас.
    pub(crate) fn is_in_background(&self) -> bool {
        // SAFETY: только вопросы о состоянии окон.
        unsafe { IsIconic(self.handle()) != 0 || GetForegroundWindow() != self.handle() }
    }

    /// Захват мыши: курсор не уходит из внутренней части окна (`true`) или свободен.
    pub(crate) fn confine_cursor(&self, confined: bool) {
        // SAFETY: окно живо; прямоугольник и точки — значения этой функции.
        unsafe {
            if !confined {
                ClipCursor(std::ptr::null());
                return;
            }
            let mut client = Rectangle::default();
            GetClientRect(self.handle(), &mut client);
            let mut top_left = Point {
                x: client.left,
                y: client.top,
            };
            let mut bottom_right = Point {
                x: client.right,
                y: client.bottom,
            };
            ClientToScreen(self.handle(), &mut top_left);
            ClientToScreen(self.handle(), &mut bottom_right);
            let screen_area = Rectangle {
                left: top_left.x,
                top: top_left.y,
                right: bottom_right.x,
                bottom: bottom_right.y,
            };
            ClipCursor(&screen_area);
        }
    }

    /// `HINSTANCE` и `HWND` числами — для вывода через Vulkan.
    pub(crate) fn handles(&self) -> (usize, usize) {
        (self.module, self.handle)
    }

    /// Рисует кадр на всё окно и ждёт обновления экрана.
    pub(crate) fn present(
        &self,
        pixels: &[u32],
        width: u32,
        height: u32,
        srgb: bool,
    ) -> Result<(), ScreenError> {
        if std::thread::current().id() != self.thread {
            return Err(ScreenError::Failed);
        }
        // Свёрнутое окно не видно: рисовать незачем (темп держит предел фоновых кадров).
        // SAFETY: только вопрос о состоянии окна.
        if unsafe { IsIconic(self.handle()) } != 0 {
            return Ok(());
        }
        let table = (!srgb).then(linear_to_srgb_table);
        let converted: Vec<u32> = pixels
            .iter()
            .map(|pixel| to_bgra(*pixel, table.as_ref()))
            .collect();
        let info = BitmapInfo {
            size: 40,
            width: width as i32,
            // Отрицательная высота — строки сверху вниз.
            height: -(height as i32),
            planes: 1,
            bit_count: 32,
            compression: 0,
            size_image: 0,
            x_pixels_per_meter: 0,
            y_pixels_per_meter: 0,
            colors_used: 0,
            colors_important: 0,
            colors: [0],
        };
        let mut client = Rectangle::default();
        // SAFETY: окно живо (его закрывает только `destroy` этого же потока); буфер точек
        // — `width × height` чисел, как сказано в заголовке картинки.
        unsafe {
            GetClientRect(self.handle(), &mut client);
            let context = GetDC(self.handle());
            if context.is_null() {
                return Err(ScreenError::Failed);
            }
            SetStretchBltMode(context, 3); // COLORONCOLOR: быстро, без сглаживания
            // Кадр — с прежними пропорциями посередине, по краям — чёрные полосы.
            let area_width = (client.right - client.left).max(0);
            let area_height = (client.bottom - client.top).max(0);
            let (left, top, frame_width, frame_height) =
                crate::fit(width, height, area_width as u32, area_height as u32);
            let (frame_width, frame_height) = (frame_width as i32, frame_height as i32);
            const BLACK: u32 = 0x0000_0042; // BLACKNESS
            if top > 0 {
                PatBlt(context, 0, 0, area_width, top, BLACK);
                let bottom = top + frame_height;
                PatBlt(context, 0, bottom, area_width, area_height - bottom, BLACK);
            }
            if left > 0 {
                PatBlt(context, 0, 0, left, area_height, BLACK);
                let right = left + frame_width;
                PatBlt(context, right, 0, area_width - right, area_height, BLACK);
            }
            StretchDIBits(
                context,
                left,
                top,
                frame_width,
                frame_height,
                0,
                0,
                width as i32,
                height as i32,
                converted.as_ptr().cast(),
                &info,
                0,           // DIB_RGB_COLORS
                0x00CC_0020, // SRCCOPY
            );
            ReleaseDC(self.handle(), context);
            DwmFlush();
        }
        Ok(())
    }

    /// Принимает все сообщения окна, накопившиеся с прошлого раза.
    pub(crate) fn pump_messages(&self) {
        if std::thread::current().id() != self.thread {
            return;
        }
        let mut message = std::mem::MaybeUninit::<Message>::zeroed();
        // SAFETY: `PeekMessageW` заполняет сообщение целиком, когда отвечает не нулём.
        unsafe {
            while PeekMessageW(message.as_mut_ptr(), std::ptr::null_mut(), 0, 0, REMOVE) != 0 {
                TranslateMessage(message.as_ptr());
                DispatchMessageW(message.as_ptr());
            }
        }
    }

    /// Размер внутренней части окна по оси (`vertical` — высота).
    pub(crate) fn client_size(&self, vertical: bool) -> Option<u32> {
        let mut client = Rectangle::default();
        // SAFETY: окно живо; прямоугольник — значение этой функции.
        let succeeded = unsafe { GetClientRect(self.handle(), &mut client) } != 0;
        let size = if vertical {
            client.bottom - client.top
        } else {
            client.right - client.left
        };
        (succeeded && size > 0).then_some(size as u32)
    }

    pub(crate) fn destroy(self) {
        self.confine_cursor(false);
        if std::thread::current().id() == self.thread {
            // SAFETY: окно создано этим потоком и больше не используется.
            unsafe {
                DestroyWindow(self.handle());
            }
            self.pump_messages();
        }
    }
}

/// Обработчик сообщений окна: меняет только состояние ввода.
unsafe extern "system" fn window_procedure(
    window: Handle,
    message: u32,
    word: usize,
    long: isize,
) -> isize {
    match message {
        CLOSE => {
            with_input(Input::request_close);
            return 0;
        }
        ERASE_BACKGROUND => return 1,
        SET_FOCUS_LOST => with_input(Input::release_all),
        KEY_DOWN | KEY_UP | SYSTEM_KEY_DOWN | SYSTEM_KEY_UP => {
            let is_down = matches!(message, KEY_DOWN | SYSTEM_KEY_DOWN);
            let scan_code = ((long >> 16) & 0xFF) as u32;
            let extended = (long >> 24) & 1 != 0;
            if let Some(code) = hid_code(word as u32, scan_code, extended) {
                with_input(|input| input.set_key(code, is_down));
            }
            if matches!(message, KEY_DOWN | KEY_UP) {
                return 0;
            }
            // Alt+Enter — окно ↔ весь экран (выбор пользователя, игра этого не знает).
            let alt_held = (long >> 29) & 1 != 0;
            let repeated = (long >> 30) & 1 != 0;
            if message == SYSTEM_KEY_DOWN && word == 0x0D && alt_held {
                if !repeated {
                    toggle_full_screen(window);
                }
                return 0;
            }
            // Прочие системные клавиши (Alt, F10) — дальше системе: Alt+F4 закрывает окно.
        }
        CHARACTER => {
            with_input(|input| input.type_unit(word as u16));
            return 0;
        }
        // Символ Alt+Enter — без звука ошибки системы.
        SYSTEM_CHARACTER if word == 0x0D => return 0,
        MOUSE_WHEEL => {
            let delta = ((word >> 16) & 0xFFFF) as u16 as i16;
            with_input(|input| input.turn_wheel(f32::from(delta) / 120.0));
            return 0;
        }
        RAW_INPUT => {
            if let Some((x, y)) = raw_mouse_movement(long) {
                with_input(|input| input.add_movement(x, y));
            }
            // Дальше — системе: она освобождает данные сообщения.
        }
        SET_CURSOR => {
            if long & 0xFFFF == CLIENT_AREA && with_input(|input| input.is_capturing()) {
                // SAFETY: пустой курсор — курсор скрыт, пока он над окном.
                unsafe {
                    SetCursor(std::ptr::null_mut());
                }
                return 1;
            }
        }
        MOUSE_MOVE => {
            let x = (long & 0xFFFF) as i16;
            let y = ((long >> 16) & 0xFFFF) as i16;
            with_input(|input| input.move_mouse(f32::from(x), f32::from(y)));
            return 0;
        }
        LEFT_DOWN | LEFT_UP => {
            with_input(|input| input.set_key(1, message == LEFT_DOWN));
            return 0;
        }
        RIGHT_DOWN | RIGHT_UP => {
            with_input(|input| input.set_key(2, message == RIGHT_DOWN));
            return 0;
        }
        MIDDLE_DOWN | MIDDLE_UP => {
            with_input(|input| input.set_key(3, message == MIDDLE_DOWN));
            return 0;
        }
        _ => {}
    }
    // SAFETY: прочие сообщения обрабатывает система, как у любого окна.
    unsafe { DefWindowProcW(window, message, word, long) }
}

std::thread_local! {
    /// Окно до перехода на весь экран: стиль и место (чтобы вернуть как было).
    static WINDOWED: std::cell::Cell<Option<(isize, Rectangle)>> = const { std::cell::Cell::new(None) };
}

/// Окно ↔ весь экран: окно без рамки ровно на весь монитор, на котором оно стоит. Кадр
/// видеокарты пересобирается под новый размер сам (размер окна сменился).
fn toggle_full_screen(window: Handle) {
    const STYLE: i32 = -16; // GWL_STYLE
    const POPUP: isize = 0x8000_0000u32 as i32 as isize; // WS_POPUP
    const SHOW_FRAME_CHANGE: u32 = 0x0020 | 0x0200 | 0x0004; // FRAMECHANGED | NOOWNERZORDER | NOZORDER
    // SAFETY: окно этого потока; структуры — значения этой функции.
    unsafe {
        match WINDOWED.with(std::cell::Cell::take) {
            Some((style, place)) => {
                SetWindowLongPtrW(window, STYLE, style);
                SetWindowPos(
                    window,
                    std::ptr::null_mut(),
                    place.left,
                    place.top,
                    place.right - place.left,
                    place.bottom - place.top,
                    SHOW_FRAME_CHANGE,
                );
            }
            None => {
                let mut information = MonitorInformation {
                    size: std::mem::size_of::<MonitorInformation>() as u32,
                    ..MonitorInformation::default()
                };
                if GetMonitorInfoW(MonitorFromWindow(window, 2), &mut information) == 0 {
                    return;
                }
                let style = GetWindowLongPtrW(window, STYLE);
                let mut place = Rectangle::default();
                GetWindowRect(window, &mut place);
                WINDOWED.with(|saved| saved.set(Some((style, place))));
                SetWindowLongPtrW(window, STYLE, POPUP | VISIBLE as isize);
                let monitor = information.monitor;
                SetWindowPos(
                    window,
                    std::ptr::null_mut(),
                    monitor.left,
                    monitor.top,
                    monitor.right - monitor.left,
                    monitor.bottom - monitor.top,
                    SHOW_FRAME_CHANGE,
                );
            }
        }
    }
}

/// Движение мыши из сообщения `WM_INPUT` (`None` — не мышь или положение, а не движение).
fn raw_mouse_movement(long: isize) -> Option<(f32, f32)> {
    // `RAWINPUT` мыши: заголовок 24 байта, затем `RAWMOUSE`: флаги (2 байта, выравнивание до
    // 4), кнопки (4), «сырые» кнопки (4), движение X (4) и Y (4), дополнительное (4).
    let mut data = [0u8; 64];
    let mut size = data.len() as u32;
    // SAFETY: буфер на `size` байт; Windows пишет не больше и сообщает, сколько.
    let written = unsafe {
        GetRawInputData(
            long as Handle,
            RAW_INPUT_DATA,
            data.as_mut_ptr().cast(),
            &mut size,
            RAW_INPUT_HEADER_SIZE,
        )
    };
    if written == u32::MAX || written < 48 {
        return None;
    }
    let read_u32 =
        |at: usize| u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]);
    if read_u32(0) != RAW_TYPE_MOUSE {
        return None;
    }
    let flags = u16::from_le_bytes([data[24], data[25]]);
    if flags & MOUSE_MOVE_ABSOLUTE != 0 {
        return None;
    }
    let x = read_u32(36) as i32;
    let y = read_u32(40) as i32;
    Some((x as f32, y as f32))
}

/// Код USB HID клавиши по виртуальному коду Windows. Буквы и цифры — по месту клавиши
/// (на русской раскладке «Ф» — это `A`).
fn hid_code(virtual_key: u32, scan_code: u32, extended: bool) -> Option<u8> {
    let code = match virtual_key {
        0x41..=0x5A => virtual_key - 0x41 + 4,  // A…Z
        0x31..=0x39 => virtual_key - 0x31 + 30, // 1…9
        0x30 => 39,
        0x0D => 40,
        0x1B => 41,
        0x08 => 42,
        0x09 => 43,
        0x20 => 44,
        0xBD => 45,
        0xBB => 46,
        0xDB => 47,
        0xDD => 48,
        0xDC => 49,
        0xBA => 51,
        0xDE => 52,
        0xC0 => 53,
        0xBC => 54,
        0xBE => 55,
        0xBF => 56,
        0x70..=0x7B => virtual_key - 0x70 + 58, // F1…F12
        0x2D => 73,
        0x24 => 74,
        0x21 => 75,
        0x2E => 76,
        0x23 => 77,
        0x22 => 78,
        0x27 => 79,
        0x25 => 80,
        0x28 => 81,
        0x26 => 82,
        0x10 => {
            // Shift: левый или правый — по коду клавиши.
            // SAFETY: простое преобразование кодов, без указателей.
            let side = unsafe { MapVirtualKeyW(scan_code, 3) }; // MAPVK_VSC_TO_VK_EX
            if side == 0xA1 { 229 } else { 225 }
        }
        0x11 => {
            if extended {
                228
            } else {
                224
            }
        }
        0x12 => {
            if extended {
                230
            } else {
                226
            }
        }
        _ => return None,
    };
    u8::try_from(code).ok()
}

// ----- Геймпады: XInput -----

/// `XINPUT_STATE`: номер пакета и состояние геймпада.
#[repr(C)]
#[derive(Default)]
struct XinputState {
    packet: u32,
    buttons: u16,
    left_trigger: u8,
    right_trigger: u8,
    left_x: i16,
    left_y: i16,
    right_x: i16,
    right_y: i16,
}

/// `XINPUT_VIBRATION`: скорости моторов 0…65535.
#[repr(C)]
struct XinputVibration {
    low: u16,
    high: u16,
}

type GetState = unsafe extern "system" fn(u32, *mut XinputState) -> u32;
type SetState = unsafe extern "system" fn(u32, *const XinputVibration) -> u32;

/// Функции XInput (`None` — XInput в системе нет: геймпадов нет).
fn xinput() -> Option<(GetState, SetState)> {
    static FUNCTIONS: std::sync::OnceLock<Option<(usize, usize)>> = std::sync::OnceLock::new();
    let (get, set) = (*FUNCTIONS.get_or_init(|| {
        for name in [c"xinput1_4.dll", c"xinput9_1_0.dll", c"xinput1_3.dll"] {
            // SAFETY: имена кончаются нулём; библиотека не выгружается до конца процесса.
            unsafe {
                let library = LoadLibraryA(name.as_ptr());
                if library.is_null() {
                    continue;
                }
                let get = GetProcAddress(library, c"XInputGetState".as_ptr());
                let set = GetProcAddress(library, c"XInputSetState".as_ptr());
                if !get.is_null() && !set.is_null() {
                    return Some((get as usize, set as usize));
                }
            }
        }
        None
    }))?;
    // SAFETY: адреса — функций XInput с этими подписями (документация Windows).
    unsafe {
        Some((
            std::mem::transmute::<usize, GetState>(get),
            std::mem::transmute::<usize, SetState>(set),
        ))
    }
}

/// Биты кнопок XInput по порядку `gamepads::BUTTONS`: A, B, X, Y, плечи, Back, Start, стики,
/// крестовина.
const XINPUT_BUTTONS: [u16; 14] = [
    0x1000, 0x2000, 0x4000, 0x8000, 0x0100, 0x0200, 0x0020, 0x0010, 0x0040, 0x0080, 0x0001, 0x0002,
    0x0004, 0x0008,
];

/// Мёртвые зоны стиков и порог курков — рекомендованные XInput.
const LEFT_DEAD_ZONE: f32 = 7849.0;
const RIGHT_DEAD_ZONE: f32 = 8689.0;
const TRIGGER_THRESHOLD: u8 = 30;

/// Кто в гнезде игрока: геймпад XInput (номер его гнезда) или Sony (номер устройства).
#[derive(Clone, Copy, PartialEq)]
enum SlotOwner {
    Empty,
    Xinput(usize),
    Sony(u64),
}

static SLOTS: std::sync::Mutex<[SlotOwner; gamepads::PLAYERS]> =
    std::sync::Mutex::new([SlotOwner::Empty; gamepads::PLAYERS]);

/// Опрос геймпадов: XInput (Xbox и совместимые) — на своих гнёздах, Sony (DualSense,
/// DualShock 4, через HID) — на свободных, по порядку подключения.
pub(crate) fn poll_gamepads() -> [GamepadState; gamepads::PLAYERS] {
    let mut result = poll_xinput();
    let mut owners = [SlotOwner::Empty; gamepads::PLAYERS];
    for (player, state) in result.iter().enumerate() {
        if state.connected {
            owners[player] = SlotOwner::Xinput(player);
        }
    }
    let free_slots: Vec<usize> = (0..gamepads::PLAYERS)
        .filter(|player| !result[*player].connected)
        .collect();
    let mut free = free_slots.into_iter();
    for (id, state) in crate::hid::states() {
        let Some(player) = free.next() else {
            break;
        };
        result[player] = state;
        owners[player] = SlotOwner::Sony(id);
    }
    *SLOTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = owners;
    result
}

/// Опрос геймпадов. Пустое гнездо опрашивается не чаще раза в секунду: у XInput опрос
/// неподключённого геймпада дорог (до миллисекунды).
fn poll_xinput() -> [GamepadState; gamepads::PLAYERS] {
    static LAST_PROBE: std::sync::Mutex<[Option<std::time::Instant>; gamepads::PLAYERS]> =
        std::sync::Mutex::new([None; gamepads::PLAYERS]);
    static CONNECTED: std::sync::Mutex<[bool; gamepads::PLAYERS]> =
        std::sync::Mutex::new([false; gamepads::PLAYERS]);
    let mut result = [GamepadState::default(); gamepads::PLAYERS];
    let Some((get_state, _)) = xinput() else {
        return result;
    };
    let mut probes = LAST_PROBE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut connected = CONNECTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = std::time::Instant::now();
    for player in 0..gamepads::PLAYERS {
        let due = probes[player]
            .is_none_or(|last| now.duration_since(last) >= std::time::Duration::from_secs(1));
        if !connected[player] && !due {
            continue;
        }
        let mut state = XinputState::default();
        // SAFETY: номер гнезда 0…3, состояние — значение этой функции.
        let status = unsafe { get_state(player as u32, &mut state) };
        connected[player] = status == 0;
        if !connected[player] {
            probes[player] = Some(now);
            continue;
        }
        let mut buttons = 0u16;
        for (index, bit) in XINPUT_BUTTONS.iter().enumerate() {
            if state.buttons & bit != 0 {
                buttons |= 1 << index;
            }
        }
        let (left_x, left_y) = gamepads::stick(state.left_x, state.left_y, LEFT_DEAD_ZONE);
        let (right_x, right_y) = gamepads::stick(state.right_x, state.right_y, RIGHT_DEAD_ZONE);
        result[player] = GamepadState {
            connected: true,
            buttons,
            axes: [
                left_x,
                left_y,
                right_x,
                right_y,
                gamepads::trigger(state.left_trigger, TRIGGER_THRESHOLD),
                gamepads::trigger(state.right_trigger, TRIGGER_THRESHOLD),
            ],
        };
    }
    result
}

/// Вибрация геймпада игрока (моторы 0…1).
pub(crate) fn set_vibration(player: usize, low: f32, high: f32) {
    let owner = SLOTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)[player];
    match owner {
        SlotOwner::Empty => {}
        SlotOwner::Sony(id) => crate::hid::set_rumble(id, low, high),
        SlotOwner::Xinput(slot) => set_xinput_vibration(slot, low, high),
    }
}

fn set_xinput_vibration(player: usize, low: f32, high: f32) {
    let Some((_, set_state)) = xinput() else {
        return;
    };
    let vibration = XinputVibration {
        low: (low * 65535.0) as u16,
        high: (high * 65535.0) as u16,
    };
    // SAFETY: номер гнезда 0…3, вибрация — значение этой функции.
    unsafe {
        set_state(player as u32, &vibration);
    }
}

/// Включает в консоли Windows цвета ANSI (`ENABLE_VIRTUAL_TERMINAL_PROCESSING`): без этого
/// старая консоль показывает `ESC[31m` как есть. Вывод не в консоль — ничего не меняется.
pub(crate) fn enable_console_colors() {
    const STANDARD_OUTPUT: u32 = -11i32 as u32;
    const VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;
    // SAFETY: функции консоли получают дескриптор стандартного вывода и место для режима;
    // неудача (вывод в файл) лишь возвращает 0.
    unsafe {
        let console = GetStdHandle(STANDARD_OUTPUT);
        let mut mode = 0u32;
        if !console.is_null() && GetConsoleMode(console, &mut mode) != 0 {
            SetConsoleMode(console, mode | VIRTUAL_TERMINAL_PROCESSING);
        }
    }
}
