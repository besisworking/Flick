//! Геймпады Sony (DualSense, DualShock 4): разбор их отчётов HID и отчёты вибрации. Без
//! обращения к системе — чтение устройств в `hid.rs` (Windows), здесь только байты, поэтому
//! это проверяется везде.
//!
//! Раскладки отчётов — по драйверу Linux `hid-playstation` / `hid-sony`. Кнопки Sony
//! переводятся в имена `GamepadButton` по месту: крест — `A`, круг — `B`, квадрат — `X`,
//! треугольник — `Y`, Create/Share — `Back`, Options — `Start`.

// Без Windows модуль нужен только проверкам.
#![cfg_attr(not(any(windows, flick_check_windows)), allow(dead_code))]

use crate::gamepads::{self, GamepadState};

pub(crate) const VENDOR: u16 = 0x054C;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Model {
    DualSense,
    DualShock4,
}

/// Модель по номеру изделия USB.
pub(crate) fn model(product: u16) -> Option<Model> {
    match product {
        0x0CE6 | 0x0DF2 => Some(Model::DualSense),
        0x05C4 | 0x09CC | 0x0BA0 => Some(Model::DualShock4),
        _ => None,
    }
}

/// Мёртвая зона стиков Sony (точнее стиков Xbox) и порог курков.
const DEAD_ZONE: f32 = 3000.0;
const TRIGGER_THRESHOLD: u8 = 10;

/// Где в отчёте стики, курки и кнопки.
struct Layout {
    sticks: usize,
    triggers: usize,
    buttons: usize,
}

/// Раскладка отчёта (`None` — отчёт не про кнопки и стики).
fn layout(model: Model, report: &[u8]) -> Option<Layout> {
    let id = *report.first()?;
    // DualSense полный: стики, курки, счётчик, три байта кнопок. DualShock 4 и «простой» отчёт
    // DualSense по Bluetooth: стики, три байта кнопок, курки.
    let full = |offset: usize| Layout {
        sticks: offset,
        triggers: offset + 4,
        buttons: offset + 7,
    };
    let simple = |offset: usize| Layout {
        sticks: offset,
        triggers: offset + 7,
        buttons: offset + 4,
    };
    let found = match (model, id) {
        // Полный отчёт 0x01 бывает только по USB — ровно 64 байта. По Bluetooth 0x01 —
        // «простой» отчёт (до запроса калибровки), и Windows дополняет его нулями до длины
        // самого длинного отчёта (78): длина «не меньше 64» его не отличает.
        (Model::DualSense, 0x01) if report.len() == 64 => full(1),
        (Model::DualSense, 0x31) => full(2),
        (Model::DualSense, 0x01) => simple(1),
        (Model::DualShock4, 0x01) => simple(1),
        (Model::DualShock4, 0x11) => simple(3),
        _ => return None,
    };
    (report.len() >= found.buttons.max(found.triggers + 2) + 3).then_some(found)
}

