//! Текстуры `GpuTexture` на видеокарте: картинки `R8G8B8A8_UNORM` в наборе 0.
//!
//! `shared`-текстура — картинка со сэмплером (билинейный, `repeat`), `exclusive` — картинка
//! хранения (`gpu-v1.md`, «Текстуры»). Текстура в общей памяти живёт картинкой в памяти
//! видеокарты (`resident`): точки копируются, только когда они новее в другой памяти.
//! Остальные (по 4 байта на точку, строками сверху вниз) процессор копирует в промежуточный
//! буфер, оттуда — в картинку перед работой, а записанные картинки — обратно после неё.

use gpu_code::simulator::ImageSize;
use gpu_code::{Sampling, TextureBinding};

use crate::resident::{ResidentKind, ViewKind};
use crate::vulkan::{self, Handle, NonDispatchable, structure};
use crate::{Run, SharedBinding, SharedSpan, check};

/// Откуда точки текстуры приходят в картинку и куда возвращаются.
pub(crate) enum Staging {
    /// Промежуточный буфер запуска (номер в `Run::buffers`): байты копирует процессор.
    Copied(usize),
    /// Картинка живёт в памяти видеокарты (`resident`): точки копируются, только когда
    /// они новее в другой памяти.
    Resident,
}

/// Текстура запуска: где её картинка и откуда её точки.
pub(crate) struct DeviceTexture {
    pub(crate) binding: u32,
    pub(crate) is_written: bool,
    sampling: Sampling,
    image: usize,
    staging: Staging,
    width: u32,
    height: u32,
    /// Уровней детализации (точки уровней — подряд) и байтов на точку.
    levels: u32,
    point_bytes: u64,
}

impl DeviceTexture {
    /// Ответ запуска копируется процессору: текстура записывается, а живёт не у видеокарты.
    pub(crate) fn needs_reading_back(&self) -> bool {
        self.is_written && !matches!(self.staging, Staging::Resident)
    }

    /// Вид дескриптора в наборе 0.
    pub(crate) fn descriptor_type(&self) -> u32 {
        if self.is_written {
            vulkan::DESCRIPTOR_STORAGE_IMAGE
        } else {
            vulkan::DESCRIPTOR_COMBINED_IMAGE_SAMPLER
        }
    }

    fn layout(&self) -> u32 {
        if self.is_written {
            vulkan::LAYOUT_GENERAL
        } else {
            vulkan::LAYOUT_SHADER_READ_ONLY
        }
    }
}

