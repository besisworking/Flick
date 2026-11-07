//! Рисование `Gpu.Draw` на видеокарте: конвейер Vulkan из пары шейдеров программы.
//!
//! Цель (RGBA8) и буфер глубины (`D32_SFLOAT`) копируются в картинки видеокарты, рисование
//! идёт в проходе с `LOAD` (прежние точки сохраняются), и результат копируется обратно. Если
//! они в общей памяти (`SharedDrawing`), копирует сама видеокарта, а вершины привязываются
//! без копирования; иначе байты процессора идут через промежуточные буферы. Правила — те же, что у эталона на процессоре
//! (`gpu-v1.md`, «Рисование»).

use std::ffi::CString;

use gpu_code::simulator::{GpuTrap, ImageSize};
use gpu_code::{GpuProgram, ShaderInterface};
use intermediate_representation::{IntegerType, IrType, ShaderStage};

use crate::resident::{ResidentKind, ViewKind, transition};
use crate::vulkan::{self, NonDispatchable, structure};
use crate::{CachedPipeline, GpuDevice, PipelineKey, Run, SharedDrawing, check, program_hash};

/// Как цвет пиксельного шейдера ложится на прежний (`blend:` у объявления шейдера).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Blending {
    Replace,
    Alpha,
    Add,
}

/// Какие стороны треугольников рисуются (`faces:` у объявления шейдера).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Faces {
    Both,
    Front,
}

/// Одно рисование: шейдеры, вершины (байты массива входов, шаг — `input_stride`),
/// константы рисунка (вершинного — байты 0…63, пиксельного — 64…127), цель и глубина.
pub struct DrawCall<'a> {
    pub vertex_shader: &'a str,
    pub fragment_shader: &'a str,
    pub vertices: &'a [u8],
    pub vertex_count: u32,
    /// Данные копий (у вершинного шейдера `vertex(instance: …)`: элементы по
    /// `instance_stride`) и число копий; без копий — пусто и 1.
    pub instances: &'a [u8],
    pub instance_count: u32,
    /// Номера вершин (`Gpu.DrawIndexed…`): байты (`uint32` по порядку; пусто, если они
    /// в общей памяти — `shared.indices`) и их число. Каждый номер меньше `vertex_count`
    /// (проверяет вызывающий: за концом вершин видеокарта читала бы чужую память).
    pub indices: Option<(&'a [u8], u32)>,
    pub push_constants: &'a [u8],
    pub blending: Blending,
    pub faces: Faces,
    pub width: u32,
    pub height: u32,
    /// Точки цели: по 4 байта RGBA (у дробной цели, `float_target`, — по четыре `float32`),
    /// строками сверху вниз; меняются на месте. Пусто, если цель в общей памяти
    /// (`shared.target`).
    pub target: &'a mut [u8],
    pub float_target: bool,
    /// Цель sRGB (`Gpu.NewTextureSrgb`): видеокарта смешивает в линейной яркости и кодирует
    /// цвет при записи.
    pub srgb_target: bool,
    /// Буфер глубины (`Gpu.DrawWithDepth`): по числу на точку; меняется на месте. Пусто, если
    /// он в общей памяти (`shared.depth`).
    pub depth: Option<&'a mut [f32]>,
    /// Текстуры и массивы шейдеров: байты по привязкам набора 0 (вершинного — с
    /// `gpu_code::VERTEX_TEXTURE_FIRST_BINDING`) и размеры текстур (как у `Dispatch`).
    pub buffers: &'a [Vec<u8>],
    pub images: &'a [ImageSize],
    /// Что уже лежит в общей памяти: оно не копируется процессором.
    pub shared: SharedDrawing,
}

/// Номер «потока» остановки, когда рисунок отклонён до начала: номер вершины за концом
/// вершин (`DrawCall::indices`).
pub const REJECTED_INDICES: u32 = u32::MAX >> 4;

impl GpuDevice {
    /// Все ли `count` номеров вершин меньше `vertex_count`: байты `bytes` или общая память
    /// `shared` (если видеокарта ещё пишет её, сначала — её конец).
    fn indices_fit(
        &self,
        bytes: &[u8],
        count: u32,
        shared: Option<crate::SharedSpan>,
        vertex_count: u32,
    ) -> Result<bool, String> {
        let needed = u64::from(count) * 4;
        let numbers: &[u8] = match shared {
            Some(span) => {
                if span.length < needed {
                    return Err(format!(
                        "{needed} bytes of indices are needed, {} given",
                        span.length
                    ));
                }
                if self.memory_conflict(span, false) {
                    self.finish_work()?;
                }
                let Some(address) = self.shared_address(span.memory) else {
                    return Err(format!("no shared memory {}", span.memory));
                };
                // SAFETY: участок общей памяти отображён для процессора на всё время её жизни;
                // видеокарта в него сейчас не пишет (дождались выше).
                unsafe {
                    std::slice::from_raw_parts(address.add(span.offset as usize), needed as usize)
                }
            }
            None => {
                if (bytes.len() as u64) < needed {
                    return Err(format!(
                        "{needed} bytes of indices are needed, {} given",
                        bytes.len()
                    ));
                }
                &bytes[..needed as usize]
            }
        };
        let largest = numbers
            .chunks_exact(4)
            .map(|number| u32::from_le_bytes([number[0], number[1], number[2], number[3]]))
            .fold(0, u32::max);
        Ok(count == 0 || largest < vertex_count)
    }

