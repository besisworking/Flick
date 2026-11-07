//! Вывод кадра в окно через Vulkan: точки текстуры не покидают видеокарту.
//!
//! Кадр — точки `GpuTexture` в общей памяти. Каждый кадр видеокарта копирует их в картинку
//! (`R8G8B8A8`, sRGB или нет — как у текстуры), растягивает её на картинку цепочки кадров
//! (`vkCmdBlitImage`: масштаб и перевод формата, ближайшая точка) и показывает её
//! (`vkQueuePresentKHR`). Режим показа — FIFO: кадр уходит на экран с обновлением экрана,
//! поэтому частота кадров равна частоте монитора, без разрывов.

use std::ffi::c_void;

use crate::vulkan::{self, Extent2D, Handle, NonDispatchable, structure};
use crate::{GpuDevice, SharedSpan, check};

/// Вывод в одно окно: поверхность, цепочка кадров и всё для команд показа.
pub struct Presenter {
    surface: NonDispatchable,
    swapchain: NonDispatchable,
    images: Vec<NonDispatchable>,
    format: u32,
    extent: Extent2D,
    /// Картинка готова к показу — по семафору на картинку цепочки.
    rendered: Vec<NonDispatchable>,
    /// Кадры в пути (`FRAMES_IN_FLIGHT`): у каждого свой семафор «картинка цепочки
    /// получена», ограда и список команд. Пока видеокарта показывает один, процессор
    /// готовит следующий и не ждёт её.
    acquired: [NonDispatchable; FRAMES_IN_FLIGHT],
    fence: [NonDispatchable; FRAMES_IN_FLIGHT],
    pool: NonDispatchable,
    command_buffer: [Handle; FRAMES_IN_FLIGHT],
    /// Чей теперь черёд.
    slot: usize,
    /// Картинка кадра на видеокарте: точки текстуры копируются в неё.
    source: Option<SourceImage>,
    /// Цепочку нужно пересобрать (окно изменило размер).
    stale: bool,
    /// Кадр отправлен без ожидания (он растягивался из картинки, живущей у видеокарты): его
    /// ограду ждёт показ, которому достанется тот же черёд.
    in_flight: [bool; FRAMES_IN_FLIGHT],
}

/// Сколько показов может быть в пути. Ждать прошлый показ сразу — значит ждать и компоновщик
/// окон (картинка цепочки отдаётся с задержкой): процессор ждёт позапрошлый.
const FRAMES_IN_FLIGHT: usize = 2;

struct SourceImage {
    image: NonDispatchable,
    memory: NonDispatchable,
    width: u32,
    height: u32,
    srgb: bool,
}

// Описатели Vulkan — числа и указатели драйвера; вывод используется из одного потока за раз.
unsafe impl Send for Presenter {}

/// Что стало с кадром.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentOutcome {
    Shown,
    /// Окно свёрнуто (размер 0): показывать некуда. Темп кадров свёрнутой игры держит экран
    /// (`screen`, предел фоновых кадров).
    Skipped,
}

impl GpuDevice {
    /// Умеет ли видеокарта выводить в окно.
    pub fn can_present(&self) -> bool {
        self.present_functions.is_some()
    }

    /// Вывод в окно Windows: `module` — `HINSTANCE` программы, `window` — `HWND`.
    pub fn create_presenter(&self, module: usize, window: usize) -> Result<Presenter, String> {
        let present = self
            .present_functions
            .as_ref()
            .ok_or("the Vulkan driver cannot show frames in a window")?;
        let surface_info = vulkan::Win32SurfaceCreateInfo {
            sType: vulkan::STRUCTURE_WIN32_SURFACE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            hinstance: module as *mut c_void,
            hwnd: window as *mut c_void,
        };
        let mut surface = 0;
        // SAFETY: окно живо, пока жив вывод (его закрывают после вывода).
        check(
            unsafe {
                (present.CreateWin32SurfaceKHR)(
                    self.instance,
                    &surface_info,
                    std::ptr::null(),
                    &mut surface,
                )
            },
            "vkCreateWin32SurfaceKHR",
        )?;
        let mut presenter = Presenter {
            surface,
            swapchain: 0,
            images: Vec::new(),
            format: 0,
            extent: Extent2D::default(),
            rendered: Vec::new(),
            acquired: [0; FRAMES_IN_FLIGHT],
            fence: [0; FRAMES_IN_FLIGHT],
            pool: 0,
            command_buffer: [std::ptr::null_mut(); FRAMES_IN_FLIGHT],
            slot: 0,
            source: None,
            stale: true,
            in_flight: [false; FRAMES_IN_FLIGHT],
        };
        let result = self.prepare_presenter(&mut presenter);
        if let Err(error) = result {
            self.destroy_presenter(presenter);
            return Err(error);
        }
        Ok(presenter)
    }