/// Состояние геймпада из отчёта.
pub(crate) fn parse(model: Model, report: &[u8]) -> Option<GamepadState> {
    let layout = layout(model, report)?;
    let byte = |at: usize| report[at];
    // Стики — 0…255, середина 128, y — вниз; `gamepads::stick` ждёт числа −32768…32767 с y
    // вверх.
    let axis = |value: u8| ((i32::from(value) - 128) * 256).clamp(-32768, 32767) as i16;
    let up = |value: u8| (-(i32::from(value) - 128) * 256).clamp(-32768, 32767) as i16;
    let (left_x, left_y) = gamepads::stick(
        axis(byte(layout.sticks)),
        up(byte(layout.sticks + 1)),
        DEAD_ZONE,
    );
    let (right_x, right_y) = gamepads::stick(
        axis(byte(layout.sticks + 2)),
        up(byte(layout.sticks + 3)),
        DEAD_ZONE,
    );
    let faces = byte(layout.buttons);
    let shoulders = byte(layout.buttons + 1);
    let hat = faces & 0x0F;
    let mut buttons = 0u16;
    let mut set = |index: u16, pressed: bool| {
        if pressed {
            buttons |= 1 << index;
        }
    };
    set(0, faces & 0x20 != 0); // крест → A
    set(1, faces & 0x40 != 0); // круг → B
    set(2, faces & 0x10 != 0); // квадрат → X
    set(3, faces & 0x80 != 0); // треугольник → Y
    set(4, shoulders & 0x01 != 0); // L1
    set(5, shoulders & 0x02 != 0); // R1
    set(6, shoulders & 0x10 != 0); // Create / Share
    set(7, shoulders & 0x20 != 0); // Options
    set(8, shoulders & 0x40 != 0); // L3
    set(9, shoulders & 0x80 != 0); // R3
    // Крестовина — направление 0 (вверх) … 7 по часовой стрелке, 8 — не нажата.
    set(10, matches!(hat, 7 | 0 | 1));
    set(11, matches!(hat, 3..=5));
    set(12, matches!(hat, 5..=7));
    set(13, matches!(hat, 1..=3));
    Some(GamepadState {
        connected: true,
        buttons,
        axes: [
            left_x,
            left_y,
            right_x,
            right_y,
            gamepads::trigger(byte(layout.triggers), TRIGGER_THRESHOLD),
            gamepads::trigger(byte(layout.triggers + 1), TRIGGER_THRESHOLD),
        ],
    })
}

/// Отчёт вибрации: `low` — сильный (левый) мотор, `high` — лёгкий (правый), 0…1.
/// `sequence` — номер отчёта по Bluetooth (0…15). `None` — так эта модель не вибрирует.
pub(crate) fn rumble_report(
    model: Model,
    bluetooth: bool,
    sequence: u8,
    low: f32,
    high: f32,
) -> Option<Vec<u8>> {
    let motor = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    match (model, bluetooth) {
        (Model::DualSense, false) => {
            let mut report = vec![0u8; 48];
            report[0] = 0x02;
            // Вибрация «как у старых геймпадов» и выбор моторов (а не динамиков отдачи).
            report[1] = 0x03;
            report[3] = motor(high);
            report[4] = motor(low);
            Some(report)
        }
        (Model::DualSense, true) => {
            let mut report = vec![0u8; 78];
            report[0] = 0x31;
            report[1] = (sequence & 0x0F) << 4;
            report[2] = 0x10;
            report[3] = 0x03;
            report[5] = motor(high);
            report[6] = motor(low);
            let checksum = crc32_with_seed(0xA2, &report[..74]);
            report[74..].copy_from_slice(&checksum.to_le_bytes());
            Some(report)
        }
        (Model::DualShock4, false) => {
            let mut report = vec![0u8; 32];
            report[0] = 0x05;
            report[1] = 0x01;
            report[4] = motor(high);
            report[5] = motor(low);
            Some(report)
        }
        (Model::DualShock4, true) => None,
    }
}

