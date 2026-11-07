//! Работа видеокарты без ожидания после каждого вызова.
//!
//! В отложенном режиме (`set_deferred`, его включает среда выполнения программы) запуски
//! ядер и рисования записываются в один общий список команд — пачку — и уходят видеокарте
//! вместе с показом кадра (`submit_work`). Процессор ждёт видеокарту только тогда, когда
//! ему нужно то, что она ещё делает:
//! - точки картинки, в которую она писала (`download_resident` дожидается всех пачек);
//! - элементы массива общей памяти, который пачка в пути читает (процессор хочет писать)
//!   или пишет (процессор хочет читать или писать): `memory_conflict` → `finish_work`;
//! - запуск, у которого есть байты процессора для ответа (массив или текстура не в общей
//!   памяти), — он идёт по-прежнему, с ожиданием.
//!
//! Остановка видеокарты (ловушка шейдера) находится, когда пачка сделана: её забирает
//! среда выполнения (`take_trap`) и останавливает программу — не позже следующего показа
//! кадра или ожидания.

use std::sync::PoisonError;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use gpu_code::simulator::GpuTrap;

use crate::vulkan::{self, Handle, NonDispatchable, structure};
use crate::{GpuDevice, Run, SharedSpan, check, drawing, resident, reuse};

/// Сколько участков общей памяти занято пачками в пути и сколько раз их добавляли: по этим
/// числам среда выполнения без замков узнаёт, что спрашивать не о чем.
static MEMORY_USES: AtomicUsize = AtomicUsize::new(0);
static MEMORY_USE_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Есть ли участки общей памяти, с которыми работает видеокарта.
pub fn memory_in_use() -> bool {
    MEMORY_USES.load(Ordering::Acquire) != 0
}

/// Сколько раз занимались участки (растёт с каждым).
pub fn memory_use_generation() -> u64 {
    MEMORY_USE_GENERATION.load(Ordering::Acquire)
}

/// Больше запусков пачка не копит (уходит видеокарте), и больше пачек в пути не бывает
/// (процессор ждёт самую старую).
const RUNS_PER_BATCH: usize = 64;
const BATCHES_IN_FLIGHT: usize = 3;

/// Что осталось от запуска до конца его пачки: всё это видеокарта ещё читает.
#[derive(Default)]
pub(crate) struct Leftovers {
    buffers: Vec<crate::Buffer>,
    shader_modules: Vec<NonDispatchable>,
    set_layouts: Vec<NonDispatchable>,
    pipeline_layouts: Vec<NonDispatchable>,
    pipelines: Vec<NonDispatchable>,
    descriptor_pools: Vec<(NonDispatchable, bool)>,
    images: Vec<drawing::Image>,
    retired: Vec<resident::Resident>,
    /// Буфер ловушек запуска (номер в `buffers`).
    trap: Option<usize>,
}

/// Участок общей памяти, с которым работает пачка.
struct MemoryUse {
    serial: u64,
    memory: u64,
    start: u64,
    end: u64,
    written: bool,
}

/// Список команд с запусками.
pub(crate) struct Batch {
    serial: u64,
    context: reuse::Context,
    leftovers: Vec<Leftovers>,
    /// Чья ограда скажет, что пачка сделана: своя или показа кадра, с которым пачка ушла
    /// одной отправкой (`end_open_batch`).
    fence: NonDispatchable,
}

/// Пачки видеокарты.
#[derive(Default)]
pub(crate) struct Batches {
    deferred: bool,
    /// Записывается.
    open: Option<Batch>,
    /// Отправлены, конец не дождан.
    submitted: Vec<Batch>,
    uses: Vec<MemoryUse>,
    /// Первая найденная остановка.
    trap: Option<GpuTrap>,
    next_serial: u64,
}

impl GpuDevice {
    fn batches(&self) -> std::sync::MutexGuard<'_, Batches> {
        self.batches.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Отложенный режим: запуски без ожидания (см. описание модуля). Выключение дожидается
    /// всего.
    pub fn set_deferred(&self, deferred: bool) -> Result<(), String> {
        if !deferred {
            self.finish_work()?;
        }
        self.batches().deferred = deferred;
        Ok(())
    }

