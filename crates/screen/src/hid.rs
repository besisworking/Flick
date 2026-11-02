//! Геймпады Sony в Windows: устройства HID напрямую (как это делает Steam). XInput их не
//! видит: он знает только геймпады Xbox.
//!
//! Служебный поток раз в 2 секунды ищет новые геймпады Sony (SetupAPI), на каждый — свой поток
//! чтения: он ждёт отчёты (`ReadFile`), разбирает их (`sony::parse`) и кладёт последнее
//! состояние; он же отправляет вибрацию, когда игра её меняет. Отключённый геймпад — поток
//! чтения кончается, гнездо освобождается.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::gamepads::GamepadState;
use crate::sony::{self, Model};

type Handle = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

/// `SP_DEVICE_INTERFACE_DATA`.
#[repr(C)]
struct DeviceInterfaceData {
    size: u32,
    class: Guid,
    flags: u32,
    reserved: usize,
}

/// `HIDD_ATTRIBUTES`.
#[repr(C)]
struct HidAttributes {
    size: u32,
    vendor: u16,
    product: u16,
    version: u16,
}

#[link(name = "hid")]
unsafe extern "system" {
    fn HidD_GetHidGuid(guid: *mut Guid);
    fn HidD_GetAttributes(device: Handle, attributes: *mut HidAttributes) -> u8;
    fn HidD_GetFeature(device: Handle, buffer: *mut c_void, length: u32) -> u8;
}

