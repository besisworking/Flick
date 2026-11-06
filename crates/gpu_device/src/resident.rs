//! Картинки, которые живут в памяти видеокарты.
//!
//! Текстура или буфер глубины в общей памяти при первой же работе видеокарты получает
//! постоянную картинку в её быстрой памяти, и дальше ядра, рисование и вывод на экран
//! работают прямо с ней: точки не ходят по шине туда и обратно на каждый вызов. Где сейчас
//! новые точки, говорят флаги `ResidentState`:
//! - `HOST_NEWER` — процессор менял точки: перед следующей работой видеокарта копирует их
//!   из общей памяти в картинку;
//! - `DEVICE_NEWER` — видеокарта писала в картинку: точки возвращаются в общую память только
//!   тогда, когда процессор сам захочет их прочитать (`download_resident`, его зовёт
//!   `Operation::GpuHostAccess`);
//! - `CLEAR_PENDING` — буфер глубины залит единицами «на словах»: видеокарта зальёт картинку
//!   перед следующим рисованием, а процессор — память, если прочитает её раньше.
//!
//! Картинка живёт, пока жива её общая память (`release_shared`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, PoisonError};

use crate::vulkan::{self, Handle, NonDispatchable, structure};
use crate::{GpuDevice, Run, SharedSpan, check};

/// Где новые точки картинки (флаги видны и машинному коду программы через среду
/// выполнения: проверка — одно чтение числа).
#[derive(Debug, Default)]
pub struct ResidentState {
    flags: AtomicU8,
}

impl ResidentState {
    /// Видеокарта писала в картинку: в общей памяти точки старые.
    pub const DEVICE_NEWER: u8 = 1;
    /// Процессор писал в общую память: в картинке точки старые.
    pub const HOST_NEWER: u8 = 2;
    /// Буфер глубины залит единицами, но ни картинка, ни память ещё не залиты.
    pub const CLEAR_PENDING: u8 = 4;
    /// Картинки больше нет: о точках нужно спросить заново.
    pub const GONE: u8 = 8;

    pub fn flags(&self) -> u8 {
        self.flags.load(Ordering::Acquire)
    }

    /// Процессор меняет точки (они уже на месте в общей памяти).
    pub fn mark_host_newer(&self) {
        self.flags
            .fetch_or(ResidentState::HOST_NEWER, Ordering::AcqRel);
    }

    /// Буфер глубины залит единицами (прежние точки — и картинки, и памяти — не нужны).
    pub fn mark_cleared(&self) {
        self.flags
            .store(ResidentState::CLEAR_PENDING, Ordering::Release);
    }

    fn set(&self, flags: u8) {
        self.flags.store(flags, Ordering::Release);
    }
}

/// Сколько картинок живёт в памяти видеокарт процесса и сколько их создано всего: по этим
/// числам среда выполнения узнаёт без замков, что спрашивать не о чем.
static RESIDENT_COUNT: AtomicUsize = AtomicUsize::new(0);
static RESIDENT_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Есть ли хоть одна картинка в памяти видеокарты.
pub fn residents_exist() -> bool {
    RESIDENT_COUNT.load(Ordering::Acquire) != 0
}

/// Сколько картинок создано за всё время (растёт с каждой новой).
pub fn resident_generation() -> u64 {
    RESIDENT_GENERATION.load(Ordering::Acquire)
}

/// Какая картинка: цвет (четыре байта или четыре `float32` на точку, sRGB, уровни
/// детализации) или глубина.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResidentKind {
    Color {
        float: bool,
        srgb: bool,
        width: u32,
        height: u32,
        levels: u32,
    },
    Depth {
        width: u32,
        height: u32,
    },
}

impl ResidentKind {
    fn format(self) -> u32 {
        match self {
            ResidentKind::Color { float, srgb, .. } => {
                crate::textures::texture_format(float, srgb && !float)
            }
            ResidentKind::Depth { .. } => vulkan::FORMAT_D32_FLOAT,
        }
    }

    fn aspect(self) -> u32 {
        match self {
            ResidentKind::Color { .. } => vulkan::ASPECT_COLOR,
            ResidentKind::Depth { .. } => vulkan::ASPECT_DEPTH,
        }
    }

    fn levels(self) -> u32 {
        match self {
            ResidentKind::Color { levels, .. } => levels.max(1),
            ResidentKind::Depth { .. } => 1,
        }
    }

