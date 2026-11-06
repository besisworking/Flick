//! Сколько процессор ждал видеокарту и чего именно (для `flick run --time`): по этим числам
//! видно, куда уходит время кадра, когда сама видеокарта успевает больше.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// Чего ждал процессор.
#[derive(Clone, Copy)]
pub(crate) enum Wait {
    /// Показ кадра того же черёда (`Presenter`).
    Present,
    /// Картинка окна (`vkAcquireNextImageKHR`).
    Acquire,
    /// Пачки без ожидания (`finish_work`, самая старая пачка).
    Batch,
    /// Запуск с ожиданием и копии точек картинок процессору.
    Run,
}

static NANOSECONDS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Засекает ожидание: `measure(Wait::Run, || ...)`.
pub(crate) fn measure<T>(wait: Wait, action: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = action();
    let spent = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
    NANOSECONDS[wait as usize].fetch_add(spent, Ordering::Relaxed);
    COUNTS[wait as usize].fetch_add(1, Ordering::Relaxed);
    result
}

/// Строка для `--time` (`None` — видеокарту не ждали ни разу).
pub fn wait_report() -> Option<String> {
    let part = |wait: Wait, name: &str| {
        let count = COUNTS[wait as usize].load(Ordering::Relaxed);
        let milliseconds = NANOSECONDS[wait as usize].load(Ordering::Relaxed) as f64 / 1e6;
        (count > 0).then(|| format!("{name} {milliseconds:.1} ms ({count} times)"))
    };
    let parts: Vec<String> = [
        part(Wait::Present, "earlier frames"),
        part(Wait::Acquire, "window pictures"),
        part(Wait::Batch, "batches"),
        part(Wait::Run, "single runs"),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!parts.is_empty())
        .then(|| format!("video card: the processor waited for {}", parts.join(", ")))
}