    /// Проверка очереди, семафор, ограда и буфер команд.
    fn prepare_presenter(&self, presenter: &mut Presenter) -> Result<(), String> {
        let present = self
            .present_functions
            .as_ref()
            .ok_or("no present functions")?;
        let functions = &self.functions;
        let mut supported = 0;
        // SAFETY: видеокарта и поверхность живы.
        check(
            unsafe {
                (present.GetPhysicalDeviceSurfaceSupportKHR)(
                    self.physical,
                    self.queue_family,
                    presenter.surface,
                    &mut supported,
                )
            },
            "vkGetPhysicalDeviceSurfaceSupportKHR",
        )?;
        if supported == 0 {
            return Err("the video card's queue cannot show frames in this window".to_string());
        }
        let semaphore_info = vulkan::SemaphoreCreateInfo {
            sType: vulkan::STRUCTURE_SEMAPHORE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
        };
        let fence_info = vulkan::FenceCreateInfo {
            sType: structure::FENCE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
        };
        // SAFETY: структуры заполнены по спецификации; описатели кладутся в вывод и
        // уничтожаются `destroy_presenter`.
        for slot in 0..FRAMES_IN_FLIGHT {
            check(
                unsafe {
                    (functions.CreateSemaphore)(
                        self.device,
                        &semaphore_info,
                        std::ptr::null(),
                        &mut presenter.acquired[slot],
                    )
                },
                "vkCreateSemaphore",
            )?;
            check(
                unsafe {
                    (functions.CreateFence)(
                        self.device,
                        &fence_info,
                        std::ptr::null(),
                        &mut presenter.fence[slot],
                    )
                },
                "vkCreateFence",
            )?;
        }
        let pool_info = vulkan::CommandPoolCreateInfo {
            sType: structure::COMMAND_POOL_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: vulkan::COMMAND_POOL_RESET_COMMAND_BUFFER,
            queueFamilyIndex: self.queue_family,
        };
        check(
            unsafe {
                (functions.CreateCommandPool)(
                    self.device,
                    &pool_info,
                    std::ptr::null(),
                    &mut presenter.pool,
                )
            },
            "vkCreateCommandPool",
        )?;
        let allocate_info = vulkan::CommandBufferAllocateInfo {
            sType: structure::COMMAND_BUFFER_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            commandPool: presenter.pool,
            level: vulkan::COMMAND_BUFFER_PRIMARY,
            commandBufferCount: FRAMES_IN_FLIGHT as u32,
        };
        check(
            unsafe {
                (functions.AllocateCommandBuffers)(
                    self.device,
                    &allocate_info,
                    presenter.command_buffer.as_mut_ptr(),
                )
            },
            "vkAllocateCommandBuffers",
        )
    }

    /// Как окно показывает кадры. Без ожидания обновления экрана — так частоту кадров держит
    /// сама программа, а не экран и компоновщик окон (`vkQueuePresentKHR` в режиме FIFO
    /// стоил ~415 мкс на кадр на RTX 5060): «почтовый ящик» (новый кадр заменяет ждущий,
    /// без разрывов), иначе — сразу (возможны разрывы). `FLICK_SCREEN_VSYNC=1` — ждать
    /// обновления экрана (FIFO; есть всегда).
    fn present_mode(&self, surface: NonDispatchable) -> u32 {
        if std::env::var("FLICK_SCREEN_VSYNC").is_ok_and(|value| value == "1") {
            return vulkan::PRESENT_MODE_FIFO;
        }
        let Some(present) = &self.present_functions else {
            return vulkan::PRESENT_MODE_FIFO;
        };
        let mut count = 0;
        // SAFETY: поверхность жива; сначала число режимов, потом сами режимы.
        let counted = unsafe {
            (present.GetPhysicalDeviceSurfacePresentModesKHR)(
                self.physical,
                surface,
                &mut count,
                std::ptr::null_mut(),
            )
        };
        if counted != vulkan::SUCCESS {
            return vulkan::PRESENT_MODE_FIFO;
        }
        let mut modes = vec![0u32; count as usize];
        let listed = unsafe {
            (present.GetPhysicalDeviceSurfacePresentModesKHR)(
                self.physical,
                surface,
                &mut count,
                modes.as_mut_ptr(),
            )
        };
        if listed != vulkan::SUCCESS && listed != vulkan::INCOMPLETE {
            return vulkan::PRESENT_MODE_FIFO;
        }
        modes.truncate(count as usize);
        [vulkan::PRESENT_MODE_MAILBOX, vulkan::PRESENT_MODE_IMMEDIATE]
            .into_iter()
            .find(|mode| modes.contains(mode))
            .unwrap_or(vulkan::PRESENT_MODE_FIFO)
    }