    fn size(self) -> (u32, u32) {
        match self {
            ResidentKind::Color { width, height, .. } | ResidentKind::Depth { width, height } => {
                (width, height)
            }
        }
    }

    /// Картинка sRGB видна и как UNORM (для хранения: картинок хранения sRGB у видеокарт не
    /// бывает).
    fn is_mutable(self) -> bool {
        matches!(
            self,
            ResidentKind::Color {
                float: false,
                srgb: true,
                ..
            }
        )
    }

    fn point_bytes(self) -> u64 {
        match self {
            ResidentKind::Color { float: true, .. } => 16,
            _ => 4,
        }
    }

    /// Копирования всех уровней между общей памятью (с `offset` байтов) и картинкой.
    fn copy_regions(self, offset: u64) -> Vec<vulkan::BufferImageCopy> {
        let (width, height) = self.size();
        let mut start = 0u64;
        let mut regions = Vec::new();
        for level in 0..self.levels() {
            let shrink = |size: u32| size.checked_shr(level).unwrap_or(0).max(1);
            let (level_width, level_height) = (shrink(width), shrink(height));
            regions.push(vulkan::BufferImageCopy {
                bufferOffset: offset + start * self.point_bytes(),
                bufferRowLength: 0,
                bufferImageHeight: 0,
                imageSubresource: vulkan::ImageSubresourceLayers {
                    aspectMask: self.aspect(),
                    mipLevel: level,
                    baseArrayLayer: 0,
                    layerCount: 1,
                },
                imageOffset: [0; 3],
                imageExtent: vulkan::Extent3D {
                    width: level_width,
                    height: level_height,
                    depth: 1,
                },
            });
            start += u64::from(level_width) * u64::from(level_height);
        }
        regions
    }

    fn whole(self) -> vulkan::ImageSubresourceRange {
        vulkan::ImageSubresourceRange {
            aspectMask: self.aspect(),
            baseMipLevel: 0,
            levelCount: self.levels(),
            baseArrayLayer: 0,
            layerCount: 1,
        }
    }
}

/// Как работа видит картинку.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ViewKind {
    /// Чтение сэмплером: все уровни, формат картинки (sRGB раскодируется).
    Sampled,
    /// Хранение (запись ядром): уровень 0, UNORM или `float32`.
    Storage,
    /// Цель рисования: уровень 0, формат картинки.
    Attachment,
    /// Буфер глубины рисования.
    Depth,
}

/// Картинка в памяти видеокарты.
pub(crate) struct Resident {
    image: NonDispatchable,
    memory: NonDispatchable,
    views: Vec<(ViewKind, NonDispatchable)>,
    kind: ResidentKind,
    /// Раскладка после последней работы.
    layout: u32,
    state: Arc<ResidentState>,
}

/// Картинки по месту их точек в общей памяти: (номер памяти, смещение).
pub(crate) type Residents = HashMap<(u64, u64), Resident>;

/// Картинка в одной работе: что сделать с ней до работы и что отметить после.
pub(crate) struct ResidentUse {
    key: (u64, u64),
    kind: ResidentKind,
    image: NonDispatchable,
    old_layout: u32,
    new_layout: u32,
    /// Скопировать точки из общей памяти (`shared` — буфер и смещение).
    upload: bool,
    /// Залить глубину единицами.
    clear: bool,
    /// Работа пишет в картинку.
    written: bool,
    shared: (NonDispatchable, u64),
    /// Прежняя картинка того же места другого вида, новее памяти: сначала её точки — в
    /// общую память.
    replaced: Option<(NonDispatchable, u32, ResidentKind)>,
}

impl GpuDevice {
    fn residents(&self) -> std::sync::MutexGuard<'_, Residents> {
        self.residents
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Флаги картинки, живущей у точек `span` (`None` — точки только в общей памяти).
    pub fn resident_state(&self, span: SharedSpan) -> Option<Arc<ResidentState>> {
        self.residents()
            .get(&(span.memory, span.offset))
            .map(|resident| Arc::clone(&resident.state))
    }