    pub(crate) fn is_deferred(&self) -> bool {
        self.batches().deferred
    }

    /// Записанное — видеокарте (без ожидания).
    pub fn submit_work(&self) -> Result<(), String> {
        let Some(mut batch) = self.batches().open.take() else {
            return Ok(());
        };
        let command_buffer = batch.context.command_buffer;
        let run = Run::new(self);
        run.barrier_before_reading(command_buffer);
        drop(run);
        let functions = &self.functions;
        let submitted = check(
            unsafe { (functions.EndCommandBuffer)(command_buffer) },
            "vkEndCommandBuffer",
        )
        .and_then(|()| {
            let submit = vulkan::SubmitInfo {
                sType: structure::SUBMIT_INFO,
                pNext: std::ptr::null(),
                waitSemaphoreCount: 0,
                pWaitSemaphores: std::ptr::null(),
                pWaitDstStageMask: std::ptr::null(),
                commandBufferCount: 1,
                pCommandBuffers: &command_buffer,
                signalSemaphoreCount: 0,
                pSignalSemaphores: std::ptr::null(),
            };
            check(
                crate::waits::measure(crate::waits::Spent::Submits, || unsafe {
                    (functions.QueueSubmit)(self.queue, 1, &submit, batch.context.fence)
                }),
                "vkQueueSubmit",
            )
        });
        batch.context.submitted = submitted.is_ok();
        let too_many = {
            let mut batches = self.batches();
            batches.submitted.push(batch);
            batches.submitted.len() > BATCHES_IN_FLIGHT
        };
        if too_many && submitted.is_ok() {
            self.collect_finished_work();
            let oldest = {
                let mut batches = self.batches();
                (batches.submitted.len() > BATCHES_IN_FLIGHT).then(|| batches.submitted.remove(0))
            };
            if let Some(mut oldest) = oldest {
                let waited = crate::waits::measure(crate::waits::Spent::Batches, || {
                    check(
                        unsafe {
                            (self.functions.WaitForFences)(
                                self.device,
                                1,
                                &oldest.fence,
                                1,
                                20_000_000_000,
                            )
                        },
                        "vkWaitForFences",
                    )
                });
                oldest.context.waited = waited.is_ok();
                self.complete(oldest);
                waited?;
            }
        }
        if submitted.is_err() {
            // Пачка не ушла: её запуски не выполнены; память освобождается после простоя.
            let _ = self.finish_work();
        }
        submitted
    }

    /// Открытая пачка — законченной, чтобы уйти видеокарте одной отправкой с показом кадра
    /// (`present`): её список команд. После отправки — `submitted_with`.
    pub(crate) fn end_open_batch(&self) -> Result<Option<Batch>, String> {
        let Some(batch) = self.batches().open.take() else {
            return Ok(None);
        };
        let command_buffer = batch.context.command_buffer;
        let run = Run::new(self);
        run.barrier_before_reading(command_buffer);
        drop(run);
        let ended = check(
            unsafe { (self.functions.EndCommandBuffer)(command_buffer) },
            "vkEndCommandBuffer",
        );
        if let Err(error) = ended {
            self.submitted_with(batch, None);
            return Err(error);
        }
        Ok(Some(batch))
    }

    /// Пачка ушла вместе с другой работой, конец которой скажет ограда `fence` (`None` —
    /// отправка не удалась: запуски пачки не выполнены).
    pub(crate) fn submitted_with(&self, mut batch: Batch, fence: Option<NonDispatchable>) {
        batch.context.submitted = fence.is_some();
        if let Some(fence) = fence {
            batch.fence = fence;
        }
        self.batches().submitted.push(batch);
        if fence.is_none() {
            let _ = self.finish_work();
        }
    }