impl Run<'_> {
    /// Картинки текстур запуска (байты — в общей памяти `shared` или в буферах их
    /// привязок, размеры — в `sizes`).
    pub(crate) fn textures(
        &mut self,
        textures: &[TextureBinding],
        sizes: &[ImageSize],
        bytes: &[Vec<u8>],
        shared: &[SharedBinding],
    ) -> Result<Vec<DeviceTexture>, String> {
        let mut result = Vec::new();
        for texture in textures {
            let Some(size) = sizes.iter().find(|size| size.binding == texture.binding) else {
                return Err(format!(
                    "no size for the texture at binding {}",
                    texture.binding
                ));
            };
            let point_bytes = if texture.is_float { 16 } else { 4 };
            let levels = size.levels.max(1);
            let expected = level_regions(size.width, size.height, levels)
                .last()
                .map_or(0, |(offset, width, height, _)| {
                    *offset as usize + *width as usize * *height as usize
                })
                * point_bytes;
            if size.width == 0 || size.height == 0 {
                return Err(format!(
                    "the texture at binding {} is empty",
                    texture.binding
                ));
            }
            let staging = match shared
                .iter()
                .find(|binding| binding.binding == texture.binding)
            {
                Some(binding) => {
                    let span = SharedSpan {
                        memory: binding.memory,
                        offset: binding.offset,
                        length: binding.length,
                    };
                    let kind = ResidentKind::Color {
                        float: texture.is_float,
                        srgb: size.srgb,
                        width: size.width,
                        height: size.height,
                        levels,
                    };
                    let (view, layout) = if texture.is_written {
                        (ViewKind::Storage, vulkan::LAYOUT_GENERAL)
                    } else {
                        (ViewKind::Sampled, vulkan::LAYOUT_SHADER_READ_ONLY)
                    };
                    let image = self.use_resident(span, kind, view, texture.is_written, layout)?;
                    result.push(DeviceTexture {
                        binding: texture.binding,
                        is_written: texture.is_written,
                        sampling: texture.sampling,
                        image,
                        staging: Staging::Resident,
                        width: size.width,
                        height: size.height,
                        levels,
                        point_bytes: point_bytes as u64,
                    });
                    continue;
                }
                None => {
                    let Some(points) = bytes.get(texture.binding as usize) else {
                        return Err(format!(
                            "no points for the texture at binding {}",
                            texture.binding
                        ));
                    };
                    if points.len() != expected {
                        return Err(format!(
                            "the texture at binding {} has {} bytes, not {expected} for {}×{}",
                            texture.binding,
                            points.len(),
                            size.width,
                            size.height
                        ));
                    }
                    Staging::Copied(self.buffer(points)?)
                }
            };
            // Картинка хранения sRGB у видеокарт не бывает: записываемая текстура sRGB —
            // RGBA8 как есть, ядро само кодирует точки (`KernelInterface::srgb_mask_offset`).
            let sampled_srgb = size.srgb && !texture.is_written;
            let storage = if sampled_srgb {
                0
            } else {
                vulkan::IMAGE_USAGE_STORAGE
            };
            // Читаемая — все уровни (сэмплер выбирает), записываемая — только уровень 0.
            let view_levels = if texture.is_written { 1 } else { levels };
            let image = self.image(
                texture_format(texture.is_float, sampled_srgb),
                vulkan::IMAGE_USAGE_SAMPLED
                    | storage
                    | vulkan::IMAGE_USAGE_TRANSFER_SOURCE
                    | vulkan::IMAGE_USAGE_TRANSFER_DESTINATION,
                vulkan::ASPECT_COLOR,
                size.width,
                size.height,
                (levels, view_levels),
            )?;
            result.push(DeviceTexture {
                binding: texture.binding,
                is_written: texture.is_written,
                sampling: texture.sampling,
                image,
                staging,
                width: size.width,
                height: size.height,
                levels,
                point_bytes: point_bytes as u64,
            });
        }
        Ok(result)
    }

    /// Сэмплер текстур: билинейный или ближайшая точка, `repeat` или край, без уровней
    /// детализации.
    fn sampler(&mut self, sampling: Sampling) -> Result<NonDispatchable, String> {
        if let Some(&(_, sampler)) = self
            .device
            .reused()
            .samplers
            .iter()
            .find(|(mode, _)| *mode == sampling)
        {
            return Ok(sampler);
        }
        let filter = if sampling.nearest {
            vulkan::FILTER_NEAREST
        } else {
            vulkan::FILTER_LINEAR
        };
        let address = if sampling.clamped {
            vulkan::ADDRESS_CLAMP_TO_EDGE
        } else {
            vulkan::ADDRESS_REPEAT
        };
        let info = vulkan::SamplerCreateInfo {
            sType: structure::SAMPLER_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            magFilter: filter,
            minFilter: filter,
            // Между уровнями: у ближайшей точки — ближайший уровень, у сглаженного — смесь.
            mipmapMode: if sampling.nearest {
                vulkan::MIPMAP_NEAREST
            } else {
                vulkan::MIPMAP_LINEAR
            },
            addressModeU: address,
            addressModeV: address,
            addressModeW: address,
            mipLodBias: 0.0,
            anisotropyEnable: 0,
            maxAnisotropy: 1.0,
            compareEnable: 0,
            compareOp: 0,
            minLod: 0.0,
            // Уровней — сколько у вида картинки.
            maxLod: vulkan::LOD_CLAMP_NONE,
            borderColor: 0,
            unnormalizedCoordinates: 0,
        };
        let mut sampler = 0;
        check(
            unsafe {
                (self.functions().CreateSampler)(
                    self.device.device,
                    &info,
                    std::ptr::null(),
                    &mut sampler,
                )
            },
            "vkCreateSampler",
        )?;
        self.device.reused().samplers.push((sampling, sampler));
        Ok(sampler)
    }

    /// Что записать в дескрипторы картинок (по порядку `textures`).
    pub(crate) fn texture_infos(
        &mut self,
        textures: &[DeviceTexture],
    ) -> Result<Vec<vulkan::DescriptorImageInfo>, String> {
        let mut infos = Vec::new();
        for texture in textures {
            let sampler = if texture.is_written {
                0
            } else {
                self.sampler(texture.sampling)?
            };
            infos.push(vulkan::DescriptorImageInfo {
                sampler,
                imageView: self.images[texture.image].view,
                imageLayout: texture.layout(),
            });
        }
        Ok(infos)
    }

    /// Команды: байты → картинки, затем раскладка для шейдеров стадий `stages`.
    pub(crate) fn upload_textures(
        &self,
        command_buffer: Handle,
        textures: &[DeviceTexture],
        stages: u32,
    ) {
        let functions = self.functions();
        for texture in textures {
            if matches!(texture.staging, Staging::Resident) {
                continue;
            }
            let image = self.images[texture.image].image;
            let (staging, offset) = self.staging_place(&texture.staging);
            let regions = texture.copy_regions(offset);
            let to_transfer = barrier(
                image,
                texture.levels,
                0,
                vulkan::ACCESS_TRANSFER_WRITE,
                vulkan::LAYOUT_UNDEFINED,
                vulkan::LAYOUT_TRANSFER_DESTINATION,
            );
            let to_shader = barrier(
                image,
                texture.levels,
                vulkan::ACCESS_TRANSFER_WRITE,
                vulkan::ACCESS_SHADER_READ | vulkan::ACCESS_SHADER_WRITE,
                vulkan::LAYOUT_TRANSFER_DESTINATION,
                texture.layout(),
            );
            // SAFETY: буфер команд начат; картинка и буфер живут до конца запуска.
            unsafe {
                (functions.CmdPipelineBarrier)(
                    command_buffer,
                    vulkan::PIPELINE_STAGE_TOP_OF_PIPE,
                    vulkan::PIPELINE_STAGE_TRANSFER,
                    0,
                    0,
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    1,
                    &to_transfer,
                );
                (functions.CmdCopyBufferToImage)(
                    command_buffer,
                    staging,
                    image,
                    vulkan::LAYOUT_TRANSFER_DESTINATION,
                    regions.len() as u32,
                    regions.as_ptr(),
                );
                (functions.CmdPipelineBarrier)(
                    command_buffer,
                    vulkan::PIPELINE_STAGE_TRANSFER,
                    stages,
                    0,
                    0,
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    1,
                    &to_shader,
                );
            }
        }
    }

    /// Команды: записанные картинки → их промежуточные буферы.
    pub(crate) fn download_textures(
        &self,
        command_buffer: Handle,
        textures: &[DeviceTexture],
        stages: u32,
    ) {
        let functions = self.functions();
        for texture in textures
            .iter()
            .filter(|texture| texture.is_written && !matches!(texture.staging, Staging::Resident))
        {
            let image = self.images[texture.image].image;
            let (staging, offset) = self.staging_place(&texture.staging);
            let regions = texture.copy_regions(offset);
            let to_transfer = barrier(
                image,
                texture.levels,
                vulkan::ACCESS_SHADER_WRITE,
                vulkan::ACCESS_TRANSFER_READ,
                texture.layout(),
                vulkan::LAYOUT_TRANSFER_SOURCE,
            );
            // SAFETY: буфер команд начат; картинка и буфер живут до конца запуска.
            unsafe {
                (functions.CmdPipelineBarrier)(
                    command_buffer,
                    stages,
                    vulkan::PIPELINE_STAGE_TRANSFER,
                    0,
                    0,
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    1,
                    &to_transfer,
                );
                (functions.CmdCopyImageToBuffer)(
                    command_buffer,
                    image,
                    vulkan::LAYOUT_TRANSFER_SOURCE,
                    staging,
                    regions.len() as u32,
                    regions.as_ptr(),
                );
            }
        }
    }

    /// После ожидания: точки записанных картинок — обратно в байты их привязок (у текстур
    /// в общей памяти они уже на месте).
    pub(crate) fn read_textures(
        &self,
        textures: &[DeviceTexture],
        bytes: &mut [Vec<u8>],
    ) -> Result<(), String> {
        for texture in textures.iter().filter(|texture| texture.is_written) {
            if let Staging::Copied(staging) = texture.staging {
                self.read_buffer(staging, &mut bytes[texture.binding as usize])?;
            }
        }
        Ok(())
    }

    fn staging_place(&self, staging: &Staging) -> (NonDispatchable, u64) {
        match *staging {
            Staging::Copied(index) => (self.buffers[index].buffer, 0),
            Staging::Resident => (0, 0),
        }
    }
}