    /// Точки картинки у `span` — обратно в общую память, если видеокарта их меняла (ждёт
    /// конца копирования); буфер глубины с отложенной заливкой заливается в памяти.
    pub fn download_resident(&self, span: SharedSpan) -> Result<(), String> {
        if self.resident_state(span).is_none() {
            return Ok(());
        }
        // Работа, записанная раньше, — сначала (остановку, если была, отдаст `take_trap`).
        self.finish_work()?;
        let mut residents = self.residents();
        let Some(resident) = residents.get_mut(&(span.memory, span.offset)) else {
            return Ok(());
        };
        let flags = resident.state.flags();
        if flags & ResidentState::CLEAR_PENDING != 0 {
            self.fill_far(span.memory, span.offset, resident.kind);
            // Залита только память: картинку видеокарта возьмёт из неё.
            resident.state.set(ResidentState::HOST_NEWER);
            return Ok(());
        }
        if flags & ResidentState::DEVICE_NEWER == 0 {
            return Ok(());
        }
        let buffer = self
            .shared_buffer(span.memory)
            .ok_or_else(|| format!("no shared memory {}", span.memory))?;
        let mut run = Run::new(self);
        let command_buffer = run.command_buffer()?;
        // SAFETY: буфер команд начат; картинка и буфер живы до конца ожидания.
        unsafe {
            record_download(
                &self.functions,
                command_buffer,
                (resident.image, resident.layout, resident.kind),
                (buffer, span.offset),
            )
        };
        run.barrier_before_reading(command_buffer);
        run.submit_and_wait(command_buffer)?;
        resident.layout = vulkan::LAYOUT_TRANSFER_SOURCE;
        resident.state.set(flags & !ResidentState::DEVICE_NEWER);
        Ok(())
    }

    /// Все картинки — обратно в общую память и прочь (видеокарта больше не работает:
    /// дальше всё делает процессор).
    pub fn flush_residents(&self) {
        let keys: Vec<(u64, u64)> = self.residents().keys().copied().collect();
        for (memory, offset) in keys {
            let span = SharedSpan {
                memory,
                offset,
                length: 0,
            };
            if let Err(error) = self.download_resident(span) {
                eprintln!("warning: the points of a picture stayed on the video card ({error})");
            }
        }
        self.forget_all_residents();
    }

    /// Все картинки — прочь (видеокарта закрывается).
    pub(crate) fn forget_all_residents(&self) {
        let all: Vec<Resident> = self.residents().drain().map(|(_, value)| value).collect();
        for resident in all {
            self.destroy_resident(resident);
        }
    }

    /// Картинки общей памяти `memory` — прочь (память возвращается).
    pub(crate) fn forget_residents_of(&self, memory: u64) {
        let gone: Vec<Resident> = {
            let mut residents = self.residents();
            let keys: Vec<(u64, u64)> = residents
                .keys()
                .filter(|key| key.0 == memory)
                .copied()
                .collect();
            keys.into_iter()
                .filter_map(|key| residents.remove(&key))
                .collect()
        };
        if !gone.is_empty() {
            // Показ кадра может быть ещё в пути (`Presenter::in_flight`).
            unsafe { (self.functions.DeviceWaitIdle)(self.device) };
        }
        for resident in gone {
            self.destroy_resident(resident);
        }
    }