    /// Рисует треугольники на видеокарте. Ответ — ловушка шейдера, если была.
    pub fn draw(&self, program: &GpuProgram, call: DrawCall) -> Result<Option<GpuTrap>, String> {
        self.check_float_rules()?;
        if program.shader_push_end > self.push_constant_limit {
            return Err(format!(
                "the values of the shaders take {} bytes, but {} gives only {}",
                program.shader_push_end, self.name, self.push_constant_limit
            ));
        }
        if let Some(missing) = &self.missing_shader_writes {
            return Err(format!(
                "the video card cannot record traps in shaders ({missing} is not supported)"
            ));
        }
        let find = |name: &str, stage: ShaderStage| {
            program
                .shaders
                .iter()
                .find(|shader| shader.name == name && shader.stage == stage)
                .ok_or_else(|| format!("there is no {stage:?} shader `{name}`"))
        };
        let vertex = find(call.vertex_shader, ShaderStage::Vertex)?;
        let fragment = find(call.fragment_shader, ShaderStage::Fragment)?;
        let needed = u64::from(call.vertex_count) * u64::from(vertex.input_stride);
        let given = match call.shared.vertices {
            Some(span) => span.length,
            None => call.vertices.len() as u64,
        };
        if given < needed {
            return Err(format!(
                "{needed} bytes of vertices are needed, {given} given"
            ));
        }
        if let Some((bytes, count)) = call.indices
            && !self.indices_fit(bytes, count, call.shared.indices, call.vertex_count)?
        {
            // Номер за концом вершин: видеокарта не рисует (читала бы чужую память) —
            // рисунок повторяет процессор и останавливается на этом номере с местом в коде.
            return Ok(Some(GpuTrap {
                code: gpu_code::trap_codes::INDEX_OUT_OF_BOUNDS,
                thread: REJECTED_INDICES,
            }));
        }
        if vertex.instance_stride > 0 {
            let needed = u64::from(call.instance_count) * u64::from(vertex.instance_stride);
            let given = match call.shared.instances {
                Some(span) => span.length,
                None => call.instances.len() as u64,
            };
            if given < needed {
                return Err(format!(
                    "{needed} bytes of copies are needed, {given} given"
                ));
            }
        } else if call.instance_count != 1 {
            return Err(format!(
                "`{}` takes no copies, but {} are drawn",
                vertex.name, call.instance_count
            ));
        }
        let pixels = call.width as usize * call.height as usize;
        let point_bytes = if call.float_target { 16 } else { 4 };
        if call.width == 0
            || call.height == 0
            || (call.shared.target.is_none() && call.target.len() != pixels * point_bytes)
        {
            return Err(format!(
                "the target has {} bytes, not {} for {}×{}",
                call.target.len(),
                pixels * point_bytes,
                call.width,
                call.height
            ));
        }
        if let Some(depth) = &call.depth
            && call.shared.depth.is_none()
            && depth.len() != pixels
        {
            return Err("the depth buffer is not the size of the target".to_string());
        }
        let mut run = Run::new(self);
        run.draw(program, vertex, fragment, call)
    }
}

impl GpuDevice {
    /// Проход рисования в цель `target_format` (с глубиной или без): один на вид цели за
    /// всё время жизни видеокарты.
    pub(crate) fn render_pass(
        &self,
        target_format: u32,
        has_depth: bool,
    ) -> Result<NonDispatchable, String> {
        let key = (target_format, has_depth);
        if let Some(&(_, render_pass)) = self
            .reused()
            .render_passes
            .iter()
            .find(|(known, _)| *known == key)
        {
            return Ok(render_pass);
        }
        let functions = &self.functions;
        let device = self.device;
        // Проход: цель (и глубина) загружаются и сохраняются; раскладки до и после прохода
        // ставят барьеры (`prepare_residents` и копирования).
        let mut attachments = vec![attachment(target_format, vulkan::LAYOUT_COLOR_ATTACHMENT)];
        if has_depth {
            attachments.push(attachment(
                vulkan::FORMAT_D32_FLOAT,
                vulkan::LAYOUT_DEPTH_ATTACHMENT,
            ));
        }
        let color_reference = vulkan::AttachmentReference {
            attachment: 0,
            layout: vulkan::LAYOUT_COLOR_ATTACHMENT,
        };
        let depth_reference = vulkan::AttachmentReference {
            attachment: 1,
            layout: vulkan::LAYOUT_DEPTH_ATTACHMENT,
        };
        let subpass = vulkan::SubpassDescription {
            flags: 0,
            pipelineBindPoint: vulkan::BIND_POINT_GRAPHICS,
            inputAttachmentCount: 0,
            pInputAttachments: std::ptr::null(),
            colorAttachmentCount: 1,
            pColorAttachments: &color_reference,
            pResolveAttachments: std::ptr::null(),
            pDepthStencilAttachment: if has_depth {
                &depth_reference
            } else {
                std::ptr::null()
            },
            preserveAttachmentCount: 0,
            pPreserveAttachments: std::ptr::null(),
        };
        let attachment_stages = vulkan::PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT
            | vulkan::PIPELINE_STAGE_EARLY_FRAGMENT_TESTS
            | vulkan::PIPELINE_STAGE_LATE_FRAGMENT_TESTS;
        let attachment_access = vulkan::ACCESS_COLOR_READ
            | vulkan::ACCESS_COLOR_WRITE
            | vulkan::ACCESS_DEPTH_READ
            | vulkan::ACCESS_DEPTH_WRITE;
        let dependencies = [
            vulkan::SubpassDependency {
                srcSubpass: vulkan::SUBPASS_EXTERNAL,
                dstSubpass: 0,
                srcStageMask: vulkan::PIPELINE_STAGE_ALL_COMMANDS,
                dstStageMask: attachment_stages,
                srcAccessMask: vulkan::ACCESS_MEMORY_WRITE,
                dstAccessMask: attachment_access,
                dependencyFlags: 0,
            },
            vulkan::SubpassDependency {
                srcSubpass: 0,
                dstSubpass: vulkan::SUBPASS_EXTERNAL,
                srcStageMask: attachment_stages,
                dstStageMask: vulkan::PIPELINE_STAGE_ALL_COMMANDS,
                srcAccessMask: vulkan::ACCESS_COLOR_WRITE | vulkan::ACCESS_DEPTH_WRITE,
                dstAccessMask: vulkan::ACCESS_MEMORY_READ | vulkan::ACCESS_MEMORY_WRITE,
                dependencyFlags: 0,
            },
        ];
        let render_pass_info = vulkan::RenderPassCreateInfo {
            sType: structure::RENDER_PASS_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            attachmentCount: attachments.len() as u32,
            pAttachments: attachments.as_ptr(),
            subpassCount: 1,
            pSubpasses: &subpass,
            dependencyCount: dependencies.len() as u32,
            pDependencies: dependencies.as_ptr(),
        };
        let mut render_pass = 0;
        check(
            unsafe {
                (functions.CreateRenderPass)(
                    device,
                    &render_pass_info,
                    std::ptr::null(),
                    &mut render_pass,
                )
            },
            "vkCreateRenderPass",
        )?;
        self.reused().render_passes.push((key, render_pass));
        Ok(render_pass)
    }