#[link(name = "setupapi")]
unsafe extern "system" {
    fn SetupDiGetClassDevsW(
        class: *const Guid,
        enumerator: *const u16,
        parent: Handle,
        flags: u32,
    ) -> Handle;
    fn SetupDiEnumDeviceInterfaces(
        set: Handle,
        device: *const c_void,
        class: *const Guid,
        index: u32,
        data: *mut DeviceInterfaceData,
    ) -> i32;
    fn SetupDiGetDeviceInterfaceDetailW(
        set: Handle,
        data: *const DeviceInterfaceData,
        detail: *mut c_void,
        detail_size: u32,
        required: *mut u32,
        device: *mut c_void,
    ) -> i32;
    fn SetupDiDestroyDeviceInfoList(set: Handle) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        security: *const c_void,
        disposition: u32,
        flags: u32,
        template: Handle,
    ) -> Handle;
    fn ReadFile(
        file: Handle,
        buffer: *mut c_void,
        size: u32,
        read: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    fn WriteFile(
        file: Handle,
        buffer: *const c_void,
        size: u32,
        written: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    fn CloseHandle(object: Handle) -> i32;
}

const PRESENT_INTERFACES: u32 = 0x12; // DIGCF_PRESENT | DIGCF_DEVICEINTERFACE
const READ_WRITE: u32 = 0xC000_0000;
const SHARE_READ_WRITE: u32 = 0x3;
const OPEN_EXISTING: u32 = 3;
const INVALID: isize = -1;

/// Открытый геймпад Sony.
struct Pad {
    /// Постоянный номер: по нему игра отправляет вибрацию.
    id: u64,
    path: Vec<u16>,
    state: Mutex<GamepadState>,
    connected: AtomicBool,
    /// Вибрация, которую нужно отправить: (сильный, лёгкий).
    rumble: Mutex<(f32, f32)>,
}

fn pads() -> &'static Mutex<Vec<Arc<Pad>>> {
    static PADS: OnceLock<Mutex<Vec<Arc<Pad>>>> = OnceLock::new();
    PADS.get_or_init(|| Mutex::new(Vec::new()))
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Запускает поиск геймпадов (один раз за работу процесса).
fn start_searching() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("flick-gamepads".to_string())
        .spawn(|| {
            loop {
                search();
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
        });
}

/// Подключённые геймпады Sony (приславшие хотя бы один отчёт) по порядку подключения:
/// номер и состояние.
pub(crate) fn states() -> Vec<(u64, GamepadState)> {
    start_searching();
    lock(pads())
        .iter()
        .filter(|pad| pad.connected.load(Ordering::Relaxed))
        .map(|pad| (pad.id, *lock(&pad.state)))
        .collect()
}

/// Вибрация геймпада Sony с номером `id`.
pub(crate) fn set_rumble(id: u64, low: f32, high: f32) {
    if let Some(pad) = lock(pads()).iter().find(|pad| pad.id == id) {
        *lock(&pad.rumble) = (low, high);
    }
}

/// Ищет новые геймпады Sony среди устройств HID.
fn search() {
    for path in hid_paths() {
        if lock(pads()).iter().any(|pad| pad.path == path) {
            continue;
        }
        let Some(model) = sony_model(&path) else {
            continue;
        };
        open(path, model);
    }
}

/// Пути всех устройств HID (с нулём в конце).
fn hid_paths() -> Vec<Vec<u16>> {
    let mut paths = Vec::new();
    // SAFETY: обычный перебор SetupAPI; список устройств освобождается в конце; подробности
    // интерфейса читаются в буфер нужного размера (выравнивание 4, `cbSize` = 8 на 64 битах).
    unsafe {
        let mut class = Guid::default();
        HidD_GetHidGuid(&mut class);
        let set = SetupDiGetClassDevsW(
            &class,
            std::ptr::null(),
            std::ptr::null_mut(),
            PRESENT_INTERFACES,
        );
        if set as isize == INVALID {
            return paths;
        }
        let mut index = 0;
        loop {
            let mut data = DeviceInterfaceData {
                size: std::mem::size_of::<DeviceInterfaceData>() as u32,
                class: Guid::default(),
                flags: 0,
                reserved: 0,
            };
            if SetupDiEnumDeviceInterfaces(set, std::ptr::null(), &class, index, &mut data) == 0 {
                break;
            }
            index += 1;
            let mut required = 0u32;
            SetupDiGetDeviceInterfaceDetailW(
                set,
                &data,
                std::ptr::null_mut(),
                0,
                &mut required,
                std::ptr::null_mut(),
            );
            if required < 8 {
                continue;
            }
            let mut detail = vec![0u32; (required as usize).div_ceil(4)];
            detail[0] = 8;
            if SetupDiGetDeviceInterfaceDetailW(
                set,
                &data,
                detail.as_mut_ptr().cast(),
                required,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ) == 0
            {
                continue;
            }
            // Путь — сразу за `cbSize` (4 байта), до нуля.
            let characters = (required as usize - 4) / 2;
            let start = detail.as_ptr().cast::<u8>().add(4).cast::<u16>();
            let wide = std::slice::from_raw_parts(start, characters);
            let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
            let mut path = wide[..end].to_vec();
            path.push(0);
            paths.push(path);
        }
        SetupDiDestroyDeviceInfoList(set);
    }
    paths
}

/// Модель геймпада Sony по пути устройства (`None` — не геймпад Sony).
fn sony_model(path: &[u16]) -> Option<Model> {
    // SAFETY: путь кончается нулём; без прав доступа — только спросить свойства.
    unsafe {
        let device = CreateFileW(
            path.as_ptr(),
            0,
            SHARE_READ_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        );
        if device as isize == INVALID {
            return None;
        }
        let mut attributes = HidAttributes {
            size: std::mem::size_of::<HidAttributes>() as u32,
            vendor: 0,
            product: 0,
            version: 0,
        };
        let found = HidD_GetAttributes(device, &mut attributes) != 0;
        CloseHandle(device);
        if !found || attributes.vendor != sony::VENDOR {
            return None;
        }
        sony::model(attributes.product)
    }
}

/// Открывает геймпад: ручка чтения и отдельная ручка записи (у синхронных ручек чтение и
/// запись идут по очереди — вибрация ждала бы отчёта), поток чтения.
fn open(path: Vec<u16>, model: Model) {
    let open_handle = || {
        // SAFETY: путь кончается нулём.
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                READ_WRITE,
                SHARE_READ_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        (handle as isize != INVALID).then_some(handle as usize)
    };
    let (Some(reader), Some(writer)) = (open_handle(), open_handle()) else {
        return;
    };
    // DualSense по Bluetooth присылает полные отчёты только после запроса калибровки
    // (отчёт свойств 0x05); по USB запрос безвреден.
    // Буфер запроса должен быть не короче самого длинного отчёта свойств устройства, а он
    // у USB и Bluetooth разный, поэтому длины пробуются по очереди. Если запрос не удастся,
    // простой отчёт тоже разбирается верно — в нём есть всё нужное игре.
    if model == Model::DualSense {
        for length in [41usize, 64, 78, 128] {
            let mut calibration = vec![0u8; length];
            calibration[0] = 0x05;
            // SAFETY: буфер на `length` байт, столько и сказано.
            let received = unsafe {
                HidD_GetFeature(
                    reader as Handle,
                    calibration.as_mut_ptr().cast(),
                    length as u32,
                )
            } != 0;
            if received {
                break;
            }
        }
    }
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let pad = Arc::new(Pad {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        path,
        state: Mutex::new(GamepadState::default()),
        connected: AtomicBool::new(false),
        rumble: Mutex::new((0.0, 0.0)),
    });
    lock(pads()).push(pad.clone());
    let _ = std::thread::Builder::new()
        .name("flick-gamepad".to_string())
        .spawn(move || read_reports(pad, model, reader, writer));
}

/// Поток чтения одного геймпада: отчёты → состояние; вибрация → отчёт вибрации.
fn read_reports(pad: Arc<Pad>, model: Model, reader: usize, writer: usize) {
    let mut buffer = [0u8; 128];
    let mut sent = (0.0f32, 0.0f32);
    let mut bluetooth = false;
    let mut sequence = 0u8;
    loop {
        let mut read = 0u32;
        // SAFETY: ручка открыта этим модулем; буфер на 128 байт (больше любого отчёта).
        let succeeded = unsafe {
            ReadFile(
                reader as Handle,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut read,
                std::ptr::null_mut(),
            )
        } != 0;
        if !succeeded || read == 0 {
            break;
        }
        let report = &buffer[..read as usize];
        // По USB отчёты ровно 64 байта; по Bluetooth — другой длины (Windows дополняет короткие
        // до самого длинного, 78) или с номерами 0x31 / 0x11.
        bluetooth |= matches!(report[0], 0x31 | 0x11) || report.len() != 64;
        if let Some(state) = sony::parse(model, report) {
            *lock(&pad.state) = state;
            pad.connected.store(true, Ordering::Relaxed);
        }
        let wanted = *lock(&pad.rumble);
        if wanted != sent
            && let Some(output) =
                sony::rumble_report(model, bluetooth, sequence, wanted.0, wanted.1)
        {
            sequence = sequence.wrapping_add(1) & 0x0F;
            let mut written = 0u32;
            // SAFETY: отдельная ручка записи; отчёт — байты этой функции.
            unsafe {
                WriteFile(
                    writer as Handle,
                    output.as_ptr().cast(),
                    output.len() as u32,
                    &mut written,
                    std::ptr::null_mut(),
                );
            }
            sent = wanted;
        }
    }
    pad.connected.store(false, Ordering::Relaxed);
    // Отключён: гнездо свободно, при следующем поиске его можно открыть снова.
    lock(pads()).retain(|other| !Arc::ptr_eq(other, &pad));
    // SAFETY: ручки открыты этим модулем и больше не используются.
    unsafe {
        CloseHandle(reader as Handle);
        CloseHandle(writer as Handle);
    }
}