    /// Новая картинка (без точек: их скопирует первая работа).
    fn create_resident(&self, kind: ResidentKind) -> Result<Resident, String> {
        let functions = &self.functions;
        let (width, height) = kind.size();
        let usage = match kind {
            ResidentKind::Color { .. } => {
                vulkan::IMAGE_USAGE_SAMPLED
                    | vulkan::IMAGE_USAGE_STORAGE
                    | vulkan::IMAGE_USAGE_COLOR_ATTACHMENT
                    | vulkan::IMAGE_USAGE_TRANSFER_SOURCE
                    | vulkan::IMAGE_USAGE_TRANSFER_DESTINATION
            }
            ResidentKind::Depth { .. } => {
                vulkan::IMAGE_USAGE_DEPTH_ATTACHMENT
                    | vulkan::IMAGE_USAGE_TRANSFER_SOURCE
                    | vulkan::IMAGE_USAGE_TRANSFER_DESTINATION
            }
        };
        let info = vulkan::ImageCreateInfo {
            sType: structure::IMAGE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: if kind.is_mutable() {
                vulkan::IMAGE_CREATE_MUTABLE_FORMAT | vulkan::IMAGE_CREATE_EXTENDED_USAGE
            } else {
                0
            },
            imageType: vulkan::IMAGE_TYPE_2D,
            format: kind.format(),
            extent: vulkan::Extent3D {
                width,
                height,
                depth: 1,
            },
            mipLevels: kind.levels(),
            arrayLayers: 1,
            samples: vulkan::SAMPLE_COUNT_1,
            tiling: vulkan::IMAGE_TILING_OPTIMAL,
            usage,
            sharingMode: 0,
            queueFamilyIndexCount: 0,
            pQueueFamilyIndices: std::ptr::null(),
            initialLayout: vulkan::LAYOUT_UNDEFINED,
        };
        let mut image = 0;
        // SAFETY: структуры заполнены по спецификации.
        check(
            unsafe { (functions.CreateImage)(self.device, &info, std::ptr::null(), &mut image) },
            "vkCreateImage",
        )?;
        let mut requirements = vulkan::MemoryRequirements::default();
        unsafe { (functions.GetImageMemoryRequirements)(self.device, image, &mut requirements) };
        let Some(memory_type) = self
            .memory_type(requirements.memoryTypeBits, vulkan::MEMORY_DEVICE_LOCAL)
            .or_else(|| self.memory_type(requirements.memoryTypeBits, 0))
        else {
            unsafe { (functions.DestroyImage)(self.device, image, std::ptr::null()) };
            return Err("the video card has no memory for a picture".to_string());
        };
        let allocate = vulkan::MemoryAllocateInfo {
            sType: structure::MEMORY_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            allocationSize: requirements.size,
            memoryTypeIndex: memory_type,
        };
        let mut memory = 0;
        let result = check(
            unsafe {
                (functions.AllocateMemory)(self.device, &allocate, std::ptr::null(), &mut memory)
            },
            "vkAllocateMemory",
        )
        .and_then(|()| {
            check(
                unsafe { (functions.BindImageMemory)(self.device, image, memory, 0) },
                "vkBindImageMemory",
            )
        });
        if let Err(error) = result {
            unsafe {
                (functions.DestroyImage)(self.device, image, std::ptr::null());
                if memory != 0 {
                    (functions.FreeMemory)(self.device, memory, std::ptr::null());
                }
            }
            return Err(error);
        }
        let state = Arc::new(ResidentState::default());
        state.set(ResidentState::HOST_NEWER);
        RESIDENT_COUNT.fetch_add(1, Ordering::AcqRel);
        RESIDENT_GENERATION.fetch_add(1, Ordering::AcqRel);
        Ok(Resident {
            image,
            memory,
            views: Vec::new(),
            kind,
            layout: vulkan::LAYOUT_UNDEFINED,
            state,
        })
    }

    /// Вид картинки (создаётся при первой нужде и живёт с ней).
    fn resident_view(
        &self,
        resident: &mut Resident,
        view: ViewKind,
    ) -> Result<NonDispatchable, String> {
        if let Some(&(_, handle)) = resident.views.iter().find(|(kind, _)| *kind == view) {
            return Ok(handle);
        }
        let kind = resident.kind;
        let (format, levels, usage) = match view {
            ViewKind::Sampled => (kind.format(), kind.levels(), vulkan::IMAGE_USAGE_SAMPLED),
            ViewKind::Storage => (
                crate::textures::texture_format(
                    matches!(kind, ResidentKind::Color { float: true, .. }),
                    false,
                ),
                1,
                vulkan::IMAGE_USAGE_STORAGE,
            ),
            ViewKind::Attachment => (kind.format(), 1, vulkan::IMAGE_USAGE_COLOR_ATTACHMENT),
            ViewKind::Depth => (kind.format(), 1, vulkan::IMAGE_USAGE_DEPTH_ATTACHMENT),
        };
        // У картинки, видимой в двух форматах, вид объявляет своё назначение: хранение
        // доступно только виду UNORM.
        let usage_info = vulkan::ImageViewUsageCreateInfo {
            sType: vulkan::STRUCTURE_IMAGE_VIEW_USAGE_CREATE_INFO,
            pNext: std::ptr::null(),
            usage,
        };
        let info = vulkan::ImageViewCreateInfo {
            sType: structure::IMAGE_VIEW_CREATE_INFO,
            pNext: if kind.is_mutable() {
                (&raw const usage_info).cast()
            } else {
                std::ptr::null()
            },
            flags: 0,
            image: resident.image,
            viewType: vulkan::IMAGE_VIEW_TYPE_2D,
            format,
            components: [0; 4],
            subresourceRange: vulkan::ImageSubresourceRange {
                levelCount: levels,
                ..kind.whole()
            },
        };
        let mut handle = 0;
        // SAFETY: структуры заполнены по спецификации, картинка жива.
        check(
            unsafe {
                (self.functions.CreateImageView)(self.device, &info, std::ptr::null(), &mut handle)
            },
            "vkCreateImageView",
        )?;
        resident.views.push((view, handle));
        Ok(handle)
    }