    /// Набор картинок прохода `render_pass` (виды `views`): тоже один на всё время жизни
    /// видов (`forget_views`).
    pub(crate) fn framebuffer(
        &self,
        render_pass: NonDispatchable,
        views: &[NonDispatchable],
        width: u32,
        height: u32,
    ) -> Result<NonDispatchable, String> {
        let key = (render_pass, views.to_vec(), width, height);
        if let Some((_, framebuffer)) = self
            .reused()
            .framebuffers
            .iter()
            .find(|(known, _)| *known == key)
        {
            return Ok(*framebuffer);
        }
        let functions = &self.functions;
        let device = self.device;
        let framebuffer_info = vulkan::FramebufferCreateInfo {
            sType: structure::FRAMEBUFFER_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            renderPass: render_pass,
            attachmentCount: views.len() as u32,
            pAttachments: views.as_ptr(),
            width,
            height,
            layers: 1,
        };
        let mut framebuffer = 0;
        check(
            unsafe {
                (functions.CreateFramebuffer)(
                    device,
                    &framebuffer_info,
                    std::ptr::null(),
                    &mut framebuffer,
                )
            },
            "vkCreateFramebuffer",
        )?;
        self.reused().framebuffers.push((key, framebuffer));
        Ok(framebuffer)
    }
}

/// Формат вершинного входа по типу поля.
fn attribute_format(value_type: &IrType) -> Result<u32, String> {
    Ok(match value_type {
        IrType::Float32 => vulkan::FORMAT_R32_FLOAT,
        IrType::Vector(2) => vulkan::FORMAT_R32G32_FLOAT,
        IrType::Vector(3) => vulkan::FORMAT_R32G32B32_FLOAT,
        IrType::Vector(4) => vulkan::FORMAT_R32G32B32A32_FLOAT,
        IrType::Integer(IntegerType {
            bits: 32,
            is_signed: false,
        }) => vulkan::FORMAT_R32_UINT,
        IrType::Integer(IntegerType {
            bits: 32,
            is_signed: true,
        }) => vulkan::FORMAT_R32_SINT,
        other => return Err(format!("a vertex input of type {other:?}")),
    })
}

/// Картинка видеокарты и её вид.
pub(crate) struct Image {
    pub(crate) image: NonDispatchable,
    pub(crate) memory: NonDispatchable,
    pub(crate) view: NonDispatchable,
    /// Как создана: формат, назначение, часть, ширина, высота, уровни, уровни вида — по
    /// этому картинка из запаса подходит новому запуску.
    pub(crate) kind: [u32; 7],
    /// Картинка памяти видеокарты (`resident`): запуск её не уничтожает.
    pub(crate) borrowed: bool,
}

