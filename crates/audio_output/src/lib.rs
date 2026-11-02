//! Вывод звука программы (`AudioOutput` во Flick): стерео, отсчёты `float32` от −1 до 1.
//!
//! Игра сама решает, когда смешивать: каждый кадр спрашивает `frames_wanted()` — сколько
//! моментов звука нужно, чтобы впереди был запас (`LATENCY`), — смешивает их (`Mixer`) и
//! отдаёт `write`. Звук копится в очереди; дальше его забирает:
//!
//! - **Windows** — поток вывода WASAPI (общий режим, перевод частоты — системой);
//! - **без звуковой карты** (другие системы, проверки, `FLICK_AUDIO=silent`) — никто: очередь
//!   «играет» по часам, а `FLICK_AUDIO_CAPTURE=путь.wav` записывает всё отданное в файл.
//!
//! Вывод принадлежит потоку, который его открыл (как экран): у каждой проверки свой.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[cfg(any(windows, flick_check_windows))]
mod windows;

/// Почему вывод не открылся (`AudioError` во Flick, варианты — в этом порядке).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioError {
    /// Выводить некуда (нет звуковой карты или системы звука).
    Unavailable,
    /// Вывод уже открыт: он один на программу.
    AlreadyOpen,
    /// Вывод не открыт.
    NotOpen,
    /// Система отказала.
    Failed,
}

/// Запас звука впереди: столько миллисекунд игра держит в очереди. Меньше — меньше задержка
/// между событием и звуком, больше — меньше риск паузы, если кадр затянулся.
pub const LATENCY_MILLISECONDS: u32 = 50;

/// Очередь между игрой и выводом.
pub(crate) struct Queue {
    /// Отсчёты стерео: левый, правый, левый…
    samples: VecDeque<f32>,
    /// Сколько моментов уже у звуковой карты и ещё не сыграно.
    pub(crate) device_frames: usize,
}

impl Queue {
    /// Забирает до `frames` моментов в `output` (по два отсчёта); ответ — сколько забрал.
    #[cfg_attr(not(any(windows, flick_check_windows)), allow(dead_code))]
    pub(crate) fn take_into(&mut self, output: &mut [f32]) -> usize {
        let frames = (output.len() / 2).min(self.samples.len() / 2);
        for sample in output.iter_mut().take(frames * 2) {
            *sample = self.samples.pop_front().unwrap_or(0.0);
        }
        frames
    }

    pub(crate) fn queued_frames(&self) -> usize {
        self.samples.len() / 2
    }
}

pub(crate) type SharedQueue = Arc<Mutex<Queue>>;

pub(crate) fn lock(queue: &SharedQueue) -> std::sync::MutexGuard<'_, Queue> {
    queue
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Открытый вывод.
struct Output {
    sample_rate: u32,
    queue: SharedQueue,
    backend: Backend,
}

enum Backend {
    Silent {
        started: Instant,
        /// Сколько моментов «сыграно» по часам.
        played: u64,
        capture: Option<(String, Vec<f32>)>,
    },
    #[cfg(any(windows, flick_check_windows))]
    Device(windows::Stream),
}

thread_local! {
    static OUTPUT: RefCell<Option<Output>> = const { RefCell::new(None) };
}

fn with_output<R>(work: impl FnOnce(&mut Option<Output>) -> R) -> R {
    OUTPUT.with(|output| work(&mut output.borrow_mut()))
}

/// Только вывод без звуковой карты (проверки `flick test`).
static ONLY_SILENT: AtomicBool = AtomicBool::new(false);

/// С этого момента вывод звука процесса — без звуковой карты.
pub fn use_only_silent_outputs() {
    ONLY_SILENT.store(true, Ordering::Relaxed);
}

fn silent_wanted() -> bool {
    !cfg!(windows)
        || ONLY_SILENT.load(Ordering::Relaxed)
        || std::env::var("FLICK_AUDIO").is_ok_and(|value| value == "silent")
}

/// Открывает вывод с частотой `sample_rate` моментов в секунду (48000 — обычная).
pub fn open(sample_rate: u32) -> Result<(), AudioError> {
    if with_output(|output| output.is_some()) {
        return Err(AudioError::AlreadyOpen);
    }
    if !(8000..=192_000).contains(&sample_rate) {
        return Err(AudioError::Failed);
    }
    let queue = Arc::new(Mutex::new(Queue {
        samples: VecDeque::with_capacity(sample_rate as usize * 2),
        device_frames: 0,
    }));
    let backend = if silent_wanted() {
        Backend::Silent {
            started: Instant::now(),
            played: 0,
            capture: std::env::var("FLICK_AUDIO_CAPTURE")
                .ok()
                .map(|path| (path, Vec::new())),
        }
    } else {
        open_device(sample_rate, queue.clone())?
    };
    with_output(|output| {
        *output = Some(Output {
            sample_rate,
            queue,
            backend,
        })
    });
    Ok(())
}

#[cfg(any(windows, flick_check_windows))]
fn open_device(sample_rate: u32, queue: SharedQueue) -> Result<Backend, AudioError> {
    windows::Stream::open(sample_rate, queue).map(Backend::Device)
}

#[cfg(not(any(windows, flick_check_windows)))]
fn open_device(_sample_rate: u32, _queue: SharedQueue) -> Result<Backend, AudioError> {
    Err(AudioError::Unavailable)
}

