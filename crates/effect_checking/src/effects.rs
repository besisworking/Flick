//! Набор эффектов одной функции.

use syntax_tree::{Effect, EffectKind};

/// Какие эффекты объявлены у функции.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EffectSet {
    pub realtime: bool,
    pub may_block: bool,
    pub touches_hardware: bool,
    pub compile_time: bool,
    pub interrupt_handler: bool,
}

impl EffectSet {
    pub fn from_declaration(effects: &[Effect]) -> Self {
        let mut set = EffectSet::default();
        for effect in effects {
            match effect.kind {
                EffectKind::Realtime => set.realtime = true,
                EffectKind::MayBlock => set.may_block = true,
                EffectKind::TouchesHardware => set.touches_hardware = true,
                EffectKind::CompileTime => set.compile_time = true,
                EffectKind::InterruptHandler => set.interrupt_handler = true,
            }
        }
        set
    }

    /// Эффекты встроенных методов: они короткие, не ждут и не трогают железо.
    pub fn builtin() -> Self {
        EffectSet {
            realtime: true,
            compile_time: true,
            ..EffectSet::default()
        }
    }

    /// Действуют ли ограничения `realtime`: время работы должно быть ограничено.
    pub fn is_bounded(self) -> bool {
        self.realtime || self.interrupt_handler
    }
}