/// Формат картинки текстуры: RGBA8 (у `srgb` — в гамме sRGB: видеокарта раскодирует при
/// чтении и кодирует при рисовании) или четыре `float32`.
pub(crate) fn texture_format(is_float: bool, srgb: bool) -> u32 {
    match (is_float, srgb) {
        (true, _) => vulkan::FORMAT_R32G32B32A32_SFLOAT,
        (false, true) => vulkan::FORMAT_R8G8B8A8_SRGB,
        (false, false) => vulkan::FORMAT_R8G8B8A8_UNORM,
    }
}

fn barrier(
    image: NonDispatchable,
    levels: u32,
    source_access: u32,
    destination_access: u32,
    old_layout: u32,
    new_layout: u32,
) -> vulkan::ImageMemoryBarrier {
    vulkan::ImageMemoryBarrier {
        sType: structure::IMAGE_MEMORY_BARRIER,
        pNext: std::ptr::null(),
        srcAccessMask: source_access,
        dstAccessMask: destination_access,
        oldLayout: old_layout,
        newLayout: new_layout,
        srcQueueFamilyIndex: vulkan::QUEUE_FAMILY_IGNORED,
        dstQueueFamilyIndex: vulkan::QUEUE_FAMILY_IGNORED,
        image,
        subresourceRange: vulkan::ImageSubresourceRange {
            aspectMask: vulkan::ASPECT_COLOR,
            baseMipLevel: 0,
            levelCount: levels,
            baseArrayLayer: 0,
            layerCount: 1,
        },
    }
}