    fn destroy_resident(&self, resident: Resident) {
        resident.state.set(ResidentState::GONE);
        // SAFETY: всё создано `create_resident`; видеокарта им уже не пользуется — каждая
        // работа ждёт своего конца.
        let views: Vec<NonDispatchable> = resident.views.iter().map(|(_, view)| *view).collect();
        self.forget_views(&views);
        unsafe {
            for (_, view) in resident.views {
                (self.functions.DestroyImageView)(self.device, view, std::ptr::null());
            }
            (self.functions.DestroyImage)(self.device, resident.image, std::ptr::null());
            (self.functions.FreeMemory)(self.device, resident.memory, std::ptr::null());
        }
        RESIDENT_COUNT.fetch_sub(1, Ordering::AcqRel);
    }

    /// Единицы во всех точках буфера глубины в общей памяти.
    fn fill_far(&self, memory: u64, offset: u64, kind: ResidentKind) {
        let Some(address) = self
            .shared
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&memory)
            .map(|allocation| allocation.address as *mut u8)
        else {
            return;
        };
        let (width, height) = kind.size();
        let count = width as usize * height as usize;
        // SAFETY: точки буфера глубины лежат в этой общей памяти (их проверила работа,
        // создавшая картинку); память отображена на всё время жизни.
        let depths = unsafe {
            std::slice::from_raw_parts_mut(address.add(offset as usize).cast::<f32>(), count)
        };
        depths.fill(1.0);
    }

    /// Картинка вывода на экран, если кадр живёт у видеокарты и в общей памяти не новее:
    /// её описатель и раскладка. После показа — `presented`.
    pub(crate) fn resident_frame(
        &self,
        span: SharedSpan,
        width: u32,
        height: u32,
        srgb: bool,
    ) -> Option<(NonDispatchable, u32, vulkan::ImageSubresourceRange)> {
        let residents = self.residents();
        let resident = residents.get(&(span.memory, span.offset))?;
        let fits = matches!(
            resident.kind,
            ResidentKind::Color { float: false, srgb: frame_srgb, width: frame_width, height: frame_height, .. }
                if frame_srgb == srgb && frame_width == width && frame_height == height
        );
        let flags = resident.state.flags();
        (fits && flags & (ResidentState::HOST_NEWER | ResidentState::CLEAR_PENDING) == 0)
            .then_some((resident.image, resident.layout, resident.kind.whole()))
    }

    /// Кадр показан: картинка — в раскладке источника копирования.
    pub(crate) fn presented(&self, span: SharedSpan) {
        if let Some(resident) = self.residents().get_mut(&(span.memory, span.offset)) {
            resident.layout = vulkan::LAYOUT_TRANSFER_SOURCE;
        }
    }
}