/// Без звуковой карты очередь «играет» по часам: забирает столько, сколько прошло времени.
// Без Windows у вывода один вид — сопоставление всегда удачно.
#[allow(irrefutable_let_patterns)]
fn play_by_clock(output: &mut Output) {
    let rate = output.sample_rate;
    if let Backend::Silent {
        started, played, ..
    } = &mut output.backend
    {
        let due = (started.elapsed().as_secs_f64() * f64::from(rate)) as u64;
        let frames = due.saturating_sub(*played) as usize;
        *played = due;
        let mut queue = lock(&output.queue);
        let taken = frames.min(queue.queued_frames()) * 2;
        queue.samples.drain(..taken);
    }
}

/// Сколько моментов звука нужно сейчас, чтобы впереди был запас `LATENCY_MILLISECONDS`
/// (0 — запаса хватает). Не открыт — 0.
pub fn frames_wanted() -> usize {
    with_output(|output| {
        let Some(output) = output.as_mut() else {
            return 0;
        };
        play_by_clock(output);
        let target = (output.sample_rate * LATENCY_MILLISECONDS / 1000) as usize;
        let queue = lock(&output.queue);
        target.saturating_sub(queue.queued_frames() + queue.device_frames)
    })
}

/// Отдаёт звук: `samples` — стерео (левый, правый…). Ответ — сколько моментов взято (очередь
/// держит не больше секунды; лишнее не берётся). Не открыт — 0.
pub fn write(samples: &[f32]) -> usize {
    with_output(|output| {
        let Some(output) = output.as_mut() else {
            return 0;
        };
        play_by_clock(output);
        let capacity = output.sample_rate as usize;
        let mut queue = lock(&output.queue);
        let frames = (samples.len() / 2).min(capacity.saturating_sub(queue.queued_frames()));
        let accepted = &samples[..frames * 2];
        queue
            .samples
            .extend(accepted.iter().map(|sample| sample.clamp(-1.0, 1.0)));
        drop(queue);
        if let Backend::Silent {
            capture: Some((_, captured)),
            ..
        } = &mut output.backend
        {
            captured.extend_from_slice(accepted);
        }
        frames
    })
}

/// Открыт ли вывод.
pub fn is_open() -> bool {
    with_output(|output| output.is_some())
}

/// Закрывает вывод: недоигранное пропадает; без звуковой карты — запись в файл, если просили.
pub fn close() {
    let taken = with_output(Option::take);
    let Some(output) = taken else {
        return;
    };
    match output.backend {
        Backend::Silent { capture, .. } => {
            if let Some((path, samples)) = capture {
                // Запись — для проверки; ошибка файла не мешает программе.
                let _ = std::fs::write(path, wave_file(&samples, output.sample_rate));
            }
        }
        #[cfg(any(windows, flick_check_windows))]
        Backend::Device(stream) => stream.stop(),
    }
}

/// Звук файлом WAV: стерео, 16 бит.
fn wave_file(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    let data_size = (samples.len() * 2) as u32;
    let mut file = Vec::with_capacity(44 + data_size as usize);
    file.extend_from_slice(b"RIFF");
    file.extend_from_slice(&(36 + data_size).to_le_bytes());
    file.extend_from_slice(b"WAVEfmt ");
    file.extend_from_slice(&16u32.to_le_bytes());
    file.extend_from_slice(&1u16.to_le_bytes()); // PCM
    file.extend_from_slice(&2u16.to_le_bytes()); // стерео
    file.extend_from_slice(&sample_rate.to_le_bytes());
    file.extend_from_slice(&(sample_rate * 4).to_le_bytes());
    file.extend_from_slice(&4u16.to_le_bytes());
    file.extend_from_slice(&16u16.to_le_bytes());
    file.extend_from_slice(b"data");
    file.extend_from_slice(&data_size.to_le_bytes());
    for sample in samples {
        let value = (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        file.extend_from_slice(&value.to_le_bytes());
    }
    file
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_silent_output_keeps_a_small_reserve_ahead() {
        if !silent_wanted() {
            return;
        }
        close();
        assert_eq!(write(&[0.0, 0.0]), 0);
        open(48000).unwrap();
        assert_eq!(open(48000), Err(AudioError::AlreadyOpen));
        // Запас — 50 мс: 2400 моментов.
        let wanted = frames_wanted();
        assert!((2390..=2400).contains(&wanted), "{wanted}");
        assert_eq!(write(&vec![0.25; wanted * 2]), wanted);
        assert!(frames_wanted() < 100);
        std::thread::sleep(std::time::Duration::from_millis(20));
        // Часы «сыграли» около 960 моментов.
        let wanted = frames_wanted();
        assert!((900..=1300).contains(&wanted), "{wanted}");
        close();
        assert!(!is_open());
        assert_eq!(frames_wanted(), 0);
    }

    #[test]
    fn captured_sound_is_a_stereo_wave_file() {
        let file = wave_file(&[1.0, -1.0, 0.5, 2.0], 44100);
        assert_eq!(&file[..4], b"RIFF");
        assert_eq!(&file[8..16], b"WAVEfmt ");
        assert_eq!(file.len(), 44 + 8);
        let first = i16::from_le_bytes([file[44], file[45]]);
        let second = i16::from_le_bytes([file[46], file[47]]);
        let fourth = i16::from_le_bytes([file[50], file[51]]);
        assert_eq!((first, second, fourth), (32767, -32767, 32767));
    }
}
