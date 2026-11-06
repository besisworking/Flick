//! Что видеокарта хранит между запусками, чтобы не создавать заново на каждый вызов:
//! списки команд с оградами, пулы наборов привязок, сэмплеры, проходы рисования и наборы
//! картинок проходов. Создание любого из них — вызов драйвера (в Windows — микросекунды
//! и больше), а игра делает несколько запусков на каждый кадр.

use std::sync::PoisonError;

use crate::vulkan::{self, Handle, NonDispatchable, structure};
use crate::{GpuDevice, Run, check};

/// Сколько готовых списков команд и пулов наборов держит запас.
const SPARE_CONTEXTS: usize = 8;
const SPARE_DESCRIPTOR_POOLS: usize = 8;
/// Привязок каждого вида в общем пуле наборов: больше у одного запуска не бывает
/// (`gpu_code`: до 16 текстур у шейдера), иначе пул — свой.
const POOL_STORAGE_BUFFERS: u32 = 64;
const POOL_IMAGES: u32 = 32;

/// Список команд, его пул и ограда.
pub(crate) struct Context {
    pool: NonDispatchable,
    pub(crate) command_buffer: Handle,
    pub(crate) fence: NonDispatchable,
    /// Отправлен, и дождались ли его конца.
    pub(crate) submitted: bool,
    pub(crate) waited: bool,
}

/// Ключ набора картинок прохода: проход, виды, размер.
pub(crate) type FramebufferKey = (NonDispatchable, Vec<NonDispatchable>, u32, u32);

/// Запас видеокарты.
#[derive(Default)]
pub(crate) struct Reused {
    contexts: Vec<Context>,
    descriptor_pools: Vec<NonDispatchable>,
    pub(crate) samplers: Vec<(gpu_code::Sampling, NonDispatchable)>,
    pub(crate) render_passes: Vec<((u32, bool), NonDispatchable)>,
    pub(crate) framebuffers: Vec<(FramebufferKey, NonDispatchable)>,
}

impl GpuDevice {
    pub(crate) fn reused(&self) -> std::sync::MutexGuard<'_, Reused> {
        self.reused.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Виды картинок уничтожаются: наборы картинок проходов с ними — тоже.
    pub(crate) fn forget_views(&self, views: &[NonDispatchable]) {
        if views.is_empty() {
            return;
        }
        let mut reused = self.reused();
        let mut kept = Vec::new();
        for (key, framebuffer) in std::mem::take(&mut reused.framebuffers) {
            if key.1.iter().any(|view| views.contains(view)) {
                // SAFETY: набор создан `framebuffer`; работы с ним закончены (виды
                // уничтожаются только после ожидания видеокарты).
                unsafe {
                    (self.functions.DestroyFramebuffer)(self.device, framebuffer, std::ptr::null())
                };
            } else {
                kept.push((key, framebuffer));
            }
        }
        reused.framebuffers = kept;
    }

    /// Весь запас — прочь (видеокарта закрывается; работа уже дождана).
    pub(crate) fn destroy_reused(&self) {
        let reused = std::mem::take(&mut *self.reused());
        let functions = &self.functions;
        // SAFETY: всё создано этой видеокартой и больше не используется.
        unsafe {
            for context in reused.contexts {
                (functions.DestroyFence)(self.device, context.fence, std::ptr::null());
                (functions.DestroyCommandPool)(self.device, context.pool, std::ptr::null());
            }
            for pool in reused.descriptor_pools {
                (functions.DestroyDescriptorPool)(self.device, pool, std::ptr::null());
            }
            for (_, sampler) in reused.samplers {
                (functions.DestroySampler)(self.device, sampler, std::ptr::null());
            }
            for (_, framebuffer) in reused.framebuffers {
                (functions.DestroyFramebuffer)(self.device, framebuffer, std::ptr::null());
            }
            for (_, render_pass) in reused.render_passes {
                (functions.DestroyRenderPass)(self.device, render_pass, std::ptr::null());
            }
        }
    }
}