    pub(crate) fn command_buffer_of(batch: &Batch) -> Handle {
        batch.context.command_buffer
    }

    /// Всё записанное — видеокарте, и ждать её конца. Остановку видеокарты (если была)
    /// отдаёт `take_trap`.
    pub fn finish_work(&self) -> Result<(), String> {
        let submitted = self.submit_work();
        let batches: Vec<Batch> = std::mem::take(&mut self.batches().submitted);
        let mut result = submitted;
        for mut batch in batches {
            if batch.context.submitted {
                let waited = crate::waits::measure(crate::waits::Spent::Batches, || {
                    check(
                        unsafe {
                            (self.functions.WaitForFences)(
                                self.device,
                                1,
                                &batch.fence,
                                1,
                                20_000_000_000,
                            )
                        },
                        "vkWaitForFences",
                    )
                });
                batch.context.waited = waited.is_ok();
                if let Err(error) = waited
                    && result.is_ok()
                {
                    result = Err(error);
                }
            }
            self.complete(batch);
        }
        result
    }

    /// Пачки, которые видеокарта уже сделала, — освободить (без ожидания).
    pub fn collect_finished_work(&self) {
        let batches: Vec<Batch> = std::mem::take(&mut self.batches().submitted);
        let mut pending = Vec::new();
        for mut batch in batches {
            let done = batch.context.submitted
                && unsafe { (self.functions.GetFenceStatus)(self.device, batch.fence) }
                    == vulkan::SUCCESS;
            if done {
                batch.context.waited = true;
                self.complete(batch);
            } else {
                // Пачки в очереди идут по порядку: после несделанной сделанных нет.
                pending.push(batch);
            }
        }
        let mut batches = self.batches();
        pending.append(&mut batches.submitted);
        batches.submitted = pending;
    }

    /// Остановка видеокарты из сделанных пачек (одна, первая).
    pub fn take_trap(&self) -> Option<GpuTrap> {
        self.batches().trap.take()
    }

    /// Работает ли видеокарта с `span` так, что процессору нельзя к нему: процессор хочет
    /// писать (`write`) в участок, который она читает или пишет, или читать участок, который
    /// она пишет.
    pub fn memory_conflict(&self, span: SharedSpan, write: bool) -> bool {
        let end = span.offset + span.length;
        self.batches().uses.iter().any(|used| {
            used.memory == span.memory
                && used.start < end
                && span.offset < used.end
                && (write || used.written)
        })
    }

    /// Пачка сделана (или не ушла — тогда видеокарта сначала дожидается целиком): ловушки
    /// читаются, всё оставшееся от запусков освобождается.
    fn complete(&self, batch: Batch) {
        let Batch {
            serial,
            mut context,
            leftovers,
            ..
        } = batch;
        if context.submitted && !context.waited {
            unsafe { (self.functions.DeviceWaitIdle)(self.device) };
            context.waited = true;
        }
        let mut run = Run::new(self);
        run.contexts.push(context);
        let mut trap = None;
        for left in leftovers {
            let first = run.buffers.len();
            let trap_buffer = left.trap.map(|index| first + index);
            run.absorb(left);
            if trap.is_none()
                && let Some(index) = trap_buffer
            {
                let mut bytes = [0u8; 4];
                if run.read_buffer(index, &mut bytes).is_ok() {
                    trap = gpu_code::decode_trap(bytes);
                }
            }
        }
        drop(run);
        let mut batches = self.batches();
        if batches.trap.is_none() {
            batches.trap = trap;
        }
        let before = batches.uses.len();
        batches.uses.retain(|used| used.serial != serial);
        MEMORY_USES.fetch_sub(before - batches.uses.len(), Ordering::AcqRel);
    }
}