impl Run<'_> {
    /// Картинка видеокарты для точек `span` в этой работе: номер в `images` (вид — `view`).
    /// Что сделать с ней до работы, записывает `prepare_residents`, что отметить после —
    /// `commit_residents`.
    pub(crate) fn use_resident(
        &mut self,
        span: SharedSpan,
        kind: ResidentKind,
        view: ViewKind,
        written: bool,
        new_layout: u32,
    ) -> Result<usize, String> {
        let shared = self.shared_place(span, kind_bytes(kind))?;
        let key = (span.memory, span.offset);
        let device = self.device;
        let mut residents = device.residents();
        let mut replaced = None;
        if let Some(existing) = residents.get(&key)
            && existing.kind != kind
        {
            if self.resident_uses.iter().any(|used| used.key == key) {
                return Err("one picture is used as two different pictures in one run".to_string());
            }
            let Some(old) = residents.remove(&key) else {
                return Err("a picture disappeared".to_string());
            };
            if old.state.flags() & ResidentState::DEVICE_NEWER != 0 {
                replaced = Some((old.image, old.layout, old.kind));
            }
            old.state.set(ResidentState::GONE);
            self.retired.push(old);
        }
        let resident = match residents.entry(key) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(device.create_resident(kind)?)
            }
        };
        let handle = device.resident_view(resident, view)?;
        let image = resident.image;
        match self.resident_uses.iter_mut().find(|used| used.key == key) {
            Some(used) => {
                if used.new_layout != new_layout {
                    return Err("one picture is used in two different ways in one run".to_string());
                }
                used.written |= written;
            }
            None => {
                let flags = resident.state.flags();
                let clear = flags & ResidentState::CLEAR_PENDING != 0;
                let upload = !clear && flags & ResidentState::HOST_NEWER != 0;
                self.resident_uses.push(ResidentUse {
                    key,
                    kind,
                    image,
                    old_layout: resident.layout,
                    new_layout,
                    upload: upload || replaced.is_some(),
                    clear,
                    written,
                    shared,
                    replaced,
                });
            }
        }
        drop(residents);
        self.images.push(crate::drawing::Image {
            image,
            memory: 0,
            view: handle,
            kind: [0; 7],
            borrowed: true,
        });
        Ok(self.images.len() - 1)
    }

    /// Команды до работы: каждая картинка — с точками из памяти (если там новее), залита
    /// (отложенная заливка глубины) и в раскладке работы.
    pub(crate) fn prepare_residents(&self, command_buffer: Handle) {
        let functions = self.functions();
        for used in &self.resident_uses {
            let range = used.kind.whole();
            // SAFETY: буфер команд начат; картинки и общая память живы до конца работы.
            unsafe {
                if let Some(replaced) = used.replaced {
                    record_download(functions, command_buffer, replaced, used.shared);
                    memory_barrier(
                        functions,
                        command_buffer,
                        vulkan::ACCESS_TRANSFER_WRITE,
                        vulkan::ACCESS_TRANSFER_READ,
                    );
                }
                if used.upload || used.clear {
                    transition(
                        functions,
                        command_buffer,
                        used.image,
                        range,
                        used.old_layout,
                        vulkan::LAYOUT_TRANSFER_DESTINATION,
                    );
                    if used.clear {
                        let far = vulkan::ClearDepthStencilValue {
                            depth: 1.0,
                            stencil: 0,
                        };
                        (functions.CmdClearDepthStencilImage)(
                            command_buffer,
                            used.image,
                            vulkan::LAYOUT_TRANSFER_DESTINATION,
                            &far,
                            1,
                            &range,
                        );
                    } else {
                        let regions = used.kind.copy_regions(used.shared.1);
                        (functions.CmdCopyBufferToImage)(
                            command_buffer,
                            used.shared.0,
                            used.image,
                            vulkan::LAYOUT_TRANSFER_DESTINATION,
                            regions.len() as u32,
                            regions.as_ptr(),
                        );
                    }
                    transition(
                        functions,
                        command_buffer,
                        used.image,
                        range,
                        vulkan::LAYOUT_TRANSFER_DESTINATION,
                        used.new_layout,
                    );
                } else {
                    transition(
                        functions,
                        command_buffer,
                        used.image,
                        range,
                        used.old_layout,
                        used.new_layout,
                    );
                }
            }
        }
    }

    /// Участки общей памяти, которые читают (копирование в картинку) и пишут (точки
    /// заменённой картинки) команды `prepare_residents`.
    pub(crate) fn resident_memory_uses(&self) -> Vec<(SharedSpan, bool)> {
        let mut uses = Vec::new();
        for used in &self.resident_uses {
            let span = SharedSpan {
                memory: used.key.0,
                offset: used.key.1,
                length: kind_bytes(used.kind),
            };
            if used.replaced.is_some() {
                uses.push((span, true));
            } else if used.upload {
                uses.push((span, false));
            }
        }
        uses
    }

    /// Работа выполнена: раскладки и флаги картинок — как после неё.
    pub(crate) fn commit_residents(&mut self) {
        let mut residents = self.device.residents();
        for used in self.resident_uses.drain(..) {
            let Some(resident) = residents.get_mut(&used.key) else {
                continue;
            };
            resident.layout = used.new_layout;
            let mut flags = resident.state.flags();
            if used.upload || used.clear {
                flags &= !(ResidentState::HOST_NEWER | ResidentState::CLEAR_PENDING);
            }
            if used.written {
                flags |= ResidentState::DEVICE_NEWER;
            }
            resident.state.set(flags);
        }
    }

    /// Картинки, заменённые картинками другого вида: прочь после работы.
    pub(crate) fn destroy_retired(&mut self) {
        if self.retired.is_empty() {
            return;
        }
        // Показ кадра может быть ещё в пути (`Presenter::in_flight`).
        unsafe { (self.functions().DeviceWaitIdle)(self.device.device) };
        for resident in std::mem::take(&mut self.retired) {
            self.device.destroy_resident(resident);
        }
    }
}