/// CRC-32 (как у zlib) байта `seed` и следом `data`: так Sony подписывает отчёты Bluetooth.
fn crc32_with_seed(seed: u8, data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in std::iter::once(&seed).chain(data) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Отчёт DualSense по USB: стики, курки, кнопки на своих местах.
    fn dualsense_usb(sticks: [u8; 4], triggers: [u8; 2], buttons: [u8; 3]) -> Vec<u8> {
        let mut report = vec![0u8; 64];
        report[0] = 0x01;
        report[1..5].copy_from_slice(&sticks);
        report[5..7].copy_from_slice(&triggers);
        report[8..11].copy_from_slice(&buttons);
        report
    }

    #[test]
    fn dualsense_buttons_take_their_xbox_places() {
        // Крест и треугольник, L1, Options, крестовина вправо-вниз (3).
        let report = dualsense_usb([128; 4], [0, 255], [0x20 | 0x80 | 3, 0x01 | 0x20, 0]);
        let state = parse(Model::DualSense, &report).unwrap();
        let pressed: Vec<&str> = gamepads::BUTTONS
            .iter()
            .enumerate()
            .filter(|(index, _)| state.buttons & (1 << index) != 0)
            .map(|(_, name)| *name)
            .collect();
        assert_eq!(
            pressed,
            ["A", "Y", "LeftShoulder", "Start", "Down", "Right"]
        );
        assert_eq!(state.axes[4], 0.0);
        assert_eq!(state.axes[5], 1.0);
    }

    #[test]
    fn sticks_point_right_and_down_from_the_middle() {
        let report = dualsense_usb([255, 255, 128, 0], [0, 0], [8, 0, 0]);
        let state = parse(Model::DualSense, &report).unwrap();
        assert!(state.axes[0] > 0.6 && state.axes[1] > 0.6);
        assert_eq!(state.axes[2], 0.0);
        assert!(state.axes[3] < -0.99);
        assert_eq!(state.buttons, 0, "8 — крестовина не нажата");
        // Около середины — мёртвая зона.
        let report = dualsense_usb([130, 126, 128, 128], [0, 0], [8, 0, 0]);
        let state = parse(Model::DualSense, &report).unwrap();
        assert_eq!((state.axes[0], state.axes[1]), (0.0, 0.0));
    }

    #[test]
    fn bluetooth_and_dualshock_reports_are_found_by_their_ids() {
        // DualSense по Bluetooth, полный отчёт 0x31: данные с байта 2.
        let mut report = vec![0u8; 78];
        report[0] = 0x31;
        report[2..6].copy_from_slice(&[128, 128, 128, 128]);
        report[9] = 0x40 | 8; // круг
        let state = parse(Model::DualSense, &report).unwrap();
        assert_eq!(state.buttons, 1 << 1);
        // DualShock 4 по USB: кнопки сразу после стиков, курки за ними.
        let mut report = vec![0u8; 64];
        report[0] = 0x01;
        report[1..5].copy_from_slice(&[128, 128, 128, 128]);
        report[5] = 0x10 | 8; // квадрат
        report[8] = 200;
        let state = parse(Model::DualShock4, &report).unwrap();
        assert_eq!(state.buttons, 1 << 2);
        assert!(state.axes[4] > 0.7);
        // Чужой отчёт (например, ответ на запрос) — не про кнопки.
        assert!(parse(Model::DualSense, &[0x05, 1, 2, 3]).is_none());
    }

    #[test]
    fn a_padded_simple_bluetooth_report_is_not_taken_for_a_full_one() {
        // Простой отчёт DualSense по Bluetooth, дополненный Windows нулями до 78 байтов:
        // стики, кнопки (крест), плечи, PS, курки (левый нажат до конца).
        let mut report = vec![0u8; 78];
        report[0] = 0x01;
        report[1..5].copy_from_slice(&[128, 128, 128, 128]);
        report[5] = 0x20 | 8;
        report[8] = 255;
        let state = parse(Model::DualSense, &report).unwrap();
        assert_eq!(state.buttons, 1, "только крест (A)");
        assert_eq!((state.axes[4], state.axes[5]), (1.0, 0.0));
        // Нажатый курок без креста — не кнопка A (это и была ошибка: байт курка читался
        // как байт кнопок полного отчёта).
        report[5] = 8;
        let state = parse(Model::DualSense, &report).unwrap();
        assert_eq!(state.buttons, 0);
    }

    #[test]
    fn bluetooth_rumble_is_signed_with_crc32() {
        // CRC-32 строки «123456789» — 0xCBF43926 (известная проверка).
        assert_eq!(crc32_with_seed(b'1', b"23456789"), 0xCBF4_3926);
        let report = rumble_report(Model::DualSense, true, 5, 1.0, 0.5).unwrap();
        assert_eq!(report.len(), 78);
        assert_eq!(
            (report[0], report[1], report[5], report[6]),
            (0x31, 0x50, 128, 255)
        );
        let checksum = u32::from_le_bytes([report[74], report[75], report[76], report[77]]);
        assert_eq!(checksum, crc32_with_seed(0xA2, &report[..74]));
        let usb = rumble_report(Model::DualSense, false, 0, 0.0, 1.0).unwrap();
        assert_eq!((usb[0], usb[3], usb[4]), (0x02, 255, 0));
        assert!(rumble_report(Model::DualShock4, true, 0, 1.0, 1.0).is_none());
    }
}
