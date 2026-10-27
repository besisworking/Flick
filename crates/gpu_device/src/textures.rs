//! Текстуры `GpuTexture` на видеокарте: картинки `R8G8B8A8_UNORM` в наборе 0.
//!
//! `shared`-текстура — картинка со сэмплером (билинейный, `repeat`), `exclusive` — картинка
//! хранения (`gpu-v1.md`, «Текстуры»). Точки приходят байтами процессора (по 4 на точку,
//! строками сверху вниз): они копируются в картинку перед работой, а записанные картинки —
//! обратно после неё.

use gpu_code::TextureBinding;
use gpu_code::simulator::ImageSize;

use crate::vulkan::{self, Handle, NonDispatchable, structure};
use crate::{Run, check};

/// Текстура запуска: где её картинка и промежуточный буфер.
pub(crate) struct DeviceTexture {
    pub(crate) binding: u32,
    pub(crate) is_written: bool,
    image: usize,
    staging: usize,
    width: u32,
    height: u32,
}

impl DeviceTexture {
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
    /// Картинки текстур запуска (байты — в буферах их привязок, размеры — в `sizes`).
    pub(crate) fn textures(
        &mut self,
        textures: &[TextureBinding],
        sizes: &[ImageSize],
        bytes: &[Vec<u8>],
    ) -> Result<Vec<DeviceTexture>, String> {
        let mut result = Vec::new();
        for texture in textures {
            let Some(size) = sizes.iter().find(|size| size.binding == texture.binding) else {
                return Err(format!(
                    "no size for the texture at binding {}",
                    texture.binding
                ));
            };
            let Some(points) = bytes.get(texture.binding as usize) else {
                return Err(format!(
                    "no points for the texture at binding {}",
                    texture.binding
                ));
            };
            let expected = size.width as usize * size.height as usize * 4;
            if points.len() != expected || size.width == 0 || size.height == 0 {
                return Err(format!(
                    "the texture at binding {} has {} bytes, not {expected} for {}×{}",
                    texture.binding,
                    points.len(),
                    size.width,
                    size.height
                ));
            }
            let staging = self.buffer(points)?;
            let image = self.image(
                vulkan::FORMAT_R8G8B8A8_UNORM,
                vulkan::IMAGE_USAGE_SAMPLED
                    | vulkan::IMAGE_USAGE_STORAGE
                    | vulkan::IMAGE_USAGE_TRANSFER_SOURCE
                    | vulkan::IMAGE_USAGE_TRANSFER_DESTINATION,
                vulkan::ASPECT_COLOR,
                size.width,
                size.height,
            )?;
            result.push(DeviceTexture {
                binding: texture.binding,
                is_written: texture.is_written,
                image,
                staging,
                width: size.width,
                height: size.height,
            });
        }
        Ok(result)
    }

    /// Сэмплер текстур: билинейный, `repeat`, без уровней детализации.
    fn sampler(&mut self) -> Result<NonDispatchable, String> {
        if let Some(&sampler) = self.samplers.first() {
            return Ok(sampler);
        }
        let info = vulkan::SamplerCreateInfo {
            sType: structure::SAMPLER_CREATE_INFO,
            pNext: std::ptr::null(),
            flags: 0,
            magFilter: vulkan::FILTER_LINEAR,
            minFilter: vulkan::FILTER_LINEAR,
            mipmapMode: vulkan::MIPMAP_NEAREST,
            addressModeU: vulkan::ADDRESS_REPEAT,
            addressModeV: vulkan::ADDRESS_REPEAT,
            addressModeW: vulkan::ADDRESS_REPEAT,
            mipLodBias: 0.0,
            anisotropyEnable: 0,
            maxAnisotropy: 1.0,
            compareEnable: 0,
            compareOp: 0,
            minLod: 0.0,
            maxLod: 0.0,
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
        self.samplers.push(sampler);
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
                self.sampler()?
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
            let image = self.images[texture.image].image;
            let region = copy_region(texture.width, texture.height);
            let to_transfer = barrier(
                image,
                0,
                vulkan::ACCESS_TRANSFER_WRITE,
                vulkan::LAYOUT_UNDEFINED,
                vulkan::LAYOUT_TRANSFER_DESTINATION,
            );
            let to_shader = barrier(
                image,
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
                    self.buffers[texture.staging].buffer,
                    image,
                    vulkan::LAYOUT_TRANSFER_DESTINATION,
                    1,
                    &region,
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
        for texture in textures.iter().filter(|texture| texture.is_written) {
            let image = self.images[texture.image].image;
            let region = copy_region(texture.width, texture.height);
            let to_transfer = barrier(
                image,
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
                    self.buffers[texture.staging].buffer,
                    1,
                    &region,
                );
            }
        }
    }

    /// После ожидания: точки записанных картинок — обратно в байты их привязок.
    pub(crate) fn read_textures(
        &self,
        textures: &[DeviceTexture],
        bytes: &mut [Vec<u8>],
    ) -> Result<(), String> {
        for texture in textures.iter().filter(|texture| texture.is_written) {
            self.read_buffer(texture.staging, &mut bytes[texture.binding as usize])?;
        }
        Ok(())
    }
}

fn barrier(
    image: NonDispatchable,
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
            levelCount: 1,
            baseArrayLayer: 0,
            layerCount: 1,
        },
    }
}

fn copy_region(width: u32, height: u32) -> vulkan::BufferImageCopy {
    vulkan::BufferImageCopy {
        bufferOffset: 0,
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