impl Run<'_> {
    /// Список команд открытой пачки (новой, если её нет).
    pub(crate) fn batch_command_buffer(&mut self) -> Result<Handle, String> {
        let open = self
            .device
            .batches()
            .open
            .as_ref()
            .map(|batch| batch.context.command_buffer);
        if let Some(command_buffer) = open {
            // Запуски пачки — по порядку: всё, что видеокарта записала раньше, видно этому.
            // SAFETY: список команд пачки начат.
            unsafe {
                resident::memory_barrier(
                    self.functions(),
                    command_buffer,
                    vulkan::ACCESS_MEMORY_WRITE,
                    vulkan::ACCESS_MEMORY_READ | vulkan::ACCESS_MEMORY_WRITE,
                )
            };
            return Ok(command_buffer);
        }
        let command_buffer = self.command_buffer()?;
        let Some(context) = self.contexts.pop() else {
            return Err("no command buffer".to_string());
        };
        let mut batches = self.device.batches();
        let serial = batches.next_serial;
        batches.next_serial += 1;
        let fence = context.fence;
        batches.open = Some(Batch {
            serial,
            context,
            leftovers: Vec::new(),
            fence,
        });
        drop(batches);
        // И прошлые пачки (уже в очереди) — до этой.
        // SAFETY: список команд пачки начат.
        unsafe {
            resident::memory_barrier(
                self.functions(),
                command_buffer,
                vulkan::ACCESS_MEMORY_WRITE,
                vulkan::ACCESS_MEMORY_READ | vulkan::ACCESS_MEMORY_WRITE,
            )
        };
        Ok(command_buffer)
    }

    /// Запуск записан в открытую пачку: всё, что он создал, живёт до её конца; участки общей
    /// памяти `uses` (байты: память, начало, длина, пишет ли) заняты до того же.
    pub(crate) fn defer(&mut self, trap_buffer: usize, uses: &[(SharedSpan, bool)]) {
        let mut left = self.take_leftovers();
        left.trap = Some(trap_buffer);
        let mut batches = self.device.batches();
        let Some(serial) = batches.open.as_ref().map(|batch| batch.serial) else {
            return;
        };
        for &(span, written) in uses {
            batches.uses.push(MemoryUse {
                serial,
                memory: span.memory,
                start: span.offset,
                end: span.offset + span.length,
                written,
            });
            MEMORY_USES.fetch_add(1, Ordering::AcqRel);
            MEMORY_USE_GENERATION.fetch_add(1, Ordering::AcqRel);
        }
        let full = batches.open.as_mut().is_some_and(|batch| {
            batch.leftovers.push(left);
            batch.leftovers.len() >= RUNS_PER_BATCH
        });
        drop(batches);
        // Программа без показа кадров и без чтения ответов: пачка не растёт без конца.
        if full {
            let _ = self.device.submit_work();
        }
    }

    /// Запуск с ожиданием в отложенном режиме: сначала дождаться всего записанного раньше
    /// (иначе ответ видеокарты перегонит команды, записанные до него).
    pub(crate) fn before_immediate(&self) -> Result<(), String> {
        if self.device.is_deferred() {
            self.device.finish_work()?;
        }
        Ok(())
    }

    fn take_leftovers(&mut self) -> Leftovers {
        Leftovers {
            buffers: std::mem::take(&mut self.buffers),
            shader_modules: std::mem::take(&mut self.shader_modules),
            set_layouts: std::mem::take(&mut self.set_layouts),
            pipeline_layouts: std::mem::take(&mut self.pipeline_layouts),
            pipelines: std::mem::take(&mut self.pipelines),
            descriptor_pools: std::mem::take(&mut self.descriptor_pools),
            images: std::mem::take(&mut self.images),
            retired: std::mem::take(&mut self.retired),
            trap: None,
        }
    }

    fn absorb(&mut self, left: Leftovers) {
        self.buffers.extend(left.buffers);
        self.shader_modules.extend(left.shader_modules);
        self.set_layouts.extend(left.set_layouts);
        self.pipeline_layouts.extend(left.pipeline_layouts);
        self.pipelines.extend(left.pipelines);
        self.descriptor_pools.extend(left.descriptor_pools);
        self.images.extend(left.images);
        self.retired.extend(left.retired);
    }
}