    /// (Пере)собирает цепочку кадров под нынешний размер окна. `false` — окно свёрнуто.
    fn build_swapchain(
        &self,
        presenter: &mut Presenter,
        window_size: (u32, u32),
    ) -> Result<bool, String> {
        let present = self
            .present_functions
            .as_ref()
            .ok_or("no present functions")?;
        let functions = &self.functions;
        let mut capabilities = vulkan::SurfaceCapabilities::default();
        // SAFETY: видеокарта и поверхность живы.
        check(
            unsafe {
                (present.GetPhysicalDeviceSurfaceCapabilitiesKHR)(
                    self.physical,
                    presenter.surface,
                    &mut capabilities,
                )
            },
            "vkGetPhysicalDeviceSurfaceCapabilitiesKHR",
        )?;
        let extent = if capabilities.currentExtent.width == u32::MAX {
            Extent2D {
                width: window_size.0.clamp(
                    capabilities.minImageExtent.width,
                    capabilities.maxImageExtent.width,
                ),
                height: window_size.1.clamp(
                    capabilities.minImageExtent.height,
                    capabilities.maxImageExtent.height,
                ),
            }
        } else {
            capabilities.currentExtent
        };
        if extent.width == 0 || extent.height == 0 {
            return Ok(false);
        }
        if capabilities.supportedUsageFlags & vulkan::IMAGE_USAGE_TRANSFER_DESTINATION == 0 {
            return Err("the window's images cannot be copied into".to_string());
        }
        let mut format_count = 0;
        check(
            unsafe {
                (present.GetPhysicalDeviceSurfaceFormatsKHR)(
                    self.physical,
                    presenter.surface,
                    &mut format_count,
                    std::ptr::null_mut(),
                )
            },
            "vkGetPhysicalDeviceSurfaceFormatsKHR",
        )?;
        let mut formats = vec![vulkan::SurfaceFormat::default(); format_count as usize];
        check(
            unsafe {
                (present.GetPhysicalDeviceSurfaceFormatsKHR)(
                    self.physical,
                    presenter.surface,
                    &mut format_count,
                    formats.as_mut_ptr(),
                )
            },
            "vkGetPhysicalDeviceSurfaceFormatsKHR",
        )?;
        formats.truncate(format_count as usize);
        // Экран ждёт sRGB: картинка цепочки sRGB — копирование само кодирует линейную яркость.
        let chosen = formats
            .iter()
            .find(|format| {
                matches!(
                    format.format,
                    vulkan::FORMAT_B8G8R8A8_SRGB | vulkan::FORMAT_R8G8B8A8_SRGB
                ) && format.colorSpace == vulkan::COLOR_SPACE_SRGB_NONLINEAR
            })
            .or_else(|| formats.first())
            .copied()
            .ok_or("the window offers no image formats")?;
        let present_mode = self.present_mode(presenter.surface);
        crate::waits::PRESENT_MODE.store(present_mode, std::sync::atomic::Ordering::Relaxed);
        // Почтовому ящику нужно три картинки: одна на экране, одна ждёт, в третью рисуем.
        let mut image_count =
            (capabilities.minImageCount + 1).max(if present_mode == vulkan::PRESENT_MODE_MAILBOX {
                3
            } else {
                0
            });
        if capabilities.maxImageCount != 0 {
            image_count = image_count.min(capabilities.maxImageCount);
        }
        let composite_alpha =
            if capabilities.supportedCompositeAlpha & vulkan::COMPOSITE_ALPHA_OPAQUE != 0 {
                vulkan::COMPOSITE_ALPHA_OPAQUE
            } else {
                1 << capabilities.supportedCompositeAlpha.trailing_zeros()
            };
        // SAFETY: прежняя цепочка больше не используется — ждём конца работы видеокарты.
        unsafe {
            (functions.DeviceWaitIdle)(self.device);
        }
        let old_swapchain = presenter.swapchain;
        let info = vulkan::SwapchainCreateInfo {
            sType: vulkan::STRUCTURE_SWAPCHAIN_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            surface: presenter.surface,
            minImageCount: image_count,
            imageFormat: chosen.format,
            imageColorSpace: chosen.colorSpace,
            imageExtent: extent,
            imageArrayLayers: 1,
            imageUsage: vulkan::IMAGE_USAGE_TRANSFER_DESTINATION,
            imageSharingMode: 0,
            queueFamilyIndexCount: 0,
            pQueueFamilyIndices: std::ptr::null(),
            preTransform: capabilities.currentTransform,
            compositeAlpha: composite_alpha,
            presentMode: present_mode,
            clipped: 1,
            oldSwapchain: old_swapchain,
        };
        let mut swapchain = 0;
        check(
            unsafe {
                (present.CreateSwapchainKHR)(self.device, &info, std::ptr::null(), &mut swapchain)
            },
            "vkCreateSwapchainKHR",
        )?;
        // SAFETY: прежняя цепочка заменена и не используется.
        unsafe {
            if old_swapchain != 0 {
                (present.DestroySwapchainKHR)(self.device, old_swapchain, std::ptr::null());
            }
            for semaphore in presenter.rendered.drain(..) {
                (functions.DestroySemaphore)(self.device, semaphore, std::ptr::null());
            }
        }
        presenter.swapchain = swapchain;
        presenter.format = chosen.format;
        presenter.extent = extent;
        let mut count = 0;
        check(
            unsafe {
                (present.GetSwapchainImagesKHR)(
                    self.device,
                    swapchain,
                    &mut count,
                    std::ptr::null_mut(),
                )
            },
            "vkGetSwapchainImagesKHR",
        )?;
        let mut images = vec![0; count as usize];
        check(
            unsafe {
                (present.GetSwapchainImagesKHR)(
                    self.device,
                    swapchain,
                    &mut count,
                    images.as_mut_ptr(),
                )
            },
            "vkGetSwapchainImagesKHR",
        )?;
        images.truncate(count as usize);
        let semaphore_info = vulkan::SemaphoreCreateInfo {
            sType: vulkan::STRUCTURE_SEMAPHORE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
        };
        for _ in &images {
            let mut semaphore = 0;
            check(
                unsafe {
                    (functions.CreateSemaphore)(
                        self.device,
                        &semaphore_info,
                        std::ptr::null(),
                        &mut semaphore,
                    )
                },
                "vkCreateSemaphore",
            )?;
            presenter.rendered.push(semaphore);
        }
        presenter.images = images;
        presenter.stale = false;
        Ok(true)
    }