impl Run<'_> {
    /// Картинка в памяти видеокарты (без начального содержимого) и её вид: `levels` уровней
    /// детализации, вид — на первые `view_levels` (картинка хранения и цель рисования видят
    /// только уровень 0).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn image(
        &mut self,
        format: u32,
        usage: u32,
        aspect: u32,
        width: u32,
        height: u32,
        (levels, view_levels): (u32, u32),
    ) -> Result<usize, String> {
        let functions = self.functions();
        let device = self.device.device;
        let kind = [format, usage, aspect, width, height, levels, view_levels];
        let spare = {
            let mut spare = self
                .device
                .spare_images
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            spare
                .iter()
                .position(|image| image.kind == kind)
                .map(|place| spare.swap_remove(place))
        };
        if let Some(image) = spare {
            // Содержимое прежнее, но запуск всегда начинает картинку с `UNDEFINED`
            // (переход отбрасывает старое) и заполняет её сам.
            self.images.push(image);
            return Ok(self.images.len() - 1);
        }
        let info = vulkan::ImageCreateInfo {
            sType: structure::IMAGE_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            imageType: vulkan::IMAGE_TYPE_2D,
            format,
            extent: vulkan::Extent3D {
                width,
                height,
                depth: 1,
            },
            mipLevels: levels,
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
        check(
            unsafe { (functions.CreateImage)(device, &info, std::ptr::null(), &mut image) },
            "vkCreateImage",
        )?;
        let mut requirements = vulkan::MemoryRequirements::default();
        unsafe { (functions.GetImageMemoryRequirements)(device, image, &mut requirements) };
        let memory_type = self
            .device
            .memory_type(requirements.memoryTypeBits, vulkan::MEMORY_DEVICE_LOCAL)
            .or_else(|| self.device.memory_type(requirements.memoryTypeBits, 0));
        let Some(memory_type) = memory_type else {
            unsafe { (functions.DestroyImage)(device, image, std::ptr::null()) };
            return Err("the video card has no memory for a picture".to_string());
        };
        let allocate = vulkan::MemoryAllocateInfo {
            sType: structure::MEMORY_ALLOCATE_INFO,
            pNext: std::ptr::null(),
            allocationSize: requirements.size,
            memoryTypeIndex: memory_type,
        };
        let mut memory = 0;
        if let Err(error) = check(
            unsafe { (functions.AllocateMemory)(device, &allocate, std::ptr::null(), &mut memory) },
            "vkAllocateMemory",
        ) {
            unsafe { (functions.DestroyImage)(device, image, std::ptr::null()) };
            return Err(error);
        }
        self.images.push(Image {
            image,
            memory,
            view: 0,
            kind,
            borrowed: false,
        });
        let index = self.images.len() - 1;
        check(
            unsafe { (functions.BindImageMemory)(device, image, memory, 0) },
            "vkBindImageMemory",
        )?;
        let view_info = vulkan::ImageViewCreateInfo {
            sType: structure::IMAGE_VIEW_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            image,
            viewType: vulkan::IMAGE_VIEW_TYPE_2D,
            format,
            components: [0; 4],
            subresourceRange: vulkan::ImageSubresourceRange {
                levelCount: view_levels,
                ..whole(aspect)
            },
        };
        check(
            unsafe {
                (functions.CreateImageView)(
                    device,
                    &view_info,
                    std::ptr::null(),
                    &mut self.images[index].view,
                )
            },
            "vkCreateImageView",
        )?;
        Ok(index)
    }

    fn draw(
        &mut self,
        program: &GpuProgram,
        vertex: &ShaderInterface,
        fragment: &ShaderInterface,
        call: DrawCall,
    ) -> Result<Option<GpuTrap>, String> {
        let functions = self.functions();
        let device = self.device.device;
        let (width, height) = (call.width, call.height);
        let has_depth = call.depth.is_some() || call.shared.depth.is_some();
        let target_format = crate::textures::texture_format(call.float_target, call.srgb_target);

        // Буферы: вершины, точки цели, глубина, ловушки — общая память как есть, остальное —
        // копией байтов процессора. `Copied` — номер буфера запуска, чтобы прочитать ответ.
        let vertex_place = match call.shared.vertices {
            Some(span) => self.shared_place(span, span.length)?,
            None => {
                let buffer = self.buffer(call.vertices)?;
                (self.buffers[buffer].buffer, 0)
            }
        };
        let index_place = match (call.indices, call.shared.indices) {
            (None, _) => None,
            (Some((_, count)), Some(span)) => Some((self.shared_place(span, span.length)?, count)),
            (Some((bytes, count)), None) => {
                let buffer = self.buffer(bytes)?;
                Some(((self.buffers[buffer].buffer, 0), count))
            }
        };
        let instance_place = if vertex.instance_stride == 0 {
            None
        } else {
            Some(match call.shared.instances {
                Some(span) => self.shared_place(span, span.length)?,
                None => {
                    let buffer = self.buffer(call.instances)?;
                    (self.buffers[buffer].buffer, 0)
                }
            })
        };
        let transfer =
            vulkan::IMAGE_USAGE_TRANSFER_SOURCE | vulkan::IMAGE_USAGE_TRANSFER_DESTINATION;
        // Цель и глубина: в общей памяти — картинки памяти видеокарты (`resident`), иначе —
        // картинки запуска, в которые процессорные байты копируются через буферы (`copied`:
        // номер картинки, буфер, часть).
        let mut copied: Vec<(usize, usize, u32)> = Vec::new();
        let color_image = match call.shared.target {
            Some(span) => self.use_resident(
                span,
                ResidentKind::Color {
                    float: call.float_target,
                    srgb: call.srgb_target,
                    width,
                    height,
                    levels: 1,
                },
                ViewKind::Attachment,
                true,
                vulkan::LAYOUT_COLOR_ATTACHMENT,
            )?,
            None => {
                let buffer = self.buffer(call.target)?;
                let image = self.image(
                    target_format,
                    transfer | vulkan::IMAGE_USAGE_COLOR_ATTACHMENT,
                    vulkan::ASPECT_COLOR,
                    width,
                    height,
                    (1, 1),
                )?;
                copied.push((image, buffer, vulkan::ASPECT_COLOR));
                image
            }
        };
        let depth_image = match (call.shared.depth, &call.depth) {
            (Some(span), _) => Some(self.use_resident(
                span,
                ResidentKind::Depth { width, height },
                ViewKind::Depth,
                true,
                vulkan::LAYOUT_DEPTH_ATTACHMENT,
            )?),
            (None, Some(depth)) => {
                let bytes: Vec<u8> = depth.iter().flat_map(|value| value.to_le_bytes()).collect();
                let buffer = self.buffer(&bytes)?;
                let image = self.image(
                    vulkan::FORMAT_D32_FLOAT,
                    transfer | vulkan::IMAGE_USAGE_DEPTH_ATTACHMENT,
                    vulkan::ASPECT_DEPTH,
                    width,
                    height,
                    (1, 1),
                )?;
                copied.push((image, buffer, vulkan::ASPECT_DEPTH));
                Some(image)
            }
            (None, None) => None,
        };
        let trap_buffer = self.buffer(&gpu_code::NO_TRAP)?;

        let render_pass = self.device.render_pass(target_format, has_depth)?;
        let mut views = vec![self.images[color_image].view];
        if let Some(depth_image) = depth_image {
            views.push(self.images[depth_image].view);
        }
        let framebuffer = self
            .device
            .framebuffer(render_pass, &views, width, height)?;

        // Раскладка: набор 0 — текстуры обоих шейдеров (пиксельного — привязки с 0,
        // вершинного — с `VERTEX_TEXTURE_FIRST_BINDING`), набор 1 — ловушки.
        let shader_stages = vulkan::STAGE_VERTEX | vulkan::STAGE_FRAGMENT;
        let shader_textures: Vec<gpu_code::TextureBinding> = fragment
            .textures
            .iter()
            .chain(&vertex.textures)
            .copied()
            .collect();
        let textures = self.textures(
            &shader_textures,
            call.images,
            call.buffers,
            &call.shared.bindings,
        )?;
        // Массивы шейдеров (только чтение): общая память — как есть (начало кратно 256),
        // остальное — копией байтов. Привязывается ровно длина массива: по ней шейдер
        // узнаёт `Count()`.
        let mut arrays: Vec<(u32, vulkan::DescriptorBufferInfo)> = Vec::new();
        for array in fragment.arrays.iter().chain(&vertex.arrays) {
            let info = match call
                .shared
                .bindings
                .iter()
                .find(|binding| binding.binding == array.binding)
            {
                Some(binding) => {
                    let Some(buffer) = self.device.shared_buffer(binding.memory) else {
                        return Err(format!("no shared memory {}", binding.memory));
                    };
                    if binding.length == 0
                        || !binding
                            .offset
                            .is_multiple_of(crate::SHARED_OFFSET_ALIGNMENT)
                    {
                        return Err(format!(
                            "the shared array at binding {} is empty or not aligned",
                            array.binding
                        ));
                    }
                    vulkan::DescriptorBufferInfo {
                        buffer,
                        offset: binding.offset,
                        range: binding.length,
                    }
                }
                None => {
                    let bytes = call
                        .buffers
                        .get(array.binding as usize)
                        .ok_or_else(|| format!("no bytes for binding {}", array.binding))?;
                    if bytes.is_empty() {
                        return Err(format!(
                            "the array at binding {} is empty: the video card has no empty buffers",
                            array.binding
                        ));
                    }
                    let buffer = self.buffer(bytes)?;
                    vulkan::DescriptorBufferInfo {
                        buffer: self.buffers[buffer].buffer,
                        offset: 0,
                        range: bytes.len() as u64,
                    }
                }
            };
            arrays.push((array.binding, info));
        }
        let mut bindings: Vec<(u32, u32)> = textures
            .iter()
            .map(|texture| (texture.binding, texture.descriptor_type()))
            .collect();
        bindings.extend(
            arrays
                .iter()
                .map(|(binding, _)| (*binding, vulkan::DESCRIPTOR_STORAGE_BUFFER)),
        );
        bindings.sort_unstable();
        let key = PipelineKey::Graphics {
            program: program_hash(&program.words),
            vertex: vertex.name.clone(),
            fragment: fragment.name.clone(),
            blending: call.blending,
            faces: call.faces,
            has_depth,
            float_target: call.float_target,
            srgb_target: call.srgb_target,
            width,
            height,
            bindings: bindings.clone(),
        };
        let cached = match self.device.cached_pipeline(&key) {
            Some(cached) => cached,
            None => {
                let textures_layout = self.set_layout(&bindings, shader_stages)?;
                let traps_layout = self.storage_set_layout(&[0], shader_stages)?;
                let set_layouts = [textures_layout, traps_layout];
                let split = program.shader_push_split;
                let push_ranges = [
                    vulkan::PushConstantRange {
                        stageFlags: vulkan::STAGE_VERTEX,
                        offset: 0,
                        size: split,
                    },
                    vulkan::PushConstantRange {
                        stageFlags: vulkan::STAGE_FRAGMENT,
                        offset: split,
                        size: program.shader_push_end - split,
                    },
                ];
                let layout_info = vulkan::PipelineLayoutCreateInfo {
                    sType: structure::PIPELINE_LAYOUT_CREATE_INFO,
                    pNext: std::ptr::null(),
                    flags: 0,
                    setLayoutCount: 2,
                    pSetLayouts: set_layouts.as_ptr(),
                    pushConstantRangeCount: 2,
                    pPushConstantRanges: push_ranges.as_ptr(),
                };
                let mut pipeline_layout = 0;
                check(
                    unsafe {
                        (functions.CreatePipelineLayout)(
                            device,
                            &layout_info,
                            std::ptr::null(),
                            &mut pipeline_layout,
                        )
                    },
                    "vkCreatePipelineLayout",
                )?;
                self.pipeline_layouts.push(pipeline_layout);

                // Конвейер.
                let module = self.shader_module(&program.words)?;
                let vertex_entry =
                    CString::new(vertex.name.clone()).map_err(|error| error.to_string())?;
                let fragment_entry =
                    CString::new(fragment.name.clone()).map_err(|error| error.to_string())?;
                let stages = [
                    stage(vulkan::STAGE_VERTEX, module, &vertex_entry),
                    stage(vulkan::STAGE_FRAGMENT, module, &fragment_entry),
                ];
                // Привязка 0 — вершины, 1 — копии (шаг — раз на копию).
                let mut vertex_bindings = vec![vulkan::VertexInputBindingDescription {
                    binding: 0,
                    stride: vertex.input_stride,
                    inputRate: vulkan::VERTEX_INPUT_RATE_VERTEX,
                }];
                if vertex.instance_stride > 0 {
                    vertex_bindings.push(vulkan::VertexInputBindingDescription {
                        binding: 1,
                        stride: vertex.instance_stride,
                        inputRate: vulkan::VERTEX_INPUT_RATE_INSTANCE,
                    });
                }
                let mut attributes = Vec::new();
                for (binding, slots) in [(0, &vertex.inputs), (1, &vertex.instance_inputs)] {
                    for slot in slots {
                        let Some(location) = slot.location else {
                            continue;
                        };
                        attributes.push(vulkan::VertexInputAttributeDescription {
                            location,
                            binding,
                            format: attribute_format(&slot.value_type)?,
                            offset: slot.offset,
                        });
                    }
                }
                let vertex_input = vulkan::PipelineVertexInputStateCreateInfo {
                    sType: structure::PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO,
                    pNext: std::ptr::null(),
                    flags: 0,
                    vertexBindingDescriptionCount: vertex_bindings.len() as u32,
                    pVertexBindingDescriptions: vertex_bindings.as_ptr(),
                    vertexAttributeDescriptionCount: attributes.len() as u32,
                    pVertexAttributeDescriptions: attributes.as_ptr(),
                };
                let input_assembly = vulkan::PipelineInputAssemblyStateCreateInfo {
                    sType: structure::PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
                    pNext: std::ptr::null(),
                    flags: 0,
                    topology: vulkan::TOPOLOGY_TRIANGLE_LIST,
                    primitiveRestartEnable: 0,
                };
                let viewport = vulkan::Viewport {
                    x: 0.0,
                    y: 0.0,
                    width: width as f32,
                    height: height as f32,
                    minDepth: 0.0,
                    maxDepth: 1.0,
                };
                let scissor = vulkan::Rect2D {
                    x: 0,
                    y: 0,
                    width,
                    height,
                };
                let viewport_state = vulkan::PipelineViewportStateCreateInfo {
                    sType: structure::PIPELINE_VIEWPORT_STATE_CREATE_INFO,
                    pNext: std::ptr::null(),
                    flags: 0,
                    viewportCount: 1,
                    pViewports: &viewport,
                    scissorCount: 1,
                    pScissors: &scissor,
                };
                let rasterization = vulkan::PipelineRasterizationStateCreateInfo {
                    sType: structure::PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
                    pNext: std::ptr::null(),
                    flags: 0,
                    depthClampEnable: 0,
                    rasterizerDiscardEnable: 0,
                    polygonMode: vulkan::POLYGON_MODE_FILL,
                    cullMode: match call.faces {
                        Faces::Both => vulkan::CULL_NONE,
                        Faces::Front => vulkan::CULL_BACK,
                    },
                    frontFace: vulkan::FRONT_COUNTER_CLOCKWISE,
                    depthBiasEnable: 0,
                    depthBiasConstantFactor: 0.0,
                    depthBiasClamp: 0.0,
                    depthBiasSlopeFactor: 0.0,
                    lineWidth: 1.0,
                };
                let multisample = vulkan::PipelineMultisampleStateCreateInfo {
                    sType: structure::PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
                    pNext: std::ptr::null(),
                    flags: 0,
                    rasterizationSamples: vulkan::SAMPLE_COUNT_1,
                    sampleShadingEnable: 0,
                    minSampleShading: 0.0,
                    pSampleMask: std::ptr::null(),
                    alphaToCoverageEnable: 0,
                    alphaToOneEnable: 0,
                };
                let depth_stencil = vulkan::PipelineDepthStencilStateCreateInfo {
                    sType: structure::PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO,
                    pNext: std::ptr::null(),
                    flags: 0,
                    depthTestEnable: u32::from(has_depth),
                    depthWriteEnable: u32::from(has_depth),
                    depthCompareOp: vulkan::COMPARE_LESS,
                    depthBoundsTestEnable: 0,
                    stencilTestEnable: 0,
                    front: vulkan::StencilOpState::default(),
                    back: vulkan::StencilOpState::default(),
                    minDepthBounds: 0.0,
                    maxDepthBounds: 1.0,
                };
                let (color_factors, alpha_factors) = match call.blending {
                    Blending::Replace => (
                        (vulkan::BLEND_ONE, vulkan::BLEND_ZERO),
                        (vulkan::BLEND_ONE, vulkan::BLEND_ZERO),
                    ),
                    Blending::Alpha => (
                        (
                            vulkan::BLEND_SOURCE_ALPHA,
                            vulkan::BLEND_ONE_MINUS_SOURCE_ALPHA,
                        ),
                        (vulkan::BLEND_ONE, vulkan::BLEND_ONE_MINUS_SOURCE_ALPHA),
                    ),
                    Blending::Add => (
                        (vulkan::BLEND_ONE, vulkan::BLEND_ONE),
                        (vulkan::BLEND_ONE, vulkan::BLEND_ONE),
                    ),
                };
                let blend_attachment = vulkan::PipelineColorBlendAttachmentState {
                    blendEnable: u32::from(call.blending != Blending::Replace),
                    srcColorBlendFactor: color_factors.0,
                    dstColorBlendFactor: color_factors.1,
                    colorBlendOp: vulkan::BLEND_OPERATION_ADD,
                    srcAlphaBlendFactor: alpha_factors.0,
                    dstAlphaBlendFactor: alpha_factors.1,
                    alphaBlendOp: vulkan::BLEND_OPERATION_ADD,
                    colorWriteMask: vulkan::COLOR_WRITE_ALL,
                };
                let color_blend = vulkan::PipelineColorBlendStateCreateInfo {
                    sType: structure::PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
                    pNext: std::ptr::null(),
                    flags: 0,
                    logicOpEnable: 0,
                    logicOp: 0,
                    attachmentCount: 1,
                    pAttachments: &blend_attachment,
                    blendConstants: [0.0; 4],
                };
                let pipeline_info = vulkan::GraphicsPipelineCreateInfo {
                    sType: structure::GRAPHICS_PIPELINE_CREATE_INFO,
                    pNext: std::ptr::null(),
                    flags: 0,
                    stageCount: 2,
                    pStages: stages.as_ptr(),
                    pVertexInputState: &vertex_input,
                    pInputAssemblyState: &input_assembly,
                    pTessellationState: std::ptr::null(),
                    pViewportState: &viewport_state,
                    pRasterizationState: &rasterization,
                    pMultisampleState: &multisample,
                    pDepthStencilState: &depth_stencil,
                    pColorBlendState: &color_blend,
                    pDynamicState: std::ptr::null(),
                    layout: pipeline_layout,
                    renderPass: render_pass,
                    subpass: 0,
                    basePipelineHandle: 0,
                    basePipelineIndex: -1,
                };
                let mut pipeline = 0;
                check(
                    unsafe {
                        (functions.CreateGraphicsPipelines)(
                            device,
                            0,
                            1,
                            &pipeline_info,
                            std::ptr::null(),
                            &mut pipeline,
                        )
                    },
                    "vkCreateGraphicsPipelines",
                )?;
                self.pipelines.push(pipeline);
                let cached = CachedPipeline {
                    set_layouts,
                    layout: pipeline_layout,
                    pipeline,
                };
                self.keep_pipeline(key, cached);
                cached
            }
        };
        let (set_layouts, pipeline_layout, pipeline) =
            (cached.set_layouts, cached.layout, cached.pipeline);
        let split = program.shader_push_split;
        let push_end = program.shader_push_end;

        // Наборы: текстуры и ловушки.
        let sets = self.descriptor_sets(&set_layouts, &bindings)?;
        let trap_info = vulkan::DescriptorBufferInfo {
            buffer: self.buffers[trap_buffer].buffer,
            offset: 0,
            range: vulkan::WHOLE_SIZE,
        };
        let image_infos = self.texture_infos(&textures)?;
        let mut writes = vec![crate::storage_write(sets[1], 0, &trap_info)];
        for (binding, info) in &arrays {
            writes.push(crate::storage_write(sets[0], *binding, info));
        }
        for (texture, info) in textures.iter().zip(&image_infos) {
            writes.push(crate::image_write(
                sets[0],
                texture.binding,
                texture.descriptor_type(),
                info,
            ));
        }
        unsafe {
            (functions.UpdateDescriptorSets)(
                device,
                writes.len() as u32,
                writes.as_ptr(),
                0,
                std::ptr::null(),
            )
        };

        // Команды.
        let mut push_bytes = call.push_constants.to_vec();
        push_bytes.resize(push_end as usize, 0);
        // Без ожидания — если цель и глубина живут у видеокарты (`batch`).
        let deferred = self.device.is_deferred() && copied.is_empty();
        let command_buffer = if deferred {
            self.batch_command_buffer()?
        } else {
            self.before_immediate()?;
            self.command_buffer()?
        };
        let mut memory_uses = self.resident_memory_uses();
        memory_uses.extend(call.shared.vertices.map(|span| (span, false)));
        memory_uses.extend(call.shared.indices.map(|span| (span, false)));
        if vertex.instance_stride > 0 {
            memory_uses.extend(call.shared.instances.map(|span| (span, false)));
        }
        for array in fragment.arrays.iter().chain(&vertex.arrays) {
            if let Some(binding) = call
                .shared
                .bindings
                .iter()
                .find(|binding| binding.binding == array.binding)
            {
                memory_uses.push((
                    crate::SharedSpan {
                        memory: binding.memory,
                        offset: binding.offset,
                        length: binding.length,
                    },
                    false,
                ));
            }
        }
        self.upload_textures(
            command_buffer,
            &textures,
            vulkan::PIPELINE_STAGE_VERTEX_SHADER | vulkan::PIPELINE_STAGE_FRAGMENT_SHADER,
        );
        self.prepare_residents(command_buffer);
        let attachment_layout = |aspect: u32| {
            if aspect == vulkan::ASPECT_DEPTH {
                vulkan::LAYOUT_DEPTH_ATTACHMENT
            } else {
                vulkan::LAYOUT_COLOR_ATTACHMENT
            }
        };
        unsafe {
            // Байты процессора → картинки запуска.
            for &(image, buffer, aspect) in &copied {
                let image = self.images[image].image;
                transition(
                    functions,
                    command_buffer,
                    image,
                    whole(aspect),
                    vulkan::LAYOUT_UNDEFINED,
                    vulkan::LAYOUT_TRANSFER_DESTINATION,
                );
                let region = copy_region(aspect, width, height, 0);
                (functions.CmdCopyBufferToImage)(
                    command_buffer,
                    self.buffers[buffer].buffer,
                    image,
                    vulkan::LAYOUT_TRANSFER_DESTINATION,
                    1,
                    &region,
                );
                transition(
                    functions,
                    command_buffer,
                    image,
                    whole(aspect),
                    vulkan::LAYOUT_TRANSFER_DESTINATION,
                    attachment_layout(aspect),
                );
            }
            let begin = vulkan::RenderPassBeginInfo {
                sType: structure::RENDER_PASS_BEGIN_INFO,
                pNext: std::ptr::null(),
                renderPass: render_pass,
                framebuffer,
                renderArea: vulkan::Rect2D {
                    x: 0,
                    y: 0,
                    width,
                    height,
                },
                clearValueCount: 0,
                pClearValues: std::ptr::null(),
            };
            (functions.CmdBeginRenderPass)(command_buffer, &begin, 0);
            (functions.CmdBindPipeline)(command_buffer, vulkan::BIND_POINT_GRAPHICS, pipeline);
            (functions.CmdBindDescriptorSets)(
                command_buffer,
                vulkan::BIND_POINT_GRAPHICS,
                pipeline_layout,
                0,
                2,
                sets.as_ptr(),
                0,
                std::ptr::null(),
            );
            (functions.CmdPushConstants)(
                command_buffer,
                pipeline_layout,
                vulkan::STAGE_VERTEX,
                0,
                split,
                push_bytes.as_ptr().cast(),
            );
            (functions.CmdPushConstants)(
                command_buffer,
                pipeline_layout,
                vulkan::STAGE_FRAGMENT,
                split,
                push_end - split,
                push_bytes[split as usize..].as_ptr().cast(),
            );
            let mut vertex_buffers = vec![vertex_place.0];
            let mut vertex_offsets = vec![vertex_place.1];
            if let Some((buffer, offset)) = instance_place {
                vertex_buffers.push(buffer);
                vertex_offsets.push(offset);
            }
            (functions.CmdBindVertexBuffers)(
                command_buffer,
                0,
                vertex_buffers.len() as u32,
                vertex_buffers.as_ptr(),
                vertex_offsets.as_ptr(),
            );
            match index_place {
                Some(((buffer, offset), count)) => {
                    let index_count = count / 3 * 3;
                    if index_count > 0 {
                        (functions.CmdBindIndexBuffer)(
                            command_buffer,
                            buffer,
                            offset,
                            vulkan::INDEX_TYPE_UINT32,
                        );
                        (functions.CmdDrawIndexed)(
                            command_buffer,
                            index_count,
                            call.instance_count,
                            0,
                            0,
                            0,
                        );
                    }
                }
                None => {
                    let vertex_count = call.vertex_count / 3 * 3;
                    if vertex_count > 0 {
                        (functions.CmdDraw)(
                            command_buffer,
                            vertex_count,
                            call.instance_count,
                            0,
                            0,
                        );
                    }
                }
            }
            (functions.CmdEndRenderPass)(command_buffer);
            // Картинки запуска → байты процессора.
            for &(image, buffer, aspect) in &copied {
                let image = self.images[image].image;
                transition(
                    functions,
                    command_buffer,
                    image,
                    whole(aspect),
                    attachment_layout(aspect),
                    vulkan::LAYOUT_TRANSFER_SOURCE,
                );
                let region = copy_region(aspect, width, height, 0);
                (functions.CmdCopyImageToBuffer)(
                    command_buffer,
                    image,
                    vulkan::LAYOUT_TRANSFER_SOURCE,
                    self.buffers[buffer].buffer,
                    1,
                    &region,
                );
            }
        }
        if deferred {
            self.commit_residents();
            self.defer(trap_buffer, &memory_uses);
            return Ok(None);
        }
        self.barrier_before_reading(command_buffer);
        self.submit_and_wait(command_buffer)?;
        self.commit_residents();

        let copy_of = |aspect: u32| {
            copied
                .iter()
                .find(|(_, _, copied_aspect)| *copied_aspect == aspect)
                .map(|&(_, buffer, _)| buffer)
        };
        if let Some(buffer) = copy_of(vulkan::ASPECT_COLOR) {
            self.read_buffer(buffer, call.target)?;
        }
        let depth_copy = copy_of(vulkan::ASPECT_DEPTH);
        if let (Some(depth), Some(buffer)) = (call.depth, depth_copy) {
            let mut bytes = vec![0u8; depth.len() * 4];
            self.read_buffer(buffer, &mut bytes)?;
            for (value, chunk) in depth.iter_mut().zip(bytes.chunks_exact(4)) {
                *value = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            }
        }
        let mut trap = [0u8; 4];
        self.read_buffer(trap_buffer, &mut trap)?;
        Ok(gpu_code::decode_trap(trap))
    }
}