/// Уровни детализации картинки `width×height`: смещение уровня в точках, его размеры и номер.
fn level_regions(width: u32, height: u32, levels: u32) -> Vec<(u64, u32, u32, u32)> {
    let mut offset = 0u64;
    let mut regions = Vec::new();
    for level in 0..levels {
        let shrink = |size: u32| size.checked_shr(level).unwrap_or(0).max(1);
        let (level_width, level_height) = (shrink(width), shrink(height));
        regions.push((offset, level_width, level_height, level));
        offset += u64::from(level_width) * u64::from(level_height);
    }
    regions
}

impl DeviceTexture {
    /// Копирование всех уровней между буфером (с `offset` байтов) и картинкой.
    fn copy_regions(&self, offset: u64) -> Vec<vulkan::BufferImageCopy> {
        let point_bytes = self.point_bytes;
        level_regions(self.width, self.height, self.levels)
            .into_iter()
            .map(|(start, width, height, level)| {
                let mut region = copy_region(width, height, offset + start * point_bytes);
                region.imageSubresource.mipLevel = level;
                region
            })
            .collect()
    }
}

fn copy_region(width: u32, height: u32, offset: u64) -> vulkan::BufferImageCopy {
    vulkan::BufferImageCopy {
        bufferOffset: offset,
        bufferRowLength: 0,
        bufferImageHeight: 0,
        imageSubresource: vulkan::ImageSubresourceLayers {
            aspectMask: vulkan::ASPECT_COLOR,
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