    /// Картинка кадра нужного размера и формата (прежняя — если подходит).
    fn source_image(
        &self,
        presenter: &mut Presenter,
        width: u32,
        height: u32,
        srgb: bool,
    ) -> Result<NonDispatchable, String> {
        if let Some(source) = &presenter.source
            && source.width == width
            && source.height == height
            && source.srgb == srgb
        {
            return Ok(source.image);
        }
        let functions = &self.functions;
        if let Some(old) = presenter.source.take() {
            // SAFETY: прошлый кадр уже показан — ограда дождана.
            unsafe {
                (functions.DestroyImage)(self.device, old.image, std::ptr::null());
                (functions.FreeMemory)(self.device, old.memory, std::ptr::null());
            }
        }
        let info = vulkan::ImageCreateInfo {
            sType: structure::IMAGE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            imageType: 1, // 2D
            format: crate::textures::texture_format(false, srgb),
            extent: vulkan::Extent3D {
                width,
                height,
                depth: 1,
            },
            mipLevels: 1,
            arrayLayers: 1,
            samples: 1,
            tiling: 0, // OPTIMAL
            usage: vulkan::IMAGE_USAGE_TRANSFER_DESTINATION | vulkan::IMAGE_USAGE_TRANSFER_SOURCE,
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
            return Err("no memory for the frame image".to_string());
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
        presenter.source = Some(SourceImage {
            image,
            memory,
            width,
            height,
            srgb,
        });
        Ok(image)
    }

    /// Показывает кадр: `source` — точки текстуры (`width × height` чисел RGBA) в общей
    /// памяти, `srgb` — ступени в гамме sRGB, `window_size` — размер внутренней части окна.
    /// Ждёт, пока видеокарта скопирует точки: после ответа текстуру можно менять.
    pub fn present(
        &self,
        presenter: &mut Presenter,
        source: SharedSpan,
        width: u32,
        height: u32,
        srgb: bool,
        window_size: (u32, u32),
    ) -> Result<PresentOutcome, String> {
        let outcome = self.present_frame(presenter, source, (width, height, srgb), window_size);
        // Кадр не показан (окно свёрнуто, ошибка): записанное — видеокарте отдельно.
        let submitted = self.submit_work();
        let outcome = outcome?;
        submitted?;
        Ok(outcome)
    }

    fn present_frame(
        &self,
        presenter: &mut Presenter,
        source: SharedSpan,
        (width, height, srgb): (u32, u32, bool),
        window_size: (u32, u32),
    ) -> Result<PresentOutcome, String> {
        let present = self
            .present_functions
            .as_ref()
            .ok_or("no present functions")?;
        let functions = &self.functions;
        // Список команд, ограда и семафор получения картинки свободны, только когда прошлый
        // кадр сделан.
        let slot = presenter.slot;
        let fence = presenter.fence[slot];
        if presenter.in_flight[slot] {
            let waited = crate::waits::measure(crate::waits::Spent::EarlierFrames, || {
                check(
                    unsafe { (functions.WaitForFences)(self.device, 1, &fence, 1, 20_000_000_000) },
                    "vkWaitForFences",
                )
            });
            // Пачки, сделанные к этому кадру, освобождаются — до сброса ограды: пачки,
            // ушедшие с тем показом, узнают о конце по ней.
            self.collect_finished_work();
            check(
                unsafe { (functions.ResetFences)(self.device, 1, &fence) },
                "vkResetFences",
            )?;
            presenter.in_flight[slot] = false;
            waited?;
        } else {
            self.collect_finished_work();
        }
        if source.length < u64::from(width) * u64::from(height) * 4 {
            return Err("the frame has fewer points than its size".to_string());
        }
        let buffer = self
            .shared_buffer(source.memory)
            .ok_or("the frame is not in the video card's memory")?;
        // Окно сменило размер (Alt+Enter, растянули): не все драйверы говорят об этом сами.
        if window_size.0 != 0
            && window_size.1 != 0
            && (window_size.0, window_size.1) != (presenter.extent.width, presenter.extent.height)
        {
            presenter.stale = true;
        }
        if presenter.stale && !self.build_swapchain(presenter, window_size)? {
            return Ok(PresentOutcome::Skipped);
        }
        // Кадр, который живёт в памяти видеокарты (его нарисовала она), растягивается прямо
        // оттуда; иначе его точки копируются из общей памяти в картинку кадра.
        let resident = self.resident_frame(source, width, height, srgb);
        let source_image = match resident {
            Some((image, ..)) => image,
            None => self.source_image(presenter, width, height, srgb)?,
        };
        let mut index = 0;
        // SAFETY: цепочка и семафор живы; ожидание — без предела (FIFO отдаёт картинку с
        // обновлением экрана).
        let acquired = crate::waits::measure(crate::waits::Spent::WindowPictures, || unsafe {
            (present.AcquireNextImageKHR)(
                self.device,
                presenter.swapchain,
                u64::MAX,
                presenter.acquired[slot],
                0,
                &mut index,
            )
        });
        if acquired == vulkan::ERROR_OUT_OF_DATE {
            presenter.stale = true;
            return Ok(PresentOutcome::Skipped);
        }
        if acquired != vulkan::SUBOPTIMAL {
            check(acquired, "vkAcquireNextImageKHR")?;
        }
        let target = presenter.images[index as usize];
        let command_buffer = presenter.command_buffer[slot];
        let begin_info = vulkan::CommandBufferBeginInfo {
            sType: structure::COMMAND_BUFFER_BEGIN_INFO,
            pNext: std::ptr::null(),
            flags: vulkan::COMMAND_BUFFER_ONE_TIME_SUBMIT,
            pInheritanceInfo: std::ptr::null(),
        };
        // SAFETY: буфер команд свободен — прошлый кадр дождан оградой.
        check(
            unsafe { (functions.BeginCommandBuffer)(command_buffer, &begin_info) },
            "vkBeginCommandBuffer",
        )?;
        let color = vulkan::ImageSubresourceLayers {
            aspectMask: vulkan::ASPECT_COLOR,
            mipLevel: 0,
            baseArrayLayer: 0,
            layerCount: 1,
        };
        let copy = vulkan::BufferImageCopy {
            bufferOffset: source.offset,
            bufferRowLength: 0,
            bufferImageHeight: 0,
            imageSubresource: vulkan::ImageSubresourceLayers {
                aspectMask: vulkan::ASPECT_COLOR,
                mipLevel: 0,
                baseArrayLayer: 0,
                layerCount: 1,
            },
            imageOffset: [0, 0, 0],
            imageExtent: vulkan::Extent3D {
                width,
                height,
                depth: 1,
            },
        };
        // Кадр — с прежними пропорциями посередине, по краям — чёрные полосы.
        let place = fit(
            width,
            height,
            presenter.extent.width,
            presenter.extent.height,
        );
        let blit = vulkan::ImageBlit {
            srcSubresource: color,
            srcOffsets: [[0, 0, 0], [width as i32, height as i32, 1]],
            dstSubresource: vulkan::ImageSubresourceLayers {
                aspectMask: vulkan::ASPECT_COLOR,
                mipLevel: 0,
                baseArrayLayer: 0,
                layerCount: 1,
            },
            dstOffsets: [
                [place.0, place.1, 0],
                [place.0 + place.2 as i32, place.1 + place.3 as i32, 1],
            ],
        };
        // SAFETY: буфер команд начат; картинки и буфер живы до конца кадра.
        unsafe {
            match resident {
                Some((image, layout, range)) => crate::resident::transition(
                    functions,
                    command_buffer,
                    image,
                    range,
                    layout,
                    vulkan::LAYOUT_TRANSFER_SOURCE,
                ),
                None => {
                    self.layout_barrier(
                        command_buffer,
                        source_image,
                        (
                            vulkan::LAYOUT_UNDEFINED,
                            vulkan::LAYOUT_TRANSFER_DESTINATION,
                        ),
                        (0, vulkan::ACCESS_TRANSFER_WRITE),
                        vulkan::PIPELINE_STAGE_TOP_OF_PIPE,
                    );
                    (functions.CmdCopyBufferToImage)(
                        command_buffer,
                        buffer,
                        source_image,
                        vulkan::LAYOUT_TRANSFER_DESTINATION,
                        1,
                        &copy,
                    );
                    self.layout_barrier(
                        command_buffer,
                        source_image,
                        (
                            vulkan::LAYOUT_TRANSFER_DESTINATION,
                            vulkan::LAYOUT_TRANSFER_SOURCE,
                        ),
                        (vulkan::ACCESS_TRANSFER_WRITE, vulkan::ACCESS_TRANSFER_READ),
                        vulkan::PIPELINE_STAGE_TRANSFER,
                    );
                }
            }
            self.layout_barrier(
                command_buffer,
                target,
                (
                    vulkan::LAYOUT_UNDEFINED,
                    vulkan::LAYOUT_TRANSFER_DESTINATION,
                ),
                (0, vulkan::ACCESS_TRANSFER_WRITE),
                // Стадия, на которой ждёт семафор получения картинки: раскладка меняется
                // только после того, как экран отдал картинку.
                vulkan::PIPELINE_STAGE_TRANSFER,
            );
            let black = [0.0f32, 0.0, 0.0, 1.0];
            let whole = vulkan::ImageSubresourceRange {
                aspectMask: vulkan::ASPECT_COLOR,
                baseMipLevel: 0,
                levelCount: 1,
                baseArrayLayer: 0,
                layerCount: 1,
            };
            (functions.CmdClearColorImage)(
                command_buffer,
                target,
                vulkan::LAYOUT_TRANSFER_DESTINATION,
                &black,
                1,
                &whole,
            );
            // Очистка и копирование пишут одну картинку: копирование — после очистки.
            self.layout_barrier(
                command_buffer,
                target,
                (
                    vulkan::LAYOUT_TRANSFER_DESTINATION,
                    vulkan::LAYOUT_TRANSFER_DESTINATION,
                ),
                (vulkan::ACCESS_TRANSFER_WRITE, vulkan::ACCESS_TRANSFER_WRITE),
                vulkan::PIPELINE_STAGE_TRANSFER,
            );
            (functions.CmdBlitImage)(
                command_buffer,
                source_image,
                vulkan::LAYOUT_TRANSFER_SOURCE,
                target,
                vulkan::LAYOUT_TRANSFER_DESTINATION,
                1,
                &blit,
                vulkan::FILTER_NEAREST,
            );
            self.layout_barrier(
                command_buffer,
                target,
                (
                    vulkan::LAYOUT_TRANSFER_DESTINATION,
                    vulkan::LAYOUT_PRESENT_SOURCE,
                ),
                (vulkan::ACCESS_TRANSFER_WRITE, 0),
                vulkan::PIPELINE_STAGE_TRANSFER,
            );
        }
        check(
            unsafe { (functions.EndCommandBuffer)(command_buffer) },
            "vkEndCommandBuffer",
        )?;
        let rendered = presenter.rendered[index as usize];
        let wait_stage = vulkan::PIPELINE_STAGE_TRANSFER;
        // Записанное с прошлого показа уходит той же отправкой, перед растяжением кадра.
        let batch = self.end_open_batch()?;
        let batch_buffer = batch.as_ref().map(GpuDevice::command_buffer_of);
        let mut submits = Vec::with_capacity(2);
        if let Some(batch_buffer) = &batch_buffer {
            submits.push(vulkan::SubmitInfo {
                sType: structure::SUBMIT_INFO,
                pNext: std::ptr::null(),
                waitSemaphoreCount: 0,
                pWaitSemaphores: std::ptr::null(),
                pWaitDstStageMask: std::ptr::null(),
                commandBufferCount: 1,
                pCommandBuffers: batch_buffer,
                signalSemaphoreCount: 0,
                pSignalSemaphores: std::ptr::null(),
            });
        }
        submits.push(vulkan::SubmitInfo {
            sType: structure::SUBMIT_INFO,
            pNext: std::ptr::null(),
            waitSemaphoreCount: 1,
            pWaitSemaphores: &presenter.acquired[slot],
            pWaitDstStageMask: &wait_stage,
            commandBufferCount: 1,
            pCommandBuffers: &command_buffer,
            signalSemaphoreCount: 1,
            pSignalSemaphores: &rendered,
        });
        // SAFETY: всё живо; ограда не сигнальна (сброшена после прошлого кадра).
        let submitted = check(
            crate::waits::measure(crate::waits::Spent::Submits, || unsafe {
                (functions.QueueSubmit)(self.queue, submits.len() as u32, submits.as_ptr(), fence)
            }),
            "vkQueueSubmit",
        );
        if let Some(batch) = batch {
            self.submitted_with(batch, submitted.is_ok().then_some(fence));
        }
        submitted?;
        presenter.slot = (slot + 1) % FRAMES_IN_FLIGHT;
        let present_info = vulkan::PresentInfo {
            sType: vulkan::STRUCTURE_PRESENT_INFO,
            pNext: std::ptr::null(),
            waitSemaphoreCount: 1,
            pWaitSemaphores: &rendered,
            swapchainCount: 1,
            pSwapchains: &presenter.swapchain,
            pImageIndices: &index,
            pResults: std::ptr::null_mut(),
        };
        let shown = crate::waits::measure(crate::waits::Spent::Presents, || unsafe {
            (present.QueuePresentKHR)(self.queue, &present_info)
        });
        if resident.is_some() {
            // Кадр живёт у видеокарты: процессор его точек не касается (а если коснётся —
            // `download_resident` встанет в очередь после этого показа), ждать незачем.
            self.presented(source);
            presenter.in_flight[slot] = true;
            if shown == vulkan::ERROR_OUT_OF_DATE || shown == vulkan::SUBOPTIMAL {
                presenter.stale = true;
            } else {
                check(shown, "vkQueuePresentKHR")?;
            }
            if acquired == vulkan::SUBOPTIMAL {
                presenter.stale = true;
            }
            return Ok(PresentOutcome::Shown);
        }
        // Точки текстуры скопированы — после этого программа может их менять.
        let waited = crate::waits::measure(crate::waits::Spent::SingleRuns, || {
            check(
                unsafe { (functions.WaitForFences)(self.device, 1, &fence, 1, 20_000_000_000) },
                "vkWaitForFences",
            )
        });
        self.collect_finished_work();
        check(
            unsafe { (functions.ResetFences)(self.device, 1, &fence) },
            "vkResetFences",
        )?;
        waited?;
        if shown == vulkan::ERROR_OUT_OF_DATE || shown == vulkan::SUBOPTIMAL {
            presenter.stale = true;
        } else {
            check(shown, "vkQueuePresentKHR")?;
        }
        if acquired == vulkan::SUBOPTIMAL {
            presenter.stale = true;
        }
        Ok(PresentOutcome::Shown)
    }

    /// Барьер смены раскладки картинки (одна копия цвета).
    ///
    /// # Safety
    /// Буфер команд начат, картинка жива.
    unsafe fn layout_barrier(
        &self,
        command_buffer: Handle,
        image: NonDispatchable,
        (old_layout, new_layout): (u32, u32),
        (source_access, destination_access): (u32, u32),
        source_stage: u32,
    ) {
        let barrier = vulkan::ImageMemoryBarrier {
            sType: structure::IMAGE_MEMORY_BARRIER,
            pNext: std::ptr::null(),
            srcAccessMask: source_access,
            dstAccessMask: destination_access,
            oldLayout: old_layout,
            newLayout: new_layout,
            srcQueueFamilyIndex: !0,
            dstQueueFamilyIndex: !0,
            image,
            subresourceRange: vulkan::ImageSubresourceRange {
                aspectMask: vulkan::ASPECT_COLOR,
                baseMipLevel: 0,
                levelCount: 1,
                baseArrayLayer: 0,
                layerCount: 1,
            },
        };
        let destination_stage = if new_layout == vulkan::LAYOUT_PRESENT_SOURCE {
            vulkan::PIPELINE_STAGE_BOTTOM_OF_PIPE
        } else {
            vulkan::PIPELINE_STAGE_TRANSFER
        };
        // SAFETY: по условию функции.
        unsafe {
            (self.functions.CmdPipelineBarrier)(
                command_buffer,
                source_stage,
                destination_stage,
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

    /// Уничтожает вывод (до того, как закроется окно).
    pub fn destroy_presenter(&self, presenter: Presenter) {
        // Пачки, ушедшие с показами, узнают о конце по оградам вывода: их — дождаться до того,
        // как ограды исчезнут (иначе ожидание потом коснулось бы уничтоженной ограды).
        if let Err(error) = self.finish_work() {
            eprintln!("warning: the video card failed while the window closed ({error})");
        }
        let functions = &self.functions;
        // SAFETY: всё создано этим выводом; сначала ждём конца работы видеокарты.
        unsafe {
            (functions.DeviceWaitIdle)(self.device);
            if let Some(source) = presenter.source {
                (functions.DestroyImage)(self.device, source.image, std::ptr::null());
                (functions.FreeMemory)(self.device, source.memory, std::ptr::null());
            }
            for semaphore in presenter.rendered {
                (functions.DestroySemaphore)(self.device, semaphore, std::ptr::null());
            }
            for semaphore in presenter.acquired {
                if semaphore != 0 {
                    (functions.DestroySemaphore)(self.device, semaphore, std::ptr::null());
                }
            }
            for fence in presenter.fence {
                if fence != 0 {
                    (functions.DestroyFence)(self.device, fence, std::ptr::null());
                }
            }
            if presenter.pool != 0 {
                (functions.DestroyCommandPool)(self.device, presenter.pool, std::ptr::null());
            }
            if let Some(present) = &self.present_functions {
                if presenter.swapchain != 0 {
                    (present.DestroySwapchainKHR)(
                        self.device,
                        presenter.swapchain,
                        std::ptr::null(),
                    );
                }
                (present.DestroySurfaceKHR)(self.instance, presenter.surface, std::ptr::null());
            }
        }
    }
}

/// Где кадр в картинке окна: целиком, с прежними пропорциями, посередине (так же считает
/// экран для мыши — `screen::fit`). Левый край, верх, ширина, высота.
fn fit(
    frame_width: u32,
    frame_height: u32,
    area_width: u32,
    area_height: u32,
) -> (i32, i32, u32, u32) {
    if frame_width == 0 || frame_height == 0 {
        return (0, 0, area_width, area_height);
    }
    let scale = (f64::from(area_width) / f64::from(frame_width))
        .min(f64::from(area_height) / f64::from(frame_height));
    let width = ((f64::from(frame_width) * scale).round() as u32).min(area_width);
    let height = ((f64::from(frame_height) * scale).round() as u32).min(area_height);
    (
        ((area_width - width) / 2) as i32,
        ((area_height - height) / 2) as i32,
        width,
        height,
    )
}