/// Вложение прохода: прежнее содержимое загружается, новое сохраняется.
fn attachment(format: u32, layout: u32) -> vulkan::AttachmentDescription {
    vulkan::AttachmentDescription {
        flags: 0,
        format,
        samples: vulkan::SAMPLE_COUNT_1,
        loadOp: vulkan::ATTACHMENT_LOAD,
        storeOp: vulkan::ATTACHMENT_STORE,
        stencilLoadOp: vulkan::ATTACHMENT_LOAD_DONT_CARE,
        stencilStoreOp: vulkan::ATTACHMENT_STORE_DONT_CARE,
        initialLayout: layout,
        finalLayout: layout,
    }
}

fn stage(
    stage: u32,
    module: NonDispatchable,
    entry: &CString,
) -> vulkan::PipelineShaderStageCreateInfo {
    vulkan::PipelineShaderStageCreateInfo {
        sType: structure::PIPELINE_SHADER_STAGE_CREATE_INFO,
        pNext: std::ptr::null(),
        flags: 0,
        stage,
        module,
        pName: entry.as_ptr(),
        pSpecializationInfo: std::ptr::null(),
    }
}

fn whole(aspect: u32) -> vulkan::ImageSubresourceRange {
    vulkan::ImageSubresourceRange {
        aspectMask: aspect,
        baseMipLevel: 0,
        levelCount: 1,
        baseArrayLayer: 0,
        layerCount: 1,
    }
}

/// Вся картинка ↔ плотный буфер (строки подряд).
fn copy_region(aspect: u32, width: u32, height: u32, offset: u64) -> vulkan::BufferImageCopy {
    vulkan::BufferImageCopy {
        bufferOffset: offset,
        bufferRowLength: 0,
        bufferImageHeight: 0,
        imageSubresource: vulkan::ImageSubresourceLayers {
            aspectMask: aspect,
            mipLevel: 0,
            baseArrayLayer: 0,
            layerCount: 1,
        },
        imageOffset: [0; 3],
        imageExtent: vulkan::Extent3D {
            width,
            height,
            depth: 1,
        },
    }
}
