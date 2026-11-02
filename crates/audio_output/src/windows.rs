//! Вывод звука в Windows: WASAPI, общий режим. Объекты COM — указатели на таблицы функций;
//! номера функций и GUID — из заголовков Windows SDK (`mmdeviceapi.h`, `audioclient.h`).
//!
//! Поток вывода раз в 2 мс узнаёт, сколько места в буфере звуковой карты
//! (`GetCurrentPadding`), и переносит туда звук из очереди игры. Частоту игры переводит в
//! частоту устройства сама система (`AUTOCONVERTPCM`).

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::{AudioError, SharedQueue, lock};

type Object = *mut c_void;

#[repr(C)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const MM_DEVICE_ENUMERATOR_CLASS: Guid = Guid {
    data1: 0xBCDE_0395,
    data2: 0xE52F,
    data3: 0x467C,
    data4: [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
};
const MM_DEVICE_ENUMERATOR: Guid = Guid {
    data1: 0xA956_64D2,
    data2: 0x9614,
    data3: 0x4F35,
    data4: [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
};
const AUDIO_CLIENT: Guid = Guid {
    data1: 0x1CB9_AD4C,
    data2: 0xDBFA,
    data3: 0x4C32,
    data4: [0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2],
};
const AUDIO_RENDER_CLIENT: Guid = Guid {
    data1: 0xF294_ACFC,
    data2: 0x3146,
    data3: 0x4483,
    data4: [0xA7, 0xBF, 0xAD, 0xDC, 0xA7, 0xC2, 0x60, 0xE2],
};

/// `WAVEFORMATEX`: дробные 32 бита, стерео.
#[repr(C)]
struct WaveFormat {
    format_tag: u16,
    channels: u16,
    samples_per_second: u32,
    average_bytes_per_second: u32,
    block_align: u16,
    bits_per_sample: u16,
    extra_size: u16,
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoInitializeEx(reserved: *mut c_void, model: u32) -> i32;
    fn CoUninitialize();
    fn CoCreateInstance(
        class: *const Guid,
        outer: Object,
        context: u32,
        interface: *const Guid,
        object: *mut Object,
    ) -> i32;
}

const MULTITHREADED: u32 = 0;
const ALL_CONTEXTS: u32 = 0x17; // CLSCTX_ALL
const RENDER: u32 = 0; // eRender
const CONSOLE: u32 = 0; // eConsole
const SHARED_MODE: u32 = 0;
const AUTOCONVERT_PCM: u32 = 0x8000_0000;
const DEFAULT_QUALITY_RATE_CONVERSION: u32 = 0x0800_0000;
const IEEE_FLOAT: u16 = 3;
/// Буфер звуковой карты — 100 мс (в единицах по 100 нс).
const BUFFER_DURATION: i64 = 1_000_000;

/// Функция номер `index` в таблице объекта COM.
///
/// # Safety
/// `object` — живой объект COM, у которого функция с этим номером имеет подпись `F`.
unsafe fn method<F: Copy>(object: Object, index: usize) -> F {
    // SAFETY: первое слово объекта COM — указатель на таблицу функций.
    unsafe {
        let table = *(object as *const *const *const c_void);
        let function = *table.add(index);
        std::mem::transmute_copy::<*const c_void, F>(&function)
    }
}

/// `IUnknown::Release`.
unsafe fn release(object: Object) {
    if !object.is_null() {
        // SAFETY: номер 2 — `Release` у любого объекта COM.
        unsafe {
            let release: unsafe extern "system" fn(Object) -> u32 = method(object, 2);
            release(object);
        }
    }
}

/// Объекты WASAPI потока вывода.
struct Device {
    client: Object,
    render: Object,
    buffer_frames: u32,
}

// Объекты созданы в многопоточном режиме COM: ими можно пользоваться из потока вывода.
unsafe impl Send for Device {}

impl Device {
    fn open(sample_rate: u32) -> Result<Device, AudioError> {
        // SAFETY: обычная последовательность WASAPI; каждый полученный объект освобождается
        // при ошибке и в `Drop`.
        unsafe {
            let mut enumerator: Object = std::ptr::null_mut();
            if CoCreateInstance(
                &MM_DEVICE_ENUMERATOR_CLASS,
                std::ptr::null_mut(),
                ALL_CONTEXTS,
                &MM_DEVICE_ENUMERATOR,
                &mut enumerator,
            ) < 0
            {
                return Err(AudioError::Unavailable);
            }
            let get_default: unsafe extern "system" fn(Object, u32, u32, *mut Object) -> i32 =
                method(enumerator, 4);
            let mut endpoint: Object = std::ptr::null_mut();
            let found = get_default(enumerator, RENDER, CONSOLE, &mut endpoint);
            release(enumerator);
            if found < 0 || endpoint.is_null() {
                return Err(AudioError::Unavailable);
            }
            let activate: unsafe extern "system" fn(
                Object,
                *const Guid,
                u32,
                *const c_void,
                *mut Object,
            ) -> i32 = method(endpoint, 3);
            let mut client: Object = std::ptr::null_mut();
            let activated = activate(
                endpoint,
                &AUDIO_CLIENT,
                ALL_CONTEXTS,
                std::ptr::null(),
                &mut client,
            );
            release(endpoint);
            if activated < 0 || client.is_null() {
                return Err(AudioError::Failed);
            }
            let mut device = Device {
                client,
                render: std::ptr::null_mut(),
                buffer_frames: 0,
            };
            let format = WaveFormat {
                format_tag: IEEE_FLOAT,
                channels: 2,
                samples_per_second: sample_rate,
                average_bytes_per_second: sample_rate * 8,
                block_align: 8,
                bits_per_sample: 32,
                extra_size: 0,
            };
            let initialize: unsafe extern "system" fn(
                Object,
                u32,
                u32,
                i64,
                i64,
                *const WaveFormat,
                *const Guid,
            ) -> i32 = method(client, 3);
            if initialize(
                client,
                SHARED_MODE,
                AUTOCONVERT_PCM | DEFAULT_QUALITY_RATE_CONVERSION,
                BUFFER_DURATION,
                0,
                &format,
                std::ptr::null(),
            ) < 0
            {
                return Err(AudioError::Failed);
            }
            let buffer_size: unsafe extern "system" fn(Object, *mut u32) -> i32 = method(client, 4);
            if buffer_size(client, &mut device.buffer_frames) < 0 {
                return Err(AudioError::Failed);
            }
            let service: unsafe extern "system" fn(Object, *const Guid, *mut Object) -> i32 =
                method(client, 14);
            if service(client, &AUDIO_RENDER_CLIENT, &mut device.render) < 0
                || device.render.is_null()
            {
                return Err(AudioError::Failed);
            }
            let start: unsafe extern "system" fn(Object) -> i32 = method(client, 10);
            if start(client) < 0 {
                return Err(AudioError::Failed);
            }
            Ok(device)
        }
    }

    /// Переносит звук из очереди в буфер звуковой карты, сколько поместится.
    fn feed(&self, queue: &SharedQueue, scratch: &mut Vec<f32>) {
        // SAFETY: объекты живы, пока жив `Device`; буфер, выданный `GetBuffer`, —
        // `frames × 2` дробных, и он отдаётся назад `ReleaseBuffer` до следующего вызова.
        unsafe {
            let padding: unsafe extern "system" fn(Object, *mut u32) -> i32 =
                method(self.client, 6);
            let mut queued = 0;
            if padding(self.client, &mut queued) < 0 {
                return;
            }
            let free = self.buffer_frames.saturating_sub(queued) as usize;
            scratch.resize(free * 2, 0.0);
            let frames = {
                let mut queue = lock(queue);
                let frames = queue.take_into(scratch);
                queue.device_frames = queued as usize + frames;
                frames
            };
            if frames == 0 {
                return;
            }
            let get_buffer: unsafe extern "system" fn(Object, u32, *mut *mut u8) -> i32 =
                method(self.render, 3);
            let release_buffer: unsafe extern "system" fn(Object, u32, u32) -> i32 =
                method(self.render, 4);
            let mut data: *mut u8 = std::ptr::null_mut();
            if get_buffer(self.render, frames as u32, &mut data) < 0 || data.is_null() {
                return;
            }
            std::ptr::copy_nonoverlapping(scratch.as_ptr(), data.cast::<f32>(), frames * 2);
            release_buffer(self.render, frames as u32, 0);
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: объекты созданы `open` и больше не используются.
        unsafe {
            if !self.client.is_null() {
                let stop: unsafe extern "system" fn(Object) -> i32 = method(self.client, 11);
                stop(self.client);
            }
            release(self.render);
            release(self.client);
        }
    }
}

/// Поток вывода и знак остановки.
pub(crate) struct Stream {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Stream {
    pub(crate) fn open(sample_rate: u32, queue: SharedQueue) -> Result<Stream, AudioError> {
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = std::sync::mpsc::channel::<Result<(), AudioError>>();
        let thread_stop = stop.clone();
        let thread = std::thread::Builder::new()
            .name("flick-audio".to_string())
            .spawn(move || {
                // SAFETY: COM этого потока — до конца потока.
                unsafe {
                    CoInitializeEx(std::ptr::null_mut(), MULTITHREADED);
                }
                match Device::open(sample_rate) {
                    Ok(device) => {
                        let _ = sender.send(Ok(()));
                        let mut scratch = Vec::new();
                        while !thread_stop.load(Ordering::Relaxed) {
                            device.feed(&queue, &mut scratch);
                            std::thread::sleep(std::time::Duration::from_millis(2));
                        }
                        drop(device);
                    }
                    Err(error) => {
                        let _ = sender.send(Err(error));
                    }
                }
                // SAFETY: пара к `CoInitializeEx` выше.
                unsafe {
                    CoUninitialize();
                }
            })
            .map_err(|_| AudioError::Failed)?;
        match receiver.recv() {
            Ok(Ok(())) => Ok(Stream {
                stop,
                thread: Some(thread),
            }),
            Ok(Err(error)) => {
                let _ = thread.join();
                Err(error)
            }
            Err(_) => {
                let _ = thread.join();
                Err(AudioError::Failed)
            }
        }
    }

    pub(crate) fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