impl Run<'_> {
    /// Список команд из запаса (или новый), уже начатый.
    pub(crate) fn command_buffer(&mut self) -> Result<Handle, String> {
        let functions = self.functions();
        let device = self.device.device;
        let spare = self.device.reused().contexts.pop();
        let context = match spare {
            Some(context) => context,
            None => {
                let pool_info = vulkan::CommandPoolCreateInfo {
                    sType: structure::COMMAND_POOL_CREATE_INFO,
                    pNext: std::ptr::null(),
                    flags: 0,
                    queueFamilyIndex: self.device.queue_family,
                };
                let mut pool = 0;
                check(
                    unsafe {
                        (functions.CreateCommandPool)(
                            device,
                            &pool_info,
                            std::ptr::null(),
                            &mut pool,
                        )
                    },
                    "vkCreateCommandPool",
                )?;
                let allocate_info = vulkan::CommandBufferAllocateInfo {
                    sType: structure::COMMAND_BUFFER_ALLOCATE_INFO,
                    pNext: std::ptr::null(),
                    commandPool: pool,
                    level: vulkan::COMMAND_BUFFER_PRIMARY,
                    commandBufferCount: 1,
                };
                let mut command_buffer: Handle = std::ptr::null_mut();
                let fence_info = vulkan::FenceCreateInfo {
                    sType: structure::FENCE_CREATE_INFO,
                    pNext: std::ptr::null(),
                    flags: 0,
                };
                let mut fence = 0;
                let created = check(
                    unsafe {
                        (functions.AllocateCommandBuffers)(
                            device,
                            &allocate_info,
                            &mut command_buffer,
                        )
                    },
                    "vkAllocateCommandBuffers",
                )
                .and_then(|()| {
                    check(
                        unsafe {
                            (functions.CreateFence)(
                                device,
                                &fence_info,
                                std::ptr::null(),
                                &mut fence,
                            )
                        },
                        "vkCreateFence",
                    )
                });
                if let Err(error) = created {
                    unsafe { (functions.DestroyCommandPool)(device, pool, std::ptr::null()) };
                    return Err(error);
                }
                Context {
                    pool,
                    command_buffer,
                    fence,
                    submitted: false,
                    waited: false,
                }
            }
        };
        let command_buffer = context.command_buffer;
        self.contexts.push(context);
        let begin_info = vulkan::CommandBufferBeginInfo {
            sType: structure::COMMAND_BUFFER_BEGIN_INFO,
            pNext: std::ptr::null(),
            flags: vulkan::COMMAND_BUFFER_ONE_TIME_SUBMIT,
            pInheritanceInfo: std::ptr::null(),
        };
        check(
            unsafe { (functions.BeginCommandBuffer)(command_buffer, &begin_info) },
            "vkBeginCommandBuffer",
        )?;
        Ok(command_buffer)
    }

    /// Заканчивает список команд, отправляет в очередь и ждёт (до 20 секунд).
    pub(crate) fn submit_and_wait(&mut self, command_buffer: Handle) -> Result<(), String> {
        let functions = self.functions();
        let device = self.device.device;
        let Some(position) = self
            .contexts
            .iter()
            .position(|context| context.command_buffer == command_buffer)
        else {
            return Err("a command buffer of another run".to_string());
        };
        check(
            unsafe { (functions.EndCommandBuffer)(command_buffer) },
            "vkEndCommandBuffer",
        )?;
        let fence = self.contexts[position].fence;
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
                (functions.QueueSubmit)(self.device.queue, 1, &submit, fence)
            }),
            "vkQueueSubmit",
        )?;
        self.contexts[position].submitted = true;
        crate::waits::measure(crate::waits::Spent::SingleRuns, || {
            check(
                unsafe { (functions.WaitForFences)(device, 1, &fence, 1, 20_000_000_000) },
                "vkWaitForFences",
            )
        })?;
        self.contexts[position].waited = true;
        Ok(())
    }

    /// Пул наборов привязок для `bindings` (набор 0) и буфера ловушек (набор 1): общий из
    /// запаса, если хватает места, иначе — свой на этот запуск.
    pub(crate) fn descriptor_pool(
        &mut self,
        bindings: &[(u32, u32)],
    ) -> Result<NonDispatchable, String> {
        let functions = self.functions();
        let device = self.device.device;
        let mut pool_sizes: Vec<vulkan::DescriptorPoolSize> = Vec::new();
        let traps = (0, vulkan::DESCRIPTOR_STORAGE_BUFFER);
        for &(_, descriptor_type) in bindings.iter().chain([&traps]) {
            match pool_sizes
                .iter_mut()
                .find(|size| size.descriptorType == descriptor_type)
            {
                Some(size) => size.descriptorCount += 1,
                None => pool_sizes.push(vulkan::DescriptorPoolSize {
                    descriptorType: descriptor_type,
                    descriptorCount: 1,
                }),
            }
        }
        let fits_shared = pool_sizes.iter().all(|size| match size.descriptorType {
            vulkan::DESCRIPTOR_STORAGE_BUFFER => size.descriptorCount <= POOL_STORAGE_BUFFERS,
            vulkan::DESCRIPTOR_STORAGE_IMAGE | vulkan::DESCRIPTOR_COMBINED_IMAGE_SAMPLER => {
                size.descriptorCount <= POOL_IMAGES
            }
            _ => false,
        });
        if fits_shared {
            if let Some(pool) = self.device.reused().descriptor_pools.pop() {
                self.descriptor_pools.push((pool, true));
                return Ok(pool);
            }
            pool_sizes = vec![
                vulkan::DescriptorPoolSize {
                    descriptorType: vulkan::DESCRIPTOR_STORAGE_BUFFER,
                    descriptorCount: POOL_STORAGE_BUFFERS,
                },
                vulkan::DescriptorPoolSize {
                    descriptorType: vulkan::DESCRIPTOR_STORAGE_IMAGE,
                    descriptorCount: POOL_IMAGES,
                },
                vulkan::DescriptorPoolSize {
                    descriptorType: vulkan::DESCRIPTOR_COMBINED_IMAGE_SAMPLER,
                    descriptorCount: POOL_IMAGES,
                },
            ];
        }
        let pool_info = vulkan::DescriptorPoolCreateInfo {
            sType: structure::DESCRIPTOR_POOL_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            maxSets: 2,
            poolSizeCount: pool_sizes.len() as u32,
            pPoolSizes: pool_sizes.as_ptr(),
        };
        let mut pool = 0;
        check(
            unsafe {
                (functions.CreateDescriptorPool)(device, &pool_info, std::ptr::null(), &mut pool)
            },
            "vkCreateDescriptorPool",
        )?;
        self.descriptor_pools.push((pool, fits_shared));
        Ok(pool)
    }

    /// Конец запуска: если отправленное не дождано (ошибка), видеокарта дожидается целиком;
    /// списки команд и пулы наборов очищаются и возвращаются в запас.
    pub(crate) fn return_reused(&mut self) {
        let functions = self.functions();
        let device = self.device.device;
        let contexts = std::mem::take(&mut self.contexts);
        let pools = std::mem::take(&mut self.descriptor_pools);
        // SAFETY: всё создано этой видеокартой; после ожидания видеокарта ими не пользуется.
        unsafe {
            if contexts
                .iter()
                .any(|context| context.submitted && !context.waited)
            {
                (functions.DeviceWaitIdle)(device);
            }
            let mut reused = self.device.reused();
            for mut context in contexts {
                let reset = (!context.submitted
                    || (functions.ResetFences)(device, 1, &context.fence) == vulkan::SUCCESS)
                    && (functions.ResetCommandPool)(device, context.pool, 0) == vulkan::SUCCESS;
                if reset && reused.contexts.len() < SPARE_CONTEXTS {
                    context.submitted = false;
                    context.waited = false;
                    reused.contexts.push(context);
                } else {
                    (functions.DestroyFence)(device, context.fence, std::ptr::null());
                    (functions.DestroyCommandPool)(device, context.pool, std::ptr::null());
                }
            }
            for (pool, shared) in pools {
                if shared
                    && reused.descriptor_pools.len() < SPARE_DESCRIPTOR_POOLS
                    && (functions.ResetDescriptorPool)(device, pool, 0) == vulkan::SUCCESS
                {
                    reused.descriptor_pools.push(pool);
                } else {
                    (functions.DestroyDescriptorPool)(device, pool, std::ptr::null());
                }
            }
        }
    }
}
