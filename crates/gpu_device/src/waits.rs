//! Куда уходит время кадра у видеокарты (для `flick run --time`): сколько процессор ждал её
//! и сколько стоили сами вызовы. По этим числам видно, что держит частоту кадров.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Instant;

/// На что ушло время.
#[derive(Clone, Copy)]
pub enum Spent {
    /// Ожидание показа того же черёда (`Presenter`).
    EarlierFrames,
    /// Картинка окна (`vkAcquireNextImageKHR`).
    WindowPictures,
    /// Ожидание пачек (`finish_work`, самая старая пачка).
    Batches,
    /// Ожидание запуска с ожиданием и копий точек картинок процессору.
    SingleRuns,
    /// `vkQueueSubmit` (отправка списков команд).
    Submits,
    /// `vkQueuePresentKHR`.
    Presents,
    /// `Gpu.Run` целиком (запись или запуск).
    Kernels,
    /// `Gpu.Draw` целиком.
    Draws,
    /// `Screen.Show` видеокартой целиком.
    Shows,
    /// Обращения процессора к памяти видеокарты, которые не решились без замков.
    HostAccess,
}

const KINDS: usize = 10;
const NAMES: [&str; KINDS] = [
    "waiting for earlier frames",
    "waiting for window pictures",
    "waiting for batches",
    "waiting for single runs",
    "vkQueueSubmit",
    "vkQueuePresentKHR",
    "Gpu.Run",
    "Gpu.Draw",
    "Screen.Show",
    "slow host access",
];

/// Режим показа окна (`vulkan::PRESENT_MODE_…`; `u32::MAX` — окна не было).
pub(crate) static PRESENT_MODE: AtomicU32 = AtomicU32::new(u32::MAX);

static NANOSECONDS: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
static COUNTS: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];

/// Засекает `action`: `measure(Spent::Kernels, || ...)`.
pub fn measure<T>(spent: Spent, action: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = action();
    let nanoseconds = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
    NANOSECONDS[spent as usize].fetch_add(nanoseconds, Ordering::Relaxed);
    COUNTS[spent as usize].fetch_add(1, Ordering::Relaxed);
    result
}

/// Строки для `--time` (пусто — видеокарта не работала).
pub fn wait_report() -> Option<String> {
    let mut lines: Vec<String> = NAMES
        .iter()
        .enumerate()
        .filter_map(|(kind, name)| {
            let count = COUNTS[kind].load(Ordering::Relaxed);
            let nanoseconds = NANOSECONDS[kind].load(Ordering::Relaxed);
            (count > 0).then(|| {
                format!(
                    "  {name}: {:.1} ms, {count} times, {:.1} µs each",
                    nanoseconds as f64 / 1e6,
                    nanoseconds as f64 / 1e3 / count as f64
                )
            })
        })
        .collect();
    let mode = match PRESENT_MODE.load(Ordering::Relaxed) {
        crate::vulkan::PRESENT_MODE_MAILBOX => Some("mailbox (no waiting for the screen)"),
        crate::vulkan::PRESENT_MODE_IMMEDIATE => Some("immediate (no waiting, may tear)"),
        crate::vulkan::PRESENT_MODE_FIFO => Some("fifo (waits for the screen)"),
        _ => None,
    };
    if let Some(mode) = mode {
        lines.push(format!("  window: {mode}"));
    }
    (!lines.is_empty()).then(|| format!("video card time:\n{}", lines.join("\n")))
}