/// Сколько байтов точек у картинки.
fn kind_bytes(kind: ResidentKind) -> u64 {
    kind.copy_regions(0).last().map_or(0, |region| {
        region.bufferOffset
            + u64::from(region.imageExtent.width)
                * u64::from(region.imageExtent.height)
                * kind.point_bytes()
    })
}

/// Команды: все уровни картинки → общая память.
///
/// # Safety
/// Буфер команд начат; картинка и буфер живы до конца работы.
unsafe fn record_download(
    functions: &vulkan::Functions,
    command_buffer: Handle,
    (image, layout, kind): (NonDispatchable, u32, ResidentKind),
    (buffer, offset): (NonDispatchable, u64),
) {
    let regions = kind.copy_regions(offset);
    // SAFETY: по условию функции.
    unsafe {
        transition(
            functions,
            command_buffer,
            image,
            kind.whole(),
            layout,
            vulkan::LAYOUT_TRANSFER_SOURCE,
        );
        (functions.CmdCopyImageToBuffer)(
            command_buffer,
            image,
            vulkan::LAYOUT_TRANSFER_SOURCE,
            buffer,
            regions.len() as u32,
            regions.as_ptr(),
        );
    }
}

/// Смена раскладки с полной зависимостью: всё, что видеокарта делала раньше (в этой работе
/// или в прошлых), видно всему, что она делает после.
///
/// # Safety
/// Буфер команд начат, картинка жива.
pub(crate) unsafe fn transition(
    functions: &vulkan::Functions,
    command_buffer: Handle,
    image: NonDispatchable,
    range: vulkan::ImageSubresourceRange,
    old_layout: u32,
    new_layout: u32,
) {
    let barrier = vulkan::ImageMemoryBarrier {
        sType: structure::IMAGE_MEMORY_BARRIER,
        pNext: std::ptr::null(),
        srcAccessMask: vulkan::ACCESS_MEMORY_WRITE,
        dstAccessMask: vulkan::ACCESS_MEMORY_READ | vulkan::ACCESS_MEMORY_WRITE,
        oldLayout: old_layout,
        newLayout: new_layout,
        srcQueueFamilyIndex: vulkan::QUEUE_FAMILY_IGNORED,
        dstQueueFamilyIndex: vulkan::QUEUE_FAMILY_IGNORED,
        image,
        subresourceRange: range,
    };
    // SAFETY: по условию функции.
    unsafe {
        (functions.CmdPipelineBarrier)(
            command_buffer,
            vulkan::PIPELINE_STAGE_ALL_COMMANDS,
            vulkan::PIPELINE_STAGE_ALL_COMMANDS,
            0,
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
            1,
            &barrier,
        );
    }
}

/// Барьер памяти между командами.
///
/// # Safety
/// Буфер команд начат.
pub(crate) unsafe fn memory_barrier(
    functions: &vulkan::Functions,
    command_buffer: Handle,
    source_access: u32,
    destination_access: u32,
) {
    let barrier = vulkan::MemoryBarrier {
        sType: structure::MEMORY_BARRIER,
        pNext: std::ptr::null(),
        srcAccessMask: source_access,
        dstAccessMask: destination_access,
    };
    // SAFETY: по условию функции.
    unsafe {
        (functions.CmdPipelineBarrier)(
            command_buffer,
            vulkan::PIPELINE_STAGE_ALL_COMMANDS,
            vulkan::PIPELINE_STAGE_ALL_COMMANDS,
            0,
            1,
            &barrier,
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
        );
    }
}
